//! The trust of what agents started in a folder run on their own: the
//! hooks, servers, tasks and rules in the folder's agent and editor
//! settings, and the files those name ([`stack_core::agent_autorun`]).
//!
//! A repository can carry a settings file whose session-start hook runs a
//! script, an editor task that runs when the folder opens, or a rules file
//! that tells the agent to run something first. Starting an agent there
//! runs it, with the person's credentials, before anyone reads a line. So
//! every agent spawn (the person's or an agent's, on the host or in a
//! container) passes [`check_spawn`] from the launch gate: the folder's set
//! is read and hashed at that moment, and the spawn goes ahead only when
//! the set is empty or that exact hash is trusted. Otherwise it is refused
//! with [`REFUSAL_PREFIX`] and the folder and hash as JSON:
//!
//! - the person's own launch turns the refusal into the trust prompt
//!   ([`agent_files_prompt`], drawn by the trust prompt renderer) and, on
//!   Trust, [`confirm_agent_files_trust`], which needs the same approval as
//!   trusting a project (the security key gate, kept as a signed grant over
//!   exactly the hash shown), then launches again;
//! - an agent's spawn is refused with no way past it, and the folder waits
//!   in Needs you ([`agent_files_waiting`]) until the person reviews it.
//!
//! The set also holds what git runs when an agent uses it there: hooks,
//! the commands a repository's config names, what that config includes. It
//! is read from git's files; the prompt names each such setting.
//!
//! What is stored is the hash, in the app-private store under the start
//! folder (like a project's trust records), beside the files' manifest and
//! copies of the texts as they were trusted, which only explain the next
//! prompt's changes. A trust covers one hash: a folder that hashes to
//! anything else at the next spawn asks again, so content that changes
//! between the approval and the spawn is never started on that approval.
//!
//! A trust also comes from the person's approval of a contained agent's
//! push ([`trust_pushed`]): the approval's hash covers the agent files of
//! the pushed tree as well ([`push_content_hash`], computed from the tree's
//! own bytes by [`hash_of_tree`]), and the worktree is trusted only when
//! its files after the push hash to exactly that. No tree holds git's own
//! files: they join that hash only while they hold nothing but settings that
//! describe the repository; a hook or a command among them asks as usual.
//! The record keeps the signed push approval, checked again at every spawn:
//! a record naming another hash than the approval covered counts for
//! nothing.
//!
//! A contained agent's container mounts only its worktree, so the files in
//! the folders above it cannot reach the agent: its launch is checked for
//! the folders its mount plan lets it see ([`Reach`], [`split_chain`]), and
//! its prompt and refusal name the folders above that were left out. A
//! launch on the host or in a docker-exec container (whose mounts the app
//! does not know) reads every folder above, as before.
//!
//! Every exception that lets a change through without asking is a setting
//! ([`Exemptions`]), off unless the person turned it on with the key; a
//! stored value without the person's signed grant for exactly it counts as
//! off.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use person_gate::grant::{ActionKind, SignedGrant};
use serde::{Deserialize, Serialize};
use stack_core::agent_autorun::{
    AutorunSet, ConfigState, FileKind, HashParts, LargeFolder, Options,
};
use stack_core::gate_store::{for_dir, GateProject, Scope};
use stack_core::trust::{PromptCommand, PromptEnv, RunWhen};

use crate::caller::Caller;
use crate::registry::TermId;
use crate::trust_prompt::{
    FileTextChange, Previous, PromptContent, PromptKind, PromptNote, TrustPrompt,
};

/// What a spawn refused for untrusted agent settings fails with, followed
/// by a [`Refusal`] as JSON. The webview turns it into the trust prompt.
pub const REFUSAL_PREFIX: &str = "agent-files-untrusted:";
/// The event the window refreshes its waiting folders on.
pub const CHANGED_EVENT: &str = "agent-files-changed";
/// The trusted hash, in the start folder's store.
pub const TRUST_RECORD: &str = "agent-files-trust";
/// The named files as trusted (manifest and copies).
pub const SCRIPTS_RECORD: &str = "agent-files-content-trust";
/// The cards as trusted.
pub const PROMPT_RECORD: &str = "agent-files-prompt-trust";
/// The settings files' texts as trusted.
pub const TEXTS_RECORD: &str = "agent-files-texts";
/// What a Trust answer refused because the folder changed says (the
/// window's stale-answer check matches it).
pub const STALE: &str = "changed after the prompt was shown";
/// The heading of the files the settings name.
pub const SCRIPTS_WHAT: &str = "Files the agent settings run";

/// The record the exceptions are kept in (app-private gate storage).
pub const EXEMPTIONS_RECORD: &str = "agent-files-exemptions";
/// What the exceptions' grant is for.
pub const EXEMPTIONS_TARGET: &str = "agent-files-exemptions";

/// The stored trust of a folder: one trusted hash per reach, so a folder
/// started both on the host and in a container (which read different
/// folders, so hash differently) stays trusted for each until its own
/// files change. The top-level hash is the host launches' (and the one a
/// record written before contained launches had their own holds); a
/// contained launch's is under `contained`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TrustRecord {
    #[serde(default)]
    hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pushed: Option<PushedProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contained: Option<Trusted>,
}

/// One trusted hash, and when it came from an approved push, that approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Trusted {
    hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pushed: Option<PushedProof>,
}

impl TrustRecord {
    fn host(&self) -> Option<Trusted> {
        (!self.hash.is_empty()).then(|| Trusted {
            hash: self.hash.clone(),
            pushed: self.pushed.clone(),
        })
    }

    /// The trust of launches with `reach`.
    fn slot(&self, reach: &Reach) -> Option<Trusted> {
        if reach.is_contained() {
            self.contained.clone()
        } else {
            self.host()
        }
    }

    /// Both trusts: a set that hashes to either is exactly what the person
    /// approved, whichever launch read it.
    fn slots(&self) -> impl Iterator<Item = Trusted> {
        self.host().into_iter().chain(self.contained.clone())
    }

    /// `t` as the trust of launches with `reach`; the other one is kept.
    fn set(&mut self, reach: &Reach, t: Trusted) {
        if reach.is_contained() {
            self.contained = Some(t);
        } else {
            self.hash = t.hash;
            self.pushed = t.pushed;
        }
    }
}

/// The person's approval of a push whose tree held the trusted agent
/// files: the push review's hash and the signed approval over
/// [`push_content_hash`] of it, the folder and the trusted hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushedProof {
    pub review: String,
    pub grant: SignedGrant,
}

/// The exceptions to the agent files trust: each lets a kind of change
/// start agents without asking. All off by default; one counts only with
/// the person's signed grant for exactly the stored value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Exemptions {
    /// The permission lists of a local settings file the repository does
    /// not track (where an agent records the person's "always allow"
    /// answers) are left out of the hash.
    pub untracked_local_lists: bool,
    /// A repository's git config is left out while every setting in it only
    /// describes the repository. A hook, a setting that runs a command, an
    /// include, a redirect and any setting not known to be plain still ask.
    pub plain_git_config: bool,
}

