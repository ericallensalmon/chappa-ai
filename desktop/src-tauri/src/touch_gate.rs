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
//! States: *unavailable* (no backend exists on this platform at all:
//! gated actions behave as before; Windows, macOS and Linux all have one),
//! *setup required* (no valid signed state — missing, hand-edited, unsigned, or signed by a dropped key: every gated action is
//! locked, never open), *on*, *off* (a signed "off": the person turned it
//! off with a touch; gated actions behave as before and Settings says
//! since when).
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
//! touch into a checked approval of one action; a later proof to the stack
//! runner is produced from what it returns.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use person_gate::authenticator::{
    Attachment, AuthError, Authenticator, SecretAnswer, SecretKind, SecretPrompt,
};
use person_gate::grant::{verify_grant, ActionKind, Grant, SignedGrant, SCOPE_KEPT, SCOPE_ONCE};
use person_gate::ops::{self, OpError};
use person_gate::roots::Roots;
use person_gate::state::{verify_log, GateLog, StateBody, VerifiedState, MAX_TOUCH_WINDOW_MINUTES};
use serde::{Deserialize, Serialize};
use stack_core::gate_store::{GateProject, Scope};

/// How a gated call that needs a touch fails: this, then the request as
/// JSON (`{id, kind, verb, target, description}`). The webview matches it,
/// shows the request and calls `gate_approve` with the id.
pub const TOUCH_REQUIRED: &str = "touch-required:";
/// How a gated call fails while the gate is not set up.
pub const LOCKED: &str = "Set up confirmation of protected actions to trust projects (Settings > Security). Until then this action is locked.";
/// What Settings says on a platform without any backend.
pub const UNAVAILABLE: &str = "Confirmation of protected actions is not available on this platform: trust, acknowledgements and destructive actions work as before, with a click.";
/// The in-app text while the system dialog is open.
#[cfg(windows)]
pub const TOUCH_PROMPT: &str = "Touch your security key or confirm with Windows Hello";
#[cfg(target_os = "macos")]
pub const TOUCH_PROMPT: &str = "Confirm with Touch ID or your password";
#[cfg(target_os = "linux")]
pub const TOUCH_PROMPT: &str = "Touch your security key, or enter your passphrase";
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub const TOUCH_PROMPT: &str = "Touch your security key";
/// This platform's name for the status (the window words its copy by it).
#[cfg(windows)]
pub const PLATFORM: &str = "windows";
#[cfg(target_os = "macos")]
pub const PLATFORM: &str = "macos";
#[cfg(target_os = "linux")]
pub const PLATFORM: &str = "linux";
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub const PLATFORM: &str = "other";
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
}

struct Pending {
    id: String,
    kind: ActionKind,
    target: String,
    content_hash: String,
    description: String,
    requester: Requester,
    created: Instant,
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
            | ActionKind::AckSecretScan
            | ActionKind::ToolArgs
    )
}

