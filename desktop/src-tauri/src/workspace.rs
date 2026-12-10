//! Workspace-level commands.
//!
//! Two groups of commands belong to no project:
//!
//! - **App-only commands** in `workspace.json` (beside projects.json),
//!   added and edited in the app. No trust gate: workspace.json is written
//!   only by the app, so every definition is the person's own (the
//!   native-store rationale).
//! - **Workspace-file commands**: the commands of the shared workspace
//!   file chosen in Settings ▸ Workspace (see
//!   `project_model::workspace_file`). That file lives wherever the person
//!   keeps it, often in a repository others push to, so it is trusted like
//!   a project's `chappa.yml` (see [`crate::workspace_file`]): nothing in it
//!   starts, its sources are not connected and its stack runner does not
//!   run until its content is trusted, and a change asks again. Its
//!   sources get an address and a token from the app like a project's,
//!   and their jobs open in the workspace records.
//!
//! The STORE half (read/write/validate/round-trip) lives in
//! `project_model::workspace`; this module is the Tauri glue: the managed
//! state, the frontend commands, the file's lifecycle, and the app-exit
//! shutdown. Both groups share one runtime map keyed by command name; a
//! file command named like an app-only command is not run (it is listed
//! with the clash) so every name-keyed surface stays unambiguous.
//!
//! The lifecycle reuses the SAME machinery the project processes use — the
//! registry (terminals, frames channels, exit handlers), the project-model
//! `Lifecycle`/`ProcessStatus` (incl. the 500ms-alive tick), and the
//! execution profile.
//!
//! `restart_when_changed` is ACCEPTED on the stored definition but IGNORED
//! here — no watcher. The field rides the DTO/editor (the modal keeps its
//! row, exactly like the project editor; hiding it would be confusing), and
//! the spawn simply never watches.
//!
//! Auto_start at launch is FRONTEND-driven, exactly like project auto-starts:
//! a spawn MUST have the webview's frames channel, which Rust cannot
//! fabricate (the control-surface constraint). The UI reads the
//! `autoStart` flags off `list_workspace_commands` (and, for the file's
//! commands, whether the file is trusted) and starts each one after
//! settings load, before it restores the open project. `init` builds a
//! never-started runtime for every stored command so the rows are ready
//! regardless.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use project_model::backoff::RestartBackoff;
use project_model::file_problem::{FileKind, FileProblem};
use project_model::records::{RecordKind, Run, RunHead, TailKind};
use project_model::settings::Settings;
use project_model::status::{Lifecycle, ProcessEvent, RUNNING_AFTER_MS};
use project_model::watcher::RestartWatcher;
use project_model::workspace::{validate_workspace_def, WorkspaceStore};
use project_model::workspace_file::LinkedFile;
use project_model::yml::ProcessDef;
use serde::Serialize;
use stack_core::safety::secrets::config::ProjectScanConfig;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, State};
use term_core::actor::epoch_ms;
use term_core::pty::PtySpec;
use term_core::status::ProcessStatus;
use term_core::stop::{Plan, StopControl};

use crate::coordination::Coordination;
use crate::projects::{process_command, ProcessDefDto};
use crate::records::RunLedger;
use crate::registry::{
    actor_config, emit_created, AppCreatedBroadcast, ChannelSink, CommandOwner, CreatedEvent,
    ExitHandler, GracefulStop, RecordBinding, Registry, TermId,
};
use crate::settings::SettingsState;
use crate::sources::Sources;
use crate::workspace_file::{self as wsfile, Content};

/// One workspace command at runtime. Same shape as a project `ProcessRuntime`,
/// minus the project-root / watcher fields (no project, no restart_when_changed
/// watcher).
struct WsProc {
    def: ProcessDef,
    lifecycle: Lifecycle,
    term_id: Option<TermId>,
    exit_code: Option<i32>,
    backoff: RestartBackoff,
    /// The frontend's frames channel, retained so auto_restart can respawn
    /// into the SAME terminal id/channel without the webview re-subscribing.
    channel: Option<Channel<InvokeResponseBody>>,
    spawned_at: Instant,
    /// Incremented on every spawn/stop/restart; a scheduled auto-restart
    /// carries the generation it was scheduled under and bails if a user
    /// action superseded it while it waited.
    generation: u32,
    /// A command of the workspace file (else an app-only command).
    from_file: bool,
    /// The definition the live terminal was spawned with: a trusted change
    /// of the file restarts only the commands whose definition changed.
    spawned_def: Option<ProcessDef>,
    /// The stack definition hash a stack runner of the file is launched
    /// with (`None`: nothing trusted, it runs nothing).
    trusted_definition: Option<String>,
    /// The gitleaks config the file names, as a stack runner of the file is
    /// launched with it: pinned at the hash trusted with the file.
    scan_config: ProjectScanConfig,
    /// Why this file command cannot run, if it cannot (a path outside the
    /// file's folder).
    problem: Option<String>,
    /// Started at least once since the app launched (the launch and a first
    /// trust start only the auto-start commands that never ran).
    started_once: bool,
    /// A clean stop is under way: the row reads "Stopping…" and a start
    /// waits for it, so the next run finds its ports free.
    stopping: bool,
}

fn fresh(def: ProcessDef) -> WsProc {
    WsProc {
        def,
        lifecycle: Lifecycle::new(),
        term_id: None,
        exit_code: None,
        backoff: RestartBackoff::new(),
        channel: None,
        spawned_at: Instant::now(),
        generation: 0,
        from_file: false,
        spawned_def: None,
        trusted_definition: None,
        scan_config: ProjectScanConfig::None,
        problem: None,
        started_once: false,
        stopping: false,
    }
}

fn fresh_file(def: ProcessDef, problem: Option<String>) -> WsProc {
    WsProc {
        from_file: true,
        problem,
        ..fresh(def)
    }
}

/// The linked workspace file.
struct FileLink {
    file: LinkedFile,
    target: String,
    /// What the file says now, or why it does not load.
    content: Result<Content, String>,
    /// File commands not run because an app-only command has their name.
    clashes: Vec<String>,
    /// Watches the file; dropped with the link.
    _watcher: Option<RestartWatcher>,
    /// Watches the files its trust covers by content (its auto-start
    /// commands' scripts, what its stacks run on their own): a change
    /// reloads the file like an edit of the file itself, so it asks again.
    content_watchers: crate::projects::ContentWatchers,
}

struct WsInner {
    store: Option<WorkspaceStore>,
    app: Option<AppHandle>,
    settings: SettingsState,
    /// Lifecycle state per command name: app-only commands in stored
    /// order, then the file's commands in file order.
    procs: IndexMap<String, WsProc>,
    shutting_down: bool,
    /// The run ledger a command's runs are written to (see the projects
    /// runtime for why the ledger handle lives beside the store).
    ledger: RunLedger,
    file: Option<FileLink>,
    /// The setting names a file that cannot be located.
    file_error: Option<String>,
    /// Bumped on every link and unlink: a file watcher started for an
    /// earlier link stops reloading.
    link_generation: u64,
    sources: Sources,
    registry: Option<Registry>,
}

impl Default for WsInner {
    fn default() -> Self {
        Self {
            store: None,
            app: None,
            settings: SettingsState::default(),
            procs: IndexMap::new(),
            shutting_down: false,
            ledger: RunLedger::default(),
            file: None,
            file_error: None,
            link_generation: 0,
            sources: Sources::default(),
            registry: None,
        }
    }
}

/// What a file command's spawn needs of the link, cloned out before the
/// command itself is borrowed.
#[derive(Clone)]
struct FileCtx {
    file: LinkedFile,
    sources: Sources,
}

impl WsInner {
    fn file_ctx(&self) -> Option<FileCtx> {
        self.file.as_ref().map(|l| FileCtx {
            file: l.file.clone(),
            sources: self.sources.clone(),
        })
    }

    /// Whether the linked file's loaded content is the trusted content.
    fn file_trusted(&self) -> bool {
        match (&self.file, &self.store) {
            (Some(link), Some(store)) => link.content.as_ref().is_ok_and(|c| {
                wsfile::is_trusted(store, &link.target, &c.trust_hash, wsfile::gate_granted)
            }),
            _ => false,
        }
    }

    fn file_command_names(&self) -> Vec<String> {
        self.procs
            .iter()
            .filter(|(_, p)| p.from_file)
            .map(|(n, _)| n.clone())
            .collect()
    }
}

/// The managed workspace state.
#[derive(Clone, Default)]
pub struct Workspace {
    inner: Arc<Mutex<WsInner>>,
}

impl Workspace {
    /// Called once from setup (AFTER settings load): point the
    /// store at `<app-config>/workspace.json` and start the 500ms-alive
    /// ticker. Builds a never-started runtime per stored command so the rows
    /// are addressable; actual auto_start spawns are frontend-initiated (the
    /// frames-channel constraint). Every stored command gets its record id
    /// here, so the rows carry one before their first start.
    pub fn init(
        &self,
        app: &AppHandle,
        config_dir: std::path::PathBuf,
        settings: SettingsState,
        coordination: Coordination,
    ) {
        let store = WorkspaceStore::new(config_dir.join("workspace.json"));
        let defs = store.commands();
        for name in defs.keys() {
            if let Err(e) = store.ensure_command_record_id(name) {
                log::warn!("workspace `{name}`: record id not assigned: {e}");
            }
        }
        {
            let mut inner = self.inner.lock().unwrap();
            inner.store = Some(store);
            inner.app = Some(app.clone());
            inner.settings = settings;
            inner.procs = defs.into_iter().map(|(n, d)| (n, fresh(d))).collect();
            inner.ledger = RunLedger::new(coordination);
        }
        spawn_ticker(self.inner.clone());
    }

    /// Called once from setup, after the source registry is up: load the
    /// workspace file the settings name, if any. Nothing starts here; the
    /// window starts the trusted file's auto-start commands at launch, as
    /// it does the app-only ones.
    pub fn attach(&self, registry: Registry, sources: Sources) {
        let Ok(mut inner) = self.lock() else {
            return;
        };
        inner.registry = Some(registry);
        inner.sources = sources;
        let setting = inner.settings.snapshot().workspace_file;
        if !setting.trim().is_empty() {
            match LinkedFile::locate(Path::new(setting.trim())) {
                Ok(file) => link_locked(&mut inner, &self.inner, file),
                Err(e) => {
                    log::warn!("[workspace] the workspace file is not loaded: {e}");
                    inner.file_error = Some(e);
                }
            }
        }
    }

    /// A workspace state over an explicit store and no app handle (tests,
    /// headless services).
    pub fn with_store(store: WorkspaceStore) -> Self {
        let this = Self::default();
        {
            let mut inner = this.inner.lock().unwrap();
            inner.procs = store
                .commands()
                .into_iter()
                .map(|(n, d)| (n, fresh(d)))
                .collect();
            inner.store = Some(store);
        }
        this
    }

