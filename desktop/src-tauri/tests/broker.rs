//! The credential broker in the app: its approvals go through the
//! security-key gate (driven by the software authenticator), and the
//! control surface keeps an agent token to its own project.

use std::io::Read as _;
use std::sync::{Arc, Mutex};

use app_lib::broker_app::{AppGate, LOOSEN_TARGET};
use app_lib::caller::{AgentGrant, Caller};
use app_lib::control_http::{self, ControlState};
use app_lib::touch_gate::{TouchGate, LOCKED, TOUCH_REQUIRED};
use broker::call::Call;
use broker::engine::{
    Actor, Answer, Baselines, Broker, Decision, KeyGate, OverrideScope, ProjectBaseline, Request,
};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::ActionKind;
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::{json, Value};
use stack_core::gate_store::GateStore;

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

struct Fx {
    _dir: tempfile::TempDir,
    auth: Arc<SoftAuthenticator>,
    gate: Arc<TouchGate>,
    broker: Arc<Broker>,
    seen: Arc<Mutex<usize>>,
}

/// A loopback service that counts what reaches it.
fn service() -> (String, Arc<Mutex<usize>>) {
    let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", s.server_addr().to_ip().unwrap());
    let seen = Arc::new(Mutex::new(0));
    let count = seen.clone();
    std::thread::spawn(move || {
        for r in s.incoming_requests() {
            *count.lock().unwrap() += 1;
            let _ = r.respond(tiny_http::Response::from_string("{\"ok\":1}"));
        }
    });
    (base, seen)
}

