//! Control-surface tests: token
//! file created once with restrictive permissions, control routes reject a
//! bad/missing token, `GET /` matches the
//! registered handlers (walking the shared const), argv survives unsplit,
//! submit is one atomic write, receipts + journal + confirm-gated close.
//!
//! Servers bind ephemeral ports (never the app's 8324) so a running app on the
//! host can't collide with the suite. Real terminals: `cmd` on Windows, `sh`
//! elsewhere — same split as tests/pump.rs.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

use app_lib::control_http::{
    self, load_or_create_token, route_index, route_summary, route_table_json, ControlState, ROUTES,
    ROUTE_INDEX_BUDGET, TOKEN_FILE,
};
use app_lib::coordination::{Coordination, DB_FILE};
use app_lib::registry::Registry;
use serde_json::{json, Value};

/// Hand-rolled HTTP/1.1 client: one request per connection, the reply read
/// by the same decoder `chappa-ai-mcp` uses.
fn http(addr: &str, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, Value) {
    let reply = http_raw(addr, method, path, token, body);
    let value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, value)
}

/// [`http`] with the decoded reply as it came.
fn http_raw(
    addr: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> chappa_ai_mcp::http::Response {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    chappa_ai_mcp::http::read_control_reply(&mut stream).expect("control reply")
}

fn start_control(state: ControlState) -> (String, String) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let addr = server.server_addr().to_string();
    let token = "t0ken-for-tests".to_owned();
    let t = token.clone();
    std::thread::spawn(move || control_http::serve(server, state, t));
    (addr, token)
}

#[cfg(windows)]
fn shell_echoing_argv() -> (String, Vec<String>) {
    // `cmd /K echo a b c` prints the argument then stays interactive.
    (
        "cmd".into(),
        vec!["/K".into(), "echo".into(), "a b c".into()],
    )
}

#[cfg(not(windows))]
fn shell_echoing_argv() -> (String, Vec<String>) {
    (
        "sh".into(),
        vec![
            "-c".into(),
            "echo \"$1\"; exec sh".into(),
            "sh".into(),
            "a b c".into(),
        ],
    )
}

/// Poll `/output` until a row contains `needle` (or panic after 10s).
fn wait_for_text(addr: &str, token: &str, id: u64, needle: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (status, body) = http(
            addr,
            "GET",
            &format!("/processes/{id}/output"),
            Some(token),
            "",
        );
        assert_eq!(status, 200);
        let rows: Vec<String> = body["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap().to_owned())
            .collect();
        if rows.iter().any(|r| r.contains(needle)) {
            return rows;
        }
        assert!(
            Instant::now() < deadline,
            "never saw {needle:?} in output; last rows: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn token_file_is_created_once_with_restrictive_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg"); // does not exist yet: created
    let first = load_or_create_token(&cfg).expect("create token");
    assert_eq!(first.len(), 64, "32 random bytes, hex");
    assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
    let second = load_or_create_token(&cfg).expect("reload token");
    assert_eq!(first, second, "an existing token is never regenerated");
    let on_disk = std::fs::read_to_string(cfg.join(TOKEN_FILE)).unwrap();
    assert_eq!(on_disk.trim(), first);
    assert_restrictive(&cfg.join(TOKEN_FILE));
}

/// A token file someone else could read (made by hand, copied in, or left
/// under a shared folder's access list) is replaced, never reused: its
/// token may already be known.
#[test]
fn a_token_file_readable_by_others_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let leaked = "ab".repeat(32);
    std::fs::write(cfg.join(TOKEN_FILE), &leaked).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(cfg.join(TOKEN_FILE), std::fs::Permissions::from_mode(0o644))
            .unwrap();
    }
    let token = load_or_create_token(&cfg).expect("replace");
    assert_ne!(token, leaked);
    assert_eq!(token.len(), 64);
    assert_restrictive(&cfg.join(TOKEN_FILE));
    assert_eq!(
        load_or_create_token(&cfg).unwrap(),
        token,
        "kept from now on"
    );
}

#[cfg(unix)]
fn assert_restrictive(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "token must be owner-only (got {mode:o})");
}

#[cfg(windows)]
fn assert_restrictive(path: &Path) {
    let out = std::process::Command::new("icacls")
        .arg(path)
        .output()
        .expect("icacls");
    let text = String::from_utf8_lossy(&out.stdout);
    let aces: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(":(") || l.contains(":F") || l.contains("(F)"))
        .collect();
    assert!(
        !text.contains("(I)"),
        "inherited ACEs must be stripped: {text}"
    );
    assert_eq!(aces.len(), 1, "exactly one ACE (the owner): {text}");
    let user = std::env::var("USERNAME").unwrap();
    assert!(
        aces[0].to_lowercase().contains(&user.to_lowercase()),
        "the single ACE must be the current user: {text}"
    );
}

#[test]
fn control_routes_reject_bad_or_missing_token() {
    let (addr, token) = start_control(ControlState::default());
    let (status, body) = http(&addr, "GET", "/processes", None, "");
    assert_eq!(status, 401);
    assert!(body["error"].as_str().unwrap().contains("control_token"));
    let (status, _) = http(&addr, "GET", "/processes", Some("wrong"), "");
    assert_eq!(status, 401);
    // Even the discovery route needs it — "every request must carry it".
    let (status, _) = http(&addr, "GET", "/", None, "");
    assert_eq!(status, 401);
    let (status, body) = http(&addr, "GET", "/processes", Some(&token), "");
    assert_eq!(status, 200);
    assert_eq!(body, json!([]));
}

