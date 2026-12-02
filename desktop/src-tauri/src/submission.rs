//! Whether a typed delivery's Enter was taken.
//!
//! A program can swallow the Enter of a message typed into it (a TUI whose
//! input box is still starting up takes the text and drops the key), which
//! leaves the message typed but never sent. After a delivery that submits,
//! the app watches for the program's answer:
//!
//! - a Claude Code session started with the app's hooks file reports every
//!   prompt it accepts ([`crate::person_draft::Submits`]): that report, and
//!   only that, confirms it;
//! - any other agent's program confirms it by printing something after the
//!   write.
//!
//! With no confirmation within [`CONFIRM_WINDOW`], ONE bare Enter is sent,
//! and only when no question is on screen (an Enter would answer it) and the
//! person has not typed into the pane since the write (an Enter would send
//! their text). Never more than one. What the receipt then says is
//! [`Submitted`]. Plain terminals (and json-transport agents, which confirm
//! by their own turn events) are not retried: a shell that prints
//! nothing back is normal there.

use std::time::{Duration, Instant};

use serde::{Serialize, Serializer};

use crate::registry::{Registry, TermId};

/// How long a delivery waits for its confirmation before the one retry,
/// and again after it.
pub const CONFIRM_WINDOW: Duration = Duration::from_millis(1500);

/// The journal's `via` for the one retried Enter.
pub const RETRY_VIA: &str = "submit-retry";

/// What confirmed a submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfirmedBy {
    /// The program's own report that it accepted the prompt.
    Hook,
    /// The program printed something after the write.
    Output,
}

/// A receipt's `submitted`: `true`, `false` (nothing was submitted: held,
/// not written, or no Enter asked for) or `"unconfirmed"` (written with its
/// Enter, and nothing said it was taken).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submitted {
    Yes(ConfirmedBy),
    No,
    Unconfirmed,
}

impl Serialize for Submitted {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Submitted::Yes(_) => s.serialize_bool(true),
            Submitted::No => s.serialize_bool(false),
            Submitted::Unconfirmed => s.serialize_str("unconfirmed"),
        }
    }
}

impl Submitted {
    pub fn confirmed_by(self) -> Option<ConfirmedBy> {
        match self {
            Submitted::Yes(by) => Some(by),
            _ => None,
        }
    }
}

/// The outcome of watching one submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub submitted: Submitted,
    /// The one bare Enter was sent.
    pub retried: bool,
}

/// What decides the one retry, read once the window passed unconfirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryCheck {
    pub confirmed: bool,
    /// A startup or confirmation-shaped question is on screen.
    pub question_on_screen: bool,
    /// The person typed into the pane after the write.
    pub typed_since_write: bool,
    pub already_retried: bool,
    pub child_alive: bool,
}

/// Whether to send the one bare Enter: never onto a question, never after
/// the person typed, never twice, never once it was confirmed.
pub fn may_retry(c: RetryCheck) -> bool {
    c.child_alive
        && !c.confirmed
        && !c.question_on_screen
        && !c.typed_since_write
        && !c.already_retried
}

/// Where one submission is watched from: the byte counter and the report
/// count before the write, and when the write happened.
#[derive(Debug, Clone, Copy)]
pub struct Before {
    pub seq: u64,
    pub submits: u64,
    pub at_ms: u64,
}

impl Before {
    pub fn now(registry: &Registry, id: TermId, seq: u64) -> Self {
        Self {
            seq,
            submits: registry.submit_count(id),
            at_ms: term_core::actor::epoch_ms(),
        }
    }
}

