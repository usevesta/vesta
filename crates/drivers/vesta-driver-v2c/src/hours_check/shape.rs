//! The cloud's answer with every value replaced by its type and its names
//! kept (`--save-shape`): the undocumented shape of `/device/reported`, so
//! it can become a test fixture with nothing personal in it.

use std::io::Write;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::{Seen, Session};

/// What a value is replaced by.
fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "<null>",
        Value::Bool(_) => "<boolean>",
        Value::Number(_) => "<number>",
        Value::String(_) => "<string>",
        Value::Array(_) | Value::Object(_) => "<?>",
    }
}

/// `value` with every value replaced by its type. Names are kept, except
/// one that holds a secret (`hidden`), which becomes `<hidden name N>`.
pub(crate) fn of(value: &Value, hidden: &dyn Fn(&str) -> bool) -> Value {
    let mut count = 0;
    of_counting(value, hidden, &mut count)
}

fn of_counting(value: &Value, hidden: &dyn Fn(&str) -> bool, count: &mut usize) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| of_counting(item, hidden, count))
                .collect(),
        ),
        Value::Object(object) => {
            let mut shape = Map::new();
            for (name, value) in object {
                let name = if hidden(name) {
                    *count += 1;
                    format!("<hidden name {count}>")
                } else {
                    name.clone()
                };
                shape.insert(name, of_counting(value, hidden, count));
            }
            Value::Object(shape)
        }
        other => Value::String(kind(other).to_owned()),
    }
}

/// The document saved for one answer: what it is, how it came, its shape.
pub(crate) fn document(body: &[u8], hidden: &dyn Fn(&str) -> bool) -> Value {
    let about = "The shape of V2C's GET /device/reported answer, saved by `vesta-hubd \
                 v2c-hours --save-shape`: every value replaced by its type, names kept.";
    match serde_json::from_slice::<Value>(body) {
        Err(_) => json!({ "about": about, "answer_is_json": false }),
        Ok(Value::String(text)) => match serde_json::from_str::<Value>(&text) {
            Ok(inner) => json!({
                "about": about,
                "answer_is_json": true,
                "sent_as_text_inside_a_json_string": true,
                "shape": of(&inner, hidden),
            }),
            Err(_) => json!({
                "about": about,
                "answer_is_json": true,
                "sent_as_text_inside_a_json_string": false,
                "shape": "<string>",
            }),
        },
        Ok(value) => json!({
            "about": about,
            "answer_is_json": true,
            "sent_as_text_inside_a_json_string": false,
            "shape": of(&value, hidden),
        }),
    }
}

/// Writes `text` to a new file: never over an existing one (it could be
/// the hub's config).
fn write_new(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

impl Session<'_> {
    pub(crate) fn save_shape(&mut self, path: &Path, seen: &Seen) {
        let document = {
            let out = &self.out;
            document(&seen.body, &|name: &str| out.holds_secret(name))
        };
        let text = match serde_json::to_string_pretty(&document) {
            Ok(text) => format!("{text}\n"),
            Err(_) => {
                self.out.say("  The shape could not be written out.");
                return;
            }
        };
        // Never a value: only names (with secrets hidden) and types. A
        // last check, should a secret ever slip through anyway.
        if self.out.holds_secret(&text) {
            self.out
                .say("  The shape was not saved: it would have held something to keep private.");
            return;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "the file".to_owned());
        match write_new(path, &text) {
            Ok(()) => self.out.say(format!(
                "  Saved the shape of this answer to {name}: every value replaced by its type, \
                 names kept. Read it before sending it."
            )),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.out.say(format!(
                    "  The shape was not saved: {name} already exists (it is never overwritten)."
                ))
            }
            Err(_) => self.out.say(format!(
                "  The shape was not saved: {name} could not be written."
            )),
        }
    }
}
