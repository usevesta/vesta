//! Tests of the home's activity: every rule of `activity.rs` and
//! `watch.rs`, against made-up things and a made-up clock.

use std::time::{Duration, Instant};

use vesta_core::{CapabilityState, InvitationAlert, PairingAlertKind, Target};

use super::watch::{
    AGAIN_WITHIN, Alive, BATTERY_AGAIN, DROPS, GRACE, LONG, NEEDS_AGAIN, NOT_RUNNING_AFTER,
    START_GRACE, States, Things,
};
use super::*;

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);

fn device(id: &str) -> DeviceId {
    DeviceId::new(id).unwrap()
}

fn thing(id: &str) -> ActivityThing {
    ActivityThing {
        device: device(id),
        endpoint: Some(vesta_core::EndpointId::new("main").unwrap()),
        name: "Front door".to_owned(),
    }
}

fn notice(kind: PairingAlertKind) -> ActivityNotice {
    ActivityNotice {
        kind,
        invitation: Some(InvitationAlert {
            id: "inv".to_owned(),
            name: "Sam".to_owned(),
            reason: None,
        }),
        phone: None,
        by: None,
    }
}

fn phone(id: &str) -> Viewer {
    Viewer::Phone { id: id.to_owned() }
}

fn ago(now: Timestamp, span: Duration) -> Timestamp {
    now.checked_sub(span).unwrap()
}

fn later(now: Timestamp, span: Duration) -> Timestamp {
    now.checked_add(span).unwrap()
}

fn page(record: &Record, viewer: &Viewer, audience: Audience, now: Timestamp) -> ActivityPage {
    record
        .page(viewer, audience, &PageQuery::default(), now)
        .unwrap()
}

fn kinds(page: &ActivityPage) -> Vec<ActivityKind> {
    page.items.iter().map(|item| item.kind).collect()
}

/// A ring is kept at once and calls for someone now; another within a
/// minute of the last counts on the same item; one later is its own.
#[test]
fn a_ring_is_kept_and_counted_within_a_minute() {
    let record = Record::default();
    let now = Timestamp::now();
    record.ring(thing("front_doorbell"), now);
    record.ring(thing("front_doorbell"), later(now, Duration::from_secs(40)));
    // Within a minute of the last ring, not of the first.
    record.ring(thing("front_doorbell"), later(now, Duration::from_secs(90)));
    record.ring(thing("back_doorbell"), later(now, Duration::from_secs(91)));
    let list = page(
        &record,
        &phone("a"),
        Audience::Admin,
        later(now, MINUTE * 2),
    );
    assert_eq!(list.items.len(), 2);
    let front = &list.items[1];
    assert_eq!(front.kind, ActivityKind::Ring);
    assert_eq!(front.weight, ActivityWeight::Now);
    assert_eq!(front.count, Some(3));
    assert_eq!(front.at, now);
    assert_eq!(front.until, Some(later(now, Duration::from_secs(90))));
    assert_eq!(list.items[0].count, None, "a single ring has no count");

    record.ring(thing("front_doorbell"), later(now, MINUTE * 10));
    assert_eq!(record.count_of(ActivityKind::Ring), 3);
}

/// Admins see everything; members all but the notices about running the
/// home; guests nothing; the panel the last day, what is going on, and the
/// notices it has not seen.
#[test]
fn who_sees_what() {
    let record = Record::default();
    let now = Timestamp::now();
    let two_days = ago(now, HOUR * 48);
    record.ring(thing("front_doorbell"), two_days);
    record.notice(notice(PairingAlertKind::InvitationMade), two_days);
    record.stopped_responding(thing("plug"), two_days, 1, two_days);
    record.ring(thing("front_doorbell"), ago(now, HOUR));

    let admin = page(&record, &phone("admin"), Audience::Admin, now);
    assert_eq!(admin.items.len(), 4);
    let member = page(&record, &phone("member"), Audience::Member, now);
    assert_eq!(
        kinds(&member),
        [
            ActivityKind::Ring,
            ActivityKind::NotResponding,
            ActivityKind::Ring
        ]
    );
    let panel = page(&record, &Viewer::Panel, Audience::Panel, now);
    assert_eq!(
        kinds(&panel),
        [
            ActivityKind::Ring,
            ActivityKind::NotResponding,
            ActivityKind::Notice
        ],
        "the ring of two days ago is not shown; the plug is still not \
         responding; the notice is not seen yet"
    );
    record.notices_seen(&Viewer::Panel, None);
    let panel = page(&record, &Viewer::Panel, Audience::Panel, now);
    assert_eq!(
        kinds(&panel),
        [ActivityKind::Ring, ActivityKind::NotResponding]
    );
    record.answered(&device("plug"), ago(now, HOUR * 30));
    let panel = page(&record, &Viewer::Panel, Audience::Panel, now);
    assert_eq!(kinds(&panel), [ActivityKind::Ring]);

    // A guest: refused, never an empty list.
    let guest = Identity {
        kind: IdentityKind::Phone {
            id: "guest".to_owned(),
            away: false,
        },
        role: Role::Guest,
    };
    assert_eq!(Audience::of(&guest, Role::Guest), None);
    assert_eq!(Audience::of(&guest, Role::Member), Some(Audience::Member));
    let panel = Identity {
        kind: IdentityKind::LocalPanel,
        role: Role::Admin,
    };
    assert_eq!(Audience::of(&panel, Role::Admin), Some(Audience::Panel));
    assert_eq!(Viewer::of(&panel), Viewer::Panel);
}

/// An item this viewer may not see is not there for it: not by id, not as
/// a cursor, not to mark.
#[test]
fn what_a_viewer_may_not_see_is_not_there() {
    let record = Record::default();
    let now = Timestamp::now();
    record.notice(notice(PairingAlertKind::InvitationMade), now);
    let id = page(&record, &phone("admin"), Audience::Admin, now).items[0]
        .id
        .clone();
    let member = phone("member");
    assert!(record.item(&id, &member, Audience::Member, now).is_none());
    assert!(
        record
            .item(&id, &phone("admin"), Audience::Admin, now)
            .is_some()
    );
    let query = PageQuery {
        before: Some(id.clone()),
        ..PageQuery::default()
    };
    assert!(
        record
            .page(&member, Audience::Member, &query, now)
            .is_none()
    );
    record.seen(
        &member,
        Audience::Member,
        Marks::Ids(std::slice::from_ref(&id)),
        now,
    );
    record.seen(&member, Audience::Member, Marks::Through(&id), now);
    assert_eq!(record.lock().through(&member), 0);
    assert!(record.lock().items[0].seen_by.is_empty());
}

