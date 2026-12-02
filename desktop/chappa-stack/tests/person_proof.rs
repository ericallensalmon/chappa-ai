//! The person's proof on the runner's gated calls (acknowledgements,
//! destructive actions, person-only workflow moves) and on the records that
//! open gates, checked by the runner against the gate's own signed state:
//! the negative controls. Each proof here is made the way the app makes it,
//! with the software authenticator's key; each refusal is the runner's.

mod common;

use std::fs;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use chappa_stack::person::{PersonCheck, RunnerApprovals, PROOF_KIND};
use common::person::{Gate, PERSON};
use person_gate::grant::{ActionKind, Grant, SCOPE_KEPT, SCOPE_ONCE};
use person_gate::proof::{self, PersonProof, PROOF_FIELD};
use person_gate::soft::test_roots;
use serde_json::{json, Value};
use stack_core::approvals::{covers_fingerprint, RecordApproval};
use stack_core::gate_store::{GateStore, Scope};
use stack_core::safety::data::{
    ack_clears, acknowledge, acknowledge_approved, approval_lines, DataVerdict, MarkerVerdict,
    SampleStatus,
};
use stack_core::safety::secrets::baseline::BASELINE_RECORD as BASELINE;
use stack_core::safety::secrets::{Baseline, TreeLines};
use stack_core::safety::{Finding, Location, Severity};

const MANIFEST: &str = "stack:app";
const HERE: &str = "127.0.0.1:5000";
const KEY: [u8; 32] = [9; 32];

fn now() -> u64 {
    person_gate::now_secs()
}

fn call(id: &str, fingerprint: &str) -> Value {
    json!({
        "id": id,
        "target": { "view": "environment", "key": null },
        "params": { "fingerprint": fingerprint },
        "note": "known fixture",
        "confirmed": true,
    })
}

/// `body` with a proof: the MAC under `key` for `instance` (none without a
/// key) and the grant `grant` makes (none without one).
fn with_proof(
    body: &Value,
    key: Option<&[u8; 32]>,
    instance: &str,
    grant: Option<person_gate::grant::SignedGrant>,
    window: bool,
) -> Value {
    let id = body["id"].as_str().unwrap();
    let hash = proof::call_hash(body);
    let nonce = proof::new_nonce().unwrap();
    let p = PersonProof {
        mac: key.map(|k| proof::launch_mac(k, id, &hash, &nonce, instance)),
        grant,
        window,
        nonce,
    };
    let mut out = body.clone();
    out[PROOF_FIELD] = serde_json::to_value(p).unwrap();
    out
}

/// The proof the app attaches after the person's touch on `gate`.
fn proven(gate: &Gate, body: &Value, kind: ActionKind) -> Value {
    let grant = gate.approve(
        kind,
        &proof::call_target(MANIFEST, body),
        &proof::call_hash(body),
    );
    with_proof(body, Some(&KEY), HERE, Some(grant), false)
}

fn launched(gate: &Gate) -> PersonCheck {
    PersonCheck::new(Arc::new(gate.reader()), Some(KEY))
}

fn by_hand(gate: &Gate) -> PersonCheck {
    PersonCheck::new(Arc::new(gate.reader()), None)
}

fn check(
    c: &PersonCheck,
    kind: ActionKind,
    body: &Value,
    actor: Option<&str>,
) -> Result<(), String> {
    c.check(
        kind,
        body["id"].as_str().unwrap(),
        body,
        actor,
        MANIFEST,
        HERE,
        now(),
    )
    .map(|_| ())
    .map_err(|(status, kind, message)| {
        assert_eq!((status, kind), (403, PROOF_KIND), "{message}");
        message
    })
}

#[test]
fn a_gated_runner_call_without_the_persons_proof_is_refused() {
    let gate = Gate::on();
    let c = launched(&gate);
    let body = call("data-safety-ack", "f1");
    assert!(check(&c, ActionKind::AckDataSafety, &body, Some(PERSON)).is_err());
    // The MAC alone, without the person's grant, while the gate is on.
    let mac_only = with_proof(&body, Some(&KEY), HERE, None, false);
    assert!(check(&c, ActionKind::AckDataSafety, &mac_only, Some(PERSON)).is_err());
    // The grant alone, without the launch MAC, on a runner the app launched.
    let grant = gate.approve(
        ActionKind::AckDataSafety,
        &proof::call_target(MANIFEST, &body),
        &proof::call_hash(&body),
    );
    let grant_only = with_proof(&body, None, HERE, Some(grant), false);
    assert!(check(&c, ActionKind::AckDataSafety, &grant_only, Some(PERSON)).is_err());
    // With both: accepted.
    let ok = proven(&gate, &body, ActionKind::AckDataSafety);
    check(&c, ActionKind::AckDataSafety, &ok, Some(PERSON)).unwrap();
}

