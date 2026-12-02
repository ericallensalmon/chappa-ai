//! The line the person is typing into a pane, and the program's word that a
//! prompt was submitted.
//!
//! **Draft.** When the person has typed half a line into a program and
//! paused, anything automated that types into the same pane (a `send_input`,
//! a timer, a queued first prompt, another agent's message) would land after
//! their unfinished text, and its Enter would send both. So each pane keeps
//! one flag, set and cleared on the person's own keystrokes and pastes (and
//! nothing else: what an agent or the control surface writes never touches
//! it):
//!
//! - *dirty* on printable input or a paste;
//! - *clean* on Enter, Ctrl+C, Ctrl+U or Escape, when the pane's program
//!   restarts or exits, and, best effort, when the program has cleared the
//!   line itself: the cursor's line shows only a prompt with nothing after
//!   it, read no sooner than [`SCREEN_SETTLE_MS`] after the last keystroke
//!   (an echo that has not arrived yet must not read as an empty line).
//!
//! Every other key (arrows, Backspace, Tab, other Ctrl chords) leaves the
//! flag as it was. While a pane's draft is dirty, automated deliveries wait
//! on its row with the reason [`DRAFT_REASON`] (see
//! [`crate::delivery_hold`]); they go out once it is clean, or when the
//! person releases one from the row. Holding never times out into a write.
//!
//! **Submitted.** A Claude Code session started with the app's hooks file
//! reports every prompt it accepts (its `UserPromptSubmit` hook posts to the
//! control surface); [`Submits`] counts the reports per pane, so a delivery
//! knows exactly whether its Enter was taken.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use term_core::actor::CursorLine;
use term_core::keys::{Key, KeyEvent, Mods};

/// Why a delivery waits on the person's line, as the row shows it.
pub const DRAFT_REASON: &str = "unsent text you typed";

/// The receipt reason of a typed delivery that met a dirty draft.
pub const HELD_REASON: &str = "held: unsent text you typed";

/// How long after the person's last keystroke the screen may be read to
/// decide that the program cleared the line.
pub const SCREEN_SETTLE_MS: u64 = 500;

/// What one piece of the person's input does to the draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// There is now text on the line the person has not sent.
    Dirty,
    /// The line was sent or thrown away.
    Clean,
    /// Neither: the flag stays as it was.
    Keep,
}

/// What a key does to the draft. Enter with Shift or Alt is left alone:
/// many line editors read it as a new line inside the message, not a send.
pub fn key_effect(ev: &KeyEvent) -> Effect {
    let ctrl = ev.mods.contains(Mods::CTRL);
    let alt = ev.mods.contains(Mods::ALT);
    let sup = ev.mods.contains(Mods::SUPER);
    match ev.key {
        Key::Char(c) if ctrl => match c.to_ascii_lowercase() {
            'c' | 'u' => Effect::Clean,
            _ => Effect::Keep,
        },
        Key::Char(_) if alt || sup => Effect::Keep,
        Key::Char(c) if c.is_control() => Effect::Keep,
        Key::Char(_) => Effect::Dirty,
        Key::Enter if ev.mods.contains(Mods::SHIFT) || alt => Effect::Keep,
        Key::Enter | Key::Escape => Effect::Clean,
        _ => Effect::Keep,
    }
}

/// What a paste does to the draft: any text makes it dirty.
pub fn paste_effect(text: &str) -> Effect {
    if text.is_empty() {
        Effect::Keep
    } else {
        Effect::Dirty
    }
}

/// Characters a prompt is drawn with: what may stand before the cursor on a
/// line that holds nothing typed.
const PROMPT_GLYPHS: &[char] = &['>', '›', '❯', '❱', '»', '→', '➜', '$', '#', '%', ':'];

/// Box-drawing characters (input boxes) and blanks.
fn is_frame(c: char) -> bool {
    c.is_whitespace() || ('\u{2500}'..='\u{259F}').contains(&c)
}

