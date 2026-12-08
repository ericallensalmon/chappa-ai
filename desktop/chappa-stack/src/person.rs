//! The person's proof, as the runner checks it.
//!
//! Acknowledging findings (`secret-scan-ack`, `data-safety-ack`), removing
//! data volumes (`down-volumes`), restoring a saved state over data
//! (`resume…:`) and the workflow moves only a person may make each need a
//! proof that the person approved exactly that call
//! ([`person_gate::proof`]). The runner checks it itself before anything
//! happens, and refuses with `403` when it is missing or does not hold:
//!
//! - the actor must be a person (`X-Chappa-Actor: human:…`), even with a
//!   valid proof, so the audit trail never names anyone else for it;
//! - **gate on**: the proof carries a signed grant of the action's kind,
//!   over this call's hash, for this runner's target, one-off and fresh;
//!   it is verified against the keys in the gate's own signed state, read
//!   from the app's gate storage here, not taken from the caller. Its nonce
//!   is used once;
//! - **launched by the app**: the proof also carries the launch MAC over
//!   the action, the call hash, the proof's nonce and this runner's address,
//!   keyed by the secret the app handed over the inherited pipe at launch.
//!   The proof's nonce is used once;
//! - **gate off, or an administrator turned it off for the machine**: no
//!   grant exists; a runner the app launched still needs the MAC. A runner
//!   started by hand cannot tell the app from anything else that holds its
//!   token file, so it refuses these actions until the gate is on;
//! - **gate not set up** (or its state not valid): refused, like the app.
//!
//! [`RunnerApprovals`] is the same reading of the gate for the records that
//! open gates (see [`stack_core::approvals`]), installed by `main`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use person_gate::grant::{ActionKind, SignedGrant};
use person_gate::proof::{
    self, call_hash, call_target, check_call_grant, check_record_grant, gate_view, GateView,
    PersonProof, PROOF_FIELD,
};
use person_gate::roots::Roots;
use person_gate::state::GateLog;
use serde_json::Value;
use stack_core::gate_store::{GateProject, GateStore, Scope};

/// How long a used nonce is remembered: past every grant's expiry.
const NONCE_MEMORY_SECS: u64 = proof::MAX_ONCE_SECS + 120;

/// The kind of refusal a missing or failing proof gets.
pub const PROOF_KIND: &str = "person-proof-required";

type LogReader = Box<dyn Fn() -> Result<Option<GateLog>, String> + Send + Sync>;

/// The gate's state as this process reads it from the app's gate storage.
pub struct GateReader {
    roots: Roots,
    read_log: LogReader,
    unprotected: Box<dyn Fn() -> bool + Send + Sync>,
    /// Whether the machine-wide policy allows Windows Hello keys without
    /// hardware proof; asked on every view, like `unprotected`.
    unattested: Box<dyn Fn() -> bool + Send + Sync>,
}

impl GateReader {
    /// The gate in `store` (the app's own records), checked against
    /// `roots`, with the machine-wide policy read the way the app reads it.
    pub fn new(roots: Roots, store: GateProject) -> GateReader {
        GateReader {
            roots,
            read_log: Box::new(move || {
                store
                    .read::<GateLog>(Scope::Project, proof::STATE_RECORD)
                    .map_err(|e| e.to_string())
            }),
            unprotected: Box::new(stack_core::admin_policy::machine_unprotected),
            unattested: Box::new(stack_core::admin_policy::machine_allows_unattested_platform_key),
        }
    }

    /// The gate in this process's installed gate storage, with the roots
    /// the app on this platform trusts.
    pub fn installed() -> GateReader {
        match GateStore::installed() {
            Ok(store) => GateReader::new(Roots::for_this_platform(), store.app()),
            Err(e) => {
                let why = e.to_string();
                GateReader {
                    roots: Roots::none(),
                    read_log: Box::new(move || Err(why.clone())),
                    unprotected: Box::new(stack_core::admin_policy::machine_unprotected),
                    unattested: Box::new(
                        stack_core::admin_policy::machine_allows_unattested_platform_key,
                    ),
                }
            }
        }
    }

    /// A reader over any source of the stored log (tests keep theirs in
    /// memory).
    pub fn from_fn(
        roots: Roots,
        read_log: impl Fn() -> Result<Option<GateLog>, String> + Send + Sync + 'static,
    ) -> GateReader {
        GateReader {
            roots,
            read_log: Box::new(read_log),
            unprotected: Box::new(stack_core::admin_policy::machine_unprotected),
            unattested: Box::new(stack_core::admin_policy::machine_allows_unattested_platform_key),
        }
    }

    /// Where the machine-wide policy is asked (tests put a stand-in here).
    pub fn with_admin_policy(mut self, unprotected: Box<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.unprotected = unprotected;
        self
    }

    /// Where the policy's allowance for Windows Hello keys without hardware
    /// proof is asked (tests put a stand-in here).
    pub fn with_unattested_policy(mut self, allowed: Box<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.unattested = allowed;
        self
    }

