//! Shared by the Hub's tests that check a secret never leaves it.

/// Whether the digits of a settings PIN show in `text` (an answer, a file,
/// the log) as a value of their own: the PIN's digits with nothing on
/// either side that would make them part of a longer word or number (a
/// letter, a digit, or a decimal point with more digits beyond it).
///
/// That is how a PIN is written wherever it could leak: `"2468"`, `2468`
/// in JSON, `pin=2468` or `pin: "2468"` in the log, "The PIN is 2468." in a
/// sentence. A plain substring search (`text.contains(pin)`) also matched
/// the same digits inside other numbers, which every answer and log has:
/// a timestamp (`…45.882468Z`), a port (`127.0.0.1:52468`), an id or a
/// count, and failed tests now and then although nothing leaked. Tested by
/// `tests/pin_search.rs`.
pub fn shows_pin(text: &str, pin: &str) -> bool {
    text.match_indices(pin).any(|(at, _)| {
        let mut before = text[..at].chars().rev();
        let mut after = text[at + pin.len()..].chars();
        let joined_before = joins(before.next(), before.next());
        let joined_after = joins(after.next(), after.next());
        !joined_before && !joined_after
    })
}

/// Whether `next` (the character beside the digits) and `beyond` (the one
/// after it) make them part of a longer word or number.
fn joins(next: Option<char>, beyond: Option<char>) -> bool {
    match next {
        Some(c) if c.is_alphanumeric() => true,
        // `1.2468`, `2468.5`, a time's fraction of a second; not the full
        // stop of a sentence.
        Some('.') => beyond.is_some_and(|c| c.is_ascii_digit()),
        _ => false,
    }
}
