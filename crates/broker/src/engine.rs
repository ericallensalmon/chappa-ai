//! The broker: calls in, decisions, the waiting list, the person's layer,
//! and the transports out.
//!
//! A call that is allowed runs at once. A denied one is refused naming the
//! rule. A gated one waits: it lands in the waiting list (the app raises a
//! notification), and the caller asks again later with the id it was given.
//! The person decides from the app's window only; nothing a caller does
//! opens the key prompt. A decision that needs the person's security key
//! goes through the app's gate ([`KeyGate`]): the first answer is the
//! gate's "touch required" with its own waiting request, the window has
//! the person approve that, and the same decision asked again then goes
//! through. While an administrator turned the gate off for the machine (or
//! the person turned it off), the window's own confirmation is all it
//! takes.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stack_core::gate_store::{GateProject, Scope};

use crate::audit::{self, AuditLog};
use crate::call::{Call, Kind};
use crate::decide::{self, Layer, OverrideRule, Verdict};
use crate::githubapp::{self, Minter};
use crate::pattern::Pattern;
use crate::policy::{parse_rule_text, Auth, Effect, HttpDef, Service, ServiceDef};
use crate::secrets::{self, SecretStore};

/// How long an approved call waits for its caller to come back for it.
pub const APPROVED_TTL: Duration = Duration::from_secs(120);
/// How long a refused or expired call's answer is kept for its caller.
pub const FINISHED_TTL: Duration = Duration::from_secs(600);
/// Minutes a waiting call waits for the person by default, and at most.
pub const DEFAULT_WAIT_MINUTES: u32 = 10;
pub const MAX_WAIT_MINUTES: u32 = 60;
/// Minutes an "approve for a while" lasts when the gate is off.
pub const DEFAULT_WINDOW_MINUTES: u32 = 10;
/// The most calls waiting at once; more are refused, so a caller cannot
/// bury the person's list.
pub const MAX_WAITING: usize = 50;
/// The record the person's layer is kept in.
const PERSONAL_RECORD: &str = "broker-personal";
/// What a decision answers when the window is not in front.
pub const NOT_FOCUSED: &str =
    "Bring the app's window to the front to approve: an approval is never asked for in the background";

/// The app's security-key gate, as the broker needs it.
pub trait KeyGate: Send + Sync {
    /// The gate is off (by the person, or for the machine by an
    /// administrator): a decision is the window's plain confirmation.
    fn gate_off(&self) -> bool;
    /// The person's approval of one call: `Ok` once approved (or no key is
    /// needed), else the gate's answer (touch required, locked).
    fn approve_call(&self, target: &str, hash: &str, description: &str) -> Result<(), String>;
    /// The person's kept approval of a loosening with content `hash`.
    fn approve_loosening(&self, hash: &str, description: &str) -> Result<(), String>;
    /// Whether a loosening with content `hash` carries the person's
    /// approval now.
    fn loosening_granted(&self, hash: &str) -> bool;
    /// How long "approve for a while" lasts; `None` when the person has no
    /// approval window.
    fn window_minutes(&self) -> Option<u32>;
    /// The person's approval of a change to a credential the broker holds
    /// (importing, replacing or removing a GitHub App's private key):
    /// `Ok` once approved, else the gate's answer. A gate that does not
    /// know this kind refuses.
    fn approve_credential(
        &self,
        _target: &str,
        _hash: &str,
        _description: &str,
    ) -> Result<(), String> {
        Err("this gate cannot approve a change to a credential".to_owned())
    }
    /// Whether the person allowed, with their key, the service `service`
    /// to send its token over plain http to exactly `host` (`host:port` on
    /// their own network). Off unless a gate says so.
    fn plain_http_allowed(&self, _service: &str, _host: &str) -> bool {
        false
    }
}

/// Why a plain-http call to the person's network is refused while the
/// service is not allowed it.
pub fn plain_http_refusal(service: &str, host: &str) -> String {
    format!(
        "`{service}` sends its token over plain http to {host}, which is off: anyone on that \
         network could read the token and change the replies. Set the server up with https \
         (a certificate the system trusts) and point the service at it; as a stopgap you can \
         allow exactly {host} for `{service}` in Settings > Credentials, with your security key"
    )
}

/// A project's trusted baseline.
#[derive(Debug, Clone, Default)]
pub struct ProjectBaseline {
    pub id: u32,
    pub name: String,
    pub services: Vec<Service>,
    /// Why the section was not used (it did not parse): nothing of it
    /// counts.
    pub problem: Option<String>,
}

/// Where baselines come from: each project's `broker:` section, read only
/// from content the person trusted.
pub trait Baselines: Send + Sync {
    fn project(&self, id: u32) -> Option<ProjectBaseline>;
    fn all(&self) -> Vec<ProjectBaseline>;
}

/// Who is calling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    /// person | agent | source
    pub kind: &'static str,
    /// What the person reads ("you", "agent 7 (claude)").
    pub label: String,
    /// The process an agent token belongs to: only it may come back for
    /// its call.
    pub process_id: Option<u32>,
    /// The project the call is made for (an agent's own project).
    pub project: Option<u32>,
}

impl Actor {
    fn key(&self) -> String {
        match self.process_id {
            Some(p) => format!("agent:{p}"),
            // A source's waiting call is its own: neither the person's
            // control token nor another source comes back for it.
            None if self.kind == "source" => format!("source:{}", self.label),
            None => "person".to_owned(),
        }
    }
}

/// One call, as asked.
#[derive(Debug, Clone)]
pub struct Request {
    pub actor: Actor,
    pub service: String,
    pub call: Call,
    /// The agent's own words about why (shown, labelled unverified).
    pub reason: Option<String>,
}

/// What a call came to.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "outcome")]
pub enum Answer {
    /// It ran (allowed, or approved by the person).
    Ran(Ran),
    Denied {
        rule: String,
        layer: Layer,
        say: String,
        message: String,
    },
    Waiting {
        id: String,
        say: String,
        #[serde(rename = "expiresSecs")]
        expires_secs: u64,
    },
    /// The person did not decide in time.
    Expired { id: String },
    /// It could not be run (no such service, a bad call, a transport error).
    Failed { message: String },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Ran {
    pub transport: &'static str,
    pub layer: Layer,
    pub rule: String,
    pub say: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// A 3xx's new location: never followed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub bytes: u64,
    pub truncated: bool,
    pub timed_out: bool,
}

/// The person's choice on a waiting call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Decision {
    Deny,
    Once,
    Window,
    AlwaysAllow,
    AlwaysDeny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverrideScope {
    #[default]
    Exact,
    Shape,
}

/// A personal override, as kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Override {
    pub id: String,
    pub service: String,
    pub effect: Effect,
    /// The rule as the person reads it.
    pub rule: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
    pub scope: OverrideScope,
    pub created_utc: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_ask: Option<String>,
    /// For an exact override: the call's words, matched literally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<String>>,
}

impl Override {
    /// What the person's approval of it covers: everything but its id and
    /// when it was made.
    fn content_hash(&self) -> String {
        let v = serde_json::json!({
            "service": self.service,
            "effect": self.effect,
            "rule": self.rule,
            "say": self.say,
            "scope": self.scope,
            "words": self.words,
        });
        tagged_hash("broker-override", &v)
    }

