//! The credential broker's window commands answer in the shapes the window
//! is written against: this test builds every answer from a real broker
//! (real gate, software authenticator) and compares it with the checked-in
//! `tests/fixtures/broker_ipc.json`, which the window's own tests read
//! (`desktop/ui/src/broker_ipc.test.ts`). A change on either side shows up
//! as a failure on that side.
//!
//! Values that differ per run (ids, times, countdowns) are replaced with
//! stable stand-ins of the same type. To write the file after an intended
//! change: `BROKER_IPC_FIXTURE_WRITE=1 cargo test --test broker_ipc`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use app_lib::broker_app::{audit_reply, decide_reply, AppGate};
use app_lib::touch_gate::{prompt_for, Answerers, TouchGate, PLATFORM, TOUCH_REQUIRED};
use broker::call::Call;
use broker::engine::{
    Actor, Answer, Baselines, Broker, Decision, OverrideScope, PersonalService, ProjectBaseline,
    Request,
};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::{json, Value};
use stack_core::gate_store::{GateStore, Scope};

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

const SHOP: &str = "
services:
  forge:
    pack: forge
    http: { base: 'https://forge.example.test/api/v3' }
    git: { host: forge.example.test }
    rules:
      - allow: GET /repos/{owner}/{repo}/pulls
      - gate: PUT /repos/{owner}/{repo}/pulls/{id:number}/merge
  boards:
    cli: { program: boards, login: [auth, login], profile_env: [BOARDS_CONFIG_DIR] }
    rules:
      - gate: item close {id:number}
        say: 'Close work item {id}'
";

const DOCS: &str = "
services:
  forge:
    pack: forge
    http: { base: 'https://forge.example.test/api/v3' }
    git: { host: forge.example.test }
";

fn agent() -> Actor {
    Actor {
        kind: "agent",
        label: "agent 7 (claude)".into(),
        process_id: Some(7),
        project: Some(1),
    }
}

fn waiting(b: &Broker, service: &str, call: Call, reason: Option<&str>) -> String {
    match b.call(Request {
        actor: agent(),
        service: service.into(),
        call,
        reason: reason.map(str::to_owned),
    }) {
        Answer::Waiting { id, .. } => id,
        other => panic!("not waiting: {other:?}"),
    }
}