/// One of [`Exemptions`]. Each has a grant of its own, so turning one off
/// leaves the other as the person approved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exemption {
    UntrackedLocalLists,
    PlainGitConfig,
}

impl Exemption {
    pub const ALL: [Exemption; 2] = [Exemption::UntrackedLocalLists, Exemption::PlainGitConfig];

    /// What a grant for turning it on covers.
    pub fn hash(self) -> String {
        let name = match self {
            Exemption::UntrackedLocalLists => "untrackedLocalLists",
            Exemption::PlainGitConfig => "plainGitConfig",
        };
        let value = BTreeMap::from([(name, true)]);
        crate::touch_gate::content_hash(&("agent-files-exemptions", value))
    }

    fn words(self) -> &'static str {
        match self {
            Exemption::UntrackedLocalLists => {
                "Don't ask about allow/deny edits in untracked local agent settings"
            }
            Exemption::PlainGitConfig => "Don't ask again for ordinary git config changes",
        }
    }
}

impl Exemptions {
    pub fn has(&self, one: Exemption) -> bool {
        match one {
            Exemption::UntrackedLocalLists => self.untracked_local_lists,
            Exemption::PlainGitConfig => self.plain_git_config,
        }
    }

    fn of(on: impl Fn(Exemption) -> bool) -> Exemptions {
        Exemptions {
            untracked_local_lists: on(Exemption::UntrackedLocalLists),
            plain_git_config: on(Exemption::PlainGitConfig),
        }
    }
}

/// The exceptions as stored (an unreadable record reads as all off).
pub fn stored_exemptions(store: &GateProject) -> Exemptions {
    store
        .read::<Exemptions>(Scope::Project, EXEMPTIONS_RECORD)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// The exceptions that count: each stored one that carries the person's
/// signed grant for exactly it (`granted`).
pub fn effective_exemptions(
    stored: Exemptions,
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
) -> Exemptions {
    Exemptions::of(|one| {
        stored.has(one)
            && granted(
                ActionKind::AgentFilesSettings,
                EXEMPTIONS_TARGET,
                &one.hash(),
            )
    })
}

/// Change the exceptions to `new`. Turning one on asks the person's key
/// (`require`) for exactly it; turning one off asks nothing and drops its
/// grant, so turning it on again needs the key again.
pub fn set_exemptions(
    store: &GateProject,
    require: &dyn Fn(&crate::touch_gate::Action<'_>) -> Result<(), String>,
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
    new: Exemptions,
) -> Result<(), String> {
    let stored = stored_exemptions(store);
    let now = effective_exemptions(stored, granted);
    for one in Exemption::ALL {
        if new.has(one) && !now.has(one) {
            require(&crate::touch_gate::Action {
                kind: ActionKind::AgentFilesSettings,
                target: EXEMPTIONS_TARGET,
                content_hash: &one.hash(),
                description: &format!("Agent files: {}", one.words()),
            })?;
        }
    }
    store
        .write(Scope::Project, EXEMPTIONS_RECORD, &new)
        .map_err(|e| e.to_string())?;
    for one in Exemption::ALL {
        if stored.has(one) && !new.has(one) {
            crate::touch_gate::forget(
                ActionKind::AgentFilesSettings,
                EXEMPTIONS_TARGET,
                &one.hash(),
            );
        }
    }
    Ok(())
}

fn app_store() -> Result<GateProject, String> {
    stack_core::gate_store::GateStore::installed()
        .map(|s| s.app())
        .map_err(|e| e.to_string())
}

/// The exceptions that count now.
pub fn exemptions() -> Exemptions {
    app_store()
        .map(|s| effective_exemptions(stored_exemptions(&s), &crate::touch_gate::granted))
        .unwrap_or_default()
}

// ---- the walk's time limit ----------------------------------------------------

/// The record the walk's time limit is kept in (app-private gate storage).
pub const WALK_RECORD: &str = "agent-files-walk";
/// What the walk settings' grant is for.
pub const WALK_TARGET: &str = "agent-files-walk";
/// The shortest and longest time limit the walk may be given, in seconds.
pub const WALK_BUDGET_MIN_SECS: u64 = 5;
pub const WALK_BUDGET_MAX_SECS: u64 = 600;

/// How long the walk for nested instruction files may take. A longer limit
/// lets a folder that would be refused start agents, so a stored value
/// counts only with the person's signed grant for exactly it; the built-in
/// limit needs none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WalkSettings {
    /// Seconds; `None`: the built-in limit.
    pub budget_secs: Option<u64>,
}

impl WalkSettings {
    /// What a grant for this value covers.
    pub fn hash(&self) -> String {
        crate::touch_gate::content_hash(&("agent-files-walk", self))
    }

    /// The limit that applies.
    pub fn budget(&self) -> Duration {
        self.budget_secs
            .map(Duration::from_secs)
            .unwrap_or(stack_core::agent_autorun::WALK_TIME_BUDGET)
    }

    /// A limit out of range is refused.
    pub fn check(&self) -> Result<(), String> {
        match self.budget_secs {
            Some(s) if !(WALK_BUDGET_MIN_SECS..=WALK_BUDGET_MAX_SECS).contains(&s) => Err(format!(
                "the time limit must be between {WALK_BUDGET_MIN_SECS} and {WALK_BUDGET_MAX_SECS} seconds"
            )),
            _ => Ok(()),
        }
    }

    /// The built-in limit written out is the default.
    fn tidy(mut self) -> WalkSettings {
        if self.budget_secs == Some(stack_core::agent_autorun::WALK_TIME_BUDGET.as_secs()) {
            self.budget_secs = None;
        }
        self
    }

    fn words(&self) -> String {
        format!(
            "look for instruction files for at most {} s before refusing a folder",
            self.budget().as_secs()
        )
    }
}

/// The walk settings as stored (an unreadable record reads as the default).
pub fn stored_walk(store: &GateProject) -> WalkSettings {
    store
        .read::<WalkSettings>(Scope::Project, WALK_RECORD)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// The walk settings that count: the default, unless the stored value is
/// in range and carries the person's signed grant for exactly it.
pub fn effective_walk(
    stored: WalkSettings,
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
) -> WalkSettings {
    if stored == WalkSettings::default()
        || stored.check().is_err()
        || !granted(ActionKind::AgentFilesSettings, WALK_TARGET, &stored.hash())
    {
        return WalkSettings::default();
    }
    stored
}

/// Change the walk settings to `new`. Any value but the default asks the
/// person's key (`require`) for exactly it (a grant covers one value, so a
/// shorter limit asks too); back to the default asks nothing. The grant of
/// the value left is dropped.
pub fn set_walk(
    store: &GateProject,
    require: &dyn Fn(&crate::touch_gate::Action<'_>) -> Result<(), String>,
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
    new: WalkSettings,
) -> Result<(), String> {
    let new = new.tidy();
    new.check()?;
    let stored = stored_walk(store);
    let now = effective_walk(stored, granted);
    if new == stored && new == now {
        return Ok(());
    }
    if new != WalkSettings::default() {
        require(&crate::touch_gate::Action {
            kind: ActionKind::AgentFilesSettings,
            target: WALK_TARGET,
            content_hash: &new.hash(),
            description: &format!("Agent files: {}", new.words()),
        })?;
    }
    store
        .write(Scope::Project, WALK_RECORD, &new)
        .map_err(|e| e.to_string())?;
    if stored != new && stored != WalkSettings::default() {
        crate::touch_gate::forget(ActionKind::AgentFilesSettings, WALK_TARGET, &stored.hash());
    }
    Ok(())
}

/// The walk settings that count now.
pub fn walk_settings() -> WalkSettings {
    app_store()
        .map(|s| effective_walk(stored_walk(&s), &crate::touch_gate::granted))
        .unwrap_or_default()
}

// ---- one walk per folder, shared, with progress and cancel ---------------------

/// The event the window shows a running check's progress on.
pub const WALK_EVENT: &str = "agent-files-walk";
/// What a spawn refused because the person cancelled the check fails with.
pub const CANCELLED: &str = "the agent files check was cancelled";
/// A check shorter than this shows no progress.
const SHOW_AFTER: Duration = Duration::from_millis(300);
/// How often a running check reports its count.
const REPORT_EVERY: Duration = Duration::from_millis(200);

/// Where a folder's check is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WalkPhase {
    /// It began (not sent to the window: most checks are quick).
    Started,
    /// It has run a while and has seen `entries` files and folders.
    Running,
    /// It ended, finished or not.
    Finished,
}

/// A folder's check, as the window is told about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkEvent {
    pub folder: String,
    pub entries: u64,
    pub phase: WalkPhase,
}

#[derive(Default)]
struct WalkJob {
    cancelled: AtomicBool,
    /// Callers waiting on this walk besides the one running it.
    joined: AtomicUsize,
    result: Mutex<Option<AutorunSet>>,
    ready: Condvar,
}

type WalkListener = Arc<dyn Fn(&WalkEvent) + Send + Sync>;

/// A running walk: its start folder and the folders it reads.
type WalkKey = (PathBuf, Vec<PathBuf>);

/// The checks running now, one per folder: a second start of a folder
/// whose check is running waits for that check rather than starting its
/// own (a large folder is walked once, not once per start).
#[derive(Default)]
pub struct Walks {
    /// Keyed by the start folder and the folders the walk reads (a
    /// contained launch reads fewer than one on the host).
    running: Mutex<HashMap<WalkKey, Arc<WalkJob>>>,
    listener: Mutex<Option<WalkListener>>,
}

static WALKS: OnceLock<Walks> = OnceLock::new();

/// This process's running checks.
pub fn walks() -> &'static Walks {
    WALKS.get_or_init(Walks::default)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ends a walk however it ends: what it read, or (when it did not end,
/// a panic) a refused set, so a caller waiting on it is never let through.
struct WalkEnd<'w> {
    walks: &'w Walks,
    key: WalkKey,
    job: Arc<WalkJob>,
    set: Option<AutorunSet>,
}

impl Drop for WalkEnd<'_> {
    fn drop(&mut self) {
        {
            let mut running = lock(&self.walks.running);
            if running
                .get(&self.key)
                .is_some_and(|j| Arc::ptr_eq(j, &self.job))
            {
                running.remove(&self.key);
            }
        }
        let set = self.set.take().unwrap_or_else(|| {
            AutorunSet::refused("the check stopped before it finished".to_owned())
        });
        *lock(&self.job.result) = Some(set);
        self.job.ready.notify_all();
    }
}

