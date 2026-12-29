//! The physical-confirmation gate in the app: who may approve, what is
//! approved, and the one place every gated action asks.
//!
//! An agent running unsandboxed as the person can read the app's token,
//! edit its stores and click through its window. It cannot touch a
//! security key or pass the system's own confirmation (Windows Hello, Touch
//! ID). So the
//! highest-impact actions — trusting a project, stack or source,
//! acknowledging secret-scan or data-safety findings, removing data
//! volumes or restoring over data, widening a tool's agent arguments,
//! changing this gate — need an assertion by an authenticator the person
//! registered. The checks themselves are in the `person-gate` crate; this
//! module keeps the state, the waiting list and the touch window.
//!
//! States: *setup required* (no valid signed state — missing, hand-edited,
//! unsigned, or signed by a dropped key — or no authenticator on this
//! machine at all: every gated action is locked, never open), *on*, *off*
//! (a signed "off": the person turned it off with a touch; gated actions
//! behave as before and Settings says since when), *unprotected* (an
//! administrator wrote the machine-wide policy, see
//! `stack_core::admin_policy`: gated actions behave as before and the
//! window says so on a banner). Nothing a same-user process writes into
//! the app's config or data can produce "off" or "unprotected": the first
//! needs a key's signature, the second a file only an administrator can
//! write, re-read on every state read.
//!
//! The same policy file can also allow a Windows Hello key that comes with
//! self attestation only (current Windows gives no hardware proof for
//! Hello keys made through WebAuthn). Such a key counts only while that
//! line is honoured, read fresh on every state read; while one counts,
//! Settings and the window say so on a permanent line.
//!
//! The flow of a gated action: the action calls [`TouchGate::require`].
//! With a valid approval it goes ahead. Otherwise the request lands in the
//! waiting list and the call fails with [`TOUCH_REQUIRED`] and the
//! request's id. The system dialog opens only from [`TouchGate::approve`],
//! which only the app's own window calls: for an action the person started
//! there, right after the in-app text naming it; for anything else (a
//! request that did not come from the app's window), only once the person
//! pressed Approve on its entry in the waiting list. Nothing a caller of
//! the control API does opens the dialog by itself, so a passive gesture
//! (Hello face recognition) is never asked for out of the blue.
//!
//! Residual, stated plainly in Settings: a same-user agent that can
//! synthesise clicks can press Approve, and then a passive Hello gesture
//! approves; only "Require a security key" closes that. A per-user install
//! can be replaced, and a same-user process can inject into the app.
//!
//! [`TouchGate::verify_person_approval`] is the one function that turns a
//! touch into a checked approval of one action. The stack runner checks
//! the person's approval itself: [`TouchGate::require_signed`] hands out
//! the signed grant a gated runner call carries (see
//! `person_gate::proof`), and [`AppApprovals`] judges the approvals kept
//! in the records that open gates by the same signed state.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::{verify_grant, ActionKind, Grant, SignedGrant, SCOPE_KEPT, SCOPE_ONCE};
use person_gate::ops::{self, OpError};
use person_gate::roots::Roots;
use person_gate::state::{
    verify_log, GateLog, PinPolicy, StateBody, VerifiedState, MAX_TOUCH_WINDOW_MINUTES,
};
use person_gate::verify::Verification;
use serde::{Deserialize, Serialize};
use stack_core::gate_store::{GateProject, Scope};

/// How a gated call that needs a touch fails: this, then the request as
/// JSON (`{id, kind, verb, target, description}`). The webview matches it,
/// shows the request and calls `gate_approve` with the id.
pub const TOUCH_REQUIRED: &str = "touch-required:";
/// How a gated call fails while the gate is not set up.
pub const LOCKED: &str = "Set up confirmation of protected actions to trust projects (Settings > Security). Until then this action is locked.";
/// Why the gate stays locked on a machine with no authenticator at all.
pub const NO_AUTHENTICATOR: &str = "No security key or built-in authenticator is available on this machine, so gated actions stay locked. An administrator can turn the gate off for this machine (Settings > Security shows how).";
/// What the window shows while the machine-wide policy is in force.
pub const UNPROTECTED: &str =
    "Unprotected — an administrator turned off the security-key gate on this machine";
/// What Settings and the window show while a key without hardware proof
/// counts.
pub const UNATTESTED_ALLOWED: &str =
    "A Windows Hello key without hardware proof is allowed by an administrator on this machine";
/// Windows' in-app text while the system dialog is open, when either kind
/// of key could answer (or none is known yet: setting up). The system's
/// own prompt takes a moment to appear, and a key touched before it
/// listens types a one-time code into whatever window has focus, so the
/// text says to wait for it first.
const WINDOWS_PROMPT: &str =
    "Wait for the Windows Security prompt, then touch your security key or confirm with Windows Hello";
const MACOS_PROMPT: &str = "Confirm with Touch ID or your password";
const KEY_PROMPT: &str = "Touch your security key";
/// The in-app text while the system dialog is open, before anything is
/// known about the registered keys ([`prompt_for`] names only the keys that
/// can answer).
#[cfg(windows)]
pub const TOUCH_PROMPT: &str = WINDOWS_PROMPT;
#[cfg(target_os = "macos")]
pub const TOUCH_PROMPT: &str = MACOS_PROMPT;
#[cfg(not(any(windows, target_os = "macos")))]
pub const TOUCH_PROMPT: &str = KEY_PROMPT;
/// This platform's name for the status (the window words its copy by it).
#[cfg(windows)]
pub const PLATFORM: &str = "windows";
#[cfg(target_os = "macos")]
pub const PLATFORM: &str = "macos";
#[cfg(target_os = "linux")]
pub const PLATFORM: &str = "linux";
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub const PLATFORM: &str = "other";
/// Which kinds of key can answer an approval now: the registered keys that
/// count and that the settings accept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Answerers {
    pub security_key: bool,
    /// Windows Hello or Touch ID.
    pub platform: bool,
}

impl Answerers {
    pub fn of(state: &VerifiedState) -> Answerers {
        let mut who = Answerers::default();
        for k in state.keys.iter().filter(|k| state.accepts(&k.key)) {
            match k.key.kind {
                person_gate::attest::KeyKind::SecurityKey => who.security_key = true,
                person_gate::attest::KeyKind::Platform => who.platform = true,
            }
        }
        who
    }
}

