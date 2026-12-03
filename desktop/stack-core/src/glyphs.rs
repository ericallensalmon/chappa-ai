//! Characters that do not show as themselves, and text that only looks
//! like other text.
//!
//! An approval prompt has to read exactly like what will happen. The
//! characters in [`INVISIBLE`] draw nothing (or nothing that tells them
//! apart from a space or from no character at all) yet still reach a
//! program: bidi overrides reorder what is read, tag characters carry a
//! whole hidden message, a zero-width joiner splits a word. Prompts show
//! them as `\u{…}` instead ([`crate::trust::visible`]), and text that is
//! handed on unseen (an agent's prompt, an env value) refuses them.
//!
//! The webview keeps the same table (`ui/src/visible.ts`); both sides are
//! tested against `invisible_chars.json` beside this crate's manifest, so a
//! range added on one side and not the other fails a test.

/// Inclusive code point ranges shown as `\u{…}` in prompts: the C1
/// controls, and the format, joiner, bidi, filler, tag and variation
/// characters that render as nothing or as blank space. C0 controls and DEL
/// are not here; prompts draw those as Control Pictures glyphs.
pub const INVISIBLE: &[(u32, u32)] = &[
    (0x0080, 0x009f),   // C1 controls
    (0x00ad, 0x00ad),   // soft hyphen
    (0x034f, 0x034f),   // combining grapheme joiner
    (0x061c, 0x061c),   // Arabic letter mark
    (0x115f, 0x1160),   // Hangul choseong / jungseong fillers
    (0x17b4, 0x17b5),   // Khmer inherent vowels
    (0x180b, 0x180f),   // Mongolian variation selectors, vowel separator
    (0x200b, 0x200f),   // zero-width space / joiners, LRM, RLM
    (0x2028, 0x202e),   // line / paragraph separators, bidi embeddings
    (0x2060, 0x2064),   // word joiner, invisible operators
    (0x2066, 0x206f),   // bidi isolates, deprecated format characters
    (0x2800, 0x2800),   // braille pattern blank
    (0x3164, 0x3164),   // Hangul filler
    (0xfe00, 0xfe0f),   // variation selectors
    (0xfeff, 0xfeff),   // zero-width no-break space (BOM)
    (0xffa0, 0xffa0),   // halfwidth Hangul filler
    (0xfff9, 0xfffb),   // interlinear annotation
    (0x1bca0, 0x1bca3), // shorthand format controls
    (0x1d173, 0x1d17a), // musical symbol format characters
    (0xe0000, 0xe007f), // tag characters
    (0xe0100, 0xe01ef), // variation selectors supplement
];

/// Whether `c` is in [`INVISIBLE`].
pub fn is_invisible(c: char) -> bool {
    let cp = c as u32;
    INVISIBLE.iter().any(|&(lo, hi)| (lo..=hi).contains(&cp))
}

/// The first character of `text` that would not show as itself in a
/// prompt: a control character other than those `allowed`, or one in
/// [`INVISIBLE`].
pub fn first_hidden(text: &str, allowed: &[char]) -> Option<char> {
    text.chars()
        .find(|&c| (c.is_control() && !allowed.contains(&c)) || is_invisible(c))
}

/// Scripts whose letters are drawn alike often enough that mixing them in
/// one name is how a look-alike is made (`Trаcker` with a Cyrillic `а`).
/// Fullwidth Latin counts as its own script: `Ｔracker` is not `Tracker`.
fn script_of(c: char) -> Option<&'static str> {
    if !c.is_alphabetic() {
        return None;
    }
    let cp = c as u32;
    Some(match cp {
        0x0041..=0x005a
        | 0x0061..=0x007a
        | 0x00c0..=0x024f
        | 0x1e00..=0x1eff
        | 0x2c60..=0x2c7f
        | 0xa720..=0xa7ff => "Latin",
        0xff21..=0xff3a | 0xff41..=0xff5a => "fullwidth Latin",
        0x0370..=0x03ff | 0x1f00..=0x1fff => "Greek",
        0x0400..=0x052f | 0x1c80..=0x1c8f | 0x2de0..=0x2dff | 0xa640..=0xa69f => "Cyrillic",
        0x0530..=0x058f => "Armenian",
        0x13a0..=0x13ff | 0xab70..=0xabbf => "Cherokee",
        _ => return None,
    })
}

/// The look-alike scripts `text` mixes, in the order they first appear;
/// empty unless it holds letters of at least two of them. A name written
/// wholly in one script is not flagged.
pub fn mixed_scripts(text: &str) -> Vec<&'static str> {
    let mut seen: Vec<&'static str> = Vec::new();
    for s in text.chars().filter_map(script_of) {
        if !seen.contains(&s) {
            seen.push(s);
        }
    }
    if seen.len() < 2 {
        seen.clear();
    }
    seen
}

