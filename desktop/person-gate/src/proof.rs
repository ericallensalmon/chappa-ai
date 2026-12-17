//! The person's proof to the stack runner.
//!
//! The stack runner refuses acknowledgements, destructive actions and the
//! workflow moves only a person may make unless the call carries a proof
//! that the person approved exactly that call. Two independent parts, both
//! checked by the runner:
//!
//! - **the signed grant** the app's gate produced for this call (the
//!   person's touch): a [`SignedGrant`] of the action's kind, over the
//!   [`call_hash`] of the call, scoped to this one action and expiring
//!   within minutes. The runner reads the gate's state itself (the app's
//!   gate storage) and verifies the grant against the keys registered
//!   there, so it needs nothing the app could be talked into handing out.
//!   It works whether the app launched the runner or the person started it
//!   by hand.
//! - **the launch MAC**: an HMAC over the action id, the call hash, a
//!   nonce and the runner's address, keyed by a secret the app generated
//!   when it launched this runner and handed over an inherited pipe. It
//!   says the call came through the app that launched the runner, not from
//!   anything else that reached its port.
//!
//! Nonces (the proof's and the grant's) are single-use; grants expire.
//!
//! The same module carries the checks of approvals kept inside records
//! (acknowledged findings): [`check_record_grant`].

use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::grant::{verify_grant, ActionKind, SignedGrant, SCOPE_ONCE};
use crate::roots::Roots;
use crate::state::{verify_log, GateLog, VerifiedState};
use crate::{hex, random_bytes, tagged_hash, GateError};

/// The body field a gated runner call carries its proof in.
pub const PROOF_FIELD: &str = "personProof";
/// The body field the app sets once the person confirmed; not part of what
/// is approved (the approval comes before it is set).
pub const CONFIRMED_FIELD: &str = "confirmed";
/// The longest a one-off approval may be valid for, from its creation.
pub const MAX_ONCE_SECS: u64 = 300;
/// The record name of the gate's state in the app's own gate storage.
pub const STATE_RECORD: &str = "touch-gate";

/// The approval a runner action needs, judged by its id whatever the
/// source, so nothing can rename its way past it: acknowledging findings,
/// removing data volumes, restoring a saved state over data.
pub fn runner_action_kind(action_id: &str) -> Option<ActionKind> {
    const DESTRUCTIVE_PREFIXES: [&str; 6] = [
        "resume:",
        "resume-no-save:",
        "resume-tips:",
        "resume-tips-no-save:",
        "resume-exact:",
        "resume-exact-no-save:",
    ];
    match action_id {
        "data-safety-ack" => Some(ActionKind::AckDataSafety),
        "secret-scan-ack" => Some(ActionKind::AckSecretScan),
        // One file's findings: an acknowledgement like the whole list.
        id if id.starts_with("secret-scan-ack:") => Some(ActionKind::AckSecretScan),
        "down-volumes" => Some(ActionKind::DestructiveStack),
        id if DESTRUCTIVE_PREFIXES.iter().any(|p| id.starts_with(p)) => {
            Some(ActionKind::DestructiveStack)
        }
        _ => None,
    }
}

/// Whether an open touch window may cover an action of `kind` (the app
/// holds the window; the runner checks the touch that opened it): one-off
/// actions that keep no record of their approval, never an acknowledgement
/// (its record keeps the approval of exactly what it covers), a kept
/// decision or a change of the gate.
pub fn window_may_cover(kind: ActionKind) -> bool {
    matches!(kind, ActionKind::DestructiveStack | ActionKind::PersonMove)
}

/// Whether `action_id` is a workflow action (a move, an approval of a
/// waiting move, sending one back). Which of them need a person depends on
/// the workflow; the runner says so when one does.
pub fn is_workflow_action(action_id: &str) -> bool {
    action_id == "move"
        || action_id.starts_with("move:")
        || action_id == "approve"
        || action_id == "send-back"
}

