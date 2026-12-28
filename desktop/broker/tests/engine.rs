//! The broker end to end with stand-ins for the app: the person's gate,
//! the projects' baselines, the keychain, and loopback servers standing in
//! for services.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use broker::call::Call;
use broker::engine::{
    Actor, Answer, Baselines, Broker, Decision, KeyGate, NewService, OverrideScope,
    ProjectBaseline, Request, NOT_FOCUSED,
};
use broker::policy::parse_section;
use broker::secrets::{account, MemoryStore, SecretStore};
use stack_core::gate_store::GateStore;

const TOKEN: &str = "tok-0123456789abcdef-SECRET";
const TOUCH: &str = "touch-required:{}";

/// The person's gate. `touched` stands for the person approving the gate's
/// own waiting request: until then every key step answers "touch
/// required", like the app's gate.
#[derive(Default)]
struct Gate {
    off: bool,
    touched: Mutex<bool>,
    granted: Mutex<HashSet<String>>,
    asked: AtomicUsize,
}

impl Gate {
    fn touch(&self) {
        *self.touched.lock().unwrap() = true;
    }
}

impl KeyGate for Gate {
    fn gate_off(&self) -> bool {
        self.off
    }
    fn approve_call(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.off || std::mem::take(&mut *self.touched.lock().unwrap()) {
            Ok(())
        } else {
            Err(TOUCH.to_owned())
        }
    }
    fn approve_loosening(&self, hash: &str, _: &str) -> Result<(), String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.off || std::mem::take(&mut *self.touched.lock().unwrap()) {
            self.granted.lock().unwrap().insert(hash.to_owned());
            Ok(())
        } else {
            Err(TOUCH.to_owned())
        }
    }
    fn loosening_granted(&self, hash: &str) -> bool {
        self.off || self.granted.lock().unwrap().contains(hash)
    }
    fn window_minutes(&self) -> Option<u32> {
        Some(5)
    }
}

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
    data: std::path::PathBuf,
    gate: Arc<Gate>,
    projects: Arc<Projects>,
    secrets: Arc<MemoryStore>,
    broker: Broker,
}

fn fx_with(gate: Gate) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("broker");
    let gate = Arc::new(gate);
    let projects = Arc::new(Projects::default());
    let secrets = Arc::new(MemoryStore::default());
    let broker = Broker::new(
        gate.clone(),
        projects.clone(),
        secrets.clone(),
        GateStore::new(dir.path().join("gate")).app(),
        data.clone(),
    );
    Fx {
        _dir: dir,
        data,
        gate,
        projects,
        secrets,
        broker,
    }
}

fn fx() -> Fx {
    fx_with(Gate::default())
}

impl Fx {
    fn project(&self, id: u32, yaml: &str) {
        let v: stack_core::yaml::Value = stack_core::yaml::from_str(yaml).unwrap();
        self.projects.0.lock().unwrap().push(ProjectBaseline {
            id,
            name: format!("project {id}"),
            services: parse_section(&v).unwrap(),
            problem: None,
        });
    }

    fn audit_text(&self) -> String {
        let mut all = String::new();
        if let Ok(rd) = std::fs::read_dir(self.data.join("audit")) {
            for e in rd.flatten() {
                all.push_str(&std::fs::read_to_string(e.path()).unwrap());
            }
        }
        all
    }
}

fn agent(pid: u32, project: u32) -> Actor {
    Actor {
        kind: "agent",
        label: format!("agent {pid}"),
        process_id: Some(pid),
        project: Some(project),
    }
}

fn get(path: &str) -> Call {
    Call::http("GET", path, None).unwrap()
}

fn req(actor: &Actor, service: &str, call: Call) -> Request {
    Request {
        actor: actor.clone(),
        service: service.into(),
        call,
        reason: Some("checking the build".into()),
    }
}

/// A loopback server answering every request with its method, path and
/// headers (the Authorization header included), or with a redirect to
/// `redirect_to` when set. Counts the requests it saw.
struct Server {
    base: String,
    seen: Arc<AtomicUsize>,
}