#[test]
fn a_proof_for_one_action_replayed_for_another_is_refused() {
    let gate = Gate::on();
    let c = launched(&gate);
    let volumes = proven(
        &gate,
        &call("down-volumes", "plan-1"),
        ActionKind::DestructiveStack,
    );
    // The same proof on another action.
    let mut ack = call("data-safety-ack", "plan-1");
    ack[PROOF_FIELD] = volumes[PROOF_FIELD].clone();
    assert!(check(&c, ActionKind::AckDataSafety, &ack, Some(PERSON)).is_err());
    // On the same action with another plan, or another note.
    let mut other_plan = call("down-volumes", "plan-2");
    other_plan[PROOF_FIELD] = volumes[PROOF_FIELD].clone();
    assert!(check(&c, ActionKind::DestructiveStack, &other_plan, Some(PERSON)).is_err());
    let mut other_note = volumes.clone();
    other_note["note"] = json!("something else");
    assert!(check(&c, ActionKind::DestructiveStack, &other_note, Some(PERSON)).is_err());
    // A grant of the right call but another kind.
    let body = call("down-volumes", "plan-1");
    let wrong_kind = gate.approve(
        ActionKind::AckDataSafety,
        &proof::call_target(MANIFEST, &body),
        &proof::call_hash(&body),
    );
    let wrong = with_proof(&body, Some(&KEY), HERE, Some(wrong_kind), false);
    assert!(check(&c, ActionKind::DestructiveStack, &wrong, Some(PERSON)).is_err());
    // The untouched proof still goes through.
    check(&c, ActionKind::DestructiveStack, &volumes, Some(PERSON)).unwrap();
}

#[test]
fn a_proof_made_for_one_runner_instance_is_refused_on_another() {
    let gate = Gate::on();
    let c = launched(&gate);
    let body = call("down-volumes", "plan-1");
    let grant = gate.approve(
        ActionKind::DestructiveStack,
        &proof::call_target(MANIFEST, &body),
        &proof::call_hash(&body),
    );
    // MACed for another address.
    let elsewhere = with_proof(
        &body,
        Some(&KEY),
        "127.0.0.1:6000",
        Some(grant.clone()),
        false,
    );
    assert!(check(&c, ActionKind::DestructiveStack, &elsewhere, Some(PERSON)).is_err());
    // MACed with another runner's key.
    let other_key = with_proof(&body, Some(&[1; 32]), HERE, Some(grant.clone()), false);
    assert!(check(&c, ActionKind::DestructiveStack, &other_key, Some(PERSON)).is_err());
    // A grant for another stack's runner.
    let other_stack = gate.approve(
        ActionKind::DestructiveStack,
        &proof::call_target("stack:other", &body),
        &proof::call_hash(&body),
    );
    let wrong_target = with_proof(&body, Some(&KEY), HERE, Some(other_stack), false);
    assert!(check(
        &c,
        ActionKind::DestructiveStack,
        &wrong_target,
        Some(PERSON)
    )
    .is_err());
    let right = with_proof(&body, Some(&KEY), HERE, Some(grant), false);
    check(&c, ActionKind::DestructiveStack, &right, Some(PERSON)).unwrap();
}