/// Each viewer has its own marks: marking everything on one phone clears
/// nothing for the panel or another phone; only what is worth knowing (or
/// calls for someone now) counts as unseen.
#[test]
fn each_viewer_has_its_own_marks() {
    let record = Record::default();
    let now = Timestamp::now();
    record.ring(thing("front_doorbell"), now);
    record.stopped_responding(thing("plug"), now, 1, now);
    record.notice(notice(PairingAlertKind::InvitationMade), now);
    let a = phone("a");
    let b = phone("b");
    assert_eq!(page(&record, &a, Audience::Admin, now).unseen, 2);
    assert_eq!(page(&record, &a, Audience::Member, now).unseen, 1);

    record.seen(&a, Audience::Admin, Marks::All, now);
    assert_eq!(page(&record, &a, Audience::Admin, now).unseen, 0);
    assert!(
        page(&record, &a, Audience::Admin, now)
            .items
            .iter()
            .all(|item| item.seen)
    );
    assert_eq!(page(&record, &b, Audience::Admin, now).unseen, 2);
    assert_eq!(
        page(&record, &Viewer::Panel, Audience::Panel, now).unseen,
        2
    );

    // One item at a time.
    let ring = page(&record, &b, Audience::Admin, now)
        .items
        .into_iter()
        .find(|item| item.kind == ActivityKind::Ring)
        .unwrap();
    record.seen(
        &b,
        Audience::Admin,
        Marks::Ids(std::slice::from_ref(&ring.id)),
        now,
    );
    assert_eq!(page(&record, &b, Audience::Admin, now).unseen, 1);
    assert!(
        record
            .item(&ring.id, &b, Audience::Admin, now)
            .unwrap()
            .seen
    );
    assert!(
        !record
            .item(&ring.id, &Viewer::Panel, Audience::Panel, now)
            .unwrap()
            .seen
    );

    // What is recorded later is new again.
    record.ring(thing("front_doorbell"), later(now, MINUTE * 5));
    assert_eq!(
        page(&record, &a, Audience::Admin, later(now, MINUTE * 5)).unseen,
        1
    );
}

/// The old notices route marks the notices only, as it always did.
#[test]
fn the_notices_route_marks_the_notices_only() {
    let record = Record::default();
    let now = Timestamp::now();
    record.ring(thing("front_doorbell"), now);
    record.notice(notice(PairingAlertKind::InvitationMade), now);
    let a = phone("a");
    record.notices_seen(&a, None);
    assert!(
        record
            .notices(&a, now)
            .notices
            .iter()
            .all(|notice| notice.seen)
    );
    let list = page(&record, &a, Audience::Admin, now);
    assert_eq!(list.unseen, 1);
    assert!(
        !list
            .items
            .iter()
            .find(|item| item.kind == ActivityKind::Ring)
            .unwrap()
            .seen
    );
    assert_eq!(record.notices(&a, now).notices.len(), 1, "never the ring");
}

/// Newest first; `before` pages exactly, also through items recorded at
/// the same moment; `kinds` filters; `more` says there is more.
#[test]
fn pages_are_exact() {
    let record = Record::default();
    let now = Timestamp::now();
    for n in 0..5 {
        record.ring(thing(&format!("bell_{n}")), now);
    }
    record.notice(notice(PairingAlertKind::InvitationMade), now);
    let viewer = phone("a");
    let first = record
        .page(
            &viewer,
            Audience::Admin,
            &PageQuery {
                limit: Some(4),
                ..PageQuery::default()
            },
            now,
        )
        .unwrap();
    assert_eq!(first.items.len(), 4);
    assert!(first.more);
    assert_eq!(
        first.items[0].kind,
        ActivityKind::Notice,
        "the newest first"
    );
    let second = record
        .page(
            &viewer,
            Audience::Admin,
            &PageQuery {
                before: Some(first.items[3].id.clone()),
                limit: Some(4),
                kinds: None,
            },
            now,
        )
        .unwrap();
    assert_eq!(second.items.len(), 2);
    assert!(!second.more);
    let mut ids: Vec<String> = first
        .items
        .iter()
        .chain(&second.items)
        .map(|i| i.id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 6, "every item once");

    let rings = record
        .page(
            &viewer,
            Audience::Admin,
            &PageQuery {
                kinds: Some(vec![ActivityKind::Ring]),
                ..PageQuery::default()
            },
            now,
        )
        .unwrap();
    assert_eq!(rings.items.len(), 5);
    let unknown = record.page(
        &viewer,
        Audience::Admin,
        &PageQuery {
            before: Some("gone".to_owned()),
            ..PageQuery::default()
        },
        now,
    );
    assert!(unknown.is_none(), "read the list again from the top");
}

/// What the query string may say.
#[test]
fn the_query_is_read_strictly() {
    let query = page_query(Some("before=abc&limit=10&kinds=ring%2Cnotice,flood")).unwrap();
    assert_eq!(query.before.as_deref(), Some("abc"));
    assert_eq!(query.limit, Some(10));
    assert_eq!(
        query.kinds,
        Some(vec![ActivityKind::Ring, ActivityKind::Notice])
    );
    assert!(page_query(None).is_some());
    assert!(page_query(Some("")).is_some());
    assert!(page_query(Some("limit=0")).is_none());
    assert!(page_query(Some("limit=101")).is_none());
    assert!(page_query(Some("limit=ten")).is_none());
    assert!(page_query(Some("limit=5&limit=6")).is_none());
    assert!(
        page_query(Some("viewer=panel")).is_none(),
        "nobody says who looks"
    );
}

/// The routes members may use, and nothing else under the activity.
#[test]
fn the_household_may_read_and_mark() {
    assert!(for_the_household(&Method::GET, "/api/v1/activity"));
    assert!(for_the_household(&Method::GET, "/api/v1/activity/{id}"));
    assert!(for_the_household(&Method::POST, "/api/v1/activity/seen"));
    assert!(!for_the_household(&Method::POST, "/api/v1/activity"));
    assert!(!for_the_household(&Method::DELETE, "/api/v1/activity"));
    assert!(!for_the_household(&Method::GET, "/api/v1/activity/seen/x"));
}

