//! The credential broker end to end, as an agent and the person meet it: an
//! agent's call through the control surface, the waiting list the window
//! reads, the person's decision through the window's command (with the
//! security key, driven by the software authenticator), the agent fetching
//! its answer, and the audit log. The service is a loopback HTTP server and,
//! on Unix, a script standing in for a CLI. The token reaches the service
//! and nothing else.

use std::io::Read as _;
use std::sync::{Arc, Mutex};

use app_lib::broker_app::{audit_reply, decide_reply, AppGate};
use app_lib::caller::{AgentGrant, Caller};
use app_lib::control_http::{self, ControlState};
use app_lib::touch_gate::{TouchGate, TOUCH_REQUIRED};
use broker::engine::{Baselines, Broker, Decision, OverrideScope, ProjectBaseline};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::{json, Value};
use stack_core::gate_store::GateStore;

/// The token the person set. It must reach the service and appear nowhere
/// else.
const TOKEN: &str = "tok-e2e-7f3a9c41d2";

#[derive(Default)]
struct Projects(Mutex<Vec<ProjectBaseline>>);

impl Baselines for Projects {
    fn project(&self, id: u32) -> Option<ProjectBaseline> {
        self.0.lock().unwrap().iter().find(|b| b.id == id).cloned()
    }
    fn all(&self) -> Vec<ProjectBaseline> {
        self.0.lock().unwrap().clone()
    }
}

/// What the loopback service saw: method, path, Authorization header.
type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

/// A loopback service that records each request and echoes the
/// Authorization header it got (a careless service could).
fn service() -> (String, Seen) {
    let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", s.server_addr().to_ip().unwrap());
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for r in s.incoming_requests() {
            let auth = r
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .map(|h| h.value.as_str().to_owned())
                .unwrap_or_default();
            log.lock()
                .unwrap()
                .push((r.method().to_string(), r.url().to_owned(), auth.clone()));
            let body = json!({"ok": true, "youSent": auth}).to_string();
            let _ = r.respond(tiny_http::Response::from_string(body));
        }
    });
    (base, seen)
}

struct Fx {
    dir: tempfile::TempDir,
    gate: Arc<TouchGate>,
    broker: Arc<Broker>,
    state: ControlState,
    seen: Seen,
    /// Every text the agent, the window or the log got, for the token scan.
    outputs: Mutex<Vec<String>>,
}

#[cfg(unix)]
fn fake_cli(dir: &std::path::Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake-cli");
    std::fs::write(&path, "#!/bin/sh\necho \"ran: $*\"\nenv | sort\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let auth = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let dyn_auth: Arc<dyn Authenticator> = auth.clone();
    let gate = Arc::new(
        TouchGate::new(
            Some(dyn_auth),
            test_roots(),
            GateStore::new(dir.path().join("gate")).app(),
        )
        .with_admin_policy(Box::new(|| false)),
    );
    gate.setup("test key", Attachment::Any).unwrap();
    let (base, seen) = service();
    // The CLI half (a shell script) only where a script runs as a program.
    #[cfg(unix)]
    let (cli, cli_rule) = (
        format!("cli: {{ program: '{}' }},", fake_cli(dir.path())),
        ", { gate: 'issue close {id:number}', say: 'Close issue #{id}' }",
    );
    #[cfg(not(unix))]
    let (cli, cli_rule) = (String::new(), "");
    let yml = format!(
        "services: {{ svc: {{ http: {{ base: '{base}' }}, {cli} rules: [ \
           {{ gate: 'GET /pulls/{{id:number}}', say: 'Read pull request #{{id}}' }}, \
           {{ gate: 'PUT /pulls/{{id:number}}/merge', say: 'Merge pull request #{{id}}' }}{cli_rule} ] }} }}"
    );
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yml).unwrap();
    let projects = Arc::new(Projects::default());
    projects.0.lock().unwrap().push(ProjectBaseline {
        id: 1,
        name: "shop".into(),
        services: broker::policy::parse_section(&v).unwrap(),
        problem: None,
    });
    let broker = Arc::new(Broker::new(
        Arc::new(AppGate(Some(gate.clone()))),
        projects,
        Arc::new(broker::secrets::MemoryStore::default()),
        GateStore::new(dir.path().join("gate")).app(),
        dir.path().join("broker"),
    ));
    broker.set_token("svc", TOKEN).unwrap();
    let state = ControlState {
        broker: Some(broker.clone()),
        ..ControlState::default()
    };
    Fx {
        dir,
        gate,
        broker,
        state,
        seen,
        outputs: Mutex::new(Vec::new()),
    }
}