#[test]
fn an_expired_or_open_ended_approval_is_refused() {
    let gate = Gate::on();
    let c = launched(&gate);
    let body = call("down-volumes", "plan-1");
    let target = proof::call_target(MANIFEST, &body);
    let hash = proof::call_hash(&body);
    let signed = |scope: &str, created: u64, expiry: Option<u64>| {
        let mut g =
            Grant::new(ActionKind::DestructiveStack, &target, &hash, scope, expiry).unwrap();
        g.created = created;
        with_proof(&body, Some(&KEY), HERE, Some(gate.sign(g)), false)
    };
    let t = now();
    // Expired.
    let expired = signed(SCOPE_ONCE, t - 600, Some(t - 480));
    assert!(check(&c, ActionKind::DestructiveStack, &expired, Some(PERSON)).is_err());
    // Valid for longer than a one-off approval may be.
    let long = signed(SCOPE_ONCE, t, Some(t + 24 * 3600));
    assert!(check(&c, ActionKind::DestructiveStack, &long, Some(PERSON)).is_err());
    // Without an expiry, or kept rather than one-off.
    let forever = signed(SCOPE_ONCE, t, None);
    assert!(check(&c, ActionKind::DestructiveStack, &forever, Some(PERSON)).is_err());
    let kept = signed(SCOPE_KEPT, t, Some(t + 60));
    assert!(check(&c, ActionKind::DestructiveStack, &kept, Some(PERSON)).is_err());
    let fresh = signed(SCOPE_ONCE, t, Some(t + 120));
    check(&c, ActionKind::DestructiveStack, &fresh, Some(PERSON)).unwrap();
}

#[test]
fn a_used_proof_is_refused_the_second_time() {
    let gate = Gate::on();
    let c = launched(&gate);
    let body = proven(
        &gate,
        &call("data-safety-ack", "f1"),
        ActionKind::AckDataSafety,
    );
    check(&c, ActionKind::AckDataSafety, &body, Some(PERSON)).unwrap();
    let again = check(&c, ActionKind::AckDataSafety, &body, Some(PERSON)).unwrap_err();
    assert!(again.contains("used already"), "{again}");
    // A fresh proof nonce over the same grant: the grant is used too.
    let mut renonced = body.clone();
    let mut p: PersonProof = serde_json::from_value(renonced[PROOF_FIELD].clone()).unwrap();
    p.nonce = proof::new_nonce().unwrap();
    p.mac = Some(proof::launch_mac(
        &KEY,
        "data-safety-ack",
        &proof::call_hash(&body),
        &p.nonce,
        HERE,
    ));
    renonced[PROOF_FIELD] = serde_json::to_value(p).unwrap();
    assert!(check(&c, ActionKind::AckDataSafety, &renonced, Some(PERSON)).is_err());
}

#[test]
fn a_valid_proof_for_anyone_but_a_person_is_refused() {
    let gate = Gate::on();
    let c = launched(&gate);
    for actor in [
        None,
        Some("agent:7"),
        Some("source:stack:app"),
        Some("human:"),
    ] {
        let body = proven(
            &gate,
            &call("data-safety-ack", "f1"),
            ActionKind::AckDataSafety,
        );
        let why = check(&c, ActionKind::AckDataSafety, &body, actor).unwrap_err();
        assert!(why.contains("only a person"), "{actor:?}: {why}");
    }
}

#[test]
fn a_runner_started_by_hand_takes_the_persons_grant_and_nothing_else() {
    let gate = Gate::on();
    let c = by_hand(&gate);
    let body = call("down-volumes", "plan-1");
    // No proof, or a MAC under any key: refused.
    assert!(check(&c, ActionKind::DestructiveStack, &body, Some(PERSON)).is_err());
    let mac_only = with_proof(&body, Some(&KEY), HERE, None, false);
    assert!(check(&c, ActionKind::DestructiveStack, &mac_only, Some(PERSON)).is_err());
    // The person's grant: accepted.
    let grant = gate.approve(
        ActionKind::DestructiveStack,
        &proof::call_target(MANIFEST, &body),
        &proof::call_hash(&body),
    );
    let ok = with_proof(&body, None, HERE, Some(grant), false);
    check(&c, ActionKind::DestructiveStack, &ok, Some(PERSON)).unwrap();
    // With the gate turned off, nothing proves the person: refused.
    gate.turn_off();
    let after = with_proof(
        &call("down-volumes", "plan-2"),
        Some(&KEY),
        HERE,
        None,
        false,
    );
    let why = check(&c, ActionKind::DestructiveStack, &after, Some(PERSON)).unwrap_err();
    assert!(why.contains("started by hand"), "{why}");
}