/// Each thing has its share: a doorbell ringing all month pushes out its
/// own oldest rings, never another thing's items or the notices.
#[test]
fn a_flood_pushes_out_only_its_own() {
    let record = Record::default();
    let now = Timestamp::now();
    record.stopped_responding(thing("plug"), now, 1, now);
    record.notice(notice(PairingAlertKind::InvitationLetIn), now);
    for n in 0..(THING_SHARE + 50) {
        // Two minutes apart: each its own ring.
        let at = later(now, MINUTE * 2 * u32::try_from(n).unwrap());
        record.ring(thing("front_doorbell"), at);
    }
    assert_eq!(record.count_of(ActivityKind::Ring), THING_SHARE);
    assert_eq!(record.count_of(ActivityKind::NotResponding), 1);
    assert_eq!(record.count_of(ActivityKind::Notice), 1);
    // The oldest rings went.
    let inner = record.lock();
    let oldest_ring = inner
        .items
        .iter()
        .filter(|item| item.kind == ActivityKind::Ring)
        .map(|item| item.at)
        .min()
        .unwrap();
    assert_eq!(oldest_ring, later(now, MINUTE * 2 * 50));
}

/// Past [`MAX_ITEMS`] in all, the oldest go, never the kept kinds.
#[test]
fn the_record_is_capped_in_all() {
    let record = Record::default();
    let now = Timestamp::now();
    record.missed(now);
    let mut n = 0u32;
    'things: for bell in 0.. {
        for _ in 0..THING_SHARE {
            if record.len() >= MAX_ITEMS + 10 || n > 3 * u32::try_from(MAX_ITEMS).unwrap() {
                break 'things;
            }
            n += 1;
            record.ring(thing(&format!("bell_{bell}")), later(now, MINUTE * 2 * n));
        }
    }
    assert_eq!(record.len(), MAX_ITEMS);
    assert_eq!(record.count_of(ActivityKind::ActivityMissed), 1);
}

/// 30 days, whatever anyone marks; a kept kind the panel has not seen
/// stays longer; what is still going on stays.
#[test]
fn thirty_days() {
    let record = Record::default();
    let now = Timestamp::now();
    let long_ago = ago(now, Duration::from_secs(31 * 24 * 60 * 60));
    record.ring(thing("front_doorbell"), long_ago);
    record.missed(long_ago);
    record.stopped_responding(thing("plug"), long_ago, 1, long_ago);
    record.prune_now(now);
    assert_eq!(record.count_of(ActivityKind::Ring), 0);
    assert_eq!(
        record.count_of(ActivityKind::ActivityMissed),
        1,
        "the panel has not seen it"
    );
    assert_eq!(
        record.count_of(ActivityKind::NotResponding),
        1,
        "still going on"
    );
    record.answered(
        &device("plug"),
        ago(now, Duration::from_secs(30 * 24 * 60 * 60 + 60)),
    );
    // "Seen" on the panel covers what it showed: the missed item is a
    // month old, so it did not show it, and it stays, up to 90 days.
    record.seen(&Viewer::Panel, Audience::Panel, Marks::All, now);
    record.prune_now(now);
    assert_eq!(kinds_kept(&record), [ActivityKind::ActivityMissed]);
    record.prune_now(later(long_ago, KEPT_AT_MOST + MINUTE));
    assert_eq!(record.len(), 0);

    // One the panel showed and marked goes with its 30 days.
    let record = Record::default();
    record.missed(ago(now, HOUR));
    record.seen(&Viewer::Panel, Audience::Panel, Marks::All, now);
    record.prune_now(later(now, Duration::from_secs(31 * 24 * 60 * 60)));
    assert_eq!(record.len(), 0);
}

fn kinds_kept(record: &Record) -> Vec<ActivityKind> {
    record.lock().items.iter().map(|item| item.kind).collect()
}

/// A clock that jumps ahead cannot empty the record: between two looks
/// nothing goes for its age, and after the look for a day.
#[test]
fn a_clock_that_jumps_ahead_holds_removal_for_a_day() {
    let record = Record::default();
    let now = Timestamp::now();
    let steady = Instant::now();
    record.look_at_clock(now, steady);
    record.ring(thing("front_doorbell"), now);
    let jumped = later(now, Duration::from_secs(40 * 24 * 60 * 60));
    // A page asked for before the watcher's next look.
    page(&record, &phone("a"), Audience::Admin, jumped);
    assert_eq!(record.count_of(ActivityKind::Ring), 1);
    // The look: held for a day.
    record.look_at_clock(jumped, steady + Duration::from_secs(15));
    assert_eq!(record.count_of(ActivityKind::Ring), 1);
    record.look_at_clock(later(jumped, HOUR * 23), steady + HOUR * 23);
    assert_eq!(record.count_of(ActivityKind::Ring), 1);
    record.look_at_clock(later(jumped, HOUR * 25), steady + HOUR * 25);
    assert_eq!(record.count_of(ActivityKind::Ring), 0);
}