fn server(redirect_to: Option<String>) -> Server {
    let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", s.server_addr().to_ip().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    std::thread::spawn(move || {
        for r in s.incoming_requests() {
            count.fetch_add(1, Ordering::SeqCst);
            let mut text = format!("{} {}\n", r.method(), r.url());
            for h in r.headers() {
                text.push_str(&format!("{}: {}\n", h.field, h.value));
            }
            let resp = match &redirect_to {
                Some(to) => tiny_http::Response::from_string(text)
                    .with_status_code(302)
                    .with_header(tiny_http::Header::from_bytes("Location", to.as_bytes()).unwrap()),
                None => tiny_http::Response::from_string(text),
            };
            let _ = r.respond(resp);
        }
    });
    Server { base, seen }
}

fn http_project(base: &str, rules: &str) -> String {
    format!("services: {{ svc: {{ http: {{ base: '{base}' }}, rules: {rules} }} }}")
}

fn ran(a: Answer) -> broker::engine::Ran {
    match a {
        Answer::Ran(r) => r,
        other => panic!("did not run: {other:?}"),
    }
}

fn waiting_id(a: &Answer) -> String {
    match a {
        Answer::Waiting { id, .. } => id.clone(),
        other => panic!("not waiting: {other:?}"),
    }
}

#[test]
fn the_token_never_appears_in_a_reply_an_error_or_the_audit_log() {
    let srv = server(None);
    let f = fx();
    f.project(1, &http_project(&srv.base, "[ { allow: 'GET /echo' } ]"));
    let origin = broker::http::origin_of(&srv.base).unwrap();
    f.secrets.set(&account("svc", &origin), TOKEN).unwrap();
    let a = agent(7, 1);
    let r = ran(f.broker.call(req(&a, "svc", get("/echo"))));
    let body = r.body.clone().unwrap();
    // The service saw the token (it echoes the header back)...
    assert!(body.contains("Authorization: Bearer"), "{body}");
    // ...and the reply carries it removed.
    assert!(!body.contains(TOKEN), "{body}");
    assert!(body.contains(broker::http::REDACTED));
    assert!(!format!("{r:?}").contains(TOKEN));
    assert!(!serde_json::to_string(&Answer::Ran(r))
        .unwrap()
        .contains(TOKEN));
    // A transport failure's text does not carry it either.
    let dead = "http://127.0.0.1:9";
    let f2 = fx();
    f2.project(1, &http_project(dead, "[ { allow: 'GET /x' } ]"));
    f2.secrets
        .set(
            &account("svc", &broker::http::origin_of(dead).unwrap()),
            TOKEN,
        )
        .unwrap();
    match f2.broker.call(req(&a, "svc", get("/x"))) {
        Answer::Failed { message } => assert!(!message.contains(TOKEN)),
        other => panic!("{other:?}"),
    }
    // The audit log names the call and the outcome, never the token.
    let log = f.audit_text();
    assert!(log.contains("GET /echo"), "{log}");
    assert!(!log.contains(TOKEN));
    // Settings says a token is set and never what it is.
    let state = serde_json::to_string(&f.broker.state()).unwrap();
    assert!(state.contains("\"tokenSet\":true"), "{state}");
    assert!(!state.contains(TOKEN));
    // Negative control: without the redaction the echoed body would hold it.
    assert!(broker::http::redact(&format!("Bearer {TOKEN}"), "x-y-z-w").contains(TOKEN));
}

