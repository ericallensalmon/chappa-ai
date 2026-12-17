//! A contained agent tool's model servers on the person's network, with the
//! real security-key gate (software authenticator): adding one and removing
//! it both need the person's key, a hand-written list opens nothing, and a
//! grant for one tool opens nothing for another.

use std::net::SocketAddr;
use std::sync::Arc;

use app_lib::model_endpoints::{effective, record, set, stored, Asked};
use app_lib::touch_gate::{Requester, TouchGate, TOUCH_REQUIRED};
use contain::models::{AddrClass, Resolver};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::ActionKind;
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::Value;
use stack_core::gate_store::{GateStore, Scope};

fn gate(dir: &std::path::Path) -> Arc<TouchGate> {
    let auth = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let dyn_auth: Arc<dyn Authenticator> = auth;
    let gate = Arc::new(
        TouchGate::new(
            Some(dyn_auth),
            test_roots(),
            GateStore::new(dir.join("gate")).app(),
        )
        .with_admin_policy(Box::new(|| false)),
    );
    gate.setup("test key", Attachment::Any).unwrap();
    gate
}

/// Addresses as written; `gpu.lan` is a LAN name.
fn resolver() -> Resolver {
    Arc::new(|h: &str, p: u16| {
        let ip = match h {
            "gpu.lan" => "10.20.0.6".parse().unwrap(),
            other => other
                .parse()
                .map_err(|_| std::io::Error::other("no such name"))?,
        };
        Ok(vec![SocketAddr::new(ip, p)])
    })
}

fn approve(gate: &TouchGate, err: &str) {
    let req: Value = serde_json::from_str(err.strip_prefix(TOUCH_REQUIRED).unwrap()).unwrap();
    assert_eq!(req["kind"], "model-endpoints", "{req}");
    gate.approve(req["id"].as_str().unwrap()).unwrap();
}

#[test]
fn reaching_a_model_server_on_the_network_needs_the_key_to_add_and_to_remove() {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let store = GateStore::new(dir.path().join("store")).app();
    let granted = |k: ActionKind, t: &str, h: &str| gate.granted(k, t, h);
    let require = |a: &app_lib::touch_gate::Action<'_>| gate.require(a, &Requester::Window);
    let resolve = resolver();
    let lan = || {
        vec![Asked {
            name: "models".into(),
            host: "10.20.0.5".into(),
            port: 4000,
        }]
    };

    // Refused outright, before any key: this computer, link-local, a URL.
    for host in [
        "127.0.0.1",
        "localhost",
        "169.254.169.254",
        "http://10.20.0.5",
    ] {
        let asked = vec![Asked {
            name: "x".into(),
            host: host.into(),
            port: 80,
        }];
        let err = set(&store, &require, &resolve, 4, "Local models", asked).unwrap_err();
        assert!(!err.starts_with(TOUCH_REQUIRED), "{host}: {err}");
    }

    // Without the key: the gate's request (worded for the person), nothing
    // stored.
    let err = set(&store, &require, &resolve, 4, "Local models", lan()).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    let req: Value = serde_json::from_str(err.strip_prefix(TOUCH_REQUIRED).unwrap()).unwrap();
    assert_eq!(
        req["verb"],
        "Let this agent tool reach a model server on your network"
    );
    assert!(req["description"]
        .as_str()
        .unwrap()
        .contains("models.chappa \u{2192} 10.20.0.5:4000"));
    assert!(stored(&store, 4).is_empty());

    // A list written by hand: stored, but it counts for nothing.
    store
        .write(
            Scope::Project,
            &record(4),
            &serde_json::json!({"endpoints": [
                {"name": "models", "host": "10.20.0.5", "port": 4000, "class": "private"}
            ]}),
        )
        .unwrap();
    assert_eq!(stored(&store, 4).len(), 1);
    assert!(effective(4, &stored(&store, 4), &granted).is_empty());

    // With the key: it counts, for this tool only.
    approve(&gate, &err);
    let list = set(&store, &require, &resolve, 4, "Local models", lan()).unwrap();
    assert_eq!(list[0].class, AddrClass::Private);
    assert_eq!(effective(4, &stored(&store, 4), &granted), list);
    store
        .write(
            Scope::Project,
            &record(5),
            &serde_json::json!({"endpoints": list}),
        )
        .unwrap();
    assert!(effective(5, &stored(&store, 5), &granted).is_empty());

    // Widening it (another port of the same host) asks again.
    let mut wider = lan();
    wider[0].port = 4001;
    let err = set(&store, &require, &resolve, 4, "Local models", wider).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    assert_eq!(stored(&store, 4)[0].port, 4000);

    // Removing it asks for the key too; until then it still counts.
    let err = set(&store, &require, &resolve, 4, "Local models", Vec::new()).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    assert_eq!(effective(4, &stored(&store, 4), &granted).len(), 1);
    approve(&gate, &err);
    set(&store, &require, &resolve, 4, "Local models", Vec::new()).unwrap();
    assert!(stored(&store, 4).is_empty());
    assert!(effective(4, &stored(&store, 4), &granted).is_empty());

    // A name is approved for the class it resolves to now.
    let named = vec![Asked {
        name: "gpu".into(),
        host: "gpu.lan".into(),
        port: 8888,
    }];
    let err = set(&store, &require, &resolve, 4, "Local models", named.clone()).unwrap_err();
    approve(&gate, &err);
    let list = set(&store, &require, &resolve, 4, "Local models", named).unwrap();
    assert_eq!(list[0].class, AddrClass::Private);
    assert_eq!(list[0].alias(), "gpu.chappa");
}