/// Watch the submission written to pane `id` after `before`, and retry its
/// Enter once when nothing confirms it (see the module doc). `actor` names
/// the sender in the journal for the retry.
pub fn confirm(registry: &Registry, id: TermId, before: Before, actor: Option<&str>) -> Outcome {
    let Some(handle) = registry.handle(id) else {
        return Outcome {
            submitted: Submitted::No,
            retried: false,
        };
    };
    if !registry.is_agent(id) || registry.json_agent(id).is_some() {
        let moved = handle.io().output_bytes() != before.seq;
        return Outcome {
            submitted: if moved {
                Submitted::Yes(ConfirmedBy::Output)
            } else {
                Submitted::Unconfirmed
            },
            retried: false,
        };
    }
    let hooked = registry.submit_hooked(id);
    let watch = |seq: u64, submits: u64| -> Option<ConfirmedBy> {
        let deadline = Instant::now() + CONFIRM_WINDOW;
        loop {
            if registry.submit_count(id) != submits {
                return Some(ConfirmedBy::Hook);
            }
            if !hooked && handle.io().output_bytes() != seq {
                return Some(ConfirmedBy::Output);
            }
            if Instant::now() >= deadline || !handle.io().child_alive() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    if let Some(by) = watch(before.seq, before.submits) {
        return Outcome {
            submitted: Submitted::Yes(by),
            retried: false,
        };
    }
    let screen = handle.dump_text(0);
    let check = RetryCheck {
        confirmed: false,
        question_on_screen: crate::startup_questions::detect_startup_question(&screen).is_some()
            || crate::startup_questions::detect_confirmation(&screen).is_some(),
        typed_since_write: registry.typed_since(id, before.at_ms),
        already_retried: false,
        child_alive: handle.io().child_alive(),
    };
    if !may_retry(check) {
        return Outcome {
            submitted: Submitted::Unconfirmed,
            retried: false,
        };
    }
    let (seq, submits) = (handle.io().output_bytes(), registry.submit_count(id));
    if handle.write_input(b"\r").is_err() {
        return Outcome {
            submitted: Submitted::Unconfirmed,
            retried: false,
        };
    }
    registry.record_input_as(id, 1, String::new(), true, actor, Some(RETRY_VIA));
    log::info!("[submit] no sign the Enter to {id} was taken; sent it once more");
    Outcome {
        submitted: watch(seq, submits).map_or(Submitted::Unconfirmed, Submitted::Yes),
        retried: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check() -> RetryCheck {
        RetryCheck {
            confirmed: false,
            question_on_screen: false,
            typed_since_write: false,
            already_retried: false,
            child_alive: true,
        }
    }

    #[test]
    fn an_unconfirmed_enter_is_retried_once_and_never_onto_a_question_or_the_persons_typing() {
        assert!(may_retry(check()));
        for (what, c) in [
            (
                "a question on screen",
                RetryCheck {
                    question_on_screen: true,
                    ..check()
                },
            ),
            (
                "the person typed since",
                RetryCheck {
                    typed_since_write: true,
                    ..check()
                },
            ),
            (
                "a second retry",
                RetryCheck {
                    already_retried: true,
                    ..check()
                },
            ),
            (
                "already confirmed",
                RetryCheck {
                    confirmed: true,
                    ..check()
                },
            ),
            (
                "the program exited",
                RetryCheck {
                    child_alive: false,
                    ..check()
                },
            ),
        ] {
            assert!(!may_retry(c), "no retry: {what}");
        }
    }

    #[test]
    fn a_receipt_says_true_false_or_unconfirmed() {
        let json = |s: Submitted| serde_json::to_value(s).unwrap();
        assert_eq!(
            json(Submitted::Yes(ConfirmedBy::Hook)),
            serde_json::json!(true)
        );
        assert_eq!(json(Submitted::No), serde_json::json!(false));
        assert_eq!(
            json(Submitted::Unconfirmed),
            serde_json::json!("unconfirmed")
        );
        assert_eq!(
            serde_json::to_value(ConfirmedBy::Output).unwrap(),
            serde_json::json!("output")
        );
        assert_eq!(
            Submitted::Yes(ConfirmedBy::Hook).confirmed_by(),
            Some(ConfirmedBy::Hook)
        );
        assert_eq!(Submitted::Unconfirmed.confirmed_by(), None);
    }
}
