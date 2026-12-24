//! The setting that lets a credential broker service send its token over
//! plain http to a server on the person's own network, with the real
//! security-key gate (software authenticator): off by default, one exact
//! host and port per service, only with the person's key, never a public
//! address, and taken back without the key.

use std::net::IpAddr;
use std::sync::Arc;

use app_lib::broker_network::{allow, allowed_in, remove, stored, RECORD};
use app_lib::sources::links::HostResolver;
use app_lib::touch_gate::{Action, Requester, TouchGate, TOUCH_REQUIRED};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::ActionKind;
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::Value;
use stack_core::gate_store::{GateProject, GateStore, Scope};

/// Every name resolves to these.
struct At(&'static [&'static str]);

impl HostResolver for At {
    fn resolve(&self, _host: &str, _port: u16) -> Result<Vec<IpAddr>, String> {
        Ok(self.0.iter().map(|a| a.parse().unwrap()).collect())
    }
}

const HOME: At = At(&["192.168.1.20"]);

fn gate(dir: &std::path::Path) -> Arc<TouchGate> {
    let auth: Arc<dyn Authenticator> = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let gate = Arc::new(
        TouchGate::new(
            Some(auth),
            test_roots(),
            GateStore::new(dir.join("gate")).app(),
        )
        .with_admin_policy(Box::new(|| false)),
    );
    gate.setup("test key", Attachment::Any).unwrap();
    gate
}

const HOST: &str = "192.168.1.20:3000";

struct Fx {
    _dir: tempfile::TempDir,
    gate: Arc<TouchGate>,
    store: GateProject,
}

impl Fx {
    fn new() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let gate = gate(dir.path());
        let store = GateStore::new(dir.path().join("store")).app();
        Fx {
            _dir: dir,
            gate,
            store,
        }
    }

    fn granted(&self, k: ActionKind, t: &str, h: &str) -> bool {
        self.gate.granted(k, t, h)
    }

    fn goes(&self, service: &str, host: &str) -> bool {
        allowed_in(&self.store, &|k, t, h| self.granted(k, t, h), service, host)
    }

    fn allow(&self, service: &str, host: &str) -> Result<(), String> {
        allow(
            &self.store,
            &|a| self.gate.require(a, &Requester::Window),
            &|k, t, h| self.granted(k, t, h),
            &|k, t, h| self.gate.forget(k, t, h),
            &HOME,
            service,
            host,
        )
    }

    fn remove(&self, service: &str) {
        remove(&self.store, &|k, t, h| self.gate.forget(k, t, h), service).unwrap();
    }

    /// Asked for the key, the person approves, and it is allowed.
    fn allow_with_key(&self, service: &str, host: &str) {
        let err = self.allow(service, host).unwrap_err();
        let req: Value = serde_json::from_str(err.strip_prefix(TOUCH_REQUIRED).unwrap()).unwrap();
        assert_eq!(req["kind"], "broker-plain-http", "{req}");
        let text = req["description"].as_str().unwrap();
        assert!(text.contains(service) && text.contains(host), "{req}");
        assert!(text.contains("https on the server"), "{req}");
        self.gate.approve(req["id"].as_str().unwrap()).unwrap();
        self.allow(service, host).unwrap();
    }

    fn write_by_hand(&self, record: Value) {
        self.store.write(Scope::Project, RECORD, &record).unwrap();
    }
}

#[test]
fn a_services_plain_http_is_off_by_default_and_a_record_written_without_the_key_does_nothing() {
    let f = Fx::new();
    assert!(stored(&f.store).is_empty());
    assert!(!f.goes("forge", HOST));

    // Without the key: refused with the gate's request, nothing stored.
    let err = f.allow("forge", HOST).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    assert!(stored(&f.store).is_empty());

    // A record written by hand is stored but allows nothing.
    f.write_by_hand(serde_json::json!({"services": {"forge": HOST}}));
    assert_eq!(
        stored(&f.store).get("forge").map(String::as_str),
        Some(HOST)
    );
    assert!(!f.goes("forge", HOST));

    // With the key it does.
    f.allow_with_key("forge", HOST);
    assert!(f.goes("forge", HOST));
}

#[test]
fn a_services_plain_http_goes_only_to_the_exact_host_and_port_allowed() {
    let f = Fx::new();
    f.allow_with_key("forge", HOST);
    assert!(f.goes("forge", HOST));
    assert!(!f.goes("forge", "192.168.1.20:8080"));
    assert!(!f.goes("forge", "192.168.1.20:80"));
    assert!(!f.goes("forge", "192.168.1.21:3000"));
}

#[test]
fn a_grant_for_another_service_does_not_apply() {
    let f = Fx::new();
    f.allow_with_key("forge", HOST);
    // Another service written beside it, with the same host, gets nothing.
    f.write_by_hand(serde_json::json!({"services": {"forge": HOST, "other": HOST}}));
    assert!(f.goes("forge", HOST));
    assert!(!f.goes("other", HOST));
}

#[test]
fn taking_a_services_plain_http_back_needs_no_key_and_drops_its_grant() {
    let f = Fx::new();
    f.allow_with_key("forge", HOST);
    // The gate is not asked: nothing is waiting, and it is gone.
    f.remove("forge");
    assert!(!stored(&f.store).contains_key("forge"));
    assert!(!f.goes("forge", HOST));
    // The grant went with it: the same record written back allows nothing,
    // and allowing it again asks again.
    f.write_by_hand(serde_json::json!({"services": {"forge": HOST}}));
    assert!(!f.goes("forge", HOST));
    let again = f.allow("forge", HOST).unwrap_err();
    assert!(again.starts_with(TOUCH_REQUIRED), "{again}");
}

#[test]
fn a_public_address_cannot_be_allowed_for_a_services_plain_http() {
    let dir = tempfile::tempdir().unwrap();
    let store = GateStore::new(dir.path().join("store")).app();
    // Even with every approval given.
    let require = |_: &Action<'_>| Ok(());
    let granted = |_: ActionKind, _: &str, _: &str| true;
    let forget = |_: ActionKind, _: &str, _: &str| {};
    for (host, at) in [
        ("192.0.2.7:80", &HOME),
        ("169.254.169.254:80", &HOME),
        ("100.64.0.1:80", &HOME),
        ("forge.example.test:3000", &At(&["192.0.2.7"])),
        (
            "forge.example.test:3000",
            &At(&["192.168.1.20", "192.0.2.7"]),
        ),
        ("forge.example.test:3000", &At(&[])),
        ("192.168.1.20:*", &HOME),
        ("*", &HOME),
        ("https://192.168.1.20:3000", &HOME),
    ] {
        assert!(
            allow(&store, &require, &granted, &forget, at, "forge", host).is_err(),
            "{host}"
        );
    }
    assert!(stored(&store).is_empty());
}