impl Walks {
    /// Who is told about checks (the window; tests).
    pub fn set_listener(&self, listener: WalkListener) {
        *lock(&self.listener) = Some(listener);
    }

    fn emit(&self, folder: &str, entries: u64, phase: WalkPhase) {
        let listener = lock(&self.listener).clone();
        if let Some(l) = listener {
            l(&WalkEvent {
                folder: folder.to_owned(),
                entries,
                phase,
            });
        }
    }

    /// Cancel the running check of `folder`: every start waiting on it is
    /// refused. False when none runs.
    pub fn cancel(&self, folder: &Path) -> bool {
        let key = crate::roots::resolve_best_effort(folder);
        let mut any = false;
        for (_, job) in lock(&self.running).iter().filter(|(k, _)| k.0 == key) {
            job.cancelled.store(true, Ordering::Relaxed);
            any = true;
        }
        any
    }

    /// Whether a check of `folder` runs now.
    pub fn is_running(&self, folder: &Path) -> bool {
        let key = crate::roots::resolve_best_effort(folder);
        lock(&self.running).keys().any(|k| k.0 == key)
    }

    /// How many starts wait on the running check of `folder` besides the
    /// one running it.
    pub fn joined(&self, folder: &Path) -> usize {
        let key = crate::roots::resolve_best_effort(folder);
        lock(&self.running)
            .iter()
            .filter(|(k, _)| k.0 == key)
            .map(|(_, j)| j.joined.load(Ordering::Relaxed))
            .sum()
    }

    /// The set of `dir` read from `folders` by `walk` (given the progress
    /// hook to pass on): run here when no check of the folder over the same
    /// folders runs, else the running one's.
    pub fn run_folders(
        &self,
        dir: &Path,
        folders: &[PathBuf],
        walk: impl FnOnce(&dyn Fn(u64) -> bool) -> AutorunSet,
    ) -> AutorunSet {
        let key: WalkKey = (crate::roots::resolve_best_effort(dir), folders.to_vec());
        let (job, owner) = {
            let mut running = lock(&self.running);
            match running.get(&key) {
                Some(job) => {
                    job.joined.fetch_add(1, Ordering::Relaxed);
                    (job.clone(), false)
                }
                None => {
                    let job = Arc::new(WalkJob::default());
                    running.insert(key.clone(), job.clone());
                    (job, true)
                }
            }
        };
        if !owner {
            let mut result = lock(&job.result);
            while result.is_none() {
                result = job.ready.wait(result).unwrap_or_else(|e| e.into_inner());
            }
            return result.clone().unwrap_or_default();
        }
        let mut end = WalkEnd {
            walks: self,
            key: key.clone(),
            job: job.clone(),
            set: None,
        };
        let folder = crate::roots::display(&key.0);
        self.emit(&folder, 0, WalkPhase::Started);
        let began = Instant::now();
        let last: std::cell::Cell<Option<Instant>> = std::cell::Cell::new(None);
        let progress = |entries: u64| -> bool {
            if began.elapsed() >= SHOW_AFTER
                && last.get().is_none_or(|t| t.elapsed() >= REPORT_EVERY)
            {
                last.set(Some(Instant::now()));
                self.emit(&folder, entries, WalkPhase::Running);
            }
            !job.cancelled.load(Ordering::Relaxed)
        };
        let set = walk(&progress);
        self.emit(&folder, 0, WalkPhase::Finished);
        end.set = Some(set.clone());
        drop(end);
        set
    }
}

