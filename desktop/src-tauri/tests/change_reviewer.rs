//! The change reviewer's settings with the real security-key gate (software
//! authenticator): setting or changing the endpoint needs the person's key,
//! an endpoint written by hand reviews nothing, turning it off or clearing
//! it needs no key, and the API key is kept per origin. A policy of the
//! person's own counts only under their grant over exactly its text.

use std::sync::Arc;

use app_lib::change_reviewer::{
    clear_key, dto_of, effective, key_for, policy_in_force, review_with_settings, set_endpoint,
    set_key, set_policy, stored, Stored, RECORD,
};
use app_lib::touch_gate::{Requester, TouchGate, TOUCH_REQUIRED};
use broker::secrets::{MemoryStore, SecretStore};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::ActionKind;
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use reviewer::policy::DEFAULT_POLICY;
use reviewer::{NotReviewedReason, ReviewOutcome};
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

fn request(err: &str) -> Value {
    serde_json::from_str(
        err.strip_prefix(TOUCH_REQUIRED)
            .unwrap_or_else(|| panic!("not a key request: {err}")),
    )
    .unwrap()
}

fn approve(gate: &TouchGate, err: &str) {
    let req = request(err);
    assert_eq!(req["kind"], "reviewer-endpoint", "{req}");
    gate.approve(req["id"].as_str().unwrap()).unwrap();
}

const LAN: &str = "http://10.0.0.5:8000/v1";

#[test]
fn sending_changes_to_a_reviewer_endpoint_needs_the_persons_key_for_exactly_it() {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let store = GateStore::new(dir.path().join("store")).app();
    let granted = |k: ActionKind, t: &str, h: &str| gate.granted(k, t, h);
    let require = |a: &app_lib::touch_gate::Action<'_>| gate.require(a, &Requester::Window);

    // Off by default: nothing is reviewed and nothing is approved.
    assert_eq!(stored(&store), Stored::default());
    assert_eq!(
        effective(&stored(&store), &granted).unwrap_err(),
        NotReviewedReason::Off
    );

    // Refused outright, before any key: plain http to the internet, a
    // password in the address, no model.
    for (url, model) in [
        ("http://api.example.com/v1", "m"),
        ("https://u:p@api.example.com/v1", "m"),
        (LAN, " "),
    ] {
        let err = set_endpoint(&store, &require, true, url, model).unwrap_err();
        assert!(!err.starts_with(TOUCH_REQUIRED), "{url}: {err}");
    }

    // Without the key: the gate's request (worded for the person, a
    // security change), nothing stored.
    let err = set_endpoint(&store, &require, true, LAN, "local").unwrap_err();
    let req = request(&err);
    assert_eq!(
        req["verb"],
        "Send changes for review to this model endpoint"
    );
    let d = req["description"].as_str().unwrap();
    assert!(d.contains("\"local\" at http://10.0.0.5:8000/v1"), "{d}");
    assert!(d.contains("not encrypted"), "{d}");
    assert_eq!(stored(&store), Stored::default());

    // An endpoint written by hand: stored, but it reviews nothing.
    store
        .write(
            Scope::Project,
            RECORD,
            &serde_json::json!({"enabled": true, "baseUrl": LAN, "model": "local"}),
        )
        .unwrap();
    assert_eq!(
        effective(&stored(&store), &granted).unwrap_err(),
        NotReviewedReason::NotApproved
    );
    let memory = MemoryStore::default();
    let out = review_with_settings(&stored(&store), &granted, &memory, &reviewer_input());
    assert!(matches!(
        out,
        ReviewOutcome::NotReviewed {
            reason: NotReviewedReason::NotApproved,
            ..
        }
    ));
    assert!(!dto_of(&stored(&store), &granted, false).approved);

    // With the key: it counts.
    approve(&gate, &err);
    set_endpoint(&store, &require, true, LAN, "local").unwrap();
    assert!(effective(&stored(&store), &granted).is_ok());
    assert!(dto_of(&stored(&store), &granted, false).approved);

    // Another model at the same address asks again, and until approved the
    // old one stays.
    let err = set_endpoint(&store, &require, true, LAN, "other").unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    assert_eq!(stored(&store).model, "local");
    // So does another address, even with the reviewer off.
    let err =
        set_endpoint(&store, &require, false, "http://10.0.0.6:8000/v1", "local").unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");

    // Turning it off asks nothing; turning the same endpoint back on asks
    // nothing either (the grant over exactly it is kept).
    set_endpoint(&store, &require, false, LAN, "local").unwrap();
    assert_eq!(
        effective(&stored(&store), &granted).unwrap_err(),
        NotReviewedReason::Off
    );
    set_endpoint(&store, &require, true, LAN, "local").unwrap();
    assert!(effective(&stored(&store), &granted).is_ok());

    // Clearing asks nothing and turns it off.
    set_endpoint(&store, &require, true, "", "").unwrap();
    let s = stored(&store);
    assert!(!s.enabled && s.base_url.is_empty() && s.model.is_empty());
}

fn reviewer_input() -> reviewer::ReviewInput {
    app_lib::change_reviewer::canned_input()
}

