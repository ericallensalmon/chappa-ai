//! Agent instruction files that installs put inside a worktree's
//! dependency folders, moved out before an agent reads them
//! ([`stack_core::dependency_instructions`] finds and moves them).
//!
//! When the app sweeps a worktree:
//!
//! - **automation runs** (on the host or contained): before each agent
//!   step's launch, after each script step, and after each agent step's
//!   report (an agent may have run an install). A launch whose worktree
//!   could not be swept clean does not start; the visit fails with the
//!   reason ([`crate::automation_engine`]);
//! - **contained agents**: once before the container starts (a launch that
//!   cannot be swept clean is refused), then every [`WATCH_EVERY`] while
//!   the row runs ([`watch`]). The worktree is the one folder of the
//!   person's the container writes, so the app sees every file the agent's
//!   installs make there. A watcher that polls rather than a file system
//!   notification: the worktree of a container in podman's machine VM is
//!   shared into the VM, and changes made from inside do not reliably
//!   raise host notifications there; a poll sees them all the same. An
//!   agent can read a file in the seconds before the next poll (a poll
//!   walks the whole worktree, so it is not made more often); the
//!   launch-time and step-time sweeps make sure no step starts with one.
//!
//! Only the worktree is swept, never the person's global caches (the
//! sweep follows no link out of the worktree and writes nowhere but the
//! quarantine). The files go to the app's own data folder, one folder per
//! run (`quarantine/<run id>`, or `quarantine/agent-<row>` for a contained
//! agent no automation started), which launched agents are told to refuse.
//!
//! Each file is written to the automation audit (its path, package, size,
//! SHA-256 and where it went), under its run when an automation run swept
//! it, and the run page lists them ([`quarantined_of`]).
//!
//! Keeping them is a per-project setting ([`set_keep`]): off by default;
//! turning it on needs the person's security key for exactly that project,
//! and a stored "on" without that signed grant counts as off. With it on
//! the files are left in place and still listed (as kept).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use person_gate::grant::ActionKind;
use rusqlite::{params, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stack_core::dependency_instructions::{self as deps, Sweep};
use stack_core::gate_store::{GateProject, Scope};

use crate::automation_runs::{self as store, Audit};
use crate::coordination::{now_ms, Coordination};

/// The folder under the app's data folder the files go to.
pub const QUARANTINE_SUBDIR: &str = "quarantine";
/// The project's keep setting (app-private gate storage, per project).
pub const KEEP_RECORD: &str = "dependency-instructions-keep";
/// The audit action of a file moved out of the worktree.
pub const MOVED: &str = "dependency-instruction-quarantined";
/// The audit action of a file left in place because the project keeps them.
pub const KEPT: &str = "dependency-instruction-kept";
/// The audit action of a sweep that could not finish clean.
pub const PROBLEM: &str = "dependency-instruction-sweep-problem";
/// Who the audit records name.
pub const ACTOR: &str = "app";
/// How often a contained agent's worktree is swept while it runs.
pub const WATCH_EVERY: Duration = Duration::from_secs(5);
/// How long a run's or agent's quarantine folder is kept after its newest
/// file: as long as a posted or discarded draft, long enough to look into
/// what an install brought along, not kept forever.
pub const QUARANTINE_KEEP: Duration =
    Duration::from_millis(crate::automation_runs::DRAFT_KEEP_MS as u64);

/// Who a sweep is for: the folder its files go to and the audit's run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// An automation run, by id.
    Run(String),
    /// A contained agent no automation started, by its row's uuid.
    Agent(String),
}

impl Owner {
    /// The owner of an agent started with journal actor `actor`
    /// (`automation:<run id>` for an automation run's agents) on row `row`.
    pub fn of_launch(actor: Option<&str>, row: &str) -> Owner {
        match actor.and_then(|a| a.strip_prefix("automation:")) {
            Some(run) if !run.is_empty() => Owner::Run(run.to_owned()),
            _ => Owner::Agent(row.to_owned()),
        }
    }

    fn run_id(&self) -> Option<&str> {
        match self {
            Owner::Run(id) => Some(id),
            Owner::Agent(_) => None,
        }
    }