fn fx_with(policy_unprotected: bool, set_up: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let auth = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let dyn_auth: Arc<dyn Authenticator> = auth.clone();
    let gate = Arc::new(
        TouchGate::new(
            Some(dyn_auth),
            test_roots(),
            GateStore::new(dir.path().join("gate")).app(),
        )
        .with_admin_policy(Box::new(move || policy_unprotected)),
    );
    if set_up {
        gate.setup("test key", Attachment::Any).unwrap();
    }
    let (base, seen) = service();
    let projects = Arc::new(Projects::default());
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&format!(
        "services: {{ svc: {{ http: {{ base: '{base}' }}, rules: [ {{ gate: 'GET /pulls/{{id:number}}' }}, {{ allow: 'GET /ok' }} ] }} }}"
    ))
    .unwrap();
    projects.0.lock().unwrap().push(ProjectBaseline {
        id: 1,
        name: "one".into(),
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
    Fx {
        _dir: dir,
        auth,
        gate,
        broker,
        seen,
    }
}

fn agent() -> Actor {
    Actor {
        kind: "agent",
        label: "agent 7".into(),
        process_id: Some(7),
        project: Some(1),
    }
}

fn ask(f: &Fx, path: &str) -> String {
    match f.broker.call(Request {
        actor: agent(),
        service: "svc".into(),
        call: Call::http("GET", path, None).unwrap(),
        reason: None,
    }) {
        Answer::Waiting { id, .. } => id,
        other => panic!("not waiting: {other:?}"),
    }
}

fn gate_request_id(err: &str) -> String {
    let json = err
        .strip_prefix(TOUCH_REQUIRED)
        .unwrap_or_else(|| panic!("not a touch request: {err}"));
    let v: Value = serde_json::from_str(json).unwrap();
    v["id"].as_str().unwrap().to_owned()
}

/// With the gate on, approving a waiting call needs the person's key: the
/// broker's answer is the gate's own request, nothing runs until the person
/// approves that, and the dialog opens only then.
#[test]
fn a_gated_broker_call_needs_the_key_while_the_gate_is_on() {
    let f = fx_with(false, true);
    let id = ask(&f, "/pulls/1");
    let calls = f.auth.calls();
    let err = f
        .broker
        .decide(&id, Decision::Once, None, true)
        .unwrap_err();
    let gate_id = gate_request_id(&err);
    assert_eq!(
        f.auth.calls(),
        calls,
        "no dialog before the person approves"
    );
    assert!(matches!(
        f.broker.poll(&id, &agent()),
        Answer::Waiting { .. }
    ));
    assert_eq!(*f.seen.lock().unwrap(), 0);
    f.gate.approve(&gate_id).unwrap();
    assert_eq!(f.auth.calls(), calls + 1);
    f.broker.decide(&id, Decision::Once, None, true).unwrap();
    assert!(matches!(f.broker.poll(&id, &agent()), Answer::Ran(_)));
    assert_eq!(*f.seen.lock().unwrap(), 1);
}

/// Only the administrator's machine-wide policy (or the person's own
/// signed "off") turns an approval into the window's plain confirmation:
/// a gate that is not set up refuses, never opens.
#[test]
fn a_plain_confirmation_approves_only_under_the_admin_policy() {
    // Under the administrator's policy: approved without any dialog.
    let f = fx_with(true, false);
    assert!(AppGate(Some(f.gate.clone())).gate_off());
    let id = ask(&f, "/pulls/1");
    f.broker.decide(&id, Decision::Once, None, true).unwrap();
    assert_eq!(f.auth.calls(), 0);
    assert!(matches!(f.broker.poll(&id, &agent()), Answer::Ran(_)));
    // Not set up and no policy: locked, never a plain confirmation.
    let f = fx_with(false, false);
    assert!(!AppGate(Some(f.gate.clone())).gate_off());
    let id = ask(&f, "/pulls/1");
    assert_eq!(
        f.broker
            .decide(&id, Decision::Once, None, true)
            .unwrap_err(),
        LOCKED
    );
    assert!(matches!(
        f.broker.poll(&id, &agent()),
        Answer::Waiting { .. }
    ));
    assert_eq!(*f.seen.lock().unwrap(), 0);
    // Set up and on: the key, not a confirmation (the negative control).
    let f = fx_with(false, true);
    let id = ask(&f, "/pulls/1");
    assert!(f
        .broker
        .decide(&id, Decision::Once, None, true)
        .unwrap_err()
        .starts_with(TOUCH_REQUIRED));
}

/// An "always allow" is a signed grant over exactly the override: it is
/// kept only after the key, and the same rule widened by hand counts for
/// nothing.
#[test]
fn an_always_allow_is_a_signed_grant_and_a_widened_one_counts_for_nothing() {
    let f = fx_with(false, true);
    let id = ask(&f, "/pulls/1");
    let err = f
        .broker
        .decide(&id, Decision::AlwaysAllow, Some(OverrideScope::Shape), true)
        .unwrap_err();
    f.gate.approve(&gate_request_id(&err)).unwrap();
    f.broker
        .decide(&id, Decision::AlwaysAllow, Some(OverrideScope::Shape), true)
        .unwrap();
    assert!(matches!(f.broker.poll(&id, &agent()), Answer::Ran(_)));
    // The next pull runs without asking.
    assert!(matches!(
        f.broker.call(Request {
            actor: agent(),
            service: "svc".into(),
            call: Call::http("GET", "/pulls/2", None).unwrap(),
            reason: None,
        }),
        Answer::Ran(_)
    ));
    // A grant for anything else is not there.
    assert!(!f
        .gate
        .granted(ActionKind::BrokerLoosen, LOOSEN_TARGET, "something-else"));
    // Widen the kept override by hand: it stops counting.
    let store = GateStore::new(f._dir.path().join("gate")).app();
    let mut p = f.broker.personal();
    p.overrides[0].rule = "GET /*".into();
    store
        .write(
            stack_core::gate_store::Scope::Project,
            "broker-personal",
            &p,
        )
        .unwrap();
    assert!(matches!(
        f.broker.call(Request {
            actor: agent(),
            service: "svc".into(),
            call: Call::http("GET", "/pulls/3", None).unwrap(),
            reason: None,
        }),
        Answer::Waiting { .. }
    ));
}

fn status_and_body(resp: control_http::Resp) -> (u16, Value) {
    let status = resp.status_code().0;
    let mut text = String::new();
    resp.into_reader().read_to_string(&mut text).unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn agent_caller(project: u32) -> Caller {
    Caller::Agent(AgentGrant {
        process_id: 7,
        project_id: Some(project),
        parent_process_id: None,
        tool: None,
        created_ms: 0,
        boundary: Default::default(),
    })
}

/// An agent token calls the broker for its own project: naming another one
/// is refused before anything is decided, and its own project's rules
/// apply when it names none. The person's token may name any project.
#[test]
fn an_agent_token_calls_the_broker_for_its_own_project_only() {
    let f = fx_with(false, true);
    let state = ControlState {
        broker: Some(f.broker.clone()),
        ..ControlState::default()
    };
    let body = json!({"service": "svc", "method": "GET", "path": "/ok", "project": 2}).to_string();
    let (status, v) = status_and_body(control_http::dispatch_caller(
        &state,
        &agent_caller(1),
        None,
        "POST",
        "/broker/call",
        &body,
    ));
    assert_eq!(status, 403, "{v}");
    assert_eq!(*f.seen.lock().unwrap(), 0);
    // An agent of project 2 does not reach project 1's service either.
    let own = json!({"service": "svc", "method": "GET", "path": "/ok"}).to_string();
    let (status, _) = status_and_body(control_http::dispatch_caller(
        &state,
        &agent_caller(2),
        None,
        "POST",
        "/broker/call",
        &own,
    ));
    assert_eq!(status, 400);
    assert_eq!(*f.seen.lock().unwrap(), 0);
    // Negative controls: its own project, and the person naming project 1.
    let (status, v) = status_and_body(control_http::dispatch_caller(
        &state,
        &agent_caller(1),
        None,
        "POST",
        "/broker/call",
        &own,
    ));
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["outcome"], "ran");
    let (status, _) = status_and_body(control_http::dispatch_caller(
        &state,
        &Caller::Person,
        None,
        "POST",
        "/broker/call",
        &body.replace("\"project\":2", "\"project\":1"),
    ));
    assert_eq!(status, 200);
    // A waiting call's answer is for its own caller only.
    let gated = json!({"service": "svc", "method": "GET", "path": "/pulls/4"}).to_string();
    let (status, v) = status_and_body(control_http::dispatch_caller(
        &state,
        &agent_caller(1),
        None,
        "POST",
        "/broker/call",
        &gated,
    ));
    assert_eq!(status, 202);
    let id = v["id"].as_str().unwrap().to_owned();
    let other = Caller::Agent(AgentGrant {
        process_id: 8,
        project_id: Some(1),
        parent_process_id: None,
        tool: None,
        created_ms: 0,
        boundary: Default::default(),
    });
    let (status, _) = status_and_body(control_http::dispatch_caller(
        &state,
        &other,
        None,
        "GET",
        &format!("/broker/calls/{id}"),
        "",
    ));
    assert_eq!(status, 400);
    let (status, v) = status_and_body(control_http::dispatch_caller(
        &state,
        &agent_caller(1),
        None,
        "GET",
        &format!("/broker/calls/{id}"),
        "",
    ));
    assert_eq!(status, 202, "{v}");
}