fn agent() -> Caller {
    Caller::Agent(AgentGrant {
        process_id: 7,
        project_id: Some(1),
        parent_process_id: None,
        tool: None,
        created_ms: 0,
        boundary: Default::default(),
    })
}

impl Fx {
    fn keep(&self, text: String) -> String {
        self.outputs.lock().unwrap().push(text.clone());
        text
    }

    /// One request from the agent's token, as the control server hands it on.
    fn agent_request(&self, method: &str, url: &str, body: &Value) -> (u16, Value) {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let resp = control_http::dispatch_caller(&self.state, &agent(), None, method, url, &body);
        let status = resp.status_code().0;
        let mut text = String::new();
        resp.into_reader().read_to_string(&mut text).unwrap();
        let text = self.keep(text);
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn call(&self, body: Value) -> (u16, Value) {
        self.agent_request("POST", "/broker/call", &body)
    }

    fn fetch(&self, id: &str) -> (u16, Value) {
        self.agent_request(
            "GET",
            &format!("/broker/calls/{id}?wait_ms=2000"),
            &Value::Null,
        )
    }

    /// The waiting list as the window reads it (`broker_pending`).
    fn pending(&self) -> Vec<Value> {
        let v = serde_json::to_value(self.broker.pending()).unwrap();
        self.keep(v.to_string());
        v.as_array().unwrap().clone()
    }

    /// The person decides in the focused window: the first answer for an
    /// approval is the gate's own request, which the person approves with
    /// the key, and the same decision then goes through.
    fn decide_with_key(&self, id: &str, d: Decision, scope: Option<OverrideScope>) {
        let err = decide_reply(&self.broker, id, d, scope, true).unwrap_err();
        let req: Value = serde_json::from_str(
            err.strip_prefix(TOUCH_REQUIRED)
                .unwrap_or_else(|| panic!("not a touch request: {err}")),
        )
        .unwrap();
        self.keep(err.clone());
        self.gate.approve(req["id"].as_str().unwrap()).unwrap();
        assert_eq!(
            decide_reply(&self.broker, id, d, scope, true).unwrap(),
            json!({"ok": true})
        );
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

/// An agent's call that a rule gates waits in the window's list; the
/// person approves it once (with the key), denies another, and keeps an
/// "always allow" for a shape, after which the next call of that shape runs
/// without asking. Each step is in the audit log, and the token reaches the
/// service but never the agent, the window or the log.
#[test]
fn an_agent_call_waits_for_the_person_and_the_token_stays_with_the_broker() {
    let f = fx();

    // A gated read: waiting, on the window's list, nothing sent yet.
    let (status, v) = f.call(json!({"service": "svc", "method": "GET", "path": "/pulls/1", "reason": "checking the build"}));
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["outcome"], "waiting");
    let id = v["id"].as_str().unwrap().to_owned();
    let list = f.pending();
    assert_eq!(list.len(), 1);
    let ask = &list[0];
    assert_eq!(ask["id"], id.as_str());
    assert_eq!(ask["say"], "Read pull request #1");
    assert_eq!(ask["exact"], json!({"method": "GET", "path": "/pulls/1"}));
    assert_eq!(ask["actor"]["kind"], "agent");
    assert_eq!(ask["actor"]["project"], "shop");
    assert_eq!(ask["agentReason"], "checking the build");
    assert_eq!(f.requests(), 0);
    // Still waiting for the agent until the person decides.
    let (status, _) = f.agent_request("GET", &format!("/broker/calls/{id}"), &Value::Null);
    assert_eq!(status, 202);

    // Approve once: the agent's answer carries the service's reply.
    f.decide_with_key(&id, Decision::Once, None);
    let (status, v) = f.fetch(&id);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["outcome"], "ran");
    assert_eq!(v["status"], 200);
    assert_eq!(f.requests(), 1);
    // The service got the token; the echo of it came back removed.
    assert_eq!(f.seen.lock().unwrap()[0].2, format!("Bearer {TOKEN}"));
    assert!(
        v["body"].as_str().unwrap().contains(broker::http::REDACTED),
        "{v}"
    );
    assert!(f.pending().is_empty());

    // Deny: refused for the agent, nothing sent.
    let (_, v) = f.call(json!({"service": "svc", "method": "PUT", "path": "/pulls/2/merge"}));
    let id = v["id"].as_str().unwrap().to_owned();
    assert_eq!(
        decide_reply(&f.broker, &id, Decision::Deny, None, true).unwrap(),
        json!({"ok": true})
    );
    let (status, v) = f.fetch(&id);
    assert_eq!(status, 403, "{v}");
    assert_eq!(v["outcome"], "denied");
    assert_eq!(f.requests(), 1);

    // Always allow, for the shape: this one runs, and so does the next
    // merge, without asking.
    let (_, v) = f.call(json!({"service": "svc", "method": "PUT", "path": "/pulls/3/merge"}));
    let id = v["id"].as_str().unwrap().to_owned();
    f.decide_with_key(&id, Decision::AlwaysAllow, Some(OverrideScope::Shape));
    let (status, v) = f.fetch(&id);
    assert_eq!(status, 200, "{v}");
    let (status, v) = f.call(json!({"service": "svc", "method": "PUT", "path": "/pulls/4/merge"}));
    assert_eq!(status, 200, "ran without asking: {v}");
    assert_eq!(v["layer"], "override");
    assert!(f.pending().is_empty());
    assert_eq!(f.requests(), 3);
    // Negative control: the override covers merges only; a read still asks.
    let (status, _) = f.call(json!({"service": "svc", "method": "GET", "path": "/pulls/5"}));
    assert_eq!(status, 202);
    let state = serde_json::to_value(f.broker.state()).unwrap();
    f.keep(state.to_string());
    assert_eq!(state["overrides"][0]["effect"], "allow");
    assert_eq!(state["overrides"][0]["active"], true);
    assert_eq!(state["services"][0]["http"]["tokenSet"], true);

    // A CLI call through the same approval.
    #[cfg(unix)]
    {
        let (status, v) = f.call(json!({"service": "svc", "argv": ["issue", "close", "6"]}));
        assert_eq!(status, 202, "{v}");
        let id = v["id"].as_str().unwrap().to_owned();
        f.decide_with_key(&id, Decision::Once, None);
        let (status, v) = f.fetch(&id);
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["exit"], 0);
        assert!(
            v["stdout"]
                .as_str()
                .unwrap()
                .starts_with("ran: issue close 6"),
            "{v}"
        );
    }

