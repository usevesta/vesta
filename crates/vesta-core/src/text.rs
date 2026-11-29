//! Names shown to the household, whoever wrote them: the one rule, used
//! for phones (`pairing.rs`), things and rooms (`presentation.rs`).
//!
//! Names are shown in lists and sentences ("(name) was added", the list
//! with "Remove"), so characters nobody can see are dropped: control
//! characters, the ones that reorder the text around them (bidirectional
//! marks, embeddings, overrides, isolates) and the zero-width and other
//! format characters. Otherwise one name could be made to look like
//! another. (This also removes the zero-width joiners inside some emoji.)

/// Trims, drops control and invisible characters and cuts to `max`
/// characters. `None` when nothing is left. For names that come from
/// elsewhere (a phone that joins): cleaned, then kept.
pub fn clean_name(name: &str, max: usize) -> Option<String> {
    let cleaned: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control() && !is_invisible(*c))
        .take(max)
        .collect();
    let cleaned = cleaned.trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// A name a person typed, trimmed; `None` when [`clean_name`] would change
/// more than the spaces around it (an invisible or text-reordering
/// character, a control character, longer than `max`) or nothing is left.
/// Refused rather than cleaned: what is saved is what was typed.
pub fn typed_name(name: &str, max: usize) -> Option<String> {
    clean_name(name, max).filter(|cleaned| cleaned.chars().count() == name.trim().chars().count())
}

/// Unicode format characters (category Cf) and other invisible ones.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_length_follows_the_same_rule() {
        assert_eq!(clean_name("Ha\u{200B}ll lamp", 5).as_deref(), Some("Hall"));
        assert_eq!(typed_name("  Salón ", 5).as_deref(), Some("Salón"));
        assert_eq!(typed_name("Salón!", 5), None, "too long");
        assert_eq!(typed_name("Sa\u{200B}lón", 40), None, "invisible");
        assert_eq!(typed_name("\u{202E}nólaS", 40), None, "reordering");
        assert_eq!(typed_name(" \u{FEFF} ", 40), None);
    }
}