    /// Its quarantine folder's name: only plain characters of the id, so
    /// an id can never name a path.
    fn folder(&self) -> String {
        let (lead, id) = match self {
            Owner::Run(id) => ("run-", id),
            Owner::Agent(id) => ("agent-", id),
        };
        let clean: String = id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("{lead}{clean}")
    }
}

// ---- keeping them: per project, key-gated ------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct KeepRecord {
    keep: bool,
}

/// What a grant for keeping them in the project at `root` covers.
pub fn keep_hash(root: &Path) -> String {
    crate::touch_gate::content_hash(&(
        "dependency-instructions-keep",
        crate::touch_gate::project_target(root),
    ))
}

/// The setting as stored in the project's gate storage (unreadable: off).
pub fn stored_keep(store: &GateProject) -> bool {
    store
        .read::<KeepRecord>(Scope::Project, KEEP_RECORD)
        .ok()
        .flatten()
        .unwrap_or_default()
        .keep
}

/// The setting that counts: stored on, with the person's signed grant for
/// exactly this project.
pub fn effective_keep(
    store: &GateProject,
    root: &Path,
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
) -> bool {
    stored_keep(store)
        && granted(
            ActionKind::AgentFilesSettings,
            &crate::touch_gate::project_target(root),
            &keep_hash(root),
        )
}