/// Whether the cursor's line is a bare prompt: the program shows its
/// cursor, something prompt-shaped stands before it, and nothing but blanks
/// or box edges follows. A hidden cursor says nothing about where the
/// person's text is, so it never counts.
pub fn is_bare_prompt(line: &CursorLine) -> bool {
    if !line.visible || line.after.chars().any(|c| !is_frame(c)) {
        return false;
    }
    let mut prompt = line.before.chars().filter(|c| !is_frame(*c)).peekable();
    prompt.peek().is_some() && prompt.all(|c| PROMPT_GLYPHS.contains(&c))
}

#[derive(Debug, Clone, Copy, Default)]
struct Draft {
    dirty: bool,
    /// When the person last typed or pasted anything into the pane.
    last_input_ms: u64,
}

/// The draft flag of every pane. Cheap to clone; the registry holds one.
#[derive(Clone, Default)]
pub struct Drafts {
    inner: Arc<Mutex<HashMap<u32, Draft>>>,
}

impl Drafts {
    fn lock(&self) -> MutexGuard<'_, HashMap<u32, Draft>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record one piece of the person's input to pane `id` at `now_ms`.
    /// Answers whether it turned a dirty draft clean.
    pub fn note(&self, id: u32, effect: Effect, now_ms: u64) -> bool {
        let mut drafts = self.lock();
        let draft = drafts.entry(id).or_default();
        draft.last_input_ms = now_ms;
        match effect {
            Effect::Dirty => {
                draft.dirty = true;
                false
            }
            Effect::Clean => std::mem::take(&mut draft.dirty),
            Effect::Keep => false,
        }
    }

    /// Whether pane `id` holds text the person typed and has not sent, and
    /// when they last typed into it.
    pub fn state(&self, id: u32) -> Option<(bool, u64)> {
        self.lock().get(&id).map(|d| (d.dirty, d.last_input_ms))
    }

    /// The program cleared the line: clean, unless the person typed again
    /// since `seen_ms` (then the line just read may be out of date).
    /// Answers whether it turned the draft clean.
    pub fn clear_if_unchanged(&self, id: u32, seen_ms: u64) -> bool {
        match self.lock().get_mut(&id) {
            Some(d) if d.dirty && d.last_input_ms == seen_ms => {
                d.dirty = false;
                true
            }
            _ => false,
        }
    }