    /// Tests and headless services: the settings and source registry a
    /// workspace without an app handle works with.
    pub fn set_parts(&self, settings: SettingsState, sources: Sources) {
        if let Ok(mut inner) = self.lock() {
            inner.settings = settings;
            inner.sources = sources;
        }
    }

    /// The store handle (stateless: every call reads the file fresh).
    pub fn store(&self) -> Result<WorkspaceStore, String> {
        self.lock()?
            .store
            .clone()
            .ok_or_else(|| "workspace store not initialized".to_owned())
    }

    pub fn app_handle(&self) -> Result<AppHandle, String> {
        self.lock()?
            .app
            .clone()
            .ok_or_else(|| "app handle not initialized".to_owned())
    }

    /// The frontend's start (a frames channel in hand) for a record start
    /// of an app-only command (never a workspace file command that took the
    /// name of a deleted one).
    pub fn start_with_frames(
        &self,
        app: &AppHandle,
        registry: &Registry,
        name: String,
        frames: Channel<InvokeResponseBody>,
    ) -> Result<TermId, String> {
        if self.lock()?.procs.get(&name).is_some_and(|p| p.from_file) {
            return Err(format!("no app-only command named `{name}`"));
        }
        start_ws(app, registry, self, name, frames)
    }

    /// [`Workspace::start_with_frames`] for a record of the workspace file
    /// `target`: only while that file is the linked one, and only its own
    /// command of that name (never an app-only command that shares it).
    pub fn start_file_with_frames(
        &self,
        app: &AppHandle,
        registry: &Registry,
        target: &str,
        name: String,
        frames: Channel<InvokeResponseBody>,
    ) -> Result<TermId, String> {
        {
            let inner = self.lock()?;
            let linked = inner.file.as_ref().map(|l| l.target.as_str());
            if linked != Some(target) {
                return Err(format!(
                    "`{name}` belongs to a workspace file that is not linked now"
                ));
            }
            if !inner.procs.get(&name).is_some_and(|p| p.from_file) {
                return Err(format!("the workspace file has no command named `{name}`"));
            }
        }
        start_ws(app, registry, self, name, frames)
    }

    /// The delete behind the editor's command and a record removal (a
    /// command record IS its definition): the file is written first (a
    /// refused delete must not have killed anything), the record's run
    /// history is pruned, then the running process, if any, is stopped.
    pub fn delete_command(
        &self,
        app: &AppHandle,
        registry: &Registry,
        name: &str,
    ) -> Result<Vec<WorkspaceCommandDto>, String> {
        let mut inner = self.lock()?;
        if inner.procs.get(name).is_some_and(|p| p.from_file) {
            delete_file_command(&mut inner, registry, Some(app), &self.inner, name)?;
            return Ok(dtos(&inner));
        }
        let store = inner
            .store
            .clone()
            .ok_or_else(|| "workspace store not initialized".to_owned())?;
        let record_id = store.command_record_id(name);
        store.delete_command(name)?;
        if let Some(record_id) = record_id {
            if let Err(e) = inner.ledger.delete_records(&[record_id]) {
                log::warn!("workspace delete `{name}`: run history not pruned: {e}");
            }
        }
        rebuild(&mut inner, registry, app, self.arc());
        Ok(dtos(&inner))
    }

    /// Stop one command by name (idempotent). `app` may be absent (no
    /// window, as in tests): nothing is told then.
    ///
    /// A live command is stopped cleanly on a thread of its own: it gets an
    /// interrupt and the grace period to clean up, the row reads
    /// "Stopping…" meanwhile and stopped once nothing the run started is
    /// left. The answer comes at once (`true` = a stop is under way). A
    /// second Stop changes nothing; `force` (Force stop) skips what is left
    /// of the grace.
    pub fn stop(
        &self,
        registry: &Registry,
        app: Option<&AppHandle>,
        name: &str,
        force: bool,
    ) -> Result<bool, String> {
        let mut inner = self.lock()?;
        let settings = inner.settings.snapshot();
        let proc = inner
            .procs
            .get_mut(name)
            .ok_or_else(|| format!("no command named `{name}`"))?;
        if proc.stopping {
            if force {
                if let Some(term_id) = proc.term_id {
                    registry.force_stop(term_id);
                }
            }
            return Ok(true);
        }
        let Some(term_id) = live_term(proc) else {
            stop_locked(&mut inner, registry, app, name)?;
            return Ok(false);
        };
        // Cancels any scheduled auto-restart, and makes this run's exit hook
        // stale: the stop decides how the run ends.
        proc.generation += 1;
        proc.stopping = true;
        let (status, exit_code) = (proc.lifecycle.status(), proc.exit_code);
        let plan = crate::stop_plans::command_stop(&settings, proc.def.stop_grace);
        drop(inner);
        emit_ws_status(app, name, status, exit_code, Some(term_id), true);

        let control = Arc::new(StopControl::new());
        if force {
            control.force();
        }
        let (registry, app, workspace, name) = (
            registry.clone(),
            app.cloned(),
            self.clone(),
            name.to_owned(),
        );
        std::thread::spawn(move || {
            let end = registry.close_gracefully(term_id, &plan, control);
            workspace.finish_stop(app.as_ref(), &name, term_id, end);
        });
        Ok(true)
    }

    /// Stop the command whose run is terminal `term_id`, through its own
    /// stop (the grace period, the row reading stopped after), when a
    /// workspace command owns that terminal: `Some(true)` while it gets
    /// its grace period, `Some(false)` when it was stopped at once, `None`
    /// when no command owns the terminal.
    pub fn stop_owner_of_terminal(
        &self,
        registry: &Registry,
        app: Option<&AppHandle>,
        term_id: TermId,
        force: bool,
    ) -> Result<Option<bool>, String> {
        let owner = {
            let inner = self.lock()?;
            inner
                .procs
                .iter()
                .find(|(_, p)| p.term_id == Some(term_id))
                .map(|(name, _)| name.clone())
        };
        match owner {
            Some(name) => self.stop(registry, app, &name, force).map(Some),
            None => Ok(None),
        }
    }

    /// The stop of `term_id` is over: the row reads stopped, unless
    /// something newer replaced the run meanwhile.
    fn finish_stop(&self, app: Option<&AppHandle>, name: &str, term_id: TermId, end: GracefulStop) {
        let Ok(mut inner) = self.lock() else {
            return;
        };
        let file_path = inner.file.as_ref().map(|l| l.file.path.clone());
        let sources = inner.sources.clone();
        let Some(proc) = inner.procs.get_mut(name) else {
            return;
        };
        if !proc.stopping || proc.term_id != Some(term_id) {
            return;
        }
        proc.stopping = false;
        proc.term_id = None;
        let status = proc.lifecycle.on(ProcessEvent::Stop, now_ms());
        if proc.from_file && proc.def.is_source() {
            if let Some(path) = file_path {
                sources.process_gone(&path, name, "was stopped");
            }
        }
        let exit_code = proc.exit_code;
        drop(inner);
        if let GracefulStop::Ended(end) = end {
            log::info!("workspace `{name}` stopped ({})", end.as_str());
        }
        emit_status(app, name, status, exit_code, None);
    }

