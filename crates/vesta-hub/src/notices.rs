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
//! - **30 days**, whatever anyone marks. At most [`MAX_NOTICES`]: past that
//!   the oldest of the kinds anyone with the PIN can make many of (made,
//!   cancelled, ended, tried again) go first, so a flood of those never
//!   pushes out who was let in, who answered or who first used the home
//!   from away.
//! - Admins hear each one live as a `pairing_alert` (from the link's event,
//!   as for every admin session); this module only keeps them.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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

    /// Kinds anyone with the PIN can make many of: the first to go when
    /// there are too many.
    fn cheap(&self) -> bool {
        matches!(
            self.kind,
            PairingAlertKind::InvitationMade
                | PairingAlertKind::InvitationCancelled
                | PairingAlertKind::InvitationEnded
                | PairingAlertKind::InvitationTriedAgain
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

/// The home's notices.
#[derive(Default)]
pub(crate) struct Notices(Mutex<Inner>);

impl Notices {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps notices in `path` from now on, starting from what it holds. A
    /// file this version cannot read is set aside as `notices.json.damaged`
    /// (never silently lost) and the list starts empty.
    pub(crate) fn load(&self, path: PathBuf) {
        let notices = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<NoticesFile>(&bytes) {
                Ok(file) if file.schema_version <= NOTICES_SCHEMA_VERSION => file.notices,
                _ => {
                    tracing::warn!(
                        "{NOTICES_FILE} could not be read: set aside, starting a new list"
                    );
                    let _ = std::fs::rename(&path, path.with_extension("json.damaged"));
                    Vec::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                tracing::warn!("could not read {NOTICES_FILE} ({err}): starting a new list");
                Vec::new()
            }
        };
        let mut inner = self.lock();
        inner.notices = notices;
        inner.path = Some(path);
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
        save(&inner);
    }

    /// The notices as `viewer` sees them, newest first.
    fn list(&self, viewer: &Viewer, now: Timestamp) -> NoticeList {
        let mut inner = self.lock();
        let before = inner.notices.len();
        prune(&mut inner.notices, now);
        if inner.notices.len() != before {
            save(&inner);
        }
        NoticeList {
            notices: inner
                .notices
                .iter()
                .rev()
                .map(|notice| notice.for_viewer(viewer))
                .collect(),
        }
    }

    /// Marks `ids` (every notice when `None`) seen by `viewer` only.
    fn seen(&self, viewer: &Viewer, ids: Option<&[String]>) {
        let mut inner = self.lock();
        let mut changed = false;
        for notice in &mut inner.notices {
            let wanted = ids.is_none_or(|ids| ids.contains(&notice.id));
            if wanted && !notice.seen_by.contains(viewer) {
                notice.seen_by.push(viewer.clone());
                changed = true;
            }
        }
        if changed {
            save(&inner);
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
/// oldest cheap ones first.
fn prune(notices: &mut Vec<Stored>, now: Timestamp) {
    if let Ok(oldest) = now.checked_sub(KEEP_FOR) {
        notices.retain(|notice| notice.at >= oldest);
    }
    while notices.len() > MAX_NOTICES {
        let at = notices.iter().position(Stored::cheap).unwrap_or(0);
        notices.remove(at);
    }
}

/// Writes the list, when there is a file. A failed write is logged; the
/// list in memory stays as it is and is written with the next change.
fn save(inner: &Inner) {
    let Some(path) = &inner.path else {
        return;
    };
    let file = NoticesFile {
        schema_version: NOTICES_SCHEMA_VERSION,
        notices: inner.notices.clone(),
    };
    let written = serde_json::to_vec_pretty(&file)
        .map_err(std::io::Error::other)
        .and_then(|bytes| write_private(path, &bytes));
    if let Err(err) = written {
        tracing::warn!("could not save {}: {err}", file_name(path));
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

    /// Kept 30 days whatever anyone marks; past the cap a flood of cheap
    /// kinds never pushes out who was let in.
    #[test]
    fn old_and_cheap_notices_go_first() {
        let notices = Notices::default();
        let now = Timestamp::now();
        let long_ago = now
            .checked_sub(std::time::Duration::from_secs(31 * 24 * 60 * 60))
            .unwrap();
        notices.record(&invitation(PairingAlertKind::InvitationLetIn), long_ago);
        assert_eq!(notices.list(&Viewer::Panel, now).notices.len(), 0);

        notices.record(&invitation(PairingAlertKind::InvitationLetIn), now);
        for _ in 0..MAX_NOTICES + 50 {
            notices.record(&invitation(PairingAlertKind::InvitationMade), now);
        }
        assert_eq!(notices.len(), MAX_NOTICES);
        let list = notices.list(&Viewer::Panel, now).notices;
        assert!(
            list.iter()
                .any(|n| n.kind == PairingAlertKind::InvitationLetIn)
        );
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
