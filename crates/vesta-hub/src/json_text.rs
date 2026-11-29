//! Small edits to the text of a JSON document that leave every other byte
//! as it was: `config.json` is the household's file, and an installer may
//! have laid it out, commented on it in a field of their own, or keep it in
//! version control. Used by [`crate::JsonConfigStore`].
//!
//! Every function works on byte offsets of a document that already parsed
//! as JSON, and returns `None` for anything it does not expect. Callers
//! trust a result only when it reads back as exactly the intended document
//! and otherwise write the whole document again.

use std::ops::Range;

/// One member of an object: `"key": value`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Member {
    pub(crate) key: String,
    /// Where the key's opening quote is.
    pub(crate) key_start: usize,
    pub(crate) value: Range<usize>,
}

/// Replace `range` of the text with `with`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Splice {
    pub(crate) range: Range<usize>,
    pub(crate) with: String,
}

/// Where a new member goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place<'a> {
    /// Right after this member (or last, if there is none).
    After(&'a str),
    /// Right before this member (or last, if there is none).
    Before(&'a str),
    Last,
}

pub(crate) fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

/// The closing quote of the string that opens at `open`.
pub(crate) fn string_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut at = open + 1;
    loop {
        match bytes.get(at)? {
            b'\\' => at += 2,
            b'"' => return Some(at),
            _ => at += 1,
        }
    }
}

/// The `]` or `}` that closes the list or object opening at `open`.
pub(crate) fn list_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut at = open;
    loop {
        match bytes.get(at)? {
            b'"' => at = string_end(bytes, at)?,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
        at += 1;
    }
}

/// Just past the value that starts at `start`.
fn value_end(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start)? {
        b'"' => string_end(bytes, start).map(|end| end + 1),
        b'{' | b'[' => list_end(bytes, start).map(|end| end + 1),
        _ => {
            let mut at = start;
            while bytes
                .get(at)
                .is_some_and(|b| !b.is_ascii_whitespace() && !matches!(b, b',' | b'}' | b']'))
            {
                at += 1;
            }
            (at > start).then_some(at)
        }
    }
}

/// Where the list under `key` of the root object opens and closes (byte
/// indexes of `[` and its `]`).
pub(crate) fn root_list(text: &str, key: &str) -> Option<(usize, usize)> {
    let root = skip_space(text.as_bytes(), 0);
    let member = members(text, root)?
        .into_iter()
        .find(|member| member.key == key)?;
    let bytes = text.as_bytes();
    (bytes.get(member.value.start) == Some(&b'['))
        .then(|| (member.value.start, member.value.end - 1))
}

/// The members of the object that opens at `open`, in order.
pub(crate) fn members(text: &str, open: usize) -> Option<Vec<Member>> {
    let bytes = text.as_bytes();
    if bytes.get(open) != Some(&b'{') {
        return None;
    }
    let mut found = Vec::new();
    let mut at = skip_space(bytes, open + 1);
    if bytes.get(at) == Some(&b'}') {
        return Some(found);
    }
    loop {
        if bytes.get(at) != Some(&b'"') {
            return None;
        }
        let key_end = string_end(bytes, at)?;
        let key: String = serde_json::from_str(text.get(at..=key_end)?).ok()?;
        let colon = skip_space(bytes, key_end + 1);
        if bytes.get(colon) != Some(&b':') {
            return None;
        }
        let start = skip_space(bytes, colon + 1);
        let end = value_end(bytes, start)?;
        found.push(Member {
            key,
            key_start: at,
            value: start..end,
        });
        at = skip_space(bytes, end);
        match bytes.get(at)? {
            b',' => at = skip_space(bytes, at + 1),
            b'}' => return Some(found),
            _ => return None,
        }
    }
}

/// The elements of the list that opens at `open`, in order.
pub(crate) fn elements(text: &str, open: usize) -> Option<Vec<Range<usize>>> {
    let bytes = text.as_bytes();
    if bytes.get(open) != Some(&b'[') {
        return None;
    }
    let mut found = Vec::new();
    let mut at = skip_space(bytes, open + 1);
    if bytes.get(at) == Some(&b']') {
        return Some(found);
    }
    loop {
        let end = value_end(bytes, at)?;
        found.push(at..end);
        at = skip_space(bytes, end);
        match bytes.get(at)? {
            b',' => at = skip_space(bytes, at + 1),
            b']' => return Some(found),
            _ => return None,
        }
    }
}

