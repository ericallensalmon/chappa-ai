//! The agent setup posture card: what an agent started with one tool in one
//! folder could do if its instructions were hijacked
//! ([`stack_core::posture`]), and the warning when that changes between two
//! starts of the same setup.
//!
//! The facts come only from what the app already holds:
//!
//! - the tool as the app launches it (its program and words, the
//!   machine-mode flags, where it runs, its environment by name);
//! - the folder's agent configuration as the folder's agent-config trust
//!   last read it: every read of a folder's set for that trust hands the
//!   set here ([`folder_read`]), and the facts are kept in memory;
//! - the app's own state: whether the person granted the tool's agent
//!   words, the model servers approved for it, the broker's services.
//!
//! Building the card ([`card`]) reads nothing at all: it works on the tool,
//! the facts kept here and the values [`gather`] read from the app's own
//! state. It never logs in anywhere, runs another tool's status command,
//! reads a credential store or a file in the person's home folder, or opens
//! the network.
//!
//! Each agent start records its setup's posture ([`on_start`]); one that
//! differs from the setup's last start raises one warning, told to the
//! window at once and kept in Needs you until the person dismisses it. The
//! records live in the app's config folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use stack_core::agent_autorun::AutorunSet;
use stack_core::posture::{
    self as setup, AgentWords, FolderFacts, Held, Posture, Recipe, Recorded, Tracker, Unsafe,
    Warning,
};

use crate::agent_tools::{AgentTool, Runtime, Transport, WorktreeAccess};

/// The event the window refreshes its posture warnings on (the new warning
/// as its payload, or nothing when one was dismissed).
pub const CHANGED_EVENT: &str = "agent-posture-changed";
/// The records' file in the config folder.
pub const FILE_NAME: &str = "agent-posture.json";

type Listener = Box<dyn Fn(Option<&Warning>) + Send + Sync>;

#[derive(Default)]
struct State {
    tracker: Tracker,
    /// Where the records are kept; `None` keeps them in memory only.
    path: Option<PathBuf>,
    listener: Option<Listener>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Mutex::default)
}

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(&mut state().lock().unwrap_or_else(|e| e.into_inner()))
}

/// The folders' facts as their trust last read them, by the folder as the
/// app shows it and whether the read was a contained agent's.
fn folders() -> &'static Mutex<HashMap<(String, bool), FolderFacts>> {
    static FOLDERS: OnceLock<Mutex<HashMap<(String, bool), FolderFacts>>> = OnceLock::new();
    FOLDERS.get_or_init(Mutex::default)
}

fn folder_of(key: &(String, bool)) -> Option<FolderFacts> {
    folders()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .cloned()
}

/// How a folder is named here: resolved, as the app shows it.
fn folder_name(dir: &Path) -> String {
    crate::roots::display(&crate::roots::resolve_best_effort(dir))
}

/// Load the records kept in `config_dir`, and tell the window when a
/// setup's posture changes.
pub fn install(config_dir: &Path, app: Option<tauri::AppHandle>) {
    let path = config_dir.join(FILE_NAME);
    let tracker = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
            log::warn!(
                "[posture] {} does not read ({e}); starting afresh",
                path.display()
            );
            Tracker::default()
        }),
        Err(_) => Tracker::default(),
    };
    let listener: Option<Listener> = app.map(|app| -> Listener {
        Box::new(move |w: Option<&Warning>| {
            use tauri::Emitter;
            let _ = app.emit(CHANGED_EVENT, w);
        })
    });
    with_state(|s| {
        s.tracker = tracker;
        s.path = Some(path);
        s.listener = listener;
    });
}

/// The folder `dir`'s set as its agent-config trust just read it (for a
/// contained agent's launch when `contained`): its facts are kept for the
/// card and the next start.
pub fn folder_read(dir: &Path, contained: bool, set: &AutorunSet) {
    let folder = folder_name(dir);
    let facts = FolderFacts::of(&folder, set);
    folders()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((folder, contained), facts);
}

/// What the card needs from the app's own state, read by [`gather`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gathered {
    /// The person's grant for the tool's agent words counts.
    pub agent_words_granted: bool,
    /// The model servers approved for a contained tool, by name.
    pub models: Vec<String>,
    /// The broker's services for the project; `None` when no broker runs.
    pub broker: Option<Vec<String>>,
}

/// Read what the card needs from the app's own state (its grants, the model
/// servers approved for the tool, the broker's services): nothing outside
/// the app's own folders.
pub fn gather(tool: &AgentTool, project: Option<u32>) -> Gathered {
    Gathered {
        agent_words_granted: tool.agent_args_granted(),
        models: if tool.runtime.is_contained() {
            crate::model_endpoints::installed(tool.id)
                .into_iter()
                .map(|m| m.name)
                .collect()
        } else {
            Vec::new()
        },
        broker: crate::broker_app::installed().map(|b| {
            b.services_for(project)
                .iter()
                .filter_map(|v| v["name"].as_str().map(str::to_owned))
                .collect()
        }),
    }
}

