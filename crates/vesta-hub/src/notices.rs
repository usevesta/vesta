//! What the household must see about phones and invitations
//! (`docs/architecture/invitations.md`, "What the others are told, and
//! where"), kept until each viewer has seen it, since there are no push
//! notifications yet.
//!
//! | Route (admins only) | Answer |
//! |---|---|
//! | `GET /api/v1/notices` | `NoticeList`, newest first, `seen` for this viewer |
//! | `POST /api/v1/notices/seen` | `SeenNotices` → `204` (no PIN) |
//!
//! - **Kept in `notices.json`** in the home's folder (`0600`, written
//!   atomically), or in memory without one. What the link reports is kept
//!   here (an invitation made, answered, tried again, let in, not let in,
//!   ended, cancelled, all lost at start; a phone's first use from away),
//!   with who did it when someone did.
//! - **A "seen" mark per viewer**: the panel, and each admin phone by its
//!   id. A viewer is whoever the request comes from, never something the
//!   request says, so marking a notice seen on one never clears it on
//!   another: a thief with an admin's phone can clear that phone's own
//!   notices and nobody else's. Nothing removes a notice on request.
//! - **30 days**, whatever anyone marks; a phone let in, a first use from
//!   away, invitations lost and notices missed stay longer while the panel
//!   has not seen them (a clock jumping ahead cannot wipe them). At most
//!   [`MAX_NOTICES`]: past that the oldest of the other kinds go, and those
//!   four never do, so a flood of what anyone with the PIN can make many of
//!   (made, answered, not let in, cancelled…) cannot push them out.
//! - **Who did it** (`by`): who made an invitation, let a phone in,
//!   refused it or cancelled it, the panel or an admin's phone.
//! - **Recorded at once, written apart**: the task that hears the link only
//!   puts a notice in memory; another writes the file when something
//!   changed (one write at a time, always the latest list). If the Hub
//!   ever falls behind the link, it keeps a `notices_missed` notice.
//! - Admins hear each one live as a `pairing_alert` (from the link's event,
//!   as for every admin session); this module only keeps them.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use vesta_core::{
    InvitationAlert, InvitationNotice, Inviter, LinkEvent, Notice, NoticeList, NoticePhone,
    PairingAlertKind, Phone, SeenNotices, Timestamp,
};

use crate::auth::{Identity, IdentityKind};
use crate::dashboard::{error, write_private};
use crate::phones::{admins_only, body};

/// The file in the home's folder.
pub const NOTICES_FILE: &str = "notices.json";
/// Version of `notices.json`.
const NOTICES_SCHEMA_VERSION: u32 = 1;
/// How long a notice is kept, whatever anyone marks.
const KEEP_FOR: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);
/// Most notices kept.
pub const MAX_NOTICES: usize = 500;
/// Most ids in one `POST /api/v1/notices/seen`.
const MAX_SEEN_IDS: usize = MAX_NOTICES;

/// Who looks at the notices: the panel, or an admin phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "viewer", rename_all = "snake_case")]
enum Viewer {
    Panel,
    Phone { id: String },
}