/// `GET /` is rendered from ROUTES, and ROUTES is what dispatch walks: every
/// listed (method, path) reaches a handler (never the unknown-route 404),
/// and nothing outside the table does.
#[test]
fn route_list_matches_the_registered_handlers() {
    let (addr, token) = start_control(ControlState::default());
    let (status, body) = http(&addr, "GET", "/?detail=full", Some(&token), "");
    assert_eq!(status, 200);
    assert_eq!(body["routes"], json!(route_table_json()));
    assert_eq!(body["routes"].as_array().unwrap().len(), ROUTES.len());
    let (status, index) = http(&addr, "GET", "/", Some(&token), "");
    assert_eq!(status, 200);
    assert_eq!(index["routes"], json!(route_index()));
    assert_eq!(index["routes"].as_array().unwrap().len(), ROUTES.len());

    for route in ROUTES {
        let concrete = route
            .path
            .replace("{id}", "999999")
            .replace("{project}", "999999")
            .replace("{name}", "nope")
            .replace("{rid}", "999999")
            .replace("{record_id}", "no-such-record");
        let body = if route.method == "POST" { "{}" } else { "" };
        let (status, reply) = http(&addr, route.method, &concrete, Some(&token), body);
        let err = reply["error"].as_str().unwrap_or("");
        assert!(
            !err.contains("unknown route"),
            "{} {} is listed but not routed ({status}: {err})",
            route.method,
            route.path
        );
        // A wrong method on a known path is 405, proving the path matched.
        let other = if route.method == "GET" { "POST" } else { "GET" };
        let has_sibling = ROUTES
            .iter()
            .any(|r| r.path == route.path && r.method == other);
        if !has_sibling {
            let (status, _) = http(&addr, other, &concrete, Some(&token), body);
            assert_eq!(status, 405, "{other} {concrete}");
        }
    }
    let (status, reply) = http(&addr, "GET", "/nope", Some(&token), "");
    assert_eq!(status, 404);
    assert!(reply["error"].as_str().unwrap().contains("unknown route"));
}

/// The end-to-end loop the host checklist runs, minus the MCP hop: spawn
/// with an argument containing spaces, read the whole screen
///, send_input with submit as ONE write and get
/// a receipt off the byte counter, see it in the journal, see
/// liveness flip, send raw bytes, close only
/// with confirm.
#[test]
fn spawn_input_receipt_journal_close_round_trip() {
    let registry = Registry::default();
    let (addr, token) = start_control(ControlState {
        registry: registry.clone(),
        ..ControlState::default()
    });
    let (command, args) = shell_echoing_argv();
    let (status, body) = http(
        &addr,
        "POST",
        "/processes",
        Some(&token),
        &json!({"command": command, "args": args, "name": "argv probe", "cols": 100, "rows": 10})
            .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_u64().unwrap();
    assert_eq!(body["name"], "argv probe");

    // THE SPACED ARGUMENT REACHED the child intact.
    wait_for_text(&addr, &token, id, "a b c");

    // LIVENESS IS BYTE FLOW. has_output flipped, child alive.
    let (_, row) = http(&addr, "GET", &format!("/processes/{id}"), Some(&token), "");
    assert_eq!(row["has_output"], true);
    assert_eq!(row["child_alive"], true);
    assert!(row["output_bytes"].as_u64().unwrap() > 0);
    assert!(row["last_output_at"].as_u64().unwrap() > 0);
    assert_eq!(row["cols"], 100);
    // The listing carries the same row.
    let (_, list) = http(&addr, "GET", "/processes", Some(&token), "");
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], id);

    // SUBMIT = TEXT + \r in one write; receipt sees the echo.
    let (status, receipt) = http(
        &addr,
        "POST",
        &format!("/processes/{id}/input"),
        Some(&token),
        &json!({"text": "echo hi-from-control", "submit": true, "wait_ms": 2000}).to_string(),
    );
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["written"], true);
    assert_eq!(receipt["bytes_len"], "echo hi-from-control\r".len());
    assert_eq!(receipt["had_output_within_ms"], true, "{receipt}");
    assert!(receipt["seq_after"].as_u64().unwrap() > receipt["seq_before"].as_u64().unwrap());
    wait_for_text(&addr, &token, id, "hi-from-control");

    // RAW BYTES TAKE the same door (a lone CR here).
    let (status, receipt) = http(
        &addr,
        "POST",
        &format!("/processes/{id}/bytes"),
        Some(&token),
        &json!({"bytes": [13], "wait_ms": 500}).to_string(),
    );
    assert_eq!(status, 200);
    assert_eq!(receipt["bytes_len"], 1);

    // BOTH DELIVERIES ARE in the journal, in order, with the
    // exact payload sizes.
    let (_, journal) = http(
        &addr,
        "GET",
        &format!("/processes/{id}/input_journal"),
        Some(&token),
        "",
    );
    let records = journal["records"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["text"], "echo hi-from-control");
    assert_eq!(records[0]["submit"], true);
    assert_eq!(records[0]["bytes_len"], "echo hi-from-control\r".len());
    assert_eq!(records[1]["submit"], false);
    assert_eq!(records[1]["bytes_len"], 1);
    assert!(records[0]["ts"].as_u64().unwrap() <= records[1]["ts"].as_u64().unwrap());

    // Journal is a ring of 100: 110 no-op writes (empty text) keep it capped.
    for _ in 0..110 {
        registry.write_journaled(id as u32, b"", String::new(), false);
    }
    let (_, journal) = http(
        &addr,
        "GET",
        &format!("/processes/{id}/input_journal"),
        Some(&token),
        "",
    );
    assert_eq!(journal["records"].as_array().unwrap().len(), 100);

    // Explicit history window: offset>0 returns history only (no screen).
    let (status, out) = http(
        &addr,
        "GET",
        &format!("/processes/{id}/output?lines=5&offset=1"),
        Some(&token),
        "",
    );
    assert_eq!(status, 200);
    assert_eq!(out["offset"], 1);
    assert!(out["rows"].as_array().unwrap().len() <= 5);

    // Close requires confirm.
    let (status, body) = http(
        &addr,
        "POST",
        &format!("/processes/{id}/close"),
        Some(&token),
        "{}",
    );
    assert_eq!(status, 400);
    assert!(body["error"].as_str().unwrap().contains("confirm"));
    assert!(
        registry.handle(id as u32).is_some(),
        "not closed without confirm"
    );
    let (status, _) = http(
        &addr,
        "POST",
        &format!("/processes/{id}/close"),
        Some(&token),
        r#"{"confirm": true}"#,
    );
    assert_eq!(status, 200);
    let (status, _) = http(&addr, "GET", &format!("/processes/{id}"), Some(&token), "");
    assert_eq!(status, 404);
}

