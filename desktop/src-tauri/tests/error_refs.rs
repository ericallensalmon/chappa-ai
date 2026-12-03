//! Internal errors over the real control surface: a 5xx names a reference
//! and nothing else (no store text, no paths), the detail is in the log and
//! readable by the person under that reference, an agent token cannot read
//! it, `chappa-ai-mcp` relays the generic text, and 4xx messages are the
//! caller's and stay as they were.

use std::io::Write;
use std::net::TcpStream;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use app_lib::caller::AgentGrant;
use app_lib::control_http::{self, ControlState};
use app_lib::coordination::{Coordination, DB_FILE};
use app_lib::registry::Registry;
use serde_json::{json, Value};

const PERSON: &str = "the-persons-token-for-tests";

// ---- a log that keeps every line ---------------------------------------------

struct Capture;

fn lines() -> &'static Mutex<Vec<String>> {
    static LINES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    LINES.get_or_init(|| Mutex::new(Vec::new()))
}

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        lines().lock().unwrap().push(record.args().to_string());
    }
    fn flush(&self) {}
}

fn capture_log() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let _ = log::set_boxed_logger(Box::new(Capture));
        log::set_max_level(log::LevelFilter::Trace);
    });
}

fn logged(needle: &str) -> Vec<String> {
    lines()
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.contains(needle))
        .cloned()
        .collect()
}

// ---- the server ----------------------------------------------------------------

fn http(addr: &str, method: &str, path: &str, token: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let reply = chappa_ai_mcp::http::read_control_reply(&mut stream).expect("control reply");
    let value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, value)
}

struct World {
    dir: tempfile::TempDir,
    addr: String,
    store: Coordination,
    registry: Registry,
}

/// A control server over a coordination store in a temp folder.
fn world() -> World {
    capture_log();
    let dir = tempfile::tempdir().unwrap();
    let store = Coordination::default();
    store.open(dir.path().join("cfg").join(DB_FILE)).unwrap();
    let registry = Registry::default();
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let addr = server.server_addr().to_string();
    let state = ControlState {
        coordination: store.clone(),
        registry: registry.clone(),
        ..ControlState::default()
    };
    std::thread::spawn(move || control_http::serve(server, state, PERSON.to_owned()));
    World {
        dir,
        addr,
        store,
        registry,
    }
}

impl World {
    /// Break the store under the app: its scratchpad table is gone, so the
    /// next read fails inside sqlite.
    fn break_store(&self) {
        let conn = rusqlite::Connection::open(self.dir.path().join("cfg").join(DB_FILE)).unwrap();
        conn.execute_batch("DROP TABLE scratchpad_history; DROP TABLE scratchpads;")
            .unwrap();
    }

    fn agent_token(&self) -> String {
        self.registry
            .tokens()
            .mint(AgentGrant {
                process_id: 4242,
                project_id: Some(1),
                parent_process_id: None,
                tool: None,
                created_ms: 0,
                boundary: Default::default(),
            })
            .unwrap()
    }

    fn folder(&self) -> String {
        self.dir.path().display().to_string()
    }
}

/// The reference in a generic 5xx body; fails unless the body is exactly
/// the generic one.
fn reference_of(body: &Value) -> String {
    let message = body["message"].as_str().unwrap_or_default();
    let reference = message
        .strip_prefix("internal error (ref ")
        .and_then(|m| m.split_once(')'))
        .map(|(r, _)| r.to_owned())
        .unwrap_or_default();
    assert_eq!(
        body,
        &json!({"error": "internal", "message": format!("internal error (ref {reference}); details are in the app log")}),
    );
    assert_eq!(reference.len(), 8, "{body}");
    reference
}

/// A sqlite failure answers the generic body: no sqlite text, no table
/// name, no store path. The detail is logged once under the reference.
#[test]
fn a_store_internal_error_answers_only_a_reference() {
    let w = world();
    w.break_store();
    let (status, body) = http(&w.addr, "GET", "/scratchpads?project_id=1", PERSON, "");
    assert_eq!(status, 500, "{body}");
    let text = body.to_string();
    for leak in [
        "sqlite",
        "no such table",
        "scratchpads",
        DB_FILE,
        &w.folder(),
    ] {
        assert!(!text.contains(leak), "{leak} in {text}");
    }
    let reference = reference_of(&body);
    let lines = logged(&reference);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("no such table"), "{lines:?}");
}

/// The person reads the detail back under its reference; an agent token
/// is refused before the route runs, and an unknown reference is a 404.
#[test]
fn only_the_person_reads_an_internal_error_by_reference() {
    let w = world();
    w.break_store();
    let (_, body) = http(&w.addr, "GET", "/scratchpads?project_id=1", PERSON, "");
    let reference = reference_of(&body);

    let agent = w.agent_token();
    let (status, refused) = http(&w.addr, "GET", &format!("/errors/{reference}"), &agent, "");
    assert_eq!(status, 403, "{refused}");
    assert!(!refused.to_string().contains("no such table"), "{refused}");

    let (status, detail) = http(&w.addr, "GET", &format!("/errors/{reference}"), PERSON, "");
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["ref"], reference.as_str());
    assert_eq!(detail["status"], 500);
    assert!(
        detail["detail"].as_str().unwrap().contains("no such table"),
        "{detail}"
    );

    let (status, missing) = http(&w.addr, "GET", "/errors/00000000zz", PERSON, "");
    assert_eq!(status, 404, "{missing}");
}

/// A 4xx describes the caller's own request and keeps its message.
#[test]
fn four_hundred_messages_are_unchanged() {
    let w = world();
    let (status, body) = http(&w.addr, "GET", "/scratchpads/999", PERSON, "");
    assert_eq!(status, 404);
    assert_eq!(body, w.store.scratchpad_get(999).unwrap_err().to_json());

    let (status, body) = http(&w.addr, "GET", "/no/such/route", PERSON, "");
    assert_eq!(status, 404);
    assert_eq!(
        body,
        json!({"error": "unknown route (GET / lists the surface)"})
    );

    let (status, body) = http(&w.addr, "POST", "/processes", PERSON, "{not json");
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().starts_with("bad body: "),
        "{body}"
    );

    let agent = w.agent_token();
    let (status, body) = http(&w.addr, "POST", "/agents/reap", &agent, "");
    assert_eq!(status, 403);
    assert_eq!(
        body,
        json!({"error": "forbidden: this route is the person's; an agent token does not reach it"})
    );
}

/// What an agent sees through `chappa-ai-mcp` is the generic text with the
/// reference, never the store's.
#[test]
fn chappa_ai_mcp_relays_only_the_generic_text() {
    let w = world();
    w.break_store();
    let client = chappa_ai_mcp::Client::new(
        format!("http://{}", w.addr),
        chappa_ai_mcp::TokenSource::Literal(PERSON.into()),
    );
    let err = chappa_ai_mcp::call_tool(&client, "scratchpad_list", &json!({"project_id": 1}))
        .unwrap_err()
        .to_string();
    assert!(err.contains("internal error (ref "), "{err}");
    assert!(err.contains("details are in the app log"), "{err}");
    for leak in ["sqlite", "no such table", DB_FILE, &w.folder()] {
        assert!(!err.contains(leak), "{leak} in {err}");
    }
}
