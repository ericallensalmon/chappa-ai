//! `chappa-ai-mcp session-hook`: a Claude Code `SessionStart` hook that tells
//! the app which conversation the agent row is having, so the row can be
//! resumed later.
//!
//! Claude Code names its session id only in its machine-readable output; in
//! the terminal UI it prints nothing a regex could catch. Its `SessionStart`
//! hook, though, fires on launch, `--resume`, `/clear` and compaction, with a
//! JSON object on stdin:
//!
//! ```json
//! {"session_id": "9e93b89b-…", "transcript_path": "…", "cwd": "…",
//!  "hook_event_name": "SessionStart", "source": "startup"}
//! ```
//!
//! (`source` is `startup`, `resume`, `clear` or `compact`; other fields come
//! and go between versions and are ignored.) The app exports
//! `CHAPPA_AI_PROCESS_ID` to every process it spawns, so the hook posts
//! `{event: "session_start", session_id}` to
//! `POST /processes/{id}/hook_report` through the same verified client the
//! MCP tools use: the identity check from the endpoint file first, the token
//! only after it. Each report replaces the last, so after `/clear` the saved
//! id is the new conversation.
//!
//! The same command is the session's `UserPromptSubmit` hook. That event
//! fires each time Claude accepts a prompt (`hook_event_name:
//! "UserPromptSubmit"`), and the hook then reports `{event:
//! "prompt_submitted", session_id}`: how the app knows a message it typed
//! into the session was sent, not left in the input box. That report carries
//! the session id too, so a session report lost while the app could not
//! answer is made good by the next prompt.
//!
//! Contract with Claude Code: the hook never holds the agent up. Claude
//! waits for it before it goes on (for `UserPromptSubmit`, before it sends
//! the prompt), so it connects with [`CONNECT_TIMEOUT`], gives every read and
//! write [`IO_TIMEOUT`], and exits as soon as the app has said it took the
//! report (the app answers before it handles it). It always exits 0 (for
//! `UserPromptSubmit` another exit code could block the prompt) and writes
//! nothing to stdout or stderr: both events add a hook's stdout to the
//! model's context, and its stderr is shown to the person, while a report
//! that did not land costs nothing the next one does not repair. Outside the
//! app (no process id, no endpoint file) it does nothing at all.

use std::io::Read;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::{Client, Target};

/// The subcommand word.
pub const SUBCOMMAND: &str = "session-hook";
/// How long the connect may take. The app is on this machine: a connect
/// that is not done by then is not going to be.
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
/// How long any one read or write on the connection may stall.
pub const IO_TIMEOUT: Duration = Duration::from_millis(500);
/// The network half (connect, identity check, report, the app's answer)
/// never runs longer than this once the input is read.
pub const NETWORK_DEADLINE: Duration = Duration::from_millis(800);
/// How long reading the hook's input may take: Claude writes it and closes
/// the stream before it waits for the hook.
pub const INPUT_DEADLINE: Duration = Duration::from_millis(500);
/// More hook input than this is not a hook payload.
const MAX_INPUT: u64 = 256 * 1024;

/// The route both events report to.
pub fn report_path(process_id: u64) -> String {
    format!("/processes/{process_id}/hook_report")
}

/// The event that reports an accepted prompt.
pub const PROMPT_SUBMIT_EVENT: &str = "UserPromptSubmit";
/// The `event` word of a session report.
pub const SESSION_START: &str = "session_start";
/// The `event` word of an accepted-prompt report.
pub const PROMPT_SUBMITTED: &str = "prompt_submitted";

/// What one hook run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    /// Not running under the app (no process id, or no endpoint file):
    /// nothing was read or sent.
    Skipped,
    /// The input held no usable `session_id`; nothing was sent.
    NoSessionId,
    /// The app took the id.
    Reported,
    /// The app took the report of an accepted prompt.
    PromptReported,
    /// The report did not land (the reason, for tests).
    Failed(String),
}

