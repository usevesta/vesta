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
//! - **Kept in the home's activity** (`activity.rs`,
//!   `docs/architecture/activity.md`): today's notices are one kind of it
//!   (`notice`), and these two routes answer as before, read from it. It
//!   lives in `activity.json` beside the path given for `notices.json`
//!   (`0600`, written atomically), or in memory without one. A
//!   `notices.json` an earlier version wrote is moved into it at the
//!   first start (ids, times, who did it and the marks kept) and removed
//!   once the activity is written. What the link reports is kept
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
//!   changed (one write at a time, always the latest record, at most every
//!   two seconds). If the Hub ever falls behind the link, it keeps a
//!   `notices_missed` notice.
//! - Admins hear each one live as a `pairing_alert` (from the link's event,
//!   as for every admin session); this module only keeps them.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use serde::Deserialize;
use tokio::sync::watch;
use vesta_core::{
    ActivityNotice, InvitationAlert, InvitationNotice, Inviter, LinkEvent, NoticeList, NoticePhone,
    PairingAlertKind, Phone, SeenNotices, Timestamp,
};

use crate::activity::{self, ACTIVITY_FILE, OldNotice, Record, Viewer};
use crate::auth::Identity;
use crate::dashboard::error;
use crate::phones::{admins_only, body};
use crate::runtime::Runtime;

/// The file an earlier version kept the notices in, in the home's folder;
/// the activity is kept beside it ([`ACTIVITY_FILE`]).
pub const NOTICES_FILE: &str = "notices.json";
/// Version of `notices.json`.
const NOTICES_SCHEMA_VERSION: u32 = 1;
/// Most notices kept (the link's share of the activity).
pub const MAX_NOTICES: usize = activity::LINK_SHARE;
/// Most ids in one `POST /api/v1/notices/seen`.
const MAX_SEEN_IDS: usize = MAX_NOTICES;

/// A notice as `notices.json` kept it.
#[derive(Debug, Deserialize)]
struct Stored {
    id: String,
    kind: PairingAlertKind,
    at: Timestamp,
    #[serde(default)]
    invitation: Option<InvitationAlert>,
    #[serde(default)]
    phone: Option<NoticePhone>,
    #[serde(default)]
    by: Option<Inviter>,
    #[serde(default)]
    seen_by: Vec<Viewer>,
}

#[derive(Debug, Deserialize)]
struct NoticesFile {
    schema_version: u32,
    notices: Vec<Stored>,
}

/// The home's notices: a view of its activity ([`Record`]), which keeps
/// them in memory at once and writes them, off the path that records.
pub(crate) struct Notices {
    record: Arc<Record>,
}

impl Default for Notices {
    fn default() -> Self {
        Self {
            record: Arc::new(Record::default()),
        }
    }
}

impl Notices {
    /// The whole record, of which the notices are one kind.
    pub(crate) fn activity(&self) -> &Arc<Record> {
        &self.record
    }

    /// Keeps the activity beside `path` ([`ACTIVITY_FILE`]) from now on,
    /// starting from what it holds, and moves in the notices an earlier
    /// version kept in `path`. A `notices.json` this version cannot read
    /// is set aside as `notices.json.damaged` (never silently lost); one
    /// that cannot be read at all (permissions, a disk error) is left
    /// alone.
    pub(crate) fn load(&self, path: PathBuf) {
        self.record.load(path.with_file_name(ACTIVITY_FILE));
        let file = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<NoticesFile>(&bytes) {
                Ok(file) if file.schema_version <= NOTICES_SCHEMA_VERSION => file,
                _ => {
                    tracing::warn!("{NOTICES_FILE} could not be read: set aside");
                    let _ = std::fs::rename(&path, path.with_extension("json.damaged"));
                    return;
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                tracing::warn!("could not read {NOTICES_FILE} ({err}): it is left as it is");
                return;
            }
        };
        let notices = file
            .notices
            .into_iter()
            .map(|stored| OldNotice {
                id: stored.id,
                at: stored.at,
                notice: ActivityNotice {
                    kind: stored.kind,
                    invitation: stored.invitation,
                    phone: stored.phone,
                    by: stored.by,
                },
                seen_by: stored.seen_by,
            })
            .collect();
        self.record.take_notices(notices, path, Timestamp::now());
    }

    /// Writes the activity whenever it changes until `stop` says the Hub
    /// is going ([`Record::keep_saving`]). Runs as one of the Hub's tasks.
    pub(crate) async fn keep_saving(self: Arc<Self>, stop: watch::Receiver<bool>) {
        Arc::clone(&self.record).keep_saving(stop).await;
    }

    /// Writes the activity now ([`Record::save_now`]).
    #[cfg(test)]
    pub(crate) fn save_now(&self) {
        self.record.save_now();
    }