/// Replace the per-run values: ids by `id-N` in order of first sight,
/// times by one fixed time, countdowns by fixed numbers.
fn stable(v: &mut Value, ids: &mut HashMap<String, String>) {
    match v {
        Value::Object(map) => {
            for (k, x) in map.iter_mut() {
                match (k.as_str(), &*x) {
                    ("id", Value::String(s)) => {
                        let n = ids.len() + 1;
                        let s = ids.entry(s.clone()).or_insert_with(|| format!("id-{n}"));
                        *x = Value::String(s.clone());
                    }
                    ("utc" | "createdUtc", Value::String(_)) => {
                        *x = json!("2026-01-02T03:04:05Z");
                    }
                    ("ageSecs", Value::Number(_)) => *x = json!(4),
                    ("expiresSecs", Value::Number(_)) => *x = json!(596),
                    ("target", Value::String(_)) | ("fromAsk", Value::String(_)) => {}
                    _ => stable(x, ids),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| stable(x, ids)),
        _ => {}
    }
}

/// A touch request's prompt is worded for this platform and the registered
/// key (a security key; its PIN for a security change): checked here, then
/// written as one placeholder so the fixture reads the same everywhere.
fn platform_prompt(mut req: Value, pin: bool) -> Value {
    let key = Answerers {
        security_key: true,
        platform: false,
    };
    assert_eq!(
        req["prompt"],
        json!(prompt_for(PLATFORM, key, pin)),
        "{req}"
    );
    req["prompt"] = json!("the platform's prompt");
    req
}

fn touch_request(err: &str) -> Value {
    serde_json::from_str(
        err.strip_prefix(TOUCH_REQUIRED)
            .unwrap_or_else(|| panic!("not a touch request: {err}")),
    )
    .unwrap()
}

fn answers() -> Value {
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
    let projects = Arc::new(Projects::default());
    let parse = |y: &str| {
        broker::policy::parse_section(
            &stack_core::yaml::from_str::<stack_core::yaml::Value>(y).unwrap(),
        )
    };
    {
        let mut p = projects.0.lock().unwrap();
        p.push(ProjectBaseline {
            id: 1,
            name: "shop".into(),
            services: parse(SHOP).unwrap(),
            problem: None,
        });
        p.push(ProjectBaseline {
            id: 2,
            name: "docs".into(),
            services: parse(DOCS).unwrap(),
            problem: None,
        });
        // A project whose section does not parse: one entry without a name.
        p.push(ProjectBaseline {
            id: 3,
            name: "broken".into(),
            services: Vec::new(),
            problem: Some(
                parse("services: { Bad: { http: { base: 'https://x.example.test' } } }")
                    .unwrap_err(),
            ),
        });
    }
    let broker = Broker::new(
        Arc::new(AppGate(Some(gate.clone()))),
        projects,
        Arc::new(broker::secrets::MemoryStore::default()),
        GateStore::new(dir.path().join("gate")).app(),
        dir.path().join("broker"),
    );
    broker.set_token("forge", "tok-fixture-0001").unwrap();

    // The person's own layer, written as stored: a service and an allow
    // override that were never approved with the key (both count for
    // nothing), and a deny override (which needs no key).
    let mut personal = broker.personal();
    personal.services.insert(
        "mine".into(),
        PersonalService {
            def: serde_json::from_value(json!({"http": {"base": "https://mine.example.test"}}))
                .unwrap(),
            created_utc: 0,
        },
    );
    personal.overrides.push(
        serde_json::from_value(json!({
            "id": "ov-allow", "service": "forge", "effect": "allow",
            "rule": "GET /repos/{owner}/{repo}", "scope": "shape", "createdUtc": 0,
            "say": "Read any repository"
        }))
        .unwrap(),
    );
    personal.overrides.push(
        serde_json::from_value(json!({
            "id": "ov-deny", "service": "forge", "effect": "deny",
            "rule": "DELETE /repos/{owner}/{repo}", "scope": "shape", "createdUtc": 0,
            "fromAsk": "agent 7 (claude) asked: Delete the repository shop/site"
        }))
        .unwrap(),
    );
    GateStore::new(dir.path().join("gate"))
        .app()
        .write(Scope::Project, "broker-personal", &personal)
        .unwrap();

    // Two waiting calls: a merge (HTTP, highlighted by the pack) and a CLI one.
    let merge = waiting(
        &broker,
        "forge",
        Call::http("PUT", "/repos/shop/site/pulls/12/merge", None).unwrap(),
        Some("The checks passed."),
    );
    let close = waiting(
        &broker,
        "boards",
        Call::cli(vec!["item".into(), "close".into(), "42".into()]).unwrap(),
        None,
    );
    let pending = serde_json::to_value(broker.pending()).unwrap();
    let preview_exact =
        serde_json::to_value(broker.preview_always(&merge, OverrideScope::Exact).unwrap()).unwrap();
    let preview_shape =
        serde_json::to_value(broker.preview_always(&merge, OverrideScope::Shape).unwrap()).unwrap();
    // Approving asks for the key: the command refuses with the gate's
    // request, as every gated command does.
    let once = decide_reply(&broker, &merge, Decision::Once, None, true).unwrap_err();
    let always = decide_reply(
        &broker,
        &merge,
        Decision::AlwaysAllow,
        Some(OverrideScope::Shape),
        true,
    )
    .unwrap_err();
    let unfocused = decide_reply(&broker, &merge, Decision::Once, None, false).unwrap_err();
    let state = serde_json::to_value(broker.state()).unwrap();
    // A denial needs no key, and lands in the audit log.
    let denied = decide_reply(&broker, &close, Decision::Deny, None, true).unwrap();
    // So does a call the locked layer refuses.
    assert!(matches!(
        broker.call(Request {
            actor: agent(),
            service: "boards".into(),
            call: Call::cli(vec!["auth".into(), "token".into()]).unwrap(),
            reason: None,
        }),
        Answer::Denied { .. }
    ));
    let audit = Value::Array(audit_reply(&broker, Some(10), None, None).unwrap());
    let bad_since = audit_reply(&broker, Some(10), Some("yesterday".into()), None).unwrap_err();

    let mut v = json!({
        "state": state,
        "pending": pending,
        "previewExact": preview_exact,
        "previewShape": preview_shape,
        "decideOnceRefusal": {
            "prefix": TOUCH_REQUIRED,
            "request": platform_prompt(touch_request(&once), false),
        },
        "decideAlwaysRefusal": {
            "prefix": TOUCH_REQUIRED,
            "request": platform_prompt(touch_request(&always), true),
        },
        "decideUnfocusedRefusal": unfocused,
        "decideDenied": denied,
        "audit": audit,
        "auditBadSince": bad_since,
    });
    stable(&mut v, &mut HashMap::new());
    v
}

fn fixture_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("broker_ipc.json")
}

#[test]
fn the_window_commands_answer_in_the_shapes_the_window_reads() {
    let v = answers();
    // Whatever the fixture says, these hold.
    assert!(v["state"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "" && s["problem"].is_string()));
    assert_eq!(v["state"]["options"]["waitMinutes"], 10);
    assert!(v["decideOnceRefusal"]["request"]["kind"] == "broker-call");
    assert!(v["decideAlwaysRefusal"]["request"]["kind"] == "broker-loosen");
    let text = v.to_string();
    assert!(
        !text.contains("tok-fixture-0001"),
        "a token in a window answer"
    );

    let path = fixture_path();
    let pretty = serde_json::to_string_pretty(&v).unwrap() + "\n";
    if std::env::var_os("BROKER_IPC_FIXTURE_WRITE").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, pretty).unwrap();
        return;
    }
    let on_disk: Value = serde_json::from_str(
        &std::fs::read_to_string(&path).expect("the fixture file is checked in"),
    )
    .unwrap();
    assert!(
        on_disk == v,
        "the window commands' answers changed; if on purpose, write the fixture again \
         (BROKER_IPC_FIXTURE_WRITE=1) and update the window to match.\nnow:\n{pretty}"
    );
}