    /// Wait (bounded) until a clean stop of `name`, if one is under way, is
    /// over: a start after a stop must find the old run's ports released.
    fn wait_stopped(&self, name: &str) {
        let deadline = Instant::now() + STOP_WAIT;
        while Instant::now() < deadline {
            let stopping = self
                .lock()
                .ok()
                .is_some_and(|inner| inner.procs.get(name).is_some_and(|p| p.stopping));
            if !stopping {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// The status of the workspace file's commands, for a caller of the
    /// control surface: names, statuses and flags only (no command lines,
    /// environment or paths). Reading it is open to agents; starting,
    /// stopping and editing these commands is the person's.
    pub fn file_status_json(&self) -> serde_json::Value {
        let Ok(inner) = self.lock() else {
            return serde_json::json!({"linked": false});
        };
        let Some(link) = &inner.file else {
            return serde_json::json!({"linked": false});
        };
        let trusted = inner.file_trusted();
        let commands: Vec<serde_json::Value> = inner
            .procs
            .iter()
            .filter(|(_, p)| p.from_file)
            .map(|(name, p)| {
                serde_json::json!({
                    "name": name,
                    "status": p.lifecycle.status().as_str(),
                    "auto_start": p.def.auto_start,
                    "source": p.def.is_source(),
                    "term_id": live_term(p),
                    "runnable": p.problem.is_none() && trusted,
                })
            })
            .collect();
        serde_json::json!({
            "linked": true,
            "file": link.file.file_name(),
            "name": link.content.as_ref().ok().and_then(|c| c.yml.name.clone()),
            "loads": link.content.is_ok(),
            "trusted": trusted,
            "commands": commands,
        })
    }

    /// App-exit: stop every workspace command, cancel pending restarts, and
    /// let the registry's `shutdown_all` be authoritative.
    pub fn shutdown(&self, registry: &Registry) {
        let mut inner = self.inner.lock().unwrap();
        inner.shutting_down = true;
        let mut closing = Vec::new();
        for proc in inner.procs.values_mut() {
            proc.generation += 1; // cancels any scheduled respawn
            if let Some(id) = proc.term_id.take() {
                closing.push(id);
            }
        }
        // Closed after the lock is released: a close joins the terminal's
        // pump, which may be waiting on this lock to report an exit.
        drop(inner);
        for id in closing {
            registry.close(id);
        }
    }

    /// Link the workspace file at `path` (choose, or change): the old
    /// file's commands stop and its sources disconnect first, then the new
    /// file loads. Nothing of the new file starts until its content is
    /// trusted (the window asks with the status this answers).
    pub fn link(
        &self,
        registry: &Registry,
        app: Option<&AppHandle>,
        path: &Path,
    ) -> Result<WorkspaceFileStatusDto, String> {
        let file = LinkedFile::locate(path)?;
        let mut inner = self.lock()?;
        unlink_locked(&mut inner, registry, app);
        inner
            .settings
            .set_workspace_file(&file.path.display().to_string())?;
        link_locked(&mut inner, &self.inner, file);
        Ok(status_dto(&inner))
    }

    /// Unlink the workspace file: its commands stop, its sources
    /// disconnect, and the setting is cleared. The window confirms first.
    pub fn unlink(&self, registry: &Registry, app: Option<&AppHandle>) -> Result<(), String> {
        let mut inner = self.lock()?;
        unlink_locked(&mut inner, registry, app);
        inner.settings.set_workspace_file("")
    }

    /// Move the linked file, still named `chappa.yml`, to its own name
    /// (`chappa.workspace.yml`, its stacks to `chappa.stack.yml` beside it;
    /// see [`LinkedFile::move_to_own_name`]), freeing `chappa.yml` for a
    /// project. Only at the person's request. The setting follows the file;
    /// the old file's commands stop and its sources disconnect, and the new
    /// file is another file with other content, so it asks for trust before
    /// anything in it starts.
    pub fn rename_to_own_name(
        &self,
        registry: &Registry,
        app: Option<&AppHandle>,
    ) -> Result<WorkspaceFileStatusDto, String> {
        let mut inner = self.lock()?;
        let file = inner
            .file
            .as_ref()
            .map(|l| l.file.clone())
            .ok_or_else(|| "no workspace file is linked".to_owned())?;
        let settings = inner.settings.clone();
        let moved =
            file.move_to_own_name(|f| settings.set_workspace_file(&f.path.display().to_string()))?;
        unlink_locked(&mut inner, registry, app);
        link_locked(&mut inner, &self.inner, moved);
        Ok(status_dto(&inner))
    }

    /// The linked file's status: where it is, whether it loads, whether it
    /// is trusted, and the trust prompt when it is not.
    pub fn file_status(&self) -> Result<WorkspaceFileStatusDto, String> {
        let inner = self.lock()?;
        Ok(status_dto(&inner))
    }

    /// The definition the file command `name` is launched with now: a stack
    /// runner's carries the trusted definition hash and the gitleaks configs
    /// on its command line.
    pub fn launch_definition(&self, name: &str) -> Option<ProcessDef> {
        let inner = self.lock().ok()?;
        let settings = inner.settings.snapshot();
        inner
            .procs
            .get(name)
            .filter(|p| p.from_file)
            .map(|p| effective_def(p, &settings))
    }

    /// The gitleaks config the linked file names, and whether its stack
    /// runner uses it (for Settings ▸ Security). `None` when no file is
    /// linked, it does not load, or it names none.
    pub fn scan_config(&self) -> Option<WorkspaceScanConfigDto> {
        let inner = self.lock().ok()?;
        scan_config_dto(&inner)
    }

    /// The trust answer for the linked file's content as its prompt showed
    /// it (`shown`); see [`trust_locked`]. Answers the auto-start commands
    /// the window starts now.
    pub fn trust(
        &self,
        registry: Option<&Registry>,
        app: Option<&AppHandle>,
        shown: &str,
    ) -> Result<Vec<String>, String> {
        let mut inner = self.lock()?;
        trust_locked(&mut inner, registry, app, &self.inner, shown)
    }

    /// Read the linked file again now (the file watcher does this on every
    /// change).
    pub fn reload(&self) -> Result<(), String> {
        let mut inner = self.lock()?;
        let registry = inner.registry.clone();
        let app = inner.app.clone();
        reload_file_locked(&mut inner, registry.as_ref(), app.as_ref(), &self.inner);
        Ok(())
    }

    /// Save an edit of the workspace file's command `original` (the
    /// window's editor, Settings ▸ Workspace): written back to the file,
    /// drafted from the file on disk, and followed like any change of the
    /// file. See [`save_file_command`] for how trust is carried.
    pub fn save_file_definition(&self, original: &str, def: ProcessDefDto) -> Result<(), String> {
        let (name, def) = def.into_def();
        let mut inner = self.lock()?;
        if !inner.procs.get(original).is_some_and(|p| p.from_file) {
            return Err(format!(
                "the workspace file has no command named `{original}`"
            ));
        }
        save_file_command(&mut inner, Some(original), &name, def)?;
        let registry = inner.registry.clone();
        let app = inner.app.clone();
        reload_file_locked(&mut inner, registry.as_ref(), app.as_ref(), &self.inner);
        Ok(())
    }

    /// The COMMANDS rows, both groups.
    pub fn rows(&self) -> Result<Vec<WorkspaceCommandDto>, String> {
        let inner = self.lock()?;
        Ok(dtos(&inner))
    }

    /// Whether the workspace file `target` is the linked one and defines a
    /// command `name` now.
    pub fn defines_file_command(&self, target: &str, name: &str) -> bool {
        self.lock().is_ok_and(|inner| {
            inner.file.as_ref().is_some_and(|l| l.target == target)
                && inner.procs.get(name).is_some_and(|p| p.from_file)
        })
    }

    /// The canonical path of the linked file, if one is linked.
    pub fn linked_file(&self) -> Option<std::path::PathBuf> {
        self.lock().ok()?.file.as_ref().map(|l| l.file.path.clone())
    }

    fn lock(&self) -> Result<MutexGuard<'_, WsInner>, String> {
        self.inner
            .lock()
            .map_err(|_| "workspace state poisoned".to_owned())
    }

    fn arc(&self) -> Arc<Mutex<WsInner>> {
        self.inner.clone()
    }
}

/// Wall-clock ms for the project-model lifecycle (see projects.rs `now_ms`).
fn now_ms() -> u64 {
    epoch_ms()
}

/// A workspace command's spawn spec. The working_dir rule is the workspace
/// one: ABSOLUTE path, or NONE = home (like a plain shell). Re-validated at
/// spawn so a hand-edited file cannot slip a relative path through.
fn build_workspace_spec(def: &ProcessDef, settings: &Settings) -> Result<PtySpec, String> {
    validate_workspace_def(def)?;
    let cwd = def.working_dir.as_ref().map(|d| d.to_path_buf());
    let (command, args, indirection_env) = process_command(&def.command, settings)?;
    Ok(PtySpec {
        command,
        args,
        cwd,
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

/// A workspace-file command's spawn spec: its working folder resolved
/// inside the file's folder (re-checked at every spawn, so a hand edit
/// cannot slip an escaping path through), the file's folder when it names
/// none.
fn build_file_spec(
    file: &LinkedFile,
    def: &ProcessDef,
    settings: &Settings,
) -> Result<PtySpec, String> {
    let cwd = file.working_dir(def)?;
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

/// The spawn spec of `proc`, whichever group it is in. A stack runner of
/// the file is launched with the definition hash the person trusted (it
/// runs nothing under any other), the gitleaks config from Settings and the
/// one the file names, pinned at its trusted hash.
fn spec_for(
    proc: &WsProc,
    file: Option<&LinkedFile>,
    settings: &Settings,
) -> Result<PtySpec, String> {
    if !proc.from_file {
        return build_workspace_spec(&proc.def, settings);
    }
    let file = file.ok_or_else(|| "the workspace file is not linked".to_owned())?;
    if crate::stack_trust::is_stack_serve(&proc.def) {
        let def = crate::stack_trust::launch_def(
            &proc.def,
            proc.trusted_definition.as_deref(),
            &settings.secret_scan_config,
            &proc.scan_config,
        )?;
        return build_file_spec(file, &def, settings);
    }
    build_file_spec(file, &proc.def, settings)
}

/// The definition `proc` is launched with: a stack runner's carries the
/// trusted definition hash and the gitleaks config on its command line, so
/// a change of either is a change of what runs.
fn effective_def(proc: &WsProc, settings: &Settings) -> ProcessDef {
    if proc.from_file && crate::stack_trust::is_stack_serve(&proc.def) {
        if let Ok(def) = crate::stack_trust::launch_def(
            &proc.def,
            proc.trusted_definition.as_deref(),
            &settings.secret_scan_config,
            &proc.scan_config,
        ) {
            return def;
        }
    }
    proc.def.clone()
}

/// Emit `workspace://status` — the card-status channel for the COMMANDS rows
/// (the terminals themselves emit `term://status` from the registry pump, the
/// same events plain shells use; this mirrors `project://process_status`).
fn emit_status(
    app: Option<&AppHandle>,
    name: &str,
    status: ProcessStatus,
    exit_code: Option<i32>,
    term_id: Option<TermId>,
) {
    emit_ws_status(app, name, status, exit_code, term_id, false);
}

/// [`emit_status`], saying whether a clean stop is under way (the row reads
/// "Stopping…" until the event that says it is over).
fn emit_ws_status(
    app: Option<&AppHandle>,
    name: &str,
    status: ProcessStatus,
    exit_code: Option<i32>,
    term_id: Option<TermId>,
    stopping: bool,
) {
    if let Some(app) = app {
        let _ = app.emit(
            "workspace://status",
            &serde_json::json!({
                "name": name,
                "status": status.as_str(),
                "exit_code": exit_code,
                "term_id": term_id,
                "stopping": stopping,
            }),
        );
    }
}

/// Longest a start waits for a stop of the same command.
const STOP_WAIT: Duration = crate::stop_plans::STOP_WAIT;

/// Tell the window the workspace file changed state (loaded, changed on
/// disk, trusted, unlinked): it re-reads the rows and the status, and asks
/// for trust when the content is not trusted.
fn emit_file_changed(inner: &WsInner) {
    if let Some(app) = &inner.app {
        let _ = app.emit("workspace://file", &status_dto(inner));
    }
}

/// Begin a run for workspace command `name` (the projects runtime's
/// `begin_command_run`, workspace edition): record id on first use, a fresh
/// run uuid, the store head and the ledger row, all before the terminal
/// exists. A file command's record is kept under its file's trust key.
/// Callers hold the workspace lock; `None` (logged) leaves this run
/// unrecorded.
fn begin_command_run(inner: &WsInner, name: &str) -> Option<RecordBinding> {
    let store = inner.store.as_ref()?;
    let from_file = inner.procs.get(name).is_some_and(|p| p.from_file);
    let assigned = match (&inner.file, from_file) {
        (Some(link), true) => store.ensure_file_record_id(&link.target, name),
        _ => store.ensure_command_record_id(name),
    };
    let record_id = match assigned {
        Ok(record_id) => record_id,
        Err(e) => {
            log::warn!("workspace `{name}`: no record for this run: {e}");
            return None;
        }
    };
    let run_uuid = match crate::control_http::random_hex(16) {
        Ok(uuid) => uuid,
        Err(e) => {
            log::warn!(
                "workspace `{name}`: no record for this run: cannot generate a run uuid: {e}"
            );
            return None;
        }
    };
    let run = Run::begin(run_uuid.clone(), now_ms(), TailKind::Text);
    if let Err(e) = store.begin_run(&record_id, run.clone()) {
        log::warn!("workspace `{name}`: run {run_uuid} not recorded: {e}");
        return None;
    }
    if let Err(e) = inner
        .ledger
        .insert(&record_id, None, RecordKind::Command, &run)
    {
        log::warn!("workspace `{name}`: ledger row for run {run_uuid} not written: {e}");
    }
    Some(RecordBinding {
        record_id,
        run_uuid,
    })
}

/// Wire one command's terminal spawn up with its auto_restart hook. `name` is
/// the command's key (there is no project id). `record` is this run's
/// binding ([`begin_command_run`]). A source of the workspace file gets a
/// fresh loopback address and token for this launch (the stack runner its
/// token and proof key over an inherited pipe), exactly as a project's
/// source does. Callers hold the workspace lock.
#[allow(clippy::too_many_arguments)]
fn spawn_proc(
    registry: &Registry,
    app: &AppHandle,
    ws: Arc<Mutex<WsInner>>,
    name: &str,
    settings: &Settings,
    proc: &mut WsProc,
    record: Option<RecordBinding>,
    file: Option<&FileCtx>,
) -> Result<TermId, String> {
    let mut spec = spec_for(proc, file.map(|f| &f.file), settings)?;
    let source = file.filter(|_| proc.from_file && proc.def.is_source());
    if let Some(f) = source {
        let runner = crate::stack_trust::is_stack_runner(&proc.def);
        let launch = f
            .sources
            .prepare_workspace_launch(&f.file.path, name, runner)?;
        spec.env.extend(launch.env());
        spec.handoff = launch.handoff();
        let cwd = spec.cwd.clone().unwrap_or_else(|| f.file.folder.clone());
        let folder = crate::sources::launch_folder_of(&cwd, &spec.args);
        // One stack runner per folder: a project in the same folder may
        // serve it already (the two share its chappa.stack.yml).
        if crate::stack_trust::is_stack_serve(&proc.def) {
            let who = format!(
                "the stack runner `{name}` of the workspace file {}",
                f.file.path.display()
            );
            if let Err(e) = f
                .sources
                .claim_stack_folder(&f.file.path, name, &who, &folder)
            {
                f.sources.launch_failed(&f.file.path, name, &e);
                return Err(e);
            }
        }
        f.sources.set_launch_folder(&f.file.path, name, folder);
        // As for a project's source: read what it runs and launch it held
        // to that; a malformed declaration starts nothing.
        let guarded = crate::sources::SourceCommand::of(&proc.def).and_then(|command| {
            f.sources
                .guard_launch(&f.file.path, name, &f.file.folder, &command, &mut spec)
        });
        if let Err(e) = guarded {
            f.sources.launch_failed(&f.file.path, name, &e);
            return Err(e);
        }
    }
    let channel = proc
        .channel
        .clone()
        .ok_or_else(|| format!("command `{name}` has no frames channel"))?;
    let cfg = actor_config(spec, None, settings);
    proc.generation += 1;
    proc.spawned_at = Instant::now();
    proc.lifecycle.on(ProcessEvent::Spawned, now_ms());
    // A new run supersedes any stop of the previous one.
    proc.stopping = false;

    let gone = source.map(|f| (f.sources.clone(), f.file.path.clone()));
    let on_exit = make_exit_handler(
        registry.clone(),
        app.clone(),
        ws,
        name.to_owned(),
        gone,
        proc.generation,
    );
    let record_id = record.as_ref().map(|r| r.record_id.clone());
    // The entry is a workspace command from birth: a listing never reports
    // it as a plain terminal.
    let created = registry.start_command(
        CommandOwner::Workspace,
        proc.term_id,
        cfg,
        Arc::new(ChannelSink::new(channel, app.clone())),
        Some(app.clone()),
        name.to_owned(),
        Some(on_exit),
        record,
    );
    let term_id = match created {
        Ok(id) => id,
        Err(e) => {
            if let Some(f) = source {
                f.sources.launch_failed(&f.file.path, name, &e);
            }
            return Err(e);
        }
    };
    proc.term_id = Some(term_id);
    // A command: a stop gives it the grace period to clean up.
    registry.set_graceful_stop(term_id);
    proc.spawned_def = Some(effective_def(proc, settings));
    proc.started_once = true;
    if let Some(f) = source {
        f.sources.launched(&f.file.path, name, term_id);
    }
    // Every run (first spawn, auto_restart, watcher respawn) is announced: a
    // respawn closes the previous run's terminal first, so a window that
    // dropped it on that close adopts the new run back onto the command's
    // row instead of losing its pane.
    emit_created(
        &AppCreatedBroadcast(app.clone()),
        CreatedEvent {
            term_id,
            name: name.to_owned(),
            kind: "process",
            project_id: None,
            agent_tool_id: None,
            run_as: None,
            parent_process_id: None,
            record_id,
            last_run: registry.run_head(term_id),
            record_kind: None,
        },
    );
    // Deliberately workspace-scoped: never bound to a project, so its
    // notification resolution follows the plain-shell rule (the UI's
    // expanded-project default fallback), "same rule as plain
    // shells".
    emit_status(
        Some(app),
        name,
        ProcessStatus::Starting,
        proc.exit_code,
        Some(term_id),
    );
    Ok(term_id)
}

/// The pump's exited-event hook: update the lifecycle, and when an
/// auto_restart command dies (not user-stopped) schedule a backoff respawn.
/// The respawn runs on a separate thread so this hook never blocks the pump.
/// A source's process ending marks the source down (`gone`).
fn make_exit_handler(
    registry: Registry,
    app: AppHandle,
    ws: Arc<Mutex<WsInner>>,
    name: String,
    gone: Option<(Sources, std::path::PathBuf)>,
    spawn_generation: u32,
) -> ExitHandler {
    Arc::new(move |term_id, code, success| {
        // A source's last output, read before any lock is taken: a start
        // that failed shows it in its error.
        let tail = gone
            .as_ref()
            .map(|_| crate::projects::source_exit_tail(&registry, term_id));
        let restart_plan = {
            let mut inner = match ws.lock() {
                Ok(inner) => inner,
                Err(_) => return, // poisoned: nothing left to manage
            };
            if inner.shutting_down {
                return;
            }
            let proc = match inner.procs.get_mut(&name) {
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
            emit_status(Some(&app), &name, status, code, proc.term_id);

            let restartable =
                proc.lifecycle.status() != ProcessStatus::Stopped && proc.term_id.is_some();
            let auto = proc.def.auto_restart && restartable;
            // The source hears of the exit only here, after the generation
            // check and under the lock its spawn holds: an exit that lands
            // before the spawn has registered the launch, or the late exit
            // of a run already replaced, cannot end the identity wait of
            // the run that stands (it would wait out its whole window
            // instead of saying the process exited). A source that failed
            // to start is started once more, through the same respawn an
            // auto_restart takes.
            let retry = match (&gone, &tail) {
                (Some((sources, file)), Some(tail)) => {
                    sources.process_exited(file, &name, code, tail, !auto && restartable)
                        == crate::sources::ExitOutcome::Retry
                }
                _ => false,
            };
            if auto {
                let delay = proc.backoff.delay();
                proc.backoff.record_failure();
                Some((delay, proc.generation))
            } else if retry {
                Some((crate::sources::START_RETRY_DELAY, proc.generation))
            } else {
                None
            }
        };
        if let Some((delay, generation)) = restart_plan {
            let ws = ws.clone();
            let registry = registry.clone();
            let app = app.clone();
            let name = name.clone();
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                respawn_proc(&registry, &app, &ws, &name, generation);
            });
        }
    })
}

/// One auto-restart respawn, on its own thread. `generation` is the value the
/// scheduling side captured; a user stop/start since then supersedes it. A
/// command of the workspace file respawns only while the file's content is
/// trusted: an edit waiting for its prompt starts nothing, a restart
/// included.
///
/// What the exited run left behind (a daemonized child keeps its port
/// otherwise) is stopped first, the way a restart stops a run
/// ([`crate::stop_plans::restart`]), with no lock held while that waits.
fn respawn_proc(
    registry: &Registry,
    app: &AppHandle,
    ws: &Arc<Mutex<WsInner>>,
    name: &str,
    generation: u32,
) {
    let Some((term_id, plan)) = respawn_target(ws, name, generation) else {
        return;
    };
    registry.close_gracefully(term_id, &plan, Arc::new(StopControl::new()));
    if respawn_target(ws, name, generation).map(|(id, _)| id) != Some(term_id) {
        return; // something since took the command over
    }
    let mut inner = match ws.lock() {
        Ok(inner) => inner,
        Err(_) => return,
    };
    let settings = inner.settings.snapshot();
    let file = inner.file_ctx();
    // Every respawn is a new run of the same record.
    let record = begin_command_run(&inner, name);
    let Some(proc) = inner.procs.get_mut(name) else {
        return;
    };
    if proc.generation != generation {
        return;
    }
    let _ = spawn_proc(
        registry,
        app,
        ws.clone(),
        name,
        &settings,
        proc,
        record,
        file.as_ref(),
    );
}

/// The terminal an auto-restart scheduled under `generation` would replace,
/// while that restart still stands.
fn respawn_target(ws: &Arc<Mutex<WsInner>>, name: &str, generation: u32) -> Option<(TermId, Plan)> {
    let inner = ws.lock().ok()?;
    if inner.shutting_down {
        return None;
    }
    let trusted = inner.file_trusted();
    let proc = inner.procs.get(name)?;
    if proc.generation != generation {
        return None; // superseded by a user action
    }
    if proc.lifecycle.status() == ProcessStatus::Stopped {
        return None; // stopped-by-user never restarts
    }
    if proc.stopping {
        return None; // a stop under way is not undone by a restart
    }
    if proc.from_file && wsfile::start_refusal(name, trusted, proc.problem.as_deref()).is_some() {
        return None;
    }
    // Never started: nothing to respawn.
    let plan = crate::stop_plans::restart(&inner.settings.snapshot(), proc.def.stop_grace);
    proc.term_id.map(|id| (id, plan))
}

/// One ticker: commands alive ≥500ms with no output graduate starting →
/// running (the registry's first-frame transition doesn't cover silent
/// daemons). Mirrors projects.rs.
fn spawn_ticker(ws: Arc<Mutex<WsInner>>) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(200));
        let now = now_ms();
        let mut inner = match ws.lock() {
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
        for (name, proc) in inner.procs.iter_mut() {
            if proc.lifecycle.status() == ProcessStatus::Starting
                && !proc.stopping
                && proc.spawned_at.elapsed() >= Duration::from_millis(RUNNING_AFTER_MS)
            {
                let status = proc.lifecycle.tick(now);
                if matches!(status, ProcessStatus::Running) {
                    emit_status(Some(&app), name, status, proc.exit_code, proc.term_id);
                }
            }
        }
    });
}

/// The process's terminal WHEN IT COUNTS AS LIVE — the idempotency
/// rule ("start on live = no-op with the live id"), shared with the start
/// path.
fn live_term(proc: &WsProc) -> Option<TermId> {
    match proc.lifecycle.status() {
        ProcessStatus::Starting | ProcessStatus::Running => proc.term_id,
        _ => None,
    }
}

/// Rebuild the app-only commands from the store after a mutation, mirroring
/// the project reload: ADDED → fresh; CHANGED spawn inputs of a LIVE command
/// → restarted IN PLACE under the new definition (native-store rule: no
/// trust gate, so no hold-back; a bad new working_dir leaves it running on
/// the old def with its true status); REMOVED → stopped and dropped. The
/// workspace file's commands are left as they are, after the app's own.
fn rebuild(inner: &mut WsInner, registry: &Registry, app: &AppHandle, ws: Arc<Mutex<WsInner>>) {
    let defs = inner
        .store
        .clone()
        .map(|s| s.commands())
        .unwrap_or_default();
    let settings = inner.settings.snapshot();
    let mut file_procs: IndexMap<String, WsProc> = IndexMap::new();
    let mut app_procs: IndexMap<String, WsProc> = IndexMap::new();
    for (name, p) in inner.procs.drain(..) {
        if p.from_file {
            file_procs.insert(name, p);
        } else {
            app_procs.insert(name, p);
        }
    }
    let mut next: IndexMap<String, WsProc> = IndexMap::new();
    for (name, def) in defs {
        // A command the file gained is a record too.
        if let Some(store) = inner.store.as_ref() {
            if let Err(e) = store.ensure_command_record_id(&name) {
                log::warn!("workspace `{name}`: record id not assigned: {e}");
            }
        }
        match app_procs.shift_remove(&name) {
            Some(mut p) => {
                let was_live = p.term_id.is_some()
                    && matches!(
                        p.lifecycle.status(),
                        ProcessStatus::Starting | ProcessStatus::Running
                    );
                let changed = !p.def.runtime_eq(&def);
                p.def = def;
                if was_live && changed {
                    // Execute the new definition IN PLACE (native-store rule:
                    // no trust gate here, so no hold-back). Validate BEFORE
                    // touching the running process: a bad new working_dir must
                    // leave the old command running with its true status
                    // (the review).
                    if build_workspace_spec(&p.def, &settings).is_ok() && p.channel.is_some() {
                        p.lifecycle.on(ProcessEvent::Stop, now_ms());
                        p.generation += 1;
                        let record = begin_command_run(inner, &name);
                        let _ = spawn_proc(
                            registry,
                            app,
                            ws.clone(),
                            &name,
                            &settings,
                            &mut p,
                            record,
                            None,
                        );
                    } else {
                        log::warn!(
                            "workspace `{name}` keeps running on its old definition — the new one does not spawn"
                        );
                    }
                }
                next.insert(name, p);
            }
            None => {
                next.insert(name, fresh(def));
            }
        }
    }
    // Anything left of the app's own is no longer in the store → stop + drop.
    for (name, mut p) in app_procs.drain(..) {
        if p.term_id.is_some() {
            let status = p.lifecycle.on(ProcessEvent::Stop, now_ms());
            p.generation += 1;
            if let Some(id) = p.term_id.take() {
                registry.close(id);
            }
            emit_status(Some(app), &name, status, p.exit_code, None);
        }
    }
    next.extend(file_procs);
    inner.procs = next;
}

// ---- the workspace file ------------------------------------------------------

/// Load `file` as the linked workspace file and watch it. Callers hold the
/// lock and have unlinked any earlier file.
fn link_locked(inner: &mut WsInner, ws: &Arc<Mutex<WsInner>>, file: LinkedFile) {
    inner.link_generation += 1;
    inner.file_error = None;
    let watcher = watch_file(ws, &file, inner.link_generation);
    inner.file = Some(FileLink {
        target: file.trust_target(),
        content: wsfile::read(&file),
        file,
        clashes: Vec::new(),
        _watcher: watcher,
        content_watchers: Default::default(),
    });
    rewatch_content(inner, ws);
    sync_file_procs(inner, None);
    if inner.file_trusted() {
        pin_stack_runners(inner);
    }
    if let Some(link) = &inner.file {
        if let Err(e) = &link.content {
            log::warn!("[workspace] {}: {e}", link.file.path.display());
        }
    }
    emit_file_changed(inner);
}

/// Point the linked file's content watchers at the files its loaded
/// content covers by content; each change reloads the file.
fn rewatch_content(inner: &mut WsInner, ws: &Arc<Mutex<WsInner>>) {
    let generation = inner.link_generation;
    let Some(link) = inner.file.as_mut() else {
        return;
    };
    let paths = match &link.content {
        Ok(c) => {
            let mut paths =
                crate::projects::covered_paths(&link.file.folder, &c.scripts, &c.stacks);
            // The scan config is trusted by its bytes too: an edit reloads
            // the file and asks again.
            paths.extend(c.scan.as_ref().and_then(|s| s.path.clone().ok()));
            paths
        }
        Err(_) => Vec::new(),
    };
    let prev = std::mem::take(&mut link.content_watchers);
    link.content_watchers = crate::projects::watch_covered(prev, &paths, |rx| {
        let ws = ws.clone();
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                let Ok(mut inner) = ws.lock() else {
                    return;
                };
                if inner.link_generation != generation || inner.shutting_down {
                    return;
                }
                let registry = inner.registry.clone();
                let app = inner.app.clone();
                reload_file_locked(&mut inner, registry.as_ref(), app.as_ref(), &ws);
            }
        });
    });
}