/// What the person's approval of a push covers when its tree holds agent
/// files: the push review's hash, the folder those files are trusted for,
/// and their hash.
pub fn push_content_hash(review: &str, folder_target: &str, agent_files: &str) -> String {
    crate::touch_gate::content_hash(&(
        "push review with agent files",
        review,
        folder_target,
        agent_files,
    ))
}

/// The settings files' texts as trusted, with the hash they were trusted
/// under and what that hash is made of: a copy is a baseline only for that
/// hash, only while the parts kept with it still make it, and each text
/// only while it still reads as the state kept for its file
/// ([`KeptTexts::baseline`]). The store can be written by any program
/// running as the person; the hash is the one the person approved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct KeptTexts {
    hash: String,
    files: BTreeMap<String, String>,
    #[serde(default)]
    parts: Option<HashParts>,
    #[serde(default)]
    kinds: BTreeMap<String, FileKind>,
}

impl KeptTexts {
    /// These texts as kept for `trusted`: every text that is not bound to
    /// the approved hash is dropped (shown in full on the next prompt),
    /// and with no parts kept, or parts that do not make `trusted`, none
    /// is kept at all.
    fn baseline(self, trusted: &str) -> Option<KeptTexts> {
        if self.hash != trusted {
            return None;
        }
        let parts = self.parts.as_ref().filter(|p| p.hash() == trusted)?.clone();
        let files = self
            .files
            .into_iter()
            .filter(
                |(key, text)| match (self.kinds.get(key), parts.states.get(key)) {
                    (Some(kind), Some(state)) => {
                        stack_core::agent_autorun::text_matches(*kind, state, text)
                    }
                    _ => false,
                },
            )
            .collect();
        Some(KeptTexts {
            hash: self.hash,
            files,
            parts: Some(parts),
            kinds: self.kinds,
        })
    }
}

/// Why a spawn was refused, as the JSON after [`REFUSAL_PREFIX`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub folder: String,
    pub hash: String,
    /// An agent asked: the person reviews it in Needs you.
    pub agent_started: bool,
    pub message: String,
    /// A contained agent's launch: the prompt and the trust read the folder
    /// as its container sees it.
    #[serde(default)]
    pub contained: bool,
    /// The folders above the start folder that launch did not check, each
    /// with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

/// The folders an agent started in `dir` reads its settings from.
pub fn folders_for(dir: &Path) -> Vec<PathBuf> {
    stack_core::agent_autorun::chain(dir, crate::start_folder::home_dir().as_deref())
}

/// What an agent's launch can read of the folders above its start folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Reach {
    /// On the host, or in a container whose mounts the app does not know
    /// (a docker-exec tool): every folder above can reach the agent.
    #[default]
    Host,
    /// A contained agent: its container sees only the host folders of its
    /// mount plan, so instruction files in a folder above them cannot reach
    /// it.
    Contained { mounts: Vec<PathBuf> },
}

impl Reach {
    /// A contained agent whose worktree is `worktree` (the folder it starts
    /// in), as its container's mount plan mounts it.
    pub fn contained(worktree: &Path) -> Reach {
        Reach::Contained {
            mounts: contain::plan::worktree_mounts(&crate::roots::resolve_best_effort(worktree)),
        }
    }

    /// `contained`: [`Reach::contained`] of `dir`, else the host's.
    pub fn of(dir: &Path, contained: bool) -> Reach {
        if contained {
            Reach::contained(dir)
        } else {
            Reach::Host
        }
    }

    pub fn is_contained(&self) -> bool {
        matches!(self, Reach::Contained { .. })
    }
}

/// The folders of `chain` (the start folder first, then each one above it)
/// a launch with `reach` is checked for, and the ones above them it skips.
/// The start folder is always checked. A contained launch checks a folder
/// above only while its container sees it; a folder above one it cannot
/// see is not seen either (a mount holding it would hold the one below),
/// so what is checked is always the start and the folders right above it.
pub fn split_chain(chain: Vec<PathBuf>, reach: &Reach) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let Reach::Contained { mounts } = reach else {
        return (chain, Vec::new());
    };
    let host = contain::plan::HostOs::this();
    let cut = chain
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, f)| !contain::plan::sees(host, f, mounts))
        .map_or(chain.len(), |(i, _)| i);
    let mut checked = chain;
    let skipped = checked.split_off(cut);
    (checked, skipped)
}

/// [`split_chain`] of the folders an agent started in `dir` reads.
pub fn folders_in_reach(dir: &Path, reach: &Reach) -> (Vec<PathBuf>, Vec<PathBuf>) {
    split_chain(folders_for(dir), reach)
}

/// Why a contained launch skips a folder above its worktree, as the trust
/// prompt and the refusal say it.
pub fn skipped_note(folder: &Path) -> String {
    format!(
        "{} is not checked: a contained agent's container mounts only its worktree, so the files in this folder above it cannot reach the agent.",
        crate::roots::display(folder)
    )
}

/// The set of what an agent started in `dir` runs on its own, as it is now,
/// read under the exceptions that count now. In a contained agent's
/// worktree whether a file is tracked is read only from the git folder the
/// app recorded for it, never from what the worktree's `.git` says now.
///
/// The walk for nested instruction files runs within the time limit that
/// counts ([`walk_settings`]), once per folder however many starts ask at
/// the same time ([`Walks::run_folders`]), and can be cancelled from the window.
pub fn set_for(dir: &Path) -> AutorunSet {
    set_in(dir, &Reach::Host)
}

/// [`set_for`] as a launch with `reach` reads it: the folders above the
/// start folder its agent cannot see are left out ([`split_chain`]).
pub fn set_in(dir: &Path, reach: &Reach) -> AutorunSet {
    let recorded = crate::push_review::reviews().recorded_worktrees();
    let budget = walk_settings().budget();
    let exempt = exemptions();
    let (folders, _) = folders_in_reach(dir, reach);
    let set = walks().run_folders(dir, &folders, |progress| {
        AutorunSet::collect_with(
            &folders,
            &Options {
                exempt_untracked_local_lists: exempt.untracked_local_lists,
                exempt_plain_git_config: exempt.plain_git_config,
                recorded: &recorded,
                walk_budget: Some(budget),
                progress: Some(progress),
                ..Options::default()
            },
        )
    });
    // What the settings say about permissions, servers and hooks is kept
    // for the agent setup card: it reads the set read here, never the
    // folder again.
    crate::posture::folder_read(dir, reach.is_contained(), &set);
    set
}

/// The grant target of `dir`'s trust: its canonical path.
pub fn target(dir: &Path) -> String {
    crate::touch_gate::project_target(dir)
}

/// The store's trust record for `dir`, if any.
fn record_of(dir: &Path) -> Option<TrustRecord> {
    for_dir(dir)
        .ok()?
        .read::<TrustRecord>(Scope::Project, TRUST_RECORD)
        .ok()
        .flatten()
}

