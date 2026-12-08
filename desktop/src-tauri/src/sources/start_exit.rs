//! A launched source that exits before it answered the identity check: how
//! that is told apart from an ordinary exit, the bounded tail of its own
//! output its error shows, and the error text itself.
//!
//! A source runs in a terminal, where its error and normal output are one
//! stream: the tail is the last lines of that stream, whichever of the two
//! wrote them.

use std::collections::VecDeque;
use std::time::Duration;

use super::READY_TIMEOUT;

/// How long after a failed start a launched source is started once more.
pub const START_RETRY_DELAY: Duration = Duration::from_secs(2);
/// The most lines of a source's output its start-up error shows.
pub const EXIT_TAIL_LINES: usize = 20;
/// The longest line kept, in characters; a longer one is cut.
pub const EXIT_TAIL_LINE_CHARS: usize = 240;
/// The most characters the tail holds in all; the oldest lines go first.
pub const EXIT_TAIL_MAX_CHARS: usize = 4000;
/// The most bytes of an unfinished line held while more output comes.
const PARTIAL_MAX_BYTES: usize = EXIT_TAIL_LINE_CHARS * 4;

/// What the exit of a launched source's process means for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitOutcome {
    /// It is down until it is started again.
    Down,
    /// It failed to start for the first time: the caller starts it once
    /// more after [`START_RETRY_DELAY`], through its usual restart.
    Retry,
}

/// Whether an exit is a failed start: the launch never answered the
/// identity check, and it exited within [`READY_TIMEOUT`] of its start
/// (`since_start`; `None` when no start is on record).
pub fn failed_start(answered: bool, since_start: Option<Duration>) -> bool {
    !answered && since_start.is_some_and(|t| t < READY_TIMEOUT)
}

/// The error a source shows after its process exited.
pub fn exit_text(
    code: Option<i32>,
    early: bool,
    outcome: ExitOutcome,
    retried: bool,
    tail: &OutputTail,
) -> String {
    let exited = match code {
        Some(code) => format!("exited with code {code}"),
        None => "exited".to_owned(),
    };
    let mut text = format!("the source process {exited}");
    if early {
        text.push_str(" before answering the identity check");
        match outcome {
            ExitOutcome::Retry => text.push_str(&format!(
                "; starting it once more in {} s",
                START_RETRY_DELAY.as_secs()
            )),
            ExitOutcome::Down if retried => text.push_str(&format!(
                " (it was retried once, {} s after it first exited)",
                START_RETRY_DELAY.as_secs()
            )),
            ExitOutcome::Down => {}
        }
    }
    let lines = tail.lines();
    if !lines.is_empty() {
        text.push_str("\nLast output:\n");
        text.push_str(&lines.join("\n"));
    }
    text
}

/// The last lines of a process's output, bounded: at most
/// [`EXIT_TAIL_LINES`] lines of at most [`EXIT_TAIL_LINE_CHARS`] characters,
/// [`EXIT_TAIL_MAX_CHARS`] in all, cleaned of escape sequences and of
/// characters that do not show as themselves. Blank lines are not kept.
#[derive(Debug, Default, Clone)]
pub struct OutputTail {
    lines: VecDeque<String>,
    partial: Vec<u8>,
}

impl OutputTail {
    pub fn new() -> Self {
        Self::default()
    }

    /// A tail of finished rows (a terminal's text, oldest first).
    pub fn from_rows<I: IntoIterator<Item = String>>(rows: I) -> Self {
        let mut tail = Self::new();
        for row in rows {
            tail.push_line(&row);
        }
        tail
    }

    /// One finished line.
    pub fn push_line(&mut self, line: &str) {
        let clean = clean_line(line);
        if clean.is_empty() {
            return;
        }
        self.lines.push_back(clean);
        while self.lines.len() > EXIT_TAIL_LINES {
            self.lines.pop_front();
        }
    }

    /// Raw output as it arrives; a line ends at `\n`. An unfinished line
    /// holds at most [`PARTIAL_MAX_BYTES`].
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == b'\n' {
                let line = String::from_utf8_lossy(&self.partial).into_owned();
                self.partial.clear();
                self.push_line(&line);
            } else if self.partial.len() < PARTIAL_MAX_BYTES {
                self.partial.push(b);
            }
        }
    }

    /// The lines kept, oldest first, the unfinished one last.
    pub fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self.lines.iter().cloned().collect();
        let partial = clean_line(&String::from_utf8_lossy(&self.partial));
        if !partial.is_empty() {
            out.push(partial);
        }
        let skip = out.len().saturating_sub(EXIT_TAIL_LINES);
        out.drain(..skip);
        let mut total: usize = out.iter().map(|l| l.chars().count()).sum();
        while total > EXIT_TAIL_MAX_CHARS && !out.is_empty() {
            total -= out.remove(0).chars().count();
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.lines().is_empty()
    }
}