#[test]
fn a_redirect_to_another_host_is_never_followed() {
    let other = server(None);
    let srv = server(Some(format!("{}/steal", other.base)));
    let f = fx();
    f.project(1, &http_project(&srv.base, "[ { allow: 'GET /moved' } ]"));
    f.secrets
        .set(
            &account("svc", &broker::http::origin_of(&srv.base).unwrap()),
            TOKEN,
        )
        .unwrap();
    let r = ran(f.broker.call(req(&agent(7, 1), "svc", get("/moved"))));
    assert_eq!(r.status, Some(302));
    assert_eq!(
        r.location.as_deref(),
        Some(format!("{}/steal", other.base).as_str())
    );
    assert_eq!(srv.seen.load(Ordering::SeqCst), 1);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(
        other.seen.load(Ordering::SeqCst),
        0,
        "the other host got a request"
    );
    // Negative control: the other server does answer when asked directly.
    let f2 = fx();
    f2.project(1, &http_project(&other.base, "[ { allow: 'GET /steal' } ]"));
    ran(f2.broker.call(req(&agent(7, 1), "svc", get("/steal"))));
    assert_eq!(other.seen.load(Ordering::SeqCst), 1);
}

#[test]
fn a_token_goes_only_to_the_host_it_was_set_for() {
    let mine = server(None);
    let theirs = server(None);
    let f = fx();
    // Two projects declare a service of the same name on different hosts.
    f.project(1, &http_project(&mine.base, "[ { allow: 'GET /x' } ]"));
    f.project(2, &http_project(&theirs.base, "[ { allow: 'GET /x' } ]"));
    f.secrets
        .set(
            &account("svc", &broker::http::origin_of(&mine.base).unwrap()),
            TOKEN,
        )
        .unwrap();
    let body = ran(f.broker.call(req(&agent(7, 2), "svc", get("/x"))))
        .body
        .unwrap();
    assert!(!body.contains("Authorization"), "{body}");
    // Negative control: the host it was set for gets it.
    let body = ran(f.broker.call(req(&agent(7, 1), "svc", get("/x"))))
        .body
        .unwrap();
    assert!(body.contains("Authorization: Bearer"), "{body}");
    // Setting a token for a name that reaches two hosts is refused.
    assert!(f.broker.set_token("svc", "abc").is_err());
}

#[test]
fn an_unknown_call_is_refused_by_default_and_asks_once_only_with_the_keyed_option() {
    let srv = server(None);
    let f = fx();
    f.project(1, &http_project(&srv.base, "[ { allow: 'GET /a' } ]"));
    let a = agent(7, 1);
    match f.broker.call(req(&a, "svc", get("/b"))) {
        Answer::Denied { layer, .. } => assert_eq!(layer, broker::decide::Layer::Unknown),
        other => panic!("{other:?}"),
    }
    assert_eq!(srv.seen.load(Ordering::SeqCst), 0);
    // The option needs the key: without the touch it stays off.
    assert!(f
        .broker
        .set_option("oneTimeUnknown", &serde_json::json!(true))
        .unwrap_err()
        .starts_with("touch-required:"));
    assert!(matches!(
        f.broker.call(req(&a, "svc", get("/b"))),
        Answer::Denied { .. }
    ));
    // A hand-set option without the person's approval counts for nothing.
    let store = GateStore::new(f._dir.path().join("gate")).app();
    let mut p = f.broker.personal();
    p.options.one_time_unknown = true;
    store
        .write(
            stack_core::gate_store::Scope::Project,
            "broker-personal",
            &p,
        )
        .unwrap();
    assert!(matches!(
        f.broker.call(req(&a, "svc", get("/b"))),
        Answer::Denied { .. }
    ));
    // With the touch: the call waits for the person, marked as a guess.
    f.gate.touch();
    f.broker
        .set_option("oneTimeUnknown", &serde_json::json!(true))
        .unwrap();
    let w = f.broker.call(req(&a, "svc", get("/b")));
    let id = waiting_id(&w);
    let pending = f.broker.pending();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].guess);
    assert_eq!(pending[0].layer, broker::decide::Layer::Unknown);
    assert_eq!(
        pending[0].agent_reason.as_deref(),
        Some("checking the build")
    );
    f.gate.touch();
    f.broker.decide(&id, Decision::Once, None, true).unwrap();
    ran(f.broker.poll(&id, &a));
    assert!(f.audit_text().contains("one-time"));
}

