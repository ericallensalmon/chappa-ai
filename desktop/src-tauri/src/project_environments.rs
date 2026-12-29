//! Project environments in the app: what each project's `environments:`
//! section (and the person's overlay) describes, whether each environment
//! is still right, its verify and draft hooks, and what an automation run
//! may use (see [`project_model::environments`] for the format and the
//! staleness rules).
//!
//! # Trust
//!
//! Hooks are commands like any other in `chappa.yml`: they run only while
//! the file on disk is the content the person trusted, and only while the
//! files the environments' commands name are the ones they were when the
//! project was trusted (their digest is kept at that moment). An overlay is
//! a file in the app's own config: its hooks run only while it is the
//! content the person trusted for that project with the security key, and
//! never in a project whose file is not trusted. Nothing here can trust
//! anything; the trust prompt and the overlay's own trust action do.
//!
//! # Verify and draft
//!
//! A verify runs when an automation run needs a stale environment (or,
//! for `when: before-use`, before a run first uses it), or when the person
//! asks. A pass renews the environment silently. A failure makes it stale
//! and, when it has a `draft` hook, runs that with the verify's output: what
//! it proposes is kept as a draft (`automation_drafts`, kind `environment`)
//! and waits in Needs you. Nothing proposed is ever written until the person
//! confirms it, and a confirmation of a draft made against a description
//! that has changed since is refused. A failure is not retried on its own
//! while nothing it ran against changed.
//!
//! Hooks given as an agent prompt are described and shown, but the app does
//! not run them: an environment whose verify is a prompt waits for the
//! person to verify it.
//!
//! # Credentials
//!
//! An environment names the credentials it needs; their values are never
//! in the description. One the credential broker cannot serve marks the
//! environment as needing the person, and a run that wants it waits.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use project_model::environments::{
    self as envs, Described, EnvState, Environment, Environments, Origin, UseGate, VerifyResult,
    When,
};
use project_model::projects::ProjectStore;
use project_model::yml::{CommandLine, ProjectYml};
use rusqlite::params;
use serde::Serialize;
use stack_core::content_trust::ContentSet;
use stack_core::yaml::Value as YamlValue;

use crate::automation_engine::{EnvReady, EnvRequest, EnvSummary, EnvUse};
use crate::automation_runs::{self as runs, DraftRow, NewDraft};
use crate::coordination::{now_ms, Coordination};

/// The event the app emits when anything shown about environments changed.
pub const CHANGED_EVENT: &str = "project-environments-changed";

/// The draft kind of a proposed environment update.
pub const DRAFT_KIND: &str = "environment";

/// The folder of the personal overlays, in the app's config.
pub const OVERLAY_DIR: &str = "environment-overlays";

/// The largest overlay file read.
pub const MAX_OVERLAY_BYTES: u64 = 256 * 1024;

/// How long a hook may run before it is stopped.
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(600);

/// The most a draft hook may propose.
pub const MAX_PROPOSAL_BYTES: usize = 64 * 1024;

/// The most of a hook's output read (the rest is drained and dropped).
const MAX_READ_BYTES: usize = 256 * 1024;

// ---- trust ---------------------------------------------------------------------

fn words(cmd: &CommandLine) -> Vec<String> {
    match cmd {
        CommandLine::Argv(w) => w.clone(),
        CommandLine::Shell(line) => line.split_whitespace().map(str::to_owned).collect(),
    }
}

/// The files the environments' commands name, read against the project
/// folder as the trust reads a command's files.
pub fn environment_scripts<'a>(
    root: &Path,
    list: impl IntoIterator<Item = &'a Environment>,
) -> ContentSet {
    let mut set = ContentSet::new();
    for env in list {
        for (_, cmd) in env.commands() {
            let argv = words(cmd);
            set.add_argv(root, root, &argv);
            stack_core::dependency_trust::add_dependency_files(&mut set, root, root, &argv);
        }
    }
    set
}

/// The file's own environments; an empty set when it has none (a section
/// that does not read never gets this far: the file does not load).
pub fn file_section(yml: &ProjectYml) -> Environments {
    yml.environments
        .as_ref()
        .and_then(|v| envs::parse(v).ok())
        .unwrap_or_default()
}

/// Called as the person trusts project `id`: keep the digest of the files
/// its environments' commands name, as trusted.
pub fn keep_trusted_scripts(store: &mut ProjectStore, id: u32, root: &Path, yml: &ProjectYml) {
    let section = file_section(yml);
    let digest = (!section.envs.is_empty())
        .then(|| environment_scripts(root, section.envs.values()).digest());
    if let Err(err) = store.set_trusted_environment_scripts(id, digest) {
        log::warn!("[environments] project {id}: the trusted digest was not kept: {err}");
    }
}

/// What the trust prompt shows of a section: every command and agent
/// prompt it names, exactly as written.
pub fn trust_lines(section: &Environments) -> Vec<String> {
    let mut out = Vec::new();
    for (name, env) in &section.envs {
        for (field, cmd) in env.commands() {
            out.push(format!("Environment `{name}` {field}: {}", cmd.display()));
        }
        for (field, hook) in [("verify", &env.verify), ("draft", &env.draft)] {
            if let Some(prompt) = hook.as_ref().and_then(|h| h.prompt.as_deref()) {
                out.push(format!(
                    "Environment `{name}` {field}: an agent prompt (shown, not run by the app): {prompt}"
                ));
            }
        }
    }
    out
}

/// [`trust_lines`] of a project file's bytes.
pub fn trust_lines_of(bytes: &[u8]) -> Vec<String> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|t| ProjectYml::parse(t).ok())
        .map(|y| trust_lines(&file_section(&y)))
        .unwrap_or_default()
}

/// Why the hooks whose files are `set` may not run, given the digest kept
/// when they were trusted; `None` when they may.
pub fn scripts_refusal(set: &ContentSet, trusted: Option<&str>) -> Option<String> {
    if let Some(r) = set.refusal() {
        return Some(format!(
            "the files its commands name cannot be trusted: {r}"
        ));
    }
    match trusted {
        Some(d) if d == set.digest() => None,
        None if set.is_empty() => None,
        _ => Some(
            "a file the environments' commands name is not what it was when the project was trusted: trust the project again".into(),
        ),
    }
}

