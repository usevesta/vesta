//! Hours, days, timers and waits in plain words.

use std::time::Duration;

use serde_json::{Map, Value};
use vesta_core::{ChargingWindow, Weekday};

use super::outer_words;
use crate::cloud::{ReportedTimer, TIMER_FIELDS, Wrapping, timer_field};

const DAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

fn day(day: Weekday) -> &'static str {
    DAY_NAMES[day.index()]
}

/// "every day", "Monday to Friday", "Saturday and Sunday", "Monday,
/// Wednesday and Friday".
pub(crate) fn days(days: &[Weekday]) -> String {
    let mut sorted = days.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.len() == Weekday::ALL.len() {
        return "every day".to_owned();
    }
    // Runs of days in a row; three or more read "Monday to Friday".
    let mut parts: Vec<String> = Vec::new();
    let mut run: Vec<Weekday> = Vec::new();
    let flush = |run: &mut Vec<Weekday>, parts: &mut Vec<String>| {
        match run.as_slice() {
            [] => {}
            [first, .., last] if run.len() >= 3 => {
                parts.push(format!("{} to {}", day(*first), day(*last)));
            }
            some => parts.extend(some.iter().map(|d| day(*d).to_owned())),
        }
        run.clear();
    };
    for d in sorted {
        if run.last().is_some_and(|last| last.index() + 1 != d.index()) {
            flush(&mut run, &mut parts);
        }
        run.push(d);
    }
    flush(&mut run, &mut parts);
    match parts.as_slice() {
        [] => "no day".to_owned(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// "22:00 to 06:00 (past midnight), Monday to Friday".
pub(crate) fn window(window: &ChargingWindow) -> String {
    format!(
        "{} to {}{}, {}",
        window.start,
        window.end,
        if window.end < window.start {
            " (past midnight)"
        } else {
            ""
        },
        days(&window.days)
    )
}

/// A timer's hours, or "not set".
pub(crate) fn timer(timer: &ReportedTimer) -> String {
    match timer {
        ReportedTimer::Set(w) => window(w),
        ReportedTimer::NotSet => "not set".to_owned(),
    }
}

/// "the first timer (fields `_00`)".
pub(crate) fn timer_name(slot: usize) -> String {
    let which = match slot {
        0 => "first",
        1 => "second",
        _ => "other",
    };
    format!("the {which} timer (fields `_{slot:02}`)")
}

/// "the first timer (fields `_00`): 22:00 to 06:00, ...; the second ...".
pub(crate) fn timers(timers: &[ReportedTimer]) -> String {
    timers
        .iter()
        .enumerate()
        .map(|(slot, t)| format!("{}: {}", timer_name(slot), timer(t)))
        .collect::<Vec<_>>()
        .join("; ")
}

/// How the answer came, in words.
pub(crate) fn wrapping(wrapping: Wrapping) -> String {
    if wrapping.as_text {
        format!(
            "{}, sent as text inside a JSON string (JSON encoded twice)",
            outer_words(wrapping.outer)
        )
    } else {
        outer_words(wrapping.outer).to_owned()
    }
}

/// One timer's fields exactly as the cloud sent them (only these: they are
/// the timer's hours and days), e.g. `hourstart_00 = 22, ...,
/// daysofweek_00 = "12345"`.
pub(crate) fn fields(object: &Map<String, Value>, slot: usize) -> String {
    TIMER_FIELDS
        .iter()
        .map(|name| {
            let name = timer_field(name, slot);
            match object.get(&name) {
                Some(value) => {
                    let mut text = value.to_string();
                    if text.chars().count() > 24 {
                        text = format!("{}…", text.chars().take(24).collect::<String>());
                    }
                    format!("{name} = {text}")
                }
                None => format!("{name} missing"),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A wait in seconds as the person reads it: "0.4 s", "12 s", "2 min 5 s".
/// `second` is how long a second is (tests shorten it).
pub(crate) fn wait(elapsed: Duration, second: Duration) -> String {
    let seconds = elapsed.as_secs_f64() / second.as_secs_f64().max(f64::EPSILON);
    if seconds < 10.0 {
        format!("{seconds:.1} s")
    } else if seconds < 60.0 {
        format!("{seconds:.0} s")
    } else {
        let whole = seconds.round() as u64;
        match whole % 60 {
            0 => format!("{} min", whole / 60),
            rest => format!("{} min {rest} s", whole / 60),
        }
    }
}

/// "2 min" for a number of seconds.
pub(crate) fn seconds(seconds: u64) -> String {
    wait(Duration::from_secs(seconds), Duration::from_secs(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Weekday::*;

    #[test]
    fn days_read_like_a_person_says_them() {
        assert_eq!(days(&Weekday::ALL), "every day");
        assert_eq!(
            days(&[Friday, Monday, Tuesday, Wednesday, Thursday]),
            "Monday to Friday"
        );
        assert_eq!(days(&[Saturday, Sunday]), "Saturday and Sunday");
        assert_eq!(
            days(&[Monday, Wednesday, Friday]),
            "Monday, Wednesday and Friday"
        );
        assert_eq!(
            days(&[Monday, Tuesday, Wednesday, Saturday]),
            "Monday to Wednesday and Saturday"
        );
        assert_eq!(days(&[Sunday]), "Sunday");
    }

    #[test]
    fn waits_read_in_seconds_and_minutes() {
        let s = Duration::from_secs(1);
        assert_eq!(wait(Duration::from_millis(400), s), "0.4 s");
        assert_eq!(wait(Duration::from_secs(12), s), "12 s");
        assert_eq!(wait(Duration::from_secs(125), s), "2 min 5 s");
        assert_eq!(seconds(120), "2 min");
        // A shortened second (tests).
        assert_eq!(
            wait(Duration::from_millis(30), Duration::from_millis(10)),
            "3.0 s"
        );
    }
}
