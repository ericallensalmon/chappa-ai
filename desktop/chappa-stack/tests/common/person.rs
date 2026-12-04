//! The person's side of gated calls, for the tests: a gate set up with the
//! software authenticator, the launch key a test runner holds, and proofs
//! made the way the app makes them.

use std::sync::{Arc, Mutex, OnceLock};

use chappa_stack::person::{GateReader, PersonCheck};
use chappa_stack::server::{manifest_id, Source};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::{ActionKind, Grant, SCOPE_ONCE};
use person_gate::proof::{self, PersonProof, PROOF_FIELD};
use person_gate::soft::{test_roots, Mode, SoftAuthenticator};
use person_gate::state::{GateLog, Settings, VerifiedState};
use serde_json::Value;

/// The actor every signed call names.
pub const PERSON: &str = "human:tester";

/// A gate: its log (kept in memory, swappable), the key that signs for it.
pub struct Gate {
    pub auth: SoftAuthenticator,
    pub log: Arc<Mutex<Option<GateLog>>>,
    pub state: Mutex<VerifiedState>,
}

impl Gate {
    /// A gate that is on, with one security key.
    pub fn on() -> Gate {
        let auth = SoftAuthenticator::new(Mode::SecurityKey);
        let (log, state) = person_gate::ops::setup(
            &auth,
            &test_roots(),
            "test key",
            Attachment::Any,
            Settings::default(),
        )
        .expect("the test gate sets up");
        Gate {
            auth,
            log: Arc::new(Mutex::new(Some(log))),
            state: Mutex::new(state),
        }
    }

    /// A reader of this gate's stored log, as a runner reads it.
    pub fn reader(&self) -> GateReader {
        let log = self.log.clone();
        GateReader::from_fn(test_roots(), move || {
            Ok(log.lock().unwrap_or_else(|p| p.into_inner()).clone())
        })
        .with_admin_policy(Box::new(|| false))
        .with_unattested_policy(Box::new(|| false))
    }

    /// The person's touch: a one-off grant of `kind` on `target` for
    /// exactly `hash`, signed by the registered key.
    pub fn approve(
        &self,
        kind: ActionKind,
        target: &str,
        hash: &str,
    ) -> person_gate::grant::SignedGrant {
        let grant = Grant::new(
            kind,
            target,
            hash,
            SCOPE_ONCE,
            Some(person_gate::now_secs() + 120),
        )
        .unwrap();
        let state = self.state.lock().unwrap().clone();
        person_gate::ops::approve(&self.auth as &dyn Authenticator, &state, grant, |_| 0)
            .expect("the test key approves")
            .0
    }

    /// The key's signature over any `grant`, unchecked (for grants the
    /// app would never make: expired, kept, too long).
    pub fn sign(&self, grant: Grant) -> person_gate::grant::SignedGrant {
        use person_gate::authenticator::{client_data, AssertRequest, Ceremony};
        let state = self.state.lock().unwrap().clone();
        let assertion = self
            .auth
            .assert(&AssertRequest {
                client_data_json: client_data(Ceremony::Get, &grant.challenge()),
                allow: state.credential_ids(),
                timeout_ms: 1000,
                user_verification: person_gate::verify::Verification::Required,
            })
            .unwrap();
        person_gate::grant::SignedGrant { grant, assertion }
    }

    /// Change the gate's signed state (a touch of the registered key).
    pub fn change(&self, body: person_gate::state::StateBody) {
        let log = self.log.lock().unwrap().clone().expect("a gate to change");
        let (log, state) = person_gate::ops::change(
            &self.auth as &dyn Authenticator,
            &test_roots(),
            &log,
            body,
            Attachment::Any,
        )
        .expect("the change is signed");
        *self.log.lock().unwrap() = Some(log);
        *self.state.lock().unwrap() = state;
    }

    /// Turn the gate off (a signed "off").
    pub fn turn_off(&self) {
        let state = self.state.lock().unwrap().clone();
        self.change(person_gate::ops::turned_off(&state));
    }

    /// Set the touch window, in minutes.
    pub fn set_window(&self, minutes: u32) {
        let mut body = self.state.lock().unwrap().body.clone();
        body.settings.touch_window_minutes = minutes;
        self.change(body);
    }

    /// Forget the gate's state (as if it were wiped).
    pub fn wipe(&self) {
        *self.log.lock().unwrap() = None;
    }
}

/// The one gate every runner `common::source` builds reads.
pub fn shared_gate() -> &'static Gate {
    static GATE: OnceLock<Gate> = OnceLock::new();
    GATE.get_or_init(Gate::on)
}

/// The launch key every runner `common::source` builds holds.
pub const LAUNCH_KEY: [u8; 32] = [0x5a; 32];

/// A runner's check as the app launched it: the shared gate, the launch
/// key.
pub fn launched_check() -> PersonCheck {
    PersonCheck::new(Arc::new(shared_gate().reader()), Some(LAUNCH_KEY))
}

/// The kind of approval a call to a runner needs, if any: by id, and for
/// workflow actions made by a person.
pub fn kind_of(body: &Value) -> Option<ActionKind> {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("");
    proof::runner_action_kind(id)
        .or_else(|| proof::is_workflow_action(id).then_some(ActionKind::PersonMove))
}

/// `body` with the proof the app would attach for `src` after the person's
/// touch on `gate`, keyed with `key` (none: a runner started by hand).
pub fn prove_with(
    gate: Option<&Gate>,
    key: Option<&[u8; 32]>,
    src: &Source,
    stack: &str,
    body: &Value,
) -> Value {
    let Some(kind) = kind_of(body) else {
        return body.clone();
    };
    let id = body.get("id").and_then(Value::as_str).unwrap_or("");
    let hash = proof::call_hash(body);
    let nonce = proof::new_nonce().unwrap();
    let p = PersonProof {
        mac: key.map(|k| proof::launch_mac(k, id, &hash, &nonce, &src.addr)),
        grant: gate.map(|g| g.approve(kind, &proof::call_target(&manifest_id(stack), body), &hash)),
        window: false,
        nonce,
    };
    let mut out = body.clone();
    out[PROOF_FIELD] = serde_json::to_value(p).unwrap();
    out
}

/// The stack a source serves (the configured one, else what its project
/// defines).
pub fn stack_of(src: &Source) -> String {
    src.manifest()["source"]["id"]
        .as_str()
        .and_then(|s| s.strip_prefix("stack:"))
        .unwrap_or("unknown")
        .to_string()
}

/// `body` signed the way the app signs a call the person approved, for a
/// runner `common::source` built.
pub fn signed(src: &Source, body: &Value) -> Value {
    prove_with(
        Some(shared_gate()),
        Some(&LAUNCH_KEY),
        src,
        &stack_of(src),
        body,
    )
}