/// Turn keeping on or off for the project at `root`. On asks the person's
/// key (`require`) for exactly this project; off asks nothing and drops the
/// grant, so on again needs the key again.
pub fn set_keep(
    store: &GateProject,
    root: &Path,
    require: &dyn Fn(&crate::touch_gate::Action<'_>) -> Result<(), String>,
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
    keep: bool,
) -> Result<(), String> {
    let target = crate::touch_gate::project_target(root);
    let hash = keep_hash(root);
    if keep && !effective_keep(store, root, granted) {
        require(&crate::touch_gate::Action {
            kind: ActionKind::AgentFilesSettings,
            target: &target,
            content_hash: &hash,
            description: "Agent files: keep the instruction files dependencies ship in this project's worktrees",
        })?;
    }
    store
        .write(Scope::Project, KEEP_RECORD, &KeepRecord { keep })
        .map_err(|e| e.to_string())?;
    if !keep {
        crate::touch_gate::forget(ActionKind::AgentFilesSettings, &target, &hash);
    }
    Ok(())
}

/// Whether the project at `root` keeps them now.
pub fn keep_for(root: &Path) -> bool {
    stack_core::gate_store::for_dir(root)
        .map(|s| effective_keep(&s, root, &crate::touch_gate::granted))
        .unwrap_or(false)
}

// ---- the sweeps ----------------------------------------------------------------------

/// The app's quarantine: where the files go, the audit they are written
/// to, and the projects whose keep setting applies.
pub struct Quarantine {
    root: PathBuf,
    store: Coordination,
    projects: Option<crate::projects::Projects>,
    /// One sweep at a time: two over one worktree would race for its files.
    one: Mutex<()>,
}

static INSTALLED: OnceLock<Arc<Quarantine>> = OnceLock::new();

/// Install the app's quarantine. Once.
pub fn install(q: Arc<Quarantine>) -> Result<(), String> {
    INSTALLED
        .set(q)
        .map_err(|_| "the quarantine is already installed".to_owned())
}

pub fn installed() -> Option<Arc<Quarantine>> {
    INSTALLED.get().cloned()
}

impl Quarantine {
    /// Files go under `root` (made owner-only), records into `store`;
    /// `projects` gives each project's folder for its keep setting
    /// (without it nothing is kept).
    pub fn new(
        root: PathBuf,
        store: Coordination,
        projects: Option<crate::projects::Projects>,
    ) -> Quarantine {
        Quarantine {
            root,
            store,
            projects,
            one: Mutex::new(()),
        }
    }

    /// Remove the quarantine folders whose newest file is older than
    /// [`QUARANTINE_KEEP`] at `now` (the app's start), answering their names.
    pub fn prune(&self, now: std::time::SystemTime) -> Vec<String> {
        let removed = deps::prune_quarantine(&self.root, now, QUARANTINE_KEEP);
        if !removed.is_empty() {
            log::info!(
                "[quarantine] removed {} folder(s) older than {} days: {}",
                removed.len(),
                QUARANTINE_KEEP.as_secs() / 86_400,
                removed.join(", ")
            );
        }
        removed
    }

    /// Where `owner`'s files go.
    pub fn folder_of(&self, owner: &Owner) -> PathBuf {
        self.root.join(owner.folder())
    }

    fn keep(&self, project_id: Option<u32>) -> bool {
        let root = project_id
            .zip(self.projects.as_ref())
            .and_then(|(id, p)| p.project_root(id))
            .map(|(_, root)| root);
        root.is_some_and(|r| keep_for(&r))
    }

    /// Sweep `worktree` for `owner` and write what it did to the audit.
    /// `at` names the visit (id, step) it was swept for, `when` the moment
    /// (`before-agent`, `after-script`, `after-agent`, `watch`, ...).
    pub fn sweep(
        &self,
        owner: &Owner,
        project_id: Option<u32>,
        worktree: &Path,
        at: Option<(i64, &str)>,
        when: &str,
    ) -> Sweep {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = project_model::atomic::ensure_private_dir(&self.root) {
            return Sweep {
                files: Vec::new(),
                problems: vec![format!("the quarantine folder: {e}")],
            };
        }
        let swept = deps::sweep(worktree, &self.folder_of(owner), self.keep(project_id), &[]);
        if swept.files.is_empty() && swept.problems.is_empty() {
            return swept;
        }
        let written = self
            .store
            .with_tx(|tx| write_audit(tx, owner, at, when, worktree, &swept, now_ms()));
        if let Err(e) = written {
            log::error!("[quarantine] the audit: {e}");
        }
        for f in &swept.files {
            log::warn!(
                "[quarantine] {} {} in {} ({} bytes, sha256 {})",
                if f.kept { "kept" } else { "moved" },
                f.path,
                worktree.display(),
                f.size,
                f.sha256
            );
        }
        for p in &swept.problems {
            log::warn!("[quarantine] {}: {p}", worktree.display());
        }
        swept
    }
}

/// Write one sweep's files and problems to the audit.
pub fn write_audit(
    tx: &Transaction<'_>,
    owner: &Owner,
    at: Option<(i64, &str)>,
    when: &str,
    worktree: &Path,
    swept: &Sweep,
    now: i64,
) -> crate::coordination::Result<()> {
    let row = match owner {
        Owner::Agent(row) => Some(row.as_str()),
        Owner::Run(_) => None,
    };
    for f in &swept.files {
        let mut detail = serde_json::to_value(f).unwrap_or(Value::Null);
        if let Some(obj) = detail.as_object_mut() {
            obj.insert("when".into(), json!(when));
            obj.insert("worktree".into(), json!(worktree.display().to_string()));
            if let Some(row) = row {
                obj.insert("row".into(), json!(row));
            }
        }
        store::audit(
            tx,
            &Audit {
                run_id: owner.run_id(),
                visit_id: at.map(|(id, _)| id),
                step: at.map(|(_, s)| s),
                action: if f.kept { KEPT } else { MOVED },
                actor: ACTOR,
                detail: Some(detail),
                ..Audit::default()
            },
            now,
        )?;
    }
    if !swept.problems.is_empty() {
        store::audit(
            tx,
            &Audit {
                run_id: owner.run_id(),
                visit_id: at.map(|(id, _)| id),
                step: at.map(|(_, s)| s),
                action: PROBLEM,
                actor: ACTOR,
                detail: Some(json!({
                    "when": when,
                    "worktree": worktree.display().to_string(),
                    "row": row,
                    "problems": swept.problems,
                })),
                ..Audit::default()
            },
            now,
        )?;
    }
    Ok(())
}

/// Sweep `worktree` every `every` until `stop` is set, on a thread of its
/// own (a contained agent's worktree while its row runs).
pub fn watch(
    q: Arc<Quarantine>,
    owner: Owner,
    project_id: Option<u32>,
    worktree: PathBuf,
    stop: Arc<AtomicBool>,
    every: Duration,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("quarantine".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(every);
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                q.sweep(&owner, project_id, &worktree, None, "watch");
            }
        })
}

// ---- what the run page and the audit show ------------------------------------------

