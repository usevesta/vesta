//! The write experiment: how the cloud numbers the timers (`timerId` 0/1
//! or 1/2), and how long after an accepted write its copy shows it (the
//! driver reads its copy for up to `READ_BACK_FOR` after saving).
//!
//! Every write is chosen so that, whichever way the cloud numbers the
//! timers, what it can change is harmless:
//!
//! - **Timers are set**: one is moved by a minute at its end, and put back
//!   with the same `timerId` once it is clear where it landed. Two equal
//!   timers take `timerId` 1, which lands in one of them either way (0/1:
//!   the second, 1/2: the first). Otherwise `timerId` 0 moves the first
//!   timer under 0/1 and does not exist under 1/2; only if the cloud
//!   refuses it outright, `timerId` 2 does the same for the second timer.
//! - **No timer is set**: one is stored, `timerId` 1 (it lands in one of the
//!   two either way), only while the charger's schedule is off, with the
//!   hours that restrict charging least, and the person is told before and
//!   after that only they can clear it (on V2C's website).
//!
//! After each write the copy is read again and again within a bound. If it
//! shows exactly what one numbering predicts, that is the answer. Anything
//! else (nothing, both timers, other hours or days): nothing more is
//! written, and the person is told what may be left and how to set it
//! right. The charger's schedule switch is never touched.

use std::time::Duration;

use tokio::time::Instant;
use vesta_core::{ChargingWindow, TimeOfDay, Weekday};

use super::watch::{Followed, follow_reads};

/// After the person set the timers right by hand, the copy is read for at
/// least this long: how quickly a change made on V2C's website or app
/// reaches it is not known.
const BY_HAND_WAIT_S: u64 = 300;
use super::{ExperimentPlan, Outcome, Session, Start, Trouble, capitalized, words};
use crate::READ_BACK_FOR;
use crate::cloud::{CloudRequest, ReportedTimer, TIMER_IDS};

/// How the cloud numbers the two timers (`timerId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Numbering {
    /// `timerId` 0 is the first timer (fields `_00`), 1 the second: what
    /// the driver uses.
    FromZero,
    /// `timerId` 1 is the first timer, 2 the second.
    FromOne,
}

impl Numbering {
    const BOTH: [Self; 2] = [Self::FromZero, Self::FromOne];

    /// The timer (0: fields `_00`) that `timer_id` writes, if this
    /// numbering has such a `timerId`.
    pub(crate) fn slot(self, timer_id: u8) -> Option<usize> {
        let id = usize::from(timer_id);
        match self {
            Self::FromZero => Some(id),
            Self::FromOne => id.checked_sub(1),
        }
        .filter(|slot| *slot < TIMER_IDS.len())
    }

    fn words(self) -> &'static str {
        match self {
            Self::FromZero => "0/1",
            Self::FromOne => "1/2",
        }
    }
}

/// One write of the experiment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Probe {
    pub timer_id: u8,
    pub window: ChargingWindow,
}

impl Probe {
    /// The timers after this write, if the cloud numbers them `numbering`
    /// (a `timerId` it does not have changes nothing).
    pub(crate) fn predicts(
        &self,
        before: &[ReportedTimer],
        numbering: Numbering,
    ) -> Vec<ReportedTimer> {
        let mut after = before.to_vec();
        if let Some(slot) = numbering.slot(self.timer_id) {
            after[slot] = ReportedTimer::Set(self.window.clone());
        }
        after
    }

    /// The numbering whose prediction is exactly `now`, if one is.
    pub(crate) fn explains(
        &self,
        before: &[ReportedTimer],
        now: &[ReportedTimer],
    ) -> Option<Numbering> {
        let matching: Vec<Numbering> = Numbering::BOTH
            .into_iter()
            .filter(|numbering| {
                let predicted = self.predicts(before, *numbering);
                predicted != before && predicted == now
            })
            .collect();
        match matching.as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    }

    /// Where it may land, whichever the numbering: (numbering, timer).
    fn landings(&self) -> Vec<(Numbering, usize)> {
        Numbering::BOTH
            .into_iter()
            .filter_map(|numbering| numbering.slot(self.timer_id).map(|slot| (numbering, slot)))
            .collect()
    }

    fn request(&self) -> CloudRequest {
        CloudRequest::Timer {
            slot: self.timer_id,
            window: self.window.clone(),
        }
    }
}