/// `/input` is text, not keys: escape sequences and control bytes in it are
/// removed and counted in the reply, and a message of several lines goes as
/// ONE bracketed paste with one Enter after it when the program turned that
/// mode on, so its first line break cannot submit it early.
#[cfg(unix)]
#[test]
fn send_input_removes_controls_and_keeps_a_multi_line_message_one_paste() {
    let registry = Registry::default();
    let (addr, token) = start_control(ControlState {
        registry: registry.clone(),
        ..ControlState::default()
    });
    // A program that turns bracketed paste on, then reads quietly.
    let (status, body) = http(
        &addr,
        "POST",
        "/processes",
        Some(&token),
        &json!({
            "command": "sh",
            "args": ["-c", "printf '\\033[?2004hready\\n'; exec cat >/dev/null"],
            "cols": 80,
            "rows": 10,
        })
        .to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_u64().unwrap();
    wait_for_text(&addr, &token, id, "ready");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !registry
        .handle(id as u32)
        .and_then(|h| h.modes())
        .is_some_and(|m| m.bracketed_paste)
    {
        assert!(Instant::now() < deadline, "bracketed paste never turned on");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Copied colours, a title OSC, Ctrl-C and a paste terminator.
    let text = "\x1b[31mline one\x1b[0m\x03\nline two\x1b]0;t\x07\x1b[201~";
    let (status, receipt) = http(
        &addr,
        "POST",
        &format!("/processes/{id}/input"),
        Some(&token),
        &json!({"text": text, "submit": true, "wait_ms": 0}).to_string(),
    );
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["controls_removed"], 5, "{receipt}");
    let typed = "\x1b[200~line one\rline two\x1b[201~\r";
    assert_eq!(receipt["bytes_len"], typed.len(), "{receipt}");
    let (_, journal) = http(
        &addr,
        "GET",
        &format!("/processes/{id}/input_journal"),
        Some(&token),
        "",
    );
    assert_eq!(journal["records"][0]["text"], "line one\nline two");

    // Plain text reports zero removals and is written as typed.
    let (_, receipt) = http(
        &addr,
        "POST",
        &format!("/processes/{id}/input"),
        Some(&token),
        &json!({"text": "plain", "submit": true, "wait_ms": 0}).to_string(),
    );
    assert_eq!(receipt["controls_removed"], 0, "{receipt}");
    assert_eq!(receipt["bytes_len"], "plain\r".len(), "{receipt}");
    let _ = http(
        &addr,
        "POST",
        &format!("/processes/{id}/close"),
        Some(&token),
        r#"{"confirm": true}"#,
    );
}

/// Review: caller-controlled sizes are bounded with a 400, never a
/// panic (zero-row grid) or a wrapped-around window (lines + offset).
#[test]
fn spawn_and_output_reject_out_of_range_sizes() {
    let registry = Registry::default();
    let (addr, token) = start_control(ControlState {
        registry: registry.clone(),
        ..ControlState::default()
    });
    let (status, body) = http(&addr, "POST", "/processes", Some(&token), r#"{"rows": 0}"#);
    assert_eq!(status, 400);
    assert!(body["error"].as_str().unwrap().contains("rows"));
    let (status, _) = http(
        &addr,
        "POST",
        "/processes",
        Some(&token),
        r#"{"cols": 70000}"#,
    );
    assert_eq!(status, 400, "u16 overflow is a bad body, not a spawn");
    assert!(registry.list().is_empty(), "nothing spawned");

    let (command, args) = shell_echoing_argv();
    let (status, body) = http(
        &addr,
        "POST",
        "/processes",
        Some(&token),
        &json!({"command": command, "args": args}).to_string(),
    );
    assert_eq!(status, 200);
    let id = body["id"].as_u64().unwrap();
    let (status, _) = http(
        &addr,
        "GET",
        &format!("/processes/{id}/output?lines=18446744073709551615&offset=1"),
        Some(&token),
        "",
    );
    assert_eq!(status, 400, "overflowing window is refused, not wrapped");
    let (status, out) = http(
        &addr,
        "GET",
        &format!("/processes/{id}/output?lines=5&offset=2"),
        Some(&token),
        "",
    );
    assert_eq!(status, 200);
    assert!(out["rows"].as_array().unwrap().len() <= 5);
    registry.close(id as u32);
}

/// Cleanup: `GET /` also says WHICH instance answered. 8324 is a
/// single fixed port, so when two chappa-ai builds are open one silently
/// serves every agent tool call — pid + config dir make that diagnosable.
#[test]
fn the_route_table_identifies_the_instance() {
    let (addr, token) = start_control(ControlState {
        config_dir: std::path::PathBuf::from("C:/tmp/chappa-cfg"),
        ..ControlState::default()
    });
    for path in ["/", "/?detail=full", "/?route=/processes"] {
        let (status, body) = http(&addr, "GET", path, Some(&token), "");
        assert_eq!(status, 200, "{path}");
        assert_eq!(body["instance"]["pid"], std::process::id(), "{path}");
        assert_eq!(
            body["instance"]["config_dir"], "C:/tmp/chappa-cfg",
            "{path}"
        );
    }
    // Still the whole table alongside it, when asked for.
    let (_, body) = http(&addr, "GET", "/?detail=full", Some(&token), "");
    assert_eq!(body["routes"], json!(route_table_json()));
}

/// The default `GET /` is the first thing a client reads, so it stays
/// small whatever the descriptions grow to: it fails past the budget,
/// naming the longest lines so the fix is obvious.
#[test]
fn the_default_route_index_stays_within_its_budget() {
    let (addr, token) = start_control(ControlState {
        config_dir: std::path::PathBuf::from(
            "/a/config/dir/of/an/ordinary/length/com.chappa-ai.desktop",
        ),
        ..ControlState::default()
    });
    let reply = http_raw(&addr, "GET", "/", Some(&token), "");
    assert_eq!(reply.status, 200);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    let mut lines: Vec<&str> = body["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    lines.sort_by_key(|l| std::cmp::Reverse(l.len()));
    assert!(
        reply.body.len() <= ROUTE_INDEX_BUDGET,
        "GET / is {} bytes, over its {ROUTE_INDEX_BUDGET}-byte budget; the longest lines:\n{}",
        reply.body.len(),
        lines[..5].join("\n")
    );
    assert!(
        body["detail"].as_str().unwrap().contains("detail=full"),
        "the index says where the full text is"
    );
}

/// Every route has a one-line summary: non-empty, one line, short, and
/// the start of its own description.
#[test]
fn every_route_has_a_one_line_summary() {
    for route in ROUTES {
        let summary = route_summary(route.description);
        let what = format!("{} {}", route.method, route.path);
        assert!(!summary.trim().is_empty(), "{what} has no summary");
        assert!(!summary.contains('\n'), "{what}: {summary}");
        assert!(summary.chars().count() <= 91, "{what}: {summary}");
        let stem = summary.trim_end_matches('…');
        assert!(
            route.description.starts_with(stem),
            "{what}: the summary `{summary}` is not the start of its description"
        );
    }
    // A sentence ends at a period outside code and brackets.
    assert_eq!(
        route_summary("Read `a.b` (see x. y) first. Then more."),
        "Read `a.b` (see x. y) first."
    );
    assert_eq!(route_summary("No period at all"), "No period at all");
    assert_eq!(
        route_summary("Use e.g. this one. Not this."),
        "Use e.g. this one."
    );
    let long = route_summary(&"word ".repeat(40));
    assert!(long.ends_with('…') && long.chars().count() <= 91, "{long}");
}

/// `?detail=full` is the table the API doc is generated from: every row it
/// answers is a row of the checked-in doc, word for word.
#[test]
fn the_full_route_table_matches_the_generated_doc() {
    let (addr, token) = start_control(ControlState::default());
    let (status, body) = http(&addr, "GET", "/?detail=full", Some(&token), "");
    assert_eq!(status, 200);
    let doc = control_http::render_api_doc();
    let rows = body["routes"].as_array().unwrap();
    assert_eq!(rows.len(), ROUTES.len());
    for row in rows {
        let (method, path) = (
            row["method"].as_str().unwrap(),
            row["path"].as_str().unwrap(),
        );
        let description = row["description"].as_str().unwrap().replace('|', "\\|");
        let line = doc
            .lines()
            .find(|l| l.starts_with(&format!("| `{method}` | `{path}` |")))
            .unwrap_or_else(|| panic!("{method} {path} is not in the doc"));
        assert!(
            line.ends_with(&format!(" | {description} |")),
            "{method} {path}: the doc row differs from the full table"
        );
    }
}

/// `?route=<path>` answers one path's routes in full (raw or
/// percent-encoded); an unknown path or a bad `detail` is an error.
#[test]
fn one_routes_full_text_is_one_query_away() {
    let (addr, token) = start_control(ControlState::default());
    let full = route_table_json();
    for query in ["/processes/{id}/output", "%2Fprocesses%2F%7Bid%7D%2Foutput"] {
        let (status, body) = http(&addr, "GET", &format!("/?route={query}"), Some(&token), "");
        assert_eq!(status, 200, "{query}");
        let want: Vec<&Value> = full
            .iter()
            .filter(|r| r["path"] == "/processes/{id}/output")
            .collect();
        assert_eq!(body["routes"], json!(want), "{query}");
    }
    // A path with two methods answers both.
    let (_, body) = http(&addr, "GET", "/?route=/scratchpads", Some(&token), "");
    assert_eq!(body["routes"].as_array().unwrap().len(), 2);
    let (status, body) = http(&addr, "GET", "/?route=/nope", Some(&token), "");
    assert_eq!(status, 404);
    assert!(body["error"].as_str().unwrap().contains("/nope"));
    let (status, _) = http(&addr, "GET", "/?detail=some", Some(&token), "");
    assert_eq!(status, 400);
    let (status, _) = http(
        &addr,
        "GET",
        "/?detail=full&route=/processes",
        Some(&token),
        "",
    );
    assert_eq!(status, 400);
}

/// The control row is now `TerminalSnapshot` + liveness (one shared `Entry`
/// conversion instead of two hand-copied structs). The WIRE SHAPE is the
/// contract — `CONTROL_API.md`, the MCP tool descriptions and any curl script
/// read these exact keys — so pin the whole key set and the shared values
/// against the rail listing's row for the same terminal.
#[test]
fn the_control_row_keeps_its_exact_wire_shape() {
    let registry = Registry::default();
    let (addr, token) = start_control(ControlState {
        registry: registry.clone(),
        ..ControlState::default()
    });
    let (command, args) = shell_echoing_argv();
    let (status, spawned) = http(
        &addr,
        "POST",
        "/processes",
        Some(&token),
        &json!({"command": command, "args": args, "name": "shape probe", "cols": 90, "rows": 12})
            .to_string(),
    );
    assert_eq!(status, 200, "{spawned}");
    let id = spawned["id"].as_u64().unwrap();
    wait_for_text(&addr, &token, id, "a b c");
    // The screen can show the echo before the event pump has turned
    // `starting` into `running`; every comparison below needs the settled
    // state, so wait for it rather than for time.
    wait_for_status(&addr, &token, id, "running");

    let (row, rail_row, list) = consistent_reads(&addr, &token, &registry, id);
    let keys: Vec<&str> = row
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "agent",
            "child_alive",
            "close_on_exit",
            "cols",
            "exit_code",
            "has_output",
            "id",
            "kind",
            "last_output_at",
            "last_run",
            "name",
            "output_bytes",
            "program_status",
            "project_id",
            "record_id",
            "rows",
            "seq",
            "status",
            "uuid",
        ],
        "the flattened base must contribute exactly the rail row's fields"
    );
    // The stable identity is a 32-hex uuid, and a bare
    // terminal belongs to no project.
    assert_eq!(row["uuid"].as_str().unwrap().len(), 32, "{}", row["uuid"]);
    assert_eq!(row["project_id"], Value::Null);
    assert_eq!(row["id"], id);
    assert_eq!(row["name"], "shape probe");
    assert_eq!(row["cols"], 90);
    assert_eq!(row["rows"], 12);
    // The status string is the status vocabulary, exactly as the rail listing
    // reports it for the same terminal (same `Entry` → snapshot conversion).
    assert_eq!(row["status"], "running");
    assert_eq!(row["status"], rail_row.status_str());
    assert_eq!(row["exit_code"], json!(rail_row.exit_code));
    // And the listing carries the identical object.
    assert_eq!(list[0], row);
    registry.close(id as u32);
}

/// Poll the control row until its `status` is `want` (or panic after 10s).
fn wait_for_status(addr: &str, token: &str, id: u64, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, row) = http(addr, "GET", &format!("/processes/{id}"), Some(token), "");
        if row["status"] == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "status never became {want:?}; last row: {row}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The control row, the rail row and the control listing, read so that all
/// three describe the same moment: the row is read again after the other two
/// and the set is retaken until nothing moved in between (a shell prompt
/// drawn late bumps `seq` and the output counters). Panics after 10s.
fn consistent_reads(
    addr: &str,
    token: &str,
    registry: &Registry,
    id: u64,
) -> (Value, term_core::status::TerminalSnapshot, Value) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, before) = http(addr, "GET", &format!("/processes/{id}"), Some(token), "");
        let rail_row = registry
            .list()
            .into_iter()
            .find(|r| r.id as u64 == id)
            .expect("rail row");
        let (_, list) = http(addr, "GET", "/processes", Some(token), "");
        let (_, after) = http(addr, "GET", &format!("/processes/{id}"), Some(token), "");
        if before == after && list[0] == after {
            return (after, rail_row, list);
        }
        assert!(
            Instant::now() < deadline,
            "the row never held still: {before} vs {after}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The server runs a FIXED pool of worker threads (no thread per request):
/// a burst still gets answered, and the pool keeps serving afterwards.
#[test]
fn a_burst_of_requests_is_served_by_the_worker_pool() {
    let (addr, token) = start_control(ControlState::default());
    let mut clients = Vec::new();
    for _ in 0..6 {
        let (addr, token) = (addr.clone(), token.clone());
        clients.push(std::thread::spawn(move || {
            for _ in 0..4 {
                let (status, body) = http(&addr, "GET", "/processes", Some(&token), "");
                assert_eq!(status, 200);
                assert_eq!(body, json!([]));
            }
        }));
    }
    for client in clients {
        client.join().expect("every request answered");
    }
    // Still alive after the burst.
    let (status, _) = http(&addr, "GET", "/processes", Some(&token), "");
    assert_eq!(status, 200);
}

/// 2026-08-30: a command with embedded double quotes must survive `cmd /C`
/// on Windows. The plain form is broken by CreateProcessW's `\"` escaping;
/// the env-var indirection (`cmd /C call %CHAPPA_CMD%`) is what the project
/// runner uses — prove it end to end with a real child.
#[cfg(windows)]
#[test]
fn cmd_indirection_preserves_embedded_quotes() {
    let registry = Registry::default();
    let (addr, token) = start_control(ControlState {
        registry: registry.clone(),
        ..ControlState::default()
    });
    let body = json!({
        "command": "cmd",
        "args": ["/K", "call", "%CHAPPA_CMD%"],
        "env": {"CHAPPA_CMD": "py -c \"print('quoted' + ' ok')\""},
    });
    let (status, spawned) = http(&addr, "POST", "/processes", Some(&token), &body.to_string());
    assert_eq!(status, 200, "{spawned}");
    let id = spawned["id"].as_u64().unwrap();
    let rows = wait_for_text(&addr, &token, id, "quoted ok");
    assert!(
        rows.iter().any(|r| r.contains("quoted ok")),
        "python never printed through cmd indirection: {rows:?}"
    );
    registry.close(id as u32);
}

/// Idempotent project routes without an initialized store answer a clear
/// 500, never a hang; an unknown project is a 404. The 500 names only a
/// reference; the person reads the reason back under it.
#[test]
fn project_routes_degrade_cleanly_without_a_store() {
    let (addr, token) = start_control(ControlState::default());
    let (status, body) = http(&addr, "GET", "/projects", Some(&token), "");
    assert_eq!(status, 500);
    assert_eq!(body["error"], "internal");
    assert!(!body.to_string().contains("not initialized"), "{body}");
    let message = body["message"].as_str().unwrap();
    let reference = &message["internal error (ref ".len()..][..8];
    let (status, detail) = http(
        &addr,
        "GET",
        &format!("/errors/{reference}"),
        Some(&token),
        "",
    );
    assert_eq!(status, 200, "{detail}");
    assert!(
        detail["detail"]
            .as_str()
            .unwrap()
            .contains("not initialized"),
        "{detail}"
    );
    let (status, _) = http(
        &addr,
        "POST",
        "/projects/1/processes/x/stop",
        Some(&token),
        "",
    );
    assert_eq!(status, 500);
}

/// The checked-in doc is the emitter's output. `CONTROL_API_WRITE=1`
/// regenerates it (also mirrored as a unit test in control_http.rs).
#[test]
fn control_api_doc_is_in_sync() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../CONTROL_API.md");
    let rendered = control_http::render_api_doc();
    if std::env::var_os("CONTROL_API_WRITE").is_some() {
        std::fs::write(&path, &rendered).expect("write CONTROL_API.md");
    }
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert_eq!(
        on_disk, rendered,
        "desktop/CONTROL_API.md is stale — run `CONTROL_API_WRITE=1 cargo test -p chappa-ai-desktop --test control control_api_doc`"
    );
}