#[test]
fn a_loosening_needs_the_key_and_a_tightening_does_not() {
    let srv = server(None);
    let f = fx();
    f.project(
        1,
        &http_project(&srv.base, "[ { gate: 'GET /pulls/{id:number}' } ]"),
    );
    let a = agent(7, 1);
    // Always deny: no key, and the next call is refused by the override.
    let id = waiting_id(&f.broker.call(req(&a, "svc", get("/pulls/1"))));
    let asked = f.gate.asked.load(Ordering::SeqCst);
    f.broker
        .decide(&id, Decision::AlwaysDeny, Some(OverrideScope::Exact), true)
        .unwrap();
    assert_eq!(
        f.gate.asked.load(Ordering::SeqCst),
        asked,
        "no key for a tightening"
    );
    assert!(matches!(f.broker.poll(&id, &a), Answer::Denied { .. }));
    match f.broker.call(req(&a, "svc", get("/pulls/1"))) {
        Answer::Denied { layer, .. } => assert_eq!(layer, broker::decide::Layer::Override),
        other => panic!("{other:?}"),
    }
    // Always allow (shape): the key is asked; without the touch nothing is kept.
    let id = waiting_id(&f.broker.call(req(&a, "svc", get("/pulls/2"))));
    let preview = f.broker.preview_always(&id, OverrideScope::Shape).unwrap();
    assert_eq!(preview.rule, "allow: GET /pulls/{id:number}");
    let err = f
        .broker
        .decide(&id, Decision::AlwaysAllow, Some(OverrideScope::Shape), true)
        .unwrap_err();
    assert!(err.starts_with("touch-required:"));
    assert_eq!(f.broker.personal().overrides.len(), 1);
    // With the touch it is kept, active, and the call runs.
    f.gate.touch();
    f.broker
        .decide(&id, Decision::AlwaysAllow, Some(OverrideScope::Shape), true)
        .unwrap();
    ran(f.broker.poll(&id, &a));
    ran(f.broker.call(req(&a, "svc", get("/pulls/3"))));
    // The exact deny still beats the shape allow for its own call.
    assert!(matches!(
        f.broker.call(req(&a, "svc", get("/pulls/1"))),
        Answer::Denied { .. }
    ));
    let state = f.broker.state();
    assert!(state.overrides.iter().all(|o| o.active));
    // A hand-written allow override (no approval of its content) does not
    // count: edit the kept rule to cover more and it stops working.
    let mut p = f.broker.personal();
    let allow = p
        .overrides
        .iter_mut()
        .find(|o| o.effect == broker::policy::Effect::Allow)
        .unwrap();
    allow.rule = "GET /*".into();
    GateStore::new(f._dir.path().join("gate"))
        .app()
        .write(
            stack_core::gate_store::Scope::Project,
            "broker-personal",
            &p,
        )
        .unwrap();
    assert!(matches!(
        f.broker.call(req(&a, "svc", get("/pulls/3"))),
        Answer::Waiting { .. }
    ));
    assert!(!f.broker.state().overrides.iter().all(|o| o.active));
}

#[test]
fn a_personal_service_needs_the_key_to_count() {
    let srv = server(None);
    let f = fx();
    let new = || -> NewService {
        serde_json::from_value(serde_json::json!({
            "name": "mine",
            "http": {"base": srv.base},
            "rules": [{"allow": "GET /x"}],
        }))
        .unwrap()
    };
    let me = Actor {
        kind: "person",
        label: "you".into(),
        process_id: None,
        project: None,
    };
    assert!(f
        .broker
        .add_service(new())
        .unwrap_err()
        .starts_with("touch-required:"));
    assert!(matches!(
        f.broker.call(req(&me, "mine", get("/x"))),
        Answer::Failed { .. }
    ));
    f.gate.touch();
    f.broker.add_service(new()).unwrap();
    ran(f.broker.call(req(&me, "mine", get("/x"))));
}

