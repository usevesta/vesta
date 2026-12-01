//! Reading the cloud's copy again and again: the watch (how quickly hours
//! changed in V2C's app show in `/device/reported`), and the bounded reads
//! after each write of the experiment.

use std::time::Duration;

use tokio::time::Instant;

use super::{Outcome, Session, Start, Trouble, WatchPlan, capitalized, words};
use crate::cloud::{ReportedTimer, TIMER_IDS};

/// Reads after a change was first seen, to make sure it stays.
pub(crate) const CONFIRM_READS: u64 = 3;
/// Seconds between those reads.
const CONFIRM_GAP_S: u64 = 2;

/// When to read the cloud's copy after a write, in seconds after it: often
/// at first, then less often, up to `wait_s`. For 120 s: 16 reads.
pub(crate) fn follow_schedule(wait_s: u64) -> Vec<u64> {
    let mut at = vec![0];
    let mut t = 0;
    while t < wait_s {
        let step = match t {
            0..10 => 2,
            10..30 => 5,
            _ => 15,
        };
        t = (t + step).min(wait_s);
        at.push(t);
    }
    at
}

/// The most reads one [`Session::follow`] spends.
pub(crate) fn follow_reads(wait_s: u64) -> u64 {
    follow_schedule(wait_s).len() as u64 + CONFIRM_READS
}

/// What reading the copy again and again found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Followed {
    /// The timers did what was waited for, `after` the start, at read
    /// number `read`. `steady`: the next read showed the same.
    Reached {
        timers: Vec<ReportedTimer>,
        after: Duration,
        read: u32,
        steady: bool,
    },
    /// They never did. `last`: the last timers read, if any read worked.
    NotReached {
        last: Option<Vec<ReportedTimer>>,
        reads: u32,
        failed: u32,
    },
    /// An answer the driver cannot read the timers from.
    Unreadable,
    /// The key was refused or the daily limit reached.
    Refused(Trouble),
    /// The person pressed stop.
    Stopped,
}