/// The whitespace that starts the line `at` is on.
fn line_indent(text: &str, at: usize) -> &str {
    let line_start = text
        .get(..at)
        .and_then(|head| head.rfind('\n'))
        .map_or(0, |nl| nl + 1);
    let line = text.get(line_start..).unwrap_or("");
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// Whether `at` is the first thing on its line.
fn starts_line(text: &str, at: usize) -> bool {
    let line_start = text
        .get(..at)
        .and_then(|head| head.rfind('\n'))
        .map_or(0, |nl| nl + 1);
    text.get(line_start..at)
        .is_some_and(|before| before.bytes().all(|b| b == b' ' || b == b'\t'))
}

/// `value` as pretty JSON indented by `unit`, its later lines starting with
/// `indent` (the indentation of the line it is written on).
pub(crate) fn encode(value: &serde_json::Value, indent: &str, unit: &str) -> Option<String> {
    use serde::Serialize;
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(unit.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    value.serialize(&mut serializer).ok()?;
    let text = String::from_utf8(out).ok()?;
    Some(text.replace('\n', &format!("\n{indent}")))
}

/// The indentation step of the object opening at `open`: how much deeper
/// its first member sits than the object's own line. Two spaces when that
/// cannot be told.
fn indent_unit<'a>(text: &'a str, open: usize, members: &[Member]) -> &'a str {
    let Some(first) = members.first() else {
        return "  ";
    };
    if !starts_line(text, first.key_start) {
        return "  ";
    }
    let outer = line_indent(text, open);
    line_indent(text, first.key_start)
        .strip_prefix(outer)
        .filter(|unit| !unit.is_empty())
        .unwrap_or("  ")
}

/// Splices that set member `key` of the object opening at `open` to
/// `value`, or remove it with `None`. The new value is written as
/// pretty JSON in the object's own style; nothing else changes.
pub(crate) fn set_member(
    text: &str,
    open: usize,
    key: &str,
    value: Option<&serde_json::Value>,
    place: Place<'_>,
) -> Option<Vec<Splice>> {
    let members = members(text, open)?;
    let unit = indent_unit(text, open, &members);
    let index = members.iter().position(|member| member.key == key);
    match (index, value) {
        (Some(index), Some(value)) => {
            let member = &members[index];
            let indent = line_indent(text, member.key_start);
            Some(vec![Splice {
                range: member.value.clone(),
                with: encode(value, indent, unit)?,
            }])
        }
        (Some(index), None) => {
            let range = match (index.checked_sub(1), members.get(index + 1)) {
                // `, "key": value` after the one before it.
                (Some(before), _) => members[before].value.end..members[index].value.end,
                // The first of several: up to the next key.
                (None, Some(next)) => members[index].key_start..next.key_start,
                (None, None) => members[index].key_start..members[index].value.end,
            };
            Some(vec![Splice {
                range,
                with: String::new(),
            }])
        }
        (None, None) => Some(Vec::new()),
        (None, Some(value)) => {
            let encoded_key = serde_json::to_string(key).ok()?;
            let anchor = match place {
                Place::After(other) | Place::Before(other) => {
                    members.iter().position(|member| member.key == other)
                }
                Place::Last => None,
            };
            let Some(last) = members.last() else {
                // An empty object: `{"key": value}`.
                let indent = line_indent(text, open);
                let with = format!("{encoded_key}: {}", encode(value, indent, unit)?);
                return Some(vec![Splice {
                    range: open + 1..open + 1,
                    with,
                }]);
            };
            let (neighbour, before) = match (anchor, place) {
                (Some(anchor), Place::Before(_)) => (&members[anchor], true),
                (Some(anchor), _) => (&members[anchor], false),
                (None, _) => (last, false),
            };
            let indent = line_indent(text, neighbour.key_start);
            let separator = if starts_line(text, neighbour.key_start) {
                format!("\n{indent}")
            } else {
                " ".to_owned()
            };
            let member = format!("{encoded_key}: {}", encode(value, indent, unit)?);
            let splice = if before {
                Splice {
                    range: neighbour.key_start..neighbour.key_start,
                    with: format!("{member},{separator}"),
                }
            } else {
                Splice {
                    range: neighbour.value.end..neighbour.value.end,
                    with: format!(",{separator}{member}"),
                }
            };
            Some(vec![splice])
        }
    }
}

/// The splice that removes element `index` of the list opening at `open`,
/// with the comma and space that separate it.
pub(crate) fn remove_element(text: &str, open: usize, index: usize) -> Option<Splice> {
    let elements = elements(text, open)?;
    elements.get(index)?;
    let range = match (index.checked_sub(1), elements.get(index + 1)) {
        (Some(before), _) => elements[before].end..elements[index].end,
        (None, Some(next)) => elements[index].start..next.start,
        // The only one: the list becomes `[]`.
        (None, None) => open + 1..list_end(text.as_bytes(), open)?,
    };
    Some(Splice {
        range,
        with: String::new(),
    })
}