/// A clock that keeps time removes on time.
#[test]
fn a_clock_that_keeps_time_removes_on_time() {
    let record = Record::default();
    let now = Timestamp::now();
    let steady = Instant::now();
    record.look_at_clock(now, steady);
    record.ring(thing("front_doorbell"), now);
    let mut wall = now;
    let mut at = steady;
    for _ in 0..(31 * 2) {
        wall = later(wall, HOUR * 12);
        at += HOUR * 12;
        record.look_at_clock(wall, at);
    }
    assert_eq!(record.count_of(ActivityKind::Ring), 0);
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "vesta-activity-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Kept across a restart with each viewer's marks, `0600`; an item of a
/// kind a newer version wrote is skipped; a damaged file is set aside.
#[test]
fn the_record_is_kept_in_its_file() {
    let dir = scratch("file");
    let path = dir.join(ACTIVITY_FILE);
    let now = Timestamp::now();
    let first = Record::default();
    first.load(path.clone());
    first.ring(thing("front_doorbell"), now);
    first.seen(&phone("a"), Audience::Admin, Marks::All, now);
    first.save_now();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let again = Record::default();
    again.load(path.clone());
    let list = page(&again, &phone("a"), Audience::Admin, now);
    assert_eq!(list.items.len(), 1);
    assert!(list.items[0].seen);
    assert!(!page(&again, &phone("b"), Audience::Admin, now).items[0].seen);
    // Numbering goes on: the next item is new to `a`.
    again.ring(thing("back_doorbell"), now);
    assert_eq!(page(&again, &phone("a"), Audience::Admin, now).unseen, 1);

    // A newer version's kind.
    let mut file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut newer = file["items"][0].clone();
    newer["kind"] = "opening".into();
    newer["id"] = "newer".into();
    file["items"].as_array_mut().unwrap().push(newer);
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let skipped = Record::default();
    skipped.load(path.clone());
    assert_eq!(skipped.len(), 1);

    std::fs::write(&path, b"{ damaged").unwrap();
    let damaged = Record::default();
    damaged.load(path.clone());
    assert_eq!(damaged.len(), 0);
    assert!(path.with_extension("json.damaged").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file written more than a day ago (the Hub was off, or the clock set
/// wrong at start) holds removal by age for a day.
#[test]
fn a_hub_off_for_long_holds_removal_for_a_day() {
    let dir = scratch("off");
    let path = dir.join(ACTIVITY_FILE);
    let now = Timestamp::now();
    let first = Record::default();
    first.load(path.clone());
    // 29 and a half days old; written two days ago.
    first.ring(thing("front_doorbell"), ago(now, HOUR * (29 * 24 + 12)));
    first.save_now();
    let mut file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["saved_at"] = ago(now, HOUR * 48).to_string().into();
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let again = Record::default();
    again.load(path.clone());
    again.prune_now(later(now, HOUR * 13));
    assert_eq!(again.len(), 1, "30 days old, but held");
    again.prune_now(later(now, HOUR * 25));
    assert_eq!(again.len(), 0);

    // Written just now: no hold.
    let fresh = Record::default();
    fresh.load(dir.join("other.json"));
    fresh.ring(thing("front_doorbell"), ago(now, HOUR * (29 * 24 + 12)));
    fresh.save_now();
    let fresh = Record::default();
    fresh.load(dir.join("other.json"));
    fresh.prune_now(later(now, HOUR * 13));
    assert_eq!(fresh.len(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a WebSocket session is told, as its viewer sees it.
#[test]
fn updates_are_told_as_each_viewer_sees_them() {
    let record = Record::default();
    let now = Timestamp::now();
    let mut updates = record.subscribe();
    record.notice(notice(PairingAlertKind::InvitationMade), now);
    let added = updates.try_recv().unwrap();
    let admin = record
        .update_for(&phone("a"), Audience::Admin, &added, now)
        .unwrap();
    assert_eq!(admin.change, ActivityChange::Added);
    assert_eq!(admin.unseen, 1);
    assert!(
        record
            .update_for(&phone("m"), Audience::Member, &added, now)
            .is_none()
    );

    record.seen(&phone("a"), Audience::Admin, Marks::All, now);
    let seen = updates.try_recv().unwrap();
    let told = record
        .update_for(&phone("a"), Audience::Admin, &seen, now)
        .unwrap();
    assert_eq!(
        (told.change, told.item, told.unseen),
        (ActivityChange::Seen, None, 0)
    );
    assert!(
        record
            .update_for(&phone("b"), Audience::Admin, &seen, now)
            .is_none()
    );

    record.ring(thing("front_doorbell"), now);
    let _ = updates.try_recv().unwrap();
    record.ring(thing("front_doorbell"), later(now, Duration::from_secs(5)));
    let changed = updates.try_recv().unwrap();
    let told = record
        .update_for(&phone("m"), Audience::Member, &changed, now)
        .unwrap();
    assert_eq!(told.change, ActivityChange::Changed);
    assert_eq!(told.item.unwrap().count, Some(2));
}

fn namer(device: &DeviceId, endpoint: Option<&vesta_core::EndpointId>) -> ActivityThing {
    ActivityThing {
        device: device.clone(),
        endpoint: endpoint.cloned(),
        name: "Plug".to_owned(),
    }
}

struct Watching {
    record: Record,
    things: Things,
    wall: Timestamp,
    steady: tokio::time::Instant,
    plug: DeviceId,
}

impl Watching {
    fn new() -> Self {
        let mut watching = Self {
            record: Record::default(),
            things: Things::default(),
            wall: Timestamp::now(),
            steady: tokio::time::Instant::now(),
            plug: device("plug"),
        };
        let present = [(watching.plug.clone(), true)];
        watching.things.look(
            &present,
            &watching.record,
            &namer,
            watching.wall,
            watching.steady,
        );
        watching.set(true);
        watching
    }

    fn pass(&mut self, span: Duration) {
        self.wall = later(self.wall, span);
        self.steady += span;
        let present = [(self.plug.clone(), true)];
        self.things
            .tick(&self.record, &namer, &present, self.wall, self.steady);
    }

    fn set(&mut self, online: bool) {
        let plug = self.plug.clone();
        self.things
            .availability(&self.record, &namer, &plug, online, self.wall, self.steady);
    }

    fn items(&self) -> Vec<ActivityItem> {
        page(&self.record, &phone("a"), Audience::Admin, self.wall).items
    }
}

/// A blip records nothing; not answering for two minutes is kept, as
/// recorded only; answering again ends it.
#[test]
fn a_thing_that_stops_responding() {
    let mut watching = Watching::new();
    watching.set(false);
    watching.pass(MINUTE);
    watching.set(true);
    watching.pass(MINUTE);
    assert!(watching.items().is_empty(), "a blip");

    watching.set(false);
    let stopped = watching.wall;
    watching.pass(GRACE);
    let items = watching.items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, ActivityKind::NotResponding);
    assert_eq!(items[0].weight, ActivityWeight::Recorded);
    assert_eq!(items[0].until, None);
    assert_eq!(items[0].count, Some(2), "the blip counts too");
    let _ = stopped;
    watching.pass(MINUTE);
    watching.set(true);
    let items = watching.items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].until, Some(watching.wall));
}

/// Stopping again within an hour of answering counts on the same item;
/// later, a new one.
#[test]
fn stopping_again_counts_on_the_same_item() {
    let mut watching = Watching::new();
    watching.set(false);
    watching.pass(GRACE);
    watching.set(true);
    watching.pass(MINUTE * 10);
    watching.set(false);
    let items = watching.items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].count, Some(2));
    assert_eq!(items[0].until, None, "going on again");
    watching.set(true);
    watching.pass(AGAIN_WITHIN + MINUTE);
    watching.set(false);
    watching.pass(GRACE);
    assert_eq!(watching.items().len(), 2);
}

/// Three stops within an hour are kept, however short.
#[test]
fn three_short_stops_are_kept() {
    let mut watching = Watching::new();
    for _ in 0..DROPS {
        watching.set(false);
        watching.pass(Duration::from_secs(10));
        watching.set(true);
        watching.pass(MINUTE * 5);
    }
    let items = watching.items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].count, Some(3));
    assert!(items[0].until.is_some(), "it answers again");
}

/// Not answering for half an hour straight is worth knowing: it counts as
/// unseen from then.
#[test]
fn not_answering_for_long_is_worth_knowing() {
    let mut watching = Watching::new();
    watching.set(false);
    watching.pass(GRACE);
    assert_eq!(
        page(
            &watching.record,
            &phone("a"),
            Audience::Admin,
            watching.wall
        )
        .unseen,
        0
    );
    watching.pass(LONG);
    assert_eq!(watching.items()[0].weight, ActivityWeight::WorthKnowing);
    assert_eq!(
        page(
            &watching.record,
            &phone("a"),
            Audience::Admin,
            watching.wall
        )
        .unseen,
        1
    );
}