    /// The gate now. Never cached: a state written in between is read, and
    /// so is the administrator's policy.
    pub fn view(&self) -> GateView {
        let roots = self
            .roots
            .clone()
            .with_unattested_platform((self.unattested)());
        gate_view((self.unprotected)(), (self.read_log)(), &roots)
    }
}

/// The checks of one runner: its gate reader, its launch key (`None`:
/// started by hand), the nonces it has seen.
pub struct PersonCheck {
    gate: Arc<GateReader>,
    launch_key: Option<[u8; 32]>,
    seen: Mutex<HashMap<String, u64>>,
}

/// What a gated call proved: the person's signed grant, when the gate
/// asked for one (kept with the record the call makes).
#[derive(Debug, Clone, Default)]
pub struct Proven {
    pub grant: Option<SignedGrant>,
}

impl Proven {
    /// The approval a record keeps: the grant, the call it covers and the
    /// lines the call's fingerprint was over. `None` without a grant.
    pub fn approval(
        &self,
        body: &Value,
        lines: Vec<String>,
    ) -> Option<stack_core::approvals::RecordApproval> {
        let grant = serde_json::to_value(self.grant.as_ref()?).ok()?;
        let mut call = body.clone();
        if let Some(map) = call.as_object_mut() {
            map.remove(PROOF_FIELD);
            map.remove(proof::CONFIRMED_FIELD);
        }
        Some(stack_core::approvals::RecordApproval {
            grant,
            call,
            covers: lines,
        })
    }
}