/// `text` folded for comparing names people tell apart by eye: lowercased,
/// whitespace runs as one space, invisible characters dropped, and the
/// Greek and Cyrillic letters drawn like Latin ones read as those. Two names
/// with the same fold look the same on screen.
pub fn look_alike_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.trim().chars() {
        if is_invisible(c) || c.is_control() {
            continue;
        }
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        for l in c.to_lowercase() {
            out.push(latin_twin(l));
        }
    }
    out
}

/// The Latin lowercase letter a Greek, Cyrillic or fullwidth lowercase
/// letter is drawn like, or the letter itself.
fn latin_twin(c: char) -> char {
    match c {
        'а' | 'α' => 'a',
        'в' | 'β' => 'b',
        'с' | 'ϲ' => 'c',
        'ԁ' => 'd',
        'е' | 'ε' | 'ё' => 'e',
        'һ' | 'η' => 'h',
        'і' | 'ι' | 'ї' => 'i',
        'ј' => 'j',
        'к' | 'κ' => 'k',
        'м' | 'μ' => 'm',
        'н' | 'ν' => 'n',
        'о' | 'ο' => 'o',
        'р' | 'ρ' => 'p',
        'ԛ' => 'q',
        'ѕ' => 's',
        'т' | 'τ' => 't',
        'υ' => 'u',
        'ԝ' => 'w',
        'х' | 'χ' => 'x',
        'у' | 'γ' => 'y',
        'ᴢ' | 'ζ' => 'z',
        '\u{ff41}'..='\u{ff5a}' => char::from_u32(c as u32 - 0xff41 + 'a' as u32).unwrap_or(c),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table the webview's copy is also checked against.
    fn shared_table() -> Vec<(u32, u32)> {
        let raw: Vec<String> =
            serde_json::from_str(include_str!("../invisible_chars.json")).expect("valid json");
        raw.iter()
            .map(|r| {
                let (lo, hi) = r.split_once('-').expect("LO-HI");
                (
                    u32::from_str_radix(lo, 16).expect("hex"),
                    u32::from_str_radix(hi, 16).expect("hex"),
                )
            })
            .collect()
    }

    #[test]
    fn the_invisible_table_matches_the_one_the_webview_uses() {
        assert_eq!(INVISIBLE, shared_table().as_slice());
        // Sorted and disjoint, so a reader can trust each line.
        for w in INVISIBLE.windows(2) {
            assert!(w[0].0 <= w[0].1 && w[0].1 < w[1].0, "{w:x?}");
        }
    }

    #[test]
    fn invisible_covers_tags_fillers_joiners_and_selectors() {
        for c in [
            '\u{61c}',
            '\u{2060}',
            '\u{2064}',
            '\u{ad}',
            '\u{180e}',
            '\u{e0001}',
            '\u{e0041}',
            '\u{e007f}',
            '\u{fe0f}',
            '\u{e0100}',
            '\u{3164}',
            '\u{115f}',
            '\u{1160}',
            '\u{ffa0}',
            '\u{200b}',
            '\u{202e}',
            '\u{2066}',
            '\u{feff}',
            '\u{85}',
        ] {
            assert!(is_invisible(c), "U+{:04X}", c as u32);
        }
        for c in ['a', ' ', 'é', '—', '界', '🔥', '\u{301}', '\u{3000}'] {
            assert!(!is_invisible(c), "U+{:04X}", c as u32);
        }
        assert_eq!(first_hidden("a\nb", &['\n']), None);
        assert_eq!(first_hidden("a\nb", &[]), Some('\n'));
        assert_eq!(first_hidden("ok\u{e0041}", &['\n']), Some('\u{e0041}'));
    }

    #[test]
    fn mixed_scripts_flags_look_alike_names_only() {
        assert_eq!(mixed_scripts("Trаcker"), vec!["Latin", "Cyrillic"]);
        assert_eq!(mixed_scripts("Ｔracker"), vec!["fullwidth Latin", "Latin"]);
        assert_eq!(mixed_scripts("Δelta"), vec!["Greek", "Latin"]);
        assert!(mixed_scripts("Tracker 2").is_empty());
        assert!(mixed_scripts("Трекер").is_empty());
        assert!(
            mixed_scripts("Tracker 界").is_empty(),
            "CJK is not a look-alike script"
        );
        assert!(mixed_scripts("").is_empty());
    }

    #[test]
    fn look_alike_keys_match_names_that_read_the_same() {
        assert_eq!(look_alike_key("Tracker"), look_alike_key(" tracker "));
        assert_eq!(look_alike_key("Trаcker"), look_alike_key("Tracker"));
        assert_eq!(look_alike_key("Ｔｒａｃｋｅｒ"), look_alike_key("tracker"));
        assert_eq!(look_alike_key("My  Source"), look_alike_key("my source"));
        assert_eq!(look_alike_key("Tr\u{200b}acker"), look_alike_key("Tracker"));
        assert_ne!(look_alike_key("Tracker"), look_alike_key("Trackers"));
    }
}