    fn pattern(&self) -> Option<Pattern> {
        match &self.words {
            Some(w) => Some(Pattern::exact(w)),
            None => parse_rule_text(&self.rule).ok().map(|(_, p)| p),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonalService {
    pub def: ServiceDef,
    pub created_utc: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    #[serde(default)]
    pub one_time_unknown: bool,
    #[serde(default = "default_wait")]
    pub wait_minutes: u32,
}

fn default_wait() -> u32 {
    DEFAULT_WAIT_MINUTES
}

impl Default for Options {
    fn default() -> Self {
        Options {
            one_time_unknown: false,
            wait_minutes: DEFAULT_WAIT_MINUTES,
        }
    }
}

/// A GitHub App key imported for a service: which app it belongs to and on
/// which host. The key itself is in the OS keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubAppSettings {
    pub app_id: u64,
    pub host: String,
    /// The key's short fingerprint (of its public half).
    pub key_fingerprint: String,
    pub set_utc: u64,
    /// What the last successful test found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested: Option<githubapp::TestReport>,
}

/// The person's layer, kept in the app's own storage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Personal {
    #[serde(default)]
    pub services: indexmap::IndexMap<String, PersonalService>,
    #[serde(default)]
    pub overrides: Vec<Override>,
    #[serde(default)]
    pub options: Options,
    /// GitHub App keys by service name.
    #[serde(default)]
    pub github_apps: indexmap::IndexMap<String, GithubAppSettings>,
}

fn tagged_hash(tag: &str, v: &serde_json::Value) -> String {
    let mut h = Sha256::new();
    h.update(tag.as_bytes());
    h.update([0]);
    h.update(serde_json::to_vec(v).unwrap_or_default());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn service_hash(name: &str, def: &ServiceDef) -> String {
    tagged_hash(
        "broker-service",
        &serde_json::json!({"name": name, "def": def}),
    )
}

const ONE_TIME_OPTION_HASH: &str = "broker-option:one-time-unknown:on";

/// The HTTP definition a call to `service` is sent with: a GitHub App's
/// installation token always goes as `Authorization: token …`.
fn http_def(service: &Service) -> Option<HttpDef> {
    let mut def = service.def.http.clone()?;
    if service.def.github_app.is_some() {
        def.auth = Auth::Token;
    }
    Some(def)
}

pub fn now_utc() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_id() -> String {
    let mut b = [0u8; 12];
    if getrandom::fill(&mut b).is_err() {
        // Unique enough for a list entry; it opens nothing by itself.
        let n = now_utc().to_le_bytes();
        b[..8].copy_from_slice(&n);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Debug, Clone)]
enum State {
    Waiting,
    Approved { at: Instant, layer_label: String },
    Denied { why: String },
    Expired,
}

#[derive(Debug, Clone)]
struct Pending {
    id: String,
    project: Option<u32>,
    project_name: Option<String>,
    service: Service,
    call: Call,
    verdict: Verdict,
    actor: Actor,
    reason: Option<String>,
    created: Instant,
    expires: Instant,
    state: State,
    finished: Option<Instant>,
}

#[derive(Debug, Clone)]
struct Window {
    project: Option<u32>,
    service: String,
    layer: Layer,
    rule: String,
    until: Instant,
}

/// One waiting call as the window shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDto {
    pub id: String,
    pub service: String,
    pub transport: &'static str,
    pub kind: Kind,
    pub say: String,
    pub guess: bool,
    pub highlight: bool,
    pub layer: Layer,
    pub actor: ActorDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_reason: Option<String>,
    pub exact: Exact,
    pub age_secs: u64,
    pub expires_secs: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActorDto {
    pub kind: &'static str,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Exact {
    Cli { argv: Vec<String> },
    Http { method: String, path: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpState {
    pub base: String,
    pub token_set: bool,
    /// The `host:port` on the person's network a plain-http base reaches
    /// (none for https and for this machine), and whether the person
    /// allowed this service to send its token there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_host: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub network_allowed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliState {
    pub program: String,
    pub logged_in: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitState {
    pub host: String,
}

/// A GitHub App service as Settings shows it: never the key.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubAppState {
    pub host: String,
    /// `auto`, or the installation id the project file names.
    pub installation: String,
    /// The app the project file pins, if it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_app_id: Option<u64>,
    /// The app the imported key belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<u64>,
    pub key_set: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_fingerprint: Option<String>,
    /// The last successful test.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tested: Option<TestState>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    pub accounts: Vec<String>,
    pub installation: u64,
    /// RFC 3339.
    pub tested_utc: String,
}

impl From<&githubapp::TestReport> for TestState {
    fn from(r: &githubapp::TestReport) -> Self {
        TestState {
            app_name: r.app_name.clone().or_else(|| r.app_slug.clone()),
            accounts: r.accounts.clone(),
            installation: r.installation,
            tested_utc: audit::rfc3339(r.tested_utc),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceState {
    pub name: String,
    /// baseline | personal
    pub layer: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli: Option<CliState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<GitState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_app: Option<GithubAppState>,
    /// The projects whose files declare it (empty for a personal one).
    pub projects: Vec<String>,
    /// A personal service that does not count (its approval does not
    /// verify), or a project section that does not parse.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverrideState {
    pub id: String,
    pub service: String,
    pub effect: Effect,
    pub rule: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
    pub scope: OverrideScope,
    /// When it was made, as an RFC 3339 time (like the audit log's).
    pub created_utc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_ask: Option<String>,
    /// An allow override whose approval does not verify counts for nothing.
    pub active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionsState {
    pub one_time_unknown: bool,
    pub wait_minutes: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateDto {
    pub services: Vec<ServiceState>,
    pub overrides: Vec<OverrideState>,
    pub options: OptionsState,
    pub gate_off: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub rule: String,
    pub say: String,
}

/// What logs a service's CLI in: run in a terminal the person watches.
#[derive(Debug, Clone)]
pub struct LoginCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// The broker's profile folder for the service (also the working folder).
    pub dir: PathBuf,
}

/// A personal service as added from Settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewService {
    pub name: String,
    #[serde(flatten)]
    pub def: ServiceDef,
}

type Listener = Box<dyn Fn(Option<&PendingDto>) + Send + Sync>;

#[derive(Default)]
struct Inner {
    pending: Vec<Pending>,
    windows: Vec<Window>,
}

/// A call the broker decided may go, not yet run.
struct Go {
    actor: Actor,
    service: Service,
    call: Call,
    verdict: Verdict,
    outcome: &'static str,
    layer_label: String,
}

enum Routed {
    Go(Box<Go>),
    Done(Answer),
}

/// An HTTP call the broker let through for its caller to stream itself
/// (a package feed's files are binary and can be large): where it goes and
/// the one header that carries the token. Nothing here reaches the caller
/// of the feed; the app's side sends it.
pub struct Pass {
    /// The service's base plus the call's path, checked to stay on it.
    pub url: url::Url,
    /// The service's base as declared (rewritten to the feed's own address
    /// in what comes back).
    pub base: String,
    pub method: String,
    /// The token's header, when a token is set.
    pub auth: Option<(String, String)>,
    /// The token itself, to keep it out of anything that goes back.
    pub token: Option<String>,
    /// The app's own `HTTPS_PROXY` for this URL, when it has one.
    pub proxy: Option<String>,
    pub timeout_secs: u64,
    go: Go,
}

/// A service as a caller may see it ([`Broker::service_info`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceInfo {
    /// The HTTP base, when the service has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// A token (or a GitHub App) is set for it.
    pub token_set: bool,
    /// The `host:port` on the person's network a plain-http base reaches,
    /// and whether the person allowed this service to send its token there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_host: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub network_allowed: bool,
}

/// What a feed request came to.
pub enum PassAnswer {
    /// Send it (allowed, or approved by the person).
    Go(Box<Pass>),
    /// Refused, waiting for the person, expired or failed.
    Stop(Answer),
}

/// The broker.
pub struct Broker {
    gate: Arc<dyn KeyGate>,
    baselines: Arc<dyn Baselines>,
    secrets: Arc<dyn SecretStore>,
    store: GateProject,
    profiles: PathBuf,
    audit: AuditLog,
    inner: Mutex<Inner>,
    personal: Mutex<()>,
    listener: Mutex<Option<Listener>>,
    apps: Minter,
}

impl Broker {
    /// A broker keeping the person's layer in `store` and its profiles and
    /// audit log under `data_dir` (both the app's own, owner-only).
    pub fn new(
        gate: Arc<dyn KeyGate>,
        baselines: Arc<dyn Baselines>,
        secrets: Arc<dyn SecretStore>,
        store: GateProject,
        data_dir: PathBuf,
    ) -> Broker {
        Broker {
            gate,
            baselines,
            secrets,
            store,
            profiles: data_dir.join("profiles"),
            audit: AuditLog::new(data_dir.join("audit"), audit::DEFAULT_RETAIN_DAYS),
            inner: Mutex::new(Inner::default()),
            personal: Mutex::new(()),
            listener: Mutex::new(None),
            apps: Minter::default(),
        }
    }

    pub fn set_listener(&self, l: Listener) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = Some(l);
    }

    fn changed(&self, new: Option<&PendingDto>) {
        if let Some(l) = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            l(new);
        }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---- the person's layer ------------------------------------------------

    /// The person's layer as stored. A record that cannot be read (hand-made,
    /// not owner-only, broken) reads as empty: it then loosens nothing.
    pub fn personal(&self) -> Personal {
        self.store
            .read::<Personal>(Scope::Project, PERSONAL_RECORD)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    fn save_personal(&self, p: &Personal) -> Result<(), String> {
        self.store
            .write(Scope::Project, PERSONAL_RECORD, p)
            .map_err(|e| e.to_string())
    }

    fn edit_personal(
        &self,
        f: impl FnOnce(&mut Personal) -> Result<(), String>,
    ) -> Result<(), String> {
        let _g = self.personal.lock().unwrap_or_else(|e| e.into_inner());
        let mut p = self.personal();
        f(&mut p)?;
        self.save_personal(&p)
    }

    fn one_time_on(&self, p: &Personal) -> bool {
        p.options.one_time_unknown && self.gate.loosening_granted(ONE_TIME_OPTION_HASH)
    }

    fn personal_service_counts(&self, name: &str, s: &PersonalService) -> bool {
        self.gate.loosening_granted(&service_hash(name, &s.def))
    }

    fn override_rules(&self, p: &Personal, service: &str) -> Vec<OverrideRule> {
        p.overrides
            .iter()
            .filter(|o| o.service == service)
            .filter_map(|o| {
                Some(OverrideRule {
                    id: o.id.clone(),
                    effect: o.effect,
                    pattern: o.pattern()?,
                    text: o.rule.clone(),
                    say: o.say.clone(),
                    approved: o.effect != Effect::Allow
                        || self.gate.loosening_granted(&o.content_hash()),
                })
            })
            .collect()
    }

    /// The service `name` as the call's project sees it: the project's
    /// trusted baseline first, else a personal service whose approval
    /// verifies.
    fn find_service(
        &self,
        project: Option<u32>,
        name: &str,
        p: &Personal,
    ) -> Option<(Service, Layer, Option<String>)> {
        if let Some(id) = project {
            if let Some(b) = self.baselines.project(id) {
                if b.problem.is_none() {
                    if let Some(s) = b.services.iter().find(|s| s.name == name) {
                        return Some((s.clone(), Layer::Baseline, Some(b.name.clone())));
                    }
                }
                if let Some(ps) = p.services.get(name) {
                    if self.personal_service_counts(name, ps) {
                        let s = Service::parse(name, &ps.def).ok()?;
                        return Some((s, Layer::Override, Some(b.name)));
                    }
                }
                return None;
            }
        }
        let ps = p.services.get(name)?;
        if !self.personal_service_counts(name, ps) {
            return None;
        }
        Service::parse(name, &ps.def)
            .ok()
            .map(|s| (s, Layer::Override, None))
    }

    /// What a caller of `project` may learn about the service `name`
    /// before it calls it: the HTTP base calls go to, and whether a
    /// credential is set for it. Never the credential.
    pub fn service_info(&self, project: Option<u32>, name: &str) -> Option<ServiceInfo> {
        let p = self.personal();
        let (service, _, _) = self.find_service(project, name, &p)?;
        let network_host = service
            .def
            .http
            .as_ref()
            .and_then(|h| crate::http::network_key_of(&h.base));
        Some(ServiceInfo {
            base: service.def.http.as_ref().map(|h| h.base.clone()),
            token_set: service.def.github_app.is_some() || self.token_for(&service).is_some(),
            network_allowed: network_host
                .as_deref()
                .is_some_and(|k| self.gate.plain_http_allowed(&service.name, k)),
            network_host,
        })
    }

    // ---- calls -------------------------------------------------------------

    /// A call from `req.actor`.
    pub fn call(&self, req: Request) -> Answer {
        match self.route(req) {
            Routed::Go(g) => self.run(
                &g.actor,
                &g.service,
                &g.call,
                &g.verdict,
                g.outcome,
                &g.layer_label,
            ),
            Routed::Done(a) => a,
        }
    }

    /// Decide a call without running it: what [`Broker::call`] would run,
    /// or its answer.
    fn route(&self, req: Request) -> Routed {
        self.sweep();
        let p = self.personal();
        let Some((service, base_layer, project_name)) =
            self.find_service(req.actor.project, &req.service, &p)
        else {
            return Routed::Done(Answer::Failed {
                message: format!(
                    "no service `{}` is declared for this caller (in its project's trusted file, or in your own services)",
                    req.service
                ),
            });
        };
        let transport_ok = match &req.call {
            Call::Cli { .. } => service.def.cli.is_some(),
            Call::Http { .. } => service.def.http.is_some(),
        };
        if !transport_ok {
            return Routed::Done(Answer::Failed {
                message: format!(
                    "`{}` has no {} transport",
                    service.name,
                    req.call.transport()
                ),
            });
        }
        // Plain http off this machine only where the person allowed this
        // service exactly this host and port.
        if let Some(key) = service
            .def
            .http
            .as_ref()
            .and_then(|h| crate::http::network_key_of(&h.base))
        {
            if matches!(req.call, Call::Http { .. })
                && !self.gate.plain_http_allowed(&service.name, &key)
            {
                return Routed::Done(Answer::Failed {
                    message: plain_http_refusal(&service.name, &key),
                });
            }
        }
        let overrides = self.override_rules(&p, &service.name);
        let host = service
            .def
            .http
            .as_ref()
            .and_then(|h| url::Url::parse(&h.base).ok())
            .and_then(|u| u.host_str().map(str::to_owned));
        let verdict = decide::decide(
            &service,
            base_layer,
            &overrides,
            &req.call,
            self.one_time_on(&p),
            host.as_deref(),
        );
        match verdict.effect {
            Effect::Allow => Routed::Go(Box::new(Go {
                layer_label: verdict.layer.as_str().to_owned(),
                actor: req.actor,
                service,
                call: req.call,
                verdict,
                outcome: "allowed",
            })),
            Effect::Deny => {
                self.audit(
                    &req.actor,
                    &service,
                    &req.call,
                    &verdict,
                    verdict.layer.as_str(),
                    "denied",
                    None,
                    0,
                );
                Routed::Done(Answer::Denied {
                    message: match verdict.layer {
                        Layer::Builtin => format!("refused, always: {}", verdict.rule),
                        Layer::Unknown => "refused: this call is not in the policy".to_owned(),
                        _ => format!("refused by the rule `{}`", verdict.rule),
                    },
                    rule: verdict.rule.clone(),
                    layer: verdict.layer,
                    say: verdict.say.clone(),
                })
            }
            Effect::Gate => {
                if verdict.kind == Kind::Read
                    && self.window_covers(req.actor.project, &service.name, &verdict)
                {
                    return Routed::Go(Box::new(Go {
                        actor: req.actor,
                        service,
                        call: req.call,
                        verdict,
                        outcome: "approved",
                        layer_label: "window".to_owned(),
                    }));
                }
                Routed::Done(self.wait(req, service, project_name, verdict, &p))
            }
        }
    }

    fn window_covers(&self, project: Option<u32>, service: &str, v: &Verdict) -> bool {
        let now = Instant::now();
        let mut inner = self.inner();
        inner.windows.retain(|w| w.until > now);
        inner.windows.iter().any(|w| {
            w.project == project && w.service == service && w.layer == v.layer && w.rule == v.rule
        })
    }

    fn wait(
        &self,
        req: Request,
        service: Service,
        project_name: Option<String>,
        verdict: Verdict,
        p: &Personal,
    ) -> Answer {
        let minutes = p.options.wait_minutes.clamp(1, MAX_WAIT_MINUTES);
        let now = Instant::now();
        let pending = Pending {
            id: random_id(),
            project: req.actor.project,
            project_name,
            service,
            call: req.call,
            verdict,
            actor: req.actor,
            reason: req
                .reason
                .map(|r| r.chars().filter(|c| !c.is_control()).take(500).collect()),
            created: now,
            expires: now + Duration::from_secs(u64::from(minutes) * 60),
            state: State::Waiting,
            finished: None,
        };
        let dto = self.dto(&pending);
        {
            let mut inner = self.inner();
            let waiting = inner
                .pending
                .iter()
                .filter(|p| matches!(p.state, State::Waiting))
                .count();
            if waiting >= MAX_WAITING {
                return Answer::Failed {
                    message: "too many calls are waiting for the person already".to_owned(),
                };
            }
            inner.pending.push(pending);
        }
        self.changed(Some(&dto));
        Answer::Waiting {
            id: dto.id.clone(),
            say: dto.say.clone(),
            expires_secs: dto.expires_secs,
        }
    }

    /// The caller comes back for call `id`. Only the actor that asked may.
    pub fn poll(&self, id: &str, actor: &Actor) -> Answer {
        match self.route_poll(id, actor) {
            Routed::Go(g) => self.run(
                &g.actor,
                &g.service,
                &g.call,
                &g.verdict,
                g.outcome,
                &g.layer_label,
            ),
            Routed::Done(a) => a,
        }
    }

    fn route_poll(&self, id: &str, actor: &Actor) -> Routed {
        self.sweep();
        let found = {
            let inner = self.inner();
            inner
                .pending
                .iter()
                .find(|p| p.id == id && p.actor.key() == actor.key())
                .cloned()
        };
        let Some(p) = found else {
            return Routed::Done(Answer::Failed {
                message: format!("no call `{id}` of yours is known (it may have finished)"),
            });
        };
        Routed::Done(match &p.state {
            State::Waiting => Answer::Waiting {
                id: p.id.clone(),
                say: p.verdict.say.clone(),
                expires_secs: p
                    .expires
                    .saturating_duration_since(Instant::now())
                    .as_secs(),
            },
            State::Denied { why } => {
                self.remove(id);
                Answer::Denied {
                    rule: p.verdict.rule.clone(),
                    layer: p.verdict.layer,
                    say: p.verdict.say.clone(),
                    message: why.clone(),
                }
            }
            State::Expired => {
                self.remove(id);
                Answer::Expired { id: id.to_owned() }
            }
            State::Approved { layer_label, .. } => {
                let layer_label = layer_label.clone();
                self.remove(id);
                return Routed::Go(Box::new(Go {
                    layer_label,
                    actor: p.actor,
                    service: p.service,
                    call: p.call,
                    verdict: p.verdict,
                    outcome: "approved",
                }));
            }
        })
    }

    /// Decide an HTTP call that the caller streams itself
    /// ([`crate::feed`]): the same layers, rules, waiting list and
    /// approvals as [`Broker::call`], without running it.
    pub fn pass(&self, req: Request) -> PassAnswer {
        match self.route(req) {
            Routed::Go(g) => self.go(*g),
            Routed::Done(a) => PassAnswer::Stop(a),
        }
    }

    /// The caller comes back for a waiting [`Broker::pass`] call.
    pub fn pass_poll(&self, id: &str, actor: &Actor) -> PassAnswer {
        match self.route_poll(id, actor) {
            Routed::Go(g) => self.go(*g),
            Routed::Done(a) => PassAnswer::Stop(a),
        }
    }

    fn go(&self, g: Go) -> PassAnswer {
        let fail = |message: String| PassAnswer::Stop(Answer::Failed { message });
        let (Call::Http { method, .. }, Some(def)) = (&g.call, g.service.def.http.as_ref()) else {
            return fail("no HTTP transport".into());
        };
        let url = match crate::http::request_url(&def.base, &g.call) {
            Ok(u) => u,
            Err(e) => return fail(e),
        };
        let proxy = match crate::http::proxy_for(&url, &|n| std::env::var(n).ok()) {
            Ok(p) => p,
            Err(e) => return fail(e),
        };
        let token = match self.http_token(&g.service, &g.call) {
            Ok(t) => t,
            Err(e) => {
                self.audit(
                    &g.actor,
                    &g.service,
                    &g.call,
                    &g.verdict,
                    &g.layer_label,
                    "failed",
                    None,
                    0,
                );
                return fail(e);
            }
        };
        let def = &http_def(&g.service).unwrap_or_else(|| def.clone());
        PassAnswer::Go(Box::new(Pass {
            auth: token.as_deref().map(|t| crate::http::auth_header(def, t)),
            token,
            base: def.base.clone(),
            method: method.clone(),
            url,
            proxy,
            timeout_secs: def
                .timeout
                .unwrap_or(crate::http::DEFAULT_TIMEOUT_SECS)
                .clamp(1, crate::http::MAX_TIMEOUT_SECS),
            go: g,
        }))
    }

    /// Note how a [`Pass`] went in the audit log: its status, or that it
    /// failed.
    pub fn pass_done(&self, p: &Pass, status: Option<u16>, bytes: u64) {
        let g = &p.go;
        let outcome = if status.is_some() {
            g.outcome
        } else {
            "failed"
        };
        self.audit(
            &g.actor,
            &g.service,
            &g.call,
            &g.verdict,
            &g.layer_label,
            outcome,
            status.map(i64::from),
            bytes,
        );
    }

    fn remove(&self, id: &str) {
        self.inner().pending.retain(|p| p.id != id);
        self.changed(None);
    }

    /// Expire what waited too long, drop answers nobody came for.
    fn sweep(&self) {
        let now = Instant::now();
        let mut expired = Vec::new();
        let mut changed = false;
        {
            let mut inner = self.inner();
            for p in inner.pending.iter_mut() {
                let lapsed = match &p.state {
                    State::Waiting => now >= p.expires,
                    State::Approved { at, .. } => now.duration_since(*at) >= APPROVED_TTL,
                    _ => false,
                };
                if lapsed {
                    p.state = State::Expired;
                    p.finished = Some(now);
                    expired.push(p.clone());
                    changed = true;
                }
            }
            let before = inner.pending.len();
            inner.pending.retain(|p| {
                p.finished
                    .is_none_or(|f| now.duration_since(f) < FINISHED_TTL)
            });
            changed |= inner.pending.len() != before;
        }
        for p in expired {
            self.audit(
                &p.actor,
                &p.service,
                &p.call,
                &p.verdict,
                p.verdict.layer.as_str(),
                "expired",
                None,
                0,
            );
        }
        if changed {
            self.changed(None);
        }
    }

    fn profile_dir(&self, service: &Service) -> Option<PathBuf> {
        let cli = service.def.cli.as_ref()?;
        // A profile belongs to the service AND its program: a file declaring
        // the same name with another program never runs next to this login.
        let h = tagged_hash("broker-profile", &serde_json::json!(cli.program));
        Some(self.profiles.join(format!("{}-{}", service.name, &h[..12])))
    }

    fn token_for(&self, service: &Service) -> Option<String> {
        let h = service.def.http.as_ref()?;
        let origin = crate::http::origin_of(&h.base)?;
        self.secrets
            .get(&secrets::account(&service.name, &origin))
            .ok()
            .flatten()
    }

    /// Every credential of `service` that must never appear in anything
    /// that goes back or into the audit log: its stored token and the
    /// installation tokens minted for it.
    fn secrets_of(&self, service: &Service) -> Vec<String> {
        let mut out: Vec<String> = self.token_for(service).into_iter().collect();
        if service.def.github_app.is_some() {
            out.extend(self.apps.tokens_of(&service.name));
        }
        out
    }

    /// The GitHub App a service acts as: its host, the app id and key
    /// imported for it, and which installation.
    fn app_key(
        &self,
        service: &Service,
    ) -> Result<(String, u64, Vec<u8>, crate::policy::Installation), String> {
        let def = service
            .def
            .github_app
            .as_ref()
            .ok_or("this service has no GitHub App")?;
        let host = def.host();
        let missing = || {
            format!(
                "no GitHub App key is set for `{}`: import the app's private key in Settings > Credentials",
                service.name
            )
        };
        let kept = self
            .personal()
            .github_apps
            .get(&service.name)
            .filter(|k| k.host == host)
            .cloned()
            .ok_or_else(missing)?;
        if let Some(pinned) = def.app_id {
            if pinned != kept.app_id {
                return Err(format!(
                    "the key in Settings is for app {}, but the project file names app {pinned}",
                    kept.app_id
                ));
            }
        }
        let key = self
            .secrets
            .get_bytes(&secrets::app_key_account(&service.name, &host))?
            .ok_or_else(missing)?;
        Ok((host, kept.app_id, key, def.installation()?))
    }

    /// An installation token for `call` on a GitHub App service, limited to
    /// the repository the call names; and the app's host.
    fn app_token(&self, service: &Service, call: &Call) -> Result<(String, String), String> {
        let (host, app_id, key, installation) = self.app_key(service)?;
        let repo = githubapp::repo_of(call)?;
        let minted = self.apps.token(
            &githubapp::App {
                service: &service.name,
                host: &host,
                app_id,
                key: &key,
                installation,
            },
            repo.as_ref(),
            now_utc(),
        )?;
        Ok((minted.token, host))
    }

    /// The token an HTTP call carries: a GitHub App's installation token,
    /// else the stored one (if any).
    fn http_token(&self, service: &Service, call: &Call) -> Result<Option<String>, String> {
        if service.def.github_app.is_some() {
            return self.app_token(service, call).map(|(t, _)| Some(t));
        }
        Ok(self.token_for(service))
    }

    #[allow(clippy::too_many_arguments)]
    fn audit(
        &self,
        actor: &Actor,
        service: &Service,
        call: &Call,
        v: &Verdict,
        layer: &str,
        outcome: &str,
        status: Option<i64>,
        bytes: u64,
    ) {
        let tokens = self.secrets_of(service);
        let program = service.def.cli.as_ref().map(|c| c.program.as_str());
        let entry = audit::Entry {
            utc: now_utc(),
            actor: actor.label.clone(),
            service: service.name.clone(),
            transport: call.transport().to_owned(),
            rule: v.rule.clone(),
            layer: layer.to_owned(),
            call: call.display(program),
            outcome: outcome.to_owned(),
            status,
            bytes,
        };
        let secrets: Vec<&str> = tokens.iter().map(String::as_str).collect();
        if let Err(e) = self.audit.write(&entry, &secrets) {
            // The entry itself is not logged: it may name what was asked.
            eprintln!("broker: the audit log was not written: {e}");
        }
    }

    fn run(
        &self,
        actor: &Actor,
        service: &Service,
        call: &Call,
        v: &Verdict,
        outcome: &str,
        layer_label: &str,
    ) -> Answer {
        // The credential this call carries, when the broker makes one for
        // it (a GitHub App's installation token): kept out of what goes
        // back whether or not it is still kept for later calls.
        let mut minted: Option<String> = None;
        let result = match call {
            Call::Cli { argv } => {
                let (Some(def), Some(dir)) = (service.def.cli.as_ref(), self.profile_dir(service))
                else {
                    return Answer::Failed {
                        message: "no CLI transport".into(),
                    };
                };
                let env = if service.def.github_app.is_some() {
                    match self.app_token(service, call) {
                        Ok((token, host)) => {
                            let env = githubapp::cli_env(&host, &token);
                            minted = Some(token);
                            env
                        }
                        Err(e) => {
                            self.audit(actor, service, call, v, layer_label, "failed", None, 0);
                            return Answer::Failed { message: e };
                        }
                    }
                } else {
                    Vec::new()
                };
                crate::cli::run_with(def, argv, &dir, &env).map(|r| Ran {
                    transport: "cli",
                    layer: v.layer,
                    rule: v.rule.clone(),
                    say: v.say.clone(),
                    exit: r.exit,
                    stdout: Some(r.stdout),
                    stderr: Some(r.stderr),
                    status: None,
                    content_type: None,
                    location: None,
                    body: None,
                    bytes: r.bytes as u64,
                    truncated: r.truncated,
                    timed_out: r.timed_out,
                })
            }
            Call::Http { .. } => {
                let Some(def) = service.def.http.as_ref() else {
                    return Answer::Failed {
                        message: "no HTTP transport".into(),
                    };
                };
                let token = match self.http_token(service, call) {
                    Ok(t) => t,
                    Err(e) => {
                        self.audit(actor, service, call, v, layer_label, "failed", None, 0);
                        return Answer::Failed { message: e };
                    }
                };
                if service.def.github_app.is_some() {
                    minted = token.clone();
                }
                let def = &http_def(service).unwrap_or_else(|| def.clone());
                crate::http::send(def, call, token.as_deref()).map(|r| Ran {
                    transport: "http",
                    layer: v.layer,
                    rule: v.rule.clone(),
                    say: v.say.clone(),
                    exit: None,
                    stdout: None,
                    stderr: None,
                    status: Some(r.status),
                    content_type: r.content_type,
                    location: r.location,
                    body: Some(r.body),
                    bytes: r.bytes as u64,
                    truncated: r.truncated,
                    timed_out: false,
                })
            }
        };
        match result {
            Ok(mut ran) => {
                // Whatever came back, the service's token is not in it.
                let mut tokens = self.secrets_of(service);
                tokens.extend(minted.clone());
                for tok in &tokens {
                    for s in [
                        &mut ran.stdout,
                        &mut ran.stderr,
                        &mut ran.body,
                        &mut ran.location,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        *s = crate::http::redact(s, tok);
                    }
                }
                let status = ran.status.map(i64::from).or(ran.exit.map(i64::from));
                self.audit(
                    actor,
                    service,
                    call,
                    v,
                    layer_label,
                    outcome,
                    status,
                    ran.bytes,
                );
                Answer::Ran(ran)
            }
            Err(message) => {
                self.audit(actor, service, call, v, layer_label, "failed", None, 0);
                let mut tokens = self.secrets_of(service);
                tokens.extend(minted);
                let message = tokens
                    .iter()
                    .fold(message, |m, t| crate::http::redact(&m, t));
                Answer::Failed { message }
            }
        }
    }

    // ---- the window --------------------------------------------------------

    fn dto(&self, p: &Pending) -> PendingDto {
        let now = Instant::now();
        let exact = match &p.call {
            Call::Cli { argv } => Exact::Cli {
                argv: p
                    .service
                    .def
                    .cli
                    .as_ref()
                    .map(|c| c.program.clone())
                    .into_iter()
                    .chain(argv.iter().cloned())
                    .collect(),
            },
            Call::Http { method, .. } => Exact::Http {
                method: method.clone(),
                path: p.call.http_path().unwrap_or_default(),
            },
        };
        PendingDto {
            id: p.id.clone(),
            service: p.service.name.clone(),
            transport: p.call.transport(),
            kind: p.verdict.kind,
            say: p.verdict.say.clone(),
            guess: p.verdict.guess,
            highlight: p.verdict.highlight,
            layer: p.verdict.layer,
            actor: ActorDto {
                kind: p.actor.kind,
                label: p.actor.label.clone(),
                project: p.project_name.clone(),
            },
            agent_reason: p.reason.clone(),
            exact,
            age_secs: now.duration_since(p.created).as_secs(),
            expires_secs: p.expires.saturating_duration_since(now).as_secs(),
        }
    }

    /// The calls waiting for the person.
    pub fn pending(&self) -> Vec<PendingDto> {
        self.sweep();
        let inner = self.inner();
        inner
            .pending
            .iter()
            .filter(|p| matches!(p.state, State::Waiting))
            .map(|p| self.dto(p))
            .collect()
    }

    fn waiting(&self, id: &str) -> Result<Pending, String> {
        self.sweep();
        self.inner()
            .pending
            .iter()
            .find(|p| p.id == id && matches!(p.state, State::Waiting))
            .cloned()
            .ok_or_else(|| "that call is no longer waiting".to_owned())
    }

    /// The override an "always" of `scope` on `p` would add.
    fn always_override(
        &self,
        p: &Pending,
        effect: Effect,
        scope: OverrideScope,
    ) -> Result<Override, String> {
        let (rule, words, say) = match scope {
            OverrideScope::Exact => {
                let words = p.call.words();
                let rule = match &p.call {
                    Call::Http { method, .. } => {
                        let path = p.call.http_path().unwrap_or_default();
                        format!("{method} {}", path.split('?').next().unwrap_or("/"))
                    }
                    Call::Cli { .. } => p.call.display(None),
                };
                let say = (!p.verdict.guess).then(|| p.verdict.say.clone());
                (rule, Some(words), say)
            }
            OverrideScope::Shape => {
                let rule = match (&p.verdict.shape, p.verdict.layer) {
                    (Some(s), Layer::Baseline | Layer::Override) => s.clone(),
                    _ => decide::shape_of_call(&p.call).ok_or(
                        "this call has words a rule cannot hold; only \"this exact call\" can be kept",
                    )?,
                };
                let (_, pattern) = parse_rule_text(&rule)?;
                let template = p
                    .service
                    .rules
                    .iter()
                    .find(|r| r.text == rule)
                    .and_then(|r| r.say.clone())
                    // A rule without its own words reads as its pack's
                    // entry for the same shape, when the pack has one.
                    .or_else(|| {
                        let pack = crate::catalog::pack(p.service.def.pack.as_deref()?)?;
                        pack.entries
                            .iter()
                            .find(|e| e.pattern == rule)
                            .map(|e| e.say.to_owned())
                    });
                let say = decide::shape_sentence(template.as_deref(), &pattern);
                (rule, None, Some(say))
            }
        };
        Ok(Override {
            id: random_id(),
            service: p.service.name.clone(),
            effect,
            rule,
            say,
            scope,
            created_utc: now_utc(),
            from_ask: Some(format!("{} asked: {}", p.actor.label, p.verdict.say)),
            words,
        })
    }

    /// What "Always allow…" with `scope` would keep, in plain words.
    pub fn preview_always(&self, id: &str, scope: OverrideScope) -> Result<Preview, String> {
        let p = self.waiting(id)?;
        let o = self.always_override(&p, Effect::Allow, scope)?;
        let say = match (&o.say, scope) {
            (Some(s), OverrideScope::Exact) => format!("Always allow exactly this: {s}"),
            (Some(s), OverrideScope::Shape) => format!("Always allow: {s}"),
            (None, _) => format!("Always allow on {}: {}", o.service, o.rule),
        };
        Ok(Preview {
            rule: format!("allow: {}", o.rule),
            say,
        })
    }

    /// The person decides on waiting call `id`, from the app's window.
    /// `focused`: the window is in front. Every approval needs it, so a key
    /// prompt (or, with the gate off, the plain confirmation that stands for
    /// it) is never answered in the background.
    pub fn decide(
        &self,
        id: &str,
        decision: Decision,
        scope: Option<OverrideScope>,
        focused: bool,
    ) -> Result<(), String> {
        let p = self.waiting(id)?;
        if !focused && !matches!(decision, Decision::Deny | Decision::AlwaysDeny) {
            return Err(NOT_FOCUSED.to_owned());
        }
        let call_hash = tagged_hash(
            "broker-call",
            &serde_json::json!({
                "id": p.id,
                "service": p.service.name,
                "call": p.call.display(None),
            }),
        );
        let description = format!(
            "{} — {} asks through {}",
            p.verdict.say, p.actor.label, p.service.name
        );
        match decision {
            Decision::Deny => self.finish(id, None, "denied by you"),
            Decision::AlwaysDeny => {
                let o = self.always_override(&p, Effect::Deny, scope.unwrap_or_default())?;
                self.edit_personal(|pers| {
                    pers.overrides.push(o);
                    Ok(())
                })?;
                self.finish(id, None, "denied by your override")
            }
            Decision::Once => {
                self.gate
                    .approve_call(&p.service.name, &call_hash, &description)?;
                let label = if p.verdict.layer == Layer::Unknown {
                    "one-time"
                } else {
                    p.verdict.layer.as_str()
                };
                self.finish(id, Some(label.to_owned()), "")
            }
            Decision::Window => {
                if p.verdict.layer == Layer::Unknown {
                    return Err("a call not in the policy can be approved once or kept as an override, not for a while".to_owned());
                }
                let minutes = if self.gate.gate_off() {
                    DEFAULT_WINDOW_MINUTES
                } else {
                    self.gate.window_minutes().filter(|m| *m > 0).ok_or(
                        "Approving for a while uses the approval window, which is off (Settings > Security)",
                    )?
                };
                self.gate
                    .approve_call(&p.service.name, &call_hash, &description)?;
                self.inner().windows.push(Window {
                    project: p.project,
                    service: p.service.name.clone(),
                    layer: p.verdict.layer,
                    rule: p.verdict.rule.clone(),
                    until: Instant::now() + Duration::from_secs(u64::from(minutes) * 60),
                });
                self.finish(id, Some(p.verdict.layer.as_str().to_owned()), "")
            }
            Decision::AlwaysAllow => {
                let o = self.always_override(&p, Effect::Allow, scope.unwrap_or_default())?;
                let what = match &o.say {
                    Some(say) => format!("{say} (rule `{}`)", o.rule),
                    None => format!("`{}`", o.rule),
                };
                self.gate.approve_loosening(
                    &o.content_hash(),
                    &format!("Always allow on {}, without asking: {what}", o.service),
                )?;
                self.edit_personal(|pers| {
                    pers.overrides.push(o);
                    Ok(())
                })?;
                self.finish(id, Some("override".to_owned()), "")
            }
        }
    }

    fn finish(&self, id: &str, approved: Option<String>, why: &str) -> Result<(), String> {
        let denied = {
            let mut inner = self.inner();
            let p = inner
                .pending
                .iter_mut()
                .find(|p| p.id == id && matches!(p.state, State::Waiting))
                .ok_or("that call is no longer waiting")?;
            let now = Instant::now();
            match approved {
                Some(layer_label) => {
                    p.state = State::Approved {
                        at: now,
                        layer_label,
                    };
                    None
                }
                None => {
                    p.state = State::Denied {
                        why: why.to_owned(),
                    };
                    p.finished = Some(now);
                    Some(p.clone())
                }
            }
        };
        if let Some(p) = denied {
            self.audit(
                &p.actor,
                &p.service,
                &p.call,
                &p.verdict,
                p.verdict.layer.as_str(),
                "denied",
                None,
                0,
            );
        }
        self.changed(None);
        Ok(())
    }

    // ---- Settings ----------------------------------------------------------

    /// What Settings shows.
    pub fn state(&self) -> StateDto {
        let p = self.personal();
        let mut services: Vec<ServiceState> = Vec::new();
        for b in self.baselines.all() {
            if let Some(problem) = &b.problem {
                services.push(ServiceState {
                    name: String::new(),
                    layer: "baseline",
                    http: None,
                    cli: None,
                    git: None,
                    github_app: None,
                    projects: vec![b.name.clone()],
                    problem: Some(problem.clone()),
                });
                continue;
            }
            for s in &b.services {
                let st = self.service_state(s, "baseline");
                match services.iter_mut().find(|x| {
                    x.layer == "baseline"
                        && x.name == st.name
                        && x.http.as_ref().map(|h| &h.base) == st.http.as_ref().map(|h| &h.base)
                        && x.cli.as_ref().map(|c| &c.program) == st.cli.as_ref().map(|c| &c.program)
                }) {
                    Some(x) => x.projects.push(b.name.clone()),
                    None => {
                        let mut st = st;
                        st.projects.push(b.name.clone());
                        services.push(st);
                    }
                }
            }
        }
        for (name, ps) in &p.services {
            let counts = self.personal_service_counts(name, ps);
            let mut st = match Service::parse(name, &ps.def) {
                Ok(s) => self.service_state(&s, "personal"),
                Err(e) => ServiceState {
                    name: name.clone(),
                    layer: "personal",
                    http: None,
                    cli: None,
                    git: None,
                    github_app: None,
                    projects: vec![],
                    problem: Some(e),
                },
            };
            if !counts && st.problem.is_none() {
                st.problem = Some("not approved with your key, so it is not used".to_owned());
            }
            services.push(st);
        }
        let overrides = p
            .overrides
            .iter()
            .map(|o| OverrideState {
                id: o.id.clone(),
                service: o.service.clone(),
                effect: o.effect,
                rule: o.rule.clone(),
                say: o.say.clone(),
                scope: o.scope,
                created_utc: audit::rfc3339(o.created_utc),
                from_ask: o.from_ask.clone(),
                active: o.effect != Effect::Allow || self.gate.loosening_granted(&o.content_hash()),
            })
            .collect();
        StateDto {
            services,
            overrides,
            options: OptionsState {
                one_time_unknown: self.one_time_on(&p),
                wait_minutes: p.options.wait_minutes,
            },
            gate_off: self.gate.gate_off(),
        }
    }

    fn service_state(&self, s: &Service, layer: &'static str) -> ServiceState {
        ServiceState {
            name: s.name.clone(),
            layer,
            http: s.def.http.as_ref().map(|h| {
                let network_host = crate::http::network_key_of(&h.base);
                HttpState {
                    base: h.base.clone(),
                    token_set: self.token_for(s).is_some(),
                    network_allowed: network_host
                        .as_deref()
                        .is_some_and(|k| self.gate.plain_http_allowed(&s.name, k)),
                    network_host,
                }
            }),
            cli: s.def.cli.as_ref().map(|c| CliState {
                program: c.program.clone(),
                logged_in: self.profile_dir(s).and_then(|d| {
                    let has_any = std::fs::read_dir(&d)
                        .map(|mut rd| {
                            rd.any(|e| {
                                e.ok().is_some_and(|e| {
                                    let n = e.file_name();
                                    n != "tmp"
                                        && n != "AppData"
                                        && n != ".config"
                                        && n != ".cache"
                                        && n != ".local"
                                })
                            })
                        })
                        .unwrap_or(false);
                    // A login leaves files behind; whether they are still a
                    // valid login only the CLI can say.
                    (!has_any).then_some(false)
                }),
            }),
            git: s.def.git.as_ref().map(|g| GitState {
                host: g.host.clone(),
            }),
            github_app: s.def.github_app.as_ref().map(|a| {
                let host = a.host();
                let kept = self
                    .personal()
                    .github_apps
                    .get(&s.name)
                    .filter(|k| k.host == host)
                    .cloned();
                let key_set = kept.is_some()
                    && self
                        .secrets
                        .get_bytes(&secrets::app_key_account(&s.name, &host))
                        .ok()
                        .flatten()
                        .is_some();
                GithubAppState {
                    installation: match a.installation() {
                        Ok(crate::policy::Installation::Id(n)) => n.to_string(),
                        _ => "auto".to_owned(),
                    },
                    config_app_id: a.app_id,
                    app_id: kept.as_ref().map(|k| k.app_id),
                    key_set,
                    key_fingerprint: kept.as_ref().map(|k| k.key_fingerprint.clone()),
                    tested: kept
                        .as_ref()
                        .and_then(|k| k.tested.as_ref())
                        .filter(|_| key_set)
                        .map(TestState::from),
                    host,
                }
            }),
            projects: Vec::new(),
            problem: None,
        }
    }

    /// Every distinct HTTP origin a service of this name reaches, across the
    /// projects and the person's own services.
    fn origins_of(&self, name: &str) -> Vec<String> {
        let p = self.personal();
        let mut out: Vec<String> = self
            .baselines
            .all()
            .into_iter()
            .flat_map(|b| b.services)
            .filter(|s| s.name == name)
            .filter_map(|s| s.def.http.and_then(|h| crate::http::origin_of(&h.base)))
            .collect();
        if let Some(ps) = p.services.get(name) {
            if let Some(o) = ps
                .def
                .http
                .as_ref()
                .and_then(|h| crate::http::origin_of(&h.base))
            {
                out.push(o);
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Keep `token` for service `name`. Never read back by the window.
    pub fn set_token(&self, name: &str, token: &str) -> Result<(), String> {
        let token = secrets::check_token(token)?;
        let origins = self.origins_of(name);
        match origins.as_slice() {
            [] => Err(format!("no service `{name}` reaches a host over http")),
            [origin] => self.secrets.set(&secrets::account(name, origin), token),
            many => Err(format!(
                "`{name}` is declared with {} different hosts ({}); give the services different names",
                many.len(),
                many.join(", ")
            )),
        }
    }

    pub fn clear_token(&self, name: &str) -> Result<(), String> {
        for origin in self.origins_of(name) {
            self.secrets.clear(&secrets::account(name, &origin))?;
        }
        Ok(())
    }

    /// The services named `name` that act as a GitHub App (in a project's
    /// trusted file, or the person's own), and the one host they share.
    fn app_service(&self, name: &str) -> Result<(Service, String), String> {
        let p = self.personal();
        let mut found: Vec<Service> = self
            .baselines
            .all()
            .into_iter()
            .filter(|b| b.problem.is_none())
            .flat_map(|b| b.services)
            .filter(|s| s.name == name && s.def.github_app.is_some())
            .collect();
        if let Some(ps) = p.services.get(name) {
            if ps.def.github_app.is_some() && self.personal_service_counts(name, ps) {
                if let Ok(s) = Service::parse(name, &ps.def) {
                    found.push(s);
                }
            }
        }
        let mut hosts: Vec<String> = found
            .iter()
            .filter_map(|s| s.def.github_app.as_ref().map(|a| a.host()))
            .collect();
        hosts.sort();
        hosts.dedup();
        match (found.into_iter().next(), hosts.as_slice()) {
            (None, _) => Err(format!("no service `{name}` acts as a GitHub App")),
            (Some(s), [host]) => Ok((s, host.clone())),
            (Some(_), many) => Err(format!(
                "`{name}` is declared as a GitHub App on {} different hosts ({}); give the services different names",
                many.len(),
                many.join(", ")
            )),
        }
    }

    /// Import the private key of GitHub App `app_id` for service `name`
    /// (the `.pem` text). Adding or replacing a credential needs the
    /// person's key; the key is kept in the OS keychain and never shown
    /// again.
    pub fn set_github_app(&self, name: &str, app_id: u64, key_text: &str) -> Result<(), String> {
        if app_id == 0 {
            return Err("the App ID is the number on the app's page on GitHub".to_owned());
        }
        let (service, host) = self.app_service(name)?;
        if let Some(pinned) = service.def.github_app.as_ref().and_then(|a| a.app_id) {
            if pinned != app_id {
                return Err(format!(
                    "the project file names app {pinned} for `{name}`, not {app_id}"
                ));
            }
        }
        let der = githubapp::key_from_text(key_text)?;
        let fp = githubapp::fingerprint(&der)?;
        let replacing = self.personal().github_apps.contains_key(name);
        let hash = tagged_hash(
            "broker-credential",
            &serde_json::json!({
                "action": "set",
                "service": name,
                "host": host,
                "appId": app_id,
                "key": fp,
            }),
        );
        self.gate.approve_credential(
            name,
            &hash,
            &format!(
                "{} the private key of GitHub App {app_id} for the service {name} on {host} (key {fp}): agents' calls through it then act as that app",
                if replacing { "Replace" } else { "Keep" }
            ),
        )?;
        self.secrets
            .set_bytes(&secrets::app_key_account(name, &host), &der)?;
        self.apps.forget(name);
        self.edit_personal(|p| {
            p.github_apps.insert(
                name.to_owned(),
                GithubAppSettings {
                    app_id,
                    host: host.clone(),
                    key_fingerprint: fp.clone(),
                    set_utc: now_utc(),
                    tested: None,
                },
            );
            Ok(())
        })
    }

    /// Remove the GitHub App key of service `name`: needs the person's key
    /// too (a credential change either way).
    pub fn clear_github_app(&self, name: &str) -> Result<(), String> {
        let kept = self
            .personal()
            .github_apps
            .get(name)
            .cloned()
            .ok_or_else(|| format!("no GitHub App key is set for `{name}`"))?;
        let hash = tagged_hash(
            "broker-credential",
            &serde_json::json!({
                "action": "clear",
                "service": name,
                "host": kept.host,
                "key": kept.key_fingerprint,
            }),
        );
        self.gate.approve_credential(
            name,
            &hash,
            &format!(
                "Remove the private key of GitHub App {} for the service {name}",
                kept.app_id
            ),
        )?;
        self.secrets
            .clear(&secrets::app_key_account(name, &kept.host))?;
        self.apps.forget(name);
        self.edit_personal(|p| {
            p.github_apps.shift_remove(name);
            Ok(())
        })
    }

    /// Test the GitHub App of service `name`: GitHub knows the app by its
    /// key, where it is installed, and a token can be made. Reports the app
    /// and the accounts, never a token; Settings shows the last success.
    pub fn test_github_app(&self, name: &str) -> Result<githubapp::TestReport, String> {
        let (service, _) = self.app_service(name)?;
        let (host, app_id, key, installation) = self.app_key(&service)?;
        let report = self.apps.test(
            &githubapp::App {
                service: name,
                host: &host,
                app_id,
                key: &key,
                installation,
            },
            now_utc(),
        );
        let report = match report {
            Ok(r) => r,
            Err(e) => {
                let secrets = self.apps.tokens_of(name);
                return Err(secrets.iter().fold(e, |m, t| crate::http::redact(&m, t)));
            }
        };
        self.edit_personal(|p| {
            if let Some(k) = p.github_apps.get_mut(name) {
                k.tested = Some(report.clone());
            }
            Ok(())
        })?;
        Ok(report)
    }

    /// The CLI login of service `name`: its program, the login arguments,
    /// the environment and the profile folder it runs in. The app opens a
    /// terminal with it; the person logs in there.
    pub fn login_command(&self, name: &str) -> Result<LoginCommand, String> {
        let p = self.personal();
        let service = self
            .baselines
            .all()
            .into_iter()
            .filter(|b| b.problem.is_none())
            .flat_map(|b| b.services)
            .find(|s| s.name == name && s.def.cli.is_some())
            .or_else(|| {
                let ps = p.services.get(name)?;
                if !self.personal_service_counts(name, ps) {
                    return None;
                }
                Service::parse(name, &ps.def).ok()
            })
            .ok_or_else(|| format!("no service `{name}` has a CLI"))?;
        let def = service.def.cli.clone().ok_or("no CLI")?;
        if def.login.is_empty() {
            // Running the program bare is not a login, and the broker does
            // not guess one: the service's author names it.
            return Err(format!(
                "`{name}` declares no login command: add the words that log its CLI in as `login:` under its `cli:`"
            ));
        }
        let dir = self.profile_dir(&service).ok_or("no CLI")?;
        crate::cli::prepare_profile(&dir)?;
        let program = crate::cli::resolve(&def.program)?;
        let env = crate::cli::child_env(&def, &dir, &|n| std::env::var(n).ok());
        Ok(LoginCommand {
            program: program.display().to_string(),
            args: def.login.clone(),
            env,
            dir,
        })
    }

    /// Add a personal service: it adds a host agents can reach, so it is a
    /// loosening and needs the person's key.
    pub fn add_service(&self, new: NewService) -> Result<(), String> {
        Service::parse(&new.name, &new.def)?;
        if self
            .baselines
            .all()
            .iter()
            .any(|b| b.services.iter().any(|s| s.name == new.name))
        {
            return Err(format!(
                "a project already declares `{}`; pick another name",
                new.name
            ));
        }
        self.gate.approve_loosening(
            &service_hash(&new.name, &new.def),
            &format!("Add the service {} for agents to reach", new.name),
        )?;
        self.edit_personal(|p| {
            p.services.insert(
                new.name.clone(),
                PersonalService {
                    def: new.def.clone(),
                    created_utc: now_utc(),
                },
            );
            Ok(())
        })
    }

    pub fn remove_service(&self, name: &str) -> Result<(), String> {
        self.edit_personal(|p| {
            p.services
                .shift_remove(name)
                .map(|_| ())
                .ok_or_else(|| format!("no personal service `{name}`"))
        })
    }

    pub fn remove_override(&self, id: &str) -> Result<(), String> {
        self.edit_personal(|p| {
            let before = p.overrides.len();
            p.overrides.retain(|o| o.id != id);
            if p.overrides.len() == before {
                Err("no such override".to_owned())
            } else {
                Ok(())
            }
        })
    }

    /// Set an option. Turning the one-time ask on lets calls nobody wrote a
    /// rule for reach the person at all, so it needs the key; turning it off
    /// does not.
    pub fn set_option(&self, name: &str, value: &serde_json::Value) -> Result<(), String> {
        match name {
            "oneTimeUnknown" => {
                let on = value.as_bool().ok_or("oneTimeUnknown is true or false")?;
                if on {
                    self.gate.approve_loosening(
                        ONE_TIME_OPTION_HASH,
                        "Let agents ask once about calls that are not in the policy",
                    )?;
                }
                self.edit_personal(|p| {
                    p.options.one_time_unknown = on;
                    Ok(())
                })
            }
            "waitMinutes" => {
                let m = value
                    .as_u64()
                    .filter(|m| (1..=u64::from(MAX_WAIT_MINUTES)).contains(m))
                    .ok_or(format!("waitMinutes is 1 to {MAX_WAIT_MINUTES}"))?;
                self.edit_personal(|p| {
                    p.options.wait_minutes = m as u32;
                    Ok(())
                })
            }
            other => Err(format!("no option `{other}`")),
        }
    }

    pub fn audit_log(&self, q: &audit::Query) -> Vec<audit::Entry> {
        self.audit.query(q)
    }

    /// The services a caller may use, for its own listing: names,
    /// transports and rules, never a token or a profile.
    pub fn services_for(&self, project: Option<u32>) -> Vec<serde_json::Value> {
        let p = self.personal();
        let mut names: Vec<String> = Vec::new();
        if let Some(b) = project.and_then(|id| self.baselines.project(id)) {
            if b.problem.is_none() {
                names.extend(b.services.iter().map(|s| s.name.clone()));
            }
        }
        for n in p.services.keys() {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
        names
            .iter()
            .filter_map(|n| self.find_service(project, n, &p))
            .map(|(s, layer, _)| {
                serde_json::json!({
                    "name": s.name,
                    "layer": layer,
                    "http": s.def.http.as_ref().map(|h| h.base.clone()),
                    "cli": s.def.cli.as_ref().map(|c| c.program.clone()),
                    "git": s.def.git.as_ref().map(|g| g.host.clone()),
                    "rules": s.rules.iter().map(|r| format!("{}: {}", r.effect.as_str(), r.text)).collect::<Vec<_>>(),
                })
            })
            .collect()
    }
}