/// Watch the linked file's folder for changes of the file itself and of
/// the files its stacks are read from (`chappa.stack.yml`, and the
/// `chappa.yml` whose commands a component may name), not recursively:
/// each burst reloads it like a project reload, so an edit of the stack
/// file alone asks for trust again.
fn watch_file(
    ws: &Arc<Mutex<WsInner>>,
    file: &LinkedFile,
    generation: u64,
) -> Option<RestartWatcher> {
    let name = file.file_name();
    let names = [
        name.as_str(),
        project_model::workspace_file::STACK_FILE_NAME,
        project_model::yml::CHAPPA_YML_NAME,
    ];
    let (watcher, rx) = match RestartWatcher::start_for_files(file.folder.clone(), &names) {
        Ok(pair) => pair,
        Err(e) => {
            log::warn!(
                "[workspace] not watching {}: {e}; changes load at the next launch",
                file.path.display()
            );
            return None;
        }
    };
    let ws = ws.clone();
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            let Ok(mut inner) = ws.lock() else {
                return;
            };
            if inner.link_generation != generation || inner.shutting_down {
                return;
            }
            let registry = inner.registry.clone();
            let app = inner.app.clone();
            reload_file_locked(&mut inner, registry.as_ref(), app.as_ref(), &ws);
        }
    });
    Some(watcher)
}