    /// What the record hears from the things, until `stop`
    /// ([`activity::watch`]): one of the Hub's tasks.
    pub(crate) fn watch(
        &self,
        runtime: &Arc<Runtime>,
        stop: watch::Receiver<bool>,
    ) -> impl Future<Output = ()> + Send + 'static {
        activity::watch(Arc::clone(&self.record), Arc::clone(runtime), stop)
    }

    /// Keeps what the link reported, if it is something to keep.
    pub(crate) fn record(&self, event: &LinkEvent, now: Timestamp) {
        let notice = match event {
            LinkEvent::Invitation(InvitationNotice {
                kind,
                invitation,
                phone,
                by,
            }) => ActivityNotice {
                kind: *kind,
                invitation: invitation.clone(),
                phone: phone.as_ref().map(notice_phone),
                by: by.clone(),
            },
            LinkEvent::UsedAway(phone) => ActivityNotice {
                kind: PairingAlertKind::UsedAway,
                invitation: None,
                phone: Some(notice_phone(phone)),
                by: None,
            },
            _ => return,
        };
        self.record.notice(notice, now);
    }

    /// Some of what the link reported was missed (the Hub fell behind):
    /// said so, once until someone has seen it.
    pub(crate) fn record_missed(&self, now: Timestamp) {
        self.record
            .notice_once(PairingAlertKind::NoticesMissed, now);
    }

    /// The notices as `viewer` sees them, newest first.
    fn list(&self, viewer: &Viewer, now: Timestamp) -> NoticeList {
        self.record.notices(viewer, now)
    }

    /// Marks `ids` (every notice when `None`) seen by `viewer` only.
    fn seen(&self, viewer: &Viewer, ids: Option<&[String]>) {
        self.record.notices_seen(viewer, ids);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.list(&Viewer::Panel, Timestamp::now()).notices.len()
    }
}

fn notice_phone(phone: &Phone) -> NoticePhone {
    NoticePhone {
        id: phone.id.clone(),
        name: phone.name.clone(),
    }
}

/// The routes of the module docs, and the activity's (`activity.rs`).
pub(crate) fn routes<S>(notices: Arc<Notices>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let activity = activity::routes(Arc::clone(notices.activity()));
    Router::new()
        .route("/api/v1/notices", get(list))
        .route("/api/v1/notices/seen", post(seen))
        .route_layer(middleware::from_fn(admins_only))
        .with_state(notices)
        .merge(activity)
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

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vesta-notices-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Kept across a restart, marks included, in the activity beside
    /// `notices.json` (`0600`); a damaged file is set aside.
    #[test]
    fn notices_are_kept_in_their_file() {
        let dir = scratch("kept");
        let path = dir.join(NOTICES_FILE);
        let activity = dir.join(ACTIVITY_FILE);
        let now = Timestamp::now();
        let first = Notices::default();
        first.load(path.clone());
        first.record(&invitation(PairingAlertKind::InvitationAnswered), now);
        first.seen(&Viewer::Panel, None);
        first.save_now();
        assert!(
            !path.exists(),
            "nothing is written to notices.json any more"
        );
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
            let mode = std::fs::metadata(&activity).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&activity, b"{ damaged").unwrap();
        std::fs::write(&path, b"{ damaged too").unwrap();
        let damaged = Notices::default();
        damaged.load(path.clone());
        assert_eq!(damaged.len(), 0);
        assert!(activity.with_extension("json.damaged").exists());
        assert!(path.with_extension("json.damaged").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What an earlier version kept in `notices.json` is moved into the
    /// activity: ids, times, who did it and each viewer's marks, so an old
    /// app's "seen" still matches. `notices.json` goes once the activity
    /// is written; a stop in between moves nothing twice.
    #[test]
    fn an_earlier_notices_file_is_moved_in() {
        let dir = scratch("moved");
        let path = dir.join(NOTICES_FILE);
        let now = Timestamp::now();
        let earlier = now
            .checked_sub(std::time::Duration::from_secs(2 * 60 * 60))
            .unwrap();
        let later = now
            .checked_sub(std::time::Duration::from_secs(60 * 60))
            .unwrap();
        let old = serde_json::json!({
            "schema_version": 1,
            "notices": [
                {
                    "id": "old-1",
                    "kind": "invitation_made",
                    "at": earlier.to_string(),
                    "invitation": { "id": "inv", "name": "Sam" },
                    "by": { "by": "panel" },
                    "seen_by": [{ "viewer": "panel" }]
                },
                {
                    "id": "old-2",
                    "kind": "used_away",
                    "at": later.to_string(),
                    "phone": { "id": "p", "name": "Sam's phone" },
                    "seen_by": [{ "viewer": "phone", "id": "admin" }]
                }
            ]
        });
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let admin = Viewer::Phone {
            id: "admin".to_owned(),
        };

        // Moved in, but the Hub stops before writing: nothing is lost.
        let first = Notices::default();
        first.load(path.clone());
        assert!(path.exists());
        // Started again: the same two, never four.
        let notices = Notices::default();
        notices.load(path.clone());
        let list = notices.list(&Viewer::Panel, now).notices;
        let ids: Vec<&str> = list.iter().map(|notice| notice.id.as_str()).collect();
        assert_eq!(ids, ["old-2", "old-1"]);
        assert_eq!(list[1].kind, PairingAlertKind::InvitationMade);
        assert_eq!(list[1].by, Some(Inviter::Panel));
        assert_eq!(list[1].invitation.as_ref().unwrap().name, "Sam");
        assert_eq!(list[0].phone.as_ref().unwrap().name, "Sam's phone");
        assert!(list[1].seen && !list[0].seen, "the panel's marks");
        let list = notices.list(&admin, now).notices;
        assert!(list[0].seen && !list[1].seen, "the admin phone's marks");

        // Written: notices.json is gone, and the activity holds them.
        notices.save_now();
        assert!(!path.exists());
        assert!(dir.join(ACTIVITY_FILE).exists());
        let after = Notices::default();
        after.load(path.clone());
        assert_eq!(after.list(&admin, now), notices.list(&admin, now));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