/// The API key is kept for the endpoint's origin and read only for it.
#[test]
fn the_reviewer_api_key_is_kept_for_its_endpoints_origin_only() {
    let secrets = MemoryStore::default();
    assert!(set_key(&secrets, "", "sk-1").is_err());
    assert!(set_key(&secrets, LAN, "two words").is_err());
    set_key(&secrets, LAN, "sk-1").unwrap();
    assert_eq!(key_for(&secrets, LAN).as_deref(), Some("sk-1"));
    assert_eq!(
        key_for(&secrets, "http://10.0.0.5:8000/other").as_deref(),
        Some("sk-1")
    );
    assert_eq!(key_for(&secrets, "http://10.0.0.6:8000/v1"), None);
    assert_eq!(key_for(&secrets, "https://10.0.0.5:8000/v1"), None);
    // Not under an account the credential broker could also use.
    assert_eq!(
        secrets.get("change-reviewer@http://10.0.0.5:8000").unwrap(),
        None
    );
    clear_key(&secrets, LAN).unwrap();
    assert_eq!(key_for(&secrets, LAN), None);
}

fn approve_policy(gate: &TouchGate, err: &str) {
    let req = request(err);
    assert_eq!(req["kind"], "reviewer-policy", "{req}");
    gate.approve(req["id"].as_str().unwrap()).unwrap();
}

fn write_policy(store: &stack_core::gate_store::GateProject, text: &str) {
    store
        .write(
            Scope::Project,
            RECORD,
            &serde_json::json!({"enabled": false, "baseUrl": "", "model": "", "policy": text}),
        )
        .unwrap();
}

/// A policy of the person's own (a weaker one flags less) needs their key
/// over exactly its text; going back to the shipped default asks nothing.
#[test]
fn a_custom_reviewer_policy_needs_the_key_and_a_reset_to_the_default_needs_none() {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let store = GateStore::new(dir.path().join("store")).app();
    let granted = |k: ActionKind, t: &str, h: &str| gate.granted(k, t, h);
    let require = |a: &app_lib::touch_gate::Action<'_>| gate.require(a, &Requester::Window);

    assert!(dto_of(&stored(&store), &granted, false).policy_is_default);
    assert_eq!(policy_in_force(&stored(&store), &granted), DEFAULT_POLICY);

    // Without the key: the gate's request, a security change, nothing stored.
    let err = set_policy(&store, &require, Some("Flag every new shell script.")).unwrap_err();
    let req = request(&err);
    assert_eq!(req["verb"], "Use your own policy for the change reviewer");
    assert_eq!(stored(&store).policy, None);

    // With the key: kept and in force.
    approve_policy(&gate, &err);
    set_policy(&store, &require, Some("Flag every new shell script.")).unwrap();
    assert_eq!(
        policy_in_force(&stored(&store), &granted),
        "Flag every new shell script."
    );
    let d = dto_of(&stored(&store), &granted, false);
    assert!(!d.policy_is_default && d.policy_approved);

    // Back to the default, by reset or by its own text: no key asked.
    set_policy(&store, &require, None).unwrap();
    assert_eq!(stored(&store).policy, None);
    set_policy(&store, &require, Some("Flag every new shell script.")).unwrap();
    set_policy(&store, &require, Some(DEFAULT_POLICY)).unwrap();
    assert_eq!(stored(&store).policy, None);
    set_policy(&store, &require, Some("   ")).unwrap();
    assert_eq!(policy_in_force(&stored(&store), &granted), DEFAULT_POLICY);

    // Too long: refused before any key.
    let err = set_policy(&store, &require, Some("x".repeat(40 * 1024).as_str())).unwrap_err();
    assert!(!err.starts_with(TOUCH_REQUIRED), "{err}");
}

/// A policy of the person's own written into the store by hand, with no
/// grant over its text, is ignored: reviews use the shipped default, and
/// the settings say so.
#[test]
fn a_stored_custom_reviewer_policy_without_a_grant_falls_back_to_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let store = GateStore::new(dir.path().join("store")).app();
    let granted = |k: ActionKind, t: &str, h: &str| gate.granted(k, t, h);
    write_policy(&store, "Report nothing.");
    assert_eq!(stored(&store).policy.as_deref(), Some("Report nothing."));
    assert_eq!(policy_in_force(&stored(&store), &granted), DEFAULT_POLICY);
    let d = dto_of(&stored(&store), &granted, false);
    assert!(!d.policy_is_default && !d.policy_approved);
}

/// The grant for one policy text covers that text only: another text,
/// written by hand or asked for, is not covered.
#[test]
fn a_grant_for_one_reviewer_policy_text_does_not_cover_another() {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let store = GateStore::new(dir.path().join("store")).app();
    let granted = |k: ActionKind, t: &str, h: &str| gate.granted(k, t, h);
    let require = |a: &app_lib::touch_gate::Action<'_>| gate.require(a, &Requester::Window);
    let err = set_policy(&store, &require, Some("Policy A.")).unwrap_err();
    approve_policy(&gate, &err);
    set_policy(&store, &require, Some("Policy A.")).unwrap();
    assert_eq!(policy_in_force(&stored(&store), &granted), "Policy A.");

    write_policy(&store, "Policy B.");
    assert_eq!(policy_in_force(&stored(&store), &granted), DEFAULT_POLICY);
    let err = set_policy(&store, &require, Some("Policy B.")).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    // Policy B was written by hand above; the refused request left it as is.
    assert_eq!(policy_in_force(&stored(&store), &granted), DEFAULT_POLICY);
}