/// The file changed on disk (or the app wrote it): read it again and
/// follow it. While the new content is not trusted nothing new starts and
/// running commands keep running on what they were started with; the window
/// asks for trust. When it is trusted (an in-app save of trusted content,
/// or a change the person already trusted), the commands whose definition
/// changed restart.
fn reload_file_locked(
    inner: &mut WsInner,
    registry: Option<&Registry>,
    app: Option<&AppHandle>,
    ws: &Arc<Mutex<WsInner>>,
) {
    let Some(link) = inner.file.as_mut() else {
        return;
    };
    link.content = wsfile::read(&link.file);
    if link.content.is_err() {
        // A file that does not load (half saved, broken by hand) changes
        // nothing that runs; the status shows why.
        emit_file_changed(inner);
        return;
    }
    rewatch_content(inner, ws);
    sync_file_procs(inner, registry);
    if inner.file_trusted() {
        pin_stack_runners(inner);
        if let (Some(registry), Some(app)) = (registry, app) {
            restart_changed(inner, registry, app, ws);
        }
    }
    emit_file_changed(inner);
}

/// Bring the file commands in the runtime in line with what the file says
/// (its loaded content): added commands appear (never started here),
/// changed ones take the new definition as their row (a live one keeps
/// running on the one it was started with), removed ones stop and their
/// sources disconnect. A command named like an app-only command is not
/// taken in (listed as a clash).
fn sync_file_procs(inner: &mut WsInner, registry: Option<&Registry>) {
    let Some(link) = inner.file.as_mut() else {
        return;
    };
    let defs = match &link.content {
        Ok(c) => c.yml.processes.clone(),
        Err(_) => IndexMap::new(),
    };
    let folder = link.file.folder.clone();
    let path = link.file.path.clone();
    let target = link.target.clone();
    let mut app_procs: IndexMap<String, WsProc> = IndexMap::new();
    let mut old: IndexMap<String, WsProc> = IndexMap::new();
    for (name, p) in inner.procs.drain(..) {
        if p.from_file {
            old.insert(name, p);
        } else {
            app_procs.insert(name, p);
        }
    }
    let mut clashes = Vec::new();
    let mut file_procs: IndexMap<String, WsProc> = IndexMap::new();
    for (name, def) in defs {
        if app_procs.contains_key(&name) {
            clashes.push(name);
            continue;
        }
        let problem = project_model::workspace_file::validate_def(&folder, &def).err();
        if let Some(store) = &inner.store {
            if let Err(e) = store.ensure_file_record_id(&target, &name) {
                log::warn!("workspace file `{name}`: record id not assigned: {e}");
            }
        }
        match old.shift_remove(&name) {
            Some(mut p) => {
                if p.def.is_source() && !def.is_source() {
                    inner.sources.undeclare_launched(&path, &name);
                }
                p.def = def;
                p.problem = problem;
                file_procs.insert(name, p);
            }
            None => {
                file_procs.insert(name, fresh_file(def, problem));
            }
        }
    }
    // What the file no longer defines stops (stopping never runs anything).
    for (name, mut p) in old {
        p.generation += 1;
        p.lifecycle.on(ProcessEvent::Stop, now_ms());
        if let Some(id) = p.term_id.take() {
            if let Some(r) = registry {
                r.close(id);
            }
        }
        if p.def.is_source() {
            inner.sources.undeclare_launched(&path, &name);
        }
        emit_status(
            inner.app.as_ref(),
            &name,
            ProcessStatus::Stopped,
            p.exit_code,
            None,
        );
    }
    if let Some(link) = inner.file.as_mut() {
        link.clashes = clashes;
    }
    app_procs.extend(file_procs);
    inner.procs = app_procs;
}

/// The stack runners of trusted content run under the definition hash the
/// person trusted, with the scan config pinned at the hash trusted with it.
fn pin_stack_runners(inner: &mut WsInner) {
    let Some(Ok(content)) = inner.file.as_ref().map(|l| &l.content) else {
        return;
    };
    let pins: Vec<(String, Option<String>)> = content
        .stacks
        .iter()
        .map(|s| (s.name.clone(), s.runnable_hash()))
        .collect();
    let scan = content.scan_pin(true);
    for (name, hash) in pins {
        if let Some(p) = inner.procs.get_mut(&name).filter(|p| p.from_file) {
            p.trusted_definition = hash;
            p.scan_config = scan.clone();
        }
    }
}

/// Restart, in place, every live file command whose definition (or stack
/// pin) changed since it was started. Callers checked the content is
/// trusted.
fn restart_changed(
    inner: &mut WsInner,
    registry: &Registry,
    app: &AppHandle,
    ws: &Arc<Mutex<WsInner>>,
) {
    let settings = inner.settings.snapshot();
    let file = inner.file_ctx();
    let names: Vec<String> = inner
        .procs
        .iter()
        .filter(|(_, p)| {
            p.from_file
                && p.problem.is_none()
                && live_term(p).is_some()
                && p.channel.is_some()
                && p.spawned_def
                    .as_ref()
                    .is_some_and(|s| !s.runtime_eq(&effective_def(p, &settings)))
        })
        .map(|(n, _)| n.clone())
        .collect();
    for name in names {
        let record = begin_command_run(inner, &name);
        let Some(p) = inner.procs.get_mut(&name) else {
            continue;
        };
        p.lifecycle.on(ProcessEvent::Stop, now_ms());
        p.generation += 1;
        if let Err(e) = spawn_proc(
            registry,
            app,
            ws.clone(),
            &name,
            &settings,
            p,
            record,
            file.as_ref(),
        ) {
            log::warn!("workspace file `{name}` did not restart on its new definition: {e}");
        }
    }
}