#[test]
fn with_the_gate_off_a_launched_runner_still_needs_the_launch_mac() {
    let gate = Gate::on();
    gate.turn_off();
    let c = launched(&gate);
    let body = call("down-volumes", "plan-1");
    assert!(check(&c, ActionKind::DestructiveStack, &body, Some(PERSON)).is_err());
    let wrong_key = with_proof(&body, Some(&[1; 32]), HERE, None, false);
    assert!(check(&c, ActionKind::DestructiveStack, &wrong_key, Some(PERSON)).is_err());
    let ok = with_proof(&body, Some(&KEY), HERE, None, false);
    check(&c, ActionKind::DestructiveStack, &ok, Some(PERSON)).unwrap();
}

#[test]
fn a_wiped_gate_state_locks_every_gated_runner_call() {
    let gate = Gate::on();
    let c = launched(&gate);
    let body = proven(
        &gate,
        &call("down-volumes", "plan-1"),
        ActionKind::DestructiveStack,
    );
    gate.wipe();
    let why = check(&c, ActionKind::DestructiveStack, &body, Some(PERSON)).unwrap_err();
    assert!(why.contains("not set up"), "{why}");
}

#[test]
fn a_touch_window_reaches_only_one_off_actions_through_the_app_that_launched_the_runner() {
    let gate = Gate::on();
    let c = launched(&gate);
    // The touch that opened the window, on another action.
    let opener_body = call("down-volumes", "plan-0");
    let opener = gate.approve(
        ActionKind::DestructiveStack,
        &proof::call_target(MANIFEST, &opener_body),
        &proof::call_hash(&opener_body),
    );
    let body = call("resume:s1", "plan-1");
    let windowed = with_proof(&body, Some(&KEY), HERE, Some(opener.clone()), true);
    // The window is off in the signed settings: refused.
    assert!(check(&c, ActionKind::DestructiveStack, &windowed, Some(PERSON)).is_err());
    gate.set_window(5);
    let opener = gate.approve(
        ActionKind::DestructiveStack,
        &proof::call_target(MANIFEST, &opener_body),
        &proof::call_hash(&opener_body),
    );
    let windowed = with_proof(&body, Some(&KEY), HERE, Some(opener.clone()), true);
    check(&c, ActionKind::DestructiveStack, &windowed, Some(PERSON)).unwrap();
    // Never for an acknowledgement: its record keeps its own approval.
    let ack = with_proof(
        &call("data-safety-ack", "f1"),
        Some(&KEY),
        HERE,
        Some(opener.clone()),
        true,
    );
    assert!(check(&c, ActionKind::AckDataSafety, &ack, Some(PERSON)).is_err());
    // Never on a runner started by hand.
    let hand = by_hand(&gate);
    let windowed = with_proof(&body, None, HERE, Some(opener.clone()), true);
    assert!(check(&hand, ActionKind::DestructiveStack, &windowed, Some(PERSON)).is_err());
    // Not with a touch older than the window.
    let t = now();
    let mut old = Grant::new(
        ActionKind::DestructiveStack,
        &proof::call_target(MANIFEST, &opener_body),
        &proof::call_hash(&opener_body),
        SCOPE_ONCE,
        Some(t - 6 * 60 + 120),
    )
    .unwrap();
    old.created = t - 6 * 60;
    let stale = with_proof(&body, Some(&KEY), HERE, Some(gate.sign(old)), true);
    assert!(check(&c, ActionKind::DestructiveStack, &stale, Some(PERSON)).is_err());
}

// ----------------------------------------------------------------- records

/// The records' gate: the approvals check is installed once per process, so
/// these tests take turns and point it at their own gate.
struct RecordGate {
    current: Arc<Mutex<Option<Arc<Gate>>>>,
    turn: Mutex<()>,
}

fn record_gate() -> &'static RecordGate {
    static RG: OnceLock<RecordGate> = OnceLock::new();
    RG.get_or_init(|| {
        let current: Arc<Mutex<Option<Arc<Gate>>>> = Arc::new(Mutex::new(None));
        let read = current.clone();
        let reader = chappa_stack::person::GateReader::from_fn(test_roots(), move || {
            Ok(read
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|g| g.log.lock().unwrap().clone()))
        })
        .with_admin_policy(Box::new(|| false));
        stack_core::approvals::install(Arc::new(RunnerApprovals::new(Arc::new(reader)))).unwrap();
        RecordGate {
            current,
            turn: Mutex::new(()),
        }
    })
}

/// Take a turn with `gate` as the gate the records are judged by.
fn judged_by(gate: &Arc<Gate>) -> MutexGuard<'static, ()> {
    let rg = record_gate();
    let turn = rg.turn.lock().unwrap_or_else(|p| p.into_inner());
    *rg.current.lock().unwrap() = Some(gate.clone());
    turn
}