/// `text` with every splice applied. `None` if two of them overlap.
pub(crate) fn apply(text: &str, mut splices: Vec<Splice>) -> Option<String> {
    splices.sort_by(|a, b| {
        b.range
            .start
            .cmp(&a.range.start)
            .then(b.range.end.cmp(&a.range.end))
    });
    let mut out = text.to_owned();
    let mut limit = text.len();
    for splice in splices {
        if splice.range.end > limit || splice.range.start > splice.range.end {
            return None;
        }
        out.get(splice.range.clone())?;
        out.replace_range(splice.range.clone(), &splice.with);
        limit = splice.range.start;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn finds_members_and_elements() {
        let text = r#"{ "a": 1, "b" : [true, {"c": "}\"]"}], "d":null }"#;
        let found = members(text, 0).unwrap();
        let keys: Vec<&str> = found.iter().map(|member| member.key.as_str()).collect();
        assert_eq!(keys, ["a", "b", "d"]);
        assert_eq!(&text[found[0].value.clone()], "1");
        assert_eq!(&text[found[1].value.clone()], r#"[true, {"c": "}\"]"}]"#);
        assert_eq!(&text[found[2].value.clone()], "null");
        let list = elements(text, found[1].value.start).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(&text[list[1].clone()], r#"{"c": "}\"]"}"#);

        assert_eq!(members("{ }", 0).unwrap(), []);
        assert_eq!(elements("[\n]", 0).unwrap(), Vec::<Range<usize>>::new());
        for broken in [
            "{ \"a\" 1 }",
            "{ \"a\": 1 \"b\": 2 }",
            "[1 2]",
            "{ \"a\": }",
            "x",
        ] {
            let open = skip_space(broken.as_bytes(), 0);
            assert!(
                members(broken, open).is_none() && elements(broken, open).is_none(),
                "{broken}"
            );
        }
    }

    fn set(text: &str, key: &str, value: Option<serde_json::Value>, place: Place<'_>) -> String {
        apply(
            text,
            set_member(text, 0, key, value.as_ref(), place).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn sets_members_in_the_object_style() {
        let text = "{\n\t\"id\": \"a\",\n\t\"name\": \"A\",\n\t\"config\": { \"x\": 1 }\n}";
        assert_eq!(
            set(text, "name", Some(json!("B")), Place::Last),
            "{\n\t\"id\": \"a\",\n\t\"name\": \"B\",\n\t\"config\": { \"x\": 1 }\n}"
        );
        assert_eq!(
            set(text, "room", Some(json!("hall")), Place::After("name")),
            "{\n\t\"id\": \"a\",\n\t\"name\": \"A\",\n\t\"room\": \"hall\",\n\t\"config\": { \"x\": 1 }\n}"
        );
        assert_eq!(
            set(
                text,
                "rooms",
                Some(json!({ "k": { "name": "K" } })),
                Place::Before("config")
            ),
            "{\n\t\"id\": \"a\",\n\t\"name\": \"A\",\n\t\"rooms\": {\n\t\t\"k\": {\n\t\t\t\"name\": \"K\"\n\t\t}\n\t},\n\t\"config\": { \"x\": 1 }\n}"
        );
        assert_eq!(
            set(text, "endpoints", Some(json!({})), Place::Last),
            "{\n\t\"id\": \"a\",\n\t\"name\": \"A\",\n\t\"config\": { \"x\": 1 },\n\t\"endpoints\": {}\n}"
        );
        // Removing: the member and the comma before it (or after it, for
        // the first one).
        assert_eq!(
            set(text, "name", None, Place::Last),
            "{\n\t\"id\": \"a\",\n\t\"config\": { \"x\": 1 }\n}"
        );
        assert_eq!(
            set(text, "id", None, Place::Last),
            "{\n\t\"name\": \"A\",\n\t\"config\": { \"x\": 1 }\n}"
        );
        assert_eq!(set(text, "missing", None, Place::Last), text);

        // One line stays one line.
        let line = r#"{ "id": "a", "name": "A" }"#;
        assert_eq!(
            set(line, "room", Some(json!("hall")), Place::After("name")),
            r#"{ "id": "a", "name": "A", "room": "hall" }"#
        );
        assert_eq!(set(line, "id", None, Place::Last), r#"{ "name": "A" }"#);
        assert_eq!(set("{}", "a", Some(json!(1)), Place::Last), r#"{"a": 1}"#);
    }

    #[test]
    fn removes_elements_with_their_separator() {
        let text = "[\n  { \"id\": \"a\" },\n  { \"id\": \"b\" },\n  { \"id\": \"c\" }\n]";
        let without = |index| apply(text, vec![remove_element(text, 0, index).unwrap()]).unwrap();
        assert_eq!(
            without(0),
            "[\n  { \"id\": \"b\" },\n  { \"id\": \"c\" }\n]"
        );
        assert_eq!(
            without(1),
            "[\n  { \"id\": \"a\" },\n  { \"id\": \"c\" }\n]"
        );
        assert_eq!(
            without(2),
            "[\n  { \"id\": \"a\" },\n  { \"id\": \"b\" }\n]"
        );
        assert!(remove_element(text, 0, 3).is_none());
        let one = "[\n  1\n]";
        assert_eq!(
            apply(one, vec![remove_element(one, 0, 0).unwrap()]).unwrap(),
            "[]"
        );
    }

    #[test]
    fn overlapping_splices_are_refused() {
        let splice = |range: Range<usize>| Splice {
            range,
            with: "x".to_owned(),
        };
        assert_eq!(
            apply("abcdef", vec![splice(1..3), splice(3..3)]).unwrap(),
            "axxdef"
        );
        assert!(apply("abcdef", vec![splice(1..4), splice(2..5)]).is_none());
        assert!(apply("abc", vec![splice(2..9)]).is_none());
    }
}