/// Stop the file's commands, disconnect its sources (they leave the
/// listing; their trust records stay, so linking the same file again under
/// the same manifest asks nothing new), remove the copy of its trusted text
/// (file content the app no longer needs once the file is not linked; a
/// later link shows the next prompt without a line diff) and drop the link.
fn unlink_locked(inner: &mut WsInner, registry: &Registry, app: Option<&AppHandle>) {
    inner.link_generation += 1;
    inner.file_error = None;
    let Some(link) = inner.file.take() else {
        return;
    };
    crate::trust_prompt::forget_text(
        &link.file.folder,
        crate::trust_prompt::WORKSPACE_TEXT_RECORD,
    );
    let names = inner.file_command_names();
    for name in names {
        if let Some(mut p) = inner.procs.shift_remove(&name) {
            p.generation += 1;
            let status = p.lifecycle.on(ProcessEvent::Stop, now_ms());
            if let Some(id) = p.term_id.take() {
                registry.close(id);
            }
            if p.def.is_source() {
                inner.sources.forget_launched(&link.file.path, &name);
            }
            emit_status(app, &name, status, p.exit_code, None);
        }
    }
    emit_file_changed(inner);
}

fn stop_locked(
    inner: &mut WsInner,
    registry: &Registry,
    app: Option<&AppHandle>,
    name: &str,
) -> Result<(), String> {
    let file_path = inner.file.as_ref().map(|l| l.file.path.clone());
    let sources = inner.sources.clone();
    let proc = inner
        .procs
        .get_mut(name)
        .ok_or_else(|| format!("no command named `{name}`"))?;
    let status = proc.lifecycle.on(ProcessEvent::Stop, now_ms());
    proc.generation += 1; // cancels any scheduled auto-restart
                          // Closed at once, whatever a clean stop was doing (its own end then
                          // finds the terminal gone and leaves the row as this left it).
    proc.stopping = false;
    if let Some(id) = proc.term_id.take() {
        registry.close(id);
    }
    if proc.from_file && proc.def.is_source() {
        if let Some(path) = file_path {
            sources.process_gone(&path, name, "was stopped");
        }
    }
    let exit_code = proc.exit_code;
    emit_status(app, name, status, exit_code, None);
    Ok(())
}

/// Trust the linked file's content as the window's prompt showed it
/// (`shown`). The content on disk must still be exactly that, and the
/// person's security key approves exactly that key and hash before
/// anything is recorded. Answers the file commands the window starts now:
/// the auto-start ones that never ran this session.
fn trust_locked(
    inner: &mut WsInner,
    registry: Option<&Registry>,
    app: Option<&AppHandle>,
    ws: &Arc<Mutex<WsInner>>,
    shown: &str,
) -> Result<Vec<String>, String> {
    let link = inner
        .file
        .as_ref()
        .ok_or_else(|| "no workspace file is linked".to_owned())?;
    let on_disk = wsfile::read(&link.file)?;
    let loaded = link.content.as_ref().ok().map(|c| c.trust_hash.clone());
    if on_disk.trust_hash != shown || loaded.as_deref() != Some(shown) {
        let registry = registry.cloned();
        let app = app.cloned();
        reload_file_locked(inner, registry.as_ref(), app.as_ref(), ws);
        return Err(
            "the workspace file changed after the prompt was shown; nothing was trusted".into(),
        );
    }
    if let Some(why) = wsfile::trust_refusal(&on_disk) {
        return Err(why);
    }
    let target = link.target.clone();
    let path = link.file.path.clone();
    let file = link.file.clone();
    crate::touch_gate::require(&crate::touch_gate::Action {
        kind: person_gate::grant::ActionKind::TrustProject,
        target: &target,
        content_hash: shown,
        description: &format!(
            "Trust what the workspace file {} runs (its commands and stacks)",
            path.display()
        ),
    })?;
    inner
        .store
        .as_ref()
        .ok_or_else(|| "workspace store not initialized".to_owned())?
        .mark_file_trusted(&target, shown)?;
    wsfile::keep_trusted(&file, &on_disk);
    let declared: Vec<String> = on_disk
        .yml
        .processes
        .iter()
        .filter(|(_, d)| d.is_source())
        .map(|(n, _)| n.clone())
        .collect();
    inner.sources.content_trusted(&path, &declared);
    if let Some(link) = inner.file.as_mut() {
        link.content = Ok(on_disk);
    }
    pin_stack_runners(inner);
    if let (Some(registry), Some(app)) = (registry, app) {
        restart_changed(inner, registry, app, ws);
    }
    let start = inner
        .procs
        .iter()
        .filter(|(_, p)| p.from_file && p.def.auto_start && p.problem.is_none() && !p.started_once)
        .map(|(n, _)| n.clone())
        .collect();
    emit_file_changed(inner);
    Ok(start)
}

/// An in-app save of one of the file's commands. The draft is the file as
/// it is on disk (see `LinkedFile::mutate`). Trust is not widened: when the
/// content on disk is not trusted (an external edit waiting for its
/// prompt), what is written is not trusted either; when it is, the draft is
/// pinned to exactly that content, so an edit landing in between is refused
/// rather than written and trusted as the app's own, and the new content is
/// recorded only when its stack definitions are still the ones trusted.
fn save_file_command(
    inner: &mut WsInner,
    original: Option<&str>,
    name: &str,
    def: ProcessDef,
) -> Result<(), String> {
    let link = inner
        .file
        .as_ref()
        .ok_or_else(|| "no workspace file is linked".to_owned())?;
    let file = link.file.clone();
    let target = link.target.clone();
    let store = inner
        .store
        .clone()
        .ok_or_else(|| "workspace store not initialized".to_owned())?;
    let now = wsfile::read(&file)?;
    let was_trusted = wsfile::is_trusted(&store, &target, &now.trust_hash, |_, _| true);
    let base = was_trusted.then(|| now.file_hash.clone());
    let (written_defs, written) = file.mutate(base.as_deref(), |defs| {
        let mut def = def;
        crate::projects::resolve_unchanged(&mut def, original.and_then(|old| defs.get(old)))?;
        match original {
            Some(old) => project_model::native::edit_process(defs, old, name, def),
            None => project_model::native::add_process(defs, name, def),
        }
    })?;
    if was_trusted {
        carry_trust(&store, &target, &file, &now, &written_defs, &written)?;
    }
    if let Some(old) = original.filter(|old| *old != name) {
        if let Err(e) = store.rename_file_record(&target, old, name) {
            log::warn!("workspace file `{old}` -> `{name}`: record not moved: {e}");
        }
        if let Some(idx) = inner.procs.get_index_of(old) {
            let (_, p) = inner
                .procs
                .shift_remove_index(idx)
                .expect("index just found");
            inner.procs.insert(name.to_owned(), p);
            let last = inner.procs.len() - 1;
            inner.procs.move_index(last, idx);
        }
    }
    Ok(())
}

/// The app's own write to trusted content is trusted too: what is recorded
/// is the hash of the bytes the app WROTE together with the stack
/// definitions as they were trusted, never a fresh read of the folder, and
/// only while the stack definitions the new commands name are still those
/// (otherwise the prompt asks). With the security-key gate on, the person's
/// grant decides as for any content.
fn carry_trust(
    store: &WorkspaceStore,
    target: &str,
    file: &LinkedFile,
    before: &Content,
    written_defs: &IndexMap<String, ProcessDef>,
    written: &str,
) -> Result<(), String> {
    let stacks_now = crate::stack_trust::stack_sources(&file.folder, written_defs);
    let same_stacks = stacks_now.len() == before.stacks.len()
        && stacks_now
            .iter()
            .zip(&before.stacks)
            .all(|(a, b)| a.name == b.name && a.hash() == b.hash());
    // A save that makes an auto-start command run a file the trust did not
    // cover (or covered with other bytes) is not carried: nobody reviewed
    // that file by typing its name.
    let same_scripts =
        crate::stack_trust::command_scripts(&file.folder, written_defs) == before.scripts;
    if same_stacks && same_scripts {
        let tail = wsfile::hash_tail(
            &before.stacks,
            before.scan.as_ref(),
            &before.scripts,
            before.beside.as_deref(),
        );
        let hash = tail.hash(written);
        store.mark_file_trusted(target, &hash)?;
        // What was kept follows the app's own edit, so the next prompt
        // names only changes made elsewhere.
        crate::trust_prompt::keep(
            &file.folder,
            crate::trust_prompt::WORKSPACE_RECORD,
            &crate::trust_prompt::content_of(written_defs, &before.stacks, &before.scripts),
        );
        // The text as it is on disk now: a later prompt uses it only if it
        // gives the hash just recorded (another write landing meanwhile
        // leaves no usable copy, never a wrong one).
        if let Ok(bytes) = std::fs::read(&file.path) {
            crate::trust_prompt::keep_text(
                &file.folder,
                crate::trust_prompt::WORKSPACE_TEXT_RECORD,
                &bytes,
                &tail,
            );
        }
    }
    Ok(())
}

/// Delete one of the file's commands through the file: written first, then
/// the runtime follows the file (the command stops, its source disconnects).
fn delete_file_command(
    inner: &mut WsInner,
    registry: &Registry,
    app: Option<&AppHandle>,
    ws: &Arc<Mutex<WsInner>>,
    name: &str,
) -> Result<(), String> {
    let link = inner
        .file
        .as_ref()
        .ok_or_else(|| "no workspace file is linked".to_owned())?;
    let file = link.file.clone();
    let target = link.target.clone();
    let store = inner
        .store
        .clone()
        .ok_or_else(|| "workspace store not initialized".to_owned())?;
    let now = wsfile::read(&file)?;
    let was_trusted = wsfile::is_trusted(&store, &target, &now.trust_hash, |_, _| true);
    let base = was_trusted.then(|| now.file_hash.clone());
    let (written_defs, written) = file.mutate(base.as_deref(), |defs| {
        project_model::native::remove_process(defs, name)
    })?;
    if was_trusted {
        carry_trust(&store, &target, &file, &now, &written_defs, &written)?;
    }
    reload_file_locked(inner, Some(registry), app, ws);
    Ok(())
}