/// Whether a record's hash counts for `dir`: the person's signed grant for
/// exactly that hash (while the security key gate is on), or the approved
/// push it keeps covers exactly that hash for exactly this folder.
fn counts(dir: &Path, r: &Trusted) -> bool {
    let target = target(dir);
    if crate::touch_gate::granted(ActionKind::TrustAgentFiles, &target, &r.hash) {
        return true;
    }
    r.pushed.as_ref().is_some_and(|p| {
        let content = push_content_hash(&p.review, &target, &r.hash);
        p.grant.grant.kind == ActionKind::PushReview
            && p.grant.grant.content_hash == content
            && crate::touch_gate::record_grant_counts(&p.grant, ActionKind::PushReview, &content)
    })
}

/// Whether `hash` is `dir`'s trusted set: the store's record names it and,
/// while the security key gate is on, the person's signed approval of
/// exactly that hash still verifies ([`counts`]). The record alone is a
/// file anything running as the person can write; the approval is signed
/// by a key it does not hold.
pub fn trusted(dir: &Path, hash: &str) -> bool {
    record_of(dir).is_some_and(|r| r.slots().any(|t| t.hash == hash && counts(dir, &t)))
}

/// The refusal of a spawn in `dir` whose set hashes to `hash`.
pub fn refusal(dir: &Path, hash: &str, agent_started: bool) -> String {
    refusal_in(dir, hash, agent_started, &Reach::Host)
}

/// [`refusal`] of a launch with `reach`: a contained one says so, and names
/// the folders above it that were not checked.
pub fn refusal_in(dir: &Path, hash: &str, agent_started: bool, reach: &Reach) -> String {
    let message = if agent_started {
        "refused: the agent settings in this folder run commands on their own that the person has not trusted; the folder waits for the person's review in the app"
    } else {
        "the agent settings in this folder run commands on their own: review them before an agent starts here"
    };
    let r = Refusal {
        folder: crate::roots::display(dir),
        hash: hash.to_owned(),
        agent_started,
        message: message.to_owned(),
        contained: reach.is_contained(),
        skipped: folders_in_reach(dir, reach)
            .1
            .iter()
            .map(|f| skipped_note(f))
            .collect(),
    };
    format!(
        "{REFUSAL_PREFIX}{}",
        serde_json::to_string(&r).unwrap_or_default()
    )
}

/// The refusal behind a spawn error, if it is one.
pub fn parse_refusal(err: &str) -> Option<Refusal> {
    let at = err.find(REFUSAL_PREFIX)?;
    serde_json::from_str(&err[at + REFUSAL_PREFIX.len()..]).ok()
}

/// The launch gate's check for an agent starting in `dir`: the set is read
/// and hashed now, and the spawn goes ahead only when it is empty or this
/// exact hash is trusted. An agent's refused spawn waits in Needs you.
pub fn check_spawn(dir: &Path, caller: &Caller) -> Result<(), String> {
    check_spawn_in(dir, caller, &Reach::Host)
}

/// [`check_spawn`] of a launch with `reach`: a contained agent's is checked
/// for the folders its container sees ([`set_in`]).
pub fn check_spawn_in(dir: &Path, caller: &Caller, reach: &Reach) -> Result<(), String> {
    let set = set_in(dir, reach);
    // Cancelled: nothing starts, and nothing waits for a review (the
    // person stopped it on purpose).
    if set.cancelled() {
        return Err(format!(
            "{CANCELLED}; no agent started in {}",
            crate::roots::display(dir)
        ));
    }
    if set.is_empty() {
        return Ok(());
    }
    let hash = set.hash();
    if trusted(dir, &hash) {
        return Ok(());
    }
    if let Some(grant) = caller.grant() {
        asks().add_in(dir, &hash, grant.process_id, reach.is_contained());
    }
    Err(refusal_in(dir, &hash, caller.is_agent(), reach))
}

// ---- the prompt ---------------------------------------------------------------

/// The kept texts, when they were kept for `trusted`.
fn kept_texts(dir: &Path, trusted: Option<&str>) -> Option<KeptTexts> {
    let trusted = trusted?;
    for_dir(dir)
        .ok()?
        .read::<KeptTexts>(
            Scope::Project,
            &stack_core::content_diff::copies_record(TEXTS_RECORD),
        )
        .ok()
        .flatten()
        .and_then(|k| k.baseline(trusted))
}

/// One card per command the settings run, keyed by file and place.
fn cards(set: &AutorunSet) -> Vec<PromptCommand> {
    set.commands()
        .iter()
        .map(|c| {
            let key = format!("{} {}", c.file, c.at);
            let mut card = match (&c.argv, &c.shell) {
                (Some(argv), _) => PromptCommand::argv(key, c.what.clone(), RunWhen::Auto, argv),
                (None, Some(line)) => {
                    PromptCommand::shell(key, c.what.clone(), RunWhen::Auto, line)
                }
                (None, None) => PromptCommand::shell(key, c.what.clone(), RunWhen::Auto, ""),
            };
            card.qualifier = Some(format!("in {}", c.file));
            card.env = c.env.iter().map(|(k, v)| PromptEnv::of(k, v)).collect();
            card
        })
        .collect()
}

/// What trusting keeps to compare the next prompt with.
fn content_of(set: &AutorunSet) -> PromptContent {
    PromptContent {
        commands: cards(set),
        stacks: None,
        files: Some(
            set.scripts()
                .summary(SCRIPTS_WHAT, true, None, None)
                .iter()
                .map(|f| crate::trust_prompt::ListedFiles {
                    what: f.what.clone(),
                    part_of_trust: f.part_of_trust,
                    files: f.files.clone(),
                })
                .collect(),
        ),
    }
}

/// The trust prompt for `dir`'s set: every command the settings run, the
/// files they name (changes since the trust first, each with its lines),
/// a warning for each file read raw and each script that looks large or
/// packed, and each settings and rules file's text: in full at a first
/// trust, as a diff against the text trusted last otherwise.
pub fn prompt_for(dir: &Path, set: &AutorunSet) -> TrustPrompt {
    prompt_in(dir, set, &Reach::Host)
}

