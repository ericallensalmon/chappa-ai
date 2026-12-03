//! The setting that decides whether agents may ask for host jobs, with the
//! real security-key gate (software authenticator): it changes only with
//! the person's key, and a hand-written record widens nothing.

use std::sync::Arc;

use app_lib::agent_jobs::{
    decide, effective, set, stored, JobAsk, JobsPolicy, RunsOn, Verdict, RECORD,
};
use app_lib::caller::{AgentGrant, Caller};
use app_lib::touch_gate::{Requester, TouchGate, TOUCH_REQUIRED};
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

#[test]
fn changing_the_agent_jobs_setting_needs_the_key_and_a_hand_written_one_counts_for_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let store = GateStore::new(dir.path().join("store")).app();
    let granted = |k: ActionKind, t: &str, h: &str| gate.granted(k, t, h);
    let require = |a: &app_lib::touch_gate::Action<'_>| gate.require(a, &Requester::Window);

    // Without the key: refused with the gate's request, nothing stored.
    let err = set(&store, &require, JobsPolicy::HostWithApproval).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    assert_eq!(stored(&store), JobsPolicy::ContainerOnly);

    // A record written by hand: stored, but it does not count.
    store
        .write(
            Scope::Project,
            RECORD,
            &serde_json::json!({"policy": "host-with-approval"}),
        )
        .unwrap();
    assert_eq!(stored(&store), JobsPolicy::HostWithApproval);
    assert_eq!(
        effective(stored(&store), &granted),
        JobsPolicy::ContainerOnly
    );
    let agent = Caller::Agent(AgentGrant {
        process_id: 7,
        project_id: Some(1),
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary: Default::default(),
    });
    let ask = JobAsk {
        project_id: 1,
        job: "rebuild web",
        runs_on: RunsOn::Host,
        inputs_hash: "h1",
    };
    let v = decide(&agent, &ask, effective(stored(&store), &granted), &granted);
    assert!(matches!(v, Verdict::Refused(_)), "{v:?}");

    // With the key: the setting counts, and a host job then waits for its
    // own approval (not run on the setting alone).
    let req: Value = serde_json::from_str(err.strip_prefix(TOUCH_REQUIRED).unwrap()).unwrap();
    gate.approve(req["id"].as_str().unwrap()).unwrap();
    set(&store, &require, JobsPolicy::HostWithApproval).unwrap();
    assert_eq!(
        effective(stored(&store), &granted),
        JobsPolicy::HostWithApproval
    );
    let v = decide(&agent, &ask, effective(stored(&store), &granted), &granted);
    assert!(matches!(v, Verdict::Approve { .. }), "{v:?}");
}