fn status_dto(inner: &WsInner) -> WorkspaceFileStatusDto {
    let setting = inner.settings.snapshot().workspace_file;
    let Some(link) = &inner.file else {
        let problem = inner.file_error.as_ref().map(|e| {
            project_model::file_problem::describe(FileKind::Workspace, Path::new(setting.trim()), e)
        });
        return WorkspaceFileStatusDto {
            setting: (!setting.is_empty()).then_some(setting),
            path: None,
            name: None,
            error: inner.file_error.clone(),
            problem,
            trusted: false,
            trust_hash: None,
            prompt: None,
            clashes: Vec::new(),
            scan_config: None,
            rename_offer: false,
        };
    };
    let trusted = inner.file_trusted();
    let (name, error, trust_hash, prompt) = match &link.content {
        Ok(c) => (
            c.yml.name.clone(),
            None,
            Some(c.trust_hash.clone()),
            (!trusted).then(|| {
                let recorded = inner
                    .store
                    .as_ref()
                    .and_then(|s| s.file_trust(&link.target));
                wsfile::prompt(&link.file, c, recorded.as_deref())
            }),
        ),
        Err(e) => (None, Some(e.clone()), None, None),
    };
    let problem = error
        .as_ref()
        .map(|e| project_model::file_problem::describe(FileKind::Workspace, &link.file.path, e));
    WorkspaceFileStatusDto {
        setting: (!setting.is_empty()).then_some(setting),
        path: Some(link.file.path.display().to_string()),
        name,
        error,
        problem,
        trusted,
        trust_hash,
        prompt,
        clashes: link.clashes.clone(),
        scan_config: scan_config_dto(inner),
        rename_offer: link.file.has_project_name(),
    }
}

/// The linked file's gitleaks config as the status shows it.
fn scan_config_dto(inner: &WsInner) -> Option<WorkspaceScanConfigDto> {
    let link = inner.file.as_ref()?;
    let scan = link.content.as_ref().ok()?.scan.as_ref()?;
    let (state, reason) = match (scan.problem(), inner.file_trusted()) {
        (Some(p), _) => ("not-used", Some(p)),
        (None, true) => ("used", None),
        (None, false) => ("not-trusted", None),
    };
    Some(WorkspaceScanConfigDto {
        rel: scan.rel.clone(),
        path: scan.path.as_ref().ok().map(|p| p.display().to_string()),
        state,
        reason,
    })
}

fn dtos(inner: &WsInner) -> Vec<WorkspaceCommandDto> {
    // One file read for the whole listing: the record state rides the
    // stored overrides, not the runtime.
    let overrides = inner
        .store
        .as_ref()
        .map(|s| s.load().process_overrides)
        .unwrap_or_default();
    let file_overrides = match (&inner.store, &inner.file) {
        (Some(s), Some(link)) => s.file_overrides(&link.target),
        _ => Default::default(),
    };
    let trusted = inner.file_trusted();
    inner
        .procs
        .iter()
        .map(|(name, p)| {
            let record = if p.from_file {
                file_overrides.get(name)
            } else {
                overrides.get(name)
            };
            WorkspaceCommandDto::from_proc(name, p, record, trusted)
        })
        .collect()
}

// ---- frontend commands -------------------------------------------------------

/// The COMMANDS rows: stored definition + runtime status.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCommandDto {
    pub name: String,
    /// Secrets masked, as on project rows.
    pub command: String,
    /// The masked fields; the editor sends `UNCHANGED` for the ones it keeps.
    pub masked: Vec<String>,
    pub status: &'static str,
    pub auto_start: bool,
    pub auto_restart: bool,
    pub restart_when_changed: Vec<String>,
    pub term_id: Option<u32>,
    pub exit_code: Option<i32>,
    pub working_dir: Option<String>,
    pub env: IndexMap<String, String>,
    /// The command's durable record and the head of its run ledger (the
    /// project rows carry the same pair).
    pub record_id: Option<String>,
    pub last_run: Option<RunHead>,
    /// `app` (workspace.json, edited in the app) or `file` (the workspace
    /// file).
    pub group: &'static str,
    /// A source (feeds views).
    pub source: bool,
    /// May start now: always for an app-only command; for a file command,
    /// only while the file's content is trusted and the command has no
    /// problem.
    pub runnable: bool,
    /// Why a file command cannot run.
    pub problem: Option<String>,
    /// The command's `notify:` as written (`null` = the app's setting).
    pub notify: Option<project_model::yml::ActivityNotice>,
}

impl WorkspaceCommandDto {
    fn from_proc(
        name: &str,
        p: &WsProc,
        record: Option<&project_model::projects::ProcessOverride>,
        file_trusted: bool,
    ) -> Self {
        Self {
            name: name.to_owned(),
            command: crate::projects::shown_command(&p.def.command),
            masked: crate::projects::masked_fields(&p.def),
            status: p.lifecycle.status().as_str(),
            auto_start: p.def.auto_start,
            auto_restart: p.def.auto_restart,
            restart_when_changed: p.def.restart_when_changed.clone(),
            term_id: p.term_id,
            exit_code: p.exit_code,
            working_dir: p.def.working_dir.as_ref().map(|d| d.display().to_string()),
            env: p
                .def
                .env
                .iter()
                .map(|(k, v)| (k.clone(), stack_core::credentials::mask_env(k, v)))
                .collect(),
            record_id: record.and_then(|r| r.record_id.clone()),
            last_run: record.and_then(|r| r.last_run.as_ref().map(Run::head)),
            group: if p.from_file { "file" } else { "app" },
            source: p.def.is_source(),
            runnable: !p.from_file
                || wsfile::start_refusal(name, file_trusted, p.problem.as_deref()).is_none(),
            problem: p.problem.clone(),
            notify: p.def.notify,
        }
    }
}

/// The workspace file as Settings ▸ Workspace shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileStatusDto {
    /// What the setting holds (empty = none).
    pub setting: Option<String>,
    /// The canonical path of the linked file.
    pub path: Option<String>,
    /// The file's `name:`.
    pub name: Option<String>,
    /// Why the file is not loaded (not found, does not parse, a key it may
    /// not hold, …).
    pub error: Option<String>,
    /// The same, described: the key at fault and its line when known, how
    /// to fix it, and the content hash of the bytes that failed.
    pub problem: Option<FileProblem>,
    pub trusted: bool,
    /// The hash a trust answer must name.
    pub trust_hash: Option<String>,
    /// While not trusted: every command and what its stack runs, exactly as
    /// the trust covers it.
    pub prompt: Option<crate::trust_prompt::TrustPrompt>,
    /// File commands not run because an app-only command has their name.
    pub clashes: Vec<String>,
    /// The gitleaks config the file names, and whether its stack runner
    /// uses it.
    pub scan_config: Option<WorkspaceScanConfigDto>,
    /// The file is still named `chappa.yml`: Settings offers to move it to
    /// its own name ([`rename_workspace_file`]).
    pub rename_offer: bool,
}

/// The gitleaks config a workspace file names (`secretScan.config`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceScanConfigDto {
    /// As written in the file.
    pub rel: String,
    /// Where it is, when the path is allowed.
    pub path: Option<String>,
    /// `used` (trusted with the file: the file's stack runner scans with
    /// it), `not-trusted` (the file's content is not trusted) or `not-used`
    /// (it breaks a rule, cannot be read, or its path is refused).
    pub state: &'static str,
    /// Why it is not used.
    pub reason: Option<String>,
}

/// What a trust answer starts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceTrustDto {
    /// The auto-start commands the window starts now.
    pub start: Vec<String>,
    pub rows: Vec<WorkspaceCommandDto>,
}

/// `List the COMMANDS rows` (name → runtime status, stored order).
#[tauri::command]
pub fn list_workspace_commands(
    workspace: State<'_, Workspace>,
) -> Result<Vec<WorkspaceCommandDto>, String> {
    let inner = workspace.lock()?;
    Ok(dtos(&inner))
}

/// `+ Add command` (`original_name = None`) / `Edit command…`
/// (`Some`). An app-only command validates (working_dir absolute/empty,
/// else refused), writes workspace.json atomically, then rebuilds the
/// runtimes. A command of the workspace file is written back to the file,
/// drafted from the file on disk. Returns the rows.
#[tauri::command]
pub fn save_workspace_command(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
    original_name: Option<String>,
    def: ProcessDefDto,
) -> Result<Vec<WorkspaceCommandDto>, String> {
    crate::sources::main_window_only(&window)?;
    let editing_file = {
        let inner = workspace.lock()?;
        original_name
            .as_deref()
            .and_then(|old| inner.procs.get(old))
            .is_some_and(|p| p.from_file)
    };
    if let (true, Some(old)) = (editing_file, original_name.as_deref()) {
        workspace.save_file_definition(old, def)?;
        return workspace.rows();
    }
    let (name, mut ws_def) = def.into_def();
    let mut inner = workspace.lock()?;
    // One name, one command: an app-only command may not take a name the
    // workspace file uses (every row, record and control call is by name).
    if inner.procs.get(&name).is_some_and(|p| p.from_file) {
        return Err(format!(
            "the workspace file has a command named `{name}`; pick another name"
        ));
    }
    let store = inner
        .store
        .clone()
        .ok_or_else(|| "workspace store not initialized".to_owned())?;
    // A masked value the editor kept comes back as a marker: the stored
    // original goes back in before anything is written.
    let existing = original_name
        .as_deref()
        .and_then(|old| inner.procs.get(old).map(|p| p.def.clone()));
    crate::projects::resolve_unchanged(&mut ws_def, existing.as_ref())?;
    store.save_command(original_name.as_deref(), &name, ws_def)?;
    rebuild(&mut inner, &registry, &app, workspace.arc());
    Ok(dtos(&inner))
}

/// `Delete command "<name>"`. The file is written FIRST (a refused delete must
/// not have killed anything), then the running process, if any, is stopped.
#[tauri::command]
pub fn delete_workspace_command(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
    name: String,
) -> Result<Vec<WorkspaceCommandDto>, String> {
    crate::sources::main_window_only(&window)?;
    workspace.delete_command(&app, &registry, &name)
}