    /// The pane's program restarted, exited or the pane closed.
    pub fn forget(&self, id: u32) {
        self.lock().remove(&id);
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct SubmitState {
    count: u64,
    hooked: bool,
}

/// How many prompts each pane's program has reported accepting, and which
/// panes run a program that reports them. Cheap to clone.
#[derive(Clone, Default)]
pub struct Submits {
    inner: Arc<Mutex<HashMap<u32, SubmitState>>>,
}

impl Submits {
    fn lock(&self) -> MutexGuard<'_, HashMap<u32, SubmitState>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Pane `id`'s program reports every prompt it accepts.
    pub fn mark_hooked(&self, id: u32) {
        self.lock().entry(id).or_default().hooked = true;
    }

    /// One report: the count afterwards. A pane that reports is a pane
    /// that reports from then on.
    pub fn note(&self, id: u32) -> u64 {
        let mut all = self.lock();
        let s = all.entry(id).or_default();
        s.hooked = true;
        s.count += 1;
        s.count
    }

    pub fn count(&self, id: u32) -> u64 {
        self.lock().get(&id).map_or(0, |s| s.count)
    }

    pub fn hooked(&self, id: u32) -> bool {
        self.lock().get(&id).is_some_and(|s| s.hooked)
    }

    pub fn forget(&self, id: u32) {
        self.lock().remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    #[test]
    fn printable_keys_and_pastes_dirty_the_draft_and_send_or_clear_keys_clean_it() {
        let none = Mods::EMPTY;
        assert_eq!(key_effect(&key(Key::Char('a'), none)), Effect::Dirty);
        assert_eq!(key_effect(&key(Key::Char('A'), Mods::SHIFT)), Effect::Dirty);
        assert_eq!(key_effect(&key(Key::Char('é'), none)), Effect::Dirty);
        assert_eq!(key_effect(&key(Key::Char(' '), none)), Effect::Dirty);
        for clean in [
            key(Key::Enter, none),
            key(Key::Enter, Mods::CTRL),
            key(Key::Escape, none),
            key(Key::Char('c'), Mods::CTRL),
            key(Key::Char('u'), Mods::CTRL),
            key(Key::Char('U'), Mods::CTRL | Mods::SHIFT),
        ] {
            assert_eq!(key_effect(&clean), Effect::Clean, "{clean:?}");
        }
        for keep in [
            key(Key::Enter, Mods::SHIFT),
            key(Key::Enter, Mods::ALT),
            key(Key::Backspace, none),
            key(Key::Tab, none),
            key(Key::Left, none),
            key(Key::Char('a'), Mods::CTRL),
            key(Key::Char('b'), Mods::ALT),
            key(Key::Char('v'), Mods::SUPER),
            key(Key::F(5), none),
        ] {
            assert_eq!(key_effect(&keep), Effect::Keep, "{keep:?}");
        }
        assert_eq!(paste_effect("partial line"), Effect::Dirty);
        assert_eq!(paste_effect(""), Effect::Keep);
    }

    #[test]
    fn the_draft_flag_follows_the_persons_input_and_a_stale_screen_read_never_cleans() {
        let drafts = Drafts::default();
        assert_eq!(drafts.state(1), None);
        assert!(!drafts.note(1, Effect::Dirty, 10));
        assert_eq!(drafts.state(1), Some((true, 10)));
        assert!(!drafts.note(1, Effect::Keep, 20), "an arrow key keeps it");
        assert_eq!(drafts.state(1), Some((true, 20)));
        assert!(drafts.note(1, Effect::Clean, 30), "Enter turns it clean");
        assert!(!drafts.note(1, Effect::Clean, 40), "already clean");
        drafts.note(1, Effect::Dirty, 50);
        // The line was read at 50, then the person typed again at 60.
        drafts.note(1, Effect::Dirty, 60);
        assert!(!drafts.clear_if_unchanged(1, 50));
        assert_eq!(drafts.state(1), Some((true, 60)));
        assert!(drafts.clear_if_unchanged(1, 60));
        assert_eq!(drafts.state(1), Some((false, 60)));
        drafts.note(1, Effect::Dirty, 70);
        drafts.forget(1);
        assert_eq!(drafts.state(1), None, "a restarted program starts clean");
    }

    fn line(before: &str, after: &str, visible: bool) -> CursorLine {
        CursorLine {
            before: before.into(),
            after: after.into(),
            visible,
        }
    }

    #[test]
    fn a_line_holding_only_its_prompt_reads_as_cleared() {
        for bare in [
            line("$ ", "", true),
            line("> ", "", true),
            line("│ > ", "                    │", true),
            line("  › ", "", true),
            line("❯ ", "", true),
        ] {
            assert!(is_bare_prompt(&bare), "{bare:?}");
        }
        for typed in [
            line("> fix the", "", true),
            line("> ", "half a line", true),
            line("│ > ", "draft  │", true),
            line("user@host:~$ ", "", true),
            line("", "", true),
            line("│ ", "│", true),
            line("> ", "", false),
        ] {
            assert!(!is_bare_prompt(&typed), "{typed:?}");
        }
    }

    #[test]
    fn a_pane_that_reports_submits_is_counted_and_remembered() {
        let submits = Submits::default();
        assert!(!submits.hooked(3));
        assert_eq!(submits.count(3), 0);
        submits.mark_hooked(4);
        assert!(submits.hooked(4));
        assert_eq!(submits.note(3), 1);
        assert_eq!(submits.note(3), 2);
        assert!(submits.hooked(3));
        submits.forget(3);
        assert_eq!(submits.count(3), 0);
    }
}
