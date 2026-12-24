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
use stack_core::gate_store::{GateStore, Scope};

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

#[test]
fn a_service_sends_plain_http_to_your_network_only_to_the_host_allowed_with_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let store = GateStore::new(dir.path().join("store")).app();
    let granted = |k: ActionKind, t: &str, h: &str| gate.granted(k, t, h);
    let require = |a: &Action<'_>| gate.require(a, &Requester::Window);
    let forget = |k: ActionKind, t: &str, h: &str| gate.forget(k, t, h);
    let goes = |service: &str, host: &str| allowed_in(&store, &granted, service, host);
    let approve = |err: &str| {
        let req: Value = serde_json::from_str(err.strip_prefix(TOUCH_REQUIRED).unwrap()).unwrap();
        assert_eq!(req["kind"], "broker-plain-http", "{req}");
        assert!(
            req["description"].as_str().unwrap().contains("https"),
            "{req}"
        );
        gate.approve(req["id"].as_str().unwrap()).unwrap();
    };
    let host = "192.168.1.20:3000";

    // Off by default.
    assert!(stored(&store).is_empty());
    assert!(!goes("forge", host));

    // Without the key: refused with the gate's request, nothing stored.
    let err = allow(&store, &require, &granted, &forget, &HOME, "forge", host).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    assert!(stored(&store).is_empty());

    // A record written by hand is stored but allows nothing.
    store
        .write(
            Scope::Project,
            RECORD,
            &serde_json::json!({"services": {"forge": host, "other": host}}),
        )
        .unwrap();
    assert!(!goes("forge", host));
    assert!(!goes("other", host));

    // With the key: exactly that service and that host and port.
    approve(&err);
    allow(&store, &require, &granted, &forget, &HOME, "forge", host).unwrap();
    assert!(goes("forge", host));
    assert!(!goes("forge", "192.168.1.20:8080"));
    assert!(!goes("forge", "192.168.1.20:80"));
    // The grant names the service: another one, even with the same host
    // written beside it, gets nothing.
    assert!(!goes("other", host));

    // Taking it back needs no key and drops the grant: allowing it again
    // asks again.
    remove(&store, &forget, "forge").unwrap();
    assert!(!goes("forge", host));
    assert!(!stored(&store).contains_key("forge"));
    store
        .write(
            Scope::Project,
            RECORD,
            &serde_json::json!({"services": {"forge": host}}),
        )
        .unwrap();
    assert!(!goes("forge", host));
    let again = allow(&store, &require, &granted, &forget, &HOME, "forge", host).unwrap_err();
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
