//! A session hook's report is answered before it is handled: the hook that
//! sent it is holding the person's prompt, so the control surface answers
//! 202 as soon as the report's shape is checked, whatever the worker that
//! records it is doing.

use std::io::Write;
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use app_lib::control_http::{self, ControlState};
use app_lib::hook_reports::{HookEvent, HookReport, HookReports};
use serde_json::{json, Value};

const PERSON: &str = "the-persons-token-for-tests";

fn post(addr: &str, path: &str, body: &str) -> (u16, Value, Duration) {
    let started = Instant::now();
    let mut stream = TcpStream::connect(addr).expect("connect");
    // Long enough that a route which waited for the worker would show up as
    // a timeout below, not as a hang.
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {PERSON}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let reply = chappa_ai_mcp::http::read_control_reply(&mut stream).expect("a reply");
    let value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, value, started.elapsed())
}

/// The worker is stuck on the report before; the route still answers at
/// once, and the report is handled once the worker is free again.
#[test]
fn a_hook_report_is_answered_while_its_handling_is_still_blocked() {
    let reports = HookReports::default();
    let (seen_tx, seen_rx) = mpsc::channel::<HookReport>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    // A worker that blocks on every report until the test lets it go: what
    // a store busy writing looks like to the worker.
    assert!(reports.start(move |report| {
        let _ = seen_tx.send(report);
        let _ = release_rx.recv();
    }));
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let addr = server.server_addr().to_string();
    let state = ControlState {
        hook_reports: reports.clone(),
        ..ControlState::default()
    };
    std::thread::spawn(move || control_http::serve(server, state, PERSON.to_owned()));

    let (status, body, took) = post(
        &addr,
        "/processes/7/hook_report",
        r#"{"event": "session_start", "session_id": "ses-1"}"#,
    );
    assert_eq!(status, 202, "{body}");
    assert_eq!(body, json!({"id": 7, "accepted": true}));
    assert!(took < Duration::from_secs(2), "took {took:?}");
    let first = seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the worker took it");
    assert_eq!(
        first,
        HookReport {
            id: 7,
            event: HookEvent::SessionStart,
            session_id: Some("ses-1".into()),
        }
    );

    // The worker is now blocked inside that report; the next one is still
    // answered at once, and waits its turn.
    let (status, body, took) = post(
        &addr,
        "/processes/7/hook_report",
        r#"{"event": "prompt_submitted", "session_id": "ses-1"}"#,
    );
    assert_eq!(status, 202, "{body}");
    assert!(took < Duration::from_secs(2), "took {took:?}");
    assert!(
        seen_rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "the worker is still on the first report"
    );
    assert_eq!(reports.pending(), 1);
    release_tx.send(()).unwrap();
    let second = seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("handled once the worker is free");
    assert_eq!(second.event, HookEvent::PromptSubmitted);
    release_tx.send(()).unwrap();

    // A report the route cannot read is refused, never queued.
    let (status, body, _) = post(
        &addr,
        "/processes/7/hook_report",
        r#"{"event": "session_end"}"#,
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(reports.pending(), 0);
    assert_eq!(reports.dropped(), 0);
}