/// A thing that never answers is kept five minutes after it was first
/// heard of; one that leaves the home ends what was going on.
#[test]
fn a_thing_that_never_answers_and_one_that_leaves() {
    let record = Record::default();
    let mut things = Things::default();
    let mut wall = Timestamp::now();
    let mut steady = tokio::time::Instant::now();
    let started = wall;
    let present = [(device("plug"), false)];
    things.tick(&record, &namer, &present, wall, steady);
    wall = later(wall, START_GRACE - MINUTE);
    steady += START_GRACE - MINUTE;
    things.tick(&record, &namer, &present, wall, steady);
    assert_eq!(record.len(), 0);
    wall = later(wall, MINUTE);
    steady += MINUTE;
    things.tick(&record, &namer, &present, wall, steady);
    let items = page(&record, &phone("a"), Audience::Admin, wall).items;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].at, started);
    things.tick(&record, &namer, &[], wall, steady);
    let items = page(&record, &phone("a"), Audience::Admin, wall).items;
    assert_eq!(items[0].until, Some(wall));
}

/// Lights, plugs, switches and fans keep no history of not responding (a
/// wall switch turns them off); anything else with them does.
#[test]
fn what_a_wall_switch_turns_off_keeps_no_history() {
    use super::watch::keeps_history;
    use vesta_core::EndpointType;
    assert!(!keeps_history(&[EndpointType::Light]));
    assert!(!keeps_history(&[EndpointType::Fan, EndpointType::Light]));
    assert!(!keeps_history(&[
        EndpointType::Outlet,
        EndpointType::Switch
    ]));
    assert!(keeps_history(&[EndpointType::Doorbell]));
    assert!(keeps_history(&[EndpointType::Light, EndpointType::Lock]));

    // One the watcher does not follow records nothing, however it flaps.
    let record = Record::default();
    let mut things = Things::default();
    let wall = Timestamp::now();
    let steady = tokio::time::Instant::now();
    things.look(&[], &record, &namer, wall, steady);
    for _ in 0..5 {
        things.availability(&record, &namer, &device("lamp"), true, wall, steady);
        things.availability(&record, &namer, &device("lamp"), false, wall, steady);
    }
    things.tick(&record, &namer, &[], later(wall, HOUR), steady + HOUR);
    assert_eq!(record.len(), 0);
}

/// "Seen" up to what the screen showed: what came after stays new.
#[test]
fn seen_through_what_the_screen_showed() {
    let record = Record::default();
    let now = Timestamp::now();
    record.ring(thing("front_doorbell"), now);
    let shown = page(&record, &phone("a"), Audience::Admin, now).items[0]
        .id
        .clone();
    record.ring(thing("back_doorbell"), now);
    record.seen(&phone("a"), Audience::Admin, Marks::Through(&shown), now);
    let list = page(&record, &phone("a"), Audience::Admin, now);
    assert_eq!(list.unseen, 1);
    assert!(!list.items[0].seen && list.items[1].seen);
    // Marking through an older item moves nothing back.
    record.seen(&phone("a"), Audience::Admin, Marks::All, now);
    record.seen(&phone("a"), Audience::Admin, Marks::Through(&shown), now);
    assert_eq!(page(&record, &phone("a"), Audience::Admin, now).unseen, 0);
}

/// Only those who could see what went are told to read the list again:
/// a member never learns that a notice went.
#[test]
fn only_those_who_saw_it_hear_that_it_went() {
    let record = Record::default();
    let now = Timestamp::now();
    let long_ago = ago(now, Duration::from_secs(31 * 24 * 60 * 60));
    record.notice(notice(PairingAlertKind::InvitationMade), long_ago);
    let mut updates = record.subscribe();
    record.prune_now(now);
    let removed = updates.try_recv().unwrap();
    assert!(matches!(removed, Update::Reload(_)));
    let admin = record
        .update_for(&phone("a"), Audience::Admin, &removed, now)
        .unwrap();
    assert_eq!(admin.change, ActivityChange::Reload);
    assert!(
        record
            .update_for(&phone("m"), Audience::Member, &removed, now)
            .is_none()
    );

    record.ring(thing("front_doorbell"), long_ago);
    let _ = updates.try_recv();
    record.prune_now(now);
    let removed = updates.try_recv().unwrap();
    assert!(
        record
            .update_for(&phone("m"), Audience::Member, &removed, now)
            .is_some()
    );
}

/// A count or an end alone is written lazily; anything added or marked
/// soon.
#[test]
fn counts_are_written_lazily() {
    let record = Record::default();
    let now = Timestamp::now();
    let mut changes = record.changes.subscribe();
    let mut urgent = record.urgent.subscribe();
    record.ring(thing("front_doorbell"), now);
    assert!(changes.has_changed().unwrap() && urgent.has_changed().unwrap());
    changes.borrow_and_update();
    urgent.borrow_and_update();
    record.ring(thing("front_doorbell"), later(now, Duration::from_secs(5)));
    assert!(changes.has_changed().unwrap());
    assert!(!urgent.has_changed().unwrap(), "a count waits");
    record.seen(&phone("a"), Audience::Admin, Marks::All, now);
    assert!(urgent.has_changed().unwrap());
}