/// The text a call is approved as: `body` without the confirmation flag
/// and the proof, object keys sorted at every level, numbers and strings
/// as JSON writes them.
pub fn canonical_call(body: &Value) -> Vec<u8> {
    let mut v = body.clone();
    if let Some(map) = v.as_object_mut() {
        map.remove(CONFIRMED_FIELD);
        map.remove(PROOF_FIELD);
    }
    let mut out = Vec::new();
    canonical(&v, &mut out);
    out
}

fn canonical(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push(b'{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                out.extend(
                    serde_json::to_string(k)
                        .expect("a string serializes")
                        .as_bytes(),
                );
                out.push(b':');
                canonical(&map[k], out);
            }
            out.push(b'}');
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                canonical(item, out);
            }
            out.push(b']');
        }
        other => out.extend(
            serde_json::to_string(other)
                .expect("a scalar serializes")
                .as_bytes(),
        ),
    }
}

/// The content hash a runner call is approved under: hex of a tagged hash
/// of [`canonical_call`]. The app computes it over the call it is about to
/// send, the runner over the call it received.
pub fn call_hash(body: &Value) -> String {
    hex(&tagged_hash("runner-call", &[&canonical_call(body)]))
}

/// The approval target of a runner call: the source's manifest id, the
/// view and the row key, as the app names them.
pub fn call_target(manifest_id: &str, body: &Value) -> String {
    let view = body
        .pointer("/target/view")
        .and_then(Value::as_str)
        .unwrap_or("environment");
    let key = body
        .pointer("/target/key")
        .and_then(Value::as_str)
        .unwrap_or("");
    format!("{manifest_id}/{view}/{key}")
}

/// The proof a gated call carries in [`PROOF_FIELD`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PersonProof {
    /// Random, single-use.
    pub nonce: String,
    /// The launch MAC; absent for a runner the app did not launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    /// The person's approval; absent while the gate is off or an
    /// administrator turned it off for the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<SignedGrant>,
    /// The grant is not this call's own approval but the touch that opened
    /// the app's touch window (see [`check_window_grant`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub window: bool,
}

/// A fresh nonce.
pub fn new_nonce() -> Result<String, GateError> {
    Ok(hex(&random_bytes()?[..16]))
}

/// A fresh per-runner key.
pub fn new_launch_key() -> Result<[u8; 32], GateError> {
    random_bytes()
}

fn mac_message(action_id: &str, call_hash: &str, nonce: &str, instance: &str) -> Vec<u8> {
    let mut msg = Vec::new();
    for part in [
        "chappa person proof v1",
        action_id,
        call_hash,
        nonce,
        instance,
    ] {
        msg.extend((part.len() as u64).to_be_bytes());
        msg.extend(part.as_bytes());
    }
    msg
}

/// `HMAC-SHA256(key, action id ‖ call hash ‖ nonce ‖ instance)`, hex. The
/// call hash stands for the fingerprint: it covers the plan or findings
/// fingerprint and everything else in the call (target, inputs, note).
/// `instance` is the runner's own address, as the app connects to it.
pub fn launch_mac(
    key: &[u8; 32],
    action_id: &str,
    call_hash: &str,
    nonce: &str,
    instance: &str,
) -> String {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hex(hmac::sign(&k, &mac_message(action_id, call_hash, nonce, instance)).as_ref())
}

/// Whether `mac` is [`launch_mac`] of these parts (constant time).
pub fn launch_mac_matches(
    key: &[u8; 32],
    action_id: &str,
    call_hash: &str,
    nonce: &str,
    instance: &str,
    mac: &str,
) -> bool {
    let Some(tag) = unhex(mac) else {
        return false;
    };
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::verify(
        &k,
        &mac_message(action_id, call_hash, nonce, instance),
        &tag,
    )
    .is_ok()
}

/// Lower-case hex to bytes.
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2)
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

/// What a launched runner reads from its inherited pipe: its bearer token
/// and the key its person proofs are MACed with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LaunchSecrets {
    /// 64 lowercase hex characters.
    pub token: String,
    /// 64 lowercase hex characters.
    pub proof_key: String,
}