/// Start one command. Live → idempotent no-op with its id. `frames` is the
/// per-terminal channel the registry needs. A start of a command that is
/// still stopping waits for the stop to finish, off the main thread.
#[tauri::command]
pub async fn start_workspace_command(
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
    name: String,
    frames: Channel<InvokeResponseBody>,
) -> Result<u32, String> {
    let (registry, workspace) = (registry.inner().clone(), workspace.inner().clone());
    tauri::async_runtime::spawn_blocking(move || {
        start_ws(&app, &registry, &workspace, name, frames)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn start_ws(
    app: &AppHandle,
    registry: &Registry,
    workspace: &Workspace,
    name: String,
    frames: Channel<InvokeResponseBody>,
) -> Result<u32, String> {
    // A stop of this command finishes first: the new run must find the old
    // one's ports and files released.
    workspace.wait_stopped(&name);
    let mut inner = workspace.lock()?;
    let live = inner.procs.get(&name).and_then(live_term);
    if let Some(id) = live {
        return Ok(id); // already live: idempotent
    }
    let settings = inner.settings.snapshot();
    let trusted = inner.file_trusted();
    let file = inner.file_ctx();
    let proc = inner
        .procs
        .get(&name)
        .ok_or_else(|| format!("no command named `{name}`"))?;
    // Nothing of the workspace file starts while its content is not the
    // trusted content, whoever asks (a row click, the launch, a record).
    if proc.from_file {
        if let Some(why) = wsfile::start_refusal(&name, trusted, proc.problem.as_deref()) {
            return Err(why);
        }
    }
    // The run begins only for a spec that can spawn (a failed attempt leaves
    // the record's previous run as it was), before `proc` is borrowed.
    let spec = spec_for(proc, file.as_ref().map(|f| &f.file), &settings);
    let record = if spec.is_ok() {
        begin_command_run(&inner, &name)
    } else {
        None
    };
    let proc = inner
        .procs
        .get_mut(&name)
        .ok_or_else(|| format!("no command named `{name}`"))?;
    proc.channel = Some(frames);
    if let Some(id) = proc.term_id.take() {
        registry.close(id);
    }
    match spec {
        Ok(_) => {
            proc.term_id = None; // force a fresh id on this start
            match spawn_proc(
                registry,
                app,
                workspace.arc(),
                &name,
                &settings,
                proc,
                record,
                file.as_ref(),
            ) {
                Ok(id) => {
                    proc.backoff.reset();
                    Ok(id)
                }
                Err(e) => {
                    proc.lifecycle.on(ProcessEvent::SpawnFailed, now_ms());
                    emit_status(Some(app), &name, ProcessStatus::Failed, None, proc.term_id);
                    Err(e)
                }
            }
        }
        Err(e) => {
            proc.generation += 1;
            proc.lifecycle.on(ProcessEvent::SpawnFailed, now_ms());
            emit_status(Some(app), &name, ProcessStatus::Failed, None, proc.term_id);
            Err(e)
        }
    }
}

/// Stop one command. Idempotent: stopping a non-running one is a no-op
/// success (measured, 0.7.1); a stopped command never auto-restarts.
/// Answers at once: `stopping: true` while a live command gets its grace
/// period. `force` is Force stop.
#[tauri::command]
pub fn stop_workspace_command(
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
    name: String,
    force: Option<bool>,
) -> Result<crate::projects::StopAnswer, String> {
    let stopping = workspace.stop(&registry, Some(&app), &name, force.unwrap_or(false))?;
    Ok(crate::projects::StopAnswer { stopping })
}

/// Restart one command: stop if live, then start (a stopped one just starts —
/// matches the visible actions). The start waits for the stop to finish.
/// Needs a frames Channel because a never-started one has none yet.
#[tauri::command]
pub async fn restart_workspace_command(
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
    name: String,
    frames: Channel<InvokeResponseBody>,
) -> Result<u32, String> {
    let (registry, workspace) = (registry.inner().clone(), workspace.inner().clone());
    tauri::async_runtime::spawn_blocking(move || {
        workspace.stop(&registry, Some(&app), &name, false)?;
        start_ws(&app, &registry, &workspace, name, frames)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Settings ▸ Workspace: the linked file's status.
#[tauri::command]
pub fn workspace_file_status(
    window: tauri::Window,
    workspace: State<'_, Workspace>,
) -> Result<WorkspaceFileStatusDto, String> {
    crate::sources::main_window_only(&window)?;
    workspace.file_status()
}

/// Settings ▸ Workspace: choose or change the workspace file. A project's
/// own `chappa.yml` is refused (its commands are the project's, and would
/// run twice).
#[tauri::command]
pub fn link_workspace_file(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
    projects: State<'_, crate::projects::Projects>,
    path: String,
) -> Result<WorkspaceFileStatusDto, String> {
    crate::sources::main_window_only(&window)?;
    let file = LinkedFile::locate(Path::new(path.trim()))?;
    let project_files: Vec<std::path::PathBuf> = projects
        .store_access(|s| {
            s.list()
                .iter()
                .filter_map(|p| {
                    LinkedFile::locate(&p.path.join(project_model::yml::CHAPPA_YML_NAME))
                        .ok()
                        .map(|f| f.path)
                })
                .collect()
        })
        .unwrap_or_default();
    if project_files.contains(&file.path) {
        return Err(format!(
            "{} is a project's own {}; its commands run with that project",
            file.path.display(),
            project_model::yml::CHAPPA_YML_NAME
        ));
    }
    workspace.link(&registry, Some(&app), &file.path)
}

/// Settings ▸ Workspace (or the add-project clash): move the linked file,
/// still named `chappa.yml`, to `chappa.workspace.yml` with its stacks in
/// `chappa.stack.yml`, freeing `chappa.yml` for a project. A person action
/// from the main window only; the new content asks for trust.
#[tauri::command]
pub fn rename_workspace_file(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
) -> Result<WorkspaceFileStatusDto, String> {
    crate::sources::main_window_only(&window)?;
    workspace.rename_to_own_name(&registry, Some(&app))
}

/// Settings ▸ Workspace: the native file picker for the workspace file
/// (`.yml` / `.yaml`). Async and on the blocking pool for the reason
/// `pick_directory` is; one picker at a time.
#[tauri::command]
pub async fn pick_workspace_file(window: tauri::Window) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let slot = crate::projects::PICKER_GATE.claim()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _slot = slot;
        window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Choose the workspace file")
            .add_filter("Workspace file", &["yml", "yaml"])
            .blocking_pick_file()
            .and_then(|picked| picked.into_path().ok())
            .map(|p| p.display().to_string())
    })
    .await
    .ok()
    .flatten()
}

/// Settings ▸ Workspace: unlink the workspace file (after the window's
/// confirm): its commands stop and its sources disconnect.
#[tauri::command]
pub fn unlink_workspace_file(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    workspace.unlink(&registry, Some(&app))
}

/// The trust answer for the workspace file: `hash` is the one its prompt
/// showed. Gated by the person's security key.
#[tauri::command]
pub fn trust_workspace_file(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    workspace: State<'_, Workspace>,
    hash: String,
) -> Result<WorkspaceTrustDto, String> {
    crate::sources::main_window_only(&window)?;
    let mut inner = workspace.lock()?;
    let start = trust_locked(
        &mut inner,
        Some(&registry),
        Some(&app),
        &workspace.arc(),
        &hash,
    )?;
    Ok(WorkspaceTrustDto {
        start,
        rows: dtos(&inner),
    })
}

/// The project settings line: which stacks project `id` uses (its own, or
/// the workspace file's).
#[tauri::command]
pub fn project_stack_choice(
    projects: State<'_, crate::projects::Projects>,
    workspace: State<'_, Workspace>,
    id: u32,
) -> Result<wsfile::StackChoice, String> {
    let root = projects
        .store_access(|s| s.get(id).map(|p| p.path.clone()))?
        .ok_or_else(|| format!("no such project: {id}"))?;
    Ok(wsfile::stack_choice(
        &root,
        workspace.linked_file().as_deref(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use project_model::settings::ShellProfile;

    fn settings_with(exec: &str) -> Settings {
        Settings {
            default_exec_profile: exec.to_owned(),
            shell_profiles: vec![ShellProfile {
                name: exec.to_owned(),
                command: "sh".to_owned(),
                enabled: true,
            }],
            ..Settings::default()
        }
    }

    /// The workspace working-dir rule at SPAWN time (independent of the store
    /// validation): absolute → cwd set; None (empty = home) → cwd None, like a
    /// plain shell; RELATIVE → refused (re-validated, so a hand-edited file
    /// can't slip one through).
    #[test]
    fn spawn_spec_abs_or_home_and_refuses_relative() {
        let s = settings_with("sh");
        // Platform-correct absolute fixture: "/opt/ws" is NOT absolute on
        // Windows (no drive), and the validation rightly refuses it there —
        // the Linux run masked this (fixed 2026-08-31).
        #[cfg(windows)]
        let abs_dir = "C:\\ws";
        #[cfg(not(windows))]
        let abs_dir = "/opt/ws";
        let abs = ProcessDef {
            command: "echo hi".into(),
            working_dir: Some(abs_dir.into()),
            ..Default::default()
        };
        let spec = build_workspace_spec(&abs, &s).unwrap();
        assert_eq!(spec.cwd.as_deref(), Some(std::path::Path::new(abs_dir)));

        let home = ProcessDef {
            command: "echo hi".into(),
            working_dir: None,
            ..Default::default()
        };
        let spec = build_workspace_spec(&home, &s).unwrap();
        assert_eq!(
            spec.cwd, None,
            "empty working_dir = home, like a plain shell"
        );

        let rel = ProcessDef {
            command: "echo hi".into(),
            working_dir: Some("relative/dir".into()),
            ..Default::default()
        };
        assert!(build_workspace_spec(&rel, &s).is_err());
    }

    /// A workspace-file command spawns in the file's folder (or a folder
    /// inside it) and never anywhere else, however the file was edited.
    #[test]
    fn a_workspace_file_command_spawns_only_inside_the_files_folder() {
        let s = settings_with("sh");
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("ws");
        std::fs::create_dir_all(folder.join("tools")).unwrap();
        std::fs::write(folder.join("team.yml"), "processes: {}\n").unwrap();
        let file = LinkedFile::locate(&folder.join("team.yml")).unwrap();
        let def = |dir: Option<&str>| ProcessDef {
            command: "echo hi".into(),
            working_dir: dir.map(Into::into),
            ..Default::default()
        };
        let spec = build_file_spec(&file, &def(None), &s).unwrap();
        assert_eq!(spec.cwd.as_deref(), Some(file.folder.as_path()));
        let spec = build_file_spec(&file, &def(Some("tools")), &s).unwrap();
        assert_eq!(spec.cwd, Some(file.folder.join("tools")));
        assert!(build_file_spec(&file, &def(Some("../elsewhere")), &s).is_err());
        let abs = tmp.path().display().to_string();
        assert!(build_file_spec(&file, &def(Some(&abs)), &s).is_err());
    }

    /// An in-app save of trusted content stays trusted only while the
    /// files its auto-start commands run are the ones trusted: a save that
    /// makes a command run another file asks again.
    #[test]
    fn an_in_app_save_that_names_another_launch_script_is_not_trusted() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("ws");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.mjs"), "console.log('a')\n").unwrap();
        std::fs::write(folder.join("b.mjs"), "console.log('b')\n").unwrap();
        let text = "processes:\n  svc:\n    command: node a.mjs\n";
        std::fs::write(folder.join("team.yml"), text).unwrap();
        let file = LinkedFile::locate(&folder.join("team.yml")).unwrap();
        let store = WorkspaceStore::new(tmp.path().join("workspace.json"));
        let target = file.trust_target();
        let before = wsfile::read(&file).unwrap();
        let defs = |cmd: &str| {
            let mut m = IndexMap::new();
            m.insert(
                "svc".to_owned(),
                ProcessDef {
                    command: cmd.into(),
                    ..Default::default()
                },
            );
            m
        };
        // The same script: carried.
        carry_trust(&store, &target, &file, &before, &defs("node a.mjs"), "w1").unwrap();
        assert!(store.file_trust(&target).is_some());
        // Another script: nothing recorded.
        let store = WorkspaceStore::new(tmp.path().join("other.json"));
        carry_trust(&store, &target, &file, &before, &defs("node b.mjs"), "w2").unwrap();
        assert_eq!(store.file_trust(&target), None);
    }
}
