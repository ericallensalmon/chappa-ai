//! What a Claude Code session's hook reports (its session id when it
//! starts, each prompt it accepts), taken off the request path.
//!
//! Claude waits for its hook before it goes on, and for `UserPromptSubmit`
//! that means before it sends the person's prompt. So `POST
//! /processes/{id}/hook_report` only checks the report's shape and who sends
//! it, queues it here and answers 202; one background worker then records
//! it (which can wait on the store that writes the run's record). A busy app
//! therefore never holds a prompt.
//!
//! The queue is bounded: past [`QUEUE_CAP`] the oldest report is dropped
//! and counted, so a flood cannot grow memory. Nothing is lost that matters:
//! each prompt report carries the session id too, so a session report that
//! was dropped (or never reached the app) is made good by the next prompt.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use project_model::records::{Session, SessionSource};
use term_core::actor::epoch_ms;
use term_core::session::is_valid_session_id;

use crate::control_http::ControlState;
use crate::registry::{emit_session, TermId};

/// The most reports waiting at once.
pub const QUEUE_CAP: usize = 256;

/// The `event` word of a session report.
pub const SESSION_START: &str = "session_start";
/// The `event` word of an accepted-prompt report.
pub const PROMPT_SUBMITTED: &str = "prompt_submitted";

/// Which hook event a report is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    /// The session started (launch, resume, clear, compaction): its id.
    SessionStart,
    /// The session accepted a prompt.
    PromptSubmitted,
}

/// One report, already checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReport {
    pub id: TermId,
    pub event: HookEvent,
    /// Required for a session report; a prompt report carries it when the
    /// hook had one.
    pub session_id: Option<String>,
}

/// A report → why it is refused (the 400's message), checked without
/// touching any shared state.
pub fn parse_report(
    id: TermId,
    event: Option<&str>,
    session_id: Option<&str>,
) -> Result<HookReport, String> {
    let event = match event {
        Some(SESSION_START) => HookEvent::SessionStart,
        Some(PROMPT_SUBMITTED) => HookEvent::PromptSubmitted,
        Some(other) => {
            return Err(format!(
                "unknown event `{other}`; accepted: {SESSION_START}, {PROMPT_SUBMITTED}"
            ))
        }
        None => return Err("event is required".to_owned()),
    };
    let session_id = match session_id.map(str::trim) {
        Some(sid) if is_valid_session_id(sid) => Some(sid.to_owned()),
        Some(_) => {
            return Err(
                "session_id must be one plain word: a letter or digit, then letters, digits \
                 or . _ : - (at most 128)"
                    .to_owned(),
            )
        }
        None => None,
    };
    if event == HookEvent::SessionStart && session_id.is_none() {
        return Err("session_id is required for session_start".to_owned());
    }
    Ok(HookReport {
        id,
        event,
        session_id,
    })
}