/// The trust hash of an overlay: its text and the files its commands name.
pub fn overlay_hash(bytes: &[u8], scripts: &ContentSet) -> String {
    let text = format!(
        "{}:{}",
        project_model::hash::content_hash(bytes),
        scripts.digest()
    );
    project_model::hash::content_hash(text.as_bytes())
}

/// What an overlay's trust grant is kept for: the project, as the overlay
/// of it (a grant for the project's own file never counts for it).
pub fn overlay_target(root: &Path) -> String {
    format!(
        "{}#environment-overlay",
        crate::touch_gate::project_target(root)
    )
}

/// Why the broker cannot serve credential `name`, `None` when it can.
pub fn credential_problem(state: Option<&broker::engine::StateDto>, name: &str) -> Option<String> {
    let Some(state) = state else {
        return Some(format!(
            "the credential broker is not running, so `{name}` cannot be served"
        ));
    };
    let Some(s) = state.services.iter().find(|s| s.name == name) else {
        return Some(format!("the credential broker has no service `{name}`"));
    };
    if let Some(p) = &s.problem {
        return Some(format!("the credential broker cannot serve `{name}`: {p}"));
    }
    let ready = s.http.as_ref().is_some_and(|h| h.token_set)
        || s.cli.as_ref().is_some_and(|c| c.logged_in != Some(false))
        || s.git.is_some()
        || s.github_app.is_some();
    (!ready).then(|| format!("the credential broker holds no token or login for `{name}` yet"))
}

// ---- the parts -------------------------------------------------------------------

/// The personal overlay of one project, as read now.
#[derive(Debug, Clone, Default)]
pub struct OverlayInfo {
    pub path: PathBuf,
    pub exists: bool,
    /// It does not read, or its files cannot be trusted.
    pub problem: Option<String>,
    /// Its trust hash now (`None` without a readable file).
    pub hash: Option<String>,
    pub trusted: bool,
    /// What trusting it would let run.
    pub lines: Vec<String>,
}

/// One project's environments as read now.
#[derive(Debug, Clone)]
pub struct ProjectEnvs {
    pub id: u32,
    pub name: String,
    pub root: PathBuf,
    pub envs: IndexMap<String, Described>,
    /// Why the project's file is not trusted as it is, when it is not.
    pub untrusted: Option<String>,
    /// Why the file's hooks may not run now; `None` when they may.
    pub file_hooks: Option<String>,
    /// The same for the overlay's hooks.
    pub overlay_hooks: Option<String>,
    pub overlay: OverlayInfo,
}

impl ProjectEnvs {
    /// Why `d`'s hooks may not run now.
    pub fn hooks_refusal(&self, d: &Described) -> Option<String> {
        match d.origin {
            Origin::File => self.file_hooks.clone(),
            Origin::Overlay => self.overlay_hooks.clone(),
        }
    }
}

/// Where environments are read and kept. The app's own is [`AppSource`].
pub trait EnvSource: Send + Sync {
    fn project_ids(&self) -> Vec<u32>;
    fn project(&self, id: u32) -> Result<ProjectEnvs, String>;
    fn state(&self, id: u32, name: &str) -> Option<EnvState>;
    fn save_state(&self, id: u32, name: &str, state: EnvState) -> Result<(), String>;
    /// Whether the overlay `info` describes is trusted as it is now: it reads,
    /// its hash is the one kept when the person trusted it, and the key's grant
    /// for exactly that hash holds (`granted`).
    pub fn overlay_trusted(
        info: &OverlayInfo,
        kept: Option<&str>,
        granted: impl Fn(&str) -> bool,
    ) -> bool {
        info.problem.is_none()
            && info
                .hash
                .as_deref()
                .is_some_and(|h| kept == Some(h) && granted(h))
    }

    /// Why the overlay's hooks may not run, `None` when they may. The overlay
    /// never widens trust: in a project whose file is not trusted (`untrusted`),
    /// its hooks do not run either.
    pub fn overlay_hooks_refusal(untrusted: Option<&str>, info: &OverlayInfo) -> Option<String> {
        if let Some(why) = untrusted {
            return Some(why.to_owned());
        }
        if let Some(why) = &info.problem {
            return Some(why.clone());
        }
        (!info.trusted).then(|| {
            "the personal overlay is not trusted as it is now: trust it in the project's settings"
                .to_owned()
        })
    }

    /// Why credential `name` cannot be served, `None` when it can.
    fn credential(&self, name: &str) -> Option<String>;
    /// Write a confirmed update of environment `name` where it is described.
    fn write(
        &self,
        id: u32,
        name: &str,
        origin: Origin,
        value: YamlValue,
        carry_trust: bool,
    ) -> Result<(), String>;
}

/// How a hook ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookOutput {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// How hooks run. The app's own is [`AppHooks`].
pub trait HookRunner: Send + Sync {
    fn run(
        &self,
        root: &Path,
        cmd: &CommandLine,
        vars: &[(String, String)],
        stdin: &str,
    ) -> HookOutput;
}

// ---- the service ---------------------------------------------------------------

#[derive(Default)]
struct Live {
    /// (project, environment) being verified now.
    verifying: BTreeSet<(u32, String)>,
    /// When a run first asked for an environment with a before-use verify:
    /// (run, project, environment) to the time.
    asked: BTreeMap<(String, u32, String), i64>,
}

struct ServiceInner {
    source: Arc<dyn EnvSource>,
    hooks: Arc<dyn HookRunner>,
    store: Coordination,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Hooks run on a thread of their own (the app) or at once (tests).
    background: bool,
    live: Mutex<Live>,
    notify: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// The environments of every project, their verify and draft hooks, and
/// what automation runs may use.
#[derive(Clone)]
pub struct EnvService {
    inner: Arc<ServiceInner>,
}

/// What is known of one environment now.
struct Assessment {
    reasons: Vec<envs::Stale>,
    state: Option<EnvState>,
    /// What waits on the person, one sentence each.
    needs_you: Vec<String>,
    needs: Vec<NeedDto>,
    verifying: bool,
    drafts: Vec<DraftRow>,
}

impl EnvService {
    pub fn new(
        source: Arc<dyn EnvSource>,
        hooks: Arc<dyn HookRunner>,
        store: Coordination,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
        background: bool,
    ) -> EnvService {
        EnvService {
            inner: Arc::new(ServiceInner {
                source,
                hooks,
                store,
                clock,
                background,
                live: Mutex::new(Live::default()),
                notify: Mutex::new(None),
            }),
        }
    }