/// Passing an agent launch past a secret scan that did not finish takes a
/// person's note in the app's own launch dialog. Nothing on the control
/// surface (and so nothing MCP's tools are built on) can ask for it: no
/// route, field, description or line of the API doc names it.
#[test]
fn no_route_can_launch_past_an_unfinished_scan() {
    for route in ROUTES {
        let text = format!(
            "{} {} {:?} {}",
            route.method, route.path, route.fields, route.description
        )
        .to_ascii_lowercase();
        assert!(!text.contains("anyway"), "{text}");
    }
    assert!(!control_http::render_api_doc()
        .to_ascii_lowercase()
        .contains("anyway"));
}

// ---- instance identity --------------------------------------------------------

/// Bind an ephemeral port, publish its endpoint file into `dir` exactly as
/// the app does after a successful bind, and serve.
fn start_published(
    dir: &Path,
    token: &str,
) -> (String, std::sync::Arc<control_http::ServerIdentity>) {
    start_published_with(dir, token, ControlState::default())
}

/// [`start_published`] serving `state`.
fn start_published_with(
    dir: &Path,
    token: &str,
    state: ControlState,
) -> (String, std::sync::Arc<control_http::ServerIdentity>) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let identity =
        std::sync::Arc::new(control_http::ServerIdentity::for_server(&server, token).unwrap());
    control_http::publish_endpoint(dir, &identity).unwrap();
    let addr = identity.addr.clone();
    let state = ControlState {
        identity: Some(identity.clone()),
        ..state
    };
    let t = token.to_owned();
    std::thread::spawn(move || control_http::serve(server, state, t));
    (addr, identity)
}