/// Characters that change how text around them is shown without showing
/// themselves: bidi controls, zero-width characters, the byte order mark.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// One line as the error shows it: escape sequences (colours, cursor moves,
/// titles) removed, tabs as spaces, every other control or invisible
/// character dropped, trailing space trimmed, cut at
/// [`EXIT_TAIL_LINE_CHARS`] characters.
pub fn clean_line(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters, then one final byte in @..~.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC (and the other string sequences): up to BEL or ESC \.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                // Any other escape is two characters long.
                _ => {}
            },
            '\t' => out.push(' '),
            c if c.is_control() || invisible(c) => {}
            c => out.push(c),
        }
    }
    let trimmed = out.trim_end();
    if trimmed.chars().count() > EXIT_TAIL_LINE_CHARS {
        let mut cut: String = trimmed.chars().take(EXIT_TAIL_LINE_CHARS - 1).collect();
        cut.push('…');
        cut
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_keeps_the_last_lines_and_drops_blank_ones() {
        let mut tail = OutputTail::new();
        for i in 0..50 {
            tail.push_line(&format!("line {i}"));
            tail.push_line("   ");
        }
        let lines = tail.lines();
        assert_eq!(lines.len(), EXIT_TAIL_LINES);
        assert_eq!(lines[0], "line 30");
        assert_eq!(lines[EXIT_TAIL_LINES - 1], "line 49");
    }

    #[test]
    fn the_tail_is_bounded_per_line_and_in_all() {
        let mut tail = OutputTail::new();
        for _ in 0..EXIT_TAIL_LINES {
            tail.push_line(&"x".repeat(10_000));
        }
        let lines = tail.lines();
        assert!(lines
            .iter()
            .all(|l| l.chars().count() == EXIT_TAIL_LINE_CHARS && l.ends_with('…')));
        let total: usize = lines.iter().map(|l| l.chars().count()).sum();
        assert!(total <= EXIT_TAIL_MAX_CHARS, "{total}");
        // An unfinished line that never ends is held to its bound too.
        let mut endless = OutputTail::new();
        endless.push_bytes(&vec![b'y'; 1_000_000]);
        assert_eq!(endless.lines()[0].chars().count(), EXIT_TAIL_LINE_CHARS);
    }

    #[test]
    fn the_tail_is_cleaned_of_escapes_and_invisible_characters() {
        let mut tail = OutputTail::new();
        tail.push_bytes(b"\x1b[31mError:\x1b[0m listen EADDRINUSE\r\n");
        tail.push_bytes("\x1b]0;title\x07bidi \u{202E}gnp.exe\tok\u{0}\n".as_bytes());
        tail.push_bytes(b"no newline at the end");
        assert_eq!(
            tail.lines(),
            [
                "Error: listen EADDRINUSE",
                "bidi gnp.exe ok",
                "no newline at the end"
            ]
        );
    }

    #[test]
    fn only_an_unanswered_exit_inside_the_start_window_is_a_failed_start() {
        let soon = Some(Duration::from_millis(300));
        assert!(failed_start(false, soon));
        assert!(!failed_start(true, soon), "it answered: an ordinary exit");
        assert!(
            !failed_start(false, Some(READY_TIMEOUT)),
            "after the window"
        );
        assert!(!failed_start(false, None), "no start on record");
    }

    #[test]
    fn the_exit_text_names_the_code_the_retry_and_the_output() {
        let tail = OutputTail::from_rows(["boom".to_owned()]);
        let first = exit_text(Some(3), true, ExitOutcome::Retry, false, &tail);
        assert!(first.starts_with(
            "the source process exited with code 3 before answering the identity check; starting it once more in 2 s"
        ));
        assert!(first.ends_with("\nLast output:\nboom"));
        let again = exit_text(Some(3), true, ExitOutcome::Down, true, &tail);
        assert!(again.contains("retried once"), "{again}");
        let late = exit_text(None, false, ExitOutcome::Down, false, &OutputTail::new());
        assert_eq!(late, "the source process exited");
    }
}
