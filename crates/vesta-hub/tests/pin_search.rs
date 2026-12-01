//! The search the Hub's tests use to show a settings PIN never leaves it
//! (`common::shows_pin`): it must find the PIN wherever it could leak, and
//! never trip on the same digits inside another number.

mod common;

use common::shows_pin;

const PIN: &str = "2468";

#[test]
fn finds_the_pin_however_it_would_leak() {
    for text in [
        // In JSON, as a string and as a number.
        r#"{"pin":"2468"}"#,
        r#"{"pin":2468}"#,
        r#"{"pin": 2468, "role": "member"}"#,
        r#"["1357", "2468"]"#,
        // In the log, as a field and in a debug print.
        "INFO vesta_hub: settings changed pin=2468 role=admin",
        r#"DEBUG vesta_hub: answer=Pin("2468")"#,
        "pin: 2468",
        // Inside a sentence, at its start, at its end, alone.
        "The PIN is 2468.",
        "The PIN 2468 was wrong",
        "2468 was wrong",
        "the PIN was 2468",
        "2468",
        // Next to other digits that are not part of it.
        "(2468)",
        "2468,1357",
        "1357 2468",
    ] {
        assert!(shows_pin(text, PIN), "missed it in {text:?}");
    }
    // An 8-digit PIN too (the phones' tests).
    assert!(shows_pin(r#"{"current":"73519264"}"#, "73519264"));
    assert!(shows_pin("pin=73519264", "73519264"));
}

#[test]
fn never_trips_on_the_digits_inside_another_number_or_word() {
    for text in [
        // Times: a fraction of a second, with and without an offset.
        r#"{"at":"2026-12-01T13:23:45.882468Z"}"#,
        r#"{"at":"2026-12-01T13:23:45.2468Z"}"#,
        "2026-12-01T13:23:45.2468+00:00",
        // A port, a longer number, a decimal, a count.
        "listening on 127.0.0.1:52468",
        r#"{"bytes":124689}"#,
        "24680",
        r#"{"power":1.2468}"#,
        "2468.5 kWh",
        // Ids and hashes.
        "phone-a2468b",
        r#"{"etag":"\"f2468e\""}"#,
        "endpoint 9c2468ab01",
    ] {
        // Each holds the digits: the plain substring search tripped on it.
        assert!(text.contains(PIN), "{text:?}");
        assert!(!shows_pin(text, PIN), "tripped on {text:?}");
    }
}