/// A plain tiny_http server that does not know the token: answers every
/// request 200 with an empty object and records each request's headers.
fn start_impostor() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let addr = server.server_addr().to_string();
    let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let mut line = format!("{} {}", request.method(), request.url());
            for h in request.headers() {
                line.push_str(&format!("\n{}: {}", h.field, h.value));
            }
            log.lock().unwrap().push(line);
            let _ = request.respond(tiny_http::Response::from_string("{}"));
        }
    });
    (addr, seen)
}

#[test]
fn the_endpoint_file_names_this_run_and_is_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, identity) = start_published(dir.path(), "t0ken");
    let path = control_http::endpoint_path(dir.path());
    let ep = chappa_ai_mcp::identity::read_endpoint_file(&path).unwrap();
    assert_eq!(ep.addr, addr);
    assert_eq!(ep.nonce, identity.nonce);
    assert_eq!(ep.pid, Some(u64::from(std::process::id())));
    assert!(!ep.nonce.is_empty());
    // A second run gets a different nonce.
    let (_, other) = start_published(tempfile::tempdir().unwrap().path(), "t0ken");
    assert_ne!(other.nonce, identity.nonce);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn the_identity_route_needs_no_token_and_proves_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let token = "t0ken-for-identity";
    let (addr, identity) = start_published(dir.path(), token);
    let challenge = "ab".repeat(32);
    let key_id =
        chappa_ai_mcp::identity::key_id(&chappa_ai_mcp::identity::token_digest(token), &challenge);
    let (status, body) = http(
        &addr,
        "GET",
        &format!("/identity?challenge={challenge}&key_id={key_id}"),
        None,
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["addr"], addr);
    assert_eq!(body["nonce"], identity.nonce);
    assert_eq!(
        body["proof"],
        chappa_ai_mcp::identity_proof(token, &challenge, &addr, &identity.nonce)
    );
    // Everything else still requires the token.
    let (status, _) = http(&addr, "GET", "/", None, "");
    assert_eq!(status, 401);
    // A malformed challenge or key id is refused rather than signed, and so
    // is a request without a key id (a client from before key ids).
    for query in [
        format!("challenge=short&key_id={key_id}"),
        format!("challenge={challenge}&key_id=short"),
        format!("challenge={challenge}&key_id={}", key_id.to_uppercase()),
        format!("challenge={challenge}"),
        format!("key_id={key_id}"),
    ] {
        let (status, _) = http(&addr, "GET", &format!("/identity?{query}"), None, "");
        assert_eq!(status, 400, "{query}");
    }
    let (status, _) = http(&addr, "GET", "/identity", None, "");
    assert_eq!(status, 400);
}