impl Viewer {
    fn of(identity: &Identity) -> Self {
        match &identity.kind {
            IdentityKind::Phone { id, .. } => Self::Phone { id: id.clone() },
            IdentityKind::LocalPanel | IdentityKind::Dev => Self::Panel,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    id: String,
    kind: PairingAlertKind,
    at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invitation: Option<InvitationAlert>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phone: Option<NoticePhone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<Inviter>,
    #[serde(default)]
    seen_by: Vec<Viewer>,
}

impl Stored {
    fn for_viewer(&self, viewer: &Viewer) -> Notice {
        Notice {
            id: self.id.clone(),
            kind: self.kind,
            at: self.at,
            invitation: self.invitation.clone(),
            phone: self.phone.clone(),
            by: self.by.clone(),
            seen: self.seen_by.contains(viewer),
        }
    }

    /// Kinds never pushed out by too many others: who was let in, a
    /// phone's first use from away, invitations lost, notices missed. Each
    /// happens at most once per phone or per event the household must see;
    /// every other kind (made, answered, tried again, not let in, ended,
    /// cancelled) anyone with the PIN can make as many of as they like.
    fn kept(&self) -> bool {
        matches!(
            self.kind,
            PairingAlertKind::InvitationLetIn
                | PairingAlertKind::UsedAway
                | PairingAlertKind::InvitationsLost
                | PairingAlertKind::NoticesMissed
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct NoticesFile {
    schema_version: u32,
    notices: Vec<Stored>,
}

#[derive(Default)]
struct Inner {
    path: Option<PathBuf>,
    notices: Vec<Stored>,
}

/// The home's notices: kept in memory at once, written to their file by
/// [`Notices::keep_saving`], off the path that records them.
pub(crate) struct Notices {
    inner: Mutex<Inner>,
    /// Counts up with every change, for the writer.
    changes: watch::Sender<u64>,
}

impl Default for Notices {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            changes: watch::channel(0).0,
        }
    }
}

impl Notices {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Keeps notices in `path` from now on, starting from what it holds. A
    /// file this version cannot read is set aside as `notices.json.damaged`
    /// (never silently lost) and the list starts empty; a file that cannot
    /// be read at all (permissions, a disk error) is left alone, and the
    /// notices are kept in memory only.
    pub(crate) fn load(&self, path: PathBuf) {
        let (notices, path) = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<NoticesFile>(&bytes) {
                Ok(file) if file.schema_version <= NOTICES_SCHEMA_VERSION => {
                    (file.notices, Some(path))
                }
                _ => {
                    tracing::warn!(
                        "{NOTICES_FILE} could not be read: set aside, starting a new list"
                    );
                    let _ = std::fs::rename(&path, path.with_extension("json.damaged"));
                    (Vec::new(), Some(path))
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Vec::new(), Some(path)),
            Err(err) => {
                tracing::warn!(
                    "could not read {NOTICES_FILE} ({err}): it is left as it is, and notices are \
                     kept in memory only until the hub starts again"
                );
                (Vec::new(), None)
            }
        };
        let mut inner = self.lock();
        inner.notices = notices;
        inner.path = path;
    }

    /// Writes the notices whenever they change, one write at a time (each
    /// with the latest list), until `stop` says the Hub is going; then once
    /// more. Runs as one of the Hub's tasks.
    pub(crate) async fn keep_saving(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        let mut changes = self.changes.subscribe();
        loop {
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                _ = stop.changed() => {
                    self.save_now();
                    return;
                }
            }
            let notices = Arc::clone(&self);
            let _ = tokio::task::spawn_blocking(move || notices.save_now()).await;
        }
    }

    /// Writes the list now, when there is a file. A failed write is logged;
    /// the list in memory stays as it is and is written with the next
    /// change.
    pub(crate) fn save_now(&self) {
        let (path, file) = {
            let inner = self.lock();
            let Some(path) = inner.path.clone() else {
                return;
            };
            let file = NoticesFile {
                schema_version: NOTICES_SCHEMA_VERSION,
                notices: inner.notices.clone(),
            };
            (path, file)
        };
        let written = serde_json::to_vec_pretty(&file)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_private(&path, &bytes));
        if let Err(err) = written {
            tracing::warn!("could not save {}: {err}", file_name(&path));
        }
    }

    /// Keeps what the link reported, if it is something to keep.
    pub(crate) fn record(&self, event: &LinkEvent, now: Timestamp) {
        match event {
            LinkEvent::Invitation(InvitationNotice {
                kind,
                invitation,
                phone,
                by,
            }) => self.add(
                *kind,
                invitation.clone(),
                phone.as_ref().map(notice_phone),
                by.clone(),
                now,
            ),
            LinkEvent::UsedAway(phone) => self.add(
                PairingAlertKind::UsedAway,
                None,
                Some(notice_phone(phone)),
                None,
                now,
            ),
            _ => {}
        }
    }

    /// Some of what the link reported was missed (the Hub fell behind):
    /// said so, once until someone has seen it.
    pub(crate) fn record_missed(&self, now: Timestamp) {
        let already = self.lock().notices.last().is_some_and(|last| {
            last.kind == PairingAlertKind::NoticesMissed && last.seen_by.is_empty()
        });
        if !already {
            self.add(PairingAlertKind::NoticesMissed, None, None, None, now);
        }
    }

    fn add(
        &self,
        kind: PairingAlertKind,
        invitation: Option<InvitationAlert>,
        phone: Option<NoticePhone>,
        by: Option<Inviter>,
        now: Timestamp,
    ) {
        let Some(id) = notice_id() else {
            tracing::warn!("could not make an id for a notice; it was not kept");
            return;
        };
        {
            let mut inner = self.lock();
            inner.notices.push(Stored {
                id,
                kind,
                at: now,
                invitation,
                phone,
                by,
                seen_by: Vec::new(),
            });
            prune(&mut inner.notices, now);
        }
        self.changed();
    }

    /// The notices as `viewer` sees them, newest first.
    fn list(&self, viewer: &Viewer, now: Timestamp) -> NoticeList {
        let (list, pruned) = {
            let mut inner = self.lock();
            let before = inner.notices.len();
            prune(&mut inner.notices, now);
            let list = NoticeList {
                notices: inner
                    .notices
                    .iter()
                    .rev()
                    .map(|notice| notice.for_viewer(viewer))
                    .collect(),
            };
            (list, inner.notices.len() != before)
        };
        if pruned {
            self.changed();
        }
        list
    }

    /// Marks `ids` (every notice when `None`) seen by `viewer` only.
    fn seen(&self, viewer: &Viewer, ids: Option<&[String]>) {
        let mut changed = false;
        {
            let mut inner = self.lock();
            for notice in &mut inner.notices {
                let wanted = ids.is_none_or(|ids| ids.contains(&notice.id));
                if wanted && !notice.seen_by.contains(viewer) {
                    notice.seen_by.push(viewer.clone());
                    changed = true;
                }
            }
        }
        if changed {
            self.changed();
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().notices.len()
    }
}

fn notice_phone(phone: &Phone) -> NoticePhone {
    NoticePhone {
        id: phone.id.clone(),
        name: phone.name.clone(),
    }
}

/// 96 random bits as text.
fn notice_id() -> Option<String> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

/// Drops what is older than [`KEEP_FOR`], then, past [`MAX_NOTICES`], the
/// oldest that are not [`Stored::kept`]. A kept kind the panel has not
/// seen is never dropped for its age: a clock that jumps ahead cannot wipe
/// who was let in before anyone at home saw it.
fn prune(notices: &mut Vec<Stored>, now: Timestamp) {
    if let Ok(oldest) = now.checked_sub(KEEP_FOR) {
        notices.retain(|notice| {
            notice.at >= oldest || (notice.kept() && !notice.seen_by.contains(&Viewer::Panel))
        });
    }
    while notices.len() > MAX_NOTICES {
        let at = notices
            .iter()
            .position(|notice| !notice.kept())
            .unwrap_or(0);
        notices.remove(at);
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || NOTICES_FILE.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The routes of the module docs.
pub(crate) fn routes<S>(notices: Arc<Notices>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/notices", get(list))
        .route("/api/v1/notices/seen", post(seen))
        .route_layer(middleware::from_fn(admins_only))
        .with_state(notices)
}

/// `GET /api/v1/notices`.
async fn list(
    State(notices): State<Arc<Notices>>,
    Extension(identity): Extension<Identity>,
) -> Json<NoticeList> {
    Json(notices.list(&Viewer::of(&identity), Timestamp::now()))
}

/// `POST /api/v1/notices/seen`.
async fn seen(
    State(notices): State<Arc<Notices>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Response {
    let request: SeenNotices = match bytes {
        Ok(bytes) if bytes.is_empty() => SeenNotices::default(),
        bytes => match body(&headers, bytes, "invalid_notices") {
            Ok(request) => request,
            Err(refused) => return refused.into_response(),
        },
    };
    if request
        .ids
        .as_ref()
        .is_some_and(|ids| ids.len() > MAX_SEEN_IDS)
    {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_notices", None);
    }
    notices.seen(&Viewer::of(&identity), request.ids.as_deref());
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use vesta_core::PhoneRole;

    fn phone(id: &str) -> Phone {
        Phone {
            id: id.to_owned(),
            name: format!("{id}'s phone"),
            role: PhoneRole::Member,
            added_at: Timestamp::UNIX_EPOCH,
            expires_at: None,
            last_seen_at: None,
            connected: false,
            invited_by: None,
            let_in_by: None,
        }
    }

    fn invitation(kind: PairingAlertKind) -> LinkEvent {
        LinkEvent::Invitation(InvitationNotice {
            kind,
            invitation: Some(InvitationAlert {
                id: "inv".to_owned(),
                name: "Sam".to_owned(),
                reason: None,
            }),
            phone: (kind == PairingAlertKind::InvitationLetIn).then(|| phone("new")),
            by: (kind == PairingAlertKind::InvitationMade).then_some(Inviter::Panel),
        })
    }

    /// Each viewer has its own mark: one marking everything seen hides
    /// nothing from the panel or another admin phone.
    #[test]
    fn a_viewer_marks_only_its_own() {
        let notices = Notices::default();
        let now = Timestamp::now();
        notices.record(&invitation(PairingAlertKind::InvitationLetIn), now);
        notices.record(&LinkEvent::UsedAway(phone("p")), now);
        notices.record(&LinkEvent::PhonesChanged, now);
        let thief = Viewer::Phone { id: "a".to_owned() };
        let other = Viewer::Phone { id: "b".to_owned() };
        notices.seen(&thief, None);
        assert!(notices.list(&thief, now).notices.iter().all(|n| n.seen));
        for viewer in [Viewer::Panel, other] {
            let list = notices.list(&viewer, now).notices;
            assert_eq!(list.len(), 2, "PhonesChanged is not a notice");
            assert!(list.iter().all(|n| !n.seen), "{viewer:?}");
        }
        // Newest first.
        let list = notices.list(&Viewer::Panel, now).notices;
        assert_eq!(list[0].kind, PairingAlertKind::UsedAway);
        assert_eq!(list[1].phone.as_ref().unwrap().id, "new");
    }

    /// Kept 30 days whatever anyone marks; past the cap a flood of what
    /// anyone with the PIN can repeat (made, answered, not let in,
    /// cancelled) never pushes out who was let in; a clock jumping ahead
    /// never wipes a let-in the panel has not seen.
    #[test]
    fn a_flood_never_pushes_out_who_was_let_in() {
        let notices = Notices::default();
        let now = Timestamp::now();
        let long_ago = now
            .checked_sub(std::time::Duration::from_secs(31 * 24 * 60 * 60))
            .unwrap();
        notices.record(&invitation(PairingAlertKind::InvitationAnswered), long_ago);
        assert_eq!(notices.list(&Viewer::Panel, now).notices.len(), 0);

        notices.record(&invitation(PairingAlertKind::InvitationLetIn), now);
        notices.record(&LinkEvent::UsedAway(phone("p")), now);
        for _ in 0..MAX_NOTICES {
            for kind in [
                PairingAlertKind::InvitationMade,
                PairingAlertKind::InvitationAnswered,
                PairingAlertKind::InvitationNotLetIn,
                PairingAlertKind::InvitationCancelled,
            ] {
                notices.record(&invitation(kind), now);
            }
        }
        assert_eq!(notices.len(), MAX_NOTICES);
        let kinds: Vec<PairingAlertKind> = notices
            .list(&Viewer::Panel, now)
            .notices
            .iter()
            .map(|notice| notice.kind)
            .collect();
        assert!(kinds.contains(&PairingAlertKind::InvitationLetIn));
        assert!(kinds.contains(&PairingAlertKind::UsedAway));

        // The clock jumps two months ahead: what the panel has not seen of
        // the kept kinds stays; the rest goes.
        let later = now
            .checked_add(std::time::Duration::from_secs(60 * 24 * 60 * 60))
            .unwrap();
        let kinds: Vec<PairingAlertKind> = notices
            .list(&Viewer::Panel, later)
            .notices
            .iter()
            .map(|notice| notice.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                PairingAlertKind::UsedAway,
                PairingAlertKind::InvitationLetIn
            ]
        );
        // Once the panel has seen them, their 30 days hold.
        notices.seen(&Viewer::Panel, None);
        assert!(notices.list(&Viewer::Panel, later).notices.is_empty());
    }

    /// Falling behind the link is said, once until someone has seen it.
    #[test]
    fn missed_notices_are_said_once() {
        let notices = Notices::default();
        let now = Timestamp::now();
        notices.record_missed(now);
        notices.record_missed(now);
        assert_eq!(notices.len(), 1);
        notices.seen(&Viewer::Panel, None);
        notices.record_missed(now);
        assert_eq!(notices.len(), 2);
    }

    /// Kept across a restart, marks included; a damaged file is set aside.
    #[test]
    fn notices_are_kept_in_their_file() {
        let dir = std::env::temp_dir().join(format!("vesta-notices-{}", notice_id().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(NOTICES_FILE);
        let now = Timestamp::now();
        let first = Notices::default();
        first.load(path.clone());
        first.record(&invitation(PairingAlertKind::InvitationAnswered), now);
        first.seen(&Viewer::Panel, None);
        first.save_now();
        let again = Notices::default();
        again.load(path.clone());
        assert!(again.list(&Viewer::Panel, now).notices[0].seen);
        assert!(
            !again
                .list(&Viewer::Phone { id: "a".to_owned() }, now)
                .notices[0]
                .seen
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&path, b"{ damaged").unwrap();
        let damaged = Notices::default();
        damaged.load(path.clone());
        assert_eq!(damaged.len(), 0);
        assert!(path.with_extension("json.damaged").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