/// [`prompt_for`] of a launch with `reach`: a contained one's also names
/// each folder above the worktree it did not check, and why.
pub fn prompt_in(dir: &Path, set: &AutorunSet, reach: &Reach) -> TrustPrompt {
    // This reach's trust first; the other reach's is a baseline too (the
    // same folder's files, read from fewer or more folders).
    let record = record_of(dir).unwrap_or_default();
    let had = record.slot(reach).or_else(|| record.slots().next());
    let trusted_slot = record
        .slot(reach)
        .filter(|t| counts(dir, t))
        .or_else(|| record.slots().find(|t| counts(dir, t)));
    let trusted = trusted_slot.as_ref().map(|t| t.hash.as_str());
    let baseline = trusted.is_some();
    let mut notes: Vec<PromptNote> = folders_in_reach(dir, reach)
        .1
        .iter()
        .map(|f| PromptNote {
            warn: false,
            text: skipped_note(f),
            file: None,
        })
        .collect();
    if let Some(r) = set.refusal() {
        notes.push(PromptNote {
            warn: true,
            text: format!(
                "This folder's agent files cannot be trusted: {r}. Nothing is left out of a trust, so agents cannot start here until the check finishes (a longer time limit in Settings, with your security key, or a smaller folder)."
            ),
            file: None,
        });
    }
    if !set.largest().is_empty() {
        let list: Vec<String> = set
            .largest()
            .iter()
            .map(|f| {
                let repo = if f.repository {
                    ", a nested repository"
                } else {
                    ""
                };
                format!("{} ({} entries seen{repo})", f.path, f.entries)
            })
            .collect();
        notes.push(PromptNote {
            warn: true,
            text: format!(
                "The largest folders the check looked through before it ran out of time: {}.",
                list.join("; ")
            ),
            file: None,
        });
    }
    for (at, why) in set.not_covered() {
        // An `@path` import is keyed `<file> @<path>`; a link or a named
        // instruction entry by itself.
        let text = if at.contains(" @") {
            format!("{at} imports a file {why}: not covered by this trust, so a change to it does not ask again.")
        } else {
            format!("{at}: {why}. Not covered by this trust, so a change to it does not ask again.")
        };
        notes.push(PromptNote {
            warn: true,
            text,
            file: None,
        });
    }
    if let Some(r) = set.scripts().refusal() {
        notes.push(PromptNote {
            warn: true,
            text: format!("This content cannot be trusted: the files the agent settings run: {r}."),
            file: None,
        });
    }
    for finding in set.findings() {
        notes.push(PromptNote {
            warn: true,
            text: finding.clone(),
            file: None,
        });
    }
    for (key, c) in set.configs() {
        match &c.state {
            ConfigState::Raw { reason, .. } => notes.push(PromptNote {
                warn: true,
                text: format!(
                    "{key} cannot be read for what it runs ({reason}), so trusting covers its every byte; its text is shown below in full."
                ),
                file: None,
            }),
            // A git redirect is named among the findings.
            ConfigState::Link { target, .. } if !c.kind.is_git() => notes.push(PromptNote {
                warn: false,
                text: format!(
                    "{key} is a link to {target}: trusting covers that file's bytes, and a change to it asks again."
                ),
                file: None,
            }),
            _ => {}
        }
    }
    for (key, flags) in set.flagged_scripts() {
        notes.push(PromptNote {
            warn: true,
            text: format!("{key}: {}.", flags.join("; ")),
            file: None,
        });
    }
    let kept = kept_texts(dir, trusted);
    let mut file_texts = Vec::new();
    for (key, c) in set.configs() {
        let raw = matches!(c.state, ConfigState::Raw { .. });
        let Some(text) = &c.text else {
            notes.push(PromptNote {
                warn: true,
                text: format!("{key} is not shown: it is not UTF-8 text or is too large; trusting covers its bytes."),
                file: None,
            });
            continue;
        };
        let old = kept.as_ref().and_then(|k| k.files.get(key));
        let diff = match old {
            Some(old) if old == text && !raw => continue,
            Some(old) if !raw => stack_core::content_diff::text_diff(old, text),
            _ => stack_core::content_diff::text_diff("", text),
        };
        file_texts.push(FileTextChange {
            file: key.to_owned(),
            diff,
            group: set.nested_repository(key).map(str::to_owned),
        });
    }
    // A nested repository's files after the folder's own, under its path.
    file_texts.sort_by(|a, b| a.group.cmp(&b.group));
    // The named files' record is a baseline only while its digest is the
    // one inside the approved hash (the copies are checked against it).
    let approved_scripts = kept
        .as_ref()
        .and_then(|k| k.parts.as_ref())
        .and_then(|p| p.scripts.clone());
    let trusted_scripts = baseline
        .then(|| crate::stack_trust::trusted_scripts(dir, SCRIPTS_RECORD))
        .flatten()
        .filter(|m| approved_scripts.as_deref() == Some(m.digest().as_str()));
    let files = set
        .scripts()
        .summary(
            SCRIPTS_WHAT,
            true,
            trusted_scripts.as_ref(),
            trusted_scripts
                .is_some()
                .then(|| crate::stack_trust::trusted_copies(dir, SCRIPTS_RECORD))
                .flatten()
                .as_ref(),
        )
        .into_iter()
        .collect();
    TrustPrompt {
        kind: PromptKind::AgentFiles,
        root: crate::roots::display(dir),
        commands: cards(set),
        stacks: Vec::new(),
        files,
        notes,
        previous: Previous::of(had.is_some(), crate::trust_prompt::kept(dir, PROMPT_RECORD)),
        file_text: None,
        file_texts,
    }
}

/// Keep what was just trusted, to explain the next prompt: the named
/// files' manifest and copies, the cards, the settings texts. Best effort.
fn keep(dir: &Path, set: &AutorunSet, hash: &str) {
    crate::stack_trust::keep_trusted_content(dir, SCRIPTS_RECORD, set.scripts(), &[]);
    crate::trust_prompt::keep(dir, PROMPT_RECORD, &content_of(set));
    let texts = KeptTexts {
        hash: hash.to_owned(),
        files: set
            .configs()
            .filter_map(|(k, c)| c.text.as_ref().map(|t| (k.to_owned(), t.clone())))
            .collect(),
        parts: Some(set.parts()),
        kinds: set.configs().map(|(k, c)| (k.to_owned(), c.kind)).collect(),
    };
    let name = stack_core::content_diff::copies_record(TEXTS_RECORD);
    if let Err(e) = for_dir(dir).and_then(|g| g.write(Scope::Project, &name, &texts)) {
        log::warn!(
            "{}: the trusted agent settings' text was not kept: {e}",
            dir.display()
        );
    }
}