impl LaunchSecrets {
    pub fn proof_key_bytes(&self) -> Option<[u8; 32]> {
        unhex(&self.proof_key)?.try_into().ok()
    }
}

/// The gate as a reader of its stored state sees it.
#[derive(Debug, Clone)]
pub enum GateView {
    /// The machine-wide policy an administrator wrote is in force.
    Unprotected,
    /// A signed "off": the person turned the gate off.
    Off(VerifiedState),
    On(VerifiedState),
    /// No valid signed state: every gated action is locked.
    Locked(String),
}

/// The gate's state from what is stored: the administrator's policy
/// first, then the signed log; anything that is not a valid signed log is
/// locked, never off.
pub fn gate_view(
    unprotected: bool,
    log: Result<Option<GateLog>, String>,
    roots: &Roots,
) -> GateView {
    if unprotected {
        return GateView::Unprotected;
    }
    let log = match log {
        Ok(Some(log)) => log,
        Ok(None) => return GateView::Locked("no security key is set up".into()),
        Err(e) => return GateView::Locked(format!("the gate's state is not usable: {e}")),
    };
    match verify_log(&log, roots, None) {
        Ok(s) if s.body.enabled => GateView::On(s),
        Ok(s) => GateView::Off(s),
        Err(e) => GateView::Locked(format!("the gate's state is not valid: {e}")),
    }
}

/// Check the signed grant a runner call carries: the approval of `kind` on
/// `target` for exactly `call_hash`, one-off, valid now and for no longer
/// than [`MAX_ONCE_SECS`], signed by a key registered now over the grant's
/// own hash. The caller checks the grant's nonce was not used before.
pub fn check_call_grant(
    state: &VerifiedState,
    sg: &SignedGrant,
    kind: ActionKind,
    target: &str,
    call_hash: &str,
    now: u64,
) -> Result<(), GateError> {
    let g = &sg.grant;
    if !g.covers(kind, target, call_hash) {
        return Err(GateError::refused(
            "the approval is for another action, target or call",
        ));
    }
    if g.scope != SCOPE_ONCE {
        return Err(GateError::refused(
            "the approval is not a one-off approval of this call",
        ));
    }
    let Some(expiry) = g.expiry else {
        return Err(GateError::refused("the approval has no expiry"));
    };
    if expiry < g.created || expiry - g.created > MAX_ONCE_SECS || g.created > now + 60 {
        return Err(GateError::refused("the approval's lifetime is not valid"));
    }
    verify_grant(state, sg, now).map(|_| ())
}

/// Check the touch that opened the app's touch window, offered for an
/// action of `kind` the window may cover ([`window_may_cover`]): the
/// person's signed settings allow a window, the touch is no older than
/// that window, and it is signed by a key registered now over its own
/// grant (of any action but a change of the gate). The window lives in the
/// app; this is the part of it the runner can check, and only the app's
/// launch MAC says the app applied its own rules (started in its window,
/// window still open).
pub fn check_window_grant(
    state: &VerifiedState,
    sg: &SignedGrant,
    kind: ActionKind,
    now: u64,
) -> Result<(), GateError> {
    if !window_may_cover(kind) {
        return Err(GateError::refused(
            "a touch window does not cover this action",
        ));
    }
    let minutes = state.body.settings.touch_window_minutes;
    if minutes == 0 {
        return Err(GateError::refused("the touch window is off"));
    }
    if sg.grant.kind == ActionKind::ChangeGate {
        return Err(GateError::refused("a change of the gate opens no window"));
    }
    let created = sg.grant.created;
    if created > now + 60 || now > created + u64::from(minutes) * 60 {
        return Err(GateError::refused("the touch window has closed"));
    }
    // The touch must be good enough for the action it covers as well as for
    // the one it approved.
    let need = state
        .verification_for(kind)
        .max(state.verification_for(sg.grant.kind));
    state
        .verify_assertion(&sg.assertion, &sg.grant.challenge(), 0, need)
        .map(|_| ())
}