/// The approval the runner keeps for an acknowledgement of `lines`, made
/// with the person's touch on `gate`.
fn approval(gate: &Gate, id: &str, kind: ActionKind, lines: Vec<String>) -> RecordApproval {
    let call = call(id, &covers_fingerprint(&lines));
    let grant = gate.approve(
        kind,
        &proof::call_target(MANIFEST, &call),
        &proof::call_hash(&call),
    );
    RecordApproval {
        grant: serde_json::to_value(grant).unwrap(),
        call,
        covers: lines,
    }
}

fn secret_finding() -> Finding {
    Finding {
        rule: "github-pat".into(),
        location: Location::Source {
            file: ".env".into(),
            line: Some(1),
            commit: None,
        },
        count: 1,
        severity: Severity::Bad,
    }
}

#[test]
fn a_baseline_entry_without_the_persons_approval_suppresses_nothing() {
    let gate = Arc::new(Gate::on());
    let _turn = judged_by(&gate);
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(".env"), "TOKEN=fixture\n").unwrap();
    let store = GateStore::new(tmp.path().join("gate")).project(&project);
    let lines = TreeLines::new(&project);
    let f = secret_finding();

    // Written as a record without an approval: suppresses nothing.
    let mut plain = Baseline::default();
    plain.acknowledge(std::slice::from_ref(&f), &lines, PERSON, "fixture", "t");
    plain.save(&store).unwrap();
    assert!(!Baseline::load(&store).unwrap().contains(&f, &lines));

    // Through the person's approval of exactly that line: suppresses it.
    let covers = Baseline::cover_lines(std::slice::from_ref(&f), &lines);
    let a = approval(&gate, "secret-scan-ack", ActionKind::AckSecretScan, covers);
    let mut approved = Baseline::default();
    approved.acknowledge_approved(
        std::slice::from_ref(&f),
        &lines,
        PERSON,
        "fixture",
        "t",
        Some(a),
    );
    approved.save(&store).unwrap();
    assert!(Baseline::load(&store).unwrap().contains(&f, &lines));

    // Another secret on the line, with the entry's line hash rewritten to
    // match it: the approval does not list that line, so nothing.
    fs::write(project.join(".env"), "TOKEN=other-secret\n").unwrap();
    let mut raw: Value = store.read(Scope::Project, BASELINE).unwrap().unwrap();
    raw[0]["LineHash"] = json!(stack_core::safety::secrets::line_hash(
        ".env:github-pat:1",
        b"TOKEN=other-secret"
    ));
    store.write(Scope::Project, BASELINE, &raw).unwrap();
    assert!(!Baseline::load(&store).unwrap().contains(&f, &lines));

    // An approval whose grant was signed for other lines does not stretch.
    fs::write(project.join(".env"), "TOKEN=fixture\n").unwrap();
    let other = approval(
        &gate,
        "secret-scan-ack",
        ActionKind::AckSecretScan,
        vec!["finding\tother:r:1\t00".into()],
    );
    let mut widened = other.clone();
    widened.covers = Baseline::cover_lines(std::slice::from_ref(&f), &lines);
    let mut b = Baseline::default();
    b.acknowledge_approved(
        std::slice::from_ref(&f),
        &lines,
        PERSON,
        "x",
        "t",
        Some(widened),
    );
    b.save(&store).unwrap();
    assert!(!Baseline::load(&store).unwrap().contains(&f, &lines));
}

#[test]
fn a_record_approval_counts_only_while_its_key_signs_for_the_gate() {
    let gate = Arc::new(Gate::on());
    let _turn = judged_by(&gate);
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(".env"), "TOKEN=fixture\n").unwrap();
    let store = GateStore::new(tmp.path().join("gate")).project(&project);
    let lines = TreeLines::new(&project);
    let f = secret_finding();
    let covers = Baseline::cover_lines(std::slice::from_ref(&f), &lines);
    // Signed by a key of another gate (not registered here): nothing.
    let stranger = Gate::on();
    let a = approval(
        &stranger,
        "secret-scan-ack",
        ActionKind::AckSecretScan,
        covers,
    );
    let mut b = Baseline::default();
    b.acknowledge_approved(std::slice::from_ref(&f), &lines, PERSON, "x", "t", Some(a));
    b.save(&store).unwrap();
    assert!(!Baseline::load(&store).unwrap().contains(&f, &lines));
    // A wiped gate: no record counts, approved or not.
    gate.wipe();
    let mut plain = Baseline::default();
    plain.acknowledge(std::slice::from_ref(&f), &lines, PERSON, "x", "t");
    plain.save(&store).unwrap();
    assert!(!Baseline::load(&store).unwrap().contains(&f, &lines));
}