/// One file a run's sweeps moved out or kept, as its page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuarantinedDto {
    pub at_utc: String,
    pub step: Option<String>,
    pub when: String,
    pub path: String,
    pub package: String,
    pub size: u64,
    pub sha256: String,
    pub link: Option<String>,
    pub moved_to: Option<String>,
    pub kept: bool,
}

fn dto_of(at: i64, step: Option<String>, d: &Value) -> QuarantinedDto {
    let text = |k: &str| d.get(k).and_then(Value::as_str).map(str::to_owned);
    QuarantinedDto {
        at_utc: crate::sources::iso_utc(u64::try_from(at).unwrap_or(0)),
        step,
        when: text("when").unwrap_or_default(),
        path: text("path").unwrap_or_default(),
        package: text("package").unwrap_or_default(),
        size: d.get("size").and_then(Value::as_u64).unwrap_or(0),
        sha256: text("sha256").unwrap_or_default(),
        link: text("link"),
        moved_to: text("movedTo"),
        kept: d.get("kept").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// The files run `run_id`'s sweeps moved out or kept, oldest first.
pub fn quarantined_of(
    tx: &Transaction<'_>,
    run_id: &str,
) -> crate::coordination::Result<Vec<QuarantinedDto>> {
    let mut stmt = tx.prepare(
        "SELECT at, step, detail FROM automation_audit \
         WHERE run_id = ?1 AND action IN (?2, ?3) ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![run_id, MOVED, KEPT], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(|(at, step, detail)| {
            let d: Value = serde_json::from_str(&detail).unwrap_or(Value::Null);
            dto_of(at, step, &d)
        })
        .collect())
}

/// The files the sweeps of contained agent row `row` (no automation run)
/// moved out or kept, oldest first.
pub fn quarantined_of_agent(store: &Coordination, row: &str) -> Vec<QuarantinedDto> {
    store
        .with_tx(|tx| {
            let mut stmt = tx.prepare(
                "SELECT at, step, detail FROM automation_audit \
                 WHERE run_id IS NULL AND action IN (?1, ?2) ORDER BY id",
            )?;
            let rows = stmt
                .query_map(params![MOVED, KEPT], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(at, step, detail)| {
            let d: Value = serde_json::from_str(&detail).ok()?;
            (d.get("row").and_then(Value::as_str) == Some(row)).then(|| dto_of(at, step, &d))
        })
        .collect()
}

// ---- the webview's commands ------------------------------------------------------------

/// Settings ▸ Projects: whether a project keeps the instruction files its
/// dependencies ship, as stored and as counts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepDto {
    pub stored: bool,
    pub effective: bool,
}

fn project_store(
    projects: &crate::projects::Projects,
    project_id: u32,
) -> Result<(GateProject, PathBuf), String> {
    let (_, root) = projects
        .project_root(project_id)
        .ok_or_else(|| format!("no project {project_id}"))?;
    let store = stack_core::gate_store::for_dir(&root).map_err(|e| e.to_string())?;
    Ok((store, root))
}

#[tauri::command]
pub fn dependency_instructions_keep(
    window: tauri::Window,
    projects: tauri::State<'_, crate::projects::Projects>,
    project_id: u32,
) -> Result<KeepDto, String> {
    crate::sources::main_window_only(&window)?;
    let (store, root) = project_store(&projects, project_id)?;
    Ok(KeepDto {
        stored: stored_keep(&store),
        effective: effective_keep(&store, &root, &crate::touch_gate::granted),
    })
}

/// Gated when it turns keeping on: the first answer is the gate's "touch
/// required", the window has the person approve, then asks again.
#[tauri::command]
pub fn set_dependency_instructions_keep(
    window: tauri::Window,
    projects: tauri::State<'_, crate::projects::Projects>,
    project_id: u32,
    keep: bool,
) -> Result<KeepDto, String> {
    crate::sources::main_window_only(&window)?;
    let (store, root) = project_store(&projects, project_id)?;
    set_keep(
        &store,
        &root,
        &crate::touch_gate::require,
        &crate::touch_gate::granted,
        keep,
    )?;
    Ok(KeepDto {
        stored: stored_keep(&store),
        effective: effective_keep(&store, &root, &crate::touch_gate::granted),
    })
}