/// The gate's state as the app judges it.
#[derive(Debug, Clone)]
pub enum Mode {
    Unavailable,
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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusDto {
    /// unavailable | setup-required | on | off
    pub state: &'static str,
    pub detail: Option<String>,
    pub authenticator: Option<String>,
    /// When the gate was turned on, or off (seconds since the epoch).
    pub since: Option<u64>,
    pub keys: Vec<KeyDto>,
    pub touch_window_minutes: u32,
    pub require_security_key: bool,
    /// Seconds left in an open touch window.
    pub window_secs_left: Option<u64>,
    pub pending: Vec<PendingDto>,
    /// windows | macos | linux | other.
    pub platform: &'static str,
    /// The in-app text while the system dialog is open.
    pub prompt: &'static str,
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
    cache: Option<(GateLog, VerifiedState)>,
    pending: Vec<Pending>,
    approvals: Vec<(Grant, Instant)>,
    window_until: Option<Instant>,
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
}

static INSTALLED: OnceLock<Arc<TouchGate>> = OnceLock::new();

/// Set this process's gate. Once.
pub fn install(gate: Arc<TouchGate>) -> Result<(), String> {
    INSTALLED
        .set(gate)
        .map_err(|_| "the touch gate is already installed".to_owned())
}

/// The installed gate. `None` before setup installs one (and in tests that
/// do not): gated actions then behave as on a platform without a backend.
pub fn installed() -> Option<Arc<TouchGate>> {
    INSTALLED.get().cloned()
}

/// Whether a kept decision may be used: see [`TouchGate::granted`]. With
/// no gate installed, as on a platform without a backend: yes.
pub fn granted(kind: ActionKind, target: &str, content_hash: &str) -> bool {
    installed().is_none_or(|g| g.granted(kind, target, content_hash))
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
/// whatever the source, so a source cannot rename its way past it.
pub fn source_action_kind(action_id: &str) -> Option<ActionKind> {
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
        "down-volumes" => Some(ActionKind::DestructiveStack),
        id if DESTRUCTIVE_PREFIXES.iter().any(|p| id.starts_with(p)) => {
            Some(ActionKind::DestructiveStack)
        }
        _ => None,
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
    /// authenticator (`None`: no backend here, the gate is unavailable).
    pub fn new(
        auth: Option<Arc<dyn Authenticator>>,
        roots: Roots,
        store: GateProject,
    ) -> TouchGate {
        TouchGate {
            auth,
            roots,
            store,
            inner: Mutex::new(Inner::default()),
            listener: Mutex::new(None),
        }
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
        if self.auth.is_none() {
            return Mode::Unavailable;
        }
        let log = match self.store.read::<GateLog>(Scope::Project, STATE_RECORD) {
            Ok(Some(log)) => log,
            Ok(None) => return Mode::SetupRequired("no security key is set up".into()),
            Err(e) => return Mode::SetupRequired(format!("the gate's state is not usable: {e}")),
        };
        let cached = {
            let inner = self.inner();
            inner
                .cache
                .as_ref()
                .filter(|(l, _)| *l == log)
                .map(|(_, s)| s.clone())
        };
        let state = match cached {
            Some(s) => s,
            None => match verify_log(&log, &self.roots, None) {
                Ok(s) => {
                    self.inner().cache = Some((log, s.clone()));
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
    /// `content_hash`) may be used. Unavailable or off: yes (the plain
    /// record decides, as before). Setup required: no. On: only with a
    /// signed grant for exactly this that still verifies against a
    /// registered key; a plain allow flag anywhere else counts for nothing.
    pub fn granted(&self, kind: ActionKind, target: &str, content_hash: &str) -> bool {
        match self.mode() {
            Mode::Unavailable | Mode::Off(_) => true,
            Mode::SetupRequired(_) => false,
            Mode::On(state) => self.stored_grant(&state, kind, target, content_hash),
        }
    }

    fn stored_grant(
        &self,
        state: &VerifiedState,
        kind: ActionKind,
        target: &str,
        content_hash: &str,
    ) -> bool {
        let name = grant_name(kind, target, content_hash);
        match self.store.read::<SignedGrant>(Scope::Project, &name) {
            Ok(Some(sg)) => {
                sg.grant.covers(kind, target, content_hash)
                    && sg.grant.scope == SCOPE_KEPT
                    && verify_grant(state, &sg, now()).is_ok()
            }
            _ => false,
        }
    }

    /// The gate every gated action asks, before it acts. `Ok`: go ahead.
    /// Otherwise the error says why: locked (not set up), or
    /// [`TOUCH_REQUIRED`] with the waiting request.
    pub fn require(&self, action: &Action<'_>, requester: &Requester) -> Result<(), String> {
        let state = match self.mode() {
            Mode::Unavailable | Mode::Off(_) => return Ok(()),
            Mode::SetupRequired(_) => return Err(LOCKED.to_owned()),
            Mode::On(state) => state,
        };
        if is_kept(action.kind)
            && self.stored_grant(&state, action.kind, action.target, action.content_hash)
        {
            return Ok(());
        }
        {
            let mut inner = self.inner();
            let now_i = Instant::now();
            inner
                .approvals
                .retain(|(_, at)| now_i.duration_since(*at) < ONCE_TTL);
            if let Some(i) = inner
                .approvals
                .iter()
                .position(|(g, _)| g.covers(action.kind, action.target, action.content_hash))
            {
                inner.approvals.remove(i);
                return Ok(());
            }
            // An open window covers one-off actions the person starts in the
            // app, never a change of the gate, never a kept decision (that
            // needs a signature of its own) and never a request from outside
            // the window.
            let window_open = inner.window_until.is_some_and(|u| now_i < u);
            if window_open
                && !is_kept(action.kind)
                && action.kind != ActionKind::ChangeGate
                && *requester == Requester::Window
            {
                return Ok(());
            }
        }
        let dto = self.add_pending(action, requester)?;
        Err(format!(
            "{TOUCH_REQUIRED}{}",
            serde_json::to_string(&dto).unwrap_or_default()
        ))
    }

    fn add_pending(
        &self,
        action: &Action<'_>,
        requester: &Requester,
    ) -> Result<PendingDto, String> {
        let id = person_gate::hex(&person_gate::random_bytes().map_err(|e| e.to_string())?[..12]);
        let pending = Pending {
            id,
            kind: action.kind,
            target: action.target.to_owned(),
            content_hash: action.content_hash.to_owned(),
            description: action.description.to_owned(),
            requester: requester.clone(),
            created: Instant::now(),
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
        let (kind, target, hash) = {
            let inner = self.inner();
            let p = inner
                .pending
                .iter()
                .find(|p| p.id == id)
                .ok_or("that request is no longer waiting")?;
            (p.kind, p.target.clone(), p.content_hash.clone())
        };
        let signed = self.verify_person_approval(kind, &target, &hash)?;
        {
            let mut inner = self.inner();
            inner.pending.retain(|p| p.id != id);
            if !is_kept(kind) {
                inner.approvals.push((signed.grant.clone(), Instant::now()));
            }
        }
        if is_kept(kind) {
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
        let auth = self.auth.clone().ok_or(UNAVAILABLE)?;
        let state = match self.mode() {
            Mode::On(s) => s,
            Mode::SetupRequired(_) => return Err(LOCKED.to_owned()),
            _ => return Err("the gate is not on".to_owned()),
        };
        let scope = if is_kept(kind) {
            SCOPE_KEPT
        } else {
            SCOPE_ONCE
        };
        let expiry = (!is_kept(kind)).then(|| now() + ONCE_TTL.as_secs());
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
            self.inner().window_until =
                Some(Instant::now() + Duration::from_secs(u64::from(minutes) * 60));
        }
        Ok(signed)
    }

    /// Close an open touch window now.
    pub fn close_window(&self) {
        self.inner().window_until = None;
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
            Mode::Unavailable => ("unavailable", Some(UNAVAILABLE.to_owned()), None, vec![]),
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
                    })
                    .collect(),
            ),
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
            window_secs_left: if matches!(mode, Mode::On(_)) {
                window_secs_left
            } else {
                None
            },
            pending: self.pending(),
            platform: PLATFORM,
            prompt: TOUCH_PROMPT,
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
        let auth = self.auth.clone().ok_or(UNAVAILABLE)?;
        if let Mode::On(_) = self.mode() {
            return Err("the gate is already on; add a key instead".to_owned());
        }
        let label = clean_label(label);
        let (log, _) = ops::setup(
            auth.as_ref(),
            &self.roots,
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
        let auth = self.auth.clone().ok_or(UNAVAILABLE)?;
        let Mode::On(_) = self.mode() else {
            return Err("the gate is not on".to_owned());
        };
        let log = self.current_log()?;
        let (next, _) =
            ops::change(auth.as_ref(), &self.roots, &log, body, attachment).map_err(op_error)?;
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

    /// Change the settings: a registered key approves; a change of the
    /// security-key requirement also waits out the hold.
    pub fn set_settings(
        &self,
        touch_window_minutes: u32,
        require_security_key: bool,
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
        if body == state.body {
            return Ok(());
        }
        self.change(body, Attachment::Any, hold)?;
        if touch_window_minutes == 0 {
            self.inner().window_until = None;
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
    installed().ok_or_else(|| UNAVAILABLE.to_owned())
}

/// Every gate command runs only for the app's main window.
fn window_only(window: &tauri::Window) -> Result<(), String> {
    if window.label() == crate::sources::MAIN_WINDOW_LABEL {
        Ok(())
    } else {
        Err("the security key gate answers the main window only".to_owned())
    }
}

// ---- Passphrase and PIN prompts ---------------------------------------------

/// A passphrase or PIN prompt the window shows (`gate://secret`; `null`
/// closes it).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequestDto {
    pub id: u64,
    pub kind: SecretKind,
    pub message: String,
}

type SecretEmitter = Box<dyn Fn(Option<&SecretRequestDto>) + Send + Sync>;

/// Where a backend asks the person to type a passphrase or a security
/// key's PIN: there is no system dialog for either, so the app's own
/// window asks, and only an answer to the prompt that is open counts.
#[derive(Default)]
pub struct SecretBridge {
    emit: Mutex<Option<SecretEmitter>>,
    open: Mutex<Option<(u64, std::sync::mpsc::Sender<Option<SecretAnswer>>)>>,
    next: std::sync::atomic::AtomicU64,
}

/// The process's prompt bridge.
pub fn secret_bridge() -> Arc<SecretBridge> {
    static BRIDGE: OnceLock<Arc<SecretBridge>> = OnceLock::new();
    BRIDGE.get_or_init(Default::default).clone()
}

impl SecretBridge {
    /// How a prompt reaches the window.
    pub fn set_emitter(&self, emit: SecretEmitter) {
        *self.emit.lock().unwrap_or_else(|e| e.into_inner()) = Some(emit);
    }

    fn emit(&self, req: Option<&SecretRequestDto>) -> bool {
        match self.emit.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(e) => {
                e(req);
                true
            }
            None => false,
        }
    }

    /// The window's answer to prompt `id` (`None`: cancelled).
    pub fn answer(&self, id: u64, answer: Option<SecretAnswer>) -> Result<(), String> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        match open.take() {
            Some((open_id, tx)) if open_id == id => {
                let _ = tx.send(answer);
                Ok(())
            }
            other => {
                *open = other;
                Err("that prompt is no longer open".to_owned())
            }
        }
    }
}

impl SecretPrompt for SecretBridge {
    fn ask(&self, kind: SecretKind, message: &str) -> Result<SecretAnswer, AuthError> {
        let (tx, rx) = std::sync::mpsc::channel();
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        *self.open.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, tx));
        let req = SecretRequestDto {
            id,
            kind,
            message: message.to_owned(),
        };
        if !self.emit(Some(&req)) {
            self.open.lock().unwrap_or_else(|e| e.into_inner()).take();
            return Err(AuthError::NotAvailable("no window to type into".into()));
        }
        let got = rx.recv_timeout(Duration::from_millis(ops::DIALOG_TIMEOUT_MS as u64));
        {
            let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
            if open.as_ref().is_some_and(|(i, _)| *i == id) {
                open.take();
            }
        }
        self.emit(None);
        match got {
            Ok(Some(answer)) => Ok(answer),
            _ => Err(AuthError::Cancelled),
        }
    }

    fn cancel(&self) {
        if let Some((_, tx)) = self.open.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.send(None);
        }
    }
}

/// The platform's authenticator, behind the app's main window: Windows'
/// own WebAuthn API; a Secure Enclave key behind Touch ID on macOS;
/// security keys over CTAP2 or a passphrase key on Linux (both ask for
/// what must be typed through [`secret_bridge`]). `None` only where no
/// backend exists, and on a Windows without the WebAuthn API.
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
        Some(Arc::new(person_gate::windows::WindowsAuthenticator::new(
            hwnd,
        )))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        Some(Arc::new(person_gate::macos::MacAuthenticator::new()))
    }
    #[cfg(target_os = "linux")]
    {
        let _ = app;
        Some(Arc::new(person_gate::linux::LinuxAuthenticator::new(
            secret_bridge(),
        )))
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
    Passphrase,
}

impl From<AttachmentArg> for Attachment {
    fn from(a: AttachmentArg) -> Attachment {
        match a {
            AttachmentArg::Any => Attachment::Any,
            AttachmentArg::Platform => Attachment::Platform,
            AttachmentArg::CrossPlatform => Attachment::CrossPlatform,
            AttachmentArg::Passphrase => Attachment::Passphrase,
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
) -> Result<StatusDto, String> {
    window_only(&window)?;
    blocking(move |g| {
        g.set_settings(touch_window_minutes, require_security_key)?;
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

/// The window's answer to a passphrase or PIN prompt: the text typed,
/// "use my security key instead", or nothing (cancelled).
#[tauri::command]
pub fn gate_secret(
    window: tauri::Window,
    id: u64,
    secret: Option<String>,
    use_key: bool,
) -> Result<(), String> {
    window_only(&window)?;
    let answer = if use_key {
        Some(SecretAnswer::UseKey)
    } else {
        secret.map(SecretAnswer::Secret)
    };
    secret_bridge().answer(id, answer)
}

#[tauri::command]
pub fn gate_close_window(window: tauri::Window) -> Result<(), String> {
    window_only(&window)?;
    gate()?.close_window();
    Ok(())
}