/// What the experiment will write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Timers are set: one is moved by a minute and put back. The second
    /// probe is sent only if the cloud refuses the first outright.
    Nudge(Vec<Probe>),
    /// No timer is set: one is stored, which only the person can clear.
    Store(Probe),
}

/// The timer stored when none is: it restricts charging least of all
/// (everything but the day's last minute), every day. 00:00 to 00:00 is not
/// used: nobody knows whether a timer that starts and ends at the same
/// time means all day or never.
pub(crate) fn widest() -> ChargingWindow {
    ChargingWindow {
        start: TimeOfDay::MIDNIGHT,
        end: TimeOfDay::from_minutes(24 * 60 - 1).unwrap_or(TimeOfDay::MIDNIGHT),
        days: Weekday::ALL.to_vec(),
    }
}

/// `window` ending one minute later, or one minute earlier where later
/// would cross midnight or make it empty. `None` when neither works.
pub(crate) fn nudged(window: &ChargingWindow) -> Option<ChargingWindow> {
    let day = 24 * 60;
    let end = window.end.minutes();
    let overnight = window.end < window.start;
    [(end + 1) % day, (end + day - 1) % day]
        .into_iter()
        .filter_map(|minutes| TimeOfDay::from_minutes(minutes).ok())
        .find(|new_end| *new_end != window.start && (*new_end < window.start) == overnight)
        .map(|end| ChargingWindow {
            end,
            ..window.clone()
        })
}

/// The plan for these timers; `None` when no write would be harmless.
pub(crate) fn plan(before: &[ReportedTimer]) -> Option<Plan> {
    use ReportedTimer::{NotSet, Set};
    let probe = |timer_id: u8, window: &ChargingWindow| {
        nudged(window).map(|window| Probe { timer_id, window })
    };
    match before {
        [Set(first), Set(second)] if first == second => Some(Plan::Nudge(vec![probe(1, first)?])),
        [Set(first), Set(second)] => {
            let probes: Vec<Probe> = [probe(0, first), probe(2, second)]
                .into_iter()
                .flatten()
                .collect();
            (!probes.is_empty()).then_some(Plan::Nudge(probes))
        }
        [Set(first), NotSet] => Some(Plan::Nudge(vec![probe(0, first)?])),
        [NotSet, Set(second)] => Some(Plan::Nudge(vec![probe(2, second)?])),
        [NotSet, NotSet] => Some(Plan::Store(Probe {
            timer_id: 1,
            window: widest(),
        })),
        _ => None,
    }
}

/// What came of one probe.
enum Tried {
    /// The cloud refused it outright, and its copy shows nothing changed.
    Refused,
    /// It landed where this numbering says.
    Landed(Numbering),
    /// Stopped with something that may be left changed.
    Left(Left),
    /// Stopped before anything was written (the key, the daily limit).
    NothingWritten,
}

/// What may be left changed when the experiment stops early.
#[derive(Debug, Clone)]
enum Left {
    /// The write was sent; whether and where it landed is not known.
    Maybe(Probe),
    /// It landed in `slot`.
    Landed { probe: Probe, slot: usize },
    /// It landed in `slot`, and the put-back was sent but has not shown.
    PuttingBack { probe: Probe, slot: usize },
    /// The copy shows something neither numbering predicts.
    Unexpected { now: Option<Vec<ReportedTimer>> },
}

/// The person's answer was exactly `word`.
fn typed(answer: Option<String>, word: &str) -> bool {
    answer.is_some_and(|answer| answer.trim().eq_ignore_ascii_case(word))
}