/// What a power cut or an old damage left beside the file is removed at
/// start; a damaged file set aside today is not.
#[test]
fn leftovers_are_removed_at_start() {
    let dir = scratch("leftovers");
    let path = dir.join(ACTIVITY_FILE);
    let temp = dir.join(".activity.json.tmp-12345");
    std::fs::write(&temp, b"{}").unwrap();
    let damaged = dir.join("activity.json.damaged");
    std::fs::write(&damaged, b"{").unwrap();
    let other = dir.join("config.json");
    std::fs::write(&other, b"{}").unwrap();
    Record::default().load(path);
    assert!(!temp.exists());
    assert!(damaged.exists(), "set aside today: kept for now");
    assert!(other.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

// Step 3: what a thing says about itself, and VESTA not running.

fn part(id: &str) -> Target {
    Target::new(device(id), EndpointId::new("main").unwrap())
}

fn named(device: &DeviceId, endpoint: Option<&EndpointId>) -> ActivityThing {
    ActivityThing {
        device: device.clone(),
        endpoint: endpoint.cloned(),
        name: "Hall thing".to_owned(),
    }
}

fn battery(percent: u8, low: bool) -> CapabilityState {
    CapabilityState::Battery(vesta_core::BatteryState {
        percent: Percent::new(percent).unwrap(),
        low,
    })
}

fn lock(state: vesta_core::LockStatus) -> CapabilityState {
    CapabilityState::Lock(vesta_core::LockState { lock_state: state })
}

fn robot(status: vesta_core::RobotVacuumStatus) -> CapabilityState {
    CapabilityState::RobotVacuum(vesta_core::RobotVacuumState {
        status,
        cleaned_area_m2: Some(41.6),
        cleaning_duration_s: Some(50 * 60 + 40),
    })
}

fn charger(status: vesta_core::EvChargerStatus, energy_wh: f64) -> CapabilityState {
    CapabilityState::EvCharger(vesta_core::EvChargerState {
        status,
        waiting_for: None,
        power_w: 0.0,
        session_energy_wh: energy_wh,
        session_duration_s: None,
        current_a: 0.0,
        auto_current: None,
        phase_current_a: None,
        min_current_a: None,
        max_current_a: None,
        mode: None,
        locked: None,
        schedule_enabled: None,
        charging_schedule: None,
    })
}

fn items_of(record: &Record, kind: ActivityKind, now: Timestamp) -> Vec<ActivityItem> {
    page(record, &phone("a"), Audience::Admin, now)
        .items
        .into_iter()
        .filter(|item| item.kind == kind)
        .collect()
}

/// A battery turning low is worth knowing, once while it stays low; it
/// ends when it is no longer low; low again within a day counts on the
/// same item, later it is a new one.
#[test]
fn a_low_battery_is_kept_until_it_is_not() {
    let record = Record::default();
    let mut states = States::default();
    let now = Timestamp::now();
    let sensor = part("hall_sensor");
    states.observe(&record, &named, &sensor, &battery(40, false), now);
    assert_eq!(record.len(), 0);
    states.observe(&record, &named, &sensor, &battery(9, true), now);
    states.observe(
        &record,
        &named,
        &sensor,
        &battery(8, true),
        later(now, MINUTE),
    );
    let items = items_of(&record, ActivityKind::BatteryLow, later(now, MINUTE));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].weight, ActivityWeight::WorthKnowing);
    assert_eq!(items[0].battery, Some(Percent::new(9).unwrap()));
    assert_eq!(items[0].until, None);
    let thing = items[0].thing.as_ref().unwrap();
    assert_eq!(thing.name, "Hall thing");
    assert_eq!(
        thing.endpoint.as_ref().map(EndpointId::as_str),
        Some("main")
    );
    // Going on, so the panel shows it past its 24 hours.
    let days = later(now, HOUR * 30);
    assert_eq!(
        kinds(&page(&record, &Viewer::Panel, Audience::Panel, days)),
        [ActivityKind::BatteryLow]
    );

    let changed = later(now, HOUR * 31);
    states.observe(&record, &named, &sensor, &battery(100, false), changed);
    assert_eq!(
        items_of(&record, ActivityKind::BatteryLow, changed)[0].until,
        Some(changed)
    );
    assert!(
        page(
            &record,
            &Viewer::Panel,
            Audience::Panel,
            later(changed, HOUR * 25)
        )
        .items
        .is_empty()
    );

    // Low again within a day: the same item, counted, going on again.
    let again = later(changed, BATTERY_AGAIN - HOUR);
    states.observe(&record, &named, &sensor, &battery(9, true), again);
    let items = items_of(&record, ActivityKind::BatteryLow, again);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].count, Some(2));
    assert_eq!(items[0].until, None);

    // Past a day after it was changed: a new item.
    let next = later(again, HOUR);
    states.observe(&record, &named, &sensor, &battery(100, false), next);
    let much_later = later(next, BATTERY_AGAIN + MINUTE);
    states.observe(&record, &named, &sensor, &battery(9, true), much_later);
    assert_eq!(
        items_of(&record, ActivityKind::BatteryLow, much_later).len(),
        2
    );
}

/// A jammed lock, a robot or a charger in error: worth knowing, until it
/// recovers; again within an hour is the same item. An unknown lock
/// state says nothing.
#[test]
fn a_thing_that_needs_help_is_kept_until_it_recovers() {
    use vesta_core::{EvChargerStatus, LockStatus, RobotVacuumStatus};
    let record = Record::default();
    let mut states = States::default();
    let now = Timestamp::now();
    let door = part("front_lock");
    states.observe(&record, &named, &door, &lock(LockStatus::Jammed), now);
    states.observe(
        &record,
        &named,
        &door,
        &lock(LockStatus::Unknown),
        later(now, MINUTE),
    );
    states.observe(
        &record,
        &named,
        &door,
        &lock(LockStatus::Jammed),
        later(now, MINUTE * 2),
    );
    let items = items_of(
        &record,
        ActivityKind::NeedsAttention,
        later(now, MINUTE * 2),
    );
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].needs, Some(ActivityNeed::Jammed));
    assert_eq!(items[0].weight, ActivityWeight::WorthKnowing);
    let fixed = later(now, MINUTE * 3);
    states.observe(&record, &named, &door, &lock(LockStatus::Locked), fixed);
    assert_eq!(
        items_of(&record, ActivityKind::NeedsAttention, fixed)[0].until,
        Some(fixed)
    );
    let again = later(fixed, NEEDS_AGAIN - MINUTE);
    states.observe(&record, &named, &door, &lock(LockStatus::Jammed), again);
    let items = items_of(&record, ActivityKind::NeedsAttention, again);
    assert_eq!((items.len(), items[0].count), (1, Some(2)));

    states.observe(
        &record,
        &named,
        &part("robot"),
        &robot(RobotVacuumStatus::Error),
        now,
    );
    states.observe(
        &record,
        &named,
        &part("garage_charger"),
        &charger(EvChargerStatus::Error, 0.0),
        now,
    );
    let items = items_of(&record, ActivityKind::NeedsAttention, again);
    assert_eq!(items.len(), 3);
    assert!(
        items[..2]
            .iter()
            .all(|item| item.needs == Some(ActivityNeed::Error))
    );
    states.observe(
        &record,
        &named,
        &part("robot"),
        &robot(RobotVacuumStatus::Docked),
        again,
    );
    let robot_item = items_of(&record, ActivityKind::NeedsAttention, again)
        .into_iter()
        .find(|item| item.thing.as_ref().unwrap().device.as_str() == "robot")
        .unwrap();
    assert_eq!(robot_item.until, Some(again));
}