/// The tool's launch recipe, as the app builds it.
pub fn recipe_of(tool: &AgentTool, g: &Gathered) -> Recipe {
    let mut args: Vec<String> = Vec::new();
    if tool.transport == Transport::Json {
        if let Some(mode) = crate::agent_json::machine_mode(tool.tool_type) {
            args.extend(mode.args.iter().map(|a| (*a).to_owned()));
        }
    }
    args.extend(tool.args.iter().cloned());
    // Words an agent may add count only while the person's grant for
    // exactly that setting does (the launch refuses them otherwise).
    let agent_words = if !tool.agent_args_widened() || !g.agent_words_granted {
        AgentWords::Nothing
    } else if tool.agent_args_any {
        AgentWords::Any
    } else {
        AgentWords::Listed {
            words: tool.agent_args_allowed.clone(),
        }
    };
    let runtime = match &tool.runtime {
        Runtime::Host => setup::Runtime::Host {
            account: tool.run_as.clone(),
        },
        Runtime::DockerExec { container, .. } => setup::Runtime::DockerExec {
            container: container.clone(),
        },
        Runtime::Contained {
            egress,
            stack_host,
            worktree,
            ..
        } => setup::Runtime::Contained {
            egress: egress.clone(),
            models: g.models.clone(),
            stack_host: stack_host.clone(),
            read_only: *worktree == WorktreeAccess::ReadOnly,
        },
    };
    Recipe {
        tool_type: tool.tool_type.as_str().to_owned(),
        program: tool.program.clone(),
        args,
        agent_words,
        env_names: tool.env.keys().cloned().collect(),
        runtime,
    }
}

/// The card of one agent tool, as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CardDto {
    pub tool: u32,
    pub tool_name: String,
    pub posture: Posture,
    pub unsafe_reasons: Vec<Unsafe>,
    /// The folder whose settings the folder facts come from (the tool's
    /// last start), if it has started anywhere.
    pub folder: Option<String>,
    /// When it last started there (milliseconds since the epoch).
    pub started_at_ms: Option<u64>,
}

/// The card of `tool`: its recipe with `g`, and the folder facts of its last
/// start (as the folder's trust read them since, when it has). Reads
/// nothing: everything comes from `tool`, `g` and what is kept here.
pub fn card(tool: &AgentTool, g: &Gathered) -> CardDto {
    let recipe = recipe_of(tool, g);
    let latest = with_state(|s| s.tracker.latest_for(tool.id).cloned());
    let contained = tool.runtime.is_contained();
    let facts = latest
        .as_ref()
        .and_then(|r| folder_of(&(r.folder.clone(), contained)).or_else(|| r.folder_facts.clone()));
    let posture = setup::build(
        &recipe,
        &Held {
            folder: facts,
            broker: g.broker.clone(),
        },
    );
    CardDto {
        tool: tool.id,
        tool_name: tool.name.clone(),
        unsafe_reasons: posture.unsafe_reasons(),
        posture,
        folder: latest.as_ref().map(|r| r.folder.clone()),
        started_at_ms: latest.as_ref().map(|r| r.at_ms),
    }
}

/// The project of `tool`'s last start, if it had one.
pub fn last_project(tool: u32) -> Option<u32> {
    with_state(|s| s.tracker.latest_for(tool).and_then(|r| r.project))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// An agent of `tool` starts in `dir` (for `project`; in a contained
/// agent's container when `contained`), after the launch gate read the
/// folder: its setup's posture is recorded, and a warning raised when it
/// differs from the setup's last start.
pub fn on_start(
    tool: &AgentTool,
    dir: &Path,
    project: Option<u32>,
    contained: bool,
) -> Option<Warning> {
    let g = gather(tool, project);
    record_start(tool, dir, project, contained, &g)
}

/// [`on_start`] with what the app's state says already read.
pub fn record_start(
    tool: &AgentTool,
    dir: &Path,
    project: Option<u32>,
    contained: bool,
    g: &Gathered,
) -> Option<Warning> {
    let folder = folder_name(dir);
    let facts = folder_of(&(folder.clone(), contained));
    let posture = setup::build(
        &recipe_of(tool, g),
        &Held {
            folder: facts.clone(),
            broker: g.broker.clone(),
        },
    );
    with_state(|s| {
        let warning = s.tracker.start(
            Recorded {
                tool: tool.id,
                folder,
                project,
                posture,
                folder_facts: facts,
                at_ms: now_ms(),
            },
            &tool.name,
        );
        save(s);
        if let (Some(w), Some(l)) = (&warning, &s.listener) {
            l(Some(w));
        }
        warning
    })
}

fn save(s: &State) {
    if let Some(path) = &s.path {
        if let Err(e) = project_model::atomic::write_json_atomic(path, &s.tracker) {
            log::warn!("[posture] cannot keep the setup records: {e}");
        }
    }
}

/// The setups whose posture changed and that the person has not dismissed,
/// oldest first.
pub fn warnings() -> Vec<Warning> {
    with_state(|s| s.tracker.warnings.clone())
}

/// Dismiss one warning.
pub fn dismiss(id: &str) {
    with_state(|s| {
        if s.tracker.dismiss(id) {
            save(s);
            if let Some(l) = &s.listener {
                l(None);
            }
        }
    });
}

// ---- the window's commands -----------------------------------------------------

#[tauri::command]
pub fn agent_posture(
    window: tauri::Window,
    tools: tauri::State<'_, crate::agent_tools::AgentToolsState>,
    tool_id: u32,
) -> Result<CardDto, String> {
    crate::sources::main_window_only(&window)?;
    let tool = tools
        .get(tool_id)
        .ok_or_else(|| format!("no such agent tool: {tool_id}"))?;
    let g = gather(&tool, last_project(tool.id));
    Ok(card(&tool, &g))
}

#[tauri::command]
pub fn agent_posture_warnings(window: tauri::Window) -> Result<Vec<Warning>, String> {
    crate::sources::main_window_only(&window)?;
    Ok(warnings())
}

#[tauri::command]
pub fn agent_posture_dismiss(window: tauri::Window, id: String) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    dismiss(&id);
    Ok(())
}