#[test]
fn chappa_ai_mcp_verifies_the_real_app_through_its_endpoint_file() {
    let dir = tempfile::tempdir().unwrap();
    let token = "t0ken-end-to-end";
    start_published(dir.path(), token);
    let client = chappa_ai_mcp::Client::from_endpoint_file(
        control_http::endpoint_path(dir.path()),
        chappa_ai_mcp::TokenSource::Literal(token.into()),
    );
    let out = chappa_ai_mcp::call_tool(&client, "list_processes", &json!({})).unwrap();
    assert_eq!(out, json!([]));
}

/// The app's server sends any reply over 32 KiB chunked. A ~200 KB
/// scratchpad goes through `chappa-ai-mcp` to the real app and comes back
/// intact; the same reply read the way the old hand-written reader did it
/// (everything after the blank line, as is) is not even JSON.
#[test]
fn a_large_reply_reaches_chappa_ai_mcp_intact() {
    let dir = tempfile::tempdir().unwrap();
    let token = "t0ken-large-reply";
    let coordination = Coordination::default();
    coordination
        .open(dir.path().join("db").join(DB_FILE))
        .unwrap();
    let (addr, _) = start_published_with(
        dir.path(),
        token,
        ControlState {
            coordination,
            ..ControlState::default()
        },
    );
    let client = chappa_ai_mcp::Client::from_endpoint_file(
        control_http::endpoint_path(dir.path()),
        chappa_ai_mcp::TokenSource::Literal(token.into()),
    );
    let content: String = (0..4000)
        .map(|i| format!("line {i:05}: {}\n", "x".repeat(40)))
        .collect();
    assert!(content.len() > 200_000);
    let created = chappa_ai_mcp::call_tool(
        &client,
        "scratchpad_write",
        &json!({"name": "big", "content": content}),
    )
    .unwrap();
    let id = created["scratchpad_id"].as_u64().unwrap();
    let pad = chappa_ai_mcp::call_tool(&client, "scratchpad_read", &json!({"scratchpad_id": id}))
        .unwrap();
    let got = pad["content"].as_str().unwrap_or_default();
    assert!(
        got == content,
        "{} of {} bytes came back ({} lines); the end: {:?}",
        got.len(),
        content.len(),
        pad["returned_lines"],
        &got[got.len().saturating_sub(120)..]
    );

    // The reply really was chunked, and the old reader got framing, not JSON.
    let mut stream = TcpStream::connect(&addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let req = format!(
        "GET /scratchpads/{id} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, rest) = text.split_once("\r\n\r\n").unwrap();
    assert!(
        head.to_ascii_lowercase()
            .contains("transfer-encoding: chunked"),
        "{head}"
    );
    assert!(serde_json::from_str::<Value>(rest).is_err());
}

#[test]
fn an_impostor_holding_the_port_is_refused_and_never_sees_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let token = "t0ken-not-for-impostors";
    // The real app ran here once; its port now belongs to something else.
    let (_, identity) = start_published(dir.path(), token);
    let (impostor, seen) = start_impostor();
    let stale = chappa_ai_mcp::Endpoint {
        addr: impostor.clone(),
        nonce: identity.nonce.clone(),
        pid: Some(1),
    };
    std::fs::write(control_http::endpoint_path(dir.path()), stale.to_json()).unwrap();
    let via_file = chappa_ai_mcp::Client::from_endpoint_file(
        control_http::endpoint_path(dir.path()),
        chappa_ai_mcp::TokenSource::Literal(token.into()),
    );
    let via_url = chappa_ai_mcp::Client::new(
        format!("http://{impostor}"),
        chappa_ai_mcp::TokenSource::Literal(token.into()),
    );
    for client in [via_file, via_url] {
        let err = chappa_ai_mcp::call_tool(&client, "list_processes", &json!({})).unwrap_err();
        assert!(
            matches!(err, chappa_ai_mcp::ToolError::Untrusted(_)),
            "{err:?}"
        );
    }
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty(), "the impostor was challenged");
    for request in seen.iter() {
        assert!(request.starts_with("GET /identity?challenge="), "{request}");
        assert!(!request.contains(token), "token leaked: {request}");
        assert!(
            !request.to_ascii_lowercase().contains("authorization"),
            "{request}"
        );
    }
}