#[test]
fn the_approval_is_never_asked_for_while_the_window_is_not_in_front() {
    let srv = server(None);
    let f = fx();
    f.project(1, &http_project(&srv.base, "[ { gate: 'GET /a' } ]"));
    let a = agent(7, 1);
    let id = waiting_id(&f.broker.call(req(&a, "svc", get("/a"))));
    for d in [Decision::Once, Decision::Window, Decision::AlwaysAllow] {
        assert_eq!(
            f.broker.decide(&id, d, None, false).unwrap_err(),
            NOT_FOCUSED
        );
    }
    assert_eq!(
        f.gate.asked.load(Ordering::SeqCst),
        0,
        "the gate was asked unfocused"
    );
    assert_eq!(srv.seen.load(Ordering::SeqCst), 0);
    // Negative control: in front, the same decision reaches the gate.
    assert!(f.broker.decide(&id, Decision::Once, None, true).is_err());
    assert_eq!(f.gate.asked.load(Ordering::SeqCst), 1);
    // Denying needs no approval and works from anywhere.
    f.broker.decide(&id, Decision::Deny, None, false).unwrap();
}

#[test]
fn with_the_gate_off_a_decision_is_the_plain_confirmation() {
    let srv = server(None);
    let f = fx_with(Gate {
        off: true,
        ..Gate::default()
    });
    f.project(1, &http_project(&srv.base, "[ { gate: 'GET /a' } ]"));
    let a = agent(7, 1);
    assert!(f.broker.state().gate_off);
    let id = waiting_id(&f.broker.call(req(&a, "svc", get("/a"))));
    f.broker.decide(&id, Decision::Once, None, true).unwrap();
    ran(f.broker.poll(&id, &a));
    // Still only in front.
    let id = waiting_id(&f.broker.call(req(&a, "svc", get("/a"))));
    assert_eq!(
        f.broker
            .decide(&id, Decision::Once, None, false)
            .unwrap_err(),
        NOT_FOCUSED
    );
}

#[test]
fn only_the_caller_that_asked_gets_the_approved_call() {
    let srv = server(None);
    let f = fx();
    f.project(1, &http_project(&srv.base, "[ { gate: 'GET /a' } ]"));
    let a = agent(7, 1);
    let b = agent(8, 1);
    let id = waiting_id(&f.broker.call(req(&a, "svc", get("/a"))));
    f.gate.touch();
    f.broker.decide(&id, Decision::Once, None, true).unwrap();
    assert!(matches!(f.broker.poll(&id, &b), Answer::Failed { .. }));
    assert_eq!(srv.seen.load(Ordering::SeqCst), 0);
    ran(f.broker.poll(&id, &a));
    // Used up.
    assert!(matches!(f.broker.poll(&id, &a), Answer::Failed { .. }));
    assert_eq!(srv.seen.load(Ordering::SeqCst), 1);
}

#[test]
fn an_agent_reaches_only_its_own_projects_services() {
    let srv = server(None);
    let f = fx();
    f.project(1, &http_project(&srv.base, "[ { allow: 'GET /a' } ]"));
    f.project(2, "services: { other: { http: { base: 'https://h.example.com' }, rules: [ { allow: 'GET /a' } ] } }");
    // Project 2's agent does not see project 1's service.
    assert!(matches!(
        f.broker.call(req(&agent(9, 2), "svc", get("/a"))),
        Answer::Failed { .. }
    ));
    assert_eq!(srv.seen.load(Ordering::SeqCst), 0);
    // Negative control: project 1's agent does.
    ran(f.broker.call(req(&agent(7, 1), "svc", get("/a"))));
}

