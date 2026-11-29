//! The pairing window: a pure state machine. Time and randomness are
//! passed in, so every rule in `pairing.md` ("Window rules") is tested
//! without sockets or sleeping.
//!
//! - It opens for one [`PairingGrant`]; the role is fixed for its lifetime.
//! - The secret rotates every [`PAIRING_SECRET_ROTATION_SECS`]; the current
//!   and the previous secret are accepted.
//! - A secret works once. Presenting a used one answers
//!   [`Presented::AlreadyUsed`] with whoever used it, until the window
//!   closes.
//! - It closes by itself after [`MAX_PAIRING_WINDOW_SECS`] (or when a
//!   guest's time ends, if that is sooner).
//! - There is no failure counter and no shared limit: a wrong code changes
//!   nothing.
//!
//! Rotation and closing are decided by **whichever clock gets there
//! first**: a monotonic one (so setting the wall clock back cannot keep a
//! code or the window alive) and the wall clock (so time spent suspended
//! counts, and a clock jumping ahead only ever closes things early).

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use subtle::Choice;
use vesta_core::pairing::{
    MAX_PAIRING_WINDOW_SECS, PAIRING_SECRET_ROTATION_SECS, PairingGrant, PhoneRole,
};

use crate::RandomError;
use crate::payload::PairingSecret;

/// Used secrets remembered per window. A window lasts at most 20
/// rotations, so this is never reached by honest use.
const MAX_USED: usize = 64;

/// One reading of both clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    /// Wall-clock time: what people and the panel see. Can be set back.
    pub wall: Timestamp,
    /// Time since some fixed start that only ever moves forward.
    pub mono: Duration,
}

/// Where new secrets come from: the OS CSPRNG outside tests.
pub trait SecretSource {
    fn next_secret(&mut self) -> Result<PairingSecret, RandomError>;
}

/// The operating system's CSPRNG.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsSecrets;

impl SecretSource for OsSecrets {
    fn next_secret(&mut self) -> Result<PairingSecret, RandomError> {
        PairingSecret::generate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// A guest needs an end time in the future.
    #[error("a guest needs an end time in the future")]
    InvalidGrant,
    #[error(transparent)]
    Random(#[from] RandomError),
}

/// What happened to a presented secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presented<K> {
    /// Current or previous, never used before: the phone joins with this
    /// grant. The secret is now used.
    Accepted(PairingGrant),
    /// Someone already joined with this secret: `first`.
    AlreadyUsed { first: K },
    /// Not a secret of this window (wrong, or rotated out).
    Wrong,
    /// No window is open.
    Closed,
}

/// What the panel shows: the secret to put in the QR code now. The times
/// are wall-clock times for display, worked out from the clocks as last
/// read; decisions never depend on them.
#[derive(Debug, Clone)]
pub struct WindowView {
    pub secret: PairingSecret,
    pub grant: PairingGrant,
    pub rotates_at: Timestamp,
    pub closes_at: Timestamp,
}

#[derive(Debug)]
struct Open<K> {
    grant: PairingGrant,
    current: PairingSecret,
    previous: Option<PairingSecret>,
    /// Each deadline on both clocks; the first one reached counts.
    rotates_at: Timestamp,
    rotates_mono: Duration,
    closes_at: Timestamp,
    closes_mono: Duration,
    /// The clocks as last read.
    seen: Moment,
    used: Vec<(PairingSecret, K)>,
}

/// At most one window, open or not. `K` names whoever used a secret (the
/// phone's key in the hub).
#[derive(Debug)]
pub struct Pairing<K> {
    open: Option<Open<K>>,
}

impl<K> Default for Pairing<K> {
    fn default() -> Self {
        Self { open: None }
    }
}

impl<K: Clone> Pairing<K> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a window for `grant`, replacing an open one: the secrets of
    /// the replaced window stop working at once.
    pub fn open(
        &mut self,
        grant: PairingGrant,
        now: Moment,
        secrets: &mut dyn SecretSource,
    ) -> Result<WindowView, OpenError> {
        let mut closes_at = after(now.wall, MAX_PAIRING_WINDOW_SECS);
        let grant = match grant.role {
            PhoneRole::Guest => {
                let until = grant.guest_until.ok_or(OpenError::InvalidGrant)?;
                if until <= now.wall {
                    return Err(OpenError::InvalidGrant);
                }
                closes_at = closes_at.min(until);
                grant
            }
            // "Ignored otherwise": only guests expire.
            role => PairingGrant {
                role,
                guest_until: None,
            },
        };
        let lasts = millis(closes_at) - millis(now.wall);
        let open = Open {
            grant,
            current: secrets.next_secret()?,
            previous: None,
            rotates_at: after(now.wall, PAIRING_SECRET_ROTATION_SECS),
            rotates_mono: now.mono + Duration::from_secs(PAIRING_SECRET_ROTATION_SECS),
            closes_at,
            closes_mono: now.mono + Duration::from_millis(u64::try_from(lasts).unwrap_or(0)),
            seen: now,
            used: Vec::new(),
        };
        let view = open.view();
        self.open = Some(open);
        Ok(view)
    }