/// After a failed bind the app keeps an endpoint file that a live instance
/// can still prove, and removes one that names a dead run or an impostor —
/// without ever sending the token to find out.
#[test]
fn a_failed_bind_retires_only_a_stale_endpoint_file() {
    let token = "t0ken-retire";
    // Live sibling: kept.
    let live = tempfile::tempdir().unwrap();
    start_published(live.path(), token);
    assert!(!control_http::retire_stale_endpoint(live.path(), token));
    assert!(control_http::endpoint_path(live.path()).exists());

    // Nothing listening any more: removed.
    let dead = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let ep = chappa_ai_mcp::Endpoint {
        addr: format!("127.0.0.1:{port}"),
        nonce: "old".into(),
        pid: None,
    };
    std::fs::write(control_http::endpoint_path(dead.path()), ep.to_json()).unwrap();
    assert!(control_http::retire_stale_endpoint(dead.path(), token));
    assert!(!control_http::endpoint_path(dead.path()).exists());

    // Something else holds the port: removed, and it never saw the token.
    let squatted = tempfile::tempdir().unwrap();
    let (impostor, seen) = start_impostor();
    let ep = chappa_ai_mcp::Endpoint {
        addr: impostor,
        nonce: "old".into(),
        pid: None,
    };
    std::fs::write(control_http::endpoint_path(squatted.path()), ep.to_json()).unwrap();
    assert!(control_http::retire_stale_endpoint(squatted.path(), token));
    assert!(!control_http::endpoint_path(squatted.path()).exists());
    assert!(seen.lock().unwrap().iter().all(|r| !r.contains(token)));

    // No file: nothing to do.
    assert!(!control_http::retire_stale_endpoint(dead.path(), token));
}