/// The person's Trust on the prompt for `dir` that showed `shown`: the set
/// is read again and must still hash to `shown` (else nothing is trusted),
/// `approve` (the security key gate) approves exactly that hash, and only
/// then is it recorded.
pub fn confirm(
    dir: &Path,
    shown: &str,
    approve: &dyn Fn(&crate::touch_gate::Action<'_>) -> Result<(), String>,
) -> Result<(), String> {
    confirm_in(dir, shown, &Reach::Host, approve)
}

/// [`confirm`] of the prompt a launch with `reach` showed: the set is read
/// again as that launch reads it.
pub fn confirm_in(
    dir: &Path,
    shown: &str,
    reach: &Reach,
    approve: &dyn Fn(&crate::touch_gate::Action<'_>) -> Result<(), String>,
) -> Result<(), String> {
    let set = set_in(dir, reach);
    let hash = set.hash();
    if hash != shown {
        return Err(format!(
            "The agent settings in {} {STALE}; nothing was trusted",
            crate::roots::display(dir),
        ));
    }
    if let Some(r) = set.refusal() {
        return Err(format!("This folder's agent files cannot be trusted: {r}."));
    }
    if let Some(r) = set.scripts().refusal() {
        return Err(format!(
            "This content cannot be trusted: the files the agent settings run: {r}."
        ));
    }
    let shown_dir = crate::roots::display(dir);
    approve(&crate::touch_gate::Action {
        kind: ActionKind::TrustAgentFiles,
        target: &target(dir),
        content_hash: &hash,
        description: &format!(
            "Trust what agents started in \"{}\" run and follow (the hooks, servers, tasks, instructions, rules, commands and skills of its agent files, and its git hooks and git config)",
            crate::touch_gate::prompt_part(&shown_dir)
        ),
    })?;
    let mut record = record_of(dir).unwrap_or_default();
    record.set(
        reach,
        Trusted {
            hash: hash.clone(),
            pushed: None,
        },
    );
    for_dir(dir)
        .and_then(|g| g.write(Scope::Project, TRUST_RECORD, &record))
        .map_err(|e| format!("the trust was not recorded: {e}"))?;
    keep(dir, &set, &hash);
    asks().remove_folder(dir);
    Ok(())
}

// ---- trust from an approved push ------------------------------------------------

/// What approving a push trusts of the agent files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeAgentFiles {
    pub hash: String,
    /// The git config files the hash covers beside the tree's files.
    pub git_files: Vec<GitFileText>,
}

/// A git config file as a push review shows it (credentials masked).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFileText {
    pub file: String,
    pub text: String,
}

/// A scratch folder, removed when dropped.
struct ScratchDir(PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The hash of the agent files `t`'s worktree would hold if it held exactly
/// `tree` (a tree of its clone): the files the worktree's set reads now are
/// written from the tree's own bytes into a scratch folder and read there,
/// so nothing the tree does not hold is in it (an ignored or untracked file
/// in the worktree is missing there, and its absence is in the hash). A
/// local settings file counts as tracked when the tree holds it. `None`
/// when the tree holds no agent files or the set read there cannot be
/// trusted.
///
/// The worktree's git config is not in the tree and joins the hash only
/// while it is plain; [`TreeAgentFiles::git_files`] is what the review
/// shows of it.
pub fn hash_of_tree(
    t: &stack_core::push::Target,
    tree: &str,
    scratch_root: &Path,
) -> Result<Option<TreeAgentFiles>, String> {
    let disk = set_in(&t.worktree, &Reach::contained(&t.worktree));
    let keys: Vec<String> = disk
        .read_keys()
        .into_iter()
        .filter(|k| !k.starts_with("../") && !k.ends_with('/') && !disk.is_git_file(k))
        .collect();
    if keys.is_empty() {
        return Ok(None);
    }
    std::fs::create_dir_all(scratch_root).map_err(|e| e.to_string())?;
    let name = crate::control_http::random_hex(12).map_err(|e| e.to_string())?;
    let dir = ScratchDir(scratch_root.join(format!("agent-files-{name}")));
    std::fs::create_dir_all(&dir.0).map_err(|e| e.to_string())?;
    let written = stack_core::push::write_tree_files(t, tree, &keys, scratch_root, &dir.0)?;
    let present: std::collections::BTreeSet<String> = written.into_iter().collect();
    let tracked = |p: &str| present.contains(p);
    let set = AutorunSet::collect_with(
        std::slice::from_ref(&dir.0),
        &Options {
            exempt_untracked_local_lists: exemptions().untracked_local_lists,
            tracked: Some(&tracked),
            walk_budget: Some(walk_settings().budget()),
            ..Options::default()
        },
    );
    if set.is_empty() || set.refusal().is_some() || set.scripts().refusal().is_some() {
        return Ok(None);
    }
    Ok(set.with_plain_git_of(&disk).map(|s| TreeAgentFiles {
        hash: s.hash(),
        git_files: s
            .configs()
            .filter(|(k, _)| s.is_git_file(k))
            .map(|(k, c)| GitFileText {
                file: k.to_owned(),
                text: c.text.clone().unwrap_or_default(),
            })
            .collect(),
    }))
}

/// After the person's approved push of `dir` (a contained agent's
/// worktree): trust its agent files when they hash to exactly `expected`,
/// the hash the approval covered ([`hash_of_tree`] of the pushed tree),
/// keeping `grant` (the signed approval of the push review `review`) as the
/// proof. A worktree whose files differ from the pushed tree's (a file the
/// tree did not hold, a change since) is not trusted and asks at the next
/// spawn as usual.
pub fn trust_pushed(
    dir: &Path,
    expected: &str,
    review: &str,
    grant: Option<SignedGrant>,
) -> Result<(), String> {
    // The worktree as its contained agent's launch reads it, so the trust
    // holds the hash that launch checks.
    let set = set_in(dir, &Reach::contained(dir));
    let hash = set.hash();
    if hash != expected {
        return Err(
            "the worktree's agent files are not exactly the pushed ones; agents started there ask first"
                .to_owned(),
        );
    }
    if set.refusal().is_some() || set.scripts().refusal().is_some() {
        return Err("the worktree's agent files cannot be trusted".to_owned());
    }
    let mut record = record_of(dir).unwrap_or_default();
    record.set(
        &Reach::contained(dir),
        Trusted {
            hash: hash.clone(),
            pushed: grant.map(|grant| PushedProof {
                review: review.to_owned(),
                grant,
            }),
        },
    );
    for_dir(dir)
        .and_then(|g| g.write(Scope::Project, TRUST_RECORD, &record))
        .map_err(|e| format!("the trust was not recorded: {e}"))?;
    keep(dir, &set, &hash);
    asks().remove_folder(dir);
    Ok(())
}

// ---- the folders waiting for the person -----------------------------------------

struct Ask {
    id: String,
    folder: PathBuf,
    hash: String,
    by: TermId,
    created: Instant,
    contained: bool,
}

/// A folder an agent's spawn was refused in, as Needs you lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskDto {
    pub id: String,
    pub folder: String,
    /// The agent whose spawn was refused.
    pub process_id: TermId,
    pub age_secs: u64,
    /// A contained agent's spawn: Review reads the folder as its container
    /// sees it.
    pub contained: bool,
}

type Listener = Box<dyn Fn() + Send + Sync>;

/// The folders waiting for the person's review.
#[derive(Default)]
pub struct Asks {
    inner: Mutex<Vec<Ask>>,
    listener: Mutex<Option<Listener>>,
}

static ASKS: OnceLock<Asks> = OnceLock::new();

/// This process's waiting folders.
pub fn asks() -> &'static Asks {
    ASKS.get_or_init(Asks::default)
}

/// Tell the window when the waiting folders change, and how a check that
/// takes a while is going.
pub fn install(app: tauri::AppHandle) {
    let to_window = app.clone();
    asks().set_listener(Box::new(move || {
        use tauri::Emitter;
        let _ = app.emit(CHANGED_EVENT, ());
    }));
    walks().set_listener(Arc::new(move |ev: &WalkEvent| {
        use tauri::Emitter;
        if ev.phase != WalkPhase::Started {
            let _ = to_window.emit(WALK_EVENT, ev);
        }
    }));
}