/// The in-app text while the system dialog is open, on `platform` (as
/// [`PLATFORM`] names it). On Windows it names only what can answer: a
/// person whose gate takes security keys only is not told to look for a
/// Windows Hello prompt that will never come, and the other way round.
/// `pin`: the approval asks for user verification, so a security key also
/// wants its PIN (Windows Hello always verifies, so its wording stays).
/// The PIN comes before the touch, the order the system asks for them.
/// With no key known (setting up, or none counts) the general wording.
/// macOS and Linux each have one kind of authenticator and keep their own
/// wording (on Linux the app asks the key itself, so the request already
/// waits when the text shows).
pub fn prompt_for(platform: &str, who: Answerers, pin: bool) -> String {
    match platform {
        "windows" => {
            let key = if pin {
                "Wait for the Windows Security prompt, then enter your security key's PIN and touch it"
            } else {
                "Wait for the Windows Security prompt, then touch your security key"
            };
            match (who.security_key, who.platform) {
                (true, false) => key.to_owned(),
                (false, true) => "Confirm with Windows Hello when its prompt appears".to_owned(),
                (true, true) if pin => format!("{key}, or confirm with Windows Hello"),
                _ => WINDOWS_PROMPT.to_owned(),
            }
        }
        "macos" => MACOS_PROMPT.to_owned(),
        _ => KEY_PROMPT.to_owned(),
    }
}

/// Text from outside the app (a manifest's label, a tool's name) as a
/// prompt for the person's key shows it: every character that would not
/// show as itself made visible ([`stack_core::trust::visible`]: a line
/// break, a right-to-left override or a zero-width character must not
/// reshape the sentence the person approves), and a quote or backslash
/// escaped, so a name cannot close its quotes and write the rest of the
/// sentence itself.
pub fn prompt_part(text: &str) -> String {
    stack_core::trust::visible(&text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// This platform's prompt for an approval that needs `need` under `state`.
fn prompt_in(state: &VerifiedState, need: Verification) -> String {
    prompt_for(
        PLATFORM,
        Answerers::of(state),
        need == Verification::Required,
    )
}

/// How long a one-off approval waits for its action to run.
pub const ONCE_TTL: Duration = Duration::from_secs(120);
/// The countdown before disabling the gate, removing a key or changing
/// the security-key requirement takes effect, after the touch.
pub const HOLD: Duration = Duration::from_secs(5);

/// The record names in the app's gate storage.
const STATE_RECORD: &str = "touch-gate";
const COUNTERS_RECORD: &str = "touch-gate-counters";
const GRANTS: &str = "touch-grants";

/// Who asked for a gated action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requester {
    /// An action started in the app's own window.
    Window,
    /// Anything else: a caller of the control API, an agent, a script.
    /// Named in the waiting list.
    Other { who: String },
}

impl Requester {
    fn label(&self) -> String {
        match self {
            Requester::Window => "you, in the app".to_owned(),
            Requester::Other { who } => who.clone(),
        }
    }
}

/// One request in the waiting list.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDto {
    pub id: String,
    pub kind: ActionKind,
    pub verb: String,
    pub target: String,
    pub description: String,
    pub requester: String,
    /// Not started in the app's window: it waits for Approve.
    pub waits_for_approve: bool,
    pub age_secs: u64,
    /// The in-app text while the system dialog for this request is open:
    /// what can answer it, and whether a security key wants its PIN.
    pub prompt: String,
}

struct Pending {
    id: String,
    kind: ActionKind,
    target: String,
    content_hash: String,
    description: String,
    prompt: String,
    requester: Requester,
    created: Instant,
    /// Kept as a signed grant in the gate storage once approved (a
    /// decision the app re-reads), or held for its one action.
    kept: bool,
}

impl Pending {
    fn dto(&self) -> PendingDto {
        PendingDto {
            id: self.id.clone(),
            kind: self.kind,
            verb: self.kind.verb().to_owned(),
            target: self.target.clone(),
            description: self.description.clone(),
            requester: self.requester.label(),
            waits_for_approve: self.requester != Requester::Window,
            age_secs: self.created.elapsed().as_secs(),
            prompt: self.prompt.clone(),
        }
    }
}

/// Whether a kind is a decision the app keeps (a signed grant, re-checked
/// on every use) or an action that runs once.
pub fn is_kept(kind: ActionKind) -> bool {
    matches!(
        kind,
        ActionKind::TrustProject
            | ActionKind::TrustSource
            | ActionKind::TrustAgentFiles
            | ActionKind::AgentFilesSettings
            | ActionKind::AckSecretScan
            | ActionKind::ToolArgs
            | ActionKind::BrokerLoosen
            | ActionKind::AgentJobs
            | ActionKind::HostJob
            | ActionKind::JobMounts
            | ActionKind::JobRegistries
            | ActionKind::ModelEndpoints
            | ActionKind::ReviewerEndpoint
            | ActionKind::ReviewerPolicy
            | ActionKind::LanLinks
            | ActionKind::BrokerPlainHttp
            | ActionKind::AutomationActivate
            | ActionKind::AutomationAutoPost
            | ActionKind::DelegateRegister
    )
}