// ---- the address a profile binds ----------------------------------------------

#[test]
fn only_a_separate_profile_binds_an_os_chosen_port() {
    assert_eq!(control_http::bind_for(None), control_http::BIND);
    assert_eq!(control_http::BIND, "127.0.0.1:8324");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().as_os_str();
    let profile = app_lib::profile::Profile::from_value(Some(root), Path::new("/")).unwrap();
    assert_eq!(control_http::bind_for(Some(&profile)), "127.0.0.1:0");
    assert_eq!(
        control_http::bind_for(Some(&profile)),
        control_http::PROFILE_BIND
    );
}

#[test]
fn a_profile_publishes_its_os_chosen_port_and_a_second_copy_leaves_it() {
    let config = tempfile::tempdir().unwrap();
    let token = "t0ken-for-profile";
    let bind = control_http::PROFILE_BIND;
    let bound_server = control_http::bind_and_publish(config.path(), bind, token);
    let (server, identity) = bound_server.expect("a free loopback port binds");
    let bound = server.server_addr().to_ip().unwrap();
    assert!(bound.ip().is_loopback(), "{bound}");
    assert_ne!(bound.port(), 0);
    assert_ne!(bound.port(), 8324);
    assert_eq!(identity.addr, bound.to_string());
    let state = ControlState {
        identity: Some(identity.clone()),
        config_dir: config.path().to_owned(),
        ..ControlState::default()
    };
    let t = token.to_owned();
    std::thread::spawn(move || control_http::serve(server, state, t));

    // The endpoint file names the port, and the server there proves it is
    // this run: what a client checks before it sends the token.
    let file = control_http::endpoint_path(config.path());
    let ep = chappa_ai_mcp::identity::probe_endpoint(&file, token, Duration::from_secs(5))
        .expect("the published endpoint answers the identity check");
    assert_eq!(ep.addr, bound.to_string());
    assert_eq!(ep.nonce, identity.nonce);
    // `GET /` reports the address it really bound.
    let (status, table) = http(&ep.addr, "GET", "/", Some(token), "");
    assert_eq!(status, 200);
    assert_eq!(table["bind"], bound.to_string());

    // A second copy of the same profile binds nothing and keeps the file.
    let before = std::fs::read_to_string(&file).unwrap();
    assert!(control_http::bind_and_publish(config.path(), bind, token).is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
}

#[test]
fn a_profile_replaces_a_dead_runs_endpoint_file() {
    let config = tempfile::tempdir().unwrap();
    let token = "t0ken-for-profile";
    // A run that published and then went away: nothing listens there.
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let stale = chappa_ai_mcp::Endpoint {
        addr: dead.to_string(),
        nonce: "an-old-run".into(),
        pid: Some(1),
    };
    let file = control_http::endpoint_path(config.path());
    std::fs::write(&file, stale.to_json()).unwrap();
    let bind = control_http::PROFILE_BIND;
    let bound_server = control_http::bind_and_publish(config.path(), bind, token);
    let (_server, identity) = bound_server.expect("a dead run does not block the bind");
    let ep = chappa_ai_mcp::identity::read_endpoint_file(&file).unwrap();
    assert_eq!(ep.addr, identity.addr);
    assert_ne!(ep.nonce, "an-old-run");
}