    // The audit log, as the window reads it.
    let rows = audit_reply(&f.broker, Some(50), None, None).unwrap();
    f.keep(Value::Array(rows.clone()).to_string());
    let seen: Vec<(String, String, String)> = rows
        .iter()
        .map(|r| {
            (
                r["call"].as_str().unwrap().to_owned(),
                r["layer"].as_str().unwrap().to_owned(),
                r["outcome"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    for (call, layer, outcome) in [
        ("GET /pulls/1", "baseline", "approved"),
        ("PUT /pulls/2/merge", "baseline", "denied"),
        ("PUT /pulls/3/merge", "override", "approved"),
        ("PUT /pulls/4/merge", "override", "allowed"),
    ] {
        assert!(
            seen.iter()
                .any(|(c, l, o)| c.contains(call) && l == layer && o == outcome),
            "no audit row for {call} {layer} {outcome}: {seen:?}"
        );
    }
    for r in &rows {
        let utc = r["utc"].as_str().unwrap();
        assert!(broker::audit::parse_rfc3339(utc).is_some(), "{utc}");
    }

    // The token: nowhere in what the agent, the window or the log got.
    for text in f.outputs.lock().unwrap().iter() {
        assert!(!text.contains(TOKEN), "the token leaked: {text}");
    }
    let mut files = 0;
    for e in std::fs::read_dir(f.dir.path().join("broker").join("audit")).unwrap() {
        let text = std::fs::read_to_string(e.unwrap().path()).unwrap();
        assert!(!text.contains(TOKEN));
        files += 1;
    }
    assert!(files > 0);
    // Negative control for the scan: the service itself did get it.
    assert!(f
        .seen
        .lock()
        .unwrap()
        .iter()
        .all(|(_, _, a)| a.contains(TOKEN)));
}