/// The `session_id` out of the hook's stdin JSON, trimmed; `None` for
/// anything that is not an object carrying a non-empty string id.
pub fn parse_session_id(input: &str) -> Option<String> {
    let value: Value = serde_json::from_str(input.trim()).ok()?;
    let id = value.get("session_id")?.as_str()?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// Whether the hook's stdin JSON is the `UserPromptSubmit` event.
pub fn is_prompt_submit(input: &str) -> bool {
    serde_json::from_str::<Value>(input.trim())
        .ok()
        .and_then(|v| {
            v.get("hook_event_name")
                .and_then(Value::as_str)
                .map(|e| e == PROMPT_SUBMIT_EVENT)
        })
        .unwrap_or(false)
}

/// `CHAPPA_AI_PROCESS_ID` as a process id: a plain non-negative integer,
/// anything else means the hook was not started by the app.
pub fn parse_process_id(raw: Option<&str>) -> Option<u64> {
    raw?.trim().parse().ok()
}

/// Whether the hook has an app to report to: a process id, and (when the
/// client finds the app through its endpoint file) that file.
fn under_the_app(process_id: Option<u64>, client: &Client) -> Option<u64> {
    let process_id = process_id?;
    if let Target::EndpointFile(path) = &client.target {
        if !Path::new(path).is_file() {
            return None;
        }
    }
    Some(process_id)
}

/// The hook input, at most [`MAX_INPUT`] bytes; `None` when unreadable.
fn read_input(input: &mut dyn Read) -> Option<String> {
    let mut text = String::new();
    input
        .take(MAX_INPUT)
        .read_to_string(&mut text)
        .ok()
        .map(|_| text)
}

/// Send the report `text` describes for `process_id`: one verified request.
pub fn report(process_id: u64, client: &Client, text: &str) -> HookOutcome {
    let prompt = is_prompt_submit(text);
    let session_id = parse_session_id(text);
    let body = match (prompt, session_id) {
        (true, Some(session_id)) => json!({"event": PROMPT_SUBMITTED, "session_id": session_id}),
        (true, None) => json!({"event": PROMPT_SUBMITTED}),
        (false, Some(session_id)) => json!({"event": SESSION_START, "session_id": session_id}),
        (false, None) => return HookOutcome::NoSessionId,
    };
    match client.request("POST", &report_path(process_id), Some(&body)) {
        Ok(_) if prompt => HookOutcome::PromptReported,
        Ok(_) => HookOutcome::Reported,
        Err(err) => HookOutcome::Failed(err.to_string()),
    }
}

/// One hook run against `client` for `process_id`, reading the hook JSON
/// from `input`. Pure apart from the one request, so it is testable without
/// touching the process environment.
pub fn run(process_id: Option<u64>, client: &Client, input: &mut dyn Read) -> HookOutcome {
    let Some(process_id) = under_the_app(process_id, client) else {
        return HookOutcome::Skipped;
    };
    let Some(text) = read_input(input) else {
        return HookOutcome::NoSessionId;
    };
    report(process_id, client, &text)
}

/// The client the hook reports through: the environment's, with the hook's
/// short timeouts.
pub fn hook_client() -> Client {
    Client::from_env().with_timeouts(CONNECT_TIMEOUT, IO_TIMEOUT)
}

/// The subcommand's entry point: environment → read the input → report,
/// each half under its own deadline. Returns normally in every case, without
/// a word (the caller exits 0).
pub fn main() {
    let process_id = parse_process_id(std::env::var("CHAPPA_AI_PROCESS_ID").ok().as_deref());
    let client = hook_client();
    let Some(process_id) = under_the_app(process_id, &client) else {
        return;
    };
    let (input_tx, input_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    // The work runs on its own thread so a stalled stdin or server cannot
    // hold the agent past the deadlines: returning from `main` ends the
    // process with the worker still blocked.
    std::thread::spawn(move || {
        let Some(text) = read_input(&mut std::io::stdin().lock()) else {
            return;
        };
        let _ = input_tx.send(());
        let _ = done_tx.send(report(process_id, &client, &text));
    });
    if input_rx.recv_timeout(INPUT_DEADLINE).is_err() {
        return;
    }
    let _ = done_rx.recv_timeout(NETWORK_DEADLINE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TokenSource;

    #[test]
    fn the_session_id_is_read_from_the_hook_payload_and_unknown_fields_are_ignored() {
        let payload = r#"{"session_id":"9e93b89b-6d27-456e-8591-58f578689d2e","transcript_path":"t.jsonl",
            "cwd":"/w","hook_event_name":"SessionStart","source":"clear","model":{"id":"m"},"extra":[1,2]}"#;
        assert_eq!(
            parse_session_id(payload).as_deref(),
            Some("9e93b89b-6d27-456e-8591-58f578689d2e")
        );
        // Surrounding whitespace in the stream and in the id itself.
        assert_eq!(
            parse_session_id("\n {\"session_id\": \"  abc \"}\n").as_deref(),
            Some("abc")
        );
        for bad in [
            "",
            "not json",
            "[]",
            "\"abc\"",
            r#"{"session_id":""}"#,
            r#"{"session_id":"  "}"#,
            r#"{"session_id":42}"#,
            r#"{"session_id":null}"#,
            r#"{"hook_event_name":"SessionStart"}"#,
        ] {
            assert_eq!(parse_session_id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_the_prompt_submit_event_reads_as_an_accepted_prompt() {
        assert!(is_prompt_submit(
            r#"{"session_id":"abc","hook_event_name":"UserPromptSubmit","prompt":"hi"}"#
        ));
        for other in [
            r#"{"session_id":"abc","hook_event_name":"SessionStart","source":"startup"}"#,
            r#"{"session_id":"abc"}"#,
            r#"{"hook_event_name":"userpromptsubmit"}"#,
            "not json",
            "",
        ] {
            assert!(!is_prompt_submit(other), "{other:?}");
        }
    }

    #[test]
    fn the_process_id_must_be_a_plain_integer() {
        assert_eq!(parse_process_id(Some("12")), Some(12));
        assert_eq!(parse_process_id(Some(" 7\n")), Some(7));
        for bad in [None, Some(""), Some("stale"), Some("-1"), Some("1.5")] {
            assert_eq!(parse_process_id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn outside_the_app_nothing_is_read_or_sent() {
        // A reader that fails the test if it is touched.
        struct Untouchable;
        impl Read for Untouchable {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                panic!("stdin must not be read when the hook is skipped");
            }
        }
        let missing =
            std::env::temp_dir().join(format!("chappa-ai-mcp-no-endpoint-{}", std::process::id()));
        let client = Client::from_endpoint_file(
            missing.join("control_endpoint"),
            TokenSource::Literal("t".into()),
        );
        // No process id.
        assert_eq!(run(None, &client, &mut Untouchable), HookOutcome::Skipped);
        // A process id, but no app has written its endpoint file.
        assert_eq!(
            run(Some(12), &client, &mut Untouchable),
            HookOutcome::Skipped
        );
    }
}