/// The gate's state as the app judges it.
#[derive(Debug, Clone)]
pub enum Mode {
    /// The machine-wide policy an administrator wrote is in force.
    Unprotected,
    SetupRequired(String),
    On(VerifiedState),
    Off(VerifiedState),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyDto {
    pub id: String,
    pub label: String,
    pub kind: person_gate::attest::KeyKind,
    pub added: u64,
    /// No hardware proof: counts only under the administrator's policy.
    pub unattested: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusDto {
    /// setup-required | on | off | unprotected
    pub state: &'static str,
    pub detail: Option<String>,
    pub authenticator: Option<String>,
    /// When the gate was turned on, or off (seconds since the epoch).
    pub since: Option<u64>,
    pub keys: Vec<KeyDto>,
    pub touch_window_minutes: u32,
    pub require_security_key: bool,
    /// Every approval asks for the key's PIN, not only security changes.
    pub pin_always: bool,
    /// Seconds left in an open touch window.
    pub window_secs_left: Option<u64>,
    pub pending: Vec<PendingDto>,
    /// windows | macos | linux | other.
    pub platform: &'static str,
    /// The in-app text while the system dialog is open for an everyday
    /// approval (each waiting request carries its own).
    pub prompt: String,
    /// The same for a change of the gate (keys, settings, off), which asks
    /// a security key for its PIN as well.
    pub change_prompt: String,
    /// The administrator's command that turns the gate off for this
    /// machine (shown, never run).
    pub admin_command: &'static str,
    /// Where that policy lives.
    pub policy_path: Option<String>,
    /// [`UNATTESTED_ALLOWED`] while a key without hardware proof counts.
    pub unattested_notice: Option<&'static str>,
    /// Registered keys that do not count now (a key without hardware proof
    /// once the administrator's policy that allowed it is gone).
    pub uncounted_keys: Vec<String>,
}

/// A request for one gated action.
#[derive(Debug, Clone)]
pub struct Action<'a> {
    pub kind: ActionKind,
    /// What it applies to (a project folder, a source key, a tool).
    pub target: &'a str,
    /// Exactly which content (a trust hash, a fingerprint).
    pub content_hash: &'a str,
    /// What the person reads in the waiting list and the touch prompt.
    pub description: &'a str,
}

#[derive(Default)]
struct Inner {
    /// The last verified state, with the log and the administrator's
    /// allowance it was verified under: either changing means re-checking.
    cache: Option<(GateLog, bool, VerifiedState)>,
    pending: Vec<Pending>,
    approvals: Vec<(SignedGrant, Instant)>,
    window_until: Option<Instant>,
    /// The approval whose touch opened the window: what a runner call the
    /// window covers carries as the person's recent touch.
    window_grant: Option<SignedGrant>,
    counters: Option<HashMap<String, u32>>,
    cancel_hold: bool,
}

type Listener = Box<dyn Fn(Option<&PendingDto>) + Send + Sync>;

/// The gate.
pub struct TouchGate {
    auth: Option<Arc<dyn Authenticator>>,
    roots: Roots,
    store: GateProject,
    inner: Mutex<Inner>,
    /// Told on every change; with the request when one that waits for
    /// Approve arrived (the app raises a notification for it).
    listener: Mutex<Option<Listener>>,
    /// Whether the machine-wide policy is in force; asked on every state
    /// read (never cached, so nothing can be planted in between).
    unprotected: Box<dyn Fn() -> bool + Send + Sync>,
    /// Whether the machine-wide policy allows Windows Hello keys without
    /// hardware proof; asked on every state read, like `unprotected`.
    unattested: Box<dyn Fn() -> bool + Send + Sync>,
}

/// The platform's authenticator, with each registration's attestation
/// format written to the log: what Windows answered is the one thing a
/// person whose key does not register cannot see. The backend's own notes
/// (which interface it used, why it fell back to another) go there too.
struct Logged(Arc<dyn Authenticator>);

impl Logged {
    /// The backend's notes (which interface it used, why it fell back):
    /// each a public fact, written at info.
    fn log_notes(&self) {
        for note in self.0.take_notes() {
            log::info!("gate authenticator: {note}");
        }
    }
}

impl Authenticator for Logged {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn register(
        &self,
        req: &person_gate::authenticator::RegisterRequest,
    ) -> Result<person_gate::authenticator::Registration, person_gate::authenticator::AuthError>
    {
        let reg = self.0.register(req);
        self.log_notes();
        let reg = reg?;
        match person_gate::attest::summary(&reg.attestation_object) {
            Some(s) => log::info!("gate registration attestation: {s}"),
            None => log::info!("gate registration attestation does not parse"),
        }
        Ok(reg)
    }

    fn assert(
        &self,
        req: &person_gate::authenticator::AssertRequest,
    ) -> Result<person_gate::authenticator::Assertion, person_gate::authenticator::AuthError> {
        let a = self.0.assert(req);
        self.log_notes();
        a
    }

    fn cancel(&self) {
        self.0.cancel()
    }

    fn take_notes(&self) -> Vec<String> {
        self.0.take_notes()
    }
}

static INSTALLED: OnceLock<Arc<TouchGate>> = OnceLock::new();

/// Set this process's gate. Once.
pub fn install(gate: Arc<TouchGate>) -> Result<(), String> {
    INSTALLED
        .set(gate)
        .map_err(|_| "the touch gate is already installed".to_owned())
}

/// The installed gate. `None` only before the app's setup installs one
/// (first thing at start-up, before any store loads) and in tests that do
/// not: gated actions then behave as before.
pub fn installed() -> Option<Arc<TouchGate>> {
    INSTALLED.get().cloned()
}

/// Whether a kept decision may be used: see [`TouchGate::granted`]. With
/// no gate installed (see [`installed`]): yes.
pub fn granted(kind: ActionKind, target: &str, content_hash: &str) -> bool {
    installed().is_none_or(|g| g.granted(kind, target, content_hash))
}

/// [`TouchGate::forget`] on the installed gate.
pub fn forget(kind: ActionKind, target: &str, content_hash: &str) {
    if let Some(g) = installed() {
        g.forget(kind, target, content_hash);
    }
}

/// [`TouchGate::record_grant_counts`] on the installed gate. With no gate
/// installed: yes, as [`granted`] says.
pub fn record_grant_counts(sg: &SignedGrant, kind: ActionKind, content_hash: &str) -> bool {
    installed().is_none_or(|g| g.record_grant_counts(sg, kind, content_hash))
}

/// [`TouchGate::require`] on the installed gate, for an action started in
/// the app's window. With no gate installed: allowed.
pub fn require(action: &Action<'_>) -> Result<(), String> {
    match installed() {
        Some(g) => g.require(action, &Requester::Window),
        None => Ok(()),
    }
}

/// [`TouchGate::require`] on the installed gate for `requester`. With no
/// gate installed: allowed.
pub fn require_as(action: &Action<'_>, requester: &Requester) -> Result<(), String> {
    match installed() {
        Some(g) => g.require(action, requester),
        None => Ok(()),
    }
}

/// The gate a source action needs, by its id: acknowledging a finding,
/// removing data volumes, restoring a saved state over data. Judged by id
/// whatever the source, so a source cannot rename its way past it; the
/// stack runner judges by the same list.
pub fn source_action_kind(action_id: &str) -> Option<ActionKind> {
    person_gate::proof::runner_action_kind(action_id)
}

/// [`TouchGate::require_signed`] on the installed gate. With no gate
/// installed: nobody signs (`Ok(None)`).
pub fn require_signed(
    action: &Action<'_>,
    requester: &Requester,
    kept: bool,
) -> Result<Option<(SignedGrant, bool)>, String> {
    match installed() {
        Some(g) => g.require_signed(action, requester, kept),
        None => Ok(None),
    }
}

/// The approvals kept in the records that open gates (acknowledged
/// findings), judged by this gate: while it is on, a record counts only
/// with a signed grant by a key registered now over exactly the call it
/// records; while it is off (or an administrator turned it off), records
/// count as written; while it is not set up, none do. See
/// `stack_core::approvals`.
pub struct AppApprovals(pub Arc<TouchGate>);

impl stack_core::approvals::ApprovalCheck for AppApprovals {
    fn plain_records_count(&self) -> bool {
        matches!(self.0.mode(), Mode::Unprotected | Mode::Off(_))
    }

