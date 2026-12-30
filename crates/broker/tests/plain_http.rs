//! Plain http to a server on the person's own network: off until the
//! person allows that service exactly that host and port; never to a
//! public address, whatever is allowed.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use broker::call::Call;
use broker::engine::{Actor, Answer, Baselines, Broker, KeyGate, ProjectBaseline, Request};
use broker::policy::parse_section;
use broker::secrets::{account, MemoryStore, SecretStore};
use stack_core::gate_store::GateStore;

const TOKEN: &str = "tok-plain-http-0123456789-SECRET";
/// A name that never resolves: an allowed call gets past the broker's own
/// refusal and stops at the lookup, which is all these tests need to see.
const BASE: &str = "http://forge.invalid:3000/git";
const HOST: &str = "forge.invalid:3000";

/// The person's gate: every call is approved; plain http only for the
/// `(service, host)` pairs in `allowed`.
#[derive(Default)]
struct Gate {
    allowed: Mutex<HashSet<(String, String)>>,
}

impl KeyGate for Gate {
    fn gate_off(&self) -> bool {
        true
    }
    fn approve_call(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn approve_loosening(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn loosening_granted(&self, _: &str) -> bool {
        true
    }
    fn window_minutes(&self) -> Option<u32> {
        None
    }
    fn plain_http_allowed(&self, service: &str, host: &str) -> bool {
        self.allowed
            .lock()
            .unwrap()
            .contains(&(service.to_owned(), host.to_owned()))
    }
}

struct Projects(Vec<ProjectBaseline>);

impl Baselines for Projects {
    fn project(&self, id: u32) -> Option<ProjectBaseline> {
        self.0.iter().find(|b| b.id == id).cloned()
    }
    fn all(&self) -> Vec<ProjectBaseline> {
        self.0.clone()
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

fn call(broker: &Broker, service: &str) -> Answer {
    broker.call(Request {
        actor: agent(),
        service: service.into(),
        call: Call::http("GET", "/api/v1/user", None).unwrap(),
        reason: None,
    })
}

fn refused(a: &Answer) -> bool {
    matches!(a, Answer::Failed { message } if message.contains("is off") && message.contains("https"))
}

#[test]
fn plain_http_to_your_network_goes_only_where_the_service_is_allowed_that_exact_host() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = format!(
        "services: {{ forge: {{ http: {{ base: '{BASE}' }}, rules: [ {{ allow: 'GET /*' }} ] }}, \
         other: {{ http: {{ base: '{BASE}' }}, rules: [ {{ allow: 'GET /*' }} ] }} }}"
    );
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yaml).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let origin = broker::http::origin_of(BASE).unwrap();
    secrets.set(&account("forge", &origin), TOKEN).unwrap();
    secrets.set(&account("other", &origin), TOKEN).unwrap();
    let gate = Arc::new(Gate::default());
    let broker = Broker::new(
        gate.clone(),
        Arc::new(Projects(vec![ProjectBaseline {
            id: 1,
            name: "p".into(),
            services: parse_section(&v).unwrap(),
            problem: None,
        }])),
        secrets,
        GateStore::new(dir.path().join("gate")).app(),
        dir.path().join("broker"),
    );
    let allow = |service: &str, host: &str| {
        gate.allowed
            .lock()
            .unwrap()
            .insert((service.to_owned(), host.to_owned()));
    };

    // Off by default; the refusal names the right setup.
    let a = call(&broker, "forge");
    assert!(refused(&a), "{a:?}");
    assert!(!format!("{a:?}").contains(TOKEN));

    // Another port of the same host does not count.
    allow("forge", "forge.invalid:3001");
    assert!(refused(&call(&broker, "forge")));

    // Nor the same host allowed for another service.
    allow("other", HOST);
    assert!(refused(&call(&broker, "forge")));
    assert!(!refused(&call(&broker, "other")));

    // Exactly that service and that host: it goes (and stops at the
    // lookup, as the name does not exist).
    allow("forge", HOST);
    let a = call(&broker, "forge");
    assert!(matches!(&a, Answer::Failed { .. }) && !refused(&a), "{a:?}");
    assert!(!format!("{a:?}").contains(TOKEN));

    // The service view says where it goes and whether that is allowed.
    let state = serde_json::to_value(broker.state()).unwrap();
    let http = |name: &str| {
        state["services"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .unwrap()["http"]
            .clone()
    };
    assert_eq!(http("forge")["networkHost"], HOST);
    assert_eq!(http("forge")["networkAllowed"], true);
    gate.allowed.lock().unwrap().clear();
    let state = serde_json::to_value(broker.state()).unwrap();
    let forge = state["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "forge")
        .unwrap()["http"]
        .clone();
    assert!(forge.get("networkAllowed").is_none(), "{forge}");
    assert!(refused(&call(&broker, "forge")));
}

#[test]
fn a_public_address_is_never_a_plain_http_base_whatever_is_allowed() {
    for base in [
        "http://192.0.2.7:3000",
        "http://8.8.8.8",
        "http://169.254.169.254",
        "http://100.64.0.1:80",
        "http://[2001:db8::1]:3000",
    ] {
        let yaml = format!("services: {{ forge: {{ http: {{ base: '{base}' }} }} }}");
        let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yaml).unwrap();
        assert!(parse_section(&v).is_err(), "{base}");
    }
    // A name is accepted as written and judged at every connection: one
    // that points at a public address carries nothing there.
    let public: Vec<std::net::SocketAddr> = vec!["192.0.2.7:3000".parse().unwrap()];
    assert!(broker::http::private_only("forge.example.test:3000", public).is_err());
    let mixed: Vec<std::net::SocketAddr> = vec![
        "192.168.1.20:3000".parse().unwrap(),
        "192.0.2.7:3000".parse().unwrap(),
    ];
    assert!(broker::http::private_only("forge.example.test:3000", mixed).is_err());
}