/// The car finished charging: once per plug-in, in whole kWh, its time
/// to the hour; a top-up before it is unplugged adds nothing.
#[test]
fn a_finished_charge_is_kept_once_per_plug_in() {
    use vesta_core::EvChargerStatus::{Charging, Connected, Disconnected, Paused};
    let record = Record::default();
    let mut states = States::default();
    let charger_part = part("garage_charger");
    let now = Timestamp::from_second(1_800_000_000 + 37 * 60 + 12).unwrap();
    let mut at = now;
    let mut step = |status, wh| {
        at = later(at, MINUTE);
        states.observe(&record, &named, &charger_part, &charger(status, wh), at);
    };
    step(Disconnected, 0.0);
    step(Connected, 0.0);
    step(Charging, 2_000.0);
    // Paused and back: not finished.
    step(Paused, 6_000.0);
    step(Charging, 6_000.0);
    step(Connected, 12_640.0);
    // A top-up.
    step(Charging, 12_800.0);
    step(Connected, 13_900.0);
    let items = items_of(&record, ActivityKind::ChargeFinished, later(now, HOUR));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].charge, Some(ActivityCharge { energy_kwh: 13 }));
    assert_eq!(items[0].weight, ActivityWeight::Recorded);
    assert_eq!(items[0].at.as_second() % 3600, 0, "to the hour");
    assert!(items[0].at <= now);
    // Unplugged, plugged in again: a new one.
    step(Disconnected, 0.0);
    step(Connected, 0.0);
    step(Charging, 400.0);
    step(Connected, 400.0);
    let items = items_of(&record, ActivityKind::ChargeFinished, later(now, HOUR));
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].charge, Some(ActivityCharge { energy_kwh: 0 }));

    // Locked mid-charge (a charger reports `connected` then): not finished.
    let locked = |status| {
        let mut state = charger(status, 3_000.0);
        if let CapabilityState::EvCharger(charger) = &mut state {
            charger.locked = Some(true);
        }
        state
    };
    let other = part("drive_charger");
    states.observe(&record, &named, &other, &charger(Charging, 3_000.0), now);
    states.observe(
        &record,
        &named,
        &other,
        &locked(Connected),
        later(now, MINUTE),
    );
    assert_eq!(record.count_of(ActivityKind::ChargeFinished), 2);
}

/// The robot back on its base after cleaning, with what it reported in
/// whole numbers; on its base again without cleaning adds nothing.
#[test]
fn a_finished_cleaning_is_kept_once() {
    use vesta_core::RobotVacuumStatus::{Charging, Cleaning, Docked, Idle, Returning};
    let record = Record::default();
    let mut states = States::default();
    let robot_part = part("robot");
    let now = Timestamp::now();
    for (minute, status) in [Docked, Cleaning, Returning, Charging, Docked, Idle, Docked]
        .into_iter()
        .enumerate()
    {
        let at = later(now, MINUTE * u32::try_from(minute).unwrap());
        states.observe(&record, &named, &robot_part, &robot(status), at);
    }
    let items = items_of(&record, ActivityKind::CleaningFinished, later(now, HOUR));
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].cleaning,
        Some(ActivityCleaning {
            area_m2: Some(42),
            minutes: Some(51),
        })
    );
    assert_eq!(items[0].weight, ActivityWeight::Recorded);
}

/// At start, what each part says is read from the snapshot: a battery
/// already low is kept once, however many times the Hub starts.
#[test]
fn states_are_read_at_start() {
    let record = Record::default();
    let now = Timestamp::now();
    let mut sensor: vesta_core::Device = serde_json::from_value(serde_json::json!({
        "id": "hall_sensor", "name": "Hall sensor", "online": true,
        "endpoints": [{ "id": "main", "name": "Hall sensor", "type": "sensor",
            "capabilities": { "battery": { "state": { "percent": 7, "low": true } } } }]
    }))
    .unwrap();
    States::default().look(std::slice::from_ref(&sensor), &record, &named, now);
    States::default().look(
        std::slice::from_ref(&sensor),
        &record,
        &named,
        later(now, MINUTE),
    );
    assert_eq!(record.count_of(ActivityKind::BatteryLow), 1);
    sensor.endpoints[0].capabilities.battery = None;
    States::default().look(&[sensor], &record, &named, later(now, MINUTE * 2));
    assert_eq!(record.count_of(ActivityKind::BatteryLow), 1);
}

/// Who sees the new kinds: members and admins all of them (a guest
/// nothing, whatever the kind: `who_sees_what`); the panel the last 24
/// hours and what is still going on.
#[test]
fn the_new_kinds_are_for_the_household() {
    use vesta_core::EvChargerStatus::{Charging, Connected};
    let record = Record::default();
    let mut states = States::default();
    let now = Timestamp::now();
    let earlier = ago(now, HOUR * 30);
    let charger_part = part("garage_charger");
    states.observe(
        &record,
        &named,
        &charger_part,
        &charger(Charging, 1.0),
        earlier,
    );
    states.observe(
        &record,
        &named,
        &charger_part,
        &charger(Connected, 9_000.0),
        earlier,
    );
    states.observe(
        &record,
        &named,
        &part("hall_sensor"),
        &battery(5, true),
        earlier,
    );
    record.not_running(ago(now, HOUR), ago(now, MINUTE), now);
    let member = page(&record, &phone("m"), Audience::Member, now);
    assert_eq!(
        kinds(&member),
        [
            ActivityKind::NotRunning,
            ActivityKind::BatteryLow,
            ActivityKind::ChargeFinished
        ]
    );
    assert_eq!(member.unseen, 2);
    assert_eq!(
        kinds(&page(&record, &Viewer::Panel, Audience::Panel, now)),
        [ActivityKind::NotRunning, ActivityKind::BatteryLow]
    );
}