impl Asks {
    fn inner(&self) -> std::sync::MutexGuard<'_, Vec<Ask>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        if let Some(l) = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            l();
        }
    }

    pub fn set_listener(&self, listener: Listener) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = Some(listener);
    }

    /// An agent's spawn in `folder` was refused for `hash`: one entry per
    /// folder, the newest replacing an older one.
    pub fn add(&self, folder: &Path, hash: &str, by: TermId) {
        self.add_in(folder, hash, by, false)
    }

    /// [`Asks::add`] of a contained agent's spawn when `contained`.
    pub fn add_in(&self, folder: &Path, hash: &str, by: TermId, contained: bool) {
        let id = crate::control_http::random_hex(12)
            .unwrap_or_else(|_| hash[..24.min(hash.len())].to_owned());
        let folder = crate::roots::resolve_best_effort(folder);
        {
            let mut inner = self.inner();
            inner.retain(|a| a.folder != folder);
            inner.push(Ask {
                id,
                folder,
                hash: hash.to_owned(),
                by,
                created: Instant::now(),
                contained,
            });
        }
        self.changed();
    }

    /// The folder `folder` was trusted: its entry goes.
    pub fn remove_folder(&self, folder: &Path) {
        let folder = crate::roots::resolve_best_effort(folder);
        let removed = {
            let mut inner = self.inner();
            let before = inner.len();
            inner.retain(|a| a.folder != folder);
            before != inner.len()
        };
        if removed {
            self.changed();
        }
    }

    pub fn dismiss(&self, id: &str) {
        self.inner().retain(|a| a.id != id);
        self.changed();
    }

    /// The waiting folders, oldest first.
    pub fn waiting(&self) -> Vec<AskDto> {
        self.inner()
            .iter()
            .map(|a| AskDto {
                id: a.id.clone(),
                folder: crate::roots::display(&a.folder),
                process_id: a.by,
                age_secs: a.created.elapsed().as_secs(),
                contained: a.contained,
            })
            .collect()
    }

    /// The hash an entry was refused for (tests and logs).
    pub fn hash_of(&self, folder: &Path) -> Option<String> {
        let folder = crate::roots::resolve_best_effort(folder);
        self.inner()
            .iter()
            .find(|a| a.folder == folder)
            .map(|a| a.hash.clone())
    }
}

// ---- the window's commands -------------------------------------------------------

/// The prompt for a folder and the hash a Trust must be answered with.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFilesPromptDto {
    pub folder: String,
    pub hash: String,
    pub prompt: TrustPrompt,
    /// When the check ran out of time: the largest folders it saw.
    pub largest: Vec<LargeFolder>,
}

#[tauri::command]
pub async fn agent_files_prompt(
    window: tauri::Window,
    folder: String,
    contained: Option<bool>,
) -> Result<AgentFilesPromptDto, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let dir = PathBuf::from(&folder);
        // Only what is shown and trusted differs: every launch is checked
        // again as it really runs, so a wrong flag here only asks again.
        let reach = Reach::of(&dir, contained.unwrap_or(false));
        let set = set_in(&dir, &reach);
        if set.cancelled() {
            return Err(format!("{CANCELLED}."));
        }
        Ok(AgentFilesPromptDto {
            hash: set.hash(),
            prompt: prompt_in(&dir, &set, &reach),
            largest: set.largest().to_vec(),
            folder,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Trust exactly the hash the prompt showed. Gated: the first answer is the
/// gate's "touch required", the window has the person approve, then asks
/// again.
#[tauri::command]
pub async fn confirm_agent_files_trust(
    window: tauri::Window,
    folder: String,
    hash: String,
    contained: Option<bool>,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let dir = Path::new(&folder);
        let reach = Reach::of(dir, contained.unwrap_or(false));
        confirm_in(dir, &hash, &reach, &crate::touch_gate::require)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Settings ▸ Security ▸ Agent files: the exceptions as stored and the
/// ones that count.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExemptionsDto {
    pub stored: Exemptions,
    pub effective: Exemptions,
}

#[tauri::command]
pub fn agent_files_exemptions(window: tauri::Window) -> Result<ExemptionsDto, String> {
    crate::sources::main_window_only(&window)?;
    let store = app_store()?;
    let stored = stored_exemptions(&store);
    Ok(ExemptionsDto {
        stored,
        effective: effective_exemptions(stored, &crate::touch_gate::granted),
    })
}

/// Gated when it turns an exception on: the first answer is the gate's
/// "touch required", the window has the person approve, then asks again.
#[tauri::command]
pub fn set_agent_files_exemptions(
    window: tauri::Window,
    exemptions: Exemptions,
) -> Result<ExemptionsDto, String> {
    crate::sources::main_window_only(&window)?;
    let store = app_store()?;
    set_exemptions(
        &store,
        &crate::touch_gate::require,
        &crate::touch_gate::granted,
        exemptions,
    )?;
    agent_files_exemptions(window)
}

/// Settings ▸ Security ▸ Agent files: the walk's time limit as stored, the
/// one that counts, and the built-in one.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkSettingsDto {
    pub stored: WalkSettings,
    pub effective: WalkSettings,
    pub default_secs: u64,
}

#[tauri::command]
pub fn agent_files_walk_settings(window: tauri::Window) -> Result<WalkSettingsDto, String> {
    crate::sources::main_window_only(&window)?;
    let store = app_store()?;
    let stored = stored_walk(&store);
    Ok(WalkSettingsDto {
        stored,
        effective: effective_walk(stored, &crate::touch_gate::granted),
        default_secs: stack_core::agent_autorun::WALK_TIME_BUDGET.as_secs(),
    })
}

/// Gated unless it goes back to the default: the first answer is the
/// gate's "touch required", the window has the person approve, then asks
/// again.
#[tauri::command]
pub fn set_agent_files_walk_settings(
    window: tauri::Window,
    settings: WalkSettings,
) -> Result<WalkSettingsDto, String> {
    crate::sources::main_window_only(&window)?;
    let store = app_store()?;
    set_walk(
        &store,
        &crate::touch_gate::require,
        &crate::touch_gate::granted,
        settings,
    )?;
    agent_files_walk_settings(window)
}

/// Cancel the running check of `folder`: the start waiting on it is
/// refused, and nothing is trusted.
#[tauri::command]
pub fn agent_files_cancel_walk(window: tauri::Window, folder: String) -> Result<bool, String> {
    crate::sources::main_window_only(&window)?;
    Ok(walks().cancel(Path::new(&folder)))
}

#[tauri::command]
pub fn agent_files_waiting(window: tauri::Window) -> Result<Vec<AskDto>, String> {
    crate::sources::main_window_only(&window)?;
    Ok(asks().waiting())
}

#[tauri::command]
pub fn agent_files_dismiss(window: tauri::Window, id: String) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    asks().dismiss(&id);
    Ok(())
}