/// A refusal: status, kind, message.
pub type Refusal = (u16, &'static str, String);

fn refuse(why: impl Into<String>) -> Refusal {
    (403, PROOF_KIND, why.into())
}

impl PersonCheck {
    pub fn new(gate: Arc<GateReader>, launch_key: Option<[u8; 32]>) -> PersonCheck {
        PersonCheck {
            gate,
            launch_key,
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Whether the app launched this runner (it holds a launch key).
    pub fn launched(&self) -> bool {
        self.launch_key.is_some()
    }

    pub fn gate(&self) -> &GateReader {
        &self.gate
    }

    /// Use `nonce` once: false when it was seen before.
    fn first_use(&self, nonce: &str, now: u64) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        seen.retain(|_, until| *until > now);
        if seen.contains_key(nonce) {
            return false;
        }
        seen.insert(nonce.to_owned(), now + NONCE_MEMORY_SECS);
        true
    }

    /// Check the proof `body` carries for the action `action_id` of `kind`,
    /// made by `actor`, on this runner (`manifest_id`, reached at
    /// `instance`). `Ok` names the grant to keep with the record it makes.
    #[allow(clippy::too_many_arguments)]
    pub fn check(
        &self,
        kind: ActionKind,
        action_id: &str,
        body: &Value,
        actor: Option<&str>,
        manifest_id: &str,
        instance: &str,
        now: u64,
    ) -> Result<Proven, Refusal> {
        let actor = actor.unwrap_or("");
        // An agent's ask for a stack action that lets agents ask is the one
        // call made for someone else: the person's approval below is what
        // lets it run.
        let for_an_agent = kind == ActionKind::AgentStackAction;
        if !for_an_agent && !stack_core::workflow::is_human(actor) {
            return Err(refuse(format!(
                "only a person may {}; the call came from {}",
                kind.verb().to_lowercase(),
                if actor.is_empty() {
                    "no named actor"
                } else {
                    actor
                }
            )));
        }
        let Some(raw) = body.get(PROOF_FIELD) else {
            return Err(refuse(format!(
                "{} needs the person's approval, and the call carries none",
                kind.verb()
            )));
        };
        let proof: PersonProof = serde_json::from_value(raw.clone())
            .map_err(|e| refuse(format!("the person's approval is not readable: {e}")))?;
        let hash = call_hash(body);
        // The launch MAC first: it is cheap, and it says the call came
        // through the app that launched this runner.
        if let Some(key) = &self.launch_key {
            let Some(mac) = &proof.mac else {
                return Err(refuse(
                    "the call did not come through the app that launched this runner",
                ));
            };
            if !proof::launch_mac_matches(key, action_id, &hash, &proof.nonce, instance, mac) {
                return Err(refuse(
                    "the approval was made for another action, call or runner",
                ));
            }
        }
        let grant = match self.gate.view() {
            GateView::Locked(why) => {
                return Err(refuse(format!(
                    "the security-key gate is not set up ({why}); this action is locked"
                )))
            }
            GateView::Unprotected | GateView::Off(_) => {
                if !self.launched() {
                    return Err(refuse(
                        "this runner was started by hand, so it cannot tell the app from anything else holding its token: acknowledgements, destructive actions and person-only moves need the security-key gate on",
                    ));
                }
                None
            }
            GateView::On(state) if proof.window => {
                // The touch that opened the app's window: only through the
                // app that launched this runner (its MAC was checked above),
                // and kept with no record.
                let Some(sg) = proof.grant.clone() else {
                    return Err(refuse("the touch window's approval is missing"));
                };
                if !self.launched() {
                    return Err(refuse(
                        "a touch window does not reach a runner started by hand; touch the key for this action",
                    ));
                }
                proof::check_window_grant(&state, &sg, kind, now)
                    .map_err(|e| refuse(format!("the touch window does not cover this: {e}")))?;
                None
            }
            GateView::On(state) => {
                let Some(sg) = proof.grant.clone() else {
                    return Err(refuse(format!(
                        "{} needs a touch of the person's security key",
                        kind.verb()
                    )));
                };
                check_call_grant(
                    &state,
                    &sg,
                    kind,
                    &call_target(manifest_id, body),
                    &hash,
                    now,
                )
                .map_err(|e| refuse(format!("the person's approval does not hold: {e}")))?;
                if !self.first_use(&format!("g:{}", sg.grant.nonce), now) {
                    return Err(refuse("that approval was used already"));
                }
                Some(sg)
            }
        };
        if self.launched() && !self.first_use(&format!("p:{}", proof.nonce), now) {
            return Err(refuse("that approval was used already"));
        }
        Ok(Proven { grant })
    }
}

/// The most a launch pipe is read for.
const LAUNCH_PIPE_CAP: u64 = 4096;

/// Read what the app handed this runner over the inherited pipe named by
/// `number` (a descriptor on Unix, a handle on Windows; see
/// [`stack_core::child_env::LAUNCH_PIPE_ENV`]): its bearer token and its
/// proof key. The pipe is read to its end and closed, so nothing this
/// runner starts later inherits it.
pub fn read_launch_pipe(number: &str) -> Result<proof::LaunchSecrets, String> {
    use std::io::Read;
    let n: u64 = number
        .trim()
        .parse()
        .map_err(|_| format!("the launch pipe `{number}` is not a number"))?;
    let file = open_inherited(n)?;
    let mut text = String::new();
    file.take(LAUNCH_PIPE_CAP)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read the launch pipe: {e}"))?;
    let secrets: proof::LaunchSecrets = serde_json::from_str(text.trim())
        .map_err(|e| format!("the launch pipe did not carry the launch secrets: {e}"))?;
    crate::identity::Token::parse(&secrets.token)
        .map_err(|e| format!("the launch pipe's token: {e}"))?;
    if secrets.proof_key_bytes().is_none() {
        return Err("the launch pipe's proof key is not 64 hex characters".into());
    }
    Ok(secrets)
}

#[cfg(unix)]
fn open_inherited(n: u64) -> Result<std::fs::File, String> {
    use std::os::fd::FromRawFd;
    let fd = i32::try_from(n).map_err(|_| "the launch pipe number is out of range".to_string())?;
    // 0–2 are the terminal; anything else is what the app inherited to us.
    if fd < 3 {
        return Err("the launch pipe cannot be a standard stream".into());
    }
    // SAFETY: the app passes the number of a descriptor it left open for
    // this process alone; it is owned from here and closed when dropped.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

#[cfg(windows)]
fn open_inherited(n: u64) -> Result<std::fs::File, String> {
    use std::os::windows::io::FromRawHandle;
    if n == 0 || n == u64::MAX {
        return Err("the launch pipe handle is not valid".into());
    }
    // SAFETY: the app passes the value of the pipe handle it let this
    // process inherit (and nothing else); it is owned from here and closed
    // when dropped.
    Ok(unsafe { std::fs::File::from_raw_handle(n as usize as std::os::windows::io::RawHandle) })
}

#[cfg(not(any(unix, windows)))]
fn open_inherited(_n: u64) -> Result<std::fs::File, String> {
    Err("a launch pipe is not supported on this platform".into())
}

/// The records that open gates, judged by the gate this runner reads: see
/// [`stack_core::approvals`].
pub struct RunnerApprovals {
    gate: Arc<GateReader>,
}

impl RunnerApprovals {
    pub fn new(gate: Arc<GateReader>) -> RunnerApprovals {
        RunnerApprovals { gate }
    }
}

fn kind_named(name: &str) -> Option<ActionKind> {
    ActionKind::ALL.into_iter().find(|k| k.as_str() == name)
}

impl stack_core::approvals::ApprovalCheck for RunnerApprovals {
    fn plain_records_count(&self) -> bool {
        matches!(self.gate.view(), GateView::Unprotected | GateView::Off(_))
    }

    fn approves(&self, kind: &str, grant: &Value, call: &Value) -> bool {
        let GateView::On(state) = self.gate.view() else {
            // Off or unprotected: records count as written; locked: none do.
            return self.plain_records_count();
        };
        let (Some(kind), Ok(sg)) = (
            kind_named(kind),
            serde_json::from_value::<SignedGrant>(grant.clone()),
        ) else {
            return false;
        };
        check_record_grant(&state, &sg, kind, &call_hash(call)).is_ok()
    }
}
