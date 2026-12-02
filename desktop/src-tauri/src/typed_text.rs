//! Text typed into a terminal on someone's behalf: `send_input`, a typed
//! first prompt, a timer body. All of them go through here, so a message is
//! made safe to type the same way whichever route it took.
//!
//! - **Controls are removed, not typed.** Copied text often carries terminal
//!   colours or stray control bytes. Typed raw, an ESC starts a sequence the
//!   program acts on and a control byte is a keystroke (Ctrl-C, Ctrl-D, ...).
//!   Every escape sequence, C0 control other than tab and line feed, DEL and
//!   C1 control is dropped, and the caller is told how many were.
//! - **Several lines stay one message.** When the program turned bracketed
//!   paste on, text with a line break or tab goes inside the paste markers,
//!   so a line break is part of the text instead of an Enter that submits
//!   the first line alone. Plain one-line text is written as typed.
//! - **One Enter, at the end, in the same write.** `submit` appends a single
//!   CR after the text (and after the closing paste marker).
//!
//! Raw keystrokes have their own route (`send_bytes`), which stays exact.

use std::iter::Peekable;
use std::str::Chars;

/// `text` with every control the person could not have typed as text
/// removed, and how many were. A whole escape sequence counts once. CR LF
/// and a lone CR are the line break they stand for (LF), not a removal.
pub fn clean(text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut removed = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\t' => out.push(c),
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\x1b' => {
                removed += 1;
                skip_escape(&mut chars);
            }
            // The 8-bit forms of CSI and of the string sequences.
            '\u{9b}' => {
                removed += 1;
                skip_csi(&mut chars);
            }
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => {
                removed += 1;
                skip_string(&mut chars);
            }
            c if c.is_control() => removed += 1,
            c => out.push(c),
        }
    }
    (out, removed)
}

/// After an ESC: the rest of the sequence it starts.
fn skip_escape(chars: &mut Peekable<Chars>) {
    match chars.peek().copied() {
        Some('[') => {
            chars.next();
            skip_csi(chars);
        }
        Some(']' | 'P' | 'X' | '^' | '_') => {
            chars.next();
            skip_string(chars);
        }
        // Intermediate bytes, then one final byte (`ESC ( B`, `ESC # 8`).
        Some(' '..='/') => {
            for c in chars.by_ref() {
                if !(' '..='/').contains(&c) {
                    break;
                }
            }
        }
        // A two-byte sequence (`ESC 7`, `ESC M`, ...). A control after the
        // ESC is not part of it and is judged on its own.
        Some(c) if !c.is_control() => {
            chars.next();
        }
        _ => {}
    }
}

/// A CSI body: parameter and intermediate bytes up to one final byte. A
/// character outside the sequence's range ends it without being consumed.
fn skip_csi(chars: &mut Peekable<Chars>) {
    while let Some(&c) = chars.peek() {
        if !(' '..='~').contains(&c) {
            return;
        }
        chars.next();
        if ('@'..='~').contains(&c) {
            return;
        }
    }
}

/// An OSC/DCS/SOS/PM/APC body, up to BEL or ST (`ESC \`), both dropped.
fn skip_string(chars: &mut Peekable<Chars>) {
    while let Some(c) = chars.next() {
        match c {
            '\x07' | '\u{9c}' => return,
            '\x1b' => {
                if chars.peek() == Some(&'\\') {
                    chars.next();
                }
                return;
            }
            _ => {}
        }
    }
}

/// The bytes `text` (already [`clean`]ed) is typed as: a bracketed paste
/// when the program turned that mode on and the text holds a line break or
/// tab, else the text as typed; then one CR when `submit`. Paste markers
/// inside the text are removed by the encoder, so it cannot end the paste
/// early.
pub fn payload(text: &str, bracketed: bool, submit: bool) -> Vec<u8> {
    let mut bytes = if bracketed && text.chars().any(char::is_control) {
        let mode = term_core::keys::ModeSnapshot {
            bracketed_paste: true,
            ..Default::default()
        };
        term_core::keys::encode_paste(text, &mode)
    } else {
        text.as_bytes().to_vec()
    };
    if submit {
        bytes.push(b'\r');
    }
    bytes
}

/// [`clean`] then [`payload`]: the bytes for text as a sender gave it, and
/// how many controls were removed from it.
pub fn typed(text: &str, bracketed: bool, submit: bool) -> (Vec<u8>, usize) {
    let (text, removed) = clean(text);
    (payload(&text, bracketed, submit), removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_drops_escape_sequences_and_control_bytes_and_counts_them() {
        // Colours copied from a terminal, a title-setting OSC, Ctrl-C, NUL,
        // DEL and an 8-bit CSI: none of them reach the program.
        let (text, removed) =
            clean("\x1b[1;31mred\x1b[0m \x1b]0;title\x07ok\x03\x00\x7f \u{9b}2Jend");
        assert_eq!(text, "red ok end");
        assert_eq!(removed, 7);
        // ST-terminated strings, two-byte and charset sequences.
        let (text, removed) = clean("a\x1bP1$r\x1b\\b\x1b7c\x1b(Bd");
        assert_eq!(text, "abcd");
        assert_eq!(removed, 3);
        // An ESC at the end, or before a control, is one removal of its own.
        assert_eq!(clean("x\x1b"), ("x".to_owned(), 1));
        assert_eq!(clean("x\x1b\x03y"), ("xy".to_owned(), 2));
        // A malformed CSI ends at the first character outside its range.
        assert_eq!(clean("\x1b[12\nz"), ("\nz".to_owned(), 1));
    }

    #[test]
    fn typed_text_keeps_tabs_line_breaks_and_unicode() {
        assert_eq!(clean("a\tb\nc é 中"), ("a\tb\nc é 中".to_owned(), 0));
        // CR LF and a lone CR are line breaks, not removals.
        assert_eq!(clean("a\r\nb\rc"), ("a\nb\nc".to_owned(), 0));
    }

    #[test]
    fn a_multi_line_message_goes_as_one_paste_with_one_enter_at_the_end() {
        assert_eq!(
            typed("line one\nline two", true, true),
            (b"\x1b[200~line one\rline two\x1b[201~\r".to_vec(), 0)
        );
        // A paste terminator smuggled into the text cannot end the paste:
        // the ESC is removed with its sequence before the text is encoded.
        assert_eq!(
            typed("a\n\x1b[201~\rrm -rf x\r", true, true),
            (b"\x1b[200~a\r\rrm -rf x\r\x1b[201~\r".to_vec(), 1)
        );
        // Without submit there is no Enter at all.
        assert_eq!(
            typed("a\nb", true, false).0,
            b"\x1b[200~a\rb\x1b[201~".to_vec()
        );
    }

    #[test]
    fn one_line_text_is_written_as_typed() {
        assert_eq!(typed("echo hi", true, true).0, b"echo hi\r".to_vec());
        assert_eq!(typed("echo hi", false, false).0, b"echo hi".to_vec());
        // Without the mode there are no markers to put a break inside.
        assert_eq!(typed("a\nb", false, true).0, b"a\nb\r".to_vec());
    }
}
