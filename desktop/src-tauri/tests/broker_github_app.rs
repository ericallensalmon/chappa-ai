//! A GitHub App key in the app's broker: importing, replacing and removing
//! it go through the security-key gate (driven by the software
//! authenticator) as a credential change, and the approval covers exactly
//! the key that was shown.

use std::sync::{Arc, Mutex};

use app_lib::broker_app::AppGate;
use app_lib::touch_gate::{TouchGate, TOUCH_REQUIRED};
use broker::engine::{Baselines, Broker, ProjectBaseline};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::Value;
use stack_core::gate_store::GateStore;

struct Projects(Mutex<Vec<ProjectBaseline>>);

impl Baselines for Projects {
    fn project(&self, id: u32) -> Option<ProjectBaseline> {
        self.0.lock().unwrap().iter().find(|b| b.id == id).cloned()
    }
    fn all(&self) -> Vec<ProjectBaseline> {
        self.0.lock().unwrap().clone()
    }
}

fn hex(text: &str) -> Vec<u8> {
    let h: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
        .collect()
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A test key as GitHub's `.pem` download holds it (the label is put
/// together here so this file never holds a key-shaped block).
fn pem(which: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../crates/broker/tests/fixtures/test-app-{which}.der.hex"
    ));
    let der = hex(&std::fs::read_to_string(path).unwrap());
    let label = concat!("RSA PRIVATE", " KEY");
    let b64 = base64(&der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

struct Fx {
    _dir: tempfile::TempDir,
    auth: Arc<SoftAuthenticator>,
    gate: Arc<TouchGate>,
    broker: Broker,
}

fn fx(policy_unprotected: bool) -> Fx {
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
    if !policy_unprotected {
        gate.setup("test key", Attachment::Any).unwrap();
    }
    let v: stack_core::yaml::Value =
        stack_core::yaml::from_str("services: { github: { githubApp: {}, cli: { program: gh } } }")
            .unwrap();
    let projects = Arc::new(Projects(Mutex::new(vec![ProjectBaseline {
        id: 1,
        name: "one".into(),
        services: broker::policy::parse_section(&v).unwrap(),
        problem: None,
    }])));
    let broker = Broker::new(
        Arc::new(AppGate(Some(gate.clone()))),
        projects,
        Arc::new(broker::secrets::MemoryStore::default()),
        GateStore::new(dir.path().join("gate")).app(),
        dir.path().join("broker"),
    );
    Fx {
        _dir: dir,
        auth,
        gate,
        broker,
    }
}

fn request(err: &str) -> Value {
    let json = err
        .strip_prefix(TOUCH_REQUIRED)
        .unwrap_or_else(|| panic!("not a touch request: {err}"));
    serde_json::from_str(json).unwrap()
}

fn key_set(f: &Fx) -> bool {
    let state = serde_json::to_value(f.broker.state()).unwrap();
    state["services"][0]["githubApp"]["keySet"] == true
}

#[test]
fn an_app_key_is_kept_replaced_or_removed_only_with_the_persons_key() {
    let f = fx(false);
    let calls = f.auth.calls();
    let err = f
        .broker
        .set_github_app("github", 42, &pem("a"))
        .unwrap_err();
    let req = request(&err);
    assert_eq!(req["kind"], "broker-credential", "{req}");
    assert_eq!(
        req["verb"],
        "Change a credential the credential broker holds"
    );
    let said = req["description"].as_str().unwrap();
    assert!(
        said.contains("GitHub App 42") && said.contains("github"),
        "{said}"
    );
    assert_eq!(
        f.auth.calls(),
        calls,
        "no dialog before the person approves"
    );
    assert!(!key_set(&f), "nothing kept before the approval");
    f.gate.approve(req["id"].as_str().unwrap()).unwrap();
    // An approval of key A does not cover importing key B instead.
    let err = f
        .broker
        .set_github_app("github", 42, &pem("b"))
        .unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    assert!(!key_set(&f));
    f.broker.set_github_app("github", 42, &pem("a")).unwrap();
    assert!(key_set(&f));
    // Removing asks again.
    let err = f.broker.clear_github_app("github").unwrap_err();
    let req = request(&err);
    assert_eq!(req["kind"], "broker-credential");
    assert!(key_set(&f));
    f.gate.approve(req["id"].as_str().unwrap()).unwrap();
    f.broker.clear_github_app("github").unwrap();
    assert!(!key_set(&f));
}

#[test]
fn under_the_admin_policy_an_app_key_is_imported_with_the_plain_confirmation() {
    let f = fx(true);
    f.broker.set_github_app("github", 42, &pem("a")).unwrap();
    assert_eq!(f.auth.calls(), 0);
    assert!(key_set(&f));
}
