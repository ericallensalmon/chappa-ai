//! Row names taken from a terminal title. Agent CLIs put a status symbol in
//! front of their title (a spinner frame while they work, a hand while they
//! wait for an answer, a mark when they are idle) and change it every few
//! moments; a row named after the title would flicker and read `✳ Fixing
//! the parser`. The symbol says what the program is doing right now, which
//! the row's status dot already says, so it is taken off. Only symbols on
//! the list below go: an emoji someone put in a title on purpose stays.

/// The status symbols programs put in front of their titles: spinner
/// frames, idle and attention marks. Braille spinner cells
/// (U+2800–U+28FF) are matched by range in [`is_status_symbol`].
const STATUS_SYMBOLS: &[char] = &[
    '·', '•', '✢', '✣', '✤', '✥', '✦', '✧', '✱', '✲', '✳', '✴', '✵', '✶', '✷', '✸', '✹', '✺', '✻',
    '✼', '✽', '✾', '✿', '❀', '◇', '◆', '◐', '◑', '◒', '◓', '○', '●', '✋', '⏳', '⌛',
];

/// Emoji presentation selector: `✋\u{fe0f}` is the same hand.
const VARIATION_SELECTOR: char = '\u{fe0f}';

fn is_status_symbol(c: char) -> bool {
    STATUS_SYMBOLS.contains(&c) || ('\u{2800}'..='\u{28ff}').contains(&c)
}

/// `title` without its leading status symbols and the space after each.
/// A symbol counts only when a space (or the end of the title) follows it,
/// so a title that merely starts with one of these characters as part of a
/// word keeps it. Other leading emoji are left alone.
pub fn strip_status_symbols(title: &str) -> &str {
    let mut rest = title;
    loop {
        let mut chars = rest.chars();
        let Some(first) = chars.next() else {
            return rest;
        };
        if !is_status_symbol(first) {
            return rest;
        }
        let after = chars.as_str();
        let after = after.strip_prefix(VARIATION_SELECTOR).unwrap_or(after);
        if !(after.is_empty() || after.starts_with(char::is_whitespace)) {
            return rest;
        }
        rest = after.trim_start();
    }
}

#[cfg(test)]
mod tests {
    use super::strip_status_symbols as strip;

    #[test]
    fn a_leading_status_symbol_and_its_space_go() {
        assert_eq!(strip("✳ Fixing the parser"), "Fixing the parser");
        assert_eq!(strip("✋ Action required"), "Action required");
        assert_eq!(strip("✋\u{fe0f} Action required"), "Action required");
        assert_eq!(strip("⠂ Running tests"), "Running tests");
        assert_eq!(strip("⠐ Running tests"), "Running tests");
        assert_eq!(strip("✶  two spaces"), "two spaces");
        // Two in a row (a spinner frame in front of an idle mark).
        assert_eq!(strip("⠂ ✳ Claude Code"), "Claude Code");
        // Only the symbol: nothing is left, and the row falls back to its
        // name.
        assert_eq!(strip("✳"), "");
        assert_eq!(strip("✳ "), "");
    }

    #[test]
    fn other_emoji_and_symbols_inside_a_word_stay() {
        assert_eq!(strip("🚀 deploy"), "🚀 deploy");
        assert_eq!(strip("🔥✳ hot"), "🔥✳ hot");
        assert_eq!(strip("●REC"), "●REC");
        assert_eq!(strip("vim ✳ notes"), "vim ✳ notes");
        assert_eq!(strip("C:\\work - vim"), "C:\\work - vim");
        assert_eq!(strip(""), "");
        assert_eq!(strip("  plain"), "  plain");
    }
}