    /// Called after anything shown about environments changed.
    pub fn set_notify(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *self.inner.notify.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    fn notify(&self) {
        let f = self
            .inner
            .notify
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(f) = f {
            f();
        }
    }

    fn now(&self) -> i64 {
        (self.inner.clock)()
    }

    fn live(&self) -> std::sync::MutexGuard<'_, Live> {
        self.inner.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn verifying(&self, id: u32, name: &str) -> bool {
        self.live().verifying.contains(&(id, name.to_owned()))
    }

    /// Whether a run may work in an environment now (see
    /// [`crate::automation_engine::Environments`]).
    pub fn readiness(&self, req: &EnvRequest<'_>) -> EnvReady {
        let name = req.name;
        let p = match self.inner.source.project(req.project_id) {
            Ok(p) => p,
            Err(why) => return EnvReady::Wait(why),
        };
        let Some(d) = p.envs.get(name) else {
            return EnvReady::Refuse(format!("{} describes no environment `{name}`", p.name));
        };
        if let Some(why) = &p.untrusted {
            return EnvReady::Wait(why.clone());
        }
        for need in &d.env.needs {
            if let Some(why) = self.inner.source.credential(need) {
                return EnvReady::Wait(format!("the environment `{name}` needs you: {why}"));
            }
        }
        let now = self.now();
        let derived = envs::hash_derived(&p.root, &d.env);
        let state = self.inner.source.state(p.id, name);
        let reasons = envs::stale_reasons(&d.env, state.as_ref(), now, &derived);
        let before_use = !req.held
            && d.env
                .verify
                .as_ref()
                .is_some_and(|h| h.when == When::BeforeUse);
        let verified_for_this_run = before_use && {
            let key = (req.run_id.to_owned(), p.id, name.to_owned());
            let asked = *self.live().asked.entry(key).or_insert(now);
            state
                .as_ref()
                .and_then(|s| s.last_verify.as_ref())
                .is_some_and(|r| r.ok && r.at_ms >= asked)
        };
        if reasons.is_empty() && (!before_use || verified_for_this_run) {
            return EnvReady::Go(EnvUse {
                exclusive: d.env.exclusive,
                ask_person: d.env.use_gate == UseGate::Person,
            });
        }
        if self.verifying(p.id, name) {
            return EnvReady::Wait(format!("the environment `{name}` is being verified"));
        }
        let why = if reasons.is_empty() {
            "it is verified before each use".to_owned()
        } else {
            reasons_text(&reasons)
        };
        if d.env.verify.as_ref().and_then(|h| h.run.as_ref()).is_none() {
            return EnvReady::Wait(format!(
                "the environment `{name}` is stale ({why}); it waits for you to verify it in the project's settings"
            ));
        }
        if envs::failure_is_current(&d.env, state.as_ref(), &derived) {
            return EnvReady::Wait(format!(
                "the environment `{name}` failed its verify; it waits for you in Needs you"
            ));
        }
        if let Some(refusal) = p.hooks_refusal(d) {
            return EnvReady::Wait(format!(
                "the environment `{name}` cannot be verified: {refusal}"
            ));
        }
        match self.start_verify(p.id, name, Some(req.run_id)) {
            Ok(()) if self.verifying(p.id, name) => {
                EnvReady::Wait(format!("the environment `{name}` is being verified"))
            }
            // Verified at once (hooks that run inline): look again next time.
            Ok(()) => EnvReady::Wait(format!("the environment `{name}` was just verified")),
            Err(why) => EnvReady::Wait(why),
        }
    }

    /// The facts and agents' context of project `id`'s environments.
    pub fn summary_of(&self, id: u32) -> Option<EnvSummary> {
        let p = self.inner.source.project(id).ok()?;
        if p.envs.is_empty() {
            return None;
        }
        let now = self.now();
        let mut kinds: Vec<String> = Vec::new();
        let mut stale = false;
        for (name, d) in &p.envs {
            let derived = envs::hash_derived(&p.root, &d.env);
            let state = self.inner.source.state(id, name);
            stale |= !envs::stale_reasons(&d.env, state.as_ref(), now, &derived).is_empty();
            let kind = d.env.kind.as_str().to_owned();
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        // Agents are given the description only while it is the content the
        // person trusted.
        let context = if p.untrusted.is_none() {
            envs::context_text(&p.envs)
        } else {
            String::new()
        };
        Some(EnvSummary {
            stale,
            kinds,
            context,
        })
    }

    /// Run environment `name`'s verify hook (an automation run asked, when
    /// `run_id` is given; otherwise the person). Already running: nothing
    /// more is started.
    pub fn start_verify(&self, id: u32, name: &str, run_id: Option<&str>) -> Result<(), String> {
        let p = self.inner.source.project(id)?;
        let d = p
            .envs
            .get(name)
            .cloned()
            .ok_or_else(|| format!("{} describes no environment `{name}`", p.name))?;
        let hook = d
            .env
            .verify
            .clone()
            .ok_or_else(|| format!("the environment `{name}` has no verify hook"))?;
        let cmd = hook.run.clone().ok_or_else(|| {
            format!(
                "the environment `{name}` is verified by an agent prompt, which the app does not run: verify it yourself and mark it verified"
            )
        })?;
        if let Some(why) = p.hooks_refusal(&d) {
            return Err(format!(
                "the environment `{name}` cannot be verified: {why}"
            ));
        }
        if !self.live().verifying.insert((id, name.to_owned())) {
            return Ok(());
        }
        let mark = (id, name.to_owned());
        let me = self.clone();
        let name = name.to_owned();
        let root = p.root.clone();
        let run_id = run_id.map(str::to_owned);
        let job = move || {
            me.verify_job(id, &name, &root, &d, &cmd, run_id.as_deref());
            me.live().verifying.remove(&(id, name.clone()));
            me.notify();
        };
        if self.inner.background {
            let failed = std::thread::Builder::new()
                .name("environment verify".into())
                .spawn(job)
                .is_err();
            if failed {
                self.live().verifying.remove(&mark);
                return Err("the verify could not be started".into());
            }
            self.notify();
        } else {
            job();
        }
        Ok(())
    }

    fn verify_job(
        &self,
        id: u32,
        name: &str,
        root: &Path,
        d: &Described,
        cmd: &CommandLine,
        run_id: Option<&str>,
    ) {
        let derived = envs::hash_derived(root, &d.env);
        let vars = hook_vars(name, &d.env);
        let out = self.inner.hooks.run(root, cmd, &vars, "");
        let now = self.now();
        let output = envs::output_tail(&joined(&out));
        let result = VerifyResult {
            ok: out.ok,
            at_ms: now,
            output: output.clone(),
            description_hash: envs::description_hash(&d.env),
            derived: derived.clone(),
        };
        let prev = self.inner.source.state(id, name);
        // A pass renews it silently; a failure keeps what was renewed before
        // and makes it stale.
        let next = if out.ok {
            envs::renewed(&d.env, prev.as_ref(), now, &derived, Some(result), "verify")
        } else {
            envs::failed(prev.as_ref(), result)
        };
        if let Err(err) = self.inner.source.save_state(id, name, next) {
            log::warn!("[environments] `{name}` of project {id}: not kept: {err}");
        }
        if !out.ok {
            self.draft_after_failure(id, name, root, d, &output, run_id);
        }
    }

    /// Run the draft hook after a failed verify and keep what it proposes
    /// as a draft for the person. Checked again first: the content must
    /// still be the trusted one, and the description the one verified.
    fn draft_after_failure(
        &self,
        id: u32,
        name: &str,
        root: &Path,
        d: &Described,
        output: &str,
        run_id: Option<&str>,
    ) {
        let Some(cmd) = d.env.draft.as_ref().and_then(|h| h.run.clone()) else {
            return;
        };
        let Ok(p) = self.inner.source.project(id) else {
            return;
        };
        let Some(now_d) = p.envs.get(name) else {
            return;
        };
        if now_d != d || p.hooks_refusal(now_d).is_some() {
            return;
        }
        let stdin = serde_json::json!({
            "environment": name,
            "description": d.env,
            "verifyOutput": output,
        })
        .to_string();
        let out = self
            .inner
            .hooks
            .run(root, &cmd, &hook_vars(name, &d.env), &stdin);
        if !out.ok {
            log::warn!("[environments] the draft hook of `{name}` failed");
            return;
        }
        if out.stdout.len() > MAX_PROPOSAL_BYTES {
            log::warn!("[environments] the draft hook of `{name}` proposed more than the cap");
            return;
        }
        let (value, _) = match proposal_of(name, &out.stdout) {
            Ok(p) => p,
            Err(err) => {
                log::warn!(
                    "[environments] the draft hook of `{name}` proposed what does not read: {err}"
                );
                return;
            }
        };
        let body = stack_core::yaml::to_string(&value).unwrap_or_else(|_| out.stdout.clone());
        let title = format!("Update the environment `{name}` of {}", p.name);
        if let Err(err) = self.insert_draft(id, name, &d.env, &title, &body, run_id) {
            log::warn!("[environments] the draft for `{name}` was not kept: {err}");
        }
    }

    fn insert_draft(
        &self,
        id: u32,
        name: &str,
        env: &Environment,
        title: &str,
        body: &str,
        run_id: Option<&str>,
    ) -> Result<i64, String> {
        let target = draft_target(id, name);
        let base = envs::description_hash(env);
        let now = self.now();
        self.inner
            .store
            .with_tx(|tx| {
                // An older proposal for the same environment is superseded.
                tx.execute(
                    "UPDATE automation_drafts SET status = ?1, updated_at = ?2 \
                     WHERE kind = ?3 AND target = ?4 AND status IN (?5, ?6)",
                    params![
                        runs::DRAFT_STALE,
                        now,
                        DRAFT_KIND,
                        target,
                        runs::DRAFT_PENDING,
                        runs::DRAFT_EDITED
                    ],
                )?;
                runs::insert_draft(
                    tx,
                    &NewDraft {
                        run_id: run_id.unwrap_or(""),
                        visit_id: None,
                        kind: DRAFT_KIND,
                        item_version: Some(&base),
                        target: Some(&target),
                        title: Some(title),
                        body,
                    },
                    now,
                )
            })
            .map_err(|e| e.to_string())
    }

    /// The environment drafts waiting for the person, oldest first.
    pub fn pending_drafts(&self) -> Vec<DraftRow> {
        self.inner
            .store
            .with_tx(|tx| {
                let mut stmt = tx.prepare(
                    "SELECT id FROM automation_drafts WHERE kind = ?1 AND status IN (?2, ?3) ORDER BY id",
                )?;
                let ids = stmt
                    .query_map(
                        params![DRAFT_KIND, runs::DRAFT_PENDING, runs::DRAFT_EDITED],
                        |r| r.get::<_, i64>(0),
                    )?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                let mut out = Vec::new();
                for id in ids {
                    if let Some(d) = runs::load_draft(tx, id)? {
                        out.push(d);
                    }
                }
                Ok(out)
            })
            .unwrap_or_default()
    }

    fn set_draft_status(&self, draft_id: i64, status: &str) -> Result<(), String> {
        let now = self.now();
        let posted = status == runs::DRAFT_POSTED;
        self.inner
            .store
            .with_tx(|tx| {
                tx.execute(
                    "UPDATE automation_drafts SET status = ?2, updated_at = ?3, \
                     posted_by = CASE WHEN ?4 THEN 'person' ELSE posted_by END, \
                     posted_at = CASE WHEN ?4 THEN ?3 ELSE posted_at END, \
                     closed_at = ?3 WHERE id = ?1 AND kind = ?5",
                    params![draft_id, status, now, posted, DRAFT_KIND],
                )?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }

    fn open_draft(&self, draft_id: i64) -> Result<DraftRow, String> {
        let d = self
            .inner
            .store
            .with_tx(|tx| runs::load_draft(tx, draft_id))
            .map_err(|e| e.to_string())?
            .filter(|d| d.kind == DRAFT_KIND)
            .ok_or("there is no such environment update")?;
        if d.status != runs::DRAFT_PENDING && d.status != runs::DRAFT_EDITED {
            return Err(format!(
                "this update is {} already; nothing was applied",
                d.status
            ));
        }
        Ok(d)
    }

    /// The person confirms a drafted update: it is written where the
    /// environment is described, if the description is still the one it was
    /// drafted against. Trust carries across only when it names the same
    /// commands; otherwise the trust prompt asks before anything runs.
    pub fn apply_draft(&self, draft_id: i64) -> Result<(), String> {
        let d = self.open_draft(draft_id)?;
        let (id, name) = parse_target(d.target.as_deref())?;
        let p = self.inner.source.project(id)?;
        let cur = p
            .envs
            .get(&name)
            .ok_or("the environment is no longer described; nothing was applied")?;
        if d.item_version.as_deref() != Some(envs::description_hash(&cur.env).as_str()) {
            self.set_draft_status(draft_id, runs::DRAFT_STALE)?;
            self.notify();
            return Err(
                "the environment changed since this update was drafted; nothing was applied".into(),
            );
        }
        let (value, proposed) = proposal_of(&name, &d.body)?;
        let carry = cur.env.same_commands(&proposed);
        self.inner
            .source
            .write(id, &name, cur.origin, value, carry)?;
        self.set_draft_status(draft_id, runs::DRAFT_POSTED)?;
        self.notify();
        Ok(())
    }

    /// The person sets a drafted update aside.
    pub fn discard_draft(&self, draft_id: i64) -> Result<(), String> {
        self.open_draft(draft_id)?;
        self.set_draft_status(draft_id, runs::DRAFT_DISCARDED)?;
        self.notify();
        Ok(())
    }

    /// The person says environment `name` is right as described: it is
    /// renewed as of now, by them.
    pub fn mark_verified(&self, id: u32, name: &str) -> Result<(), String> {
        let p = self.inner.source.project(id)?;
        let d = p
            .envs
            .get(name)
            .ok_or_else(|| format!("{} describes no environment `{name}`", p.name))?;
        let derived = envs::hash_derived(&p.root, &d.env);
        let prev = self.inner.source.state(id, name);
        let next = envs::renewed(&d.env, prev.as_ref(), self.now(), &derived, None, "person");
        self.inner.source.save_state(id, name, next)?;
        self.notify();
        Ok(())
    }

    fn assess(
        &self,
        p: &ProjectEnvs,
        name: &str,
        d: &Described,
        drafts: &[DraftRow],
    ) -> Assessment {
        let now = self.now();
        let derived = envs::hash_derived(&p.root, &d.env);
        let state = self.inner.source.state(p.id, name);
        let reasons = envs::stale_reasons(&d.env, state.as_ref(), now, &derived);
        let needs: Vec<NeedDto> = d
            .env
            .needs
            .iter()
            .map(|n| NeedDto {
                name: n.clone(),
                problem: self.inner.source.credential(n),
            })
            .collect();
        let target = draft_target(p.id, name);
        let drafts: Vec<DraftRow> = drafts
            .iter()
            .filter(|r| r.target.as_deref() == Some(target.as_str()))
            .cloned()
            .collect();
        let mut needs_you = Vec::new();
        for n in &needs {
            if let Some(why) = &n.problem {
                needs_you.push(why.clone());
            }
        }
        if envs::failure_is_current(&d.env, state.as_ref(), &derived) {
            needs_you.push("its verify failed".into());
        }
        if !drafts.is_empty() {
            needs_you.push("a proposed update waits for your confirmation".into());
        }
        Assessment {
            reasons,
            state,
            needs_you,
            needs,
            verifying: self.verifying(p.id, name),
            drafts,
        }
    }

    /// Project `id`'s environments as its settings show them.
    pub fn dto(&self, id: u32) -> EnvironmentsDto {
        let p = match self.inner.source.project(id) {
            Ok(p) => p,
            Err(why) => {
                return EnvironmentsDto {
                    project_id: id,
                    problem: Some(why),
                    ..EnvironmentsDto::default()
                }
            }
        };
        let drafts = self.pending_drafts();
        let holders: BTreeMap<String, Vec<String>> = p
            .envs
            .keys()
            .map(|n| {
                let held = self
                    .inner
                    .store
                    .with_tx(|tx| runs::environment_holders(tx, id, n, ""))
                    .unwrap_or_default();
                (n.clone(), held)
            })
            .collect();
        let environments = p
            .envs
            .iter()
            .map(|(name, d)| {
                let a = self.assess(&p, name, d, &drafts);
                env_dto(name, d, a, holders.get(name).cloned().unwrap_or_default())
            })
            .collect();
        EnvironmentsDto {
            project_id: id,
            project: p.name.clone(),
            environments,
            problem: None,
            untrusted: p.untrusted.clone(),
            hooks_refusal: p.file_hooks.clone(),
            overlay: OverlayDto {
                path: p.overlay.path.display().to_string(),
                exists: p.overlay.exists,
                problem: p.overlay.problem.clone(),
                trusted: p.overlay.trusted,
                hash: p.overlay.hash.clone(),
                lines: p.overlay.lines.clone(),
                hooks_refusal: p.overlay_hooks.clone(),
            },
        }
    }

    /// Everything about environments that waits for the person, for Needs
    /// you: one entry per environment (and per overlay not trusted).
    pub fn waiting(&self) -> Vec<WaitingDto> {
        let drafts = self.pending_drafts();
        let mut out = Vec::new();
        for id in self.inner.source.project_ids() {
            let Ok(p) = self.inner.source.project(id) else {
                continue;
            };
            if p.overlay.exists && !p.overlay.trusted && !p.envs.is_empty() {
                out.push(WaitingDto {
                    project_id: id,
                    project: p.name.clone(),
                    environment: None,
                    why: "its personal environment overlay is not trusted as it is".into(),
                    draft_id: None,
                });
            }
            for (name, d) in &p.envs {
                let a = self.assess(&p, name, d, &drafts);
                if a.needs_you.is_empty() {
                    continue;
                }
                out.push(WaitingDto {
                    project_id: id,
                    project: p.name.clone(),
                    environment: Some(name.clone()),
                    why: a.needs_you.join("; "),
                    draft_id: a.drafts.last().map(|r| r.id),
                });
            }
        }
        out
    }
}

impl crate::automation_engine::Environments for EnvService {
    fn ready(&self, req: &EnvRequest<'_>) -> EnvReady {
        self.readiness(req)
    }

    fn summary(&self, project_id: u32) -> Option<EnvSummary> {
        self.summary_of(project_id)
    }
}

fn reasons_text(reasons: &[envs::Stale]) -> String {
    reasons
        .iter()
        .map(envs::Stale::text)
        .collect::<Vec<_>>()
        .join("; ")
}

fn hook_vars(name: &str, env: &Environment) -> Vec<(String, String)> {
    vec![
        ("CHAPPA_ENVIRONMENT".into(), name.to_owned()),
        (
            "CHAPPA_ENVIRONMENT_KIND".into(),
            env.kind.as_str().to_owned(),
        ),
    ]
}

fn joined(out: &HookOutput) -> String {
    match (out.stdout.trim().is_empty(), out.stderr.trim().is_empty()) {
        (_, true) => out.stdout.clone(),
        (true, false) => out.stderr.clone(),
        (false, false) => format!("{}\n{}", out.stdout.trim_end(), out.stderr),
    }
}

/// A draft's target: the project and the environment.
pub fn draft_target(id: u32, name: &str) -> String {
    format!("{id}/{name}")
}

fn parse_target(target: Option<&str>) -> Result<(u32, String), String> {
    target
        .and_then(|t| t.split_once('/'))
        .and_then(|(id, name)| Some((id.parse().ok()?, name.to_owned())))
        .ok_or_else(|| "the update names no environment".to_owned())
}

/// What a draft hook printed, read as the environment's new description:
/// its mapping, or a one-key mapping from the environment's name to it.
pub fn proposal_of(name: &str, text: &str) -> Result<(YamlValue, Environment), String> {
    let value: YamlValue =
        stack_core::yaml::from_str(text).map_err(|e| format!("the proposed update: {e}"))?;
    let inner = value
        .as_mapping()
        .filter(|m| m.len() == 1)
        .and_then(|m| m.get(name))
        .filter(|v| v.is_mapping())
        .cloned();
    let value = inner.unwrap_or(value);
    let env = envs::parse_one(name, &value)?;
    Ok((value, env))
}

fn duration_text(secs: u64) -> String {
    const DAY: u64 = 86_400;
    if secs.is_multiple_of(7 * DAY) {
        format!("{}w", secs / (7 * DAY))
    } else if secs.is_multiple_of(DAY) {
        format!("{}d", secs / DAY)
    } else if secs.is_multiple_of(3_600) {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}m", secs / 60)
    }
}

fn iso(ms: i64) -> String {
    crate::sources::iso_utc(u64::try_from(ms).unwrap_or(0))
}

fn hook_dto(h: &envs::Hook, verify: bool) -> HookDto {
    HookDto {
        line: h.display(),
        when: verify.then_some(h.when.as_str()),
        agent: h.run.is_none(),
    }
}

fn env_dto(name: &str, d: &Described, a: Assessment, held_by: Vec<String>) -> EnvironmentDto {
    let e = &d.env;
    let status = if a.verifying {
        "verifying"
    } else if !a.needs_you.is_empty() {
        "needs-you"
    } else if !a.reasons.is_empty() {
        "stale"
    } else {
        "fresh"
    };
    EnvironmentDto {
        name: name.to_owned(),
        kind: e.kind.as_str(),
        origin: d.origin.as_str(),
        description: e.description.clone(),
        commands: [
            ("build", &e.build),
            ("check", &e.check),
            ("run", &e.run),
            ("up", &e.up),
            ("down", &e.down),
        ]
        .into_iter()
        .filter_map(|(field, cmd)| {
            cmd.as_ref().map(|c| CommandDto {
                field,
                line: c.display(),
            })
        })
        .collect(),
        ports: e.ports.clone(),
        exclusive: e.exclusive,
        needs: a.needs,
        use_gate: match e.use_gate {
            UseGate::None => "none",
            UseGate::Person => "person",
        },
        stale_after: e.stale_after_secs.map(duration_text),
        verify: e.verify.as_ref().map(|h| hook_dto(h, true)),
        draft: e.draft.as_ref().map(|h| hook_dto(h, false)),
        derived_from: e.derived_from.clone(),
        status,
        reasons: a.reasons.iter().map(envs::Stale::text).collect(),
        needs_you: a.needs_you,
        verified_utc: a.state.as_ref().and_then(|s| s.verified_at_ms).map(iso),
        renewed_by: a.state.as_ref().and_then(|s| s.renewed_by.clone()),
        last_verify: a
            .state
            .as_ref()
            .and_then(|s| s.last_verify.as_ref())
            .map(|r| VerifyDto {
                ok: r.ok,
                at_utc: iso(r.at_ms),
                output: r.output.clone(),
            }),
        verifying: a.verifying,
        held_by,
        drafts: a
            .drafts
            .iter()
            .map(|r| DraftDto {
                id: r.id,
                title: r.title.clone().unwrap_or_default(),
                body: r.body.clone(),
                created_utc: iso(r.created_at),
                current: r.item_version.as_deref() == Some(envs::description_hash(e).as_str()),
            })
            .collect(),
    }
}

// ---- what the webview reads --------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentsDto {
    pub project_id: u32,
    pub project: String,
    pub environments: Vec<EnvironmentDto>,
    /// Why nothing could be read (no such project, a file that does not
    /// load), when so.
    pub problem: Option<String>,
    /// Why the project's file is not trusted as it is, when it is not.
    pub untrusted: Option<String>,
    /// Why the file's hooks may not run now.
    pub hooks_refusal: Option<String>,
    pub overlay: OverlayDto,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayDto {
    pub path: String,
    pub exists: bool,
    pub problem: Option<String>,
    pub trusted: bool,
    /// The trust hash a "Trust overlay" asks the key for.
    pub hash: Option<String>,
    /// What it would let run, exactly as written.
    pub lines: Vec<String>,
    pub hooks_refusal: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentDto {
    pub name: String,
    pub kind: &'static str,
    /// `file` or `overlay`.
    pub origin: &'static str,
    pub description: Option<String>,
    pub commands: Vec<CommandDto>,
    pub ports: Vec<u16>,
    pub exclusive: bool,
    pub needs: Vec<NeedDto>,
    pub use_gate: &'static str,
    pub stale_after: Option<String>,
    pub verify: Option<HookDto>,
    pub draft: Option<HookDto>,
    pub derived_from: Vec<String>,
    /// `fresh`, `stale`, `needs-you` or `verifying`.
    pub status: &'static str,
    pub reasons: Vec<String>,
    pub needs_you: Vec<String>,
    pub verified_utc: Option<String>,
    pub renewed_by: Option<String>,
    pub last_verify: Option<VerifyDto>,
    pub verifying: bool,
    /// The automation runs using it now.
    pub held_by: Vec<String>,
    pub drafts: Vec<DraftDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandDto {
    pub field: &'static str,
    pub line: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NeedDto {
    pub name: String,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookDto {
    pub line: String,
    pub when: Option<&'static str>,
    /// An agent prompt (shown, not run by the app).
    pub agent: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyDto {
    pub ok: bool,
    pub at_utc: String,
    pub output: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftDto {
    pub id: i64,
    pub title: String,
    /// The proposed description, as YAML.
    pub body: String,
    pub created_utc: String,
    /// Drafted against the description there is now (a confirmation of
    /// one that is not is refused).
    pub current: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingDto {
    pub project_id: u32,
    pub project: String,
    pub environment: Option<String>,
    pub why: String,
    pub draft_id: Option<i64>,
}

// ---- the app's parts -----------------------------------------------------------------

/// Environments read from the projects' files and the overlays in the
/// app's config, state kept in the project store.
pub struct AppSource {
    pub projects: crate::projects::Projects,
    pub config_dir: PathBuf,
}

/// Where project `id`'s overlay lives.
pub fn overlay_path(config_dir: &Path, id: u32) -> PathBuf {
    config_dir.join(OVERLAY_DIR).join(format!("{id}.yml"))
}

/// Read an overlay: its environments, and what is known about it.
pub fn read_overlay(path: &Path, root: &Path) -> (Environments, OverlayInfo) {
    let mut info = OverlayInfo {
        path: path.to_path_buf(),
        ..OverlayInfo::default()
    };
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return (Environments::default(), info),
    };
    info.exists = true;
    if meta.len() > MAX_OVERLAY_BYTES {
        info.problem = Some(format!(
            "the overlay is larger than {MAX_OVERLAY_BYTES} bytes"
        ));
        return (Environments::default(), info);
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            info.problem = Some(format!("the overlay cannot be read: {e}"));
            return (Environments::default(), info);
        }
    };
    let parsed = std::str::from_utf8(&bytes)
        .map_err(|e| format!("the overlay: {e}"))
        .and_then(envs::parse_overlay);
    let overlay = match parsed {
        Ok(o) => o,
        Err(e) => {
            info.problem = Some(e);
            return (Environments::default(), info);
        }
    };
    let scripts = environment_scripts(root, overlay.envs.values());
    if let Some(r) = scripts.refusal() {
        info.problem = Some(format!("the files the overlay's commands name: {r}"));
    }
    info.hash = Some(overlay_hash(&bytes, &scripts));
    info.lines = trust_lines(&overlay);
    (overlay, info)
}

impl EnvSource for AppSource {
    fn project_ids(&self) -> Vec<u32> {
        self.projects
            .store_access(|s| s.list().iter().map(|p| p.id).collect())
            .unwrap_or_default()
    }

    fn project(&self, id: u32) -> Result<ProjectEnvs, String> {
        let disk = self.projects.environments_on_disk(id)?;
        let file = match &disk.section {
            Some(v) => envs::parse(v).map_err(|e| format!("{}: {e}", disk.name))?,
            None => Environments::default(),
        };
        let (overlay, mut info) = read_overlay(&overlay_path(&self.config_dir, id), &disk.root);
        info.trusted = overlay_trusted(&info, disk.trusted_overlay.as_deref(), |h| {
            crate::touch_gate::granted(
                person_gate::grant::ActionKind::TrustProject,
                &overlay_target(&disk.root),
                h,
            )
        });
        let file_scripts = environment_scripts(&disk.root, file.envs.values());
        let file_hooks = disk
            .untrusted
            .clone()
            .or_else(|| scripts_refusal(&file_scripts, disk.trusted_scripts.as_deref()));
        let overlay_hooks = overlay_hooks_refusal(disk.untrusted.as_deref(), &info);
        Ok(ProjectEnvs {
            id,
            name: disk.name,
            root: disk.root,
            envs: envs::merged(&file, &overlay),
            untrusted: disk.untrusted,
            file_hooks,
            overlay_hooks,
            overlay: info,
        })
    }

    fn state(&self, id: u32, name: &str) -> Option<EnvState> {
        self.projects
            .store_access(|s| s.environment_state(id, name))
            .ok()
            .flatten()
    }

    fn save_state(&self, id: u32, name: &str, state: EnvState) -> Result<(), String> {
        self.projects
            .store_access(|s| s.set_environment_state(id, name, Some(state)))?
    }

    fn credential(&self, name: &str) -> Option<String> {
        let state = crate::broker_app::installed().map(|b| b.state());
        credential_problem(state.as_ref(), name)
    }

    fn write(
        &self,
        id: u32,
        name: &str,
        origin: Origin,
        value: YamlValue,
        carry_trust: bool,
    ) -> Result<(), String> {
        match origin {
            Origin::File => self
                .projects
                .write_environment(id, name, value, carry_trust),
            // An overlay is trusted by its own hash with the key: a written
            // overlay is not trusted until the person trusts it again.
            Origin::Overlay => write_overlay(&overlay_path(&self.config_dir, id), name, value),
        }
    }
}

/// Put `value` in place of environment `name` in the overlay at `path`.
pub fn write_overlay(path: &Path, name: &str, value: YamlValue) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("the overlay: {e}"))?;
    let mut top: YamlValue =
        stack_core::yaml::from_str(&text).map_err(|e| format!("the overlay: {e}"))?;
    if top.is_null() {
        top = YamlValue::Mapping(stack_core::yaml::Mapping::new());
    }
    let map = top
        .as_mapping_mut()
        .ok_or("the overlay: must be a map with one key, `environments`")?;
    if map.get(envs::KEY).is_none_or(YamlValue::is_null) {
        map.insert(
            YamlValue::String(envs::KEY.to_owned()),
            YamlValue::Mapping(stack_core::yaml::Mapping::new()),
        );
    }
    map.get_mut(envs::KEY)
        .and_then(YamlValue::as_mapping_mut)
        .ok_or("the overlay: `environments` must be a map")?
        .insert(YamlValue::String(name.to_owned()), value);
    let out = stack_core::yaml::to_string(&top).map_err(|e| e.to_string())?;
    envs::parse_overlay(&out)?;
    project_model::atomic::write_text_atomic(path, &out, "yml.chappa-tmp")
}

/// Hooks run as the project's commands do (the same shell and profile),
/// in the project folder, without a window, and with what no child of the
/// app may inherit removed.
pub struct AppHooks {
    pub settings: crate::settings::SettingsState,
}

impl HookRunner for AppHooks {
    fn run(
        &self,
        root: &Path,
        cmd: &CommandLine,
        vars: &[(String, String)],
        stdin: &str,
    ) -> HookOutput {
        let settings = self.settings.snapshot();
        let (program, args, extra) = match crate::projects::process_command(cmd, &settings) {
            Ok(c) => c,
            Err(err) => {
                return HookOutput {
                    ok: false,
                    stdout: String::new(),
                    stderr: err,
                }
            }
        };
        let all: Vec<(String, String)> = vars.iter().cloned().chain(extra).collect();
        run_command(&program, &args, root, &all, stdin, HOOK_TIMEOUT)
    }
}

/// Run `program` with `args` in `cwd`, `stdin` given, both outputs read
/// (capped), stopped after `timeout`.
pub fn run_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    vars: &[(String, String)],
    stdin: &str,
    timeout: Duration,
) -> HookOutput {
    let mut c = Command::new(program);
    c.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in vars {
        c.env(k, v);
    }
    stack_core::child_env::scrub(&mut c);
    stack_core::child_env::no_window(&mut c);
    let mut child = match c.spawn() {
        Ok(child) => child,
        Err(err) => {
            return HookOutput {
                ok: false,
                stdout: String::new(),
                stderr: format!("`{program}` could not be started: {err}"),
            }
        }
    };
    if let Some(mut input) = child.stdin.take() {
        let data = stdin.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = input.write_all(&data);
        });
    }
    let stdout = child.stdout.take().map(reader);
    let stderr = child.stderr.take().map(reader);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => break None,
        }
    };
    // Something the hook left running may hold the pipes open: what was
    // read by then is what is kept.
    let collect = |rx: Option<mpsc::Receiver<String>>| {
        rx.and_then(|rx| rx.recv_timeout(Duration::from_secs(5)).ok())
            .unwrap_or_default()
    };
    let stdout = collect(stdout);
    let mut stderr = collect(stderr);
    if status.is_none() {
        stderr.push_str(&format!(
            "\nstopped: it ran longer than {} minutes",
            timeout.as_secs() / 60
        ));
    }
    HookOutput {
        ok: status.is_some_and(|s| s.success()),
        stdout,
        stderr,
    }
}

fn reader<R: Read + Send + 'static>(mut r: R) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = MAX_READ_BYTES.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx
}

static SERVICE: OnceLock<EnvService> = OnceLock::new();

fn service() -> Result<EnvService, String> {
    SERVICE
        .get()
        .cloned()
        .ok_or_else(|| "project environments are not available yet".to_owned())
}

/// Build the app's service, hand it to the automation engine, and keep it
/// for the webview's commands.
pub fn install_app(app: &tauri::AppHandle, config_dir: &Path) {
    use tauri::{Emitter, Manager};
    let source = Arc::new(AppSource {
        projects: app.state::<crate::projects::Projects>().inner().clone(),
        config_dir: config_dir.to_path_buf(),
    });
    let hooks = Arc::new(AppHooks {
        settings: app
            .state::<crate::settings::SettingsState>()
            .inner()
            .clone(),
    });
    let svc = EnvService::new(
        source,
        hooks,
        app.state::<Coordination>().inner().clone(),
        Arc::new(now_ms),
        true,
    );
    let handle = app.clone();
    let engine = app
        .state::<crate::automation_engine::Engine>()
        .inner()
        .clone();
    let waker = engine.clone();
    svc.set_notify(Arc::new(move || {
        let _ = handle.emit(CHANGED_EVENT, ());
        waker.wake();
    }));
    if let Err(err) = engine.set_environments(Arc::new(svc.clone())) {
        log::error!("[environments] {err}");
    }
    let _ = SERVICE.set(svc);
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce(EnvService) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let svc = service()?;
    tauri::async_runtime::spawn_blocking(move || f(svc))
        .await
        .map_err(|e| e.to_string())?
}

/// Project `id`'s environments, as its settings show them.
#[tauri::command]
pub async fn project_environments(
    window: tauri::Window,
    id: u32,
) -> Result<EnvironmentsDto, String> {
    crate::sources::main_window_only(&window)?;
    blocking(move |s| Ok(s.dto(id))).await
}

/// Everything about environments that waits for the person.
#[tauri::command]
pub async fn project_environments_waiting(
    window: tauri::Window,
) -> Result<Vec<WaitingDto>, String> {
    crate::sources::main_window_only(&window)?;
    blocking(|s| Ok(s.waiting())).await
}

/// Run environment `name`'s verify hook now.
#[tauri::command]
pub async fn project_environment_verify(
    window: tauri::Window,
    id: u32,
    name: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    blocking(move |s| s.start_verify(id, &name, None)).await
}

/// The person says environment `name` is right as described.
#[tauri::command]
pub async fn project_environment_mark_verified(
    window: tauri::Window,
    id: u32,
    name: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    blocking(move |s| s.mark_verified(id, &name)).await
}

/// Apply (`apply: true`) or set aside a drafted environment update.
#[tauri::command]
pub async fn project_environment_draft(
    window: tauri::Window,
    draft_id: i64,
    apply: bool,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    blocking(move |s| {
        if apply {
            s.apply_draft(draft_id)
        } else {
            s.discard_draft(draft_id)
        }
    })
    .await
}

/// Trust project `id`'s personal overlay as it is now (`hash`: what the
/// person was shown), with the security key.
#[tauri::command]
pub async fn project_environment_trust_overlay(
    window: tauri::Window,
    id: u32,
    hash: String,
) -> Result<(), String> {
    use tauri::Manager;
    crate::sources::main_window_only(&window)?;
    let app = window.app_handle().clone();
    blocking(move |s| {
        let p = s.inner.source.project(id)?;
        if let Some(why) = &p.untrusted {
            return Err(format!(
                "{why}; the overlay cannot be trusted before the project"
            ));
        }
        if let Some(why) = &p.overlay.problem {
            return Err(why.clone());
        }
        let now = p
            .overlay
            .hash
            .clone()
            .ok_or("there is no overlay to trust")?;
        if now != hash {
            return Err("the overlay changed after it was shown; nothing was trusted".into());
        }
        crate::touch_gate::require(&crate::touch_gate::Action {
            kind: person_gate::grant::ActionKind::TrustProject,
            target: &overlay_target(&p.root),
            content_hash: &now,
            description: &format!(
                "Trust what the personal environment overlay of {} runs",
                p.name
            ),
        })?;
        app.state::<crate::projects::Projects>()
            .store_access(|st| st.set_trusted_environment_overlay(id, Some(now)))??;
        s.notify();
        Ok(())
    })
    .await
}