#[test]
fn with_the_gate_turned_off_records_count_as_written() {
    let gate = Arc::new(Gate::on());
    gate.turn_off();
    let _turn = judged_by(&gate);
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(".env"), "TOKEN=fixture\n").unwrap();
    let store = GateStore::new(tmp.path().join("gate")).project(&project);
    let lines = TreeLines::new(&project);
    let f = secret_finding();
    let mut plain = Baseline::default();
    plain.acknowledge(std::slice::from_ref(&f), &lines, PERSON, "x", "t");
    plain.save(&store).unwrap();
    assert!(Baseline::load(&store).unwrap().contains(&f, &lines));
    let v = verdict();
    assert!(ack_clears(&acknowledge(&v, PERSON, "x", "t"), &v));
}

fn verdict() -> DataVerdict {
    DataVerdict {
        clean: false,
        findings: vec![Finding {
            rule: "card-number".into(),
            location: Location::Data {
                table: "payments".into(),
                column: "card".into(),
            },
            count: 1,
            severity: Severity::Bad,
        }],
        marker: MarkerVerdict::NotDefined,
        sample: SampleStatus::Scanned,
        rules_hash: Some("rules-1".into()),
        scanned_values: 1,
        truncated_values: 0,
    }
}

#[test]
fn a_data_safety_acknowledgement_without_the_persons_approval_clears_nothing() {
    let gate = Arc::new(Gate::on());
    let _turn = judged_by(&gate);
    let v = verdict();
    // Written without an approval.
    assert!(!ack_clears(&acknowledge(&v, PERSON, "x", "t"), &v));
    // With the person's approval of this component's verdict.
    let a = approval(
        &gate,
        "data-safety-ack",
        ActionKind::AckDataSafety,
        approval_lines("db", &v),
    );
    let ack = acknowledge_approved(&v, "db", PERSON, "x", "t", Some(a.clone()));
    assert!(ack_clears(&ack, &v));
    // Moved onto another component, or with an approval of another kind.
    let moved = acknowledge_approved(&v, "cache", PERSON, "x", "t", Some(a));
    assert!(!ack_clears(&moved, &v));
    let wrong_kind = approval(
        &gate,
        "data-safety-ack",
        ActionKind::DestructiveStack,
        approval_lines("db", &v),
    );
    let wrong = acknowledge_approved(&v, "db", PERSON, "x", "t", Some(wrong_kind));
    assert!(!ack_clears(&wrong, &v));
}

/// The runner reads the administrator's allowance for a Windows Hello key
/// without hardware proof on every view, as the app does: a gate whose
/// only key is one reads as on while the policy allows it and as locked
/// once it is gone.
#[test]
fn the_runner_counts_a_hello_key_without_hardware_proof_only_under_the_admin_policy() {
    use person_gate::proof::GateView;
    use std::sync::atomic::{AtomicBool, Ordering};
    let auth =
        person_gate::soft::SoftAuthenticator::new(person_gate::soft::Mode::HelloSelfAttestation);
    let (log, _) = person_gate::ops::setup(
        &auth,
        &test_roots().with_unattested_platform(true),
        "hello",
        person_gate::authenticator::Attachment::Platform,
        person_gate::state::Settings::default(),
    )
    .unwrap();
    let allowed = Arc::new(AtomicBool::new(true));
    let flag = allowed.clone();
    let reader =
        chappa_stack::person::GateReader::from_fn(test_roots(), move || Ok(Some(log.clone())))
            .with_admin_policy(Box::new(|| false))
            .with_unattested_policy(Box::new(move || flag.load(Ordering::SeqCst)));
    assert!(matches!(reader.view(), GateView::On(s) if s.has_unattested_key()));
    allowed.store(false, Ordering::SeqCst);
    assert!(matches!(reader.view(), GateView::Locked(_)));
}
