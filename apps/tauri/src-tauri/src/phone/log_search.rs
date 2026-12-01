//! The search the phone's tests use to show a short number (an
//! invitation's, read out as "481 273") never reaches the log.
//!
//! The same rule as the Hub's tests' search for a settings PIN
//! (`crates/vesta-hub/tests/common/mod.rs`, `shows_pin`), written here so
//! the app's tests need nothing of another crate's tests: the number shows
//! when it stands as a value of its own, with nothing on either side that
//! would make it part of a longer word or number (a letter, a digit, or a
//! decimal point with more digits beyond it).
//!
//! That is how it would be written wherever it could leak: `"481273"` or
//! `481273` in JSON, `number=481273` or `number="481 273"` in the log,
//! `Number("481273")` in a debug print, "The number is 481 273." in a
//! sentence. A plain substring search (`log.contains("481273")`) also
//! matched the same six digits inside other numbers, which every log has
//! (a time's fraction of a second, `…45.481273Z`; a longer count; an id),
//! and failed the invitation's test now and then although nothing leaked.

/// Whether `number` (either form: `"481 273"` or `"481273"`) shows in
/// `text` as a value of its own.
pub(super) fn shows_number(text: &str, number: &str) -> bool {
    if number.is_empty() {
        return false;
    }
    text.match_indices(number).any(|(at, _)| {
        let mut before = text[..at].chars().rev();
        let mut after = text[at + number.len()..].chars();
        let joined_before = joins(before.next(), before.next());
        let joined_after = joins(after.next(), after.next());
        !joined_before && !joined_after
    })
}

/// Whether `next` (the character beside the number) and `beyond` (the one
/// after it) make it part of a longer word or number.
fn joins(next: Option<char>, beyond: Option<char>) -> bool {
    match next {
        Some(c) if c.is_alphanumeric() => true,
        // `1.481273`, `481273.5`, a time's fraction of a second; not the
        // full stop of a sentence.
        Some('.') => beyond.is_some_and(|c| c.is_ascii_digit()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::shows_number;

    /// How the invitation's test checks it: as read out, and as typed.
    const READ_OUT: &str = "481 273";
    const DIGITS: &str = "481273";

    #[test]
    fn finds_the_number_however_it_would_leak() {
        for text in [
            // In JSON, as a string and as a number.
            r#"{"number":"481273"}"#,
            r#"{"number":481273}"#,
            r#"{"number": 481273, "role": "member"}"#,
            r#"["135790", "481273"]"#,
            // In the log, as a field and in a debug print.
            "INFO vesta_link::invite: let in number=481273 role=member",
            r#"DEBUG vesta_app::phone: typed=Number("481273")"#,
            "number: 481273",
            // Inside a sentence, at its start, at its end, alone.
            "The number is 481273.",
            "The number 481273 was wrong",
            "481273 was wrong",
            "the number was 481273",
            "481273",
            // Next to other digits that are not part of it.
            "(481273)",
            "481273,135790",
            "135790 481273",
        ] {
            assert!(shows_number(text, DIGITS), "missed it in {text:?}");
        }
        for text in [
            r#"{"number":"481 273"}"#,
            r#"INFO vesta_app::phone: shown number="481 273""#,
            "The number is 481 273.",
            "481 273",
            "Type 481 273 at home",
        ] {
            assert!(shows_number(text, READ_OUT), "missed it in {text:?}");
        }
    }

    #[test]
    fn never_trips_on_the_digits_inside_another_number_or_word() {
        for text in [
            // Times: a fraction of a second, with and without an offset.
            r#"{"at":"2026-12-01T13:23:45.481273Z"}"#,
            "2026-12-01T13:23:45.481273+00:00",
            "2026-12-01T13:23:45.9481273Z",
            // A longer number, a decimal, a duration.
            r#"{"bytes":14812730}"#,
            "4812731",
            r#"{"elapsed":1.481273}"#,
            "481273.5 ms",
            "took 481273µs",
            // Ids, keys and hashes.
            "phone-a481273b",
            r#"{"etag":"\"f481273e\""}"#,
            "endpoint 9c481273ab01",
            "node=7f3a481273",
        ] {
            // Each holds the digits: the plain substring search tripped on it.
            assert!(text.contains(DIGITS), "{text:?}");
            assert!(!shows_number(text, DIGITS), "tripped on {text:?}");
        }
        for text in ["1481 273", "481 2730", "at 12:00.481 273", "id a481 273"] {
            assert!(text.contains(READ_OUT), "{text:?}");
            assert!(!shows_number(text, READ_OUT), "tripped on {text:?}");
        }
        assert!(!shows_number("anything", ""));
    }
}