/// The queue between the route and the worker. Cloning shares it.
#[derive(Clone, Default)]
pub struct HookReports {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<VecDeque<HookReport>>,
    ready: Condvar,
    dropped: AtomicU64,
    started: AtomicBool,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, VecDeque<HookReport>> {
        // A panic while holding the lock leaves a valid queue behind.
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl HookReports {
    /// Queue `report` for the worker. Never blocks on anything but the
    /// queue's own lock; when the queue is full the OLDEST report makes room
    /// (the newest says the most about the session now).
    pub fn push(&self, report: HookReport) {
        {
            let mut queue = self.shared.queue();
            while queue.len() >= QUEUE_CAP {
                queue.pop_front();
                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            }
            queue.push_back(report);
        }
        self.shared.ready.notify_one();
    }

    /// How many reports were dropped to keep the queue bounded.
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// How many reports are waiting.
    pub fn pending(&self) -> usize {
        self.shared.queue().len()
    }

    /// Start the one worker, which hands each report to `handle` in order.
    /// Only the first call starts one (`false` after that), so a caller
    /// that started its own keeps it.
    pub fn start(&self, handle: impl Fn(HookReport) + Send + 'static) -> bool {
        if self.shared.started.swap(true, Ordering::SeqCst) {
            return false;
        }
        let shared = self.shared.clone();
        let spawned = std::thread::Builder::new()
            .name("hook-reports".into())
            .spawn(move || loop {
                let report = {
                    let mut queue = shared.queue();
                    loop {
                        if let Some(report) = queue.pop_front() {
                            break report;
                        }
                        queue = shared.ready.wait(queue).unwrap_or_else(|e| e.into_inner());
                    }
                };
                // One bad report must not stop the reports after it.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(report)));
            });
        if let Err(err) = spawned {
            log::error!("[hook_reports] cannot start the worker: {err}");
            self.shared.started.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }
}

/// Record one report: the worker's job. A report for a row that is gone is
/// dropped without a word (the hook has long exited).
pub fn apply(state: &ControlState, report: HookReport) {
    let id = report.id;
    if report.event == HookEvent::PromptSubmitted {
        if state.registry.handle(id).is_none() {
            return;
        }
        state.registry.note_prompt_submitted(id);
        // Only news is recorded: the same id again is what every prompt
        // says, and must not rewrite how the id was first learned.
        let Some(session_id) = report.session_id else {
            return;
        };
        if state.registry.session_id(id).as_deref() == Some(session_id.as_str()) {
            return;
        }
        record_session(state, id, session_id);
        return;
    }
    if let Some(session_id) = report.session_id {
        record_session(state, id, session_id);
    }
}

/// The session id lands on the row's current run, exactly as `POST
/// /processes/{id}/session` lands it.
fn record_session(state: &ControlState, id: TermId, session_id: String) {
    let Some(provider) = state.registry.session_provider(id) else {
        return;
    };
    let session = Session::new(provider, session_id, SessionSource::Mcp, epoch_ms());
    if let Some((binding, true)) = state.registry.record_session(id, session.clone()) {
        if let Some(app) = state.app.as_ref() {
            emit_session(app, id, binding.as_ref(), &session);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn report(n: u32) -> HookReport {
        HookReport {
            id: n,
            event: HookEvent::PromptSubmitted,
            session_id: None,
        }
    }

    #[test]
    fn a_report_is_checked_before_it_is_queued() {
        assert_eq!(
            parse_report(3, Some("session_start"), Some(" abc-1 ")),
            Ok(HookReport {
                id: 3,
                event: HookEvent::SessionStart,
                session_id: Some("abc-1".into()),
            })
        );
        assert_eq!(
            parse_report(3, Some("prompt_submitted"), None),
            Ok(HookReport {
                id: 3,
                event: HookEvent::PromptSubmitted,
                session_id: None,
            })
        );
        for (event, sid) in [
            (None, Some("abc")),
            (Some("SessionStart"), Some("abc")),
            (Some("session_start"), None),
            (Some("session_start"), Some("")),
            (Some("prompt_submitted"), Some("two words")),
            (Some("prompt_submitted"), Some("-leading")),
        ] {
            assert!(parse_report(1, event, sid).is_err(), "{event:?} {sid:?}");
        }
    }

    #[test]
    fn a_full_queue_drops_its_oldest_report_and_counts_it() {
        let reports = HookReports::default();
        for n in 0..(QUEUE_CAP as u32 + 10) {
            reports.push(report(n));
        }
        assert_eq!(reports.pending(), QUEUE_CAP);
        assert_eq!(reports.dropped(), 10);
        // The newest are the ones kept, in order.
        let (tx, rx) = mpsc::channel();
        assert!(reports.start(move |r| {
            let _ = tx.send(r.id);
        }));
        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(first, 10);
        let mut last = first;
        for _ in 1..QUEUE_CAP {
            last = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert_eq!(last, QUEUE_CAP as u32 + 9);
    }

    #[test]
    fn only_the_first_worker_starts_and_a_panicking_report_does_not_stop_it() {
        let reports = HookReports::default();
        let (tx, rx) = mpsc::channel();
        assert!(reports.start(move |r| {
            assert_ne!(r.id, 1, "a bad report");
            let _ = tx.send(r.id);
        }));
        assert!(!reports.start(|_| panic!("a second worker must not run")));
        reports.push(report(1));
        reports.push(report(2));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
    }
}