    fn approves(&self, kind: &str, grant: &serde_json::Value, call: &serde_json::Value) -> bool {
        let state = match self.0.mode() {
            Mode::On(state) => state,
            Mode::Unprotected | Mode::Off(_) => return true,
            Mode::SetupRequired(_) => return false,
        };
        let Some(kind) = ActionKind::ALL.into_iter().find(|k| k.as_str() == kind) else {
            return false;
        };
        let Ok(sg) = serde_json::from_value::<SignedGrant>(grant.clone()) else {
            return false;
        };
        person_gate::proof::check_record_grant(
            &state,
            &sg,
            kind,
            &person_gate::proof::call_hash(call),
        )
        .is_ok()
    }
}

/// The folder a project's trust is granted for: its canonical path.
pub fn project_target(root: &std::path::Path) -> String {
    std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .display()
        .to_string()
}

fn now() -> u64 {
    person_gate::now_secs()
}

/// The record a kept grant for exactly this is stored under.
pub fn grant_name(kind: ActionKind, target: &str, content_hash: &str) -> String {
    let id = person_gate::tagged_hash(
        "grant-record",
        &[
            kind.as_str().as_bytes(),
            target.as_bytes(),
            content_hash.as_bytes(),
        ],
    );
    format!("{GRANTS}/g-{}", &person_gate::hex(&id)[..40])
}

fn op_error(e: OpError) -> String {
    match e {
        OpError::Authenticator(person_gate::authenticator::AuthError::Cancelled) => {
            "cancelled".to_owned()
        }
        other => other.to_string(),
    }
}

impl TouchGate {
    /// A gate over `store` (the app's own gate records) with the platform's
    /// authenticator (`None`: none on this machine; the gate stays locked
    /// unless an administrator turned it off).
    pub fn new(
        auth: Option<Arc<dyn Authenticator>>,
        roots: Roots,
        store: GateProject,
    ) -> TouchGate {
        TouchGate {
            auth: auth.map(|a| Arc::new(Logged(a)) as Arc<dyn Authenticator>),
            roots,
            store,
            inner: Mutex::new(Inner::default()),
            listener: Mutex::new(None),
            unprotected: Box::new(stack_core::admin_policy::machine_unprotected),
            unattested: Box::new(stack_core::admin_policy::machine_allows_unattested_platform_key),
        }
    }

    /// Where the policy's allowance for Windows Hello keys without hardware
    /// proof is asked (tests put a stand-in here; the default reads the
    /// administrator's file).
    pub fn with_unattested_policy(mut self, allowed: Box<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.unattested = allowed;
        self
    }

    /// The roots with the administrator's allowance as it is now.
    fn roots_now(&self) -> (Roots, bool) {
        let allowed = (self.unattested)();
        (
            self.roots.clone().with_unattested_platform(allowed),
            allowed,
        )
    }

    /// Where the machine-wide policy is asked (tests put a stand-in here;
    /// the default reads the administrator's file).
    pub fn with_admin_policy(mut self, unprotected: Box<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.unprotected = unprotected;
        self
    }