/// VESTA not running: kept at start from the heartbeat when the gap is
/// five minutes or more; not when shorter, when the file is missing or
/// damaged, or when the clock is behind it. The heartbeat is `0600` and
/// holds only a time.
#[tokio::test]
async fn not_running_is_kept_from_the_heartbeat() {
    let dir = scratch("alive");
    let path = dir.join(ALIVE_FILE);
    let now = Timestamp::now();
    let mut alive = Alive::new(path.clone());
    let record = Record::default();
    alive.check(&record, now);
    assert_eq!(record.len(), 0, "no heartbeat yet");

    alive.beat(ago(now, NOT_RUNNING_AFTER - MINUTE)).await;
    alive.check(&record, now);
    assert_eq!(record.len(), 0, "a short restart");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file.as_object().unwrap().len(), 1, "only a time: {file}");

    let off_since = ago(now, HOUR * 3);
    alive.beat(off_since).await;
    alive.check(&record, now);
    let items = items_of(&record, ActivityKind::NotRunning, now);
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].at, items[0].until), (off_since, Some(now)));
    assert_eq!(items[0].weight, ActivityWeight::WorthKnowing);
    assert!(items[0].thing.is_none());

    // A clock behind the heartbeat is not sure: nothing kept.
    alive.beat(later(now, HOUR)).await;
    alive.check(&record, now);
    std::fs::write(&path, b"{ damaged").unwrap();
    alive.check(&record, later(now, HOUR * 5));
    assert_eq!(record.count_of(ActivityKind::NotRunning), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The new kinds' fields are kept across a restart.
#[test]
fn the_new_kinds_are_kept_in_the_file() {
    use vesta_core::RobotVacuumStatus::{Cleaning, Docked};
    let dir = scratch("kinds");
    let path = dir.join(ACTIVITY_FILE);
    let now = Timestamp::now();
    let first = Record::default();
    first.load(path.clone());
    let mut states = States::default();
    states.observe(&first, &named, &part("hall_sensor"), &battery(6, true), now);
    states.observe(&first, &named, &part("robot"), &robot(Cleaning), now);
    states.observe(&first, &named, &part("robot"), &robot(Docked), now);
    first.not_running(ago(now, HOUR), ago(now, MINUTE), now);
    first.save_now();
    let before = page(&first, &phone("a"), Audience::Admin, now);
    let again = Record::default();
    again.load(path.clone());
    assert_eq!(page(&again, &phone("a"), Audience::Admin, now), before);
    let _ = std::fs::remove_dir_all(&dir);
}

// The adversarial review of #96.

/// A kept notice older than a day that the panel has not seen is shown
/// there; the panel's "Seen" covers it (it was shown), so it goes with its
/// 30 days, not 90.
#[test]
fn the_panel_marks_the_old_notices_it_showed() {
    let now = Timestamp::now();
    for marks in ["all", "through"] {
        let record = Record::default();
        record.notice(
            notice(PairingAlertKind::InvitationLetIn),
            ago(now, HOUR * 48),
        );
        let shown = page(&record, &Viewer::Panel, Audience::Panel, now);
        assert_eq!(kinds(&shown), [ActivityKind::Notice]);
        let id = shown.items[0].id.clone();
        let marks = match marks {
            "all" => Marks::All,
            _ => Marks::Through(&id),
        };
        record.seen(&Viewer::Panel, Audience::Panel, marks, now);
        assert!(
            page(&record, &Viewer::Panel, Audience::Panel, now)
                .items
                .is_empty()
        );
        record.prune_now(later(now, Duration::from_secs(29 * 24 * 60 * 60)));
        assert_eq!(record.len(), 0);
    }
}

/// A clock that jumped ahead (years) and was put right holds removal for
/// a day from then, not until the wrong date; nor does a hold read from
/// the file.
#[test]
fn a_clock_put_right_holds_removal_for_a_day_only() {
    let record = Record::default();
    let now = Timestamp::now();
    let steady = Instant::now();
    record.look_at_clock(now, steady);
    record.ring(thing("front_doorbell"), ago(now, HOUR * 24 * 29));
    let years = Duration::from_secs(10 * 365 * 24 * 60 * 60);
    record.look_at_clock(later(now, years), steady + Duration::from_secs(15));
    let right = later(now, Duration::from_secs(30));
    record.look_at_clock(right, steady + Duration::from_secs(30));
    record.look_at_clock(later(right, HOUR * 23), steady + HOUR * 23);
    assert_eq!(record.count_of(ActivityKind::Ring), 1, "held for a day");
    record.look_at_clock(later(right, HOUR * 49), steady + HOUR * 49);
    assert_eq!(record.count_of(ActivityKind::Ring), 0);

    let dir = scratch("hold");
    let path = dir.join(ACTIVITY_FILE);
    let first = Record::default();
    first.load(path.clone());
    first.ring(thing("front_doorbell"), ago(now, HOUR * 24 * 29));
    first.save_now();
    let mut file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["hold_until"] = later(now, years).to_string().into();
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let again = Record::default();
    again.load(path);
    again.prune_now(later(now, HOUR * 49));
    assert_eq!(again.count_of(ActivityKind::Ring), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// "Everything" is everything this viewer may see: a member's mark never
/// passes a notice, so marking everything twice says nothing about one
/// recorded in between, and the member made an admin finds them unseen.
#[test]
fn marking_everything_tells_nothing_of_what_is_hidden() {
    let record = Record::default();
    let now = Timestamp::now();
    let member = phone("m");
    record.ring(thing("front_doorbell"), now);
    record.notice(notice(PairingAlertKind::UsedAway), now);
    let mut updates = record.subscribe();
    record.seen(&member, Audience::Member, Marks::All, now);
    assert_eq!(updates.try_recv().ok(), Some(Update::Seen(member.clone())));
    record.notice(notice(PairingAlertKind::InvitationLetIn), now);
    assert!(matches!(updates.try_recv(), Ok(Update::Added(_))));
    record.seen(&member, Audience::Member, Marks::All, now);
    assert!(
        updates.try_recv().is_err(),
        "nothing new for a member to mark"
    );
    assert_eq!(page(&record, &member, Audience::Admin, now).unseen, 2);
}

/// Past [`MAX_ITEMS`], only things give way: the link's notices keep their
/// own share however many things fill theirs.
#[test]
fn the_cap_never_cuts_the_notices() {
    let record = Record::default();
    let now = Timestamp::now();
    for n in 0..LINK_SHARE {
        let at = later(now, Duration::from_secs(u64::try_from(n).unwrap()));
        record.notice(notice(PairingAlertKind::InvitationAnswered), at);
    }
    let mut n = 0u32;
    for bell in 0..7 {
        for _ in 0..THING_SHARE {
            n += 1;
            record.ring(thing(&format!("bell_{bell}")), later(now, MINUTE * 2 * n));
        }
    }
    assert_eq!(record.len(), MAX_ITEMS);
    assert_eq!(record.count_of(ActivityKind::Notice), LINK_SHARE);
}

/// The move from `notices.json` holds removal by age for a day: a clock
/// ahead at the first start of this version cannot remove who was let in.
#[test]
fn the_move_holds_removal_for_a_day() {
    let record = Record::default();
    let now = Timestamp::now();
    let old = OldNotice {
        id: "old".to_owned(),
        at: ago(now, HOUR * 24 * 100),
        notice: notice(PairingAlertKind::InvitationLetIn),
        seen_by: Vec::new(),
    };
    record.take_notices(vec![old], PathBuf::from("notices.json"), now);
    assert_eq!(record.count_of(ActivityKind::Notice), 1);
    record.prune_now(later(now, HOUR * 23));
    assert_eq!(record.count_of(ActivityKind::Notice), 1);
    record.prune_now(later(now, HOUR * 25));
    assert_eq!(record.count_of(ActivityKind::Notice), 0);
}