impl Session<'_> {
    pub(crate) async fn experiment(
        &mut self,
        settings: ExperimentPlan,
        start: &Start,
        read_only: bool,
    ) -> (Outcome, Option<Numbering>) {
        self.out.say("");
        if read_only {
            self.out.say(
                "This charger is set up as monitoring only (\"read_only\" in the config), and the \
                 experiment writes: it does not run. Nothing was written.",
            );
            return (Outcome::Stopped, None);
        }
        let Some(before) = start.seen.timers.clone() else {
            self.out.say(
                "The experiment compares the timers before and after each write, and the driver \
                 could not read them from this answer (see above): it does not run. Nothing was \
                 written.",
            );
            return (Outcome::Stopped, None);
        };
        let Some(plan) = plan(&before) else {
            self.out.say(
                "The timers hold hours that cannot be moved by one minute without changing them \
                 more than that: the experiment does not run. Nothing was written.",
            );
            return (Outcome::Stopped, None);
        };
        if let Plan::Store(_) = plan {
            match start.schedule_on {
                Some(false) => {}
                Some(true) => {
                    self.out.say(
                        "No timer is set on the charger, and its schedule is switched ON. With no \
                         timer, it presumably charges whenever a car is plugged in; the moment a \
                         timer is stored, it would charge only within it. So the experiment does \
                         not run while the schedule is on, and this tool never switches it. If \
                         you decide to, switch the schedule off (on the panel or the charger) \
                         and run this again. Nothing was written.",
                    );
                    return (Outcome::Stopped, None);
                }
                None => {
                    self.out.say(
                        "No timer is set on the charger, and it could not be told whether its \
                         schedule is off: a stored timer would limit charging if it is on, so the \
                         experiment does not run. Nothing was written.",
                    );
                    return (Outcome::Stopped, None);
                }
            }
        }
        let wait = settings.wait_s();
        let writes = match &plan {
            Plan::Nudge(probes) => probes.len() as u64 + 1,
            Plan::Store(_) => 1,
        };
        // Reads after each write, and until the person set things right.
        let needed = 1 + follow_reads(wait) * writes + follow_reads(wait.max(BY_HAND_WAIT_S));
        if !self.calls_fit(needed) {
            self.out.say(format!(
                "The experiment may need up to {needed} calls, and {}: it does not run. Nothing \
                 was written.",
                self.calls_left_text()
            ));
            return (Outcome::Stopped, None);
        }
        self.say_plan(&plan, &before, wait, writes, needed);
        let word = match plan {
            Plan::Nudge(_) => "change",
            Plan::Store(_) => "store",
        };
        let answer = self
            .out
            .ask(format!(
                "Type \"{word}\" to go ahead; anything else stops without writing:"
            ))
            .await;
        if !typed(answer, word) {
            self.out.say("Stopped. Nothing was written.");
            return (Outcome::Stopped, None);
        }
        // The plan was made from the first read, maybe minutes ago: if the
        // hours changed since (in V2C's app), it would write and put back
        // stale ones.
        match self.read_reported().await {
            Ok(seen) if seen.timers.as_deref() == Some(&before[..]) => {}
            Ok(_) => {
                self.out.say(
                    "The timers changed since they were read (in V2C's app?): nothing was \
                     written. Run this again to see the new ones.",
                );
                return (Outcome::Stopped, None);
            }
            Err(trouble) => {
                self.out.say(format!(
                    "The timers could not be read again just before writing: {}. Nothing was \
                     written.",
                    trouble.sentence()
                ));
                return (Outcome::Stopped, None);
            }
        }
        match plan {
            Plan::Nudge(probes) => self.nudge(&probes, &before, wait).await,
            Plan::Store(probe) => self.store(&probe, &before, wait).await,
        }
    }

    fn say_plan(
        &mut self,
        plan: &Plan,
        before: &[ReportedTimer],
        wait: u64,
        writes: u64,
        needed: u64,
    ) {
        let wait_words = words::seconds(wait);
        match plan {
            Plan::Nudge(probes) => {
                self.out.say(
                    "The write experiment moves one timer by one minute, sees where it landed, \
                     and puts it back:",
                );
                for (step, probe) in probes.iter().enumerate() {
                    let landings = probe.landings();
                    let first = if step == 0 {
                        "1. Write".to_owned()
                    } else {
                        format!(
                            "{}. Only if the cloud refuses that outright: write",
                            step + 1
                        )
                    };
                    self.out.say(format!(
                        "  {first} timerId {}: {}.",
                        probe.timer_id,
                        words::window(&probe.window)
                    ));
                    for numbering in Numbering::BOTH {
                        let what = match numbering.slot(probe.timer_id) {
                            Some(slot) => format!(
                                "{} ends at {} instead of {}",
                                words::timer_name(slot),
                                probe.window.end,
                                match &before[slot] {
                                    ReportedTimer::Set(window) => window.end.to_string(),
                                    ReportedTimer::NotSet => "not being set".to_owned(),
                                }
                            ),
                            None => format!(
                                "there is no timerId {}: the cloud should refuse it, and nothing \
                                 changes",
                                probe.timer_id
                            ),
                        };
                        self.out.say(format!(
                            "     If the cloud numbers its timers {}: {what}.",
                            numbering.words()
                        ));
                    }
                    if landings.len() == 2 {
                        self.out.say(
                            "     Both timers hold the same hours, so either way one of them ends \
                             a minute later, and the put-back is the same write.",
                        );
                    }
                }
                self.out.say(format!(
                    "  Then read the cloud's copy until it shows the change (up to {wait_words}), \
                     and put it back: the same timerId with the hours it had, read until the copy \
                     shows them (up to {wait_words})."
                ));
            }
            Plan::Store(probe) => {
                self.out.say(
                    "No timer is set on the charger, so there is nothing to move by a minute and \
                     put back. The experiment instead STORES ONE TIMER, AND CANNOT REMOVE IT: \
                     the cloud has no way to clear a timer. You will clear it yourself on V2C's \
                     website afterwards (the steps follow), and this tool can read until the \
                     cloud shows it gone.",
                );
                self.out.say(format!(
                    "  1. Write timerId {}: {}.",
                    probe.timer_id,
                    words::window(&probe.window)
                ));
                self.out.say(
                    "     These hours restrict charging as little as a timer can (all but the \
                     last minute of each day) if someone switches the schedule on before the \
                     timer is cleared. A timer from 00:00 to 00:00 might mean all day or never: \
                     nobody knows, so it is not used.",
                );
                self.out.say(
                    "     The charger's schedule is switched off, so a stored timer does nothing; \
                     it is read again just before writing, and nothing is written if it is on.",
                );
                for numbering in Numbering::BOTH {
                    if let Some(slot) = numbering.slot(probe.timer_id) {
                        self.out.say(format!(
                            "     If the cloud numbers its timers {}, it lands in {}.",
                            numbering.words(),
                            words::timer_name(slot)
                        ));
                    }
                }
                self.out.say(format!(
                    "  2. Read the cloud's copy until it shows the timer (up to {wait_words}), and \
                     see where it landed."
                ));
                self.out.say(
                    "  3. Nothing is put back from here. You clear the timer on V2C's website; \
                     the tool then reads until the cloud shows it gone.",
                );
            }
        }
        self.out.say(
            "  If anything else happens (nothing shows, or something else changes), it stops, \
             writes nothing more, and tells you what may be left and how to set it right. The \
             charger's schedule switch is never touched. Ctrl-C stops between steps.",
        );
        self.out.say(format!(
            "  At most {writes} write{} and {needed} reads; {}.",
            if writes == 1 { "" } else { "s" },
            self.calls_left_text()
        ));
        self.out
            .say(format!("  The hours now: {}.", words::timers(before)));
    }

    async fn nudge(
        &mut self,
        probes: &[Probe],
        before: &[ReportedTimer],
        wait: u64,
    ) -> (Outcome, Option<Numbering>) {
        for (step, probe) in probes.iter().enumerate() {
            if self.stop.is_pressed() {
                self.out.say("Stopped before writing. Nothing was changed.");
                return (Outcome::Stopped, None);
            }
            match self.try_probe(probe, before, wait).await {
                Tried::Landed(numbering) => {
                    return self.put_back(probe, numbering, before, wait).await;
                }
                Tried::Refused if step + 1 < probes.len() => {
                    self.out.say("  Nothing changed, so the next step may go.");
                }
                Tried::Refused => {
                    self.out.say(
                        "The cloud refused the write, and nothing changed. If it refused \
                         timerId 0, that points to 1/2 numbering; if it refused timerId 2, to \
                         0/1. Not certain: it may refuse a write for another reason.",
                    );
                    self.say_found();
                    return (Outcome::Stopped, None);
                }
                Tried::Left(left) => return (self.by_hand(left, before, wait).await, None),
                Tried::NothingWritten => return (Outcome::Stopped, None),
            }
        }
        (Outcome::Stopped, None)
    }

    /// Stores the widest timer (none is set) and leaves the person to
    /// clear it on V2C's website.
    async fn store(
        &mut self,
        probe: &Probe,
        before: &[ReportedTimer],
        wait: u64,
    ) -> (Outcome, Option<Numbering>) {
        // The schedule must still be off at the moment of writing.
        match self.read_local().await {
            Ok(reading) if reading.timer == Some(false) => {}
            Ok(reading) if reading.timer == Some(true) => {
                self.out
                    .say("The charger's schedule has just been switched on: nothing was written.");
                return (Outcome::Stopped, None);
            }
            _ => {
                self.out.say(
                    "The charger could not be read again to make sure its schedule is still off: \
                     nothing was written.",
                );
                return (Outcome::Stopped, None);
            }
        }
        if self.stop.is_pressed() {
            self.out.say("Stopped before writing. Nothing was written.");
            return (Outcome::Stopped, None);
        }
        match self.try_probe(probe, before, wait).await {
            Tried::Landed(numbering) => {
                let slot = numbering.slot(probe.timer_id).unwrap_or_default();
                let outcome = self
                    .by_hand(
                        Left::Landed {
                            probe: probe.clone(),
                            slot,
                        },
                        before,
                        wait,
                    )
                    .await;
                (outcome, Some(numbering))
            }
            Tried::Refused => {
                self.out.say(
                    "The cloud refused the write, and nothing was stored. Both numberings have a \
                     timerId 1, so the refusal is about something else (the hours or days as \
                     sent): nothing more is tried.",
                );
                self.say_found();
                (Outcome::Stopped, None)
            }
            Tried::Left(left) => (self.by_hand(left, before, wait).await, None),
            Tried::NothingWritten => (Outcome::Stopped, None),
        }
    }

    /// Sends one probe and reads until the copy says where it landed.
    async fn try_probe(&mut self, probe: &Probe, before: &[ReportedTimer], wait: u64) -> Tried {
        let wait_words = words::seconds(wait);
        self.out.say("");
        self.out.say(format!(
            "Writing timerId {}: {}…",
            probe.timer_id,
            words::window(&probe.window)
        ));
        let result = self.call(&probe.request()).await;
        let since = Instant::now();
        let accepted = match result {
            Ok(reply) => {
                self.out.say(format!(
                    "  The cloud accepted it (HTTP {}). Reading its copy until it shows the \
                     change (up to {wait_words})…",
                    reply.status
                ));
                true
            }
            Err(trouble) if trouble.is_final() => {
                self.out
                    .say(format!("  Not written: {}.", trouble.sentence()));
                return Tried::NothingWritten;
            }
            Err(Trouble::Status(status)) if (400..500).contains(&status) => {
                self.out.say(format!(
                    "  The cloud refused it (HTTP {status}). Reading its copy once, to make sure \
                     nothing changed…"
                ));
                return match self.read_reported().await {
                    Ok(seen) if seen.timers.as_deref() == Some(before) => {
                        self.out.say("  Nothing changed.");
                        self.found.push(format!(
                            "The cloud refused timerId {} (HTTP {status}), and nothing changed.",
                            probe.timer_id
                        ));
                        Tried::Refused
                    }
                    Ok(seen) => {
                        self.out.say(
                            "  Its copy shows other timers than before, although the cloud said \
                             it refused the write.",
                        );
                        Tried::Left(Left::Unexpected { now: seen.timers })
                    }
                    Err(trouble) => {
                        self.out.say(format!("  Not read: {}.", trouble.sentence()));
                        Tried::Left(Left::Maybe(probe.clone()))
                    }
                };
            }
            Err(trouble) => {
                self.out.say(format!(
                    "  {}: it is not known whether the write went through. Reading its copy to \
                     find out (up to {wait_words})…",
                    capitalized(&trouble.sentence())
                ));
                false
            }
        };
        let followed = self.follow(since, wait, &|now| now != before).await;
        match followed {
            Followed::Reached {
                timers,
                after,
                read,
                steady: true,
            } => match probe.explains(before, &timers) {
                Some(numbering) => {
                    let slot = numbering.slot(probe.timer_id).unwrap_or_default();
                    self.out.say(format!(
                        "  timerId {} changed {}: the cloud numbers its timers {}.{}",
                        probe.timer_id,
                        words::timer_name(slot),
                        numbering.words(),
                        match numbering {
                            Numbering::FromZero => " That is what the driver assumes.",
                            Numbering::FromOne =>
                                " The driver assumes 0/1: it must be corrected before anyone \
                                 saves hours from the panel.",
                        }
                    ));
                    self.found.push(format!(
                        "The cloud numbers its timers {}: timerId {} is {}.",
                        numbering.words(),
                        probe.timer_id,
                        words::timer_name(slot)
                    ));
                    self.say_lag("the write", after, read, accepted);
                    Tried::Landed(numbering)
                }
                None => {
                    self.out.say(format!(
                        "  The copy shows a change neither numbering predicts: {}.",
                        words::timers(&timers)
                    ));
                    self.found.push(format!(
                        "After timerId {}, the copy showed a change neither numbering predicts.",
                        probe.timer_id
                    ));
                    Tried::Left(Left::Unexpected { now: Some(timers) })
                }
            },
            Followed::Reached { timers, .. } => {
                self.out
                    .say("  The copy kept changing from one read to the next.");
                Tried::Left(Left::Unexpected { now: Some(timers) })
            }
            Followed::NotReached { reads, failed, .. } if failed < reads => {
                self.out.say(format!(
                    "  Nothing changed in {wait_words} ({reads} reads{}).",
                    if failed > 0 {
                        format!(", {failed} of them not answered")
                    } else {
                        String::new()
                    }
                ));
                self.found.push(format!(
                    "After timerId {} was {}, the copy showed nothing within {wait_words}.",
                    probe.timer_id,
                    if accepted { "accepted" } else { "sent" }
                ));
                Tried::Left(Left::Maybe(probe.clone()))
            }
            Followed::NotReached { .. } => {
                self.out.say(format!(
                    "  The copy could not be read at all in {wait_words} since the write (no \
                     internet?)."
                ));
                Tried::Left(Left::Maybe(probe.clone()))
            }
            Followed::Unreadable => Tried::Left(Left::Unexpected { now: None }),
            Followed::Refused(_) => Tried::Left(Left::Maybe(probe.clone())),
            Followed::Stopped => {
                self.out.say("Stopped (Ctrl-C).");
                Tried::Left(Left::Maybe(probe.clone()))
            }
        }
    }

    /// How long the copy took to show a write, and what that means for the
    /// driver's read-back (it reads its copy for up to `READ_BACK_FOR`).
    fn say_lag(&mut self, what: &str, after: Duration, read: u32, accepted: bool) {
        let bound = self.timing.second.mul_f64(READ_BACK_FOR.as_secs_f64());
        let bound_words = format!("{} s", READ_BACK_FOR.as_secs());
        let seen = after <= bound;
        let after = words::wait(after, self.timing.second);
        let accepted = if accepted { "accepted" } else { "sent" };
        let at = if read == 1 {
            "at the first read".to_owned()
        } else {
            format!("only at read {read}")
        };
        if seen {
            self.out.say(format!(
                "  The copy showed {what} {at}, {after} after it was {accepted}: the driver, \
                 which reads its copy for up to {bound_words} after saving, would see it."
            ));
            self.found.push(format!(
                "The copy showed {what} {at}, {after} after it was {accepted}: the driver's \
                 read-back would see it."
            ));
        } else {
            self.out.say(format!(
                "  The copy showed {what} {at}, {after} after it was {accepted}: later than the \
                 driver reads its copy after saving ({bound_words}). The panel would say the hours \
                 were sent and not confirmed yet, not that the save failed."
            ));
            self.found.push(format!(
                "The copy showed {what} {at}, {after} after it was {accepted}: later than the \
                 driver's read-back waits ({bound_words}); the panel would say the hours were sent, \
                 not confirmed yet."
            ));
        }
    }

    /// Writes the original hours back with the same `timerId`, then reads
    /// until the copy shows every timer as before.
    async fn put_back(
        &mut self,
        probe: &Probe,
        numbering: Numbering,
        before: &[ReportedTimer],
        wait: u64,
    ) -> (Outcome, Option<Numbering>) {
        let slot = numbering.slot(probe.timer_id).unwrap_or_default();
        let landed = Left::Landed {
            probe: probe.clone(),
            slot,
        };
        let Some(ReportedTimer::Set(original)) = before.get(slot).cloned() else {
            return (self.by_hand(landed, before, wait).await, Some(numbering));
        };
        if self.stop.is_pressed() {
            self.out.say("Stopped (Ctrl-C) before putting it back.");
            return (self.by_hand(landed, before, wait).await, Some(numbering));
        }
        let wait_words = words::seconds(wait);
        self.out.say("");
        self.out.say(format!(
            "Putting it back: writing timerId {}: {}…",
            probe.timer_id,
            words::window(&original)
        ));
        let request = CloudRequest::Timer {
            slot: probe.timer_id,
            window: original,
        };
        let result = self.call(&request).await;
        let since = Instant::now();
        let accepted = match result {
            Ok(reply) => {
                self.out.say(format!(
                    "  The cloud accepted it (HTTP {}). Reading its copy until it shows the hours \
                     as before (up to {wait_words})…",
                    reply.status
                ));
                true
            }
            Err(Trouble::Status(status)) if (400..500).contains(&status) => {
                self.out
                    .say(format!("  The cloud refused the put-back (HTTP {status})."));
                return (self.by_hand(landed, before, wait).await, Some(numbering));
            }
            Err(trouble) if trouble.is_final() => {
                self.out
                    .say(format!("  Not written: {}.", trouble.sentence()));
                return (self.by_hand(landed, before, wait).await, Some(numbering));
            }
            Err(trouble) => {
                self.out.say(format!(
                    "  {}: it is not known whether the put-back went through. Reading to find \
                     out (up to {wait_words})…",
                    capitalized(&trouble.sentence())
                ));
                false
            }
        };
        let putting_back = Left::PuttingBack {
            probe: probe.clone(),
            slot,
        };
        match self.follow(since, wait, &|now| now == before).await {
            Followed::Reached {
                after,
                read,
                steady: true,
                ..
            } => {
                self.say_lag("the put-back", after, read, accepted);
                self.out
                    .say(format!("Back as before: {}.", words::timers(before)));
                self.say_found();
                self.out
                    .say("Everything is as it was. The charger's schedule switch was not touched.");
                (Outcome::Done, Some(numbering))
            }
            Followed::Reached { timers, .. } => (
                self.by_hand(Left::Unexpected { now: Some(timers) }, before, wait)
                    .await,
                Some(numbering),
            ),
            Followed::NotReached {
                last: Some(last), ..
            } if last != probe.predicts(before, numbering) => (
                self.by_hand(Left::Unexpected { now: Some(last) }, before, wait)
                    .await,
                Some(numbering),
            ),
            Followed::Stopped => {
                self.out.say("Stopped (Ctrl-C).");
                (
                    self.by_hand(putting_back, before, wait).await,
                    Some(numbering),
                )
            }
            _ => (
                self.by_hand(putting_back, before, wait).await,
                Some(numbering),
            ),
        }
    }

    /// "What this run found", for the person to send back.
    fn say_found(&mut self) {
        if self.found.is_empty() {
            return;
        }
        self.out.say("");
        self.out.say("What this run found:");
        for found in self.found.clone() {
            self.out.say(format!("  - {found}"));
        }
    }

    /// Says what may be left changed and how to set it right, offers to
    /// read until the cloud shows the hours as before, and ends with what
    /// is left if it does not.
    async fn by_hand(&mut self, left: Left, before: &[ReportedTimer], wait: u64) -> Outcome {
        let stored = before.iter().all(|timer| *timer == ReportedTimer::NotSet);
        self.say_found();
        self.out.say("");
        self.out.say(match (&left, stored) {
            (Left::Landed { .. }, true) => "What is left: a timer that only you can clear.",
            _ => "Nothing more is written. What may be left changed, and how to set it right:",
        });
        let lasting = match &left {
            Left::Maybe(probe) => {
                self.out.say(format!(
                    "  The write (timerId {}: {}) was sent, but the cloud's copy did not show \
                     what it did. It may still reach the charger.",
                    probe.timer_id,
                    words::window(&probe.window)
                ));
                let places: Vec<String> = probe
                    .landings()
                    .into_iter()
                    .map(|(numbering, slot)| {
                        format!(
                            "{} if the cloud numbers its timers {}",
                            words::timer_name(slot),
                            numbering.words()
                        )
                    })
                    .collect();
                if stored {
                    format!(
                        "A timer may be stored on the charger that was not there before: {}, in {}.",
                        words::window(&probe.window),
                        places.join(", or in ")
                    )
                } else {
                    format!(
                        "One timer may now end at {} instead of as before: {}.",
                        probe.window.end,
                        places.join(", or ")
                    )
                }
            }
            Left::Landed { probe, slot } | Left::PuttingBack { probe, slot } => {
                if matches!(left, Left::PuttingBack { .. }) {
                    self.out.say(
                        "  The original hours were sent back, but the cloud's copy has not shown \
                         them.",
                    );
                }
                if stored {
                    format!(
                        "A timer is stored on the charger that was not there before: {}, in {}.",
                        words::window(&probe.window),
                        words::timer_name(*slot)
                    )
                } else {
                    format!(
                        "{} may still end at {} instead of {}.",
                        capitalized(&words::timer_name(*slot)),
                        probe.window.end,
                        match before.get(*slot) {
                            Some(ReportedTimer::Set(original)) => original.end.to_string(),
                            _ => "as before".to_owned(),
                        }
                    )
                }
            }
            Left::Unexpected { now } => {
                match now {
                    Some(now) => self.out.say(format!(
                        "  The cloud's copy now shows: {}. That is not what either numbering \
                         predicts.",
                        words::timers(now)
                    )),
                    None => self
                        .out
                        .say("  The cloud's copy now holds no timers the driver can read."),
                }
                "The timers may not be as they were before the experiment.".to_owned()
            }
        };
        self.out.say(format!("  {lasting}"));
        self.out.say(format!(
            "  The hours before the experiment were: {}.",
            words::timers(before)
        ));
        if stored {
            self.out.say(
                "  To clear it, on V2C's website (v2c.cloud), signed in with the charger's \
                 account:",
            );
            self.out
                .say("    1. Open \"Programar carga\" (the charging schedule).");
            self.out.say(
                "    2. Find the timer that shows 00:00 to 23:59 with every day selected (the \
                 website may list the timers in another order than the cloud numbers them).",
            );
            self.out.say(
                "    3. Deselect all its days, so it looks like a timer that is not set (no day \
                 selected, 00:00 to 00:00), and Save.",
            );
            self.out.say(
                "  The website can clear a timer; this tool cannot (the cloud's API has no way \
                 to). While the charger's schedule is off, the timer does nothing.",
            );
        } else {
            self.out.say(
                "  To set it right, in V2C's app (or on v2c.cloud, \"Programar carga\"), set the \
                 timers back to the hours before the experiment, above.",
            );
        }
        if let Left::Maybe(_) = left {
            // The copy still shows the hours as before: reading until it
            // does would prove nothing while the write may still land.
            self.out.say(
                "  Run the reading (the same command without --write-experiment) in a few \
                 minutes, and look at V2C's website: if it shows that write, set it right as \
                 above.",
            );
            self.out.say(lasting);
            return Outcome::PutRightByHand;
        }
        self.until_as_before(before, wait.max(BY_HAND_WAIT_S), &lasting)
            .await
    }

    /// Offers to read until the copy shows the hours as before; the last
    /// line is `lasting` unless it does.
    async fn until_as_before(
        &mut self,
        before: &[ReportedTimer],
        wait: u64,
        lasting: &str,
    ) -> Outcome {
        let reads = follow_reads(wait);
        if self.stop.is_pressed() || !self.calls_fit(reads) {
            self.out.say(lasting);
            return Outcome::PutRightByHand;
        }
        let answer = self
            .out
            .ask(format!(
                "When you have done that, press Enter, and the cloud's copy is read until it \
                 shows the hours as before (up to {}, at most {reads} reads); or type no to stop \
                 here:",
                words::seconds(wait)
            ))
            .await;
        if answer.is_none_or(|answer| answer.trim().eq_ignore_ascii_case("no")) {
            self.out.say(lasting);
            return Outcome::PutRightByHand;
        }
        let since = Instant::now();
        match self.follow(since, wait, &|now| now == before).await {
            Followed::Reached {
                after,
                steady: true,
                ..
            } => {
                self.out.say(format!(
                    "The cloud's copy shows the hours as before ({}), {} after you pressed Enter. \
                     Everything is as it was.",
                    words::timers(before),
                    words::wait(after, self.timing.second)
                ));
                Outcome::Done
            }
            _ => {
                self.out.say(format!(
                    "The cloud's copy did not show the hours as before within {}. The reading \
                     (the same command without --write-experiment) shows them again later.",
                    words::seconds(wait)
                ));
                self.out.say(lasting);
                Outcome::PutRightByHand
            }
        }
    }
}
