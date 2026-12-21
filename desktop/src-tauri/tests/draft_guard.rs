//! Automated input never lands on the person's unsent line, and a typed
//! message reports whether its Enter was taken, over the real control
//! surface and real terminals (`cmd` on Windows, `sh` elsewhere).
//!
//! The person's keystrokes and pastes are made the way the app's window
//! makes them ([`Registry::person_key`] / [`Registry::person_paste`]).

use std::io::Write;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use app_lib::agent_tools::{AgentTool, AgentToolsState, Runtime, ToolType};
use app_lib::control_http::{self, ControlState};
use app_lib::coordination::Coordination;
use app_lib::delivery_hold::HoldKind;
use app_lib::person_draft::DRAFT_REASON;
use app_lib::projects::Projects;
use app_lib::registry::Registry;
use app_lib::settings::SettingsState;
use app_lib::timers::TimerService;
use project_model::projects::ProjectStore;
use serde_json::{json, Value};
use term_core::keys::{Key, KeyEvent, Mods};

const PERSON: &str = "the-persons-token-for-tests";

fn http(addr: &str, method: &str, path: &str, token: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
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

fn wait_for<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The platform's plain interactive shell.
fn shell() -> (String, Vec<String>) {
    if cfg!(windows) {
        ("cmd".into(), Vec::new())
    } else {
        ("sh".into(), Vec::new())
    }
}

/// An agent CLI stand-in that prints its token and stays interactive.
fn token_printer() -> (String, Vec<String>) {
    if cfg!(windows) {
        (
            "cmd".into(),
            vec!["/K".into(), "echo TOKEN=%CHAPPA_AI_CONTROL_TOKEN%".into()],
        )
    } else {
        (
            "sh".into(),
            vec![
                "-c".into(),
                "echo \"TOKEN=$CHAPPA_AI_CONTROL_TOKEN\"; exec sh".into(),
            ],
        )
    }
}

fn key(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

fn ch(c: char) -> KeyEvent {
    key(Key::Char(c), Mods::EMPTY)
}

struct World {
    _dir: tempfile::TempDir,
    config: PathBuf,
    addr: String,
    registry: Registry,
    project_id: u32,
    tools: AgentToolsState,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let mut store = ProjectStore::new(dir.path().join("projects.json"));
        let project_id = store.add(root, "app".into(), None).unwrap().id;
        let projects = Projects::with_store(store);
        let tools = AgentToolsState::with_path(dir.path().join("agent_tools.json"));
        let registry = Registry::default();
        let settings = SettingsState::default();
        std::fs::write(
            config.join("settings.json"),
            json!({"secretScanBeforeAgents": false}).to_string(),
        )
        .unwrap();
        settings.init(config.clone());
        let coordination = Coordination::in_memory().unwrap();
        let timers = TimerService::start(registry.clone(), settings.clone(), coordination.clone());
        timers.set_hold(std::sync::Arc::new(registry.clone()));
        registry.set_spawn_gate(std::sync::Arc::new(app_lib::spawn_gate::AppSpawnGate {
            projects: projects.clone(),
            settings: settings.clone(),
        }));
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
        let identity =
            std::sync::Arc::new(control_http::ServerIdentity::for_server(&server, PERSON).unwrap());
        control_http::publish_endpoint(&config, &identity).unwrap();
        let addr = identity.addr.clone();
        let state = ControlState {
            registry: registry.clone(),
            projects,
            settings,
            agent_tools: tools.clone(),
            coordination,
            timers,
            identity: Some(identity),
            ..ControlState::default()
        };
        std::thread::spawn(move || control_http::serve(server, state, PERSON.to_owned()));
        Self {
            _dir: dir,
            config,
            addr,
            registry,
            project_id,
            tools,
        }
    }

    fn call(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        http(&self.addr, method, path, token, &body)
    }

    fn screen(&self, id: u32) -> String {
        self.registry
            .handle(id)
            .map(|h| h.dump_text(0).join("\n"))
            .unwrap_or_default()
    }

    /// A terminal the person opens, once its program has printed something.
    fn terminal(&self) -> u32 {
        let (command, args) = shell();
        let (status, body) = self.call(
            "POST",
            "/processes",
            PERSON,
            json!({"command": command, "args": args}),
        );
        assert_eq!(status, 200, "{body}");
        let id = body["id"].as_u64().unwrap() as u32;
        self.booted(id);
        id
    }

    fn booted(&self, id: u32) {
        wait_for("the first output", Duration::from_secs(15), || {
            self.registry
                .handle(id)
                .filter(|h| h.io().has_output())
                .map(|_| ())
        });
        // Let the prompt settle, so later output is the answer to a write.
        std::thread::sleep(Duration::from_millis(300));
    }

    fn tool(&self, name: &str, program: String, args: Vec<String>) -> u32 {
        self.tools
            .upsert(AgentTool {
                id: 0,
                name: name.into(),
                tool_type: ToolType::Custom,
                program,
                args,
                model: None,
                runtime: Runtime::Host,
                env: Default::default(),
                enabled: true,
                max_busy: None,
                transport: Default::default(),
                resume_argv: Vec::new(),
                prompt_argv: Vec::new(),
                session_capture: Default::default(),
                hooks_opt_out: false,
                mcp_off: false,
                agent_args_allowed: Vec::new(),
                agent_args_any: false,
                instructions: String::new(),
                run_as: None,
            })
            .unwrap()
            .id
    }

    /// The person starts an agent from `tool`; answers its row once its
    /// screen shows `shows`.
    fn agent(&self, tool: u32, shows: &str) -> u32 {
        let (status, body) = self.call(
            "POST",
            "/agents",
            PERSON,
            json!({"agent_tool_id": tool, "project_id": self.project_id, "force": true}),
        );
        assert_eq!(status, 200, "{body}");
        let id = body["process_id"].as_u64().unwrap() as u32;
        wait_for(shows, Duration::from_secs(15), || {
            self.screen(id).contains(shows).then_some(())
        });
        std::thread::sleep(Duration::from_millis(300));
        id
    }

    /// An agent that prints its token: its row and the token.
    fn token_agent(&self) -> (u32, String) {
        let (program, args) = token_printer();
        let tool = self.tool("worker", program, args);
        let id = self.agent(tool, "TOKEN=");
        let token = wait_for("the token", Duration::from_secs(15), || {
            self.screen(id).lines().find_map(|row| {
                let at = row.find("TOKEN=")?;
                let token: String = row[at + 6..]
                    .chars()
                    .take_while(char::is_ascii_hexdigit)
                    .collect();
                (token.len() == 64).then_some(token)
            })
        });
        (id, token)
    }

    fn input(&self, id: u32, token: &str, text: &str) -> Value {
        let (status, body) = self.call(
            "POST",
            &format!("/processes/{id}/input"),
            token,
            json!({"text": text, "submit": true}),
        );
        assert_eq!(status, 200, "{body}");
        body
    }

    fn typed(&self, id: u32, text: &str) -> usize {
        self.registry
            .input_journal(id)
            .unwrap_or_default()
            .iter()
            .filter(|r| r.text == text)
            .count()
    }

    fn retries(&self, id: u32) -> usize {
        self.registry
            .input_journal(id)
            .unwrap_or_default()
            .iter()
            .filter(|r| r.via.as_deref() == Some(app_lib::submission::RETRY_VIA))
            .count()
    }

    fn person_types(&self, id: u32, text: &str) {
        for c in text.chars() {
            self.registry.person_key(id, ch(c)).unwrap();
        }
    }

    /// `text` was typed exactly once, and stays that way for a moment.
    fn typed_once(&self, id: u32, text: &str) {
        wait_for(text, Duration::from_secs(20), || {
            (self.typed(id, text) > 0).then_some(())
        });
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(self.typed(id, text), 1, "{text} typed once");
    }
}

/// The person has half a line typed: a timer aimed at the pane waits on the
/// row (it never times out into a write), nothing reaches the pty, and once
/// the person clears the line it is typed exactly once.
#[test]
fn a_timer_waits_on_the_persons_unsent_line_and_nothing_reaches_the_pty() {
    let w = World::new();
    let id = w.terminal();
    w.person_types(id, "half a li");
    let (status, body) = w.call(
        "POST",
        "/timers",
        PERSON,
        json!({"delay_ms": 0, "body": "echo from-timer", "delivery_process_id": id}),
    );
    assert_eq!(status, 200, "{body}");
    let held = wait_for("the held firing", Duration::from_secs(15), || {
        w.registry.held_list(Some(id)).into_iter().next()
    });
    assert_eq!(held.kind, HoldKind::Draft);
    assert_eq!(held.reason, DRAFT_REASON);
    assert_eq!(held.first_line, "echo from-timer");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(w.typed(id, "echo from-timer"), 0, "nothing was typed");
    assert_eq!(w.registry.held_list(Some(id)).len(), 1, "still held");
    w.registry
        .person_key(id, key(Key::Char('u'), Mods::CTRL))
        .unwrap();
    w.typed_once(id, "echo from-timer");
    assert!(w.registry.held_list(Some(id)).is_empty());
    w.registry.close(id);
}

/// Each key that sends or clears the line lets what waited on it go, once.
#[test]
fn each_key_that_sends_or_clears_the_line_releases_what_waited_once() {
    let w = World::new();
    let id = w.terminal();
    for (n, done) in [
        key(Key::Enter, Mods::EMPTY),
        key(Key::Escape, Mods::EMPTY),
        key(Key::Char('c'), Mods::CTRL),
        key(Key::Char('u'), Mods::CTRL),
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!("echo released-{n}");
        w.person_types(id, "x");
        let reply = w.input(id, PERSON, &text);
        assert_eq!(reply["held"], true, "{reply}");
        assert_eq!(reply["written"], false, "{reply}");
        assert_eq!(reply["submitted"], false, "{reply}");
        assert_eq!(reply["reason"], DRAFT_REASON, "{reply}");
        // Moving around the line keeps it unsent.
        w.registry
            .person_key(id, key(Key::Left, Mods::EMPTY))
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(w.typed(id, &text), 0);
        w.registry.person_key(id, done).unwrap();
        w.typed_once(id, &text);
    }
    w.registry.close(id);
}

/// A paste is unsent text too.
#[test]
fn a_paste_is_unsent_text_on_the_line() {
    let w = World::new();
    let id = w.terminal();
    w.registry.person_paste(id, "pasted, not sent").unwrap();
    let reply = w.input(id, PERSON, "echo after-paste");
    assert_eq!(reply["held"], true, "{reply}");
    assert_eq!(w.typed(id, "echo after-paste"), 0);
    w.registry
        .person_key(id, key(Key::Char('u'), Mods::CTRL))
        .unwrap();
    w.typed_once(id, "echo after-paste");
    w.registry.close(id);
}

/// Raw bytes from an agent wait on the person's line like its text; the
/// person's own raw bytes are exact keys and go at once.
#[test]
fn an_agents_raw_bytes_wait_on_the_persons_line_and_the_persons_go_at_once() {
    let w = World::new();
    let (agent, token) = w.token_agent();
    let (command, args) = shell();
    let (status, body) = w.call(
        "POST",
        "/processes",
        &token,
        json!({"command": command, "args": args}),
    );
    assert_eq!(status, 200, "{body}");
    let child = body["id"].as_u64().unwrap() as u32;
    w.booted(child);
    w.person_types(child, "mine");
    let (status, reply) = w.call(
        "POST",
        &format!("/processes/{child}/bytes"),
        &token,
        json!({"bytes": b"from-agent".to_vec()}),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["held"], true, "{reply}");
    assert_eq!(reply["reason"], DRAFT_REASON, "{reply}");
    let (status, reply) = w.call(
        "POST",
        &format!("/processes/{child}/bytes"),
        PERSON,
        json!({"bytes": b"from-person".to_vec()}),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["written"], true, "{reply}");
    assert_eq!(w.typed(child, "from-person"), 1);
    assert_eq!(w.typed(child, "from-agent"), 0, "the agent's waits");
    w.registry
        .person_key(child, key(Key::Char('u'), Mods::CTRL))
        .unwrap();
    w.typed_once(child, "from-agent");
    w.registry.close(child);
    w.registry.close(agent);
}

/// The person releases one held message (typed now, after their text) and
/// drops another (never typed, even once the line is clean).
#[test]
fn the_person_releases_or_drops_what_waits_on_their_line() {
    let w = World::new();
    let id = w.terminal();
    w.person_types(id, "q");
    let first = w.input(id, PERSON, "echo let-go");
    let second = w.input(id, PERSON, "echo thrown-away");
    let (first, second) = (
        first["held_id"].as_u64().expect("an id"),
        second["held_id"].as_u64().expect("an id"),
    );
    let released = w.registry.release_held_one(first).expect("held");
    assert_eq!(released.first_line, "echo let-go");
    assert_eq!(w.typed(id, "echo let-go"), 1, "the person let it go");
    assert!(w.registry.discard_held(second).is_some());
    w.registry
        .person_key(id, key(Key::Char('u'), Mods::CTRL))
        .unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(w.typed(id, "echo thrown-away"), 0, "a dropped one is gone");
    assert!(w.registry.held_list(Some(id)).is_empty());
    w.registry.close(id);
}

/// A Claude session reports each prompt it accepts from its
/// `UserPromptSubmit` hook (the app's hook command, run here as Claude would
/// run it after the typed line): the receipt then says `submitted: true` by
/// the hook. A session that reports but sends no report for this message
/// gets one more Enter and says `unconfirmed`. Only the row itself reports.
#[test]
fn a_claude_session_confirms_a_typed_message_through_its_prompt_hook() {
    use chappa_ai_mcp::session_hook::{run, HookOutcome};
    let w = World::new();
    let (id, token) = w.token_agent();
    let config = w.config.clone();
    let hook = move || {
        let client = chappa_ai_mcp::Client::from_endpoint_file(
            control_http::endpoint_path(&config),
            chappa_ai_mcp::TokenSource::Literal(token.clone()),
        );
        let payload = r#"{"session_id":"s-1","hook_event_name":"UserPromptSubmit","prompt":"x"}"#;
        run(Some(u64::from(id)), &client, &mut payload.as_bytes())
    };
    // The first accepted prompt (the one on its command line, say).
    assert_eq!(hook(), HookOutcome::PromptReported);
    // The app takes the report at once and records it right after.
    let registry = w.registry.clone();
    wait_for("the hook's first report", Duration::from_secs(5), || {
        registry.submit_hooked(id).then_some(())
    });
    let registry = w.registry.clone();
    let claude = std::thread::spawn(move || {
        wait_for("the typed line on screen", Duration::from_secs(15), || {
            registry
                .handle(id)
                .is_some_and(|h| h.dump_text(0).join("\n").contains("hello-hook"))
                .then_some(())
        });
        hook()
    });
    let reply = w.input(id, PERSON, "echo hello-hook");
    assert_eq!(claude.join().unwrap(), HookOutcome::PromptReported);
    assert_eq!(reply["submitted"], true, "{reply}");
    assert_eq!(reply["submit_confirmed_by"], "hook", "{reply}");
    assert_eq!(reply["submit_retried"], false, "{reply}");
    assert_eq!(w.retries(id), 0);
    // No report for this one: output alone does not confirm a session that
    // reports, so it is retried once and stays unconfirmed.
    let reply = w.input(id, PERSON, "echo no-report");
    assert_eq!(reply["submitted"], "unconfirmed", "{reply}");
    assert_eq!(reply["submit_retried"], true, "{reply}");
    assert_eq!(w.retries(id), 1, "exactly one more Enter");
    // Another row cannot report for this one.
    let (other, other_token) = w.token_agent();
    let (status, _) = w.call(
        "POST",
        &format!("/processes/{id}/prompt_submitted"),
        &other_token,
        json!({}),
    );
    assert_eq!(status, 403);
    let (status, _) = w.call(
        "POST",
        &format!("/processes/{id}/hook_report"),
        &other_token,
        json!({"event": "prompt_submitted"}),
    );
    assert_eq!(status, 403);
    w.registry.close(other);
    w.registry.close(id);
}

/// An agent program that took the text but shows no sign of its Enter
/// gets exactly one more; never while a question is on its screen, and
/// never once the person typed into it after the write.
#[cfg(unix)]
#[test]
fn a_swallowed_enter_is_retried_once_but_never_onto_a_question_or_the_persons_typing() {
    let w = World::new();
    let silent = w.tool(
        "silent",
        "sh".into(),
        vec!["-c".into(), "stty -echo; echo READY; exec sleep 600".into()],
    );
    let asks = w.tool(
        "asks",
        "sh".into(),
        vec![
            "-c".into(),
            "stty -echo; printf 'Run this command?\\n  1. Yes\\n  2. No\\n'; exec sleep 600".into(),
        ],
    );

    let id = w.agent(silent, "READY");
    let reply = w.input(id, PERSON, "go on");
    assert_eq!(reply["submitted"], "unconfirmed", "{reply}");
    assert_eq!(reply["submit_retried"], true, "{reply}");
    assert_eq!(w.retries(id), 1, "one bare Enter, never more");

    let asked = w.agent(asks, "2. No");
    assert!(w.registry.confirmation_on_screen(asked).is_some());
    let reply = w.input(asked, PERSON, "go on");
    assert_eq!(reply["submit_retried"], false, "{reply}");
    assert_eq!(reply["submitted"], "unconfirmed", "{reply}");
    assert_eq!(w.retries(asked), 0, "no Enter onto a question");

    let typing = w.agent(silent, "READY");
    let registry = w.registry.clone();
    let person = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        registry.person_key(typing, ch('z')).unwrap();
    });
    let reply = w.input(typing, PERSON, "go on");
    person.join().unwrap();
    assert_eq!(reply["submit_retried"], false, "{reply}");
    assert_eq!(w.retries(typing), 0, "no Enter after the person typed");
    for row in [id, asked, typing] {
        w.registry.close(row);
    }
}