    /// Closes the window (the screen was left). `true` if one was open.
    pub fn close(&mut self) -> bool {
        self.open.take().is_some()
    }

    /// Brings the window up to `now`: rotates the secret, or closes the
    /// window when its time is over, on whichever clock says so first.
    /// `true` means it just closed by itself. If the OS cannot provide a
    /// new secret the window closes too: it never keeps an old secret
    /// alive.
    pub fn advance(&mut self, now: Moment, secrets: &mut dyn SecretSource) -> bool {
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        open.seen = now;
        if now.wall >= open.closes_at || now.mono >= open.closes_mono {
            self.open = None;
            return true;
        }
        let rotation = i64::try_from(PAIRING_SECRET_ROTATION_SECS)
            .unwrap_or(i64::MAX)
            .saturating_mul(1_000);
        let late_wall = millis(now.wall) - millis(open.rotates_at);
        let late_mono = mono_millis(now.mono) - mono_millis(open.rotates_mono);
        let late = late_wall.max(late_mono);
        if late < 0 {
            return false;
        }
        let missed = late / rotation + 1;
        // One step keeps the old current as "previous"; after two or more
        // steps nothing shown before is accepted any more.
        for _ in 0..missed.min(2) {
            match secrets.next_secret() {
                Ok(next) => {
                    open.previous = Some(std::mem::replace(&mut open.current, next));
                }
                Err(_) => {
                    self.open = None;
                    return true;
                }
            }
        }
        let next_in = u64::try_from(rotation - late % rotation).unwrap_or(0);
        open.rotates_at = now
            .wall
            .checked_add(SignedDuration::from_millis(
                i64::try_from(next_in).unwrap_or(i64::MAX),
            ))
            .unwrap_or(Timestamp::MAX);
        open.rotates_mono = now.mono + Duration::from_millis(next_in);
        false
    }

    /// The secret to show now, if a window is open. Call
    /// [`Pairing::advance`] first.
    pub fn view(&self) -> Option<WindowView> {
        self.open.as_ref().map(Open::view)
    }

    /// Who the open window is for.
    pub fn grant(&self) -> Option<PairingGrant> {
        self.open.as_ref().map(|open| open.grant)
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// A phone presents `candidate`. Call [`Pairing::advance`] first.
    ///
    /// Every stored secret is compared, each in constant time, whatever
    /// matches. On [`Presented::Accepted`] the secret is used up: if it was
    /// the one on screen, a new one replaces it right away, so the next
    /// phone scans a fresh code.
    pub fn present(
        &mut self,
        candidate: &PairingSecret,
        who: K,
        secrets: &mut dyn SecretSource,
    ) -> Presented<K> {
        let Some(open) = self.open.as_mut() else {
            return Presented::Closed;
        };

        let mut used_by = None;
        for (secret, first) in &open.used {
            if bool::from(secret.ct_eq(candidate)) {
                used_by = Some(first.clone());
            }
        }
        let is_current = open.current.ct_eq(candidate);
        let is_previous = open
            .previous
            .as_ref()
            .map_or(Choice::from(0), |p| p.ct_eq(candidate));

        if let Some(first) = used_by {
            return Presented::AlreadyUsed { first };
        }
        if bool::from(is_current) {
            let Ok(next) = secrets.next_secret() else {
                // Never leave a used secret on screen.
                self.open = None;
                return Presented::Closed;
            };
            let spent = std::mem::replace(&mut open.current, next);
            open.remember(spent, who);
            // The code on screen changed: the panel reads it again.
            return Presented::Accepted(open.grant);
        }
        if bool::from(is_previous) {
            if let Some(spent) = open.previous.take() {
                open.remember(spent, who);
            }
            return Presented::Accepted(open.grant);
        }
        Presented::Wrong
    }
}

impl<K> Open<K> {
    fn view(&self) -> WindowView {
        // For display: the sooner of the two deadlines, as wall-clock time
        // by the clocks as last read.
        let by_mono = |deadline: Duration| {
            let left = deadline.saturating_sub(self.seen.mono);
            self.seen
                .wall
                .checked_add(SignedDuration::from_millis(mono_millis(left)))
                .unwrap_or(Timestamp::MAX)
        };
        WindowView {
            secret: self.current.clone(),
            grant: self.grant,
            rotates_at: self.rotates_at.min(by_mono(self.rotates_mono)),
            closes_at: self.closes_at.min(by_mono(self.closes_mono)),
        }
    }