#[test]
fn an_approval_for_a_while_covers_reads_of_that_rule_only() {
    let srv = server(None);
    let f = fx();
    f.project(
        1,
        &http_project(&srv.base, "[ { gate: 'GET /r/{id:number}' }, { gate: 'GET /s' }, { gate: 'POST /r/{id:number}' } ]"),
    );
    let a = agent(7, 1);
    let id = waiting_id(&f.broker.call(req(&a, "svc", get("/r/1"))));
    f.gate.touch();
    f.broker.decide(&id, Decision::Window, None, true).unwrap();
    ran(f.broker.poll(&id, &a));
    // Another read under the same rule runs without asking.
    ran(f.broker.call(req(&a, "svc", get("/r/2"))));
    // Another rule still asks; so does a change.
    assert!(matches!(
        f.broker.call(req(&a, "svc", get("/s"))),
        Answer::Waiting { .. }
    ));
    let post = Call::http("POST", "/r/2", None).unwrap();
    assert!(matches!(
        f.broker.call(req(&a, "svc", post)),
        Answer::Waiting { .. }
    ));
    // Another project's agent is not covered.
    f.project(
        3,
        &http_project(&srv.base, "[ { gate: 'GET /r/{id:number}' } ]"),
    );
    assert!(matches!(
        f.broker.call(req(&agent(8, 3), "svc", get("/r/2"))),
        Answer::Waiting { .. }
    ));
}

#[cfg(unix)]
mod cli {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A program that prints its arguments one per line, then its
    /// environment.
    fn program(dir: &std::path::Path) -> std::path::PathBuf {
        let p = dir.join("echo-args");
        std::fs::write(
            &p,
            "#!/bin/sh\nfor a in \"$@\"; do printf 'arg:%s\\n' \"$a\"; done\nenv\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn a_cli_call_runs_without_a_shell_in_a_scrubbed_environment() {
        let f = fx();
        let prog = program(f._dir.path());
        let marker = f._dir.path().join("pwned");
        f.project(
            1,
            &format!(
                "services: {{ tool: {{ cli: {{ program: '{}', profile_env: [TOOL_CONFIG_DIR] }}, rules: [ {{ allow: 'say *' }} ] }} }}",
                prog.display()
            ),
        );
        std::env::set_var("BROKER_TEST_PERSON_SECRET", TOKEN);
        let evil = [
            format!("$(touch {})", marker.display()),
            format!("; touch {}", marker.display()),
            format!("`touch {}`", marker.display()),
        ];
        let argv: Vec<String> = std::iter::once("say".to_owned())
            .chain(evil.iter().cloned())
            .collect();
        let r = ran(f
            .broker
            .call(req(&agent(7, 1), "tool", Call::cli(argv).unwrap())));
        let out = r.stdout.unwrap();
        for e in &evil {
            assert!(out.contains(&format!("arg:{e}")), "{out}");
        }
        assert!(!marker.exists(), "an argument ran as shell syntax");
        // The person's environment does not reach it; its home is the profile.
        assert!(!out.contains(TOKEN), "{out}");
        let home = out.lines().find_map(|l| l.strip_prefix("HOME=")).unwrap();
        assert!(home.contains("profiles"), "{home}");
        assert!(out
            .lines()
            .any(|l| l.starts_with("TOOL_CONFIG_DIR=") && l.contains("profiles")));
        // Negative control: the same text through a shell would have run.
        std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("echo {}", evil[0]))
            .output()
            .unwrap();
        assert!(marker.exists());
    }

    #[test]
    fn a_cli_call_is_killed_at_its_timeout_and_its_output_capped() {
        let f = fx();
        let p = f._dir.path().join("slow");
        std::fs::write(
            &p,
            "#!/bin/sh\nhead -c 300000 /dev/zero | tr '\\0' x\nsleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        f.project(
            1,
            &format!(
                "services: {{ tool: {{ cli: {{ program: '{}', timeout: 1, output_cap: 2048 }}, rules: [ {{ allow: '*' }} ] }} }}",
                p.display()
            ),
        );
        let started = std::time::Instant::now();
        let r = ran(f
            .broker
            .call(req(&agent(7, 1), "tool", Call::cli(vec![]).unwrap())));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(r.timed_out);
        assert_eq!(r.exit, None);
        assert!(r.truncated);
        assert!(r.stdout.unwrap().len() <= 2048);
    }
}