/// Check an approval kept inside a record (an acknowledgement): signed by a
/// key registered now (and accepted under the current settings), of `kind`,
/// over exactly `content_hash`. Its expiry limited when it could be used to
/// make the record, not how long the record lasts, so it is not checked
/// again here; removing the key that signed it (or turning the gate on
/// afresh) ends what it approved.
pub fn check_record_grant(
    state: &VerifiedState,
    sg: &SignedGrant,
    kind: ActionKind,
    content_hash: &str,
) -> Result<(), GateError> {
    if sg.grant.kind != kind || sg.grant.content_hash != content_hash {
        return Err(GateError::refused(
            "the approval is for another action or content",
        ));
    }
    state
        .verify_assertion(
            &sg.assertion,
            &sg.grant.challenge(),
            0,
            state.verification_for(kind),
        )
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_call_hash_ignores_key_order_the_flag_and_the_proof() {
        let a = json!({"id": "x", "target": {"view": "environment", "key": "db"}, "params": {"fingerprint": "f", "b": [1, 2]}});
        let b = json!({"params": {"b": [1, 2], "fingerprint": "f"}, "confirmed": true, "target": {"key": "db", "view": "environment"}, "id": "x", "personProof": {"nonce": "n"}});
        assert_eq!(call_hash(&a), call_hash(&b));
        let c = json!({"id": "x", "target": {"view": "environment", "key": "db"}, "params": {"fingerprint": "g", "b": [1, 2]}});
        assert_ne!(call_hash(&a), call_hash(&c));
        let d = json!({"id": "x", "target": {"view": "environment", "key": "db"}, "params": {"fingerprint": "f", "b": [2, 1]}});
        assert_ne!(call_hash(&a), call_hash(&d));
    }

    #[test]
    fn the_launch_mac_binds_every_part() {
        let key = [7u8; 32];
        let mac = launch_mac(&key, "down-volumes", "h", "n", "127.0.0.1:1");
        assert!(launch_mac_matches(
            &key,
            "down-volumes",
            "h",
            "n",
            "127.0.0.1:1",
            &mac
        ));
        assert!(!launch_mac_matches(
            &key,
            "data-safety-ack",
            "h",
            "n",
            "127.0.0.1:1",
            &mac
        ));
        assert!(!launch_mac_matches(
            &key,
            "down-volumes",
            "h2",
            "n",
            "127.0.0.1:1",
            &mac
        ));
        assert!(!launch_mac_matches(
            &key,
            "down-volumes",
            "h",
            "n2",
            "127.0.0.1:1",
            &mac
        ));
        assert!(!launch_mac_matches(
            &key,
            "down-volumes",
            "h",
            "n",
            "127.0.0.1:2",
            &mac
        ));
        assert!(!launch_mac_matches(
            &[8u8; 32],
            "down-volumes",
            "h",
            "n",
            "127.0.0.1:1",
            &mac
        ));
        assert!(!launch_mac_matches(
            &key,
            "down-volumes",
            "h",
            "n",
            "127.0.0.1:1",
            "zz"
        ));
    }

    #[test]
    fn runner_actions_are_gated_by_id() {
        assert_eq!(
            runner_action_kind("data-safety-ack"),
            Some(ActionKind::AckDataSafety)
        );
        assert_eq!(
            runner_action_kind("secret-scan-ack"),
            Some(ActionKind::AckSecretScan)
        );
        assert_eq!(
            runner_action_kind("secret-scan-ack:0123abcd"),
            Some(ActionKind::AckSecretScan),
            "a one-file acknowledgement needs the person like the whole one"
        );
        assert_eq!(
            runner_action_kind("down-volumes"),
            Some(ActionKind::DestructiveStack)
        );
        assert_eq!(
            runner_action_kind("resume-exact:s1"),
            Some(ActionKind::DestructiveStack)
        );
        assert_eq!(runner_action_kind("down"), None);
        assert!(is_workflow_action("move:review"));
        assert!(is_workflow_action("approve"));
        assert!(!is_workflow_action("up"));
    }
}
