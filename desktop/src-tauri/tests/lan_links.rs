//! The setting that opens a source's plain-http links to a server on the
//! person's own network, with the real security-key gate (software
//! authenticator): off by default, one exact host and port, only with the
//! person's key, and never a public address.

use std::net::IpAddr;
use std::sync::Arc;

use app_lib::lan_links::{allow, effective, remove, stored, RECORD};
use app_lib::sources::links::{source_link_check_with, HostResolver};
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
fn network_links_are_off_by_default_and_a_host_opens_only_with_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let store = GateStore::new(dir.path().join("store")).app();
    let granted = |k: ActionKind, t: &str, h: &str| gate.granted(k, t, h);
    let require = |a: &Action<'_>| gate.require(a, &Requester::Window);
    let forget = |k: ActionKind, t: &str, h: &str| gate.forget(k, t, h);
    let trusted = vec![
        "192.168.1.20:*".to_owned(),
        "forge.example.test:3000".to_owned(),
    ];
    let opens = |url: &str, at: &At| {
        let hosts = effective(stored(&store), &granted);
        source_link_check_with(url, &trusted, &|k| hosts.iter().any(|h| h == k), at).is_ok()
    };
    let approve = |err: &str| {
        let req: Value = serde_json::from_str(err.strip_prefix(TOUCH_REQUIRED).unwrap()).unwrap();
        assert_eq!(req["kind"], "lan-links", "{req}");
        gate.approve(req["id"].as_str().unwrap()).unwrap();
    };
    let link = "http://192.168.1.20:3000/owner/app/issues/1";

    // Nothing is allowed until the person allows it.
    assert!(stored(&store).is_empty());
    assert!(!opens(link, &HOME));

    // Without the key: refused with the gate's request, nothing stored.
    let err = allow(&store, &require, &granted, &HOME, "192.168.1.20:3000").unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    assert!(stored(&store).is_empty());

    // A record written by hand is stored but opens nothing.
    store
        .write(
            Scope::Project,
            RECORD,
            &serde_json::json!({"hosts": ["192.168.1.20:3000", "192.168.1.20:8080"]}),
        )
        .unwrap();
    assert!(!opens(link, &HOME));

    // With the key: exactly that host and port, not its hand-written
    // neighbour.
    approve(&err);
    allow(&store, &require, &granted, &HOME, "192.168.1.20:3000").unwrap();
    assert!(opens(link, &HOME));
    assert!(!opens("http://192.168.1.20:8080/", &HOME));
    assert!(!opens("http://192.168.1.20/", &HOME));

    // A name opens while it is on the network, and not once it moved.
    let name = "forge.example.test:3000";
    approve(&allow(&store, &require, &granted, &HOME, name).unwrap_err());
    allow(&store, &require, &granted, &HOME, name).unwrap();
    let by_name = "http://forge.example.test:3000/";
    assert!(opens(by_name, &HOME));
    assert!(!opens(by_name, &At(&["192.0.2.7"])));
    assert!(!opens(by_name, &At(&["192.168.1.20", "192.0.2.7"])));

    // Taking it back needs no key; allowing it again does.
    remove(&store, &forget, "192.168.1.20:3000").unwrap();
    assert!(!opens(link, &HOME));
    let again = allow(&store, &require, &granted, &HOME, "192.168.1.20:3000").unwrap_err();
    assert!(again.starts_with(TOUCH_REQUIRED), "{again}");
}

#[test]
fn a_public_address_cannot_be_allowed_for_plain_http() {
    let dir = tempfile::tempdir().unwrap();
    let store = GateStore::new(dir.path().join("store")).app();
    // Even with every approval given.
    let require = |_: &Action<'_>| Ok(());
    let granted = |_: ActionKind, _: &str, _: &str| true;
    for (host, at) in [
        ("192.0.2.7:80", &HOME),
        ("forge.example.test", &At(&["192.0.2.7"])),
        ("forge.example.test", &At(&["192.168.1.20", "192.0.2.7"])),
        ("forge.example.test", &At(&[])),
        ("192.168.1.20:*", &HOME),
        ("*", &HOME),
    ] {
        assert!(
            allow(&store, &require, &granted, at, host).is_err(),
            "{host}"
        );
    }
    assert!(stored(&store).is_empty());
}