    fn remember(&mut self, spent: PairingSecret, who: K) {
        if self.used.len() == MAX_USED {
            self.used.remove(0);
        }
        self.used.push((spent, who));
    }
}

fn after(t: Timestamp, secs: u64) -> Timestamp {
    let secs = i64::try_from(secs).unwrap_or(i64::MAX);
    t.checked_add(SignedDuration::from_secs(secs))
        .unwrap_or(Timestamp::MAX)
}

fn millis(t: Timestamp) -> i64 {
    t.as_millisecond()
}

fn mono_millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::payload::SECRET_LEN;

    /// Predictable secrets: 1, 2, 3, …
    #[derive(Default)]
    struct Counter(u8);

    impl SecretSource for Counter {
        fn next_secret(&mut self) -> Result<PairingSecret, RandomError> {
            self.0 += 1;
            Ok(secret(self.0))
        }
    }

    struct Broken;

    impl SecretSource for Broken {
        fn next_secret(&mut self) -> Result<PairingSecret, RandomError> {
            Err(RandomError)
        }
    }

    fn secret(n: u8) -> PairingSecret {
        PairingSecret::from_bytes([n; SECRET_LEN])
    }

    fn wall(secs: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + secs).unwrap()
    }

    /// Both clocks in step, `secs` after the start of the test (the
    /// monotonic one started an hour earlier).
    fn at(secs: i64) -> Moment {
        Moment {
            wall: wall(secs),
            mono: Duration::from_secs(u64::try_from(3_600 + secs).unwrap()),
        }
    }

    fn member() -> PairingGrant {
        PairingGrant {
            role: PhoneRole::Member,
            guest_until: None,
        }
    }

    fn shown(pairing: &Pairing<&'static str>) -> PairingSecret {
        pairing.view().unwrap().secret
    }

    fn same(a: &PairingSecret, b: &PairingSecret) -> bool {
        bool::from(a.ct_eq(b))
    }

    #[test]
    fn closed_until_opened() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        assert!(!pairing.is_open());
        assert!(pairing.view().is_none());
        assert_eq!(
            pairing.present(&secret(1), "a", &mut src),
            Presented::Closed
        );
        assert!(!pairing.advance(at(0), &mut src));
        assert!(!pairing.close());
    }

    #[test]
    fn the_right_secret_joins_with_the_window_role() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        let view = pairing.open(member(), at(0), &mut src).unwrap();
        assert_eq!(view.rotates_at, wall(30));
        assert_eq!(view.closes_at, wall(600));
        assert_eq!(
            pairing.present(&secret(1), "a", &mut src),
            Presented::Accepted(member())
        );
    }

    #[test]
    fn a_wrong_secret_is_refused_and_never_counted() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        // No failure counter: junk never closes the window or blocks the
        // real phone.
        for _ in 0..10_000 {
            assert_eq!(
                pairing.present(&secret(200), "junk", &mut src),
                Presented::Wrong
            );
        }
        assert!(pairing.is_open());
        assert_eq!(
            pairing.present(&secret(1), "a", &mut src),
            Presented::Accepted(member())
        );
    }

    #[test]
    fn a_used_secret_answers_loudly_with_who_used_it() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        assert!(matches!(
            pairing.present(&secret(1), "first", &mut src),
            Presented::Accepted(_)
        ));
        assert_eq!(
            pairing.present(&secret(1), "second", &mut src),
            Presented::AlreadyUsed { first: "first" }
        );
        // Still loud after rotations, for as long as the window is open.
        pairing.advance(at(200), &mut src);
        assert_eq!(
            pairing.present(&secret(1), "third", &mut src),
            Presented::AlreadyUsed { first: "first" }
        );
        // And the screen moved on to a code nobody has used.
        let fresh = shown(&pairing);
        assert!(!same(&fresh, &secret(1)));
        assert!(matches!(
            pairing.present(&fresh, "fourth", &mut src),
            Presented::Accepted(_)
        ));
    }

    #[test]
    fn using_the_code_on_screen_replaces_it_at_once() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        let before = shown(&pairing);
        pairing.present(&before, "a", &mut src);
        assert!(!same(&shown(&pairing), &before));
    }

    #[test]
    fn rotation_keeps_the_previous_secret_and_drops_older_ones() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        assert!(same(&shown(&pairing), &secret(1)));

        assert!(!pairing.advance(at(29), &mut src));
        assert!(same(&shown(&pairing), &secret(1)));

        assert!(!pairing.advance(at(30), &mut src));
        assert!(same(&shown(&pairing), &secret(2)));
        assert_eq!(pairing.view().unwrap().rotates_at, wall(60));

        assert!(!pairing.advance(at(60), &mut src));
        assert!(same(&shown(&pairing), &secret(3)));
        // 3 is current, 2 is previous, 1 is gone.
        assert_eq!(pairing.present(&secret(1), "a", &mut src), Presented::Wrong);
        assert!(matches!(
            pairing.present(&secret(2), "b", &mut src),
            Presented::Accepted(_)
        ));
        assert!(matches!(
            pairing.present(&secret(3), "c", &mut src),
            Presented::Accepted(_)
        ));
    }

    #[test]
    fn a_long_pause_drops_everything_shown_before() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        pairing.advance(at(30), &mut src); // current 2, previous 1
        // Nobody advanced for three rotations.
        assert!(!pairing.advance(at(125), &mut src));
        assert_eq!(pairing.present(&secret(1), "a", &mut src), Presented::Wrong);
        assert_eq!(pairing.present(&secret(2), "a", &mut src), Presented::Wrong);
        assert_eq!(pairing.view().unwrap().rotates_at, wall(150));
        let now_shown = shown(&pairing);
        assert!(matches!(
            pairing.present(&now_shown, "a", &mut src),
            Presented::Accepted(_)
        ));
    }

    #[test]
    fn it_closes_by_itself_after_the_time_limit() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        assert!(!pairing.advance(at(599), &mut src));
        let last = shown(&pairing);
        assert!(pairing.advance(at(600), &mut src), "just closed");
        assert!(!pairing.advance(at(601), &mut src), "reported once");
        assert!(!pairing.is_open());
        assert_eq!(pairing.present(&last, "a", &mut src), Presented::Closed);
    }

    #[test]
    fn closing_it_ends_every_secret() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        assert!(pairing.close());
        assert_eq!(
            pairing.present(&secret(1), "a", &mut src),
            Presented::Closed
        );
    }

    #[test]
    fn a_replaced_window_forgets_the_old_secrets_and_role() {
        let mut src = Counter::default();
        let mut pairing = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        pairing.present(&secret(1), "first", &mut src); // used; 2 on screen

        let admin = PairingGrant {
            role: PhoneRole::Admin,
            guest_until: None,
        };
        let view = pairing.open(admin, at(10), &mut src).unwrap();
        assert!(same(&view.secret, &secret(3)));
        assert_eq!(view.closes_at, wall(610));
        // Old window: its unused and its used secrets mean nothing now.
        assert_eq!(pairing.present(&secret(2), "a", &mut src), Presented::Wrong);
        assert_eq!(pairing.present(&secret(1), "a", &mut src), Presented::Wrong);
        assert_eq!(
            pairing.present(&secret(3), "b", &mut src),
            Presented::Accepted(admin)
        );
    }

    #[test]
    fn the_role_is_fixed_when_the_window_opens() {
        let mut src = Counter::default();
        let mut pairing: Pairing<&'static str> = Pairing::new();
        // A stray end time on a member is ignored, not stored.
        let grant = PairingGrant {
            role: PhoneRole::Member,
            guest_until: Some(wall(5)),
        };
        let view = pairing.open(grant, at(0), &mut src).unwrap();
        assert_eq!(view.grant, member());
        assert_eq!(view.closes_at, wall(600));
    }

    #[test]
    fn guests_need_an_end_time_in_the_future() {
        let mut src = Counter::default();
        let mut pairing: Pairing<&'static str> = Pairing::new();
        let guest = |until| PairingGrant {
            role: PhoneRole::Guest,
            guest_until: until,
        };
        assert_eq!(
            pairing.open(guest(None), at(0), &mut src).unwrap_err(),
            OpenError::InvalidGrant
        );
        assert_eq!(
            pairing
                .open(guest(Some(wall(0))), at(0), &mut src)
                .unwrap_err(),
            OpenError::InvalidGrant
        );
        assert_eq!(
            pairing
                .open(guest(Some(wall(-5))), at(0), &mut src)
                .unwrap_err(),
            OpenError::InvalidGrant
        );
        assert!(!pairing.is_open());

        let view = pairing
            .open(guest(Some(wall(3_600))), at(0), &mut src)
            .unwrap();
        assert_eq!(view.grant, guest(Some(wall(3_600))));
        assert_eq!(view.closes_at, wall(600));

        // A guest whose time ends in two minutes: the window ends with it.
        let view = pairing
            .open(guest(Some(wall(120))), at(0), &mut src)
            .unwrap();
        assert_eq!(view.closes_at, wall(120));
        assert!(pairing.advance(at(120), &mut src));
    }

    #[test]
    fn a_failed_invalid_open_keeps_the_open_window() {
        let mut src = Counter::default();
        let mut pairing: Pairing<&'static str> = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        let bad = PairingGrant {
            role: PhoneRole::Guest,
            guest_until: None,
        };
        assert!(pairing.open(bad, at(1), &mut src).is_err());
        assert!(pairing.is_open());
    }

    #[test]
    fn without_randomness_the_window_closes_instead_of_reusing_a_secret() {
        let mut src = Counter::default();
        let mut pairing: Pairing<&'static str> = Pairing::new();
        assert_eq!(
            pairing.open(member(), at(0), &mut Broken).unwrap_err(),
            OpenError::Random(RandomError)
        );
        pairing.open(member(), at(0), &mut src).unwrap();
        assert!(pairing.advance(at(30), &mut Broken));
        assert!(!pairing.is_open());

        pairing.open(member(), at(0), &mut src).unwrap();
        let on_screen = shown(&pairing);
        assert_eq!(
            pairing.present(&on_screen, "a", &mut Broken),
            Presented::Closed
        );
        assert!(!pairing.is_open());
    }

    /// Finding of the security review: the wall clock set back must not
    /// freeze rotation or keep the window open.
    #[test]
    fn a_wall_clock_set_back_neither_freezes_rotation_nor_keeps_it_open() {
        let mut src = Counter::default();
        let mut pairing: Pairing<&'static str> = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        // An hour is taken off the wall clock; real time goes on.
        let back = |secs: i64| Moment {
            wall: wall(secs - 3_600),
            mono: at(secs).mono,
        };
        assert!(!pairing.advance(back(29), &mut src));
        assert!(same(&shown(&pairing), &secret(1)));
        assert!(!pairing.advance(back(30), &mut src));
        assert!(same(&shown(&pairing), &secret(2)), "rotated on time");
        // What the panel is told follows the clock people see now.
        let view = pairing.view().unwrap();
        assert_eq!(view.rotates_at, wall(60 - 3_600));
        assert_eq!(view.closes_at, wall(600 - 3_600));
        assert!(!pairing.advance(back(90), &mut src));
        assert_eq!(
            pairing.present(&secret(1), "late", &mut src),
            Presented::Wrong
        );
        assert!(!pairing.advance(back(599), &mut src));
        assert!(pairing.advance(back(600), &mut src), "closed on time");
    }

    #[test]
    fn a_wall_clock_jumping_ahead_only_closes_things_early() {
        let mut src = Counter::default();
        let mut pairing: Pairing<&'static str> = Pairing::new();
        pairing.open(member(), at(0), &mut src).unwrap();
        // Ten seconds of real time, but the wall clock says a day later
        // (the device slept, or the time was corrected).
        let ahead = Moment {
            wall: wall(86_400),
            mono: at(10).mono,
        };
        assert!(pairing.advance(ahead, &mut src));
        assert!(!pairing.is_open());
    }
}