    pub fn set_listener(&self, listener: Listener) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = Some(listener);
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self, pending: Option<&PendingDto>) {
        if let Some(l) = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            l(pending);
        }
    }

    /// The gate's state now, from its stored log. Anything that is not a
    /// valid signed log reads as setup required.
    pub fn mode(&self) -> Mode {
        if (self.unprotected)() {
            return Mode::Unprotected;
        }
        if self.auth.is_none() {
            return Mode::SetupRequired(NO_AUTHENTICATOR.to_owned());
        }
        let log = match self.store.read::<GateLog>(Scope::Project, STATE_RECORD) {
            Ok(Some(log)) => log,
            Ok(None) => return Mode::SetupRequired("no security key is set up".into()),
            Err(e) => return Mode::SetupRequired(format!("the gate's state is not usable: {e}")),
        };
        let (roots, allowed) = self.roots_now();
        let cached = {
            let inner = self.inner();
            inner
                .cache
                .as_ref()
                .filter(|(l, a, _)| *l == log && *a == allowed)
                .map(|(_, _, s)| s.clone())
        };
        let state = match cached {
            Some(s) => s,
            None => match verify_log(&log, &roots, None) {
                Ok(s) => {
                    self.inner().cache = Some((log, allowed, s.clone()));
                    s
                }
                Err(e) => {
                    return Mode::SetupRequired(format!("the gate's state is not valid: {e}"))
                }
            },
        };
        if state.body.enabled {
            Mode::On(state)
        } else {
            Mode::Off(state)
        }
    }

    /// Whether a kept decision (`kind` on `target`, for exactly
    /// `content_hash`) may be used. Unprotected or off: yes (the plain
    /// record decides, as before). Setup required: no. On: only with a
    /// signed grant for exactly this that still verifies against a
    /// registered key; a plain allow flag anywhere else counts for nothing.
    pub fn granted(&self, kind: ActionKind, target: &str, content_hash: &str) -> bool {
        match self.mode() {
            Mode::Unprotected | Mode::Off(_) => true,
            Mode::SetupRequired(_) => false,
            Mode::On(state) => self.stored_grant(&state, kind, target, content_hash),
        }
    }

    /// Drop the kept grant for exactly this, if there is one: a decision
    /// the person took back needs the key again to be taken again.
    pub fn forget(&self, kind: ActionKind, target: &str, content_hash: &str) {
        let _ = self
            .store
            .remove(Scope::Project, &grant_name(kind, target, content_hash));
    }

    /// Whether a signed grant a record keeps (not this gate's own store)
    /// counts as the person's approval of `kind` over exactly
    /// `content_hash`. On: signed by a key registered now over exactly that
    /// (its expiry is not judged: the record keeps the approval of the one
    /// action it records). Unprotected or off: yes. Setup required: no.
    pub fn record_grant_counts(
        &self,
        sg: &SignedGrant,
        kind: ActionKind,
        content_hash: &str,
    ) -> bool {
        match self.mode() {
            Mode::Unprotected | Mode::Off(_) => true,
            Mode::SetupRequired(_) => false,
            Mode::On(state) => {
                person_gate::proof::check_record_grant(&state, sg, kind, content_hash).is_ok()
            }
        }
    }

    fn stored_grant(
        &self,
        state: &VerifiedState,
        kind: ActionKind,
        target: &str,
        content_hash: &str,
    ) -> bool {
        self.stored_grant_of(state, kind, target, content_hash)
            .is_some()
    }

    /// The kept grant for exactly this, when it still verifies.
    fn stored_grant_of(
        &self,
        state: &VerifiedState,
        kind: ActionKind,
        target: &str,
        content_hash: &str,
    ) -> Option<SignedGrant> {
        let name = grant_name(kind, target, content_hash);
        match self.store.read::<SignedGrant>(Scope::Project, &name) {
            Ok(Some(sg))
                if sg.grant.covers(kind, target, content_hash)
                    && sg.grant.scope == SCOPE_KEPT
                    && verify_grant(state, &sg, now()).is_ok() =>
            {
                Some(sg)
            }
            _ => None,
        }
    }

    /// The gate every gated action asks, before it acts. `Ok`: go ahead.
    /// Otherwise the error says why: locked (not set up), or
    /// [`TOUCH_REQUIRED`] with the waiting request.
    pub fn require(&self, action: &Action<'_>, requester: &Requester) -> Result<(), String> {
        self.require_signed(action, requester, is_kept(action.kind))
            .map(|_| ())
    }

    /// [`TouchGate::require`], handing out what the person signed: for a
    /// call the stack runner checks itself. `kept`: the approval is kept as
    /// a signed grant (re-read later), else it is held for this one action.
    /// `Ok(None)`: the gate is off (or an administrator turned it off), so
    /// nobody signs. `Ok(Some((grant, false)))`: the approval of exactly
    /// this action. `Ok(Some((grant, true)))`: an open touch window covers
    /// it, and the grant is the one whose touch opened the window.
    pub fn require_signed(
        &self,
        action: &Action<'_>,
        requester: &Requester,
        kept: bool,
    ) -> Result<Option<(SignedGrant, bool)>, String> {
        let state = match self.mode() {
            Mode::Unprotected | Mode::Off(_) => return Ok(None),
            Mode::SetupRequired(_) => return Err(LOCKED.to_owned()),
            Mode::On(state) => state,
        };
        if kept {
            if let Some(sg) =
                self.stored_grant_of(&state, action.kind, action.target, action.content_hash)
            {
                return Ok(Some((sg, false)));
            }
        }
        {
            let mut inner = self.inner();
            let now_i = Instant::now();
            inner
                .approvals
                .retain(|(_, at)| now_i.duration_since(*at) < ONCE_TTL);
            if let Some(i) = inner.approvals.iter().position(|(sg, _)| {
                sg.grant
                    .covers(action.kind, action.target, action.content_hash)
            }) {
                let (sg, _) = inner.approvals.remove(i);
                return Ok(Some((sg, false)));
            }
            // An open window covers one-off actions the person starts in the
            // app, never a change of the gate, never a kept decision (that
            // needs a signature of its own), never an acknowledgement (its
            // record keeps the approval of exactly what it covers) and never
            // a request from outside the window. The stack runner applies
            // the same rule to the touch that opened the window.
            let window_open = inner.window_until.is_some_and(|u| now_i < u);
            if window_open
                && !kept
                && person_gate::proof::window_may_cover(action.kind)
                && *requester == Requester::Window
            {
                if let Some(sg) = inner.window_grant.clone() {
                    return Ok(Some((sg, true)));
                }
            }
        }
        let prompt = prompt_in(&state, state.verification_for(action.kind));
        let dto = self.add_pending(action, requester, kept, prompt)?;
        Err(format!(
            "{TOUCH_REQUIRED}{}",
            serde_json::to_string(&dto).unwrap_or_default()
        ))
    }

    fn add_pending(
        &self,
        action: &Action<'_>,
        requester: &Requester,
        kept: bool,
        prompt: String,
    ) -> Result<PendingDto, String> {
        let id = person_gate::hex(&person_gate::random_bytes().map_err(|e| e.to_string())?[..12]);
        let pending = Pending {
            id,
            kind: action.kind,
            target: action.target.to_owned(),
            content_hash: action.content_hash.to_owned(),
            description: action.description.to_owned(),
            prompt,
            requester: requester.clone(),
            created: Instant::now(),
            kept,
        };
        let dto = pending.dto();
        {
            let mut inner = self.inner();
            // One entry per action: asking again replaces the older entry.
            inner.pending.retain(|p| {
                !(p.kind == pending.kind
                    && p.target == pending.target
                    && p.content_hash == pending.content_hash)
            });
            inner.pending.push(pending);
        }
        self.changed(dto.waits_for_approve.then_some(&dto));
        Ok(dto)
    }

    /// The waiting list.
    pub fn pending(&self) -> Vec<PendingDto> {
        self.inner().pending.iter().map(Pending::dto).collect()
    }

    /// Drop a waiting request.
    pub fn dismiss(&self, id: &str) {
        self.inner().pending.retain(|p| p.id != id);
        self.changed(None);
    }

    /// The person approves the waiting request `id`: the system dialog
    /// opens now (and only from here), the assertion is checked, and the
    /// approval is kept (a signed grant) or held for its one action.
    /// Only the app's window calls this.
    pub fn approve(&self, id: &str) -> Result<(), String> {
        let (kind, target, hash, kept) = {
            let inner = self.inner();
            let p = inner
                .pending
                .iter()
                .find(|p| p.id == id)
                .ok_or("that request is no longer waiting")?;
            (p.kind, p.target.clone(), p.content_hash.clone(), p.kept)
        };
        let signed = self.verify_person_approval_as(kind, &target, &hash, kept)?;
        {
            let mut inner = self.inner();
            inner.pending.retain(|p| p.id != id);
            if !kept {
                inner.approvals.push((signed.clone(), Instant::now()));
            }
        }
        if kept {
            self.store
                .write(Scope::Project, &grant_name(kind, &target, &hash), &signed)
                .map_err(|e| e.to_string())?;
        }
        self.changed(None);
        Ok(())
    }

    /// Ask the person's authenticator to approve `kind` on `target` for
    /// exactly `content_hash`, and check the answer: signed by a key
    /// registered now (and accepted under the security-key setting), over
    /// this approval's own hash, with a person present, the counter moving
    /// forward. The returned signed grant is the person's proof for this
    /// one action; nothing else produces one.
    pub fn verify_person_approval(
        &self,
        kind: ActionKind,
        target: &str,
        content_hash: &str,
    ) -> Result<SignedGrant, String> {
        self.verify_person_approval_as(kind, target, content_hash, is_kept(kind))
    }

    /// [`TouchGate::verify_person_approval`], kept (no expiry) or one-off
    /// (expiring after [`ONCE_TTL`]) as `kept` says.
    pub fn verify_person_approval_as(
        &self,
        kind: ActionKind,
        target: &str,
        content_hash: &str,
        kept: bool,
    ) -> Result<SignedGrant, String> {
        let auth = self.auth.clone().ok_or(NO_AUTHENTICATOR)?;
        let state = match self.mode() {
            Mode::On(s) => s,
            Mode::SetupRequired(_) => return Err(LOCKED.to_owned()),
            _ => return Err("the gate is not on".to_owned()),
        };
        let scope = if kept { SCOPE_KEPT } else { SCOPE_ONCE };
        let expiry = (!kept).then(|| now() + ONCE_TTL.as_secs());
        let grant =
            Grant::new(kind, target, content_hash, scope, expiry).map_err(|e| e.to_string())?;
        let counters = self.counters();
        let (signed, asserted) = ops::approve(auth.as_ref(), &state, grant, |id| {
            counters
                .get(&person_gate::b64::encode(id))
                .copied()
                .unwrap_or(0)
        })
        .map_err(op_error)?;
        self.note_counter(&signed.assertion.credential_id, asserted.sign_count);
        let minutes = state.body.settings.touch_window_minutes;
        if minutes > 0 && kind != ActionKind::ChangeGate {
            let mut inner = self.inner();
            inner.window_until =
                Some(Instant::now() + Duration::from_secs(u64::from(minutes) * 60));
            inner.window_grant = Some(signed.clone());
        }
        Ok(signed)
    }

    /// Close an open touch window now.
    pub fn close_window(&self) {
        {
            let mut inner = self.inner();
            inner.window_until = None;
            inner.window_grant = None;
        }
        self.changed(None);
    }

    /// Cancel the open system dialog and a running hold.
    pub fn cancel(&self) {
        self.inner().cancel_hold = true;
        if let Some(a) = &self.auth {
            a.cancel();
        }
    }

    fn counters(&self) -> HashMap<String, u32> {
        let mut inner = self.inner();
        if inner.counters.is_none() {
            // Unsigned: lowering it only weakens the clone check, it never
            // opens a gate.
            inner.counters = Some(
                self.store
                    .read(Scope::Project, COUNTERS_RECORD)
                    .ok()
                    .flatten()
                    .unwrap_or_default(),
            );
        }
        inner.counters.clone().unwrap_or_default()
    }

    fn note_counter(&self, id: &[u8], count: u32) {
        if count == 0 {
            return;
        }
        let snapshot = {
            let mut inner = self.inner();
            let map = inner.counters.get_or_insert_with(HashMap::new);
            map.insert(person_gate::b64::encode(id), count);
            map.clone()
        };
        let _ = self.store.write(Scope::Project, COUNTERS_RECORD, &snapshot);
    }

    /// Settings' view.
    pub fn status(&self) -> StatusDto {
        let mode = self.mode();
        let (state, detail, body, keys) = match &mode {
            Mode::Unprotected => ("unprotected", Some(UNPROTECTED.to_owned()), None, vec![]),
            Mode::SetupRequired(why) => ("setup-required", Some(why.clone()), None, vec![]),
            Mode::On(s) | Mode::Off(s) => (
                if s.body.enabled { "on" } else { "off" },
                None,
                Some(s.body.clone()),
                s.keys
                    .iter()
                    .map(|k| KeyDto {
                        id: person_gate::b64::encode(&k.key.credential_id),
                        label: k.label.clone(),
                        kind: k.key.kind,
                        added: k.added,
                        unattested: !k.attestation.is_hardware(),
                    })
                    .collect(),
            ),
        };
        let (unattested_notice, uncounted_keys) = match &mode {
            Mode::On(s) | Mode::Off(s) => (
                s.has_unattested_key().then_some(UNATTESTED_ALLOWED),
                s.uncounted.clone(),
            ),
            _ => (None, Vec::new()),
        };
        // Named by the keys that can answer only while the gate is on: off,
        // turning it on again registers a key first, whatever was there.
        let (prompt, change_prompt) = match &mode {
            Mode::On(s) => (
                prompt_in(
                    s,
                    if s.body.settings.pin == PinPolicy::Always {
                        Verification::Required
                    } else {
                        Verification::Presence
                    },
                ),
                prompt_in(s, Verification::Required),
            ),
            _ => (TOUCH_PROMPT.to_owned(), TOUCH_PROMPT.to_owned()),
        };
        let window_secs_left = {
            let inner = self.inner();
            inner
                .window_until
                .and_then(|u| u.checked_duration_since(Instant::now()))
                .map(|d| d.as_secs().max(1))
        };
        StatusDto {
            state,
            detail,
            authenticator: self.auth.as_ref().map(|a| a.name().to_owned()),
            since: body.as_ref().map(|b| b.since),
            keys,
            touch_window_minutes: body
                .as_ref()
                .map(|b| b.settings.touch_window_minutes)
                .unwrap_or(0),
            require_security_key: body
                .as_ref()
                .is_some_and(|b| b.settings.require_security_key),
            pin_always: body
                .as_ref()
                .is_some_and(|b| b.settings.pin == PinPolicy::Always),
            window_secs_left: if matches!(mode, Mode::On(_)) {
                window_secs_left
            } else {
                None
            },
            pending: self.pending(),
            platform: PLATFORM,
            prompt,
            change_prompt,
            admin_command: stack_core::admin_policy::admin_command(),
            policy_path: stack_core::admin_policy::machine_policy_path()
                .map(|p| p.display().to_string()),
            unattested_notice,
            uncounted_keys,
        }
    }

    fn current_log(&self) -> Result<GateLog, String> {
        self.store
            .read::<GateLog>(Scope::Project, STATE_RECORD)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no security key is set up".to_owned())
    }

    fn write_log(&self, log: &GateLog) -> Result<(), String> {
        self.store
            .write(Scope::Project, STATE_RECORD, log)
            .map_err(|e| e.to_string())?;
        self.inner().cache = None;
        self.changed(None);
        Ok(())
    }

    /// First setup, or turning the gate on again after "off": one system
    /// prompt registers a key, and a fresh state replaces the old one. The
    /// old keys and every grant they signed are dropped.
    pub fn setup(&self, label: &str, attachment: Attachment) -> Result<(), String> {
        let auth = self.auth.clone().ok_or(NO_AUTHENTICATOR)?;
        match self.mode() {
            Mode::On(_) => return Err("the gate is already on; add a key instead".to_owned()),
            Mode::Unprotected => return Err(UNPROTECTED.to_owned()),
            _ => {}
        }
        let label = clean_label(label);
        let (roots, _) = self.roots_now();
        let (log, _) = ops::setup(
            auth.as_ref(),
            &roots,
            &label,
            attachment,
            Default::default(),
        )
        .map_err(op_error)?;
        self.write_log(&log)?;
        if let Ok(names) = self.store.list(Scope::Project, GRANTS) {
            for n in names {
                let _ = self.store.remove(Scope::Project, &format!("{GRANTS}/{n}"));
            }
        }
        let mut inner = self.inner();
        inner.approvals.clear();
        inner.window_until = None;
        Ok(())
    }

    fn change(&self, body: StateBody, attachment: Attachment, hold: bool) -> Result<(), String> {
        let auth = self.auth.clone().ok_or(NO_AUTHENTICATOR)?;
        let Mode::On(_) = self.mode() else {
            return Err("the gate is not on".to_owned());
        };
        let log = self.current_log()?;
        let (roots, _) = self.roots_now();
        let (next, _) =
            ops::change(auth.as_ref(), &roots, &log, body, attachment).map_err(op_error)?;
        if hold {
            self.hold()?;
        }
        // Another change may have landed during the touch or the hold.
        if self.current_log()? != log {
            return Err("the gate changed meanwhile; nothing was done".to_owned());
        }
        self.write_log(&next)
    }

    /// The countdown after the touch, before a high-impact change takes
    /// effect; [`TouchGate::cancel`] stops it.
    fn hold(&self) -> Result<(), String> {
        self.inner().cancel_hold = false;
        let until = Instant::now() + HOLD;
        while Instant::now() < until {
            if self.inner().cancel_hold {
                return Err("cancelled".to_owned());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if self.inner().cancel_hold {
            return Err("cancelled".to_owned());
        }
        Ok(())
    }

    fn on_state(&self) -> Result<VerifiedState, String> {
        match self.mode() {
            Mode::On(s) => Ok(s),
            _ => Err("the gate is not on".to_owned()),
        }
    }

    /// Add a key: the new key registers, then a registered key approves.
    pub fn add_key(&self, label: &str, attachment: Attachment) -> Result<(), String> {
        let state = self.on_state()?;
        self.change(
            ops::with_new_key(&state, &clean_label(label)),
            attachment,
            false,
        )
    }

    /// Remove a key: a registered key approves, then the hold.
    pub fn remove_key(&self, credential_id: &str) -> Result<(), String> {
        let state = self.on_state()?;
        let id = person_gate::b64::decode(credential_id)?;
        if state.key(&id).is_none() {
            return Err("no such key".to_owned());
        }
        if state.keys.len() == 1 {
            return Err("this is the only key: add another first, or turn the gate off".to_owned());
        }
        self.change(ops::without_key(&state, &id), Attachment::Any, true)
    }

    /// Change the settings: a registered key approves (with its PIN, except
    /// for a change that only turns "ask for the PIN always" on); a change
    /// of the security-key requirement also waits out the hold.
    pub fn set_settings(
        &self,
        touch_window_minutes: u32,
        require_security_key: bool,
        pin_always: bool,
    ) -> Result<(), String> {
        let state = self.on_state()?;
        if touch_window_minutes > MAX_TOUCH_WINDOW_MINUTES {
            return Err(format!(
                "the touch window is at most {MAX_TOUCH_WINDOW_MINUTES} minutes"
            ));
        }
        let hold = state.body.settings.require_security_key != require_security_key;
        let mut body = state.body.clone();
        body.settings.touch_window_minutes = touch_window_minutes;
        body.settings.require_security_key = require_security_key;
        body.settings.pin = if pin_always {
            PinPolicy::Always
        } else {
            PinPolicy::SecurityChanges
        };
        if body == state.body {
            return Ok(());
        }
        let pin_changed = body.settings.pin != state.body.settings.pin;
        self.change(body, Attachment::Any, hold)?;
        // A window opened by a touch only must not outlive "ask for the PIN
        // always": the runner refuses it then, and so does the app.
        if touch_window_minutes == 0 || pin_changed {
            let mut inner = self.inner();
            inner.window_until = None;
            inner.window_grant = None;
        }
        Ok(())
    }

    /// Turn the gate off: a registered key approves, then the hold.
    pub fn disable(&self) -> Result<(), String> {
        let state = self.on_state()?;
        self.change(ops::turned_off(&state), Attachment::Any, true)?;
        let mut inner = self.inner();
        inner.window_until = None;
        inner.pending.clear();
        Ok(())
    }
}

fn clean_label(label: &str) -> String {
    let l: String = label.chars().filter(|c| !c.is_control()).take(60).collect();
    let l = l.trim();
    if l.is_empty() {
        "Security key".to_owned()
    } else {
        l.to_owned()
    }
}

/// A content hash for a gated action's details: SHA-256 of their JSON.
pub fn content_hash<T: Serialize>(value: &T) -> String {
    let json = serde_json::to_vec(value).unwrap_or_default();
    person_gate::hex(&person_gate::sha256(&json))
}

// ---- Tauri commands ---------------------------------------------------------

fn gate() -> Result<Arc<TouchGate>, String> {
    installed().ok_or_else(|| "the gate is not installed".to_owned())
}

/// Every gate command runs only for the app's main window.
fn window_only(window: &tauri::Window) -> Result<(), String> {
    if window.label() == crate::sources::MAIN_WINDOW_LABEL {
        Ok(())
    } else {
        Err("the security key gate answers the main window only".to_owned())
    }
}

/// The platform's authenticator, behind the app's main window: on Windows,
/// Windows Hello through the system's key API with TPM attestation where
/// the machine can prove the key, and Windows' own WebAuthn API otherwise
/// and for security keys; a Secure Enclave key behind Touch ID on macOS;
/// security keys over HID on Linux, touch only. `None` where none exists
/// (and on a Windows without the WebAuthn API): the gate then stays
/// locked unless an administrator turned it off for the machine.
pub fn platform_authenticator(app: &tauri::AppHandle) -> Option<Arc<dyn Authenticator>> {
    #[cfg(windows)]
    {
        use tauri::Manager;
        if person_gate::windows::WindowsAuthenticator::api_version() == 0 {
            return None;
        }
        let hwnd = app
            .get_webview_window(crate::sources::MAIN_WINDOW_LABEL)
            .and_then(|w| w.hwnd().ok())
            .map(|h| h.0 as isize)
            .unwrap_or(0);
        Some(Arc::new(
            person_gate::windows_hello::HelloAuthenticator::new(hwnd),
        ))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        Some(Arc::new(person_gate::macos::MacAuthenticator::new()))
    }
    #[cfg(target_os = "linux")]
    {
        let _ = app;
        Some(Arc::new(person_gate::linux::LinuxAuthenticator::new()))
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = app;
        None
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce(Arc<TouchGate>) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let g = gate()?;
    tauri::async_runtime::spawn_blocking(move || f(g))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn gate_status(window: tauri::Window) -> Result<StatusDto, String> {
    window_only(&window)?;
    Ok(match installed() {
        Some(g) => g.status(),
        None => TouchGate::new(
            None,
            Roots::none(),
            stack_core::gate_store::GateStore::new(std::path::PathBuf::new()).app(),
        )
        .status(),
    })
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AttachmentArg {
    Any,
    Platform,
    CrossPlatform,
}

impl From<AttachmentArg> for Attachment {
    fn from(a: AttachmentArg) -> Attachment {
        match a {
            AttachmentArg::Any => Attachment::Any,
            AttachmentArg::Platform => Attachment::Platform,
            AttachmentArg::CrossPlatform => Attachment::CrossPlatform,
        }
    }
}

#[tauri::command]
pub async fn gate_setup(
    window: tauri::Window,
    label: String,
    attachment: AttachmentArg,
) -> Result<StatusDto, String> {
    window_only(&window)?;
    blocking(move |g| {
        g.setup(&label, attachment.into())?;
        Ok(g.status())
    })
    .await
}

#[tauri::command]
pub async fn gate_add_key(
    window: tauri::Window,
    label: String,
    attachment: AttachmentArg,
) -> Result<StatusDto, String> {
    window_only(&window)?;
    blocking(move |g| {
        g.add_key(&label, attachment.into())?;
        Ok(g.status())
    })
    .await
}

#[tauri::command]
pub async fn gate_remove_key(window: tauri::Window, id: String) -> Result<StatusDto, String> {
    window_only(&window)?;
    blocking(move |g| {
        g.remove_key(&id)?;
        Ok(g.status())
    })
    .await
}

#[tauri::command]
pub async fn gate_set_settings(
    window: tauri::Window,
    touch_window_minutes: u32,
    require_security_key: bool,
    pin_always: Option<bool>,
) -> Result<StatusDto, String> {
    window_only(&window)?;
    blocking(move |g| {
        // An older window that does not send the PIN setting keeps it.
        let pin_always = match pin_always {
            Some(p) => p,
            None => g.status().pin_always,
        };
        g.set_settings(touch_window_minutes, require_security_key, pin_always)?;
        Ok(g.status())
    })
    .await
}

#[tauri::command]
pub async fn gate_disable(window: tauri::Window) -> Result<StatusDto, String> {
    window_only(&window)?;
    blocking(move |g| {
        g.disable()?;
        Ok(g.status())
    })
    .await
}

#[tauri::command]
pub async fn gate_approve(window: tauri::Window, id: String) -> Result<(), String> {
    window_only(&window)?;
    blocking(move |g| g.approve(&id)).await
}

#[tauri::command]
pub fn gate_dismiss(window: tauri::Window, id: String) -> Result<(), String> {
    window_only(&window)?;
    gate()?.dismiss(&id);
    Ok(())
}

#[tauri::command]
pub fn gate_cancel(window: tauri::Window) -> Result<(), String> {
    window_only(&window)?;
    gate()?.cancel();
    Ok(())
}

#[tauri::command]
pub fn gate_close_window(window: tauri::Window) -> Result<(), String> {
    window_only(&window)?;
    gate()?.close_window();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: Answerers = Answerers {
        security_key: true,
        platform: false,
    };
    const HELLO: Answerers = Answerers {
        security_key: false,
        platform: true,
    };
    const BOTH: Answerers = Answerers {
        security_key: true,
        platform: true,
    };

    /// The prompt names only what can answer the request: a gate with
    /// security keys only never mentions Windows Hello, one with Windows
    /// Hello only never asks for a key, and a key is asked for its PIN only
    /// when the request needs user verification.
    #[test]
    fn the_windows_prompt_names_only_the_keys_that_can_answer() {
        let p = |who, pin| prompt_for("windows", who, pin);
        assert_eq!(
            p(KEYS, false),
            "Wait for the Windows Security prompt, then touch your security key"
        );
        assert_eq!(
            p(KEYS, true),
            "Wait for the Windows Security prompt, then enter your security key's PIN and touch it"
        );
        assert_eq!(
            p(HELLO, false),
            "Confirm with Windows Hello when its prompt appears"
        );
        assert_eq!(
            p(HELLO, true),
            "Confirm with Windows Hello when its prompt appears",
            "Windows Hello always verifies: no PIN of a key to ask for"
        );
        assert_eq!(
            p(BOTH, false),
            "Wait for the Windows Security prompt, then touch your security key or confirm with Windows Hello"
        );
        assert_eq!(
            p(BOTH, true),
            "Wait for the Windows Security prompt, then enter your security key's PIN and touch it, or confirm with Windows Hello"
        );
        for pin in [false, true] {
            assert!(!p(KEYS, pin).contains("Hello"));
            assert!(!p(HELLO, pin).contains("security key"));
        }
        // Nothing known (setting up, or no key counts): the general wording.
        assert_eq!(p(Answerers::default(), false), WINDOWS_PROMPT);
        assert_eq!(p(Answerers::default(), true), WINDOWS_PROMPT);
    }

    /// macOS and Linux each have one kind of authenticator: their wording
    /// does not change with the keys or the PIN.
    #[test]
    fn the_macos_and_linux_prompts_keep_their_wording() {
        for who in [KEYS, HELLO, BOTH, Answerers::default()] {
            for pin in [false, true] {
                assert_eq!(prompt_for("macos", who, pin), MACOS_PROMPT);
                assert_eq!(prompt_for("linux", who, pin), KEY_PROMPT);
                assert_eq!(prompt_for("other", who, pin), KEY_PROMPT);
            }
        }
    }
}