impl Session<'_> {
    /// Reads the cloud's copy from `since` on, on [`follow_schedule`], until
    /// its timers are `reached`; then again, to make sure they stay.
    pub(crate) async fn follow(
        &mut self,
        since: Instant,
        wait_s: u64,
        reached: &dyn Fn(&[ReportedTimer]) -> bool,
    ) -> Followed {
        let second = self.timing.second;
        let mut planned = follow_schedule(wait_s).into_iter();
        let mut at = planned.next().unwrap_or(0);
        let mut reads = 0;
        let mut failed = 0;
        let mut confirms = 0;
        let mut last = None;
        // The first read that reached: what it showed, when, which read.
        let mut first: Option<(Vec<ReportedTimer>, Duration, u32)> = None;
        loop {
            if !self.pause(since + self.timing.seconds(at)).await {
                return Followed::Stopped;
            }
            reads += 1;
            let result = self.read_reported().await;
            let when = words::wait(self.timing.clock.since(since), second);
            match result {
                Err(trouble) if trouble.is_final() => {
                    self.out
                        .say(format!("    · {when}: not read: {}.", trouble.sentence()));
                    return Followed::Refused(trouble);
                }
                Err(trouble) => {
                    failed += 1;
                    self.out
                        .say(format!("    · {when}: not read: {}.", trouble.sentence()));
                }
                Ok(seen) => {
                    let Some(timers) = seen.timers else {
                        self.out.say(format!(
                            "    · {when}: the answer holds no timers the driver can read."
                        ));
                        if let Ok((_, object)) = &seen.object {
                            for slot in 0..TIMER_IDS.len() {
                                self.out.say(format!(
                                    "      as the cloud sends it: {}",
                                    words::fields(object, slot)
                                ));
                            }
                        }
                        return Followed::Unreadable;
                    };
                    match first.take() {
                        None if !reached(&timers) => {
                            self.out.say(format!("    · {when}: not yet."));
                        }
                        None => {
                            self.out.say(format!(
                                "    · {when}: {}. Reading again to make sure it stays…",
                                words::timers(&timers)
                            ));
                            first = Some((timers.clone(), self.timing.clock.since(since), reads));
                        }
                        Some((before, after, read)) if before == timers => {
                            self.out.say(format!("    · {when}: the same."));
                            return Followed::Reached {
                                timers,
                                after,
                                read,
                                steady: true,
                            };
                        }
                        Some((_, after, read)) => {
                            confirms += 1;
                            self.out.say(format!(
                                "    · {when}: different again: {}.",
                                words::timers(&timers)
                            ));
                            if !reached(&timers) || confirms >= CONFIRM_READS {
                                return Followed::Reached {
                                    timers,
                                    after,
                                    read,
                                    steady: false,
                                };
                            }
                            first = Some((timers.clone(), after, read));
                        }
                    }
                    last = Some(timers);
                }
            }
            at = if first.is_some() {
                at + CONFIRM_GAP_S
            } else {
                match planned.next() {
                    Some(next) => next,
                    None => break,
                }
            };
        }
        Followed::NotReached {
            last,
            reads,
            failed,
        }
    }

    /// The watch: after the person says they saved new hours in V2C's
    /// app, reads the cloud's copy `plan.times` times, `plan.every` apart,
    /// and says when the timers changed and after how long.
    pub(crate) async fn watch(&mut self, plan: WatchPlan, start: &Start) -> Outcome {
        self.out.say("");
        let Some(before) = start.seen.timers.clone() else {
            self.out.say(
                "The watch compares the timers, and the driver could not read them from this \
                 answer (see above): there is nothing to watch.",
            );
            return Outcome::Stopped;
        };
        let times = u64::from(plan.times());
        if !self.calls_fit(times) {
            self.out.say(format!(
                "Watching would spend {times} calls, and {}: not started.",
                self.calls_left_text()
            ));
            return Outcome::Stopped;
        }
        let every = plan.every_s();
        self.out.say(format!(
            "Watching: {times} reads of the cloud's copy, one every {} (up to {}). That spends \
             {times} of today's calls ({}). Nothing is written. Ctrl-C stops.",
            words::seconds(every),
            words::seconds(every * times.saturating_sub(1)),
            self.calls_left_text()
        ));
        let answer = self
            .out
            .ask(
                "Change the hours in V2C's app and save them there. Press Enter here at the \
                 moment you save (or type no to stop):",
            )
            .await;
        if answer.is_none_or(|answer| answer.trim().eq_ignore_ascii_case("no")) {
            self.out.say("Stopped. Nothing was written.");
            return Outcome::Stopped;
        }
        let since = self.timing.clock.now();
        let second = self.timing.second;
        for read in 1..=times {
            if !self
                .pause(since + self.timing.seconds(every * (read - 1)))
                .await
            {
                self.out.say(format!(
                    "Stopped after {} of {times} reads. Nothing was written.",
                    read - 1
                ));
                return Outcome::Stopped;
            }
            let result = self.read_reported().await;
            let when = words::wait(self.timing.clock.since(since), second);
            match result {
                Ok(seen) => match seen.timers {
                    Some(timers) if timers != before => {
                        self.out.say(format!(
                            "  ✓ {when} after you pressed Enter (read {read} of {times}): the \
                             cloud's copy shows new hours."
                        ));
                        for (slot, timer) in timers.iter().enumerate() {
                            self.out.say(format!(
                                "    {}: {} (before: {}).",
                                capitalized(&words::timer_name(slot)),
                                words::timer(timer),
                                before.get(slot).map(words::timer).unwrap_or_default()
                            ));
                        }
                        if read == 1 {
                            self.out.say(
                                "    It was there at the first read: the change may have \
                                 reached the cloud even before you pressed Enter.",
                            );
                        }
                        self.out.say(
                            "Stopped watching: the change has shown. If you changed the hours \
                             only for this test, set them back in V2C's app.",
                        );
                        return Outcome::Done;
                    }
                    Some(_) => self.out.say(format!(
                        "  · {when} (read {read} of {times}): no change yet."
                    )),
                    None => self.out.say(format!(
                        "  · {when} (read {read} of {times}): the answer holds no timers the \
                         driver can read."
                    )),
                },
                Err(trouble) => {
                    self.out.say(format!(
                        "  · {when} (read {read} of {times}): not read: {}.",
                        trouble.sentence()
                    ));
                    if trouble.is_final() {
                        return Outcome::Stopped;
                    }
                }
            }
        }
        self.out.say(format!(
            "No change in {times} reads ({}). Either it has not reached the cloud's copy yet, \
             or it never does (for example hours changed over Bluetooth only, without the \
             internet).",
            words::seconds(every * times.saturating_sub(1))
        ));
        Outcome::Done
    }
}
