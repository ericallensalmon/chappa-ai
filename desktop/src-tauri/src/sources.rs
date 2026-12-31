//! Sources: local processes that serve the Work / PRs / Needs you /
//! Environment views over loopback HTTP. This module is the host side: it
//! launches nothing itself (a source is a `chappa.yml` command with a
//! `source:` key, run by `projects.rs` like any other command, or a server
//! started elsewhere that the user attached in Settings), but it owns
//! everything between that process and the views:
//!
//! - **the address and token** a launched source receives in its
//!   environment (`CHAPPA_SOURCE_ADDR`, `CHAPPA_SOURCE_TOKEN`): a free
//!   loopback port and 32 fresh random bytes per launch, new on every
//!   restart;
//! - **identity before the token** ([`identity`]): the first request on
//!   every connection is a tokenless HMAC challenge, and readiness of a
//!   launched source means that challenge was answered correctly;
//! - **the manifest** ([`manifest`]): parsed and validated, with the paths
//!   it names being the ONLY paths ever requested ([`manifest::Endpoint`]
//!   cannot be built any other way), and `contract` mismatches reported as
//!   "needs update";
//! - **the trust gate**: the source's link hosts, extra roots and view list
//!   are shown to the user, and polling starts only once the hash of
//!   exactly that is on record ([`store`]); a changed hash asks again;
//! - **polling**: one worker thread per source, each view at its own
//!   clamped interval, exponential backoff on failure capped at eight
//!   intervals, the last payload kept while a refresh is in flight or
//!   failing (stale-while-refresh);
//! - **crash and restart**: the source's process row dying marks the
//!   source down and keeps its data; the next launch gets a new port and
//!   token and proves itself again;
//! - **owner updates** ([`owner_updates`]): after an owning source's Work
//!   poll, the rows a trusted overlay source adds to are posted to it when
//!   they changed, if its manifest asks for them;
//! - **notices** ([`notices`]): what a trusted source raises outside its
//!   views (a refused key, an expired sign-in), cleaned, capped and
//!   rate-limited, listed with the app's own notices for the toasts and the
//!   notices tray;
//! - **data-safety verdicts across restarts** ([`verdicts`]): every
//!   Environment answer's `dataSafety` block is kept on disk, so a block
//!   is in force from the moment the app starts, before the source is back,
//!   and a source once trusted as a stack blocks its folder from launch
//!   until its first answer. A launched source whose project is removed is
//!   forgotten with its record ([`Sources::forget_launched`]); one that
//!   `chappa.yml` stops declaring keeps its record in force until the new
//!   content is trusted ([`Sources::undeclare_launched`],
//!   [`Sources::content_trusted`]).
//!
//! Everything HTTP happens here, in Rust. The webview gets the cached
//! payloads and freshness through Tauri commands that accept only the main
//! window ([`main_window_only`]), and never sees a token or a source URL.
//! Payloads are stored as opaque JSON for the view code; nothing here knows
//! what a work item or a pull request is.

pub mod actions;
pub mod broker_link;
pub mod client;
pub mod guard;
pub mod identity;
pub mod issue_keys;
pub mod labels;
pub mod links;
pub mod manifest;
pub mod notices;
pub mod owner_updates;
pub mod shipped;
pub mod start_exit;
pub mod store;
pub mod verdicts;
pub mod writes;

use issue_keys::IssueKeys;
use start_exit::{exit_text, failed_start};
pub use start_exit::{ExitOutcome, OutputTail, START_RETRY_DELAY};

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};
use term_core::actor::epoch_ms;

use actions::{
    action_verdict, actions_for, find_action, ActionVerdict, SourceAction, VerdictContext,
};
use client::{PostReply, SourceClient, SourceError};
use manifest::{
    backoff_delay, parse_manifest, trust_summary, Endpoint, Manifest, TrustSummary, ViewLayout,
    VIEW_NAMES, WORKFLOWS_POLL, WORKFLOWS_VIEW,
};
use notices::{NoticeDto, NoticeSet, NOTICES_POLL, NOTICES_VIEW};
use owner_updates::{pushes_after_poll, sent_key, OverlaySide, OwnerPush, PushQueue};
use stack_core::content_trust::{ContentSet, FileState};
use store::{AttachedSource, SourceStore};
pub use store::{KeyMatch, PromptPolicy};
use verdicts::{RememberedStack, SavedVerdict, Undeclared, VerdictStore};

use crate::agent_tools::AgentTool;
use crate::data_safety::{
    self, active_block, parse_block, parse_secret_block, ActiveBlock, ENVIRONMENT_VIEW,
};
use crate::roots::Root;

/// Sent on every actions call: this app hosts a pane for a job's `run`
/// block, so a source may hand the job's CLI back instead of running it.
pub const RUNS_JOBS_HEADER: (&str, &str) = ("X-Chappa-Runs-Jobs", "1");
/// Sent on every actions call: who asked for it. `human:<name>` for a call
/// the person made in the app, `agent:<actor id>` for one an agent caused,
/// `automation:<run id>` for one an automation run's step made.
/// A source may let only people make some moves (a workflow gate), and it
/// records who acknowledged a finding.
pub const ACTOR_HEADER: &str = "X-Chappa-Actor";
/// The longest actor header value sent.
pub const ACTOR_HEADER_CAP: usize = 80;

/// Who caused a call to a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallActor {
    /// The person at the app, by their OS user name.
    Human(String),
    /// An agent, by its actor id.
    Agent(String),
    /// An automation run, by its id: a step the person approved acting on
    /// its own, never in the person's name.
    Automation(String),
}

impl CallActor {
    /// The person running the app: the OS user name (no setting).
    pub fn human() -> Self {
        let name = ["USERNAME", "USER", "LOGNAME"]
            .iter()
            .find_map(|v| {
                std::env::var(v)
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "unknown".to_owned());
        CallActor::Human(name)
    }

    /// The header value: printable ASCII only (anything else becomes `_`),
    /// at most [`ACTOR_HEADER_CAP`] characters.
    pub fn header_value(&self) -> String {
        let raw = match self {
            CallActor::Human(name) => format!("human:{name}"),
            CallActor::Agent(id) => format!("agent:{id}"),
            CallActor::Automation(run) => format!("automation:{run}"),
        };
        raw.chars()
            .map(|c| if (' '..='~').contains(&c) { c } else { '_' })
            .take(ACTOR_HEADER_CAP)
            .collect()
    }
}

/// A call an automation run's step makes counts against the request
/// budget for its service, and is refused once that is used; a person's or
/// an agent's call does not.
fn automation_request(source_id: &str, actor: &CallActor) -> Result<(), String> {
    match actor {
        CallActor::Automation(_) => crate::automation_limits::take_request(source_id),
        _ => Ok(()),
    }
}

/// How many finished jobs a source keeps in its log.
pub const JOB_LOG_CAP: usize = 50;
/// The view name a panel page's own actions are addressed by:
/// `panel:<path>`, the path being the panel action's `endpoint`.
pub const PANEL_VIEW_PREFIX: &str = "panel:";
/// How many panel pages a source keeps for their actions: the ones open now
/// (a page and the page it was opened from) plus a few just left. The page
/// fetched least recently goes first.
pub const PANEL_CACHE_CAP: usize = 8;

/// The one webview that may talk to sources. A second window (a terminal
/// dock) is a second webview with the same origin, and it must not reach
/// the source commands just by existing.
pub const MAIN_WINDOW_LABEL: &str = "main";
/// How long a launched source whose process is still running has to answer
/// the identity check. Readiness is that answer, not the port being bound.
/// Long, because a source may be a build-and-run command (`cargo run`,
/// `npm run …`) that compiles for minutes before it listens; a process
/// that exits meanwhile reports the source down at once
/// ([`Sources::process_gone`] ends the wait), so the bound only catches a
/// process that runs on without ever answering.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often the identity check is retried while a launched source starts:
/// quickly at first, then every few seconds for a long build.
pub fn ready_retry_step(waited: Duration) -> Duration {
    if waited < Duration::from_secs(15) {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(2)
    }
}
/// An attached server may not be running yet: reconnect attempts back off
/// between these bounds.
const ATTACH_RETRY_MIN: Duration = Duration::from_secs(1);
const ATTACH_RETRY_MAX: Duration = Duration::from_secs(60);
/// The event the webview listens to: `{event: "sources"}` when the list or
/// a status changed, `{event: "view", source_id, view}` when a view's
/// payload or freshness changed.
pub const EVENT: &str = "term://sources";

/// Refuse any caller that is not the main window. Pure over the label so it
/// is testable without a window.
pub fn main_window_label_only(label: &str) -> Result<(), String> {
    if label == MAIN_WINDOW_LABEL {
        Ok(())
    } else {
        Err(format!(
            "source commands are accepted from the main window only (caller: `{label}`)"
        ))
    }
}

/// The guard every source command runs first.
pub fn main_window_only(window: &tauri::Window) -> Result<(), String> {
    main_window_label_only(window.label())
}

/// Where `term://sources` goes. The app emits to its windows; tests collect.
pub trait SourcesEmitter: Send + Sync {
    fn emit(&self, payload: Value);
}

pub struct AppSourcesEmitter(pub AppHandle);

impl SourcesEmitter for AppSourcesEmitter {
    fn emit(&self, payload: Value) {
        let _ = self.0.emit(EVENT, payload);
    }
}

pub(crate) struct NullEmitter;

impl SourcesEmitter for NullEmitter {
    fn emit(&self, _: Value) {}
}

/// Where a source stands, as the Settings list shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    /// Launched (or attached) and not yet polling: waiting for the identity
    /// check, the manifest, or the first poll after trust.
    Starting,
    /// The manifest arrived and its hash is not on record: nothing is polled
    /// until the user answers.
    NeedsReview,
    /// The source speaks another contract version.
    NeedsUpdate,
    /// Trusted and the last poll succeeded.
    Up,
    /// Unreachable, its process exited, or it failed the identity check.
    /// The last payloads are kept.
    Down,
}

#[derive(Debug, Clone)]
enum Origin {
    Launched {
        /// `None` for a command of the workspace file, which belongs to no
        /// project (its `project_path` is then the file).
        project_id: Option<u32>,
        project_path: PathBuf,
        command: String,
        addr: String,
        token: String,
        term_id: Option<u32>,
        /// The stack runner's key for the person's proofs; `None` for any
        /// other source.
        proof_key: Option<[u8; 32]>,
    },
    Attached {
        addr: String,
        token_file: PathBuf,
        /// What the token-file check could not promise on this platform.
        warning: Option<String>,
    },
}

impl Origin {
    fn addr(&self) -> &str {
        match self {
            Origin::Launched { addr, .. } | Origin::Attached { addr, .. } => addr,
        }
    }
}

/// One view (or the `workflows` pseudo-view) of one source.
struct ViewState {
    endpoint: Endpoint,
    poll: Duration,
    /// The last successful payload, kept across failures and restarts.
    payload: Option<Value>,
    as_of_ms: Option<u64>,
    /// When the next fetch is due (0 = now).
    next_due_ms: u64,
    refreshing: bool,
    /// When the last fetch started: a manual refresh right after it is a
    /// no-op (see [`manual_refresh_outcome`]).
    started_ms: Option<u64>,
    failures: u32,
    last_error: Option<String>,
}

struct SourceState {
    /// The trust-record key (project path + command, or the attached address).
    key: String,
    /// The opaque id the webview addresses the source by.
    id: String,
    /// Bumped on every relaunch, stop, detach and shutdown. A worker thread
    /// carries the generation it was started under and ends when it differs.
    generation: u64,
    origin: Origin,
    status: SourceStatus,
    last_error: Option<String>,
    manifest: Option<Manifest>,
    trust: Option<TrustSummary>,
    trusted: bool,
    views: BTreeMap<String, ViewState>,
    /// Action ids whose "mutating without a confirm" refusal was logged,
    /// so the log says it once per source and action, not once per render.
    unconfirmable_logged: std::collections::BTreeSet<String>,
    /// The jobs started from this source (202 replies), oldest first.
    jobs: Vec<JobRecord>,
    /// The last page of each panel fetched, so the page's own actions can be
    /// judged and run like a view's.
    panels: PanelCache,
    /// The folder a launched source works on: its `--project`, else the
    /// command's working folder. What a stack source's data safety covers
    /// before it has said anything.
    launch_folder: Option<PathBuf>,
    /// The hash of each owner row last sent to this source as an owner
    /// update (see [`owner_updates`]); forgotten on relaunch and re-trust,
    /// so it hears every row once more.
    owner_sent: BTreeMap<String, String>,
    /// What a launched source runs, by its bytes at launch (see
    /// [`LaunchContent`]); part of its trust hash. `None` for an attached
    /// source, or a launch that has not said what it runs.
    launch_content: Option<LaunchContent>,
    /// For a source trusted by its whole folder: a file in that folder
    /// changed while it ran, so it is no longer the content trusted, until
    /// it is relaunched and reviewed.
    folder_changed: bool,
    /// Watches that folder while it runs (dropped on relaunch).
    folder_watch: Option<project_model::watcher::RestartWatcher>,
    /// When this launch started waiting for its identity answer (epoch ms);
    /// `None` once it answered, failed or ended.
    waiting_since_ms: Option<u64>,
    /// This launch passed the identity check: an exit from here on is not
    /// a failed start.
    answered: bool,
    /// The secret this launch calls its declared broker services with
    /// ([`broker_link`]); `None` when it declares none, and cleared on every
    /// relaunch, so an old process's secret calls nothing.
    link_secret: Option<String>,
    /// When this launch was prepared; an exit before it answered and within
    /// [`READY_TIMEOUT`] of this is a failed start.
    started_at: Option<Instant>,
    /// A failed start asked for one more start; the next launch is it.
    retry_pending: bool,
    /// This launch is that one more start: another failed start is final.
    retried: bool,
    /// The notices it raises now (see [`notices`]). Kept across a relaunch,
    /// so a source that comes back saying the same thing is not shown again.
    notices: NoticeSet,
    /// The generation whose worker is in its poll loop. Any other value
    /// (none yet, or an older generation) means nothing polls the source
    /// now: it is starting, waiting to reconnect, or its process is gone, so
    /// a manual refresh is refused rather than queued for no one.
    polling: Option<u64>,
}

impl SourceState {
    fn cancelled(&self, generation: u64) -> bool {
        self.generation != generation
    }

    /// The trust hash of `manifest` as this source runs it: the manifest's
    /// own hash, combined with the digest of what it runs when it was
    /// launched (see [`source_trust_hash`]).
    fn trust_hash_of(&self, manifest: &Manifest) -> String {
        source_trust_hash(
            &manifest::trust_hash(manifest),
            self.launch_content.as_ref(),
        )
    }

    /// Whether a cached VIEW payload, or a view's header in the trusted
    /// manifest, names `path` as a `panel` action's endpoint: the closed
    /// list of panel paths. Panel pages themselves do not count, so a
    /// cached page never widens what may be fetched.
    fn names_panel(&self, path: &str) -> bool {
        let is_it = |a: &SourceAction| matches!(a, SourceAction::Panel { endpoint, .. } if endpoint == path);
        let in_header = self
            .manifest
            .iter()
            .flat_map(|m| m.views.values())
            .any(|v| v.header_actions.iter().any(is_it));
        in_header
            || self
                .views
                .values()
                .filter_map(|v| v.payload.as_ref())
                .any(|payload| {
                    actions::actions_in(payload)
                        .0
                        .iter()
                        .any(|f| is_it(&f.action))
                })
    }
}

/// A launched source's trust hash: the manifest's hash alone when nothing
/// is known about what it runs, else a hash over it and the digest of the
/// files it runs, so a changed script or program is a source that asks
/// again.
pub fn source_trust_hash(manifest_hash: &str, content: Option<&LaunchContent>) -> String {
    match content {
        None => manifest_hash.to_owned(),
        Some(c) => {
            let needs: Vec<String> = c.needs.iter().map(guard::Need::text).collect();
            let mut text = format!(
                "chappa source trust v3\0{manifest_hash}\0{}\0{}\0{}",
                c.set.digest(),
                c.hold.tag(),
                needs.join("\0")
            );
            // A declared trust folder is part of what is trusted; without
            // one the hash is the one earlier trusts were given.
            if let Some(f) = &c.folder {
                text.push_str(&format!("\0root\0{}", f.rel));
            }
            project_model::hash::content_hash(text.as_bytes())
        }
    }
}

/// What a launched source runs, read at launch, and how it is held to it
/// (see [`guard`]). Always: the program its command names (resolved the
/// way the launch resolves it, hashed by its bytes). Enforced by Node: every
/// file in the folder of its script argument (the first argument naming an
/// existing file), without `node_modules` and `.git`, capped, the files
/// that script loads from elsewhere inside the project or workspace folder,
/// and every file of each installed package it reaches (see
/// [`ContentSet::add_script_imports`]); at run time it reads nothing
/// outside those folders and loads nothing else. Trusted by its whole
/// folder: every file of the project or workspace folder (and of the
/// script's folder when that lies outside), capped, and for a Node program
/// the installed packages its script reaches. The folders, command
/// words and declared needs are kept so the trust answer can read the same
/// files again and refuse when they moved on since the launch.
///
/// A declared trust folder (`root:`, see [`guard::trust_folder`]) narrows
/// both: trusted by its whole folder, the set covers that folder instead of
/// the project's (for Node, with the files its script imports from
/// elsewhere in the project and the installed packages it reaches);
/// enforced by Node, the source reads only inside that folder, and what its
/// script loads from outside it is listed as not covered and refused when
/// it loads.
#[derive(Debug, Clone)]
pub struct LaunchContent {
    root: PathBuf,
    cwd: PathBuf,
    words: Vec<String>,
    needs: Vec<guard::Need>,
    /// The declared trust folder, checked.
    pub folder: Option<guard::TrustFolder>,
    pub hold: guard::Hold,
    pub set: ContentSet,
    /// The shipped source it is, when what it runs is exactly the files
    /// built into the app ([`shipped::is_shipped_content`]).
    pub shipped: Option<String>,
}

/// How a launched source is held, for the trust prompt: `node` (Node's
/// permission model holds it to what is listed), `folder` (trusted by every
/// file of a folder) or `runner` (the app's stack runner, held by its stack
/// definition's trust).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldSummary {
    pub kind: String,
    /// What goes into the trust hash about it, with the trust folder: kept
    /// to say when the way it is held changed.
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_version: Option<String>,
    /// `node`: the only folders it may read.
    pub reads: Vec<String>,
    /// The folders it declares it writes in (`fs_write:`).
    pub writes: Vec<String>,
    /// The files outside those folders it declares it reads (`fs_read:`).
    pub read_files: Vec<String>,
    /// It declares it starts worker threads.
    pub workers: bool,
    /// The declared trust folder (`root:`), relative to the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The project or workspace folder.
    pub whole_folder: String,
    /// `folder`: why Node cannot hold it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Its declared needs, as written.
    pub needs: Vec<String>,
    /// Why it cannot be trusted at all, if it cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// The shipped source it is (its code is the app's own, checked by
    /// content), when it is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shipped: Option<String>,
    /// The whole explanation as one text, for the exact details.
    pub exact: String,
    /// `folder`: the build output folders left out of the trust (Cargo's
    /// `target` beside a `Cargo.toml`), relative to the project folder.
    pub skipped_build_output: Vec<String>,
    /// The declared services whose base is plain http to a server on the
    /// person's network, each `service host:port`: their token travels
    /// unencrypted there (once the person allows it).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plain_http: Vec<String>,
}

/// The launch of a source as the person wrote it: its words, whether they
/// run without a shell in between (a list, or a shell line holding nothing
/// for a shell), its declared needs, its declared trust folder (`root:`),
/// and whether it is the app's stack runner.
#[derive(Debug, Clone)]
pub struct SourceCommand {
    pub words: Vec<String>,
    pub direct: bool,
    pub needs: Vec<String>,
    pub root: Option<String>,
    pub runner: bool,
    /// `shipped:` as written: one of the sources shipped with the app.
    pub shipped: Option<String>,
    /// Where the shipped files were written for this launch: the shipped
    /// folder and the source's own folder in it (set by
    /// [`Sources::guard_launch`], never by a definition).
    shipped_at: Option<(PathBuf, PathBuf)>,
}

impl SourceCommand {
    /// A `source:` command of `chappa.yml` or the workspace file.
    pub fn of(def: &project_model::yml::ProcessDef) -> Result<SourceCommand, String> {
        let direct = match &def.command {
            project_model::yml::CommandLine::Argv(_) => true,
            project_model::yml::CommandLine::Shell(line) => guard::plain_shell_line(line),
        };
        Ok(SourceCommand {
            words: crate::stack_trust::words(def),
            direct,
            needs: def
                .source
                .as_ref()
                .map(|s| s.needs())
                .transpose()?
                .unwrap_or_default(),
            root: def
                .source
                .as_ref()
                .map(|s| s.root())
                .transpose()
                .map_err(|e| format!("source root: {e}"))?
                .flatten(),
            runner: crate::stack_trust::is_stack_runner(def),
            shipped: def
                .source
                .as_ref()
                .map(|s| s.shipped())
                .transpose()
                .map_err(|e| format!("source: {e}"))?
                .flatten(),
            shipped_at: None,
        })
    }

    /// A list command, as the tests launch a script.
    pub fn argv(words: &[String], needs: &[&str]) -> SourceCommand {
        SourceCommand {
            words: words.to_vec(),
            direct: true,
            needs: needs.iter().map(|s| s.to_string()).collect(),
            root: None,
            runner: false,
            shipped: None,
            shipped_at: None,
        }
    }

    /// The same launch as the shipped source `name`.
    pub fn shipped(mut self, name: &str) -> SourceCommand {
        self.shipped = Some(name.to_owned());
        self
    }

    /// The same launch with `root:` declared.
    pub fn with_root(mut self, root: &str) -> SourceCommand {
        self.root = Some(root.to_owned());
        self
    }
}

impl LaunchContent {
    /// Read what `command` runs from `cwd`, for a source of the project or
    /// workspace folder `root`, and decide how it is held. An unknown or
    /// malformed declared need, or a declared trust folder that does not
    /// check out, is an error: nothing is started.
    pub fn read(root: &Path, cwd: &Path, command: &SourceCommand) -> Result<LaunchContent, String> {
        let needs = guard::parse_needs(&command.needs).map_err(|e| format!("source needs: {e}"))?;
        let words = command.words.clone();
        let folder = match (&command.root, &command.shipped_at) {
            (Some(_), Some(_)) => {
                return Err(
                    "source root: a shipped source is trusted by its own folder; leave `root` out"
                        .to_owned(),
                )
            }
            (None, Some((_, dir))) => Some(guard::TrustFolder {
                rel: "shipped with the app".to_owned(),
                path: dir.clone(),
                real: std::fs::canonicalize(dir)
                    .map_err(|e| format!("the shipped source's folder {}: {e}", dir.display()))?,
            }),
            (None, None) => None,
            (Some(written), None) => Some(
                guard::trust_folder(root, written, script_file(cwd, &words).as_deref())
                    .map_err(|e| format!("source root: {e}; nothing was started"))?,
            ),
        };
        let scope = folder.as_ref().map_or(root, |f| f.path.as_path());
        let hold = decide_hold(scope, cwd, &words, command, &needs);
        let set = launch_content_set(root, folder.as_ref(), cwd, &words, &hold);
        let shipped = match (&command.shipped, &command.shipped_at) {
            (Some(name), Some((base, _))) if shipped::is_shipped_content(&set, base) => {
                Some(name.clone())
            }
            _ => None,
        };
        Ok(LaunchContent {
            root: root.to_path_buf(),
            cwd: cwd.to_path_buf(),
            words,
            needs,
            folder,
            hold,
            set,
            shipped,
        })
    }

    /// The same files read again now.
    fn reread(&self) -> ContentSet {
        launch_content_set(
            &self.root,
            self.folder.as_ref(),
            &self.cwd,
            &self.words,
            &self.hold,
        )
    }

    /// Why this content cannot be trusted, if it cannot. For a source held
    /// by its whole folder, the folder in use is named, and when that is
    /// the whole project folder the way to narrow it is too.
    pub fn refusal(&self) -> Option<String> {
        let why = self.set.refusal()?;
        if !self.hold.is_whole_folder() {
            return Some(why.to_owned());
        }
        Some(match &self.folder {
            Some(f) => format!("{why}, in its folder {}", f.rel),
            None => format!(
                "{why}, in its whole folder {}; declare `root:` in its `source:` options to \
                 trust it by a smaller folder that holds its script",
                guard::plain_path(&self.root)
            ),
        })
    }

    /// The folder its trust is tied to, as Settings shows it on the source's
    /// row: the declared one, or the whole folder for a source held by it.
    pub fn folder_line(&self) -> Option<String> {
        match (&self.hold, &self.folder) {
            (guard::Hold::WholeFolder { .. }, Some(f)) => {
                Some(format!("Trusted by the folder {}", f.rel))
            }
            (guard::Hold::WholeFolder { .. }, None) => Some(format!(
                "Trusted by its whole folder, {}",
                guard::plain_path(&self.root)
            )),
            (guard::Hold::Enforced(_), Some(f)) => {
                Some(format!("Held by Node to the folder {}", f.rel))
            }
            _ => None,
        }
    }

    /// The command line and extra environment this source is launched
    /// with, from the one it was written with (`program`, `args`). Enforced:
    /// Node with the permission flags and the guard hook (its files written
    /// into `guard_dir` for source `key`). Otherwise as written, with Python
    /// asked not to write its byte-code beside the sources, which would
    /// change the folder it is trusted by.
    pub fn guarded_command(
        &self,
        guard_dir: &Path,
        key: &str,
        program: String,
        args: Vec<String>,
    ) -> Result<guard::GuardedCommand, String> {
        let home = crate::start_folder::home_dir();
        let settings_files = self
            .read_files()
            .iter()
            .map(|f| guard::settings_file(f, home.as_deref(), guard_dir.parent()))
            .collect::<Result<Vec<PathBuf>, String>>()
            .map_err(|e| format!("source needs: {e}; nothing was started"))?;
        match &self.hold {
            guard::Hold::Enforced(plan) => {
                if let Some(why) = self.refusal() {
                    return Err(format!("This source cannot be trusted: {why}."));
                }
                // A native add-on is never on the list, wherever it lies: the
                // trust covers its bytes, but loading one is out of Node's
                // reach, so only a source declaring `addons` (held by its
                // whole folder) may.
                let files: Vec<(String, String)> = self
                    .set
                    .covered_files()
                    .filter(|(p, _)| !guard::is_native_addon(p))
                    .map(|(p, h)| (guard::plain_path(p), h.to_owned()))
                    .collect();
                let (url, hook, list) = guard::write_files(guard_dir, key, &files)?;
                guard::node_command(
                    plan,
                    &self.root,
                    &self.needs,
                    &settings_files,
                    &url,
                    &hook,
                    &list,
                )
            }
            guard::Hold::WholeFolder { .. } => Ok((
                program,
                args,
                vec![("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned())],
            )),
            guard::Hold::Runner => Ok((program, args, Vec::new())),
        }
    }

    /// How this source is held, as data the trust prompt words for a
    /// person ([`HoldSummary`]); `exact` is [`Self::hold_entry`].
    pub fn hold_summary(&self) -> HoldSummary {
        let needs: Vec<String> = self.needs.iter().map(guard::Need::text).collect();
        let writes: Vec<String> = self
            .needs
            .iter()
            .filter_map(|n| match n {
                guard::Need::FsWrite(rel) => Some(rel.clone()),
                _ => None,
            })
            .collect();
        let (kind, node_version, reads, why) = match &self.hold {
            guard::Hold::Enforced(plan) => (
                "node",
                Some(plan.version.clone()),
                plan.reads.iter().map(|p| guard::plain_path(p)).collect(),
                None,
            ),
            guard::Hold::WholeFolder { why } => ("folder", None, Vec::new(), Some(why.clone())),
            guard::Hold::Runner => ("runner", None, Vec::new(), None),
        };
        let mut tag = self.hold.tag();
        if let Some(f) = &self.folder {
            tag.push_str(&format!(" root {}", f.rel));
        }
        HoldSummary {
            kind: kind.to_owned(),
            tag,
            node_version,
            reads,
            writes,
            read_files: self.read_files(),
            workers: self.needs.contains(&guard::Need::Worker),
            folder: self.folder.as_ref().map(|f| f.rel.clone()),
            whole_folder: guard::plain_path(&self.root),
            why,
            needs,
            refusal: self.refusal(),
            exact: self.hold_entry(),
            skipped_build_output: self.skipped_build_output(),
            plain_http: Vec::new(),
            shipped: self.shipped.clone(),
        }
    }

    /// The credential broker services it declares it calls.
    pub fn services(&self) -> Vec<String> {
        self.needs
            .iter()
            .filter_map(|n| match n {
                guard::Need::Service(name) => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    /// The files outside its folder it declares it reads, as written.
    fn read_files(&self) -> Vec<String> {
        self.needs
            .iter()
            .filter_map(|n| match n {
                guard::Need::FsRead(file) => Some(file.clone()),
                _ => None,
            })
            .collect()
    }

    /// The build output folders the folder walk left out, relative to the
    /// project or workspace folder where they are inside it.
    pub fn skipped_build_output(&self) -> Vec<String> {
        let root_real = std::fs::canonicalize(&self.root).ok();
        self.set
            .build_output()
            .map(|(key, real)| {
                root_real
                    .as_deref()
                    .and_then(|r| real.strip_prefix(r).ok())
                    .map(|rel| {
                        rel.components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("/")
                    })
                    .unwrap_or_else(|| key.to_owned())
            })
            .collect()
    }

    /// The trust prompt's entry saying how this source is held and why.
    pub fn hold_entry(&self) -> String {
        let needs: Vec<String> = self.needs.iter().map(guard::Need::text).collect();
        let mut declared = if needs.is_empty() {
            "It declares no needs.".to_owned()
        } else {
            format!("It declares it needs: {}.", needs.join(", "))
        };
        if let Some(name) = &self.shipped {
            let label = shipped::find(name).map_or(name.as_str(), |s| s.label);
            declared.push_str(&format!(
                "\n    Its code is the app's own: the {label} source shipped with this app, \
                 checked file by file before each start. What you trust here is its settings."
            ));
        }
        let services = self.services();
        if !services.is_empty() {
            declared.push_str(&format!(
                "\n    It may call {} through the app's credential broker, under that \
                 service's rules: the app adds the token, which the source never receives.",
                services
                    .iter()
                    .map(|s| format!("the service {s}"))
                    .collect::<Vec<_>>()
                    .join(" and ")
            ));
        }
        match &self.hold {
            guard::Hold::Enforced(plan) => {
                let reads: Vec<String> = plan.reads.iter().map(|p| guard::plain_path(p)).collect();
                let mut may = Vec::new();
                if self.needs.contains(&guard::Need::Worker) {
                    may.push("start worker threads".to_owned());
                }
                for need in &self.needs {
                    if let guard::Need::FsWrite(rel) = need {
                        may.push(format!("write in {rel}"));
                    }
                }
                let may = if may.is_empty() {
                    "It cannot start programs or worker threads, load native add-ons or write files.".to_owned()
                } else {
                    format!(
                        "It cannot start programs or load native add-ons; it may {}.",
                        may.join(" and ")
                    )
                };
                let files: String = self
                    .read_files()
                    .iter()
                    .map(|f| format!(" and the file {f}"))
                    .collect();
                let to = match &self.folder {
                    Some(f) => format!(", to the folder {}", f.rel),
                    None => String::new(),
                };
                format!(
                    "How it is held: enforced by Node {}{to}.\n    It can read only inside {}{files}.\n    \
                     It loads only the files listed below as they are now, the installed packages \
                     it reaches included: a module that is not listed, or changed since, is \
                     refused when it loads.\n    {may}\n    {declared}",
                    plan.version,
                    reads.join(" and ")
                )
            }
            guard::Hold::WholeFolder { why } => {
                let (by, also) = match &self.folder {
                    Some(f) => (
                        format!(
                            "trusted by the folder {} ({})",
                            f.rel,
                            guard::plain_path(&f.path)
                        ),
                        ", and for Node the files its script imports from elsewhere in the \
                         project folder; a change anywhere else in the project does not ask",
                    ),
                    None => (
                        format!(
                            "trusted by its whole folder, {}",
                            guard::plain_path(&self.root)
                        ),
                        "",
                    ),
                };
                let over = match self.refusal() {
                    Some(r) => format!("\n    It cannot be trusted: {r}."),
                    None => String::new(),
                };
                let skipped = self.skipped_build_output();
                let build = if skipped.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n    Build output left out (rebuilt from the files that are \
                         covered, so a build does not ask again): {}.",
                        skipped.join(", ")
                    )
                };
                format!(
                    "How it is held: {by}.\n    The app cannot hold it to the files it was \
                     trusted with: {why}.\n    So every file in that folder is part of the trust \
                     (not .git or .work, nor a Cargo target folder beside its Cargo.toml, and of \
                     node_modules only the installed packages its script reaches){also}, and any \
                     change there asks again.{build}\n    Programs it starts from outside this \
                     folder are not covered by this trust.{over}\n    {declared}"
                )
            }
            guard::Hold::Runner => format!(
                "How it is held: it is the app's stack runner; what it runs on its own is held \
                 by its stack definition's trust.\n    {declared}"
            ),
        }
    }
}

/// The program a launch runs: a path as written (against `cwd`), else the
/// first match on `PATH`.
fn resolve_launch_program(cwd: &Path, program: &str) -> Option<PathBuf> {
    let named = Path::new(program);
    if named.components().count() > 1 || named.is_absolute() {
        let p = if named.is_absolute() {
            named.to_path_buf()
        } else {
            cwd.join(named)
        };
        p.is_file().then_some(p)
    } else {
        crate::run_as::resolve_program(program)
    }
}

/// The Node a shipped source would run on (`program` as its command names
/// it, from `cwd`), and its version; or why it cannot, saying what to
/// install.
pub fn shipped_node(cwd: &Path, program: &str) -> Result<String, String> {
    let found = resolve_launch_program(cwd, program.trim_matches(['"', '\'']));
    let version = found.as_deref().and_then(guard::node_guard_version);
    match shipped::node_problem(found.as_deref(), version.as_deref()) {
        Some(problem) => Err(problem),
        None => Ok(version.unwrap_or_default()),
    }
}

/// The script argument: the first word after the program naming an
/// existing file, its index, and the file.
fn script_of(cwd: &Path, words: &[String]) -> Option<(usize, PathBuf)> {
    words.iter().enumerate().skip(1).find_map(|(i, word)| {
        let word = word.trim_matches(['"', '\'']);
        if word.is_empty() || word.starts_with('-') {
            return None;
        }
        let p = Path::new(word);
        let p = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        p.is_file().then_some((i, p))
    })
}

/// How a source launched as `words` from `cwd` is held (see [`guard`]).
fn decide_hold(
    root: &Path,
    cwd: &Path,
    words: &[String],
    command: &SourceCommand,
    needs: &[guard::Need],
) -> guard::Hold {
    let whole = |why: &str| guard::Hold::WholeFolder {
        why: why.to_owned(),
    };
    let Some(program) = words.first().map(|w| w.trim_matches(['"', '\''])) else {
        return whole("it names no program");
    };
    let resolved = resolve_launch_program(cwd, program);
    let runner_program = Path::new(program.rsplit(['/', '\\']).next().unwrap_or(program))
        .file_stem()
        .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("chappa-stack"));
    if command.runner && runner_program {
        return guard::Hold::Runner;
    }
    let Some(resolved) = resolved.filter(|p| guard::is_node(p)) else {
        return whole("its program is not Node");
    };
    if needs.contains(&guard::Need::ChildProcess) {
        return whole("it declares child_process, and Node cannot hold the programs it starts");
    }
    if needs.contains(&guard::Need::Addons) {
        return whole("it declares addons, and Node cannot hold what a native add-on does");
    }
    if !command.direct {
        return whole("its command line goes through the shell");
    }
    let Some((index, script)) = script_of(cwd, words) else {
        return whole("it names no script file");
    };
    if index != 1 {
        return whole("its command passes options to Node before the script");
    }
    let is_module = script
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["js", "mjs", "cjs"].contains(&e.to_ascii_lowercase().as_str()));
    if !is_module {
        return whole("its script is not a JavaScript file");
    }
    let Some(version) = guard::node_guard_version(&resolved) else {
        return whole(&format!(
            "the Node at {} has no permission model with load hooks (Node 22.15 or later has)",
            resolved.display()
        ));
    };
    // Each folder by its real path and as it was named: Node checks a read
    // against the path it is given, and a folder reached through a link
    // (a temporary folder on macOS) is named both ways.
    let mut reads = Vec::new();
    let root_real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    reads.push(root_real.clone());
    if root.is_absolute() && root != root_real {
        reads.push(root.to_path_buf());
    }
    if let Some(dir) = script.parent() {
        if let Ok(real) = std::fs::canonicalize(dir) {
            if !real.starts_with(&root_real) {
                reads.push(real.clone());
                if dir.is_absolute() && dir != real {
                    reads.push(dir.to_path_buf());
                }
            }
        }
    }
    guard::Hold::Enforced(guard::NodePlan {
        program: resolved,
        version,
        // By its real path: every module URL then names the files as the
        // trust lists them (no 8.3 short names on Windows), and Node's own
        // walk to the script stays inside the folders it may read (a
        // temporary folder reached through `/var` on macOS).
        script_word: std::fs::canonicalize(&script)
            .map(|p| guard::plain_path(&p))
            .unwrap_or_else(|_| words[1].clone()),
        rest: words[2..].to_vec(),
        reads,
    })
}

/// The file a source's command runs, for checking that a declared trust
/// folder holds it: its script argument, else its program when the command
/// names that by a path (a script run directly).
fn script_file(cwd: &Path, words: &[String]) -> Option<PathBuf> {
    if let Some((_, p)) = script_of(cwd, words) {
        return Some(p);
    }
    let program = words.first()?.trim_matches(['"', '\'']);
    let named = Path::new(program);
    if named.components().count() > 1 || named.is_absolute() {
        return resolve_launch_program(cwd, program);
    }
    None
}

/// See [`LaunchContent`].
fn launch_content_set(
    root: &Path,
    folder: Option<&guard::TrustFolder>,
    cwd: &Path,
    words: &[String],
    hold: &guard::Hold,
) -> ContentSet {
    let mut set = ContentSet::new();
    let Some(program) = words.first().map(|w| w.trim_matches(['"', '\''])) else {
        return set;
    };
    match resolve_launch_program(cwd, program) {
        Some(p) => set.insert_state(&format!("program {}", p.display()), program_state(&p)),
        None => set.insert_state(&format!("program {program}"), FileState::Missing),
    }
    let script = script_of(cwd, words).map(|(_, p)| p);
    if let (Some(f), true) = (folder, hold.is_whole_folder()) {
        // Only the declared folder, which holds the script (checked when it
        // was read); for Node, what its script imports from elsewhere in
        // the project and the installed packages it reaches are covered by
        // their bytes too, so code it loads from outside the folder still
        // asks again when it changes.
        let prefix = format!("{}{}", f.path.display(), std::path::MAIN_SEPARATOR);
        set.add_folder(&prefix, &f.path);
        let node = resolve_launch_program(cwd, program).is_some_and(|p| guard::is_node(&p));
        if let (true, Some(p)) = (node, script.as_deref()) {
            set.add_script_imports(root, p, &prefix, &f.path);
        }
        return set;
    }
    if hold.is_whole_folder() {
        let prefix = format!("{}{}", root.display(), std::path::MAIN_SEPARATOR);
        set.add_folder(&prefix, root);
        let root_real = std::fs::canonicalize(root).ok();
        let outside = script
            .as_deref()
            .and_then(Path::parent)
            .and_then(|d| std::fs::canonicalize(d).ok())
            .filter(|d| root_real.as_deref().is_none_or(|r| !d.starts_with(r)));
        if let Some(dir) = outside {
            let prefix = format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR);
            set.add_folder(&prefix, &dir);
        }
        // The folder walk skips `node_modules`, so for Node the installed
        // packages its script reaches are added by the same scan an
        // enforced source gets: an install that changes them asks again.
        let node = resolve_launch_program(cwd, program).is_some_and(|p| guard::is_node(&p));
        if let (true, Some(p)) = (node, script.as_deref()) {
            set.add_script_packages(root, p, &prefix, root);
        }
        return set;
    }
    // Enforced: a declared folder bounds what is followed as it bounds
    // what the source may read.
    let scope = folder.map_or(root, |f| f.path.as_path());
    if let Some(p) = script {
        if let Some(dir) = p.parent() {
            let prefix = format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR);
            set.add_tree(&prefix, dir);
            set.add_script_imports(scope, &p, &prefix, dir);
        }
    }
    set
}

/// What a whole-folder source's watch looks at, relative to its project or
/// workspace folder: everything, or with a declared trust folder that
/// folder and each covered file outside it (what its script imports from
/// elsewhere; the installed packages it reaches are added by the watch).
/// A change anywhere else in the project is not part of its trust, so it
/// does not even re-read.
fn watched_patterns(content: &LaunchContent) -> Vec<String> {
    use project_model::watcher::escape_glob;
    let Some(folder) = &content.folder else {
        return vec!["**".to_owned()];
    };
    let glob_of = |rel: &Path| {
        rel.components()
            .map(|c| escape_glob(&c.as_os_str().to_string_lossy()))
            .collect::<Vec<_>>()
            .join("/")
    };
    let mut out = vec![format!("{}/**", glob_of(Path::new(&folder.rel)))];
    let Ok(root_real) = std::fs::canonicalize(&content.root) else {
        return out;
    };
    for (path, _) in content.set.covered_files() {
        if path.starts_with(&folder.real) {
            continue;
        }
        let Ok(rel) = path.strip_prefix(&root_real) else {
            continue;
        };
        if rel.components().any(|c| c.as_os_str() == "node_modules") {
            continue;
        }
        out.push(glob_of(rel));
    }
    out
}

/// Why a whole-folder source stopped being trusted while it ran.
fn folder_changed_text() -> String {
    "a file in the folder it is trusted by changed while it ran; restart it to review what it runs now"
        .to_owned()
}

/// A program's state by its bytes, hashed once per path, length and
/// modification time for the life of the app: a source restarts often and
/// its program (an interpreter) can be large.
fn program_state(path: &Path) -> FileState {
    type Key = (PathBuf, u64, Option<std::time::SystemTime>);
    static SEEN: std::sync::OnceLock<Mutex<BTreeMap<Key, FileState>>> = std::sync::OnceLock::new();
    let Ok(meta) = std::fs::metadata(path) else {
        return FileState::Missing;
    };
    let key: Key = (path.to_path_buf(), meta.len(), meta.modified().ok());
    let seen = SEEN.get_or_init(Default::default);
    if let Some(s) = seen.lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
        return s.clone();
    }
    let state = match stack_core::content_trust::hash_file(path) {
        Ok((sha256, bytes)) => FileState::File { sha256, bytes },
        Err(_) => FileState::Missing,
    };
    seen.lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, state.clone());
    state
}

/// The trust dialog's summary of `manifest` as `state` runs it: what the
/// manifest declares, the files it runs (changed ones first, against what
/// was kept when it was last trusted; count and list), and `hash`, the one
/// [`SourceState::trust_hash_of`] gave.
fn summary_of(
    state: &SourceState,
    manifest: &Manifest,
    hash: String,
    previous: crate::trust_prompt::Previous<manifest::SourceContent>,
) -> TrustSummary {
    let mut summary = trust_summary(manifest);
    summary.hash = hash;
    summary.previous = previous;
    if let Some(c) = &state.launch_content {
        let (kept, copies) = match &state.origin {
            Origin::Launched { project_path, .. } => {
                let record = content_record(&state.key);
                let kept: Option<stack_core::content_trust::ContentManifest> =
                    stack_core::gate_store::for_dir(project_path)
                        .ok()
                        .and_then(|g| {
                            g.read(stack_core::gate_store::Scope::Project, &record)
                                .ok()
                                .flatten()
                        });
                (
                    kept,
                    stack_core::content_diff::kept_copies(project_path, &record),
                )
            }
            Origin::Attached { .. } => (None, None),
        };
        summary.files = c
            .set
            .summary("The files it runs", true, kept.as_ref(), copies.as_ref())
            .into_iter()
            .collect();
        let mut hold = c.hold_summary();
        let project = match &state.origin {
            Origin::Launched { project_id, .. } => *project_id,
            Origin::Attached { .. } => None,
        };
        hold.plain_http = plain_http_services(project, &c.services());
        summary.hold = Some(hold);
    }
    summary
}

/// Of `services`, those whose base is plain http to the person's network,
/// as `service host:port` (see [`HoldSummary::plain_http`]).
fn plain_http_services(project: Option<u32>, services: &[String]) -> Vec<String> {
    let Some(broker) = crate::broker_app::installed() else {
        return Vec::new();
    };
    services
        .iter()
        .filter_map(|name| {
            let base = broker.service_info(project, name)?.base?;
            broker::http::network_key_of(&base).map(|host| format!("{name} {host}"))
        })
        .collect()
}

/// The gate-store record name of a source's files as trusted (kept to say
/// what changed at the next prompt; it decides nothing).
fn content_record(key: &str) -> String {
    let digest = project_model::hash::content_hash(key.as_bytes());
    format!("source-content-{}", &digest[..32])
}

/// The last payload per panel path, most recently fetched last, at most
/// [`PANEL_CACHE_CAP`] of them.
#[derive(Debug, Default)]
struct PanelCache {
    pages: Vec<(String, Value)>,
}

impl PanelCache {
    fn put(&mut self, path: &str, payload: Value) {
        self.pages.retain(|(p, _)| p != path);
        self.pages.push((path.to_owned(), payload));
        while self.pages.len() > PANEL_CACHE_CAP {
            self.pages.remove(0);
        }
    }

    fn get(&self, path: &str) -> Option<&Value> {
        self.pages.iter().find(|(p, _)| p == path).map(|(_, v)| v)
    }

    fn clear(&mut self) {
        self.pages.clear();
    }
}

struct Inner {
    store: Option<SourceStore>,
    /// Each source's last data-safety verdict, on disk.
    verdicts: Option<VerdictStore>,
    /// Owner rows waiting to be sent to the overlay sources that add to them.
    owner_queue: PushQueue,
    sources: BTreeMap<String, SourceState>,
    emitter: Arc<dyn SourcesEmitter>,
    shutting_down: bool,
    /// [`READY_TIMEOUT`], shorter in tests.
    ready_timeout: Duration,
    /// The question each preview action was last shown with, by
    /// [`preview_slot`]: the confirmed call runs with exactly that, once.
    previews: BTreeMap<String, (std::time::Instant, actions::Preview)>,
    /// The folders a launched stack runner serves now, by canonical path:
    /// the source key of the runner and who it is, for messages (see
    /// [`Sources::claim_stack_folder`]).
    served: BTreeMap<PathBuf, (String, String)>,
    /// The app's own notices (no source, no view of their own).
    app_notices: NoticeSet,
    /// Who hears each fresh Work or PRs payload of a trusted source.
    payload_listener: Option<PayloadListener>,
}

/// A fresh Work or PRs payload of a trusted source, as a listener hears it.
#[derive(Debug, Clone)]
pub struct Heard {
    pub source_id: String,
    /// The id the source's manifest gives itself.
    pub manifest_id: String,
    pub view: String,
    pub payload: Value,
    /// The item fields its trusted manifest declares.
    pub fields: automation::source_fields::Declared,
}

/// Called outside every lock of the sources, on the source's poll thread.
pub type PayloadListener = Arc<dyn Fn(&Heard) + Send + Sync>;

/// The managed state. Cheap to clone (an `Arc`); worker threads hold one.
#[derive(Clone)]
pub struct Sources {
    inner: Arc<(Mutex<Inner>, Condvar)>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(Inner {
                    store: None,
                    verdicts: None,
                    owner_queue: PushQueue::default(),
                    sources: BTreeMap::new(),
                    emitter: Arc::new(NullEmitter),
                    shutting_down: false,
                    ready_timeout: READY_TIMEOUT,
                    previews: BTreeMap::new(),
                    served: BTreeMap::new(),
                    app_notices: NoticeSet::default(),
                    payload_listener: None,
                }),
                Condvar::new(),
            )),
        }
    }
}

/// What a launched source receives: in its environment, and for the stack
/// runner over an inherited pipe.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchEnv {
    pub addr: String,
    pub token: String,
    /// The app's own loopback ports (its control surface and every
    /// source's listener): the source must not hand them on.
    pub reserved_ports: Vec<u16>,
    /// The stack runner's key for the person's proofs (see
    /// `person_gate::proof`). With one, the token travels with it over the
    /// inherited pipe ([`LaunchEnv::handoff`]) and never in the environment.
    pub proof_key: Option<[u8; 32]>,
}

impl std::fmt::Debug for LaunchEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchEnv")
            .field("addr", &self.addr)
            .field("reserved_ports", &self.reserved_ports)
            .field("runner", &self.proof_key.is_some())
            .finish_non_exhaustive()
    }
}

impl LaunchEnv {
    /// The secrets the stack runner reads from its inherited pipe: the token
    /// and the proof key. `None` for any other source.
    pub fn handoff(&self) -> Option<term_core::pty::Handoff> {
        let key = self.proof_key.as_ref()?;
        let secrets = person_gate::proof::LaunchSecrets {
            token: self.token.clone(),
            proof_key: person_gate::hex(key),
        };
        Some(term_core::pty::Handoff(
            serde_json::to_vec(&secrets).expect("launch secrets serialize"),
        ))
    }

    /// The variables, ready to extend a spawn spec's env with: the address,
    /// the token (only for a source that is not handed it over a pipe), and
    /// the reserved ports when there are any.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![(identity::ADDR_ENV.to_owned(), self.addr.clone())];
        if self.proof_key.is_none() {
            env.push((identity::TOKEN_ENV.to_owned(), self.token.clone()));
        }
        if !self.reserved_ports.is_empty() {
            let ports: Vec<String> = self.reserved_ports.iter().map(u16::to_string).collect();
            env.push((
                stack_core::child_env::RESERVED_PORTS_ENV.to_owned(),
                ports.join(","),
            ));
        }
        env
    }
}

/// The loopback ports this app owns: its control surface (the fixed port,
/// and the one it actually bound) and the address of every source it
/// knows, plus `own` (the one being handed out).
/// The ports of a `gatewayPorts` answer when it names `instance`; none
/// otherwise (an answer without an instance is another instance's as far
/// as a stack job knows).
pub fn instance_ports(answer: &Value, instance: &str) -> Vec<u16> {
    if answer["instance"].as_str() != Some(instance) {
        return Vec::new();
    }
    answer["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_u64())
        .filter_map(|p| u16::try_from(p).ok())
        .collect()
}

fn reserved_ports(inner: &Inner, own: u16) -> Vec<u16> {
    let mut ports = std::collections::BTreeSet::from([own]);
    if let Some(fixed) = crate::control_http::BIND
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
    {
        ports.insert(fixed);
    }
    let bound = crate::control_http::BOUND_PORT.load(std::sync::atomic::Ordering::Relaxed);
    if bound != 0 {
        ports.insert(bound);
    }
    let link = broker_link::bound_port();
    if link != 0 {
        ports.insert(link);
    }
    for state in inner.sources.values() {
        if let Some(port) = state
            .origin
            .addr()
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
        {
            ports.insert(port);
        }
    }
    ports.into_iter().collect()
}

impl Sources {
    /// Called once from setup: the store at `<app-config>/sources.json`, the
    /// app as the event sink, and every attached source starts connecting.
    pub fn init(&self, app: &AppHandle, config_dir: PathBuf) {
        self.init_with(
            SourceStore::new(config_dir.join(store::FILE_NAME)),
            Arc::new(AppSourcesEmitter(app.clone())),
        );
    }

    /// Tests and headless services: an explicit store and emitter.
    pub fn init_with(&self, store: SourceStore, emitter: Arc<dyn SourcesEmitter>) {
        let attached: Vec<AttachedSource> = store.attached().to_vec();
        {
            let mut inner = self.lock();
            inner.verdicts = Some(VerdictStore::beside(store.path()));
            inner.store = Some(store);
            inner.emitter = emitter;
        }
        for source in attached {
            if let Err(e) = self.start_attached(source) {
                log::warn!("[sources] attached source not started: {e}");
            }
        }
    }

    /// Hear every fresh Work and PRs payload of a trusted source from now
    /// on.
    pub fn set_payload_listener(&self, listener: PayloadListener) {
        self.lock().payload_listener = Some(listener);
    }

    /// The `view` row `key` that the trusted source `source_id` itself
    /// lists (a work item that adds to no other source's, or a pull
    /// request by `forge:repo:number`), as last received, with the id its
    /// manifest gives itself.
    pub fn owned_item(
        &self,
        source_id: &str,
        view: &str,
        key: &str,
    ) -> Result<(String, Value), String> {
        let inner = self.lock();
        let state = Self::trusted_state(&inner, source_id)?;
        let manifest = state.manifest.as_ref().expect("trusted implies a manifest");
        let payload = state
            .views
            .get(view)
            .and_then(|v| v.payload.as_ref())
            .ok_or_else(|| format!("source {} has no `{view}` view yet", state.id))?;
        let row = actions::owned_row(payload, view, key)
            .ok_or_else(|| format!("source {} lists no `{key}` of its own", state.id))?;
        Ok((manifest.id.clone(), row.clone()))
    }

    /// The item fields the trusted source `source_id` declares (none when
    /// it is not trusted).
    pub fn fields_of(&self, source_id: &str) -> automation::source_fields::Declared {
        let inner = self.lock();
        Self::trusted_state(&inner, source_id)
            .ok()
            .and_then(|s| s.manifest.as_ref())
            .map(|m| m.fields.clone())
            .unwrap_or_default()
    }

    /// What the trusted sources whose manifest id is `manifest_id` declare,
    /// for checking an automation bound to that id. `None` when none is
    /// trusted, or when two of them declare differently: an automation is
    /// checked against one meaning of each field, or refused.
    pub fn declared_fields(
        &self,
        manifest_id: &str,
    ) -> Option<automation::source_fields::Declared> {
        let inner = self.lock();
        let mut found: Option<&automation::source_fields::Declared> = None;
        for state in inner.sources.values().filter(|s| s.trusted) {
            let Some(m) = state.manifest.as_ref().filter(|m| m.id == manifest_id) else {
                continue;
            };
            match found {
                None => found = Some(&m.fields),
                Some(f) if *f == m.fields => {}
                Some(_) => return None,
            }
        }
        found.cloned()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        match self.inner.0.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn notify(&self) {
        self.inner.1.notify_all();
    }

    fn emit(&self, payload: Value) {
        let emitter = self.lock().emitter.clone();
        emitter.emit(payload);
    }

    fn emit_sources(&self) {
        self.emit(json!({"event": "sources"}));
    }

    fn emit_notices(&self) {
        self.emit(json!({"event": "notices"}));
    }

    // ---- notices -------------------------------------------------------------------

    /// Every active notice: each trusted source's, then the app's own. A
    /// source that is not trusted (never was, was refused, or the content it
    /// runs changed since) lists none, whatever it answered before; its
    /// notices are back, without a second toast, once it is trusted again.
    /// Each names its source the way the rest of the app does.
    pub fn notices(&self) -> Vec<NoticeDto> {
        let inner = self.lock();
        let labels = shown_labels(&inner);
        let mut out = Vec::new();
        for state in inner.sources.values() {
            if !state.trusted || state.folder_changed || state.manifest.is_none() {
                continue;
            }
            let label = labels
                .get(&state.id)
                .cloned()
                .unwrap_or_else(|| raw_label(state).to_owned());
            out.extend(
                state
                    .notices
                    .dtos(Some((state.id.as_str(), label.as_str()))),
            );
        }
        out.extend(inner.app_notices.dtos(None));
        out
    }

    /// Post or update one of the app's own notices: `{id, level, title,
    /// detail?}`, read by the same rules as a source's (plain text, capped;
    /// no action). Shown once, again when its content changes.
    pub fn post_app_notice(&self, notice: &Value) -> Result<(), String> {
        let changed = self.lock().app_notices.post(notice, epoch_ms())?;
        if changed {
            self.emit_notices();
        }
        Ok(())
    }

    /// Withdraw one of the app's own notices (its toast and tray entry
    /// clear). Nothing happens when it is not posted.
    pub fn withdraw_app_notice(&self, id: &str) {
        if self.lock().app_notices.withdraw(id) {
            self.emit_notices();
        }
    }

    /// App exit: every worker ends at its next step; nothing is polled again.
    pub fn shutdown(&self) {
        {
            let mut inner = self.lock();
            inner.shutting_down = true;
            for state in inner.sources.values_mut() {
                state.generation += 1;
            }
        }
        self.notify();
    }

    // ---- launched sources (driven by projects.rs) --------------------------

    /// Before a `source:` command spawns: a free loopback port and a fresh
    /// token for THIS launch. A source that was launched before keeps its
    /// cached payloads but gets a new address and token (the old worker, if
    /// any, ends), and proves itself again before anything is polled. The
    /// stack runner (`runner`) also gets a fresh key for the person's proofs
    /// on its gated actions, handed over with its token on an inherited
    /// pipe.
    pub fn prepare_launch(
        &self,
        project_id: u32,
        project_path: &Path,
        command: &str,
        runner: bool,
    ) -> Result<LaunchEnv, String> {
        self.prepare(Some(project_id), project_path, command, runner)
    }

    /// [`Sources::prepare_launch`] for a command of the workspace file at
    /// `file` (its canonical path): a source of no project, connected the
    /// same way (address and token from the app, no attach step), whose
    /// jobs open in the workspace records. Its record key is the file path
    /// and the command name, so it is never confused with a project's.
    pub fn prepare_workspace_launch(
        &self,
        file: &Path,
        command: &str,
        runner: bool,
    ) -> Result<LaunchEnv, String> {
        self.prepare(None, file, command, runner)
    }

    fn prepare(
        &self,
        project_id: Option<u32>,
        project_path: &Path,
        command: &str,
        runner: bool,
    ) -> Result<LaunchEnv, String> {
        let token = identity::new_token_hex()?;
        let proof_key = if runner {
            Some(person_gate::proof::new_launch_key().map_err(|e| e.to_string())?)
        } else {
            None
        };
        let key = SourceStore::launched_key(project_path, command);
        let reserved;
        let addr;
        {
            let mut inner = self.lock();
            // Picked under the lock, so a source prepared at the same time
            // sees this one's address before it picks its own.
            let port = launch_port(&reserved_ports(&inner, 0))?;
            addr = format!("127.0.0.1:{port}");
            reserved = reserved_ports(&inner, port);
            let origin = Origin::Launched {
                project_id,
                project_path: project_path.to_path_buf(),
                command: command.to_owned(),
                addr: addr.clone(),
                token: token.clone(),
                term_id: None,
                proof_key,
            };
            let state = inner
                .sources
                .entry(key.clone())
                .or_insert_with(|| fresh_state(&key, origin.clone()));
            state.generation += 1;
            state.origin = origin;
            state.status = SourceStatus::Starting;
            state.waiting_since_ms = Some(epoch_ms());
            let previous_error = state.last_error.take();
            state.trusted = false;
            // The error of a failed start stays up while its one more start
            // runs, so the person sees why it is starting again.
            if state.retry_pending {
                state.last_error = previous_error;
            }
            state.retried = std::mem::take(&mut state.retry_pending);
            state.answered = false;
            state.link_secret = None;
            state.started_at = Some(Instant::now());
            state.owner_sent.clear();
            // What this launch runs is read for it (`set_launch_content`).
            state.launch_content = None;
            state.folder_changed = false;
            state.folder_watch = None;
            for view in state.views.values_mut() {
                view.refreshing = false;
                view.failures = 0;
                view.next_due_ms = 0;
            }
            // Running again, so declared again: its record is an ordinary one.
            let id = state.id.clone();
            if let Some(verdicts) = inner.verdicts.as_mut() {
                if let Err(e) = verdicts.set_undeclared(&id, None) {
                    log::warn!("[data-safety] cannot update the record of {id}: {e}");
                }
            }
        }
        self.notify();
        self.emit_sources();
        Ok(LaunchEnv {
            addr,
            token,
            reserved_ports: reserved,
            proof_key,
        })
    }

    /// How long a launched source whose process runs may take to answer its
    /// identity check ([`READY_TIMEOUT`] unless set). For launches from now on.
    pub fn set_ready_timeout(&self, bound: Duration) {
        self.lock().ready_timeout = bound;
    }

    /// The spawn succeeded: remember the terminal and start proving identity.
    pub fn launched(&self, project_path: &Path, command: &str, term_id: u32) {
        let key = SourceStore::launched_key(project_path, command);
        let generation = {
            let mut inner = self.lock();
            let Some(state) = inner.sources.get_mut(&key) else {
                return;
            };
            if let Origin::Launched { term_id: slot, .. } = &mut state.origin {
                *slot = Some(term_id);
            }
            state.generation
        };
        self.spawn_worker(key, generation);
    }

    /// Where a launched source works: its `--project` folder, else the
    /// command's working folder (see [`launch_folder_of`]). Data safety
    /// covers it for a stack source that has not answered yet.
    pub fn set_launch_folder(&self, project_path: &Path, command: &str, folder: PathBuf) {
        let key = SourceStore::launched_key(project_path, command);
        if let Some(state) = self.lock().sources.get_mut(&key) {
            state.launch_folder = Some(folder);
        }
    }

    /// What this launch of a source runs, read just before it spawns (see
    /// [`LaunchContent`]): its trust hash covers it, so a source whose
    /// script or program changed since it was trusted comes up needing
    /// review.
    pub fn set_launch_content(&self, project_path: &Path, command: &str, content: LaunchContent) {
        let key = SourceStore::launched_key(project_path, command);
        let whole = content.hold.is_whole_folder().then(|| {
            let packages: Vec<PathBuf> = content
                .set
                .packages()
                .flat_map(|(_, p)| p.dirs.iter().cloned())
                .collect();
            let build: Vec<PathBuf> = content
                .set
                .build_output()
                .map(|(_, p)| p.to_path_buf())
                .collect();
            (
                content.root.clone(),
                watched_patterns(&content),
                packages,
                build,
            )
        });
        let generation = {
            let mut inner = self.lock();
            let Some(state) = inner.sources.get_mut(&key) else {
                return;
            };
            state.launch_content = Some(content);
            state.folder_changed = false;
            state.folder_watch = None;
            state.generation
        };
        if let Some((root, patterns, packages, build)) = whole {
            self.watch_folder(key, generation, root, &patterns, &packages, &build);
        }
    }

    /// The source guard's files (the load hook and each source's list of
    /// trusted files): in the app's own folder beside the sources store,
    /// never inside a project, so nothing a source can write reaches them.
    pub fn guard_dir(&self) -> Option<PathBuf> {
        let inner = self.lock();
        let store = inner.store.as_ref()?;
        Some(store.path().parent()?.join("source-guard"))
    }

    /// Just before a `source:` command spawns: read what it runs, decide how
    /// it is held (see [`guard`]), turn `spec` into the guarded launch, and
    /// keep what it runs for its trust. An error (a malformed `needs`, a
    /// declared `root:` that does not check out, the
    /// guard's files not writable, content over the caps for an enforced
    /// source) starts nothing.
    pub fn guard_launch(
        &self,
        project_path: &Path,
        command: &str,
        root: &Path,
        source: &SourceCommand,
        spec: &mut term_core::pty::PtySpec,
    ) -> Result<(), String> {
        let cwd = spec.cwd.clone().unwrap_or_else(|| root.to_path_buf());
        let dir = self
            .guard_dir()
            .ok_or_else(|| "sources store not initialized".to_owned())?;
        // A shipped source runs the app's own copy of its files: written
        // (back) now, added as the script, and checked by content below.
        let mut source = source.clone();
        if let Some(name) = source.shipped.clone() {
            let found = shipped::find(&name)?;
            shipped::check_command(&source.words)?;
            if source.root.is_some() {
                return Err(
                    "source root: a shipped source is trusted by its own folder; leave `root` out"
                        .to_owned(),
                );
            }
            shipped_node(&cwd, &source.words[0])?;
            let base = dir
                .parent()
                .map(|p| p.join("shipped-sources"))
                .ok_or_else(|| "sources store not initialized".to_owned())?;
            let script = shipped::materialize(&base, found)?;
            let script = script.to_string_lossy().into_owned();
            source.words.push(script.clone());
            source.direct = true;
            spec.args = vec![script];
            source.shipped_at = Some((base.clone(), shipped::folder_of(&base, found)));
        }
        let source = &source;
        let content = LaunchContent::read(root, &cwd, source)?;
        if source.shipped.is_some() && content.shipped.is_none() {
            return Err(
                "This source is not started: what it would run is not exactly the files shipped \
                 with this app"
                    .to_owned(),
            );
        }
        let key = SourceStore::launched_key(project_path, command);
        let (program, args, env) =
            content.guarded_command(&dir, &key, spec.command.clone(), spec.args.clone())?;
        // A source that calls broker services gets the app's link and a
        // secret of this launch's own: the services' tokens stay here.
        let link = if content.services().is_empty() {
            None
        } else {
            let addr = broker_link::address(self)
                .map_err(|e| format!("source needs: {e}; nothing was started"))?;
            Some((addr, identity::new_token_hex()?))
        };
        spec.command = program;
        spec.args = args;
        spec.env.extend(env);
        if let Some((addr, secret)) = &link {
            spec.env.extend(broker_link::env(addr, secret));
        }
        if let Some(state) = self.lock().sources.get_mut(&key) {
            state.link_secret = link.map(|(_, secret)| secret);
        }
        // What it runs as the trust shows it (never the env: it holds the
        // token), so a start that fails can be read next to its exit.
        log::info!(
            "[sources] {key}: starting {:?} in {}",
            source.words,
            cwd.display()
        );
        self.set_launch_content(project_path, command, content);
        Ok(())
    }

    /// The launched source whose link secret `bearer` is, as the broker link
    /// serves it: who its calls are made as, the services its launch
    /// declares, and whether the person trusts it as it runs now (its
    /// manifest and what it runs, the declaration included). A secret of an
    /// earlier launch, or of none, finds nothing.
    pub fn link_caller(&self, bearer: &str) -> Option<broker::source_link::Caller> {
        let inner = self.lock();
        let labels = shown_labels(&inner);
        let state = inner.sources.values().find(|s| {
            s.link_secret.as_deref().is_some_and(|secret| {
                identity::constant_time_eq(secret.as_bytes(), bearer.as_bytes())
            })
        })?;
        let Origin::Launched {
            project_id,
            command,
            ..
        } = &state.origin
        else {
            return None;
        };
        let content = state.launch_content.as_ref()?;
        let label = labels
            .get(&state.id)
            .cloned()
            .unwrap_or_else(|| raw_label(state).to_owned());
        Some(broker::source_link::Caller {
            actor: broker::engine::Actor {
                kind: "source",
                label: format!("source {label} ({command})"),
                process_id: None,
                project: *project_id,
            },
            services: content.services(),
            trusted: state.trusted && !state.folder_changed && state.manifest.is_some(),
            reason: None,
        })
    }

    /// A source trusted by its whole folder: any change there, while it
    /// runs, makes it untrusted (nothing more is polled) until it is
    /// relaunched and its new content reviewed. Only a change of what the
    /// trust covers counts: a file under `node_modules` only in one of the
    /// installed packages it reaches (`packages`, each folder as found and by
    /// its real path), so an install elsewhere there re-reads nothing; and
    /// for a declared trust folder only what `patterns` names (see
    /// [`watched_patterns`]).
    fn watch_folder(
        &self,
        key: String,
        generation: u64,
        root: PathBuf,
        patterns: &[String],
        packages: &[PathBuf],
        build_output: &[PathBuf],
    ) {
        use project_model::watcher::{escape_glob, ChangeMatcher, RestartWatcher};
        let root_real = std::fs::canonicalize(&root).ok();
        let globs = |dirs: &[PathBuf]| -> Vec<String> {
            dirs.iter()
                .filter_map(|dir| {
                    dir.strip_prefix(&root)
                        .ok()
                        .or_else(|| root_real.as_deref().and_then(|r| dir.strip_prefix(r).ok()))
                })
                .map(|rel| {
                    let parts: Vec<String> = rel
                        .components()
                        .map(|c| escape_glob(&c.as_os_str().to_string_lossy()))
                        .collect();
                    format!("{}/**", parts.join("/"))
                })
                .collect()
        };
        let reached = globs(packages);
        let mut patterns = patterns.to_vec();
        patterns.extend(reached.iter().cloned());
        // Build output left out of the trust: a build writing there is not a
        // change to read the folder again for.
        let mut skip = vec!["**/node_modules/**".to_owned()];
        skip.extend(globs(build_output));
        let matcher = ChangeMatcher::new(root.clone(), &patterns).skipping(&skip, &reached);
        let (watcher, rx) = match RestartWatcher::start(root, matcher) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("[sources] {key}: its folder is not watched: {e}");
                return;
            }
        };
        {
            let mut inner = self.lock();
            match inner.sources.get_mut(&key) {
                Some(state) if !state.cancelled(generation) => state.folder_watch = Some(watcher),
                _ => return,
            }
        }
        let sources = self.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("source folder {key}"))
            .spawn(move || {
                while rx.recv().is_ok() {
                    if sources.folder_moved_on(&key, generation) {
                        return;
                    }
                }
            });
        if let Err(e) = spawned {
            log::warn!("[sources] cannot watch a source's folder: {e}");
        }
    }

    /// One change burst in a whole-folder source's folder: read it again
    /// and, when it is no longer what was launched, stop trusting the
    /// source. True when the watch is over (relaunched, gone, or done).
    fn folder_moved_on(&self, key: &str, generation: u64) -> bool {
        let content = match self.lock().sources.get(key) {
            Some(s) if !s.cancelled(generation) && !s.folder_changed => s.launch_content.clone(),
            _ => return true,
        };
        let Some(content) = content else {
            return true;
        };
        if content.reread() == content.set {
            return false;
        }
        {
            let mut inner = self.lock();
            let Some(state) = inner.sources.get_mut(key) else {
                return true;
            };
            if state.cancelled(generation) {
                return true;
            }
            state.folder_changed = true;
            state.trusted = false;
            state.last_error = Some(folder_changed_text());
            if state.trust.is_some() {
                state.status = SourceStatus::NeedsReview;
            }
        }
        log::warn!("[sources] {key}: {}", folder_changed_text());
        self.notify();
        self.emit_sources();
        true
    }

    /// Whether the launched source `command` of `project_path` runs content
    /// the person trusted: trusted now, with what it runs part of that
    /// trust. Only such a source is restarted when its watched files
    /// change (a restart re-reads what it runs; anything else waits for
    /// review).
    pub fn is_content_trusted(&self, project_path: &Path, command: &str) -> bool {
        let key = SourceStore::launched_key(project_path, command);
        self.lock().sources.get(&key).is_some_and(|s| {
            s.trusted
                && s.launch_content
                    .as_ref()
                    .is_some_and(|c| c.set.refusal().is_none())
        })
    }

    /// Before a stack runner spawns: claim `folder` (the folder it serves)
    /// for the runner `command` of `owner` (a project folder, or the
    /// workspace file). Two runners on one folder would share its work
    /// folder, instances and job records with neither knowing of the other,
    /// so a folder another runner serves now is refused, naming that runner.
    /// The same runner starting again keeps its claim. The claim ends when
    /// its process is gone ([`Sources::process_gone`]) or the source is
    /// forgotten. `who` names this runner in a later refusal.
    pub fn claim_stack_folder(
        &self,
        owner: &Path,
        command: &str,
        who: &str,
        folder: &Path,
    ) -> Result<(), String> {
        let key = SourceStore::launched_key(owner, command);
        let canonical = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        let mut inner = self.lock();
        if let Some((holder, by)) = inner.served.get(&canonical) {
            if *holder != key {
                return Err(format!(
                    "{} is already served by {by}; stop it first (one stack runner serves a folder)",
                    folder.display()
                ));
            }
        }
        inner.served.retain(|_, (holder, _)| *holder != key);
        inner.served.insert(canonical, (key, who.to_owned()));
        Ok(())
    }

    /// End the folder claim of the runner with source key `key`, if any.
    fn release_stack_folder(inner: &mut Inner, key: &str) {
        inner.served.retain(|_, (holder, _)| holder != key);
    }

    /// The spawn failed after [`Sources::prepare_launch`]: nothing to wait for.
    pub fn launch_failed(&self, project_path: &Path, command: &str, error: &str) {
        self.process_gone(
            project_path,
            command,
            &format!("could not be started: {error}"),
        );
    }

    /// The source's process row ended (exited, stopped, project closed):
    /// the source is down, its worker ends, its payloads stay.
    pub fn process_gone(&self, project_path: &Path, command: &str, reason: &str) {
        let key = SourceStore::launched_key(project_path, command);
        {
            let mut inner = self.lock();
            Self::release_stack_folder(&mut inner, &key);
            let Some(state) = inner.sources.get_mut(&key) else {
                return;
            };
            state.generation += 1;
            // Stopped (or failed to spawn): a start owed to a failed start
            // is not owed any more, and the next start is a fresh one.
            state.retry_pending = false;
            state.status = SourceStatus::Down;
            state.waiting_since_ms = None;
            state.last_error = Some(format!("the source process {reason}"));
            for view in state.views.values_mut() {
                view.refreshing = false;
            }
        }
        self.notify();
        self.emit_sources();
    }

    /// The source's process exited on its own (not stopped), with `code`
    /// and the last lines of its output (`tail`). Its worker ends at once,
    /// so a start that failed is said right away instead of after the whole
    /// identity wait. A process that exits before it answered the identity
    /// check, within [`READY_TIMEOUT`] of its start, failed to start: the
    /// first time the caller is told to start it once more after
    /// [`START_RETRY_DELAY`] ([`ExitOutcome::Retry`]), when the caller can
    /// (`retry_allowed`: not when the command restarts itself anyway by its
    /// `auto_restart`, or cannot be started again from where it is).
    /// Start, exit and tail go to the app log.
    pub fn process_exited(
        &self,
        project_path: &Path,
        command: &str,
        code: Option<i32>,
        tail: &OutputTail,
        retry_allowed: bool,
    ) -> ExitOutcome {
        let key = SourceStore::launched_key(project_path, command);
        let outcome;
        {
            let mut inner = self.lock();
            Self::release_stack_folder(&mut inner, &key);
            let Some(state) = inner.sources.get_mut(&key) else {
                return ExitOutcome::Down;
            };
            let early = failed_start(state.answered, state.started_at.map(|t| t.elapsed()));
            outcome = if early && !state.retried && retry_allowed {
                ExitOutcome::Retry
            } else {
                ExitOutcome::Down
            };
            let text = exit_text(code, early, outcome, state.retried, tail);
            if early {
                log::warn!("[sources] {key}: {text}");
            } else {
                log::info!("[sources] {key}: {text}");
            }
            state.generation += 1;
            state.retry_pending = outcome == ExitOutcome::Retry;
            state.status = match outcome {
                ExitOutcome::Retry => SourceStatus::Starting,
                ExitOutcome::Down => SourceStatus::Down,
            };
            // The process being waited for is gone; a start once more
            // begins its own wait when it is prepared.
            state.waiting_since_ms = None;
            state.last_error = Some(text);
            for view in state.views.values_mut() {
                view.refreshing = false;
            }
        }
        self.notify();
        self.emit_sources();
        outcome
    }

    /// A launched source whose project was removed from the app: its worker
    /// ends, it leaves the listing, and what was kept for it goes (its saved
    /// verdict and whether it was a stack), so a stack that is gone stops
    /// blocking its folder. Its trust record stays: declaring the same
    /// command again under the same manifest needs no new prompt. A source
    /// that only failed or crashed is not forgotten ([`Sources::process_gone`]
    /// keeps everything).
    pub fn forget_launched(&self, project_path: &Path, command: &str) {
        let key = SourceStore::launched_key(project_path, command);
        let id = source_id_of(&key);
        {
            let mut inner = self.lock();
            Self::release_stack_folder(&mut inner, &key);
            if let Some(mut state) = inner.sources.remove(&key) {
                state.generation += 1;
            }
            if let Some(verdicts) = inner.verdicts.as_mut() {
                if let Err(e) = verdicts.remove(&id) {
                    log::warn!("[data-safety] cannot drop the record of {id}: {e}");
                }
            }
        }
        self.notify();
        self.emit_sources();
    }

    /// A launched source whose `source:` command its project's `chappa.yml`
    /// no longer declares (the command is gone, or kept without the key):
    /// its worker ends and it leaves the listing, but what was kept for it
    /// stays and its saved block stays in force, marked as removed, until the
    /// project's new content is trusted ([`Sources::content_trusted`]). A
    /// change nobody approved must not lift a data-safety block.
    pub fn undeclare_launched(&self, project_path: &Path, command: &str) {
        let key = SourceStore::launched_key(project_path, command);
        let id = source_id_of(&key);
        {
            let mut inner = self.lock();
            Self::release_stack_folder(&mut inner, &key);
            if let Some(mut state) = inner.sources.remove(&key) {
                state.generation += 1;
            }
            if let Some(verdicts) = inner.verdicts.as_mut().filter(|v| v.holds(&id)) {
                let mark = Undeclared {
                    project: project_path.to_path_buf(),
                    command: command.to_owned(),
                };
                if let Err(e) = verdicts.set_undeclared(&id, Some(mark)) {
                    log::warn!("[data-safety] cannot mark {id} as removed: {e}");
                }
            }
        }
        self.notify();
        self.emit_sources();
    }

    /// The project at `project_path` has trusted content now, whose
    /// `source:` commands are `declared`: the records of its sources waiting
    /// on that go, except for any the content declares again (those stay as
    /// ordinary records).
    pub fn content_trusted(&self, project_path: &Path, declared: &[String]) {
        let changed = {
            let mut inner = self.lock();
            let Some(verdicts) = inner.verdicts.as_mut() else {
                return;
            };
            let waiting = verdicts.undeclared_in(project_path);
            for (id, u) in &waiting {
                let done = if declared.contains(&u.command) {
                    verdicts.set_undeclared(id, None)
                } else {
                    verdicts.remove(id)
                };
                if let Err(e) = done {
                    log::warn!("[data-safety] cannot update the record of {id}: {e}");
                }
            }
            !waiting.is_empty()
        };
        if changed {
            self.emit_sources();
        }
    }

    /// The project at `project_path` was removed from the app: the records
    /// of its sources that were waiting for trusted content go too.
    pub fn forget_project(&self, project_path: &Path) {
        let mut inner = self.lock();
        let Some(verdicts) = inner.verdicts.as_mut() else {
            return;
        };
        for (id, _) in verdicts.undeclared_in(project_path) {
            if let Err(e) = verdicts.remove(&id) {
                log::warn!("[data-safety] cannot drop the record of {id}: {e}");
            }
        }
    }

    // ---- attached sources ------------------------------------------------------

    /// Attach a server started elsewhere. The address must be loopback and
    /// the token file must hold the 64-hex token; on Unix it must be
    /// owner-only, elsewhere the listing carries a warning. Stored, so it
    /// comes back at the next launch.
    pub fn attach(&self, addr: &str, token_file: &Path) -> Result<(), String> {
        let addr = manifest::parse_loopback_addr(addr)?.to_string();
        read_attached_token(token_file)?;
        let source = AttachedSource {
            addr: addr.clone(),
            token_file: token_file.to_path_buf(),
        };
        {
            let mut inner = self.lock();
            inner
                .store
                .as_mut()
                .ok_or_else(|| "sources store not initialized".to_owned())?
                .add_attached(source.clone())?;
        }
        self.start_attached(source)
    }

    fn start_attached(&self, source: AttachedSource) -> Result<(), String> {
        let key = SourceStore::attached_key(&source.addr);
        let warning = read_attached_token(&source.token_file)
            .map(|(_, warning)| warning)
            .unwrap_or(None);
        let generation = {
            let mut inner = self.lock();
            let origin = Origin::Attached {
                addr: source.addr.clone(),
                token_file: source.token_file.clone(),
                warning,
            };
            let state = inner
                .sources
                .entry(key.clone())
                .or_insert_with(|| fresh_state(&key, origin.clone()));
            state.generation += 1;
            state.origin = origin;
            state.status = SourceStatus::Starting;
            state.last_error = None;
            state.trusted = false;
            state.owner_sent.clear();
            // What this launch runs is read for it (`set_launch_content`).
            state.launch_content = None;
            state.generation
        };
        self.notify();
        self.emit_sources();
        self.spawn_worker(key, generation);
        Ok(())
    }

    /// Detach: the worker ends, the entry goes, and so does its trust record
    /// (attaching the same address later asks again).
    pub fn detach(&self, source_id: &str) -> Result<(), String> {
        {
            let mut inner = self.lock();
            let key = inner
                .sources
                .values()
                .find(|s| s.id == source_id)
                .map(|s| s.key.clone())
                .ok_or_else(|| format!("no source {source_id}"))?;
            let addr = match &inner.sources[&key].origin {
                Origin::Attached { addr, .. } => addr.clone(),
                Origin::Launched { .. } => {
                    return Err(
                        "a launched source is detached by removing `source:` from its command"
                            .into(),
                    )
                }
            };
            if let Some(state) = inner.sources.get_mut(&key) {
                state.generation += 1;
            }
            inner.sources.remove(&key);
            if let Some(verdicts) = inner.verdicts.as_mut() {
                verdicts.remove(source_id)?;
            }
            let store = inner
                .store
                .as_mut()
                .ok_or_else(|| "sources store not initialized".to_owned())?;
            store.remove_attached(&addr)?;
            store.forget_trust(&key)?;
        }
        self.notify();
        self.emit_sources();
        Ok(())
    }

    // ---- trust ---------------------------------------------------------------

    /// The trust answer. `trust = true` records `hash` for the source and
    /// polling begins; it must be the hash the dialog showed AND the hash of
    /// the manifest now held, or nothing is recorded (a manifest that
    /// changed while the dialog sat open brings its own prompt). `false`
    /// records nothing; the gate stays armed.
    pub fn trust_answer(&self, source_id: &str, trust: bool, hash: &str) -> Result<(), String> {
        {
            let mut inner = self.lock();
            let key = inner
                .sources
                .values()
                .find(|s| s.id == source_id)
                .map(|s| s.key.clone())
                .ok_or_else(|| format!("no source {source_id}"))?;
            let current = inner.sources[&key].trust.as_ref().map(|t| t.hash.clone());
            if current.as_deref() != Some(hash) {
                return Err(
                    "the source's manifest changed after the prompt was shown; nothing was trusted"
                        .into(),
                );
            }
            if !trust {
                return Ok(());
            }
            // What it runs is trusted by its bytes as read at launch: a set
            // over its cap is refused, and so are files that moved on
            // since the launch (the trust would cover what is not running).
            if let Some(content) = &inner.sources[&key].launch_content {
                if let Some(why) = content.refusal() {
                    return Err(format!("This source cannot be trusted: {why}."));
                }
                if content.reread() != content.set {
                    return Err("the source's files changed after it was launched; nothing was trusted. Restart it to review what it runs now".into());
                }
            }
            // The person's key approves exactly this manifest first.
            crate::touch_gate::require(&crate::touch_gate::Action {
                kind: person_gate::grant::ActionKind::TrustSource,
                target: &key,
                content_hash: hash,
                description: &trust_description(&gate_name(&inner, &inner.sources[&key])),
            })?;
            let store = inner
                .store
                .as_mut()
                .ok_or_else(|| "sources store not initialized".to_owned())?;
            if !store.is_trusted(&key, hash) {
                // A different manifest may be a different program: the
                // prompts it showed before do not count as shown.
                store.forget_prompts(&key)?;
            }
            let content = inner.sources[&key]
                .trust
                .as_ref()
                .map(manifest::SourceContent::of)
                .and_then(|c| serde_json::to_value(c).ok());
            let store = inner
                .store
                .as_mut()
                .ok_or_else(|| "sources store not initialized".to_owned())?;
            store.mark_trusted_with(&key, hash, content)?;
            let state = inner.sources.get_mut(&key).expect("looked up above");
            if let (Some(content), Origin::Launched { project_path, .. }) =
                (&state.launch_content, &state.origin)
            {
                let kept = stack_core::gate_store::for_dir(project_path).and_then(|g| {
                    g.write(
                        stack_core::gate_store::Scope::Project,
                        &content_record(&key),
                        &content.set.manifest(),
                    )
                });
                if let Err(e) = kept {
                    log::warn!("[sources] {key}: the trusted files' record was not kept: {e}");
                }
                if let Err(e) = stack_core::content_diff::keep_copies(
                    project_path,
                    &content_record(&key),
                    &content.set.copies(),
                ) {
                    log::warn!(
                        "[sources] {key}: the copies of the trusted files were not kept: {e}"
                    );
                }
            }
            state.trusted = true;
            state.owner_sent.clear();
            if state.status == SourceStatus::NeedsReview {
                state.status = SourceStatus::Starting;
            }
            for view in state.views.values_mut() {
                view.next_due_ms = 0;
                view.failures = 0;
            }
            remember_kind(&mut inner, &key);
        }
        self.notify();
        self.emit_sources();
        Ok(())
    }

    // ---- what the webview reads ------------------------------------------------

    pub fn listing(&self) -> SourcesListing {
        let inner = self.lock();
        let hidden_views = inner
            .store
            .as_ref()
            .map(|s| s.hidden_views().iter().cloned().collect())
            .unwrap_or_default();
        let mut shown = shown_labels(&inner);
        SourcesListing {
            sources: inner
                .sources
                .values()
                .map(|s| {
                    let mut dto = source_dto(s, inner.store.as_ref());
                    if let Some(label) = shown.remove(&s.id) {
                        dto.label = label;
                    }
                    dto
                })
                .collect(),
            hidden_views,
        }
    }

    /// One view's cached payload and freshness. A hidden view still answers:
    /// hiding is a rail decision, the data stays.
    pub fn view(&self, source_id: &str, view: &str) -> Result<SourceViewDto, String> {
        let inner = self.lock();
        let state = inner
            .sources
            .values()
            .find(|s| s.id == source_id)
            .ok_or_else(|| format!("no source {source_id}"))?;
        let v = state
            .views
            .get(view)
            .ok_or_else(|| format!("source {} serves no `{view}` view", state.id))?;
        Ok(SourceViewDto {
            payload: v.payload.clone(),
            freshness: freshness_dto(&state.manifest, v),
        })
    }

    /// Hide or show a rail view everywhere. Hidden keeps data and trust.
    pub fn set_view_hidden(&self, view: &str, hidden: bool) -> Result<(), String> {
        if !VIEW_NAMES.contains(&view) {
            return Err(format!(
                "`{view}` is not a view (one of {})",
                VIEW_NAMES.join(", ")
            ));
        }
        {
            let mut inner = self.lock();
            inner
                .store
                .as_mut()
                .ok_or_else(|| "sources store not initialized".to_owned())?
                .set_view_hidden(view, hidden)?;
        }
        self.emit_sources();
        Ok(())
    }

    // ---- the worker ----------------------------------------------------------------

    fn spawn_worker(&self, key: String, generation: u64) {
        let sources = self.clone();
        let name = format!("source {key}");
        if let Err(e) = std::thread::Builder::new()
            .name(name.clone())
            .spawn(move || sources.run(key, generation))
        {
            log::error!("[sources] cannot start a worker thread for {name}: {e}");
        }
    }

    fn cancelled(&self, key: &str, generation: u64) -> bool {
        let inner = self.lock();
        inner.shutting_down
            || inner
                .sources
                .get(key)
                .is_none_or(|s| s.cancelled(generation))
    }

    /// Mark the source down with `error`; payloads stay.
    fn set_down(&self, key: &str, generation: u64, status: SourceStatus, error: String) {
        {
            let mut inner = self.lock();
            let Some(state) = inner.sources.get_mut(key) else {
                return;
            };
            if state.cancelled(generation) {
                return;
            }
            state.status = status;
            state.waiting_since_ms = None;
            state.last_error = Some(error);
            for view in state.views.values_mut() {
                view.refreshing = false;
            }
        }
        self.emit_sources();
    }

    /// One source's life, from the identity check to the poll loop. Ends
    /// when the generation moves (relaunch, stop, detach, shutdown). A
    /// launched source that fails ends here and waits for its next launch;
    /// an attached one keeps retrying, because its process restarts outside
    /// the app's view.
    fn run(self, key: String, generation: u64) {
        let mut attempt: u32 = 0;
        loop {
            if self.cancelled(&key, generation) {
                return;
            }
            let outcome = self.run_once(&key, generation);
            let attached = matches!(
                self.lock().sources.get(&key).map(|s| &s.origin),
                Some(Origin::Attached { .. })
            );
            match outcome {
                RunEnd::Cancelled => return,
                RunEnd::Failed if !attached => return,
                RunEnd::Failed => {
                    attempt = attempt.saturating_add(1);
                    let delay = backoff_delay(ATTACH_RETRY_MIN, attempt).min(ATTACH_RETRY_MAX);
                    if self.sleep_unless_cancelled(&key, generation, delay) {
                        return;
                    }
                }
            }
        }
    }

    /// Wait up to `delay`, returning early (true) when the generation moves.
    fn sleep_unless_cancelled(&self, key: &str, generation: u64, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        let mut guard = self.lock();
        loop {
            if guard.shutting_down
                || guard
                    .sources
                    .get(key)
                    .is_none_or(|s| s.cancelled(generation))
            {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            guard = match self.inner.1.wait_timeout(guard, deadline - now) {
                Ok((g, _)) => g,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    fn run_once(&self, key: &str, generation: u64) -> RunEnd {
        // The client is built from the launch record / token file, off the lock.
        let origin = match self.lock().sources.get(key) {
            Some(state) if !state.cancelled(generation) => state.origin.clone(),
            _ => return RunEnd::Cancelled,
        };
        let built = match &origin {
            Origin::Launched { addr, token, .. } => SourceClient::new(addr, token),
            Origin::Attached {
                addr, token_file, ..
            } => read_attached_token(token_file)
                .and_then(|(token, _)| SourceClient::new(addr, &token)),
        };
        let mut client = match built {
            Ok(client) => client,
            Err(e) => {
                self.set_down(key, generation, SourceStatus::Down, e);
                return RunEnd::Failed;
            }
        };

        // Identity. A launched source is retried for as long as its process
        // runs, up to the ready bound (its exit ends the wait at once, by
        // moving the generation); a wrong proof is final for this launch
        // (someone else holds the port, or the source is broken), not
        // something to wait out.
        let bound = self.lock().ready_timeout;
        let started = Instant::now();
        loop {
            if self.cancelled(key, generation) {
                return RunEnd::Cancelled;
            }
            match client.verify() {
                Ok(()) => {
                    let mut inner = self.lock();
                    match inner.sources.get_mut(key) {
                        Some(state) if !state.cancelled(generation) => state.answered = true,
                        _ => return RunEnd::Cancelled,
                    }
                    break;
                }
                Err(SourceError::Unreachable(why)) => {
                    if matches!(origin, Origin::Attached { .. }) {
                        self.set_down(
                            key,
                            generation,
                            SourceStatus::Down,
                            format!("not reachable at {}: {why}", origin.addr()),
                        );
                        return RunEnd::Failed;
                    }
                    let waited = started.elapsed();
                    if waited >= bound {
                        self.set_down(
                            key,
                            generation,
                            SourceStatus::Down,
                            format!(
                                "its process kept running but did not answer the identity check at {} within {}",
                                origin.addr(),
                                wait_text(bound)
                            ),
                        );
                        return RunEnd::Failed;
                    }
                    let step = ready_retry_step(waited).min(bound - waited);
                    if self.sleep_unless_cancelled(key, generation, step) {
                        return RunEnd::Cancelled;
                    }
                }
                Err(e) => {
                    self.set_down(key, generation, SourceStatus::Down, e.to_string());
                    return RunEnd::Failed;
                }
            }
        }

        // Answered: no longer waiting for it.
        if let Some(state) = self.lock().sources.get_mut(key) {
            if !state.cancelled(generation) {
                state.waiting_since_ms = None;
            }
        }

        // Manifest.
        let manifest = match client
            .manifest()
            .map_err(|e| e.to_string())
            .and_then(|v| parse_manifest(&v).map_err(|e| e.to_string()))
        {
            Ok(manifest) => manifest,
            Err(text) => {
                let status = if text.contains("contract version") {
                    SourceStatus::NeedsUpdate
                } else {
                    SourceStatus::Down
                };
                self.set_down(key, generation, status, text);
                return RunEnd::Failed;
            }
        };
        {
            let mut inner = self.lock();
            let Some(hash) = inner.sources.get(key).map(|s| s.trust_hash_of(&manifest)) else {
                return RunEnd::Cancelled;
            };
            let folder_changed = inner.sources.get(key).is_some_and(|s| s.folder_changed);
            let trusted = !folder_changed
                && inner
                    .store
                    .as_ref()
                    .is_some_and(|s| s.is_trusted(key, &hash));
            // What was trusted for it last, to say what changed.
            let previous = inner
                .store
                .as_ref()
                .map(|s| {
                    crate::trust_prompt::Previous::of(
                        s.has_trust(key),
                        s.kept_content(key)
                            .and_then(|v| serde_json::from_value(v.clone()).ok()),
                    )
                })
                .unwrap_or(crate::trust_prompt::Previous::First);
            let Some(state) = inner.sources.get_mut(key) else {
                return RunEnd::Cancelled;
            };
            if state.cancelled(generation) {
                return RunEnd::Cancelled;
            }
            // Panel pages were judged under the trust the user gave; a
            // different (or no) trust starts over once the views refill.
            if !trusted || state.trust.as_ref().map(|t| t.hash.as_str()) != Some(hash.as_str()) {
                state.panels.clear();
            }
            let mut views = BTreeMap::new();
            let mut declared: Vec<(String, Endpoint, Duration)> = manifest
                .views
                .iter()
                .map(|(name, v)| (name.clone(), v.list.clone(), v.poll))
                .collect();
            if let Some(workflows) = &manifest.workflows {
                declared.push((WORKFLOWS_VIEW.to_owned(), workflows.clone(), WORKFLOWS_POLL));
            }
            match &manifest.notices {
                Some(path) => declared.push((NOTICES_VIEW.to_owned(), path.clone(), NOTICES_POLL)),
                // A source that no longer raises notices withdraws them all
                // (the webview hears it with the listing below).
                None => {
                    state.notices.clear();
                }
            }
            for (name, endpoint, poll) in declared {
                let previous = state.views.remove(&name);
                views.insert(
                    name,
                    ViewState {
                        endpoint,
                        poll,
                        payload: previous.as_ref().and_then(|p| p.payload.clone()),
                        as_of_ms: previous.as_ref().and_then(|p| p.as_of_ms),
                        next_due_ms: 0,
                        refreshing: false,
                        started_ms: None,
                        failures: 0,
                        last_error: None,
                    },
                );
            }
            state.views = views;
            state.trust = Some(summary_of(state, &manifest, hash, previous));
            state.manifest = Some(manifest);
            state.trusted = trusted;
            state.polling = Some(generation);
            state.last_error = folder_changed.then(folder_changed_text);
            state.status = if trusted {
                SourceStatus::Starting
            } else {
                SourceStatus::NeedsReview
            };
            remember_kind(&mut inner, key);
        }
        self.emit_sources();

        // Poll.
        loop {
            // The views due now, and those asked for now (a manual refresh,
            // an action, a first poll) with the source's id: the webview is
            // told those started, so their pages show the refresh running.
            let (due, announce) = {
                let mut guard = self.lock();
                loop {
                    if guard.shutting_down {
                        return RunEnd::Cancelled;
                    }
                    let Some(state) = guard.sources.get_mut(key) else {
                        return RunEnd::Cancelled;
                    };
                    if state.cancelled(generation) {
                        return RunEnd::Cancelled;
                    }
                    let now = epoch_ms();
                    let wait = if !state.trusted {
                        None // park until the trust answer wakes us
                    } else {
                        let mut asked = Vec::new();
                        let due: Vec<(String, Endpoint, Duration)> = state
                            .views
                            .iter_mut()
                            .filter(|(_, v)| v.next_due_ms <= now && !v.refreshing)
                            .map(|(name, v)| {
                                if v.next_due_ms == 0 {
                                    asked.push(name.clone());
                                }
                                v.refreshing = true;
                                v.started_ms = Some(now);
                                (name.clone(), v.endpoint.clone(), v.poll)
                            })
                            .collect();
                        if !due.is_empty() {
                            let announce = (!asked.is_empty()).then(|| (state.id.clone(), asked));
                            break (due, announce);
                        }
                        state
                            .views
                            .values()
                            .map(|v| v.next_due_ms.saturating_sub(now))
                            .min()
                            .map(Duration::from_millis)
                    };
                    guard = match wait {
                        Some(delay) => match self
                            .inner
                            .1
                            .wait_timeout(guard, delay.max(Duration::from_millis(10)))
                        {
                            Ok((g, _)) => g,
                            Err(poisoned) => poisoned.into_inner().0,
                        },
                        None => match self.inner.1.wait(guard) {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        },
                    };
                }
            };
            if let Some((source_id, views)) = announce {
                for view in views {
                    self.emit(json!({"event": "view", "source_id": source_id, "view": view}));
                }
            }
            for (name, endpoint, poll) in due {
                let result = client.get(&endpoint);
                if self.apply_poll(key, generation, &name, poll, result) {
                    return RunEnd::Cancelled;
                }
            }
        }
    }

    /// Store one fetch outcome. Returns true when the worker was cancelled.
    fn apply_poll(
        &self,
        key: &str,
        generation: u64,
        view: &str,
        poll: Duration,
        result: Result<Value, SourceError>,
    ) -> bool {
        let mut notices_changed = false;
        let source_id = {
            let mut inner = self.lock();
            let listener = inner.payload_listener.clone();
            let Some(state) = inner.sources.get_mut(key) else {
                return true;
            };
            if state.cancelled(generation) {
                return true;
            }
            let now = epoch_ms();
            // A notices answer is read through the notice rules, and what is
            // cached is the cleaned set, so the action path finds only the
            // actions of notices that are shown. A source that is not
            // trusted raises nothing, whatever it answers.
            let result = match result {
                Ok(payload) if payload.is_object() && view == NOTICES_VIEW => {
                    if state.trusted {
                        let applied = state.notices.apply(&payload, now);
                        for why in &applied.refused {
                            log::warn!("[sources] {}: notice left out: {why}", state.id);
                        }
                        notices_changed = applied.changed;
                    }
                    Ok(state.notices.payload())
                }
                other => other,
            };
            let fresh = matches!(&result, Ok(payload) if payload.is_object());
            // An Environment answer is this source's data-safety verdict now,
            // clean or not; kept on disk for the next start.
            let verdict = match &result {
                Ok(payload) if payload.is_object() && view == ENVIRONMENT_VIEW => {
                    Some(Self::verdict_of(state, payload, now))
                }
                _ => None,
            };
            let Some(v) = state.views.get_mut(view) else {
                return false;
            };
            v.refreshing = false;
            match result {
                Ok(payload) if payload.is_object() => {
                    v.payload = Some(payload);
                    v.as_of_ms = Some(now);
                    v.failures = 0;
                    v.last_error = None;
                    v.next_due_ms = now + poll.as_millis() as u64;
                    state.status = SourceStatus::Up;
                    state.last_error = None;
                }
                Ok(_) => {
                    v.failures += 1;
                    v.last_error = Some("the view did not answer a JSON object".into());
                    v.next_due_ms = now + backoff_delay(poll, v.failures).as_millis() as u64;
                }
                Err(e) => {
                    v.failures += 1;
                    v.last_error = Some(e.to_string());
                    v.next_due_ms = now + backoff_delay(poll, v.failures).as_millis() as u64;
                    // The connection is gone or the token is refused: the
                    // SOURCE is down. A per-view error status leaves the
                    // source up with that one view marked.
                    let whole_source =
                        matches!(e, SourceError::Unreachable(_) | SourceError::Untrusted(_))
                            || matches!(
                                e,
                                SourceError::Http {
                                    status: 401 | 403,
                                    ..
                                }
                            );
                    if whole_source {
                        state.status = SourceStatus::Down;
                        state.last_error = Some(e.to_string());
                    }
                }
            }
            // A trusted source's own items, fresh: what automation intake
            // reads. Heard after the lock is let go.
            let heard = listener
                .filter(|_| fresh && state.trusted && (view == "work" || view == "prs"))
                .and_then(|l| {
                    let manifest = state.manifest.as_ref()?;
                    let heard = Heard {
                        source_id: state.id.clone(),
                        manifest_id: manifest.id.clone(),
                        view: view.to_owned(),
                        payload: state.views.get(view)?.payload.clone()?,
                        fields: manifest.fields.clone(),
                    };
                    Some((l, heard))
                });
            let id = state.id.clone();
            if let (Some(verdict), Some(store)) = (verdict, inner.verdicts.as_mut()) {
                if let Err(e) = store.put(&id, verdict) {
                    log::warn!("[data-safety] cannot keep the verdict of {id}: {e}");
                }
            }
            let start_sender =
                fresh && view == "work" && Self::queue_owner_updates(&mut inner, key);
            (id, start_sender, heard)
        };
        let (source_id, start_sender, heard) = source_id;
        if start_sender {
            self.spawn_owner_sender();
        }
        if let Some((listener, heard)) = heard {
            listener(&heard);
        }
        self.emit(json!({"event": "view", "source_id": source_id, "view": view}));
        if notices_changed {
            self.emit_notices();
        }
        false
    }

    /// After a Work poll of the source `key`: queue each of its rows that a
    /// trusted overlay source asking for owner updates adds to and has not
    /// been sent in this form. Answers whether a sender must be started.
    fn queue_owner_updates(inner: &mut Inner, key: &str) -> bool {
        let pushes: Vec<OwnerPush> = {
            let Some(owner) = inner.sources.get(key) else {
                return false;
            };
            let (Some(manifest), Some(work)) = (
                owner.manifest.as_ref(),
                owner.views.get("work").and_then(|v| v.payload.as_ref()),
            ) else {
                return false;
            };
            let overlays: Vec<OverlaySide<'_>> = inner
                .sources
                .values()
                .filter(|s| s.key != key)
                .map(|s| OverlaySide {
                    id: &s.id,
                    accepts: s.trusted
                        && s.manifest
                            .as_ref()
                            .is_some_and(|m| m.owner_updates.is_some()),
                    work: s.views.get("work").and_then(|v| v.payload.as_ref()),
                    sent: &s.owner_sent,
                })
                .collect();
            pushes_after_poll(&manifest.id, work, &overlays)
        };
        let mut start = false;
        for push in pushes {
            if let Some(target) = inner.sources.values_mut().find(|s| s.id == push.target) {
                // Recorded when queued: a send that fails is not repeated
                // until the row changes again.
                target
                    .owner_sent
                    .insert(sent_key(&push.owner, &push.key), push.hash.clone());
            }
            start |= inner.owner_queue.add(push);
        }
        start
    }

    /// A sender for the owner-update queue: waits out the debounce, then
    /// posts what is queued, off the poll thread.
    fn spawn_owner_sender(&self) {
        let sources = self.clone();
        let spawned = std::thread::Builder::new()
            .name("source owner updates".into())
            .spawn(move || {
                std::thread::sleep(owner_updates::DEBOUNCE);
                if sources.is_shutting_down() {
                    return;
                }
                let batch = sources.lock().owner_queue.take();
                for push in batch {
                    sources.send_owner_update(&push);
                }
            });
        if let Err(e) = spawned {
            log::error!("[sources] cannot start the owner-update sender: {e}");
        }
    }

    /// `POST {ownerUpdates}` with one owner row. Only a `2xx` counts; any
    /// other answer or a failure is logged and dropped.
    fn send_owner_update(&self, push: &OwnerPush) {
        let sent = self
            .client_for(&push.target)
            .and_then(|(mut client, manifest)| {
                let endpoint = manifest
                    .owner_updates
                    .ok_or_else(|| "it no longer asks for owner updates".to_owned())?;
                client
                    .post(&endpoint, &[], &push.body())
                    .map_err(|e| e.to_string())
            });
        match sent {
            Ok(reply) if (200..300).contains(&reply.status) => {}
            Ok(reply) => log::warn!(
                "[sources] owner update {}:{} to {} refused: {}",
                push.owner,
                push.key,
                push.target,
                reply.as_error()
            ),
            Err(e) => log::warn!(
                "[sources] owner update {}:{} to {} not sent: {e}",
                push.owner,
                push.key,
                push.target
            ),
        }
    }

    /// The record an Environment answer leaves in [`verdicts`].
    fn verdict_of(state: &SourceState, payload: &Value, now: u64) -> SavedVerdict {
        let info = Self::info_of(state);
        SavedVerdict {
            block: parse_block(payload),
            secret_scan: parse_secret_block(payload),
            source_label: info.label,
            manifest_id: info.manifest_id,
            fallback: state.launch_folder.clone().or(info.project_path),
            saved_ms: now,
        }
    }
}

/// The folder a source command works on: the value of `--project <dir>` (or
/// `--project=<dir>`) among its arguments, read against `cwd` when
/// relative, else `cwd` itself. A command given as one shell string is
/// split on whitespace for this.
pub fn launch_folder_of(cwd: &Path, args: &[String]) -> PathBuf {
    let words: Vec<&str> = args.iter().flat_map(|a| a.split_whitespace()).collect();
    let named = words
        .iter()
        .enumerate()
        .find_map(|(i, w)| match w.strip_prefix("--project") {
            Some("") => words.get(i + 1).copied(),
            Some(rest) => rest.strip_prefix('='),
            None => None,
        });
    match named
        .map(|n| n.trim_matches(['"', '\'']))
        .filter(|n| !n.is_empty())
    {
        Some(dir) => {
            let dir = Path::new(dir);
            if dir.is_absolute() {
                dir.to_path_buf()
            } else {
                cwd.join(dir)
            }
        }
        None => cwd.to_path_buf(),
    }
}

/// Who a source is, for the runner: what it is called, which project it
/// belongs to, its process row (launched sources), and its trusted hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// The opaque registry id.
    pub id: String,
    /// The manifest's `source.id` — what the journal's `source:<id>` names.
    pub manifest_id: String,
    pub label: String,
    pub key: String,
    pub project_id: Option<u32>,
    pub project_path: Option<PathBuf>,
    /// The project command that launched it (launched sources).
    pub command: Option<String>,
    pub term_id: Option<u32>,
    pub link_hosts: Vec<String>,
}

/// What an endpoint call's `target` carries besides `view` and `key` when
/// it names a Work or PR row. For an item action (offered on another
/// source's row) and for an overlay's actions (its own, its sections',
/// its banners'): `source` is the owning source's manifest id, `item` the
/// owner's row exactly as it was last received (absent when the owner does
/// not list it, or is not trusted), and `key` the owner's key. For the
/// actions of a row the calling source owns: its own manifest id and the
/// row as it sent it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallTarget {
    pub key: Option<String>,
    pub source: Option<String>,
    pub item: Option<Value>,
    /// For a Work row: the pull requests the trusted PRs views have of the
    /// item (see [`actions::joined_prs`]), sent as `target.prs`; their
    /// head branches are what a workspace source checks out.
    pub prs: Option<Vec<Value>>,
}

impl CallTarget {
    /// The `target` object of the call body.
    pub fn body(&self, view: &str, key: Option<&str>) -> Value {
        let mut target = json!({ "view": view, "key": self.key.as_deref().or(key) });
        if let Some(source) = &self.source {
            target["source"] = Value::String(source.clone());
        }
        if let Some(item) = &self.item {
            target["item"] = item.clone();
        }
        if let Some(prs) = &self.prs {
            target["prs"] = Value::Array(prs.clone());
        }
        target
    }
}

/// How long a preview's question stays good for its confirmed call.
pub const PREVIEW_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// The most previews kept at once (the oldest go first).
const PREVIEWS_MAX: usize = 64;

/// The key a preview is kept under: the source, the view, the row, the
/// row's owner (for an item action) and the action.
pub fn preview_slot(
    source_id: &str,
    view: &str,
    key: Option<&str>,
    owner: Option<&str>,
    action_id: &str,
) -> String {
    [
        source_id,
        view,
        key.unwrap_or(""),
        owner.unwrap_or(""),
        action_id,
    ]
    .join("\u{1f}")
}

/// An action found in a cached payload together with its verdict.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionDto {
    pub action: SourceAction,
    pub verdict: ActionVerdict,
    /// Whether an `agent` action's prompt must be shown before this run.
    pub needs_prompt: bool,
    /// An `agent` action's launch digest (prompt, resolved folder, tool,
    /// env): the webview sends it back with the run so a prompt replaced
    /// after it was drawn is refused rather than launched unseen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_hash: Option<String>,
}

impl Sources {
    // ---- actions, links, panels, jobs (the runner reads these) ----------------

    fn trusted_state<'a>(inner: &'a Inner, source_id: &str) -> Result<&'a SourceState, String> {
        let state = inner
            .sources
            .values()
            .find(|s| s.id == source_id)
            .ok_or_else(|| format!("no source {source_id}"))?;
        if !state.trusted || state.manifest.is_none() {
            return Err(format!(
                "source {} is not trusted; review it under Settings ▸ Sources first",
                state.id
            ));
        }
        Ok(state)
    }

    fn info_of(state: &SourceState) -> SourceInfo {
        let manifest = state.manifest.as_ref();
        let (project_id, project_path, command, term_id) = match &state.origin {
            Origin::Launched {
                project_id,
                project_path,
                command,
                term_id,
                ..
            } => (
                *project_id,
                Some(project_path.clone()),
                Some(command.clone()),
                *term_id,
            ),
            Origin::Attached { .. } => (None, None, None, None),
        };
        SourceInfo {
            id: state.id.clone(),
            manifest_id: manifest
                .map(|m| m.id.clone())
                .unwrap_or_else(|| state.id.clone()),
            label: manifest
                .map(|m| m.label.clone())
                .unwrap_or_else(|| state.key.clone()),
            key: state.key.clone(),
            project_id,
            project_path,
            command,
            term_id,
            link_hosts: manifest.map(|m| m.link_hosts.clone()).unwrap_or_default(),
        }
    }

    /// Who a trusted source is.
    pub fn info(&self, source_id: &str) -> Result<SourceInfo, String> {
        let inner = self.lock();
        Self::trusted_state(&inner, source_id).map(Self::info_of)
    }

    /// The ports a contained agent of `project_id` may reach through its
    /// gateway: the union of what each trusted source of that project that
    /// declares `gatewayPorts` (a stack runner) lists now. A source that
    /// does not answer contributes nothing, so its ports close.
    pub fn gateway_ports(&self, project_id: u32) -> std::collections::BTreeSet<u16> {
        let asked: Vec<(String, Endpoint)> = {
            let inner = self.lock();
            inner
                .sources
                .values()
                .filter(|s| s.trusted)
                .filter(|s| Self::info_of(s).project_id == Some(project_id))
                .filter_map(|s| {
                    let ep = s.manifest.as_ref()?.gateway_ports.clone()?;
                    Some((s.id.clone(), ep))
                })
                .collect()
        };
        let mut ports = std::collections::BTreeSet::new();
        for (id, ep) in asked {
            let Ok((mut client, _)) = self.client_for(&id) else {
                continue;
            };
            if let Ok(v) = client.get(&ep) {
                ports.extend(
                    v["ports"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| p.as_u64())
                        .filter_map(|p| u16::try_from(p).ok()),
                );
            }
        }
        ports
    }

    /// The ports one stack instance (`<stack>-<slot>`) of `project_id`
    /// lists for its gateways now: only from a trusted source of that
    /// project whose answer names that instance. A source that does not
    /// answer, or names another instance, contributes nothing, so the
    /// ports close.
    pub fn instance_gateway_ports(
        &self,
        project_id: u32,
        instance: &str,
    ) -> std::collections::BTreeSet<u16> {
        let asked: Vec<(String, Endpoint)> = {
            let inner = self.lock();
            inner
                .sources
                .values()
                .filter(|s| s.trusted)
                .filter(|s| Self::info_of(s).project_id == Some(project_id))
                .filter_map(|s| {
                    let ep = s.manifest.as_ref()?.gateway_ports.clone()?;
                    Some((s.id.clone(), ep))
                })
                .collect()
        };
        let mut ports = std::collections::BTreeSet::new();
        for (id, ep) in asked {
            let Ok((mut client, _)) = self.client_for(&id) else {
                continue;
            };
            if let Ok(v) = client.get(&ep) {
                ports.extend(instance_ports(&v, instance));
            }
        }
        ports
    }

    /// The app's own loopback ports: its control surface and every
    /// source's listener. A gateway never forwards one.
    pub fn app_ports(&self) -> Vec<u16> {
        reserved_ports(&self.lock(), 0)
            .into_iter()
            .filter(|p| *p != 0)
            .collect()
    }

    /// Every trusted source, as the runner knows it.
    pub fn trusted_infos(&self) -> Vec<SourceInfo> {
        let inner = self.lock();
        inner
            .sources
            .values()
            .filter(|s| s.trusted && s.manifest.is_some())
            .map(Self::info_of)
            .collect()
    }

    /// The extra roots of every trusted source: `(registry id, path)`.
    pub fn trusted_roots(&self) -> Vec<(String, String)> {
        let inner = self.lock();
        inner
            .sources
            .values()
            .filter(|s| s.trusted)
            .flat_map(|s| {
                s.manifest
                    .iter()
                    .flat_map(|m| m.roots.iter())
                    .map(move |r| (s.id.clone(), r.clone()))
            })
            .collect()
    }

    pub fn prompt_policy(&self, source_id: &str) -> Result<PromptPolicy, String> {
        let inner = self.lock();
        let state = inner
            .sources
            .values()
            .find(|s| s.id == source_id)
            .ok_or_else(|| format!("no source {source_id}"))?;
        Ok(inner
            .store
            .as_ref()
            .map(|st| st.prompt_policy(&state.key))
            .unwrap_or_default())
    }

    pub fn set_prompt_policy(&self, source_id: &str, policy: PromptPolicy) -> Result<(), String> {
        {
            let mut inner = self.lock();
            let key = inner
                .sources
                .values()
                .find(|s| s.id == source_id)
                .map(|s| s.key.clone())
                .ok_or_else(|| format!("no source {source_id}"))?;
            inner
                .store
                .as_mut()
                .ok_or_else(|| "sources store not initialized".to_owned())?
                .set_prompt_policy(&key, policy)?;
        }
        self.emit_sources();
        Ok(())
    }

    /// Whether this source's work item keys join pull requests that mention
    /// them, and with which pattern (blank = the default).
    pub fn set_key_match(
        &self,
        source_id: &str,
        enabled: bool,
        pattern: Option<&str>,
    ) -> Result<(), String> {
        {
            let mut inner = self.lock();
            let key = inner
                .sources
                .values()
                .find(|s| s.id == source_id)
                .map(|s| s.key.clone())
                .ok_or_else(|| format!("no source {source_id}"))?;
            inner
                .store
                .as_mut()
                .ok_or_else(|| "sources store not initialized".to_owned())?
                .set_key_match(&key, enabled, pattern)?;
        }
        self.emit_sources();
        Ok(())
    }

    /// Whether the launch with digest `launch` (see
    /// [`actions::agent_launch_hash`]) must be shown before it runs now:
    /// always under `PromptPolicy::Always`, else until that exact launch
    /// was accepted once.
    pub fn prompt_needs_dialog(&self, source_id: &str, launch: &str) -> Result<bool, String> {
        let inner = self.lock();
        let state = Self::trusted_state(&inner, source_id)?;
        let store = inner
            .store
            .as_ref()
            .ok_or_else(|| "sources store not initialized".to_owned())?;
        Ok(match store.prompt_policy(&state.key) {
            PromptPolicy::Always => true,
            PromptPolicy::FirstTime => !store.prompt_shown(&state.key, launch),
        })
    }

    /// The user accepted the launch with digest `launch`.
    pub fn mark_prompt_shown(&self, source_id: &str, launch: &str) -> Result<(), String> {
        {
            let mut inner = self.lock();
            let key = Self::trusted_state(&inner, source_id)?.key.clone();
            inner
                .store
                .as_mut()
                .ok_or_else(|| "sources store not initialized".to_owned())?
                .mark_prompt_shown(&key, launch)?;
        }
        self.emit_sources();
        Ok(())
    }

    /// The cached payload a view name addresses: a view's last answer, or,
    /// for `panel:<path>`, the last page of that panel. A panel page counts
    /// only while a cached view payload still names its path.
    fn cached_payload(state: &SourceState, view: &str) -> Result<Value, String> {
        if let Some(path) = view.strip_prefix(PANEL_VIEW_PREFIX) {
            if !state.names_panel(path) {
                return Err(format!("source {} names no panel at `{path}`", state.id));
            }
            return state.panels.get(path).cloned().ok_or_else(|| {
                format!(
                    "source {} has no page at `{path}` yet; open it first",
                    state.id
                )
            });
        }
        state
            .views
            .get(view)
            .and_then(|v| v.payload.clone())
            .ok_or_else(|| format!("source {} has no `{view}` data yet", state.id))
    }

    /// The actions `view`'s page header offers: the trusted manifest's
    /// `headerActions` for it (none on a panel page).
    fn header_actions<'a>(manifest: &'a Manifest, view: &str) -> &'a [SourceAction] {
        manifest
            .views
            .get(view)
            .map(|v| v.header_actions.as_slice())
            .unwrap_or_default()
    }

    /// The actions under `key` in the cached `view` payload (or panel page,
    /// `panel:<path>`), judged. A mutating endpoint without a confirm is
    /// left out (logged once). The view's own (`key` = None) start with the
    /// header actions its manifest declares, offered before the first
    /// answer too; a payload action reusing one of their ids is left out,
    /// so an id names one action.
    pub fn actions(
        &self,
        source_id: &str,
        view: &str,
        key: Option<&str>,
        tools: &[AgentTool],
        roots: &[Root],
    ) -> Result<Vec<ActionDto>, String> {
        let (found, hosts, label, policy, shown) = {
            let inner = self.lock();
            let state = Self::trusted_state(&inner, source_id)?;
            let manifest = state.manifest.as_ref().expect("trusted implies a manifest");
            let header = match key {
                None => Self::header_actions(manifest, view),
                Some(_) => &[],
            };
            let payload = match Self::cached_payload(state, view) {
                Ok(payload) => payload,
                Err(_) if !header.is_empty() => Value::Null,
                Err(e) => return Err(e),
            };
            let mut found: Vec<SourceAction> = header.to_vec();
            found.extend(
                actions_for(&payload, key)
                    .into_iter()
                    .map(|f| f.action)
                    .filter(|a| !header.iter().any(|h| h.id() == a.id())),
            );
            let store = inner.store.as_ref();
            (
                found,
                manifest.link_hosts.clone(),
                manifest.label.clone(),
                store
                    .map(|s| s.prompt_policy(&state.key))
                    .unwrap_or_default(),
                store
                    .map(|s| s.prompts_shown(&state.key))
                    .unwrap_or_default(),
            )
        };
        let lan = crate::lan_links::allowed();
        let ctx = VerdictContext {
            tools,
            roots,
            link_hosts: &hosts,
            lan: &lan,
        };
        let blocks = self.data_safety_blocks();
        let mut out = Vec::new();
        let mut hide: Vec<String> = Vec::new();
        for action in found {
            let verdict = data_safety_verdict(&action, action_verdict(&action, &ctx), &blocks);
            if verdict.hidden {
                hide.push(action.id().to_owned());
                continue;
            }
            let prompt_hash = actions::agent_action_hash(&action, tools, roots);
            let needs_prompt = matches!(action, SourceAction::Agent { .. })
                && match policy {
                    PromptPolicy::Always => true,
                    PromptPolicy::FirstTime => !prompt_hash
                        .as_ref()
                        .is_some_and(|h| shown.iter().any(|s| s == h)),
                };
            out.push(ActionDto {
                action,
                verdict,
                needs_prompt,
                prompt_hash,
            });
        }
        if !hide.is_empty() {
            let mut inner = self.lock();
            if let Some(state) = inner.sources.values_mut().find(|s| s.id == source_id) {
                for id in hide {
                    if state.unconfirmable_logged.insert(id.clone()) {
                        log::warn!("[sources] {label}: action `{id}` mutates without a confirm text and is not offered");
                    }
                }
            }
        }
        Ok(out)
    }

    /// The action `action_id` under `key` in the cached `view` payload, with
    /// the source it belongs to. The runner judges it again before acting.
    pub fn action(
        &self,
        source_id: &str,
        view: &str,
        key: Option<&str>,
        action_id: &str,
    ) -> Result<(SourceAction, SourceInfo), String> {
        self.action_for_call(source_id, view, key, action_id)
            .map(|(action, info, _)| (action, info))
    }

    /// [`Sources::action`] plus what its call's `target` carries: for an
    /// action of a work entry that adds to another source's item, that item's
    /// owner and the owner's row as last received.
    pub fn action_for_call(
        &self,
        source_id: &str,
        view: &str,
        key: Option<&str>,
        action_id: &str,
    ) -> Result<(SourceAction, SourceInfo, CallTarget), String> {
        let inner = self.lock();
        let state = Self::trusted_state(&inner, source_id)?;
        let manifest = state.manifest.as_ref().expect("trusted implies a manifest");
        // The view's header actions first, as they are listed first: the id
        // the button showed is the action that runs.
        if key.is_none() {
            if let Some(action) = Self::header_actions(manifest, view)
                .iter()
                .find(|a| a.id() == action_id)
            {
                return Ok((action.clone(), Self::info_of(state), CallTarget::default()));
            }
        }
        let payload = Self::cached_payload(state, view)?;
        let found = find_action(&payload, key, action_id).ok_or_else(|| {
            format!(
                "source {} offers no action `{action_id}` on {} of its `{view}` view",
                state.id,
                key.map(|k| format!("`{k}`"))
                    .unwrap_or_else(|| "the view itself".to_owned())
            )
        })?;
        let info = Self::info_of(state);
        Ok((
            found.action,
            info.clone(),
            Self::row_target(&inner, &info, &payload, view, key),
        ))
    }

    /// What a call naming the `view` row `key` of a source's payload
    /// carries about that row, whichever of the row's actions it is (its
    /// own, a section's, a banner's): for a work entry that adds to
    /// another source's item, that owner, its key and its row as last
    /// received (no row while the owner does not list it); for a row the
    /// source owns itself (a work item, a pull request), the source and the
    /// row as it sent it. Nothing for the view's own actions.
    fn row_target(
        inner: &Inner,
        info: &SourceInfo,
        payload: &Value,
        view: &str,
        key: Option<&str>,
    ) -> CallTarget {
        let Some(key) = key else {
            return CallTarget::default();
        };
        if view == "work" {
            if let Some((owner, owner_key)) =
                actions::work_entry(payload, key).and_then(actions::overlay_ref)
            {
                let row = Self::owner_row(inner, owner, "work", owner_key);
                let prs = row
                    .as_ref()
                    .map(|(state, row)| Self::joined_prs(inner, state, row, owner_key));
                return CallTarget {
                    key: Some(owner_key.to_owned()),
                    source: Some(owner.to_owned()),
                    item: row.map(|(_, row)| row),
                    prs,
                };
            }
        }
        if view == "work" || view == "prs" {
            if let Some(row) = actions::owned_row(payload, view, key) {
                return CallTarget {
                    key: Some(key.to_owned()),
                    source: Some(info.manifest_id.clone()),
                    item: Some(row.clone()),
                    prs: None,
                };
            }
        }
        CallTarget::default()
    }

    /// The pull requests of every trusted source's PRs view that join the
    /// work item `row` (`key`) of `owner`, keyed in branches and titles as
    /// the owner's key matching says (see [`actions::joined_prs`]).
    fn joined_prs(inner: &Inner, owner: &SourceState, row: &Value, key: &str) -> Vec<Value> {
        let key_in_branch = inner
            .store
            .as_ref()
            .map(|s| s.key_match(&owner.key).enabled)
            .unwrap_or(true);
        let payloads = inner
            .sources
            .values()
            .filter(|s| s.trusted)
            .filter_map(|s| s.views.get("prs")?.payload.as_ref());
        actions::joined_prs(row, key, key_in_branch, payloads)
    }

    /// Keep the question `preview` was shown with under `slot`.
    pub fn keep_preview(&self, slot: String, preview: actions::Preview) {
        let mut inner = self.lock();
        let now = std::time::Instant::now();
        inner
            .previews
            .retain(|_, (at, _)| now.duration_since(*at) < PREVIEW_TTL);
        while inner.previews.len() >= PREVIEWS_MAX {
            let oldest = inner
                .previews
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => inner.previews.remove(&k),
                None => break,
            };
        }
        inner.previews.insert(slot, (now, preview));
    }

    /// The question last shown under `slot`, taken (a confirm answers one
    /// question once); `None` when none was, or it is too old.
    pub fn take_preview(&self, slot: &str) -> Option<actions::Preview> {
        let (at, p) = self.lock().previews.remove(slot)?;
        (at.elapsed() < PREVIEW_TTL).then_some(p)
    }

    /// The row `key` of the `view` that the trusted source with manifest id
    /// `owner` itself lists, as last received, with that source. Sources are
    /// asked in listing order (the Settings order), so the first one that
    /// lists the row answers.
    fn owner_row<'a>(
        inner: &'a Inner,
        owner: &str,
        view: &str,
        key: &str,
    ) -> Option<(&'a SourceState, Value)> {
        inner
            .sources
            .values()
            .filter(|s| s.trusted && s.manifest.as_ref().is_some_and(|m| m.id == owner))
            .find_map(|s| {
                let payload = s.views.get(view)?.payload.as_ref()?;
                actions::owned_row(payload, view, key).map(|row| (s, row.clone()))
            })
    }

    /// The item actions `source_id` offers on the `view` row `key` of the
    /// source `owner_id`, their confirm texts filled from that row, and the
    /// call target. Refused when either source is not trusted, when the owner
    /// is the declaring source itself, or when the owner does not list the
    /// row. Empty when the declaring source already adds to the row (its
    /// overlay brings its own actions) or offers nothing there.
    fn item_actions_on(
        inner: &Inner,
        source_id: &str,
        view: &str,
        owner_id: &str,
        key: &str,
    ) -> Result<(Vec<SourceAction>, SourceInfo, CallTarget), String> {
        let state = Self::trusted_state(inner, source_id)?;
        let owner = Self::trusted_state(inner, owner_id)?;
        if owner.id == state.id {
            return Err(format!(
                "source {} offers its item actions on other sources' rows only",
                state.id
            ));
        }
        let manifest = state.manifest.as_ref().expect("trusted implies a manifest");
        let owner_manifest = owner.manifest.as_ref().expect("trusted implies a manifest");
        let row = owner
            .views
            .get(view)
            .and_then(|v| v.payload.as_ref())
            .and_then(|p| actions::owned_row(p, view, key))
            .ok_or_else(|| {
                format!(
                    "{} lists no `{key}` in its `{view}` view",
                    owner_manifest.label
                )
            })?;
        let target = CallTarget {
            key: Some(key.to_owned()),
            source: Some(owner_manifest.id.clone()),
            item: Some(row.clone()),
            prs: (view == "work").then(|| Self::joined_prs(inner, owner, row, key)),
        };
        let adds_to_it = view == "work"
            && state
                .views
                .get("work")
                .and_then(|v| v.payload.as_ref())
                .is_some_and(|p| actions::has_overlay(p, &owner_manifest.id, key));
        if adds_to_it {
            return Ok((Vec::new(), Self::info_of(state), target));
        }
        let title = row.get("title").and_then(Value::as_str);
        // `{source}` names the row's owner by the name it is shown by, so
        // the question reads the way the owner's chip does.
        let owner_label = shown_labels(inner)
            .remove(&owner.id)
            .unwrap_or_else(|| owner_manifest.label.clone());
        let offered = manifest
            .item_actions
            .iter()
            .filter(|a| a.offered_on(view, &owner_manifest.id))
            .map(|a| match &a.action {
                SourceAction::Endpoint {
                    id,
                    label,
                    mutates,
                    confirm,
                    params,
                    note,
                    inputs,
                    disabled,
                    preview,
                } => SourceAction::Endpoint {
                    id: id.clone(),
                    label: label.clone(),
                    mutates: *mutates,
                    confirm: confirm
                        .as_deref()
                        .map(|c| actions::fill_confirm(c, key, title, &owner_label)),
                    params: params.clone(),
                    note: *note,
                    inputs: inputs.clone(),
                    disabled: disabled.clone(),
                    preview: *preview,
                },
                other => other.clone(),
            })
            .collect();
        Ok((offered, Self::info_of(state), target))
    }

    /// The judged item actions `source_id` offers on the `view` row `key`
    /// of the source `owner_id` (see [`Sources::item_actions_on`]).
    pub fn item_actions(
        &self,
        source_id: &str,
        view: &str,
        owner_id: &str,
        key: &str,
        tools: &[AgentTool],
        roots: &[Root],
    ) -> Result<Vec<ActionDto>, String> {
        let (offered, info) = {
            let inner = self.lock();
            let (offered, info, _) = Self::item_actions_on(&inner, source_id, view, owner_id, key)?;
            (offered, info)
        };
        let lan = crate::lan_links::allowed();
        let ctx = VerdictContext {
            tools,
            roots,
            link_hosts: &info.link_hosts,
            lan: &lan,
        };
        let blocks = self.data_safety_blocks();
        Ok(offered
            .into_iter()
            .map(|action| {
                let verdict = data_safety_verdict(&action, action_verdict(&action, &ctx), &blocks);
                ActionDto {
                    action,
                    verdict,
                    needs_prompt: false,
                    prompt_hash: None,
                }
            })
            .collect())
    }

    /// The item action `action_id` of `source_id` on the `view` row `key` of
    /// `owner_id`, for the runner. Only an id the source's trusted manifest
    /// declares for that row can be named: the webview cannot invent one.
    pub fn item_action(
        &self,
        source_id: &str,
        view: &str,
        owner_id: &str,
        key: &str,
        action_id: &str,
    ) -> Result<(SourceAction, SourceInfo, CallTarget), String> {
        let inner = self.lock();
        let (offered, info, target) =
            Self::item_actions_on(&inner, source_id, view, owner_id, key)?;
        let action = offered.into_iter().find(|a| a.id() == action_id).ok_or_else(|| {
            format!("source {} offers no item action `{action_id}` on `{key}` of that source's `{view}` view", info.id)
        })?;
        Ok((action, info, target))
    }

    /// Rule for links a trusted source hands over: on a host the user
    /// trusted with the manifest, https — or plain http to this machine, or
    /// to a host on their own network they allowed with their key (see `sources::links`). A plain-http name is looked up here, with a
    /// deadline, after the lock is released; call it off the UI thread.
    pub fn link_check(&self, source_id: &str, url: &str) -> Result<(), String> {
        let hosts = {
            let inner = self.lock();
            let state = Self::trusted_state(&inner, source_id)?;
            state
                .manifest
                .as_ref()
                .map(|m| m.link_hosts.clone())
                .unwrap_or_default()
        };
        links::source_link_check(url, &hosts, &crate::lan_links::allowed()).map(|_| ())
    }

    /// A fresh, verified client for a trusted source, plus its manifest.
    /// Built per call (a POST must never ride a stale keep-alive), off the
    /// lock.
    fn client_for(&self, source_id: &str) -> Result<(SourceClient, Manifest), String> {
        let (origin, manifest) = {
            let inner = self.lock();
            let state = Self::trusted_state(&inner, source_id)?;
            (
                state.origin.clone(),
                state.manifest.clone().expect("trusted implies a manifest"),
            )
        };
        let client = match &origin {
            Origin::Launched { addr, token, .. } => SourceClient::new(addr, token)?,
            Origin::Attached {
                addr, token_file, ..
            } => {
                let (token, _) = read_attached_token(token_file)?;
                SourceClient::new(addr, &token)?
            }
        };
        Ok((client, manifest))
    }

    /// `POST {actions}` with the app's runs-jobs header and who asked
    /// ([`ACTOR_HEADER`]). The status is the outcome: 200 done, 202
    /// started, 503 uncertain, anything else the source's refusal.
    /// What a person's proof to `source_id` is bound to: the address the
    /// app reaches it at (what the launch MAC names as the instance) and,
    /// for a stack runner the app launched, its proof key.
    pub fn proof_binding(&self, source_id: &str) -> Option<(String, Option<[u8; 32]>)> {
        let inner = self.lock();
        let state = inner.sources.values().find(|s| s.id == source_id)?;
        Some(match &state.origin {
            Origin::Launched {
                addr, proof_key, ..
            } => (addr.clone(), *proof_key),
            Origin::Attached { addr, .. } => (addr.clone(), None),
        })
    }

    /// What a forge write of `source_id` is judged against: its trusted
    /// manifest's writes and the broker services its launch declares (none
    /// for an attached source, which has no link to the broker, or for one
    /// whose folder changed since it was trusted).
    pub fn write_target(&self, source_id: &str) -> Result<(writes::Writes, Vec<String>), String> {
        let inner = self.lock();
        let state = Self::trusted_state(&inner, source_id)?;
        let manifest = state.manifest.as_ref().expect("trusted implies a manifest");
        let services = match (&state.origin, &state.launch_content) {
            (Origin::Launched { .. }, Some(content)) if !state.folder_changed => content.services(),
            _ => Vec::new(),
        };
        Ok((manifest.writes.clone(), services))
    }

    /// `POST <path>` of one of the trusted source's declared writes, with
    /// who asked ([`ACTOR_HEADER`]). Only [`crate::source_actions`] calls
    /// it, after the write's gate.
    pub fn post_write(
        &self,
        source_id: &str,
        path: &Endpoint,
        body: &Value,
        actor: &CallActor,
    ) -> Result<PostReply, String> {
        let (mut client, manifest) = self.client_for(source_id)?;
        // The path must still be one the trusted manifest declares.
        if !manifest.writes.endpoints.iter().any(|e| e.path == *path) {
            return Err("that write is not one the source declares".into());
        }
        automation_request(source_id, actor)?;
        let who = actor.header_value();
        client
            .post(path, &[(ACTOR_HEADER, who.as_str())], body)
            .map_err(|e| e.to_string())
    }

    pub fn call_endpoint(
        &self,
        source_id: &str,
        body: &Value,
        actor: &CallActor,
    ) -> Result<PostReply, String> {
        let (mut client, manifest) = self.client_for(source_id)?;
        let endpoint = manifest
            .actions
            .ok_or_else(|| "this source declares no `actions` endpoint".to_owned())?;
        automation_request(source_id, actor)?;
        let who = actor.header_value();
        client
            .post(
                &endpoint,
                &[RUNS_JOBS_HEADER, (ACTOR_HEADER, who.as_str())],
                body,
            )
            .map_err(|e| e.to_string())
    }

    fn job_endpoint(manifest: &Manifest, job_id: &str) -> Result<Endpoint, String> {
        let jobs = manifest
            .jobs
            .as_ref()
            .ok_or_else(|| "this source declares no `jobs` endpoint".to_owned())?;
        if !jobs.has_placeholder("id") {
            return Err("the source's `jobs` path has no `{id}` placeholder".into());
        }
        Ok(jobs.with_placeholder("id", job_id))
    }

    /// `GET jobs/{id}`: `{state, log?}`.
    pub fn job_get(&self, source_id: &str, job_id: &str) -> Result<Value, String> {
        let (mut client, manifest) = self.client_for(source_id)?;
        client
            .get(&Self::job_endpoint(&manifest, job_id)?)
            .map_err(|e| e.to_string())
    }

    /// `POST jobs/{id}` with a run's exit report.
    pub fn job_report(
        &self,
        source_id: &str,
        job_id: &str,
        report: &Value,
    ) -> Result<PostReply, String> {
        let (mut client, manifest) = self.client_for(source_id)?;
        client
            .post(&Self::job_endpoint(&manifest, job_id)?, &[], report)
            .map_err(|e| e.to_string())
    }

    /// Fetch a panel. `path` must be the `endpoint` of a `panel` action in
    /// one of the source's cached view payloads — the payload is the closed
    /// list for panels, as the manifest is for views — and must pass the
    /// same path rules. The page is kept (see [`PANEL_CACHE_CAP`]) so its
    /// own actions can be judged and run as the `panel:<path>` view.
    pub fn panel(&self, source_id: &str, path: &str) -> Result<Value, String> {
        let (endpoint, generation) = {
            let inner = self.lock();
            let state = Self::trusted_state(&inner, source_id)?;
            if !state.names_panel(path) {
                return Err(format!("source {} names no panel at `{path}`", state.id));
            }
            (Endpoint::named_in_payload(path)?, state.generation)
        };
        let (mut client, _) = self.client_for(source_id)?;
        let page = client.get(&endpoint).map_err(|e| e.to_string())?;
        if page.is_object() {
            let mut inner = self.lock();
            // A source relaunched or re-trusted meanwhile keeps nothing from
            // before; the page is still returned for this one look.
            if let Some(state) = inner
                .sources
                .values_mut()
                .find(|s| s.id == source_id && s.generation == generation && s.trusted)
            {
                state.panels.put(path, page.clone());
            }
        }
        Ok(page)
    }

    /// Record a job the source started.
    pub fn job_started(&self, source_id: &str, job: JobRecord) {
        let job_id = job.job_id.clone();
        {
            let mut inner = self.lock();
            let Some(state) = inner.sources.values_mut().find(|s| s.id == source_id) else {
                return;
            };
            state.jobs.retain(|j| j.job_id != job.job_id);
            state.jobs.push(job);
            // Finished jobs roll off; running ones stay.
            while state.jobs.len() > JOB_LOG_CAP {
                match state.jobs.iter().position(|j| j.state != "running") {
                    Some(i) => {
                        state.jobs.remove(i);
                    }
                    None => break,
                }
            }
        }
        self.emit(json!({"event": "job", "source_id": source_id, "job_id": job_id}));
    }

    /// Update a job record in place.
    pub fn job_update(&self, source_id: &str, job_id: &str, update: impl FnOnce(&mut JobRecord)) {
        {
            let mut inner = self.lock();
            let Some(state) = inner.sources.values_mut().find(|s| s.id == source_id) else {
                return;
            };
            let Some(job) = state.jobs.iter_mut().find(|j| j.job_id == job_id) else {
                return;
            };
            update(job);
        }
        self.emit(json!({"event": "job", "source_id": source_id, "job_id": job_id}));
    }

    pub fn job(&self, source_id: &str, job_id: &str) -> Option<JobRecord> {
        let inner = self.lock();
        inner
            .sources
            .values()
            .find(|s| s.id == source_id)?
            .jobs
            .iter()
            .find(|j| j.job_id == job_id)
            .cloned()
    }

    /// Every job of `source_id` this app knows of.
    pub fn jobs(&self, source_id: &str) -> Vec<JobRecord> {
        let inner = self.lock();
        inner
            .sources
            .values()
            .find(|s| s.id == source_id)
            .map(|s| s.jobs.clone())
            .unwrap_or_default()
    }

    /// The jobs running in a pane of this app now, as `(label, started)`:
    /// quitting would end them part-way, so the app asks first.
    pub fn running_pane_jobs(&self) -> Vec<(String, String)> {
        let inner = self.lock();
        inner
            .sources
            .values()
            .flat_map(|s| s.jobs.iter())
            .filter(|j| j.run && j.state == "running")
            .map(|j| {
                (
                    j.label.clone().unwrap_or_else(|| j.action_id.clone()),
                    j.started_utc.clone(),
                )
            })
            .collect()
    }

    /// Whether the app is shutting down (job threads end then).
    pub fn is_shutting_down(&self) -> bool {
        self.lock().shutting_down
    }

    /// Poll every view of `source_id` again now, not at its next interval:
    /// an action the source just did may have changed what they show (an
    /// acknowledgement that lifts a data-safety block should not wait out a
    /// two-minute poll).
    pub fn refresh_soon(&self, source_id: &str) {
        {
            let mut inner = self.lock();
            if let Some(state) = inner.sources.values_mut().find(|s| s.id == source_id) {
                for view in state.views.values_mut() {
                    view.next_due_ms = 0;
                }
            }
        }
        self.notify();
    }

    /// The person asked to see fresh data now (a page's Refresh, Settings,
    /// the control API): queue a poll of the views of `source_id` (or of
    /// every source that polls now, with `None`) named in `views` (every
    /// view, with `None`). Debounced per view by [`manual_refresh_outcome`]:
    /// one polling now is joined, not queued again, and one whose poll
    /// started less than [`MANUAL_REFRESH_GAP`] ago is left alone, so
    /// repeated clicks never hammer the source.
    ///
    /// A named source that is unknown, untrusted or not polling now (still
    /// starting, waiting to reconnect, its process gone, needing an update)
    /// is an error and nothing is queued; so is a named source serving none
    /// of `views`. Without a source, those are skipped, and finding none
    /// left to refresh is the error.
    pub fn refresh(
        &self,
        source_id: Option<&str>,
        views: Option<&[String]>,
    ) -> Result<RefreshReport, String> {
        let wanted = |name: &str| views.is_none_or(|vs| vs.iter().any(|v| v == name));
        let (report, joined) = {
            let mut inner = self.lock();
            if inner.shutting_down {
                return Err("the app is shutting down; nothing is polled".into());
            }
            if let Some(id) = source_id {
                let state = inner
                    .sources
                    .values()
                    .find(|s| s.id == id)
                    .ok_or_else(|| format!("no source {id}"))?;
                if let Some(why) = refresh_refusal(state) {
                    return Err(why);
                }
                if !state.views.keys().any(|name| wanted(name)) {
                    return Err(match views {
                        Some(vs) => format!(
                            "{} serves no {} view",
                            raw_label(state),
                            vs.iter()
                                .map(|v| format!("`{v}`"))
                                .collect::<Vec<_>>()
                                .join(" or ")
                        ),
                        None => format!("{} serves no views yet", raw_label(state)),
                    });
                }
            }
            let now = epoch_ms();
            let mut report = RefreshReport::default();
            let mut joined = Vec::new();
            for state in inner.sources.values_mut() {
                if source_id.is_some_and(|id| id != state.id) || refresh_refusal(state).is_some() {
                    continue;
                }
                for (name, view) in state.views.iter_mut().filter(|(n, _)| wanted(n)) {
                    let outcome = manual_refresh_outcome(view.refreshing, view.started_ms, now);
                    match outcome {
                        RefreshOutcome::Queued => view.next_due_ms = 0,
                        RefreshOutcome::Refreshing => joined.push((state.id.clone(), name.clone())),
                        RefreshOutcome::JustRefreshed => {}
                    }
                    report.views.push(ViewRefresh {
                        source_id: state.id.clone(),
                        view: name.clone(),
                        outcome,
                    });
                }
            }
            (report, joined)
        };
        if report.views.is_empty() {
            return Err(match views {
                Some(vs) => format!(
                    "nothing to refresh: no trusted source that is polling now serves {}",
                    vs.join(", ")
                ),
                None => "nothing to refresh: no trusted source is polling now".into(),
            });
        }
        if report
            .views
            .iter()
            .any(|v| v.outcome == RefreshOutcome::Queued)
        {
            self.notify();
        }
        // A page that missed its view's start (it was opened mid-poll) still
        // learns that the refresh it asked for is running.
        for (source_id, view) in joined {
            self.emit(json!({"event": "view", "source_id": source_id, "view": view}));
        }
        Ok(report)
    }

    // ---- data safety ------------------------------------------------------------

    /// The data-safety blocks in force (see [`crate::data_safety`]), one per
    /// source:
    ///
    /// - a source that answered its Environment view since the app started:
    ///   the block of its LAST payload, which counts while the source is
    ///   down, untrusted or failing its Environment poll (marked as the last
    ///   known one), until it answers with one that lifts it;
    /// - one that has not answered yet: the verdict saved from its last
    ///   answer before ([`verdicts`]), last known; one saved as not blocking
    ///   allows;
    /// - a trusted stack source (manifest id `stack:…`) with no saved
    ///   verdict, a new one or one never heard from: its folder is blocked
    ///   until its first answer; so is one remembered as a stack from an
    ///   earlier trusted manifest, from its launch on, before (or without)
    ///   a trusted manifest this run;
    /// - a saved verdict of a source not registered (yet) this run, last
    ///   known.
    ///
    /// Each source can hold two blocks at once, its `dataSafety` and its
    /// `secretScan`; both follow these rules, each on its own. The "never
    /// heard from" hold is data safety's alone (it already keeps agents out
    /// of the whole folder until the first answer, which carries both).
    pub fn data_safety_blocks(&self) -> Vec<ActiveBlock> {
        let inner = self.lock();
        let saved = |id: &str| inner.verdicts.as_ref().and_then(|v| v.get(id));
        let remembered = |id: &str| inner.verdicts.as_ref().and_then(|v| v.stack(id));
        let mut out = Vec::new();
        for state in inner.sources.values() {
            let info = Self::info_of(state);
            let fallback = state
                .launch_folder
                .clone()
                .or_else(|| info.project_path.clone());
            let view = state.views.get(ENVIRONMENT_VIEW);
            if let Some(payload) = view.and_then(|v| v.payload.as_ref()) {
                let current = state.trusted
                    && state.status == SourceStatus::Up
                    && view.is_some_and(|v| v.last_error.is_none());
                for block in [parse_block(payload), parse_secret_block(payload)]
                    .into_iter()
                    .flatten()
                {
                    out.extend(active_block(
                        &state.id,
                        &info.label,
                        &block,
                        current,
                        fallback.as_deref(),
                    ));
                }
                continue;
            }
            match saved(&state.id) {
                Some(v) => {
                    let label = state
                        .manifest
                        .as_ref()
                        .map(|m| m.label.as_str())
                        .unwrap_or(&v.source_label);
                    out.extend(saved_blocks(&state.id, label, v));
                }
                None => out.extend(Self::unheard_block(
                    state,
                    &info,
                    fallback,
                    remembered(&state.id),
                )),
            }
        }
        if let Some(store) = &inner.verdicts {
            for (id, v) in store.all() {
                if !inner.sources.values().any(|s| &s.id == id) {
                    let removed = store.undeclared(id).is_some();
                    for wire in [v.block.as_ref(), v.secret_scan.as_ref()]
                        .into_iter()
                        .flatten()
                    {
                        let Some(mut b) =
                            active_block(id, &v.source_label, wire, false, v.fallback.as_deref())
                        else {
                            continue;
                        };
                        if removed {
                            b.reason = data_safety::removed_reason(wire);
                        }
                        out.push(b);
                    }
                }
            }
        }
        out
    }

    /// A stack source that has never sent a verdict (none saved, no answer
    /// yet): its folder is kept from agents until it answers. A stack is one
    /// whose trusted manifest says so, or, before such a manifest is in
    /// hand, one `remembered` as a stack from an earlier one.
    fn unheard_block(
        state: &SourceState,
        info: &SourceInfo,
        folder: Option<PathBuf>,
        remembered: Option<&RememberedStack>,
    ) -> Option<ActiveBlock> {
        let (manifest_id, label) = match state.manifest.as_ref() {
            Some(manifest) if state.trusted && is_stack_manifest(manifest) => {
                (manifest.id.as_str(), info.label.as_str())
            }
            _ => {
                let r = remembered?;
                (r.manifest_id.as_str(), r.source_label.as_str())
            }
        };
        let folder = folder?;
        Some(ActiveBlock {
            kind: data_safety::BlockKind::DataSafety,
            source_id: state.id.clone(),
            source_label: label.to_owned(),
            instance: manifest_id
                .strip_prefix(STACK_SOURCE_PREFIX)
                .unwrap_or(manifest_id)
                .to_owned(),
            state: data_safety::UNHEARD_STATE.to_owned(),
            current: false,
            reason: data_safety::unheard_reason(label),
            folders: vec![crate::roots::display(&folder)],
            bound: None,
            component: None,
            ack_action_id: None,
            covered: vec![folder],
        })
    }
}

/// The manifest id prefix of a stack source: one whose data safety is
/// enforced from before its first answer.
pub const STACK_SOURCE_PREFIX: &str = "stack:";

/// A stack source: a `stack:…` manifest id serving the Environment view
/// (one that serves none could never answer, so is never held to it).
fn is_stack_manifest(manifest: &Manifest) -> bool {
    manifest.id.starts_with(STACK_SOURCE_PREFIX) && manifest.views.contains_key(ENVIRONMENT_VIEW)
}

/// Keep what the source `key`'s manifest, now trusted, says about being a
/// stack, for its next launch: set when it is one, cleared when it is not.
/// A manifest that is not trusted changes nothing (fail closed).
fn remember_kind(inner: &mut Inner, key: &str) {
    let Some(state) = inner.sources.get(key) else {
        return;
    };
    let Some(manifest) = state.manifest.as_ref().filter(|_| state.trusted) else {
        return;
    };
    let stack = is_stack_manifest(manifest).then(|| RememberedStack {
        manifest_id: manifest.id.clone(),
        source_label: manifest.label.clone(),
    });
    let id = state.id.clone();
    if let Some(store) = inner.verdicts.as_mut() {
        if let Err(e) = store.set_stack(&id, stack) {
            log::warn!("[data-safety] cannot keep whether {id} is a stack source: {e}");
        }
    }
}

/// A saved verdict's blocks in force (data safety and secret scan), as the
/// last known ones.
fn saved_blocks(id: &str, label: &str, v: &SavedVerdict) -> Vec<ActiveBlock> {
    [v.block.as_ref(), v.secret_scan.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|b| active_block(id, label, b, false, v.fallback.as_deref()))
        .collect()
}

/// An agent action whose folder data safety blocks is disabled with the
/// reason: the launch would be refused anyway, and the button says so first.
fn data_safety_verdict(
    action: &SourceAction,
    mut verdict: ActionVerdict,
    blocks: &[ActiveBlock],
) -> ActionVerdict {
    if let (SourceAction::Agent { .. }, true, Some(cwd)) =
        (action, verdict.enabled, verdict.cwd.as_ref())
    {
        if let Some(b) = data_safety::blocking(blocks, cwd) {
            verdict.enabled = false;
            verdict.reason = Some(data_safety::disabled_text(b));
        }
    }
    verdict
}

enum RunEnd {
    Cancelled,
    Failed,
}

/// The opaque id of the source with trust key `key`: the same on every run.
pub(crate) fn source_id_of(key: &str) -> String {
    project_model::hash::content_hash(key.as_bytes())[..16].to_owned()
}

fn fresh_state(key: &str, origin: Origin) -> SourceState {
    SourceState {
        key: key.to_owned(),
        id: source_id_of(key),
        generation: 0,
        origin,
        status: SourceStatus::Starting,
        last_error: None,
        manifest: None,
        trust: None,
        trusted: false,
        views: BTreeMap::new(),
        unconfirmable_logged: Default::default(),
        jobs: Vec::new(),
        panels: PanelCache::default(),
        launch_folder: None,
        owner_sent: BTreeMap::new(),
        launch_content: None,
        folder_changed: false,
        folder_watch: None,
        waiting_since_ms: None,
        answered: false,
        link_secret: None,
        started_at: None,
        retry_pending: false,
        retried: false,
        notices: NoticeSet::default(),
        polling: None,
    }
}

/// A wait as people say it: "45 s", "10 min", "1 min 30 s".
fn wait_text(d: Duration) -> String {
    let secs = d.as_secs();
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// A loopback port for a new launch that is none of `taken` (the app's own
/// ports and every address already handed to a source). Ports are released
/// before the source binds them, so two sources started back to back could
/// otherwise be handed the same one and the slower one fail to bind.
fn launch_port(taken: &[u16]) -> Result<u16, String> {
    let mut last = 0;
    for _ in 0..16 {
        last = free_loopback_port()?;
        if !taken.contains(&last) {
            return Ok(last);
        }
    }
    Err(format!(
        "cannot pick a loopback port: the system kept handing out port {last}, which another source already has"
    ))
}

/// Bind an ephemeral loopback port and release it. The source binds the same
/// port a moment later; the window in between is the usual one every
/// "pick a free port" scheme has, and the identity check is what makes a
/// hijack of that window harmless (the token never reaches the hijacker).
fn free_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("cannot pick a loopback port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    drop(listener);
    Ok(port)
}

/// The attached token: the file's trimmed content, which must decode as the
/// 32-byte token. On Unix a file another user can read is refused outright
/// (that user could then impersonate the source to the app). Elsewhere the
/// permission model is not checked and the listing says so.
pub fn read_attached_token(path: &Path) -> Result<(String, Option<String>), String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot read the token file {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    let warning = token_file_permission_check(path, &meta)?;
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read the token file {}: {e}", path.display()))?;
    let token = text.trim().to_owned();
    if identity::decode_token(&token).is_none() {
        return Err(format!(
            "{} does not hold a 64-character lowercase hex token",
            path.display()
        ));
    }
    Ok((token, warning))
}

#[cfg(unix)]
fn token_file_permission_check(
    path: &Path,
    meta: &std::fs::Metadata,
) -> Result<Option<String>, String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "the token file {} is readable by other users (mode {mode:o}); make it owner-only (chmod 600) first",
            path.display()
        ));
    }
    Ok(None)
}

#[cfg(not(unix))]
fn token_file_permission_check(
    path: &Path,
    _meta: &std::fs::Metadata,
) -> Result<Option<String>, String> {
    Ok(Some(format!(
        "the permissions of {} were not checked on this platform; keep it in a folder only your account can read",
        path.display()
    )))
}

// ---- DTOs ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcesListing {
    pub sources: Vec<SourceDto>,
    /// Rail views the user switched off (data and trust kept).
    pub hidden_views: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OriginDto {
    Launched {
        /// `null` for a command of the workspace file.
        project_id: Option<u32>,
        project_path: String,
        command: String,
    },
    Attached {
        addr: String,
        token_file: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceDto {
    pub id: String,
    /// The manifest's label once it arrived, else the command name or address.
    pub label: String,
    pub origin: OriginDto,
    pub status: SourceStatus,
    pub last_error: Option<String>,
    pub trusted: bool,
    /// What the trust dialog shows (present once the manifest arrived).
    pub trust: Option<TrustSummary>,
    /// `source.id` / `source.version` from the manifest.
    pub manifest_id: Option<String>,
    pub version: Option<String>,
    pub views: Vec<ViewDto>,
    /// Platform caveats about an attached token file.
    pub warning: Option<String>,
    /// When this source's agent prompts are shown before a run.
    pub prompt_policy: PromptPolicy,
    /// Launch digests (see [`ActionDto::prompt_hash`]) the user has
    /// already accepted once.
    pub prompts_shown: Vec<String>,
    /// The jobs started from this source, oldest first.
    pub jobs: Vec<JobRecord>,
    /// Whether its work item keys join pull requests that mention them.
    pub key_match: KeyMatch,
    /// For a launched source, the folder its trust is tied to, as one line
    /// ("Trusted by the folder tools/status"); `None` when that is not a
    /// folder (an attached source, one held by Node to its own files).
    pub trust_folder: Option<String>,
    /// The manifest's checked `issueKeys`: keys of this source found in
    /// other rows' text link to its tracker (the webview applies it only
    /// while the source is trusted).
    pub issue_keys: Option<IssueKeys>,
    /// While a launched source is starting and has not answered its
    /// identity check yet: since when (epoch ms), so the list can say how
    /// long it has been starting.
    pub waiting_since_ms: Option<u64>,
}

/// One job a source started with a 202 reply: polled (`run: false`) or
/// hosted in a pane of the source's project (`run: true`), and reported
/// back to the source on exit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub job_id: String,
    /// What the job is called (its pane's title): the quit question and
    /// the done toast name it.
    pub label: Option<String>,
    pub action_id: String,
    pub view: String,
    pub key: Option<String>,
    pub started_utc: String,
    /// `running` | `done` | `warnings` (done, with warnings the source
    /// named: the stack is as asked, yet something did not apply) |
    /// `failed` | `lost` (the source stopped answering).
    pub state: String,
    pub run: bool,
    pub term_id: Option<u32>,
    pub exit_code: Option<i32>,
    pub ended_utc: Option<String>,
    /// The source's `log` for a polled job; the exit report's note for a run.
    pub log: Option<String>,
    /// What a `done` job came to, in one line, when the source says more
    /// than "done" (its poll answer's or exit-report answer's `summary`):
    /// the done message reads it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// How a finished job ended, from `state` (`done` / `failed`, as the exit
/// code or the poll says) and the source's answer: `warnings` for a done
/// job whose answer has `outcome: "warnings"`, so it is never shown as a
/// plain success; anything else is `state` as it was.
pub fn job_end_state<'a>(state: &'a str, answer: &Value) -> &'a str {
    if state == "done" && answer.get("outcome").and_then(Value::as_str) == Some("warnings") {
        "warnings"
    } else {
        state
    }
}

/// The longest job summary kept, in characters.
pub const JOB_SUMMARY_MAX: usize = 200;

/// A source's `summary` of a finished job, if it is one line of visible
/// text: trimmed, at most [`JOB_SUMMARY_MAX`] characters; anything holding
/// a control character or a character that does not show as itself is
/// dropped rather than shown.
pub fn job_summary(v: &Value) -> Option<String> {
    let s = v.get("summary")?.as_str()?.trim();
    if s.is_empty()
        || s.chars().count() > JOB_SUMMARY_MAX
        || s.chars().any(char::is_control)
        || stack_core::glyphs::first_hidden(s, &[]).is_some()
    {
        return None;
    }
    Some(s.to_owned())
}

/// How soon after a view's poll started a manual refresh of it is a no-op.
pub const MANUAL_REFRESH_GAP: Duration = Duration::from_secs(5);

/// What a manual refresh did to one view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshOutcome {
    /// Polled at once.
    Queued,
    /// A poll of it was already running: the refresh joins that one.
    Refreshing,
    /// Its last poll started under [`MANUAL_REFRESH_GAP`] ago: what it
    /// shows is that fresh already, so nothing was asked.
    JustRefreshed,
}

/// The manual-refresh debounce of one view, pure over its bookkeeping: a
/// view polling now is joined, never queued a second time; one whose last
/// poll started (`started_ms`) less than [`MANUAL_REFRESH_GAP`] before
/// `now_ms` is left alone; anything else is queued.
pub fn manual_refresh_outcome(
    refreshing: bool,
    started_ms: Option<u64>,
    now_ms: u64,
) -> RefreshOutcome {
    if refreshing {
        return RefreshOutcome::Refreshing;
    }
    match started_ms {
        // A clock that stepped back (`now_ms` before the start) never locks
        // the view out.
        Some(t) if now_ms >= t && now_ms - t < MANUAL_REFRESH_GAP.as_millis() as u64 => {
            RefreshOutcome::JustRefreshed
        }
        _ => RefreshOutcome::Queued,
    }
}

/// Why a manual refresh of this source is refused, or `None` when its
/// worker is polling under the person's trust.
fn refresh_refusal(state: &SourceState) -> Option<String> {
    let label = raw_label(state);
    if !state.trusted {
        return Some(format!(
            "{label} is not trusted; nothing is polled until it has been reviewed"
        ));
    }
    if state.polling != Some(state.generation) {
        let why = match state.status {
            SourceStatus::NeedsUpdate => "it needs an update",
            SourceStatus::Down => "it is down",
            _ => "it is still starting",
        };
        return Some(format!("{label} is not polling now: {why}"));
    }
    None
}

/// One view a manual refresh reached.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewRefresh {
    pub source_id: String,
    pub view: String,
    pub outcome: RefreshOutcome,
}

/// What a manual refresh did, view by view.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RefreshReport {
    pub views: Vec<ViewRefresh>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewDto {
    pub name: String,
    pub poll_seconds: u64,
    pub as_of: Option<String>,
    pub next_utc: Option<String>,
    pub refreshing: bool,
    pub last_error: Option<String>,
    pub has_payload: bool,
    /// The ids of the actions the view's page header draws, asked for and
    /// run as the view's own (`key` = null).
    pub header_actions: Vec<String>,
    /// How the view draws its rows, as the manifest declared it.
    pub layout: ViewLayout,
}

/// The contract's `Freshness` shape, built by the app over its own poll
/// bookkeeping (not the source's own `freshness` field, which stays inside
/// the payload for the view code).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FreshnessDto {
    pub as_of: Option<String>,
    pub refreshing: bool,
    pub next_utc: Option<String>,
    pub errors: Vec<FreshnessError>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FreshnessError {
    pub source: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceViewDto {
    pub payload: Option<Value>,
    pub freshness: FreshnessDto,
}

/// The label a source is listed by before telling it apart from the others:
/// its manifest's, else the command it runs or the address it answers on.
fn raw_label(state: &SourceState) -> &str {
    match (&state.manifest, &state.origin) {
        (Some(m), _) => &m.label,
        (None, Origin::Launched { command, .. }) => command,
        (None, Origin::Attached { addr, .. }) => addr,
    }
}

/// The name each known source is shown by, keyed by its id: its label, or,
/// where two labels look alike or one mixes look-alike scripts, the label
/// with what tells it apart ([`labels::display_labels`]). Every known source
/// counts, trusted or not, so a newcomer cannot borrow a trusted name.
fn shown_labels(inner: &Inner) -> BTreeMap<String, String> {
    let states: Vec<&SourceState> = inner.sources.values().collect();
    let parts: Vec<labels::LabelParts<'_>> = states
        .iter()
        .map(|s| labels::LabelParts {
            label: raw_label(s),
            manifest_id: s.manifest.as_ref().map(|m| m.id.as_str()),
            place: match &s.origin {
                Origin::Launched {
                    project_path,
                    command,
                    ..
                } => {
                    let folder = project_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| project_path.display().to_string());
                    format!("{folder}: {command}")
                }
                Origin::Attached { addr, .. } => addr.clone(),
            },
        })
        .collect();
    let shown = labels::display_labels(&parts);
    states.iter().map(|s| s.id.clone()).zip(shown).collect()
}

/// How a prompt for the person's key names a source: the name it is shown
/// by everywhere else (told apart from look-alikes the same way), in
/// quotes, then its manifest id and the project folder it runs in (or the
/// address it answers on): `"GitHub" (github · app)`. Never its registry id,
/// which is a hash nobody can recognise. The label and id come from the
/// source's own manifest: each part goes through
/// [`crate::touch_gate::prompt_part`].
fn gate_name(inner: &Inner, state: &SourceState) -> String {
    use crate::touch_gate::prompt_part;
    let shown = shown_labels(inner)
        .remove(&state.id)
        .unwrap_or_else(|| raw_label(state).to_owned());
    let place = match &state.origin {
        Origin::Launched { project_path, .. } => project_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| project_path.display().to_string()),
        Origin::Attached { addr, .. } => addr.clone(),
    };
    let mut from: Vec<String> = Vec::new();
    if let Some(m) = &state.manifest {
        from.push(prompt_part(&m.id));
    }
    from.push(prompt_part(&place));
    format!("\"{}\" ({})", prompt_part(&shown), from.join(" · "))
}

/// What the person's key is asked to approve when trusting a source.
fn trust_description(name: &str) -> String {
    format!("Trust the source {name} as its manifest declares it")
}

impl Sources {
    /// How a prompt for the person's key names the source `source_id`
    /// (see [`gate_name`]), or `None` for no such source.
    pub fn gate_name(&self, source_id: &str) -> Option<String> {
        let inner = self.lock();
        let state = inner.sources.values().find(|s| s.id == source_id)?;
        Some(gate_name(&inner, state))
    }
}

fn source_dto(state: &SourceState, store: Option<&SourceStore>) -> SourceDto {
    let (origin, fallback_label, warning) = match &state.origin {
        Origin::Launched {
            project_id,
            project_path,
            command,
            ..
        } => (
            OriginDto::Launched {
                project_id: *project_id,
                project_path: project_path.display().to_string(),
                command: command.clone(),
            },
            command.clone(),
            None,
        ),
        Origin::Attached {
            addr,
            token_file,
            warning,
        } => (
            OriginDto::Attached {
                addr: addr.clone(),
                token_file: token_file.display().to_string(),
            },
            addr.clone(),
            warning.clone(),
        ),
    };
    let declared = |name: &str| state.manifest.as_ref().and_then(|m| m.views.get(name));
    SourceDto {
        id: state.id.clone(),
        label: state
            .manifest
            .as_ref()
            .map(|m| m.label.clone())
            .unwrap_or(fallback_label),
        origin,
        status: state.status,
        last_error: state.last_error.clone(),
        trusted: state.trusted,
        trust: state.trust.clone(),
        manifest_id: state.manifest.as_ref().map(|m| m.id.clone()),
        version: state.manifest.as_ref().map(|m| m.version.clone()),
        views: state
            .views
            .iter()
            .map(|(name, v)| ViewDto {
                name: name.clone(),
                poll_seconds: v.poll.as_secs(),
                as_of: v.as_of_ms.map(iso_utc),
                next_utc: next_utc(v),
                refreshing: v.refreshing,
                last_error: v.last_error.clone(),
                has_payload: v.payload.is_some(),
                header_actions: declared(name)
                    .map(|d| d.header_actions.iter().map(|a| a.id().to_owned()).collect())
                    .unwrap_or_default(),
                layout: declared(name).map(|d| d.layout.clone()).unwrap_or_default(),
            })
            .collect(),
        warning,
        prompt_policy: store
            .map(|s| s.prompt_policy(&state.key))
            .unwrap_or_default(),
        prompts_shown: store
            .map(|s| s.prompts_shown(&state.key))
            .unwrap_or_default(),
        jobs: state.jobs.clone(),
        key_match: store.map(|s| s.key_match(&state.key)).unwrap_or_default(),
        trust_folder: state
            .launch_content
            .as_ref()
            .and_then(LaunchContent::folder_line),
        issue_keys: state.manifest.as_ref().and_then(|m| m.issue_keys.clone()),
        waiting_since_ms: state
            .waiting_since_ms
            .filter(|_| state.status == SourceStatus::Starting),
    }
}

fn next_utc(v: &ViewState) -> Option<String> {
    (v.next_due_ms > 0).then(|| iso_utc(v.next_due_ms))
}

fn freshness_dto(manifest: &Option<Manifest>, v: &ViewState) -> FreshnessDto {
    FreshnessDto {
        as_of: v.as_of_ms.map(iso_utc),
        refreshing: v.refreshing,
        next_utc: next_utc(v),
        errors: v
            .last_error
            .iter()
            .map(|message| FreshnessError {
                source: manifest.as_ref().map(|m| m.id.clone()).unwrap_or_default(),
                message: message.clone(),
            })
            .collect(),
    }
}

/// `ms` since the Unix epoch as `YYYY-MM-DDTHH:MM:SS.mmmZ` (the contract's
/// `Utc`). Days-to-civil by the usual proleptic-Gregorian arithmetic.
pub fn iso_utc(ms: u64) -> String {
    let secs = ms / 1000;
    let millis = ms % 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}.{millis:03}Z")
}

// ---- Tauri commands ------------------------------------------------------------------

#[tauri::command]
pub fn list_sources(
    window: tauri::Window,
    sources: State<'_, Sources>,
) -> Result<SourcesListing, String> {
    main_window_only(&window)?;
    Ok(sources.listing())
}

/// Every active notice, for the toasts and the notices tray.
#[tauri::command]
pub fn list_notices(
    window: tauri::Window,
    sources: State<'_, Sources>,
) -> Result<Vec<NoticeDto>, String> {
    main_window_only(&window)?;
    Ok(sources.notices())
}

#[tauri::command]
pub fn source_trust_answer(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
    trust: bool,
    hash: String,
) -> Result<SourcesListing, String> {
    main_window_only(&window)?;
    sources.trust_answer(&source_id, trust, &hash)?;
    Ok(sources.listing())
}

#[tauri::command]
pub fn source_view(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
    view: String,
) -> Result<SourceViewDto, String> {
    main_window_only(&window)?;
    sources.view(&source_id, &view)
}

#[tauri::command]
pub fn set_source_view_hidden(
    window: tauri::Window,
    sources: State<'_, Sources>,
    view: String,
    hidden: bool,
) -> Result<SourcesListing, String> {
    main_window_only(&window)?;
    sources.set_view_hidden(&view, hidden)?;
    Ok(sources.listing())
}

/// Switch a source's key matching on or off and set its pattern (blank =
/// the default).
#[tauri::command]
pub fn set_source_key_match(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
    enabled: bool,
    pattern: Option<String>,
) -> Result<SourcesListing, String> {
    main_window_only(&window)?;
    sources.set_key_match(&source_id, enabled, pattern.as_deref())?;
    Ok(sources.listing())
}

#[tauri::command]
pub fn attach_source(
    window: tauri::Window,
    sources: State<'_, Sources>,
    addr: String,
    token_file: String,
) -> Result<SourcesListing, String> {
    main_window_only(&window)?;
    sources.attach(&addr, Path::new(&token_file))?;
    Ok(sources.listing())
}

#[tauri::command]
pub fn detach_source(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
) -> Result<SourcesListing, String> {
    main_window_only(&window)?;
    sources.detach(&source_id)?;
    Ok(sources.listing())
}

/// Refresh one source now: its view `view`, or all its views.
#[tauri::command]
pub fn refresh_source(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
    view: Option<String>,
) -> Result<RefreshReport, String> {
    main_window_only(&window)?;
    let views = view.map(|v| vec![v]);
    sources.refresh(Some(&source_id), views.as_deref())
}

/// Refresh the views feeding a page (`views`; all views with none) of one
/// source, or of every source polling now: a page's Refresh, and Settings'
/// Refresh all.
#[tauri::command]
pub fn refresh_source_views(
    window: tauri::Window,
    sources: State<'_, Sources>,
    views: Option<Vec<String>>,
    source_id: Option<String>,
) -> Result<RefreshReport, String> {
    main_window_only(&window)?;
    sources.refresh(source_id.as_deref(), views.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_main_window_may_call_source_commands() {
        assert!(main_window_label_only("main").is_ok());
        for other in ["dock", "Main", "main2", "", "settings"] {
            let err = main_window_label_only(other).unwrap_err();
            assert!(err.contains(other) || other.is_empty(), "{err}");
        }
    }

    #[test]
    fn a_manual_refresh_joins_a_running_poll_and_skips_one_just_started() {
        let gap = MANUAL_REFRESH_GAP.as_millis() as u64;
        let t = 1_000_000;
        // Polling now: joined, however long ago it started.
        assert_eq!(
            manual_refresh_outcome(true, Some(t), t + 10 * gap),
            RefreshOutcome::Refreshing
        );
        assert_eq!(
            manual_refresh_outcome(true, None, t),
            RefreshOutcome::Refreshing
        );
        // Started under the gap ago: left alone, up to the last millisecond.
        assert_eq!(
            manual_refresh_outcome(false, Some(t), t),
            RefreshOutcome::JustRefreshed
        );
        assert_eq!(
            manual_refresh_outcome(false, Some(t), t + gap - 1),
            RefreshOutcome::JustRefreshed
        );
        // From the gap on, and for a view never polled, it is polled again.
        assert_eq!(
            manual_refresh_outcome(false, Some(t), t + gap),
            RefreshOutcome::Queued
        );
        assert_eq!(
            manual_refresh_outcome(false, None, t),
            RefreshOutcome::Queued
        );
        // A clock that stepped back does not lock the view out.
        assert_eq!(
            manual_refresh_outcome(false, Some(t), t - 1),
            RefreshOutcome::Queued
        );
    }

    #[test]
    fn the_panel_cache_keeps_the_most_recent_pages_per_path() {
        let mut cache = PanelCache::default();
        cache.put("/a", json!({"title": "A1"}));
        cache.put("/b", json!({"title": "B"}));
        cache.put("/a", json!({"title": "A2"}));
        assert_eq!(
            cache.get("/a").unwrap()["title"],
            "A2",
            "a refetch replaces the page"
        );
        assert_eq!(
            cache
                .pages
                .iter()
                .map(|(p, _)| p.as_str())
                .collect::<Vec<_>>(),
            ["/b", "/a"],
            "and makes it the most recent"
        );
        for i in 0..PANEL_CACHE_CAP {
            cache.put(&format!("/p{i}"), json!({}));
        }
        assert_eq!(cache.pages.len(), PANEL_CACHE_CAP);
        assert!(
            cache.get("/b").is_none() && cache.get("/a").is_none(),
            "the least recently fetched went first"
        );
        assert!(cache.get(&format!("/p{}", PANEL_CACHE_CAP - 1)).is_some());
        cache.clear();
        assert!(cache.get("/p0").is_none());
    }

    #[test]
    fn a_panel_page_is_addressed_only_while_a_view_names_it() {
        let mut state = fresh_state(
            "k",
            Origin::Attached {
                addr: "127.0.0.1:1".into(),
                token_file: PathBuf::from("t"),
                warning: None,
            },
        );
        let named = json!({"items": [{"key": "ABC-1", "actions": [{"kind": "panel", "id": "v", "label": "V", "endpoint": "/api/panel/validate"}]}]});
        state.views.insert(
            "work".into(),
            ViewState {
                endpoint: Endpoint::named_in_payload("/api/work").unwrap(),
                poll: Duration::from_secs(60),
                payload: Some(named),
                as_of_ms: None,
                next_due_ms: 0,
                refreshing: false,
                started_ms: None,
                failures: 0,
                last_error: None,
            },
        );
        let view = format!("{PANEL_VIEW_PREFIX}/api/panel/validate");
        assert!(
            Sources::cached_payload(&state, &view)
                .unwrap_err()
                .contains("open it first"),
            "named but not fetched yet"
        );
        state.panels.put(
            "/api/panel/validate",
            json!({"title": "Validate", "actions": []}),
        );
        assert_eq!(
            Sources::cached_payload(&state, &view).unwrap()["title"],
            "Validate"
        );
        // A cached page of a path no view names answers nothing.
        state
            .panels
            .put("/api/panel/deeper", json!({"title": "Deeper"}));
        assert!(Sources::cached_payload(&state, "panel:/api/panel/deeper")
            .unwrap_err()
            .contains("names no panel"));
        // The view stops naming the panel: its page no longer answers.
        state.views.get_mut("work").unwrap().payload = Some(json!({"items": []}));
        assert!(Sources::cached_payload(&state, &view)
            .unwrap_err()
            .contains("names no panel"));
    }

    #[test]
    fn launch_env_carries_the_address_token_and_reserved_ports() {
        let mut env = LaunchEnv {
            addr: "127.0.0.1:5000".into(),
            token: "ab".repeat(32),
            reserved_ports: Vec::new(),
            proof_key: None,
        };
        assert_eq!(
            env.env(),
            vec![
                ("CHAPPA_SOURCE_ADDR".to_owned(), "127.0.0.1:5000".to_owned()),
                ("CHAPPA_SOURCE_TOKEN".to_owned(), "ab".repeat(32)),
            ]
        );
        env.reserved_ports = vec![5000, 8324];
        assert_eq!(
            env.env()[2],
            ("CHAPPA_RESERVED_PORTS".to_owned(), "5000,8324".to_owned())
        );
        assert!(env.handoff().is_none(), "no pipe for another source");
    }

    /// The stack runner's token never goes into its environment: it and the
    /// proof key go over the inherited pipe, and nothing printable about
    /// the launch shows either.
    #[test]
    fn the_runners_launch_token_is_absent_from_its_environment() {
        let env = LaunchEnv {
            addr: "127.0.0.1:5000".into(),
            token: "ab".repeat(32),
            reserved_ports: vec![5000],
            proof_key: Some([7; 32]),
        };
        let vars = env.env();
        assert!(
            !vars.iter().any(|(k, v)| k == identity::TOKEN_ENV
                || v.contains(&"ab".repeat(32))
                || v.contains(&"07".repeat(32))),
            "{vars:?}"
        );
        assert!(vars.iter().any(|(k, _)| k == identity::ADDR_ENV));
        let handoff = env.handoff().expect("the runner gets a pipe");
        let secrets: person_gate::proof::LaunchSecrets =
            serde_json::from_slice(&handoff.0).unwrap();
        assert_eq!(secrets.token, "ab".repeat(32));
        assert_eq!(secrets.proof_key_bytes(), Some([7; 32]));
        assert!(!format!("{env:?} {handoff:?}").contains(&"ab".repeat(32)));
    }

    #[test]
    fn timestamps_render_as_contract_utc() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(iso_utc(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
        assert_eq!(iso_utc(4_102_444_799_000), "2099-12-31T23:59:59.000Z");
    }

    #[test]
    fn a_token_file_must_hold_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        assert!(read_attached_token(&path).is_err(), "missing file");
        std::fs::write(&path, "not a token\n").unwrap();
        // The permission check comes first on Unix; make the file
        // owner-only so the content check is the one under test.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(read_attached_token(&path)
            .unwrap_err()
            .contains("64-character"));
        std::fs::write(&path, format!("{}\n", "0a".repeat(32))).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read_attached_token(&path)
                .unwrap_err()
                .contains("readable by other users"));
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            let (token, warning) = read_attached_token(&path).unwrap();
            assert_eq!(token, "0a".repeat(32));
            assert!(warning.is_none());
        }
        #[cfg(not(unix))]
        {
            let (token, warning) = read_attached_token(&path).unwrap();
            assert_eq!(token, "0a".repeat(32));
            assert!(warning.unwrap().contains("not checked"));
        }
    }

    #[test]
    fn source_ids_are_stable_opaque_and_distinct_per_key() {
        let a = fresh_state(
            "/p::feed",
            Origin::Attached {
                addr: "x".into(),
                token_file: "t".into(),
                warning: None,
            },
        );
        let b = fresh_state(
            "/p::feed",
            Origin::Attached {
                addr: "x".into(),
                token_file: "t".into(),
                warning: None,
            },
        );
        let c = fresh_state(
            "/p::other",
            Origin::Attached {
                addr: "x".into(),
                token_file: "t".into(),
                warning: None,
            },
        );
        assert_eq!(a.id, b.id);
        assert_ne!(a.id, c.id);
        assert_eq!(a.id.len(), 16);
        assert!(a.id.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    /// A launched source with an Environment view whose cached payload is
    /// `payload`, in `status`, trusted or not, its last poll failed or not.
    fn put_environment(
        sources: &Sources,
        project: &Path,
        payload: Option<Value>,
        status: SourceStatus,
        trusted: bool,
        poll_error: Option<&str>,
    ) -> String {
        let mut state = fresh_state(
            "stack",
            Origin::Launched {
                project_id: Some(1),
                project_path: project.to_path_buf(),
                command: "stack".into(),
                addr: "127.0.0.1:1".into(),
                token: "t".into(),
                term_id: None,
                proof_key: None,
            },
        );
        state.status = status;
        state.trusted = trusted;
        state.views.insert(
            ENVIRONMENT_VIEW.into(),
            ViewState {
                endpoint: Endpoint::named_in_payload("/api/env").unwrap(),
                poll: Duration::from_secs(120),
                payload,
                as_of_ms: None,
                next_due_ms: 0,
                refreshing: false,
                started_ms: None,
                failures: u32::from(poll_error.is_some()),
                last_error: poll_error.map(str::to_owned),
            },
        );
        let id = state.id.clone();
        sources.lock().sources.insert("stack".into(), state);
        id
    }

    #[test]
    fn a_block_stays_in_force_while_its_source_cannot_answer_and_clears_when_it_says_so() {
        use crate::delivery_hold::HoldGate;
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("stack");
        let inside = project.join(".work").join("ABC-1");
        std::fs::create_dir_all(&inside).unwrap();
        let payload = |state: &str, blocks: bool| {
            json!({ "components": [], "dataSafety": {
                "instance": "app/0", "state": state, "blocksAgents": blocks, "bound": null,
                "project": project.display().to_string(),
                "reasons": [{ "component": "db", "text": "db: 1 finding (card-number ×1)" }],
            }})
        };
        let sources = Sources::default();
        // Never sent a block: nothing is enforced.
        put_environment(&sources, &project, None, SourceStatus::Up, true, None);
        assert!(sources.data_safety_blocks().is_empty());
        put_environment(
            &sources,
            &project,
            Some(json!({ "components": [] })),
            SourceStatus::Up,
            true,
            None,
        );
        assert!(
            sources.data_safety_blocks().is_empty(),
            "an older source sends no block"
        );
        assert_eq!(sources.hold_reason(&inside), None);
        // Blocking, and answering.
        put_environment(
            &sources,
            &project,
            Some(payload("not-clean", true)),
            SourceStatus::Up,
            true,
            None,
        );
        let blocks = sources.data_safety_blocks();
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].current);
        assert_eq!(
            blocks[0].reason,
            "db: 1 finding (card-number ×1) — acknowledge in Environment"
        );
        assert!(sources
            .hold_reason(&inside)
            .unwrap()
            .starts_with("held until data safety on app/0 clears"));
        assert!(crate::data_safety::check_launch(&sources, &inside)
            .unwrap_err()
            .starts_with(crate::data_safety::REFUSAL_LEAD));
        assert!(
            crate::data_safety::check_launch(&sources, dir.path()).is_ok(),
            "outside the stack project"
        );
        // Down, untrusted, or failing its Environment poll: the last block stays, marked.
        for (status, trusted, error) in [
            (SourceStatus::Down, true, None),
            (SourceStatus::NeedsReview, false, None),
            (SourceStatus::Up, false, None),
            (SourceStatus::Up, true, Some("HTTP 500")),
        ] {
            put_environment(
                &sources,
                &project,
                Some(payload("not-clean", true)),
                status,
                trusted,
                error,
            );
            let blocks = sources.data_safety_blocks();
            assert_eq!(blocks.len(), 1, "{status:?} {trusted} {error:?}");
            assert!(!blocks[0].current);
            assert!(
                blocks[0].reason.starts_with("last known: db: 1 finding")
                    && blocks[0].reason.ends_with(", source unavailable"),
                "{}",
                blocks[0].reason
            );
            assert!(crate::data_safety::check_launch(&sources, &inside).is_err());
        }
        // A last block that did not block keeps nothing out.
        put_environment(
            &sources,
            &project,
            Some(payload("clean", false)),
            SourceStatus::Down,
            true,
            None,
        );
        assert!(sources.data_safety_blocks().is_empty());
        // An error blocks whatever it says, and recovery clears it.
        put_environment(
            &sources,
            &project,
            Some(payload("error", false)),
            SourceStatus::Up,
            true,
            None,
        );
        assert_eq!(sources.data_safety_blocks().len(), 1);
        put_environment(
            &sources,
            &project,
            Some(payload("acknowledged", false)),
            SourceStatus::Up,
            true,
            None,
        );
        assert!(sources.data_safety_blocks().is_empty());
        assert_eq!(sources.hold_reason(&inside), None);
        assert!(crate::data_safety::check_launch(&sources, &inside).is_ok());
    }

    #[test]
    fn a_block_without_a_project_covers_the_folder_of_the_project_that_launched_it() {
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::default();
        put_environment(
            &sources,
            dir.path(),
            Some(json!({ "dataSafety": { "instance": "app/0", "state": "error" } })),
            SourceStatus::Up,
            true,
            None,
        );
        let blocks = sources.data_safety_blocks();
        assert_eq!(blocks.len(), 1);
        assert!(crate::data_safety::covers(
            &blocks[0].covered,
            &dir.path().join("sub")
        ));
    }

    #[test]
    fn an_agent_action_inside_a_blocked_folder_is_disabled_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::default();
        put_environment(
            &sources,
            dir.path(),
            Some(
                json!({ "dataSafety": { "instance": "app/0", "state": "not-clean", "blocksAgents": true, "reasons": [{ "component": "db", "text": "db: 1 finding (card-number ×1)" }] } }),
            ),
            SourceStatus::Up,
            true,
            None,
        );
        let blocks = sources.data_safety_blocks();
        let agent = actions::parse_action(&json!({ "kind": "agent", "id": "a", "label": "Agent here", "cwd": "/x", "prompt": "go" })).unwrap();
        let terminal = actions::parse_action(
            &json!({ "kind": "terminal", "id": "t", "label": "Terminal here", "cwd": "/x" }),
        )
        .unwrap();
        let ok = |cwd: &Path| ActionVerdict {
            enabled: true,
            reason: None,
            hidden: false,
            cwd: Some(cwd.to_path_buf()),
            tool: Some((1, "claude".into())),
        };
        let judged = data_safety_verdict(&agent, ok(dir.path()), &blocks);
        assert!(!judged.enabled);
        assert_eq!(
            judged.reason.as_deref(),
            Some("agents blocked — data safety on app/0: db: 1 finding (card-number ×1) — acknowledge in Environment")
        );
        assert!(
            data_safety_verdict(&terminal, ok(dir.path()), &blocks).enabled,
            "terminals are never blocked"
        );
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(data_safety_verdict(&agent, ok(elsewhere.path()), &blocks).enabled);
    }

    #[test]
    fn the_actor_header_names_a_person_or_an_agent_in_printable_ascii() {
        assert_eq!(CallActor::Human("Alex".into()).header_value(), "human:Alex");
        assert_eq!(CallActor::Agent("12".into()).header_value(), "agent:12");
        assert_eq!(
            CallActor::Automation("run-1".into()).header_value(),
            "automation:run-1"
        );
        assert_eq!(
            CallActor::Human("Jos\u{e9}\r\nX-Evil: 1".into()).header_value(),
            "human:Jos___X-Evil: 1"
        );
        let long = CallActor::Human("a".repeat(200)).header_value();
        assert_eq!(long.len(), ACTOR_HEADER_CAP);
        assert!(long.starts_with("human:aaa"));
        let me = CallActor::human();
        assert!(matches!(&me, CallActor::Human(n) if !n.is_empty()));
        assert!(me.header_value().starts_with("human:"));
    }

    /// A stack source's manifest: id `id`, serving the Environment view.
    fn stack_manifest(id: &str) -> Manifest {
        parse_manifest(&json!({
            "contract": 1, "source": {"id": id, "label": "Stack app", "version": "1"},
            "views": {"environment": {"list": "/api/env"}}
        }))
        .unwrap()
    }

    fn with_manifest(sources: &Sources, id: &str) {
        sources.lock().sources.get_mut("stack").unwrap().manifest = Some(stack_manifest(id));
    }

    /// Sources over a config folder, as the app starts them.
    fn started(config: &Path) -> Sources {
        let sources = Sources::default();
        sources.init_with(
            SourceStore::new(config.join(store::FILE_NAME)),
            Arc::new(NullEmitter),
        );
        sources
    }

    fn block_payload(project: &Path, state: &str, blocks: bool) -> Value {
        json!({ "components": [], "dataSafety": {
            "instance": "app/0", "state": state, "blocksAgents": blocks, "bound": null,
            "project": project.display().to_string(),
            "reasons": [{ "component": "db", "text": "db: 1 finding (card-number ×1)" }],
            "ackActionId": "data-safety-ack",
        }})
    }

    fn answer(sources: &Sources, payload: Value) {
        assert!(
            !sources.apply_poll(
                "stack",
                0,
                ENVIRONMENT_VIEW,
                Duration::from_secs(120),
                Ok(payload)
            ),
            "not cancelled"
        );
    }

    fn secret_payload(project: &Path, folder: &Path, state: &str, blocks: bool) -> Value {
        json!({ "components": [],
        "dataSafety": { "instance": "app/0", "state": "clean", "blocksAgents": false, "bound": null,
                        "project": project.display().to_string(), "reasons": [] },
        "secretScan": {
            "instance": "app/0", "state": state, "blocksAgents": blocks, "policy": "block-agents",
            "findings": [{ "rule": "github-pat", "file": ".work/ABC-1/src/api-1a2b3c4d/.env", "line": 1 }],
            "bound": { "source": "tracker", "key": "ABC-1", "folders": [folder.display().to_string()] },
            "project": project.display().to_string(),
            "reasons": [{ "component": null, "text": "api worktree: 1 possible secret (.work/ABC-1/src/api-1a2b3c4d/.env:1 (github-pat))" }],
            "ackActionId": "secret-scan-ack",
        }})
    }

    #[test]
    fn a_secret_scan_block_is_enforced_like_data_safety_and_kept_across_a_restart() {
        use crate::data_safety::BlockKind;
        use crate::delivery_hold::HoldGate;
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let project = dir.path().join("stack");
        let item = project.join(".work").join("ABC-1");
        let wt = item.join("src").join("api-1a2b3c4d");
        std::fs::create_dir_all(&wt).unwrap();

        let first = started(&config);
        put_environment(&first, &project, None, SourceStatus::Up, true, None);
        with_manifest(&first, "stack:app");
        answer(&first, secret_payload(&project, &item, "not-clean", true));
        let blocks = first.data_safety_blocks();
        assert_eq!(
            blocks.len(),
            1,
            "the clean data-safety block keeps nothing out"
        );
        assert_eq!(blocks[0].kind, BlockKind::SecretScan);
        assert!(blocks[0].current);
        // The one spawn path refuses, naming the check; deliveries are held.
        let refusal = crate::data_safety::check_launch(&first, &wt).unwrap_err();
        assert!(
            refusal.starts_with(crate::data_safety::REFUSAL_LEAD),
            "{refusal}"
        );
        assert!(
            refusal.contains("the secret scan on app/0") && refusal.contains(".env:1 (github-pat)"),
            "{refusal}"
        );
        assert!(first
            .hold_reason(&wt)
            .unwrap()
            .starts_with("held until the secret scan on app/0 clears"));
        assert!(
            crate::data_safety::check_launch(&first, &project).is_ok(),
            "the project itself is not the bound item"
        );
        let agent = actions::parse_action(&json!({ "kind": "agent", "id": "a", "label": "Agent here", "cwd": "/x", "prompt": "go" })).unwrap();
        let ok = ActionVerdict {
            enabled: true,
            reason: None,
            hidden: false,
            cwd: Some(wt.clone()),
            tool: Some((1, "claude".into())),
        };
        let judged = data_safety_verdict(&agent, ok, &blocks);
        assert!(!judged.enabled);
        assert!(judged
            .reason
            .unwrap()
            .starts_with("agents blocked — secret scan on app/0: api worktree"));
        // An unfinished scan the source says does not block (commits, build
        // contexts) keeps nothing out: unlike data safety, `error` alone is not a block.
        answer(&first, secret_payload(&project, &item, "error", false));
        assert!(first.data_safety_blocks().is_empty());
        answer(&first, secret_payload(&project, &item, "error", true));
        assert_eq!(first.data_safety_blocks().len(), 1);
        // Both checks blocking: one block each.
        let mut both = secret_payload(&project, &item, "not-clean", true);
        both["dataSafety"]["state"] = "not-clean".into();
        both["dataSafety"]["blocksAgents"] = true.into();
        answer(&first, both);
        let kinds: Vec<BlockKind> = first.data_safety_blocks().iter().map(|b| b.kind).collect();
        assert_eq!(kinds, [BlockKind::DataSafety, BlockKind::SecretScan]);
        answer(&first, secret_payload(&project, &item, "not-clean", true));
        let saved = std::fs::read_to_string(config.join(verdicts::FILE_NAME)).unwrap();
        assert!(
            saved.contains("\"secretScan\""),
            "kept in its own field: {saved}"
        );

        // Restart: the saved secret block is in force before any answer.
        let second = started(&config);
        let blocks = second.data_safety_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind, BlockKind::SecretScan);
        assert!(!blocks[0].current);
        assert!(
            blocks[0].reason.starts_with("last known: api worktree"),
            "{}",
            blocks[0].reason
        );
        assert!(crate::data_safety::check_launch(&second, &wt).is_err());
        // Its acknowledgement lifts it.
        put_environment(&second, &project, None, SourceStatus::Up, true, None);
        with_manifest(&second, "stack:app");
        answer(
            &second,
            secret_payload(&project, &item, "acknowledged", false),
        );
        assert!(second.data_safety_blocks().is_empty());
        assert!(crate::data_safety::check_launch(&second, &wt).is_ok());
        assert_eq!(second.hold_reason(&wt), None);
    }

    #[test]
    fn a_verdict_is_kept_across_a_restart_and_in_force_before_the_first_answer() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let project = dir.path().join("stack");
        let inside = project.join(".work").join("ABC-1");
        std::fs::create_dir_all(&inside).unwrap();

        // First run: the stack source answers that agents are blocked.
        let first = started(&config);
        let id = put_environment(&first, &project, None, SourceStatus::Up, true, None);
        with_manifest(&first, "stack:app");
        answer(&first, block_payload(&project, "not-clean", true));
        assert_eq!(first.data_safety_blocks().len(), 1);
        assert!(
            config.join(verdicts::FILE_NAME).is_file(),
            "kept in the config folder"
        );

        // Restart, before the source is even registered: the saved block
        // is in force, as the last known one.
        let second = started(&config);
        let blocks = second.data_safety_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].source_id, id);
        assert!(!blocks[0].current);
        assert!(
            blocks[0].reason.starts_with("last known: db: 1 finding"),
            "{}",
            blocks[0].reason
        );
        assert!(crate::data_safety::check_launch(&second, &inside).is_err());
        // Registered (launched, not trusted or answered yet): still in force.
        put_environment(&second, &project, None, SourceStatus::Starting, false, None);
        assert_eq!(second.data_safety_blocks().len(), 1);
        assert!(crate::data_safety::check_launch(&second, &inside).is_err());
        // Its first answer replaces the record: clean now, and allowed.
        second.lock().sources.get_mut("stack").unwrap().trusted = true;
        with_manifest(&second, "stack:app");
        answer(&second, block_payload(&project, "clean", false));
        assert!(second.data_safety_blocks().is_empty());
        assert!(crate::data_safety::check_launch(&second, &inside).is_ok());

        // Restart again: a saved clean verdict allows from the start, even
        // for a stack source that has not answered yet.
        let third = started(&config);
        assert!(third.data_safety_blocks().is_empty());
        put_environment(&third, &project, None, SourceStatus::Up, true, None);
        with_manifest(&third, "stack:app");
        assert!(third.data_safety_blocks().is_empty());
        // And it stays clean while it cannot answer (marked unavailable in
        // Environment, nothing enforced).
        third.lock().sources.get_mut("stack").unwrap().status = SourceStatus::Down;
        assert!(third.data_safety_blocks().is_empty());
    }

    #[test]
    fn a_stack_source_never_heard_from_blocks_its_folder_until_it_answers() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let project = dir.path().join("stack");
        let deep = project.join(".work").join("ABC-1");
        std::fs::create_dir_all(&deep).unwrap();
        let sources = started(&config);
        put_environment(&sources, &project, None, SourceStatus::Up, true, None);
        with_manifest(&sources, "stack:app");
        let blocks = sources.data_safety_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            (blocks[0].state.as_str(), blocks[0].instance.as_str()),
            (crate::data_safety::UNHEARD_STATE, "app")
        );
        assert!(!blocks[0].current);
        assert_eq!(
            blocks[0].reason,
            "Stack app has not said yet whether its data is safe — agents wait until it answers"
        );
        let refusal = crate::data_safety::check_launch(&sources, &deep).unwrap_err();
        assert!(
            refusal.starts_with(crate::data_safety::REFUSAL_LEAD),
            "{refusal}"
        );
        assert!(
            crate::data_safety::check_launch(&sources, dir.path()).is_ok(),
            "outside its folder"
        );
        // The launch folder, when known, is what is covered.
        let elsewhere = dir.path().join("other").join("stack-project");
        std::fs::create_dir_all(&elsewhere).unwrap();
        sources
            .lock()
            .sources
            .get_mut("stack")
            .unwrap()
            .launch_folder = Some(elsewhere.clone());
        assert!(crate::data_safety::check_launch(&sources, &elsewhere).is_err());
        assert!(crate::data_safety::check_launch(&sources, &deep).is_ok());
        sources
            .lock()
            .sources
            .get_mut("stack")
            .unwrap()
            .launch_folder = None;
        // An answer with no block at all lifts it, and is kept as such.
        answer(&sources, json!({ "components": [] }));
        assert!(sources.data_safety_blocks().is_empty());
        let restarted = started(&config);
        put_environment(&restarted, &project, None, SourceStatus::Up, true, None);
        with_manifest(&restarted, "stack:app");
        assert!(
            restarted.data_safety_blocks().is_empty(),
            "it answered before: no longer never heard from"
        );
    }

    #[test]
    fn only_a_trusted_stack_source_is_held_to_its_first_answer() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let project = dir.path().join("p");
        std::fs::create_dir_all(&project).unwrap();
        let sources = started(&config);
        // Not a stack source: never heard from, nothing enforced.
        put_environment(&sources, &project, None, SourceStatus::Up, true, None);
        with_manifest(&sources, "github");
        assert!(sources.data_safety_blocks().is_empty());
        // A stack source not trusted (yet): nothing either; its manifest
        // is not something the user agreed to.
        put_environment(
            &sources,
            &project,
            None,
            SourceStatus::NeedsReview,
            false,
            None,
        );
        with_manifest(&sources, "stack:app");
        assert!(sources.data_safety_blocks().is_empty());
        // One that serves no Environment view cannot answer, so is not held.
        put_environment(&sources, &project, None, SourceStatus::Up, true, None);
        sources.lock().sources.get_mut("stack").unwrap().manifest = Some(
            parse_manifest(&json!({"contract": 1, "source": {"id": "stack:app", "label": "S", "version": "1"}, "views": {"work": {"list": "/w"}}})).unwrap(),
        );
        assert!(sources.data_safety_blocks().is_empty());
        // Without a config folder (no store), the same rule still holds.
        let bare = Sources::default();
        put_environment(&bare, &project, None, SourceStatus::Up, true, None);
        with_manifest(&bare, "stack:app");
        assert_eq!(bare.data_safety_blocks().len(), 1);
    }

    #[test]
    fn a_source_detached_in_settings_takes_its_verdict_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let project = dir.path().join("p");
        std::fs::create_dir_all(&project).unwrap();
        let sources = started(&config);
        let key = SourceStore::attached_key("127.0.0.1:7000");
        let mut state = fresh_state(
            &key,
            Origin::Attached {
                addr: "127.0.0.1:7000".into(),
                token_file: dir.path().join("t"),
                warning: None,
            },
        );
        state.trusted = true;
        state.status = SourceStatus::Up;
        state.views.insert(
            ENVIRONMENT_VIEW.into(),
            ViewState {
                endpoint: Endpoint::named_in_payload("/api/env").unwrap(),
                poll: Duration::from_secs(120),
                payload: None,
                as_of_ms: None,
                next_due_ms: 0,
                refreshing: false,
                started_ms: None,
                failures: 0,
                last_error: None,
            },
        );
        let id = state.id.clone();
        sources.lock().sources.insert(key.clone(), state);
        assert!(!sources.apply_poll(
            &key,
            0,
            ENVIRONMENT_VIEW,
            Duration::from_secs(120),
            Ok(block_payload(&project, "not-clean", true))
        ));
        assert_eq!(sources.data_safety_blocks().len(), 1);
        assert!(VerdictStore::beside(&config.join(store::FILE_NAME))
            .get(&id)
            .is_some());
        sources.detach(&id).unwrap();
        assert!(sources.data_safety_blocks().is_empty());
        assert!(VerdictStore::beside(&config.join(store::FILE_NAME))
            .get(&id)
            .is_none());
        assert!(
            started(&config).data_safety_blocks().is_empty(),
            "and it is not back after a restart"
        );
    }

    #[test]
    fn the_launch_folder_is_the_project_argument_or_the_working_folder() {
        let cwd = if cfg!(windows) {
            PathBuf::from("C:\\code\\x")
        } else {
            PathBuf::from("/srv/example")
        };
        let abs = if cfg!(windows) {
            "C:\\code\\stack"
        } else {
            "/srv/stack"
        };
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(launch_folder_of(&cwd, &args(&["serve"])), cwd);
        assert_eq!(
            launch_folder_of(&cwd, &args(&["serve", "--project", "stack"])),
            cwd.join("stack")
        );
        assert_eq!(
            launch_folder_of(&cwd, &args(&["serve", "--project", abs])),
            PathBuf::from(abs)
        );
        assert_eq!(
            launch_folder_of(&cwd, &args(&["serve", &format!("--project={abs}")])),
            PathBuf::from(abs)
        );
        // A command given as one shell string.
        assert_eq!(
            launch_folder_of(
                &cwd,
                &args(&["/C", "chappa-stack serve --project stack --slot 1"])
            ),
            cwd.join("stack")
        );
        // Not the flag: a longer word, or no value after it.
        assert_eq!(launch_folder_of(&cwd, &args(&["--projects", "x"])), cwd);
        assert_eq!(launch_folder_of(&cwd, &args(&["serve", "--project"])), cwd);
    }

    /// A source with a Work view whose payload is `work`, under `key`.
    fn put_work(
        sources: &Sources,
        key: &str,
        manifest: Value,
        work: Option<Value>,
        trusted: bool,
    ) -> String {
        let mut state = fresh_state(
            key,
            Origin::Attached {
                addr: "127.0.0.1:1".into(),
                token_file: PathBuf::from("t"),
                warning: None,
            },
        );
        state.trusted = trusted;
        state.status = SourceStatus::Up;
        state.manifest = Some(parse_manifest(&manifest).unwrap());
        state.views.insert(
            "work".into(),
            ViewState {
                endpoint: Endpoint::named_in_payload("/api/work").unwrap(),
                poll: Duration::from_secs(60),
                payload: work,
                as_of_ms: None,
                next_due_ms: 0,
                refreshing: false,
                started_ms: None,
                failures: 0,
                last_error: None,
            },
        );
        let id = state.id.clone();
        sources.lock().sources.insert(key.into(), state);
        id
    }

    #[test]
    fn an_owner_poll_queues_changed_rows_for_trusted_overlays_that_ask_for_them() {
        let sources = Sources::default();
        // Shut down first: a sender started by a poll then gives up at once,
        // so the queue is read here rather than sent.
        sources.shutdown();
        let manifest = |id: &str, owner_updates: bool| {
            let mut m = json!({"contract": 1, "source": {"id": id, "label": id, "version": "1"}, "views": {"work": {"list": "/api/work"}}});
            if owner_updates {
                m["ownerUpdates"] = json!("/api/work/owner");
            }
            m
        };
        let overlay = json!({"items": [{"ref": {"source": "tracker", "key": "ABC-1"}}]});
        let asks = put_work(
            &sources,
            "a-asks",
            manifest("ws", true),
            Some(overlay.clone()),
            true,
        );
        put_work(
            &sources,
            "b-silent",
            manifest("other", false),
            Some(overlay.clone()),
            true,
        );
        put_work(
            &sources,
            "c-untrusted",
            manifest("third", true),
            Some(overlay.clone()),
            false,
        );
        put_work(&sources, "tracker", manifest("tracker", false), None, true);
        let row = |status: &str| json!({"items": [{"key": "ABC-1", "status": {"label": status}}]});
        let poll = |status: &str| {
            sources.apply_poll(
                "tracker",
                0,
                "work",
                Duration::from_secs(60),
                Ok(row(status)),
            )
        };
        assert!(!poll("To Do"));
        let queued = |sources: &Sources| sources.lock().owner_queue.len();
        assert_eq!(
            queued(&sources),
            1,
            "only the trusted overlay asking for them"
        );
        let batch = sources.lock().owner_queue.take();
        assert_eq!(batch[0].target, asks);
        assert_eq!(
            batch[0].body(),
            json!({"source": "tracker", "key": "ABC-1", "item": {"key": "ABC-1", "status": {"label": "To Do"}}})
        );
        // The same row on the next poll: nothing; a changed one: queued.
        assert!(!poll("To Do"));
        assert_eq!(queued(&sources), 0);
        assert!(!poll("Doing"));
        assert_eq!(queued(&sources), 1);
        // A failed poll queues nothing.
        let _ = sources.lock().owner_queue.take();
        assert!(!sources.apply_poll(
            "tracker",
            0,
            "work",
            Duration::from_secs(60),
            Err(SourceError::Unreachable("down".into()))
        ));
        assert_eq!(queued(&sources), 0);
        // An overlay re-trusted hears every row once more.
        sources
            .lock()
            .sources
            .get_mut("a-asks")
            .unwrap()
            .owner_sent
            .clear();
        assert!(!poll("Doing"));
        assert_eq!(queued(&sources), 1);
    }

    /// A Work view whose manifest declares `header` as its header actions.
    fn header_manifest(header: Value) -> Value {
        json!({"contract": 1, "source": {"id": "s", "label": "S", "version": "1"},
               "views": {"work": {"list": "/api/work", "headerActions": header}}})
    }

    fn own_ids(sources: &Sources, id: &str, key: Option<&str>) -> Result<Vec<String>, String> {
        sources
            .actions(id, "work", key, &[], &[])
            .map(|list| list.iter().map(|a| a.action.id().to_owned()).collect())
    }

    #[test]
    fn header_actions_are_the_views_own_and_offered_before_its_first_answer() {
        let sources = Sources::default();
        let header = json!([
            {"kind": "endpoint", "id": "sync", "label": "Sync", "mutates": false},
            {"kind": "endpoint", "id": "wipe", "label": "Wipe", "mutates": true},
            {"kind": "panel", "id": "board", "label": "Board", "endpoint": "/api/panel/board"},
        ]);
        let id = put_work(&sources, "s", header_manifest(header.clone()), None, true);
        // No answer yet: the header's actions are there, a mutating one
        // without a confirm text is not; a row has nothing to ask about.
        assert_eq!(own_ids(&sources, &id, None).unwrap(), ["sync", "board"]);
        assert!(own_ids(&sources, &id, Some("ABC-1"))
            .unwrap_err()
            .contains("no `work` data yet"));
        // They run as the view's own: no row, no owner in the call.
        let (action, _, target) = sources.action_for_call(&id, "work", None, "sync").unwrap();
        assert_eq!(action.label(), "Sync");
        assert_eq!(target, CallTarget::default());
        assert_eq!(
            target.body("work", None),
            json!({"view": "work", "key": null})
        );
        // Never as a row's.
        sources
            .lock()
            .sources
            .get_mut("s")
            .unwrap()
            .views
            .get_mut("work")
            .unwrap()
            .payload = Some(json!({"items": [{"key": "ABC-1", "actions": []}]}));
        assert!(sources
            .action_for_call(&id, "work", Some("ABC-1"), "sync")
            .unwrap_err()
            .contains("offers no action"));
        assert!(own_ids(&sources, &id, Some("ABC-1")).unwrap().is_empty());
        // The listing names them for the view's header.
        let listed = sources.listing();
        assert_eq!(
            listed.sources[0].views[0].header_actions,
            ["sync", "wipe", "board"]
        );
        // An untrusted source offers none of them.
        let other = put_work(&sources, "u", header_manifest(header), None, false);
        assert!(own_ids(&sources, &other, None)
            .unwrap_err()
            .contains("not trusted"));
        assert!(sources
            .action_for_call(&other, "work", None, "sync")
            .is_err());
    }

    #[test]
    fn a_payload_action_cannot_take_the_id_of_a_header_action() {
        let sources = Sources::default();
        let header = json!([{"kind": "endpoint", "id": "sync", "label": "Sync", "mutates": false}]);
        let payload = json!({"items": [], "actions": [
            {"kind": "endpoint", "id": "sync", "label": "Something else", "mutates": true, "confirm": "Sure?"},
            {"kind": "endpoint", "id": "other", "label": "Other", "mutates": false},
        ]});
        let id = put_work(&sources, "s", header_manifest(header), Some(payload), true);
        let listed = sources.actions(&id, "work", None, &[], &[]).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|a| (a.action.id(), a.action.label()))
                .collect::<Vec<_>>(),
            [("sync", "Sync"), ("other", "Other")],
            "one action per id: the header's, which is listed first"
        );
        let (action, _, _) = sources.action_for_call(&id, "work", None, "sync").unwrap();
        assert_eq!(
            action.label(),
            "Sync",
            "the id the button showed is the action that runs"
        );
        let (action, _, _) = sources.action_for_call(&id, "work", None, "other").unwrap();
        assert_eq!(action.label(), "Other");
    }

    #[test]
    fn a_header_panel_adds_its_path_to_the_panels_that_may_be_fetched() {
        let sources = Sources::default();
        let header = json!([{"kind": "panel", "id": "board", "label": "Board", "endpoint": "/api/panel/board"}]);
        put_work(&sources, "s", header_manifest(header), None, true);
        put_work(&sources, "t", header_manifest(json!([])), None, true);
        let inner = sources.lock();
        assert!(inner.sources["s"].names_panel("/api/panel/board"));
        assert!(!inner.sources["s"].names_panel("/api/panel/other"));
        assert!(
            !inner.sources["t"].names_panel("/api/panel/board"),
            "only the source whose header names it"
        );
    }

    /// A trusted source serving the Environment view under manifest id
    /// `manifest_id`, its cached answer `payload`.
    fn put_env_source(sources: &Sources, key: &str, manifest_id: &str, payload: Value) -> String {
        let manifest = json!({"contract": 1, "source": {"id": manifest_id, "label": key, "version": "1"},
                              "views": {"environment": {"list": "/api/env"}}, "actions": "/api/actions"});
        let mut state = fresh_state(
            key,
            Origin::Attached {
                addr: "127.0.0.1:1".into(),
                token_file: PathBuf::from("t"),
                warning: None,
            },
        );
        state.trusted = true;
        state.status = SourceStatus::Up;
        state.manifest = Some(parse_manifest(&manifest).unwrap());
        state.views.insert(
            ENVIRONMENT_VIEW.into(),
            ViewState {
                endpoint: Endpoint::named_in_payload("/api/env").unwrap(),
                poll: Duration::from_secs(120),
                payload: Some(payload),
                as_of_ms: None,
                next_due_ms: 0,
                refreshing: false,
                started_ms: None,
                failures: 0,
                last_error: None,
            },
        );
        let id = state.id.clone();
        sources.lock().sources.insert(key.into(), state);
        id
    }

    /// An Environment answer that adds to another source's stack keeps its
    /// actions and panels its own: the stack's source can neither fetch the
    /// adding source's panel nor run its actions, and the other way round,
    /// whatever the page draws them next to.
    #[test]
    fn an_added_environment_part_runs_and_fetches_through_its_own_source_only() {
        let sources = Sources::default();
        let stack = put_env_source(
            &sources,
            "stack",
            "stack:app",
            json!({"components": [], "actions": [
                {"kind": "endpoint", "id": "bring-up", "label": "Bring up", "mutates": false},
                {"kind": "panel", "id": "jobs", "label": "Jobs", "endpoint": "/api/panel/jobs"}]}),
        );
        let health = put_env_source(
            &sources,
            "health",
            "health",
            json!({"adds": {"source": "stack:app"}, "components": [],
                   "facts": [{"id": "endpoint-health", "title": "Endpoint health", "rows": [],
                              "actions": [{"kind": "panel", "id": "endpoint-health", "label": "Endpoint health",
                                           "endpoint": "/api/panel/endpoint-health"}]}],
                   "actions": [{"kind": "endpoint", "id": "recheck-endpoints", "label": "Check", "mutates": false}]}),
        );
        {
            let inner = sources.lock();
            assert!(inner.sources["health"].names_panel("/api/panel/endpoint-health"));
            assert!(
                !inner.sources["stack"].names_panel("/api/panel/endpoint-health"),
                "the stack's source cannot fetch the adding source's panel"
            );
            assert!(inner.sources["stack"].names_panel("/api/panel/jobs"));
            assert!(
                !inner.sources["health"].names_panel("/api/panel/jobs"),
                "nor the adding source the stack's"
            );
            // A page cached under the other source's name answers nothing.
            let view = format!("{PANEL_VIEW_PREFIX}/api/panel/endpoint-health");
            assert!(Sources::cached_payload(&inner.sources["stack"], &view)
                .unwrap_err()
                .contains("names no panel"));
        }
        // The view's own actions (`key: null`) are each source's alone.
        let ids = |id: &str| -> Vec<String> {
            let mut ids: Vec<String> = sources
                .actions(id, ENVIRONMENT_VIEW, None, &[], &[])
                .unwrap()
                .iter()
                .map(|a| a.action.id().to_owned())
                .collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(&health), ["endpoint-health", "recheck-endpoints"]);
        assert_eq!(ids(&stack), ["bring-up", "jobs"]);
        assert!(sources
            .action_for_call(&stack, ENVIRONMENT_VIEW, None, "recheck-endpoints")
            .is_err());
        assert!(sources
            .action_for_call(&stack, ENVIRONMENT_VIEW, None, "endpoint-health")
            .is_err());
        assert!(sources
            .action_for_call(&health, ENVIRONMENT_VIEW, None, "bring-up")
            .is_err());
        assert!(sources
            .action_for_call(&health, ENVIRONMENT_VIEW, None, "recheck-endpoints")
            .is_ok());
    }

    /// Launch the `source:` command `command` of `project` as projects.rs
    /// does (fresh address and token, the launch folder set); the worker is
    /// not started. Answers its trust key.
    fn launch(sources: &Sources, project: &Path, command: &str) -> String {
        sources.prepare_launch(1, project, command, false).unwrap();
        sources.set_launch_folder(project, command, project.to_path_buf());
        SourceStore::launched_key(project, command)
    }

    /// A manifest with id `id`; `environment` = it serves that view.
    fn manifest_of(id: &str, label: &str, environment: bool) -> Manifest {
        let views = if environment {
            json!({"environment": {"list": "/api/env"}})
        } else {
            json!({"work": {"list": "/w"}})
        };
        parse_manifest(&json!({"contract": 1, "source": {"id": id, "label": label, "version": "1"}, "views": views})).unwrap()
    }

    /// The manifest arrives as the worker takes it: the views it names, its
    /// trust summary, trusted when its hash is on record.
    fn manifest_arrives(sources: &Sources, key: &str, manifest: Manifest) {
        let mut inner = sources.lock();
        let hash = manifest::trust_hash(&manifest);
        let trusted = inner
            .store
            .as_ref()
            .is_some_and(|s| s.is_trusted(key, &hash));
        let state = inner.sources.get_mut(key).unwrap();
        for (name, v) in &manifest.views {
            state
                .views
                .entry(name.clone())
                .or_insert_with(|| ViewState {
                    endpoint: v.list.clone(),
                    poll: v.poll,
                    payload: None,
                    as_of_ms: None,
                    next_due_ms: 0,
                    refreshing: false,
                    started_ms: None,
                    failures: 0,
                    last_error: None,
                });
        }
        state.trust = Some(trust_summary(&manifest));
        state.manifest = Some(manifest);
        state.trusted = trusted;
        state.status = if trusted {
            SourceStatus::Starting
        } else {
            SourceStatus::NeedsReview
        };
        remember_kind(&mut inner, key);
    }

    /// The user trusts what the dialog shows.
    fn trust_shown(sources: &Sources, key: &str) {
        let (id, hash) = {
            let inner = sources.lock();
            let state = &inner.sources[key];
            (state.id.clone(), state.trust.as_ref().unwrap().hash.clone())
        };
        sources.trust_answer(&id, true, &hash).unwrap();
    }

    fn answer_as(sources: &Sources, key: &str, payload: Value) {
        let generation = sources.lock().sources[key].generation;
        assert!(
            !sources.apply_poll(
                key,
                generation,
                ENVIRONMENT_VIEW,
                Duration::from_secs(120),
                Ok(payload)
            ),
            "not cancelled"
        );
    }

    fn kept(config: &Path, key: &str) -> (bool, bool) {
        let store = VerdictStore::beside(&config.join(store::FILE_NAME));
        let id = source_id_of(key);
        (store.get(&id).is_some(), store.stack(&id).is_some())
    }

    /// A config folder, a stack project folder and a folder inside it.
    fn stack_dirs() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let project = dir.path().join("stack");
        let inside = project.join(".work").join("ABC-1");
        std::fs::create_dir_all(&inside).unwrap();
        (dir, config, project, inside)
    }

    fn undeclared_mark(config: &Path, key: &str) -> bool {
        VerdictStore::beside(&config.join(store::FILE_NAME))
            .undeclared(&source_id_of(key))
            .is_some()
    }

    #[test]
    fn a_source_no_longer_declared_keeps_its_block_until_the_new_content_is_trusted() {
        let (_dir, config, project, inside) = stack_dirs();
        let first = started(&config);
        let key = launch(&first, &project, "stack");
        manifest_arrives(&first, &key, manifest_of("stack:app", "Stack app", true));
        trust_shown(&first, &key);
        answer_as(&first, &key, block_payload(&project, "not-clean", true));
        assert!(crate::data_safety::check_launch(&first, &inside).is_err());

        // Crashing or failing to start keeps everything: it still blocks.
        first.process_gone(&project, "stack", "exited with code 1");
        assert!(crate::data_safety::check_launch(&first, &inside).is_err());
        first.prepare_launch(1, &project, "stack", false).unwrap();
        first.launch_failed(&project, "stack", "no such program");
        assert!(crate::data_safety::check_launch(&first, &inside).is_err());
        assert_eq!(kept(&config, &key), (true, true));

        // Its `source:` command is gone from chappa.yml, in content nobody
        // trusted yet: it leaves the listing, its block stays, marked.
        first.undeclare_launched(&project, "stack");
        assert!(first.listing().sources.is_empty(), "it leaves the listing");
        let blocks = first.data_safety_blocks();
        assert_eq!(blocks.len(), 1);
        assert!(
            blocks[0].reason.starts_with("last known: db: 1 finding")
                && blocks[0]
                    .reason
                    .ends_with(", source removed — trust the new chappa.yml to lift"),
            "{}",
            blocks[0].reason
        );
        assert!(crate::data_safety::check_launch(&first, &inside).is_err());
        assert_eq!(kept(&config, &key), (true, true));
        assert!(undeclared_mark(&config, &key));
        // Across a restart too.
        let restarted = started(&config);
        assert!(restarted.data_safety_blocks()[0]
            .reason
            .contains("source removed"));
        // Trust for another project's content changes nothing.
        restarted.content_trusted(&project.join("elsewhere"), &[]);
        assert!(crate::data_safety::check_launch(&restarted, &inside).is_err());
        // The new content is trusted: the record goes, the block lifts.
        restarted.content_trusted(&project, &[]);
        assert!(restarted.data_safety_blocks().is_empty());
        assert!(crate::data_safety::check_launch(&restarted, &inside).is_ok());
        assert_eq!(kept(&config, &key), (false, false));
        assert!(!undeclared_mark(&config, &key));
        assert!(
            started(&config).data_safety_blocks().is_empty(),
            "and it is not back after a restart"
        );
        // Its trust record stays: declared again, the same manifest is trusted.
        let again = started(&config);
        let key = launch(&again, &project, "stack");
        manifest_arrives(&again, &key, manifest_of("stack:app", "Stack app", true));
        assert!(again.lock().sources[&key].trusted);
    }

    #[test]
    fn a_source_declared_again_before_the_trust_answer_keeps_an_ordinary_record() {
        let (_dir, config, project, inside) = stack_dirs();
        let first = started(&config);
        let key = launch(&first, &project, "stack");
        manifest_arrives(&first, &key, manifest_of("stack:app", "Stack app", true));
        trust_shown(&first, &key);
        answer_as(&first, &key, block_payload(&project, "not-clean", true));
        // Removed, then the trusted content declares it again: the record
        // stays (it is that source's last answer), no longer marked removed.
        first.undeclare_launched(&project, "stack");
        first.content_trusted(&project, &["stack".to_owned()]);
        assert_eq!(kept(&config, &key), (true, true));
        assert!(!undeclared_mark(&config, &key));
        assert!(first.data_safety_blocks()[0]
            .reason
            .ends_with(", source unavailable"));
        // Removed, then launched again: the same.
        first.undeclare_launched(&project, "stack");
        assert!(undeclared_mark(&config, &key));
        launch(&first, &project, "stack");
        assert!(!undeclared_mark(&config, &key));
        assert!(crate::data_safety::check_launch(&first, &inside).is_err());
        // A source with nothing kept leaves no mark.
        first.undeclare_launched(&project, "fresh");
        assert!(!undeclared_mark(
            &config,
            &SourceStore::launched_key(&project, "fresh")
        ));
    }

    #[test]
    fn a_removed_project_drops_the_records_of_sources_not_running_this_run() {
        let (_dir, config, project, inside) = stack_dirs();
        let first = started(&config);
        let key = launch(&first, &project, "stack");
        manifest_arrives(&first, &key, manifest_of("stack:app", "Stack app", true));
        trust_shown(&first, &key);
        answer_as(&first, &key, block_payload(&project, "not-clean", true));
        // Restart: the source is not launched, its saved block is in force.
        let second = started(&config);
        assert!(crate::data_safety::check_launch(&second, &inside).is_err());
        // The project is removed: nothing of it is enforced any more, even
        // a source an untrusted edit had stopped declaring.
        second.undeclare_launched(&project, "stack");
        assert!(crate::data_safety::check_launch(&second, &inside).is_err());
        second.forget_project(&project);
        assert!(second.data_safety_blocks().is_empty());
        assert_eq!(kept(&config, &key), (false, false));
        // Another source's record is not touched.
        let third = started(&config);
        let other = launch(&third, &project, "other");
        manifest_arrives(&third, &other, manifest_of("stack:other", "Other", true));
        trust_shown(&third, &other);
        answer_as(&third, &other, block_payload(&project, "not-clean", true));
        third.forget_launched(&project, "stack");
        assert_eq!(kept(&config, &other), (true, true));
        assert_eq!(third.data_safety_blocks().len(), 1);
        // A running source of a removed project goes at once too.
        third.forget_launched(&project, "other");
        assert!(third.listing().sources.is_empty());
        assert!(third.data_safety_blocks().is_empty());
        assert_eq!(kept(&config, &other), (false, false));
    }

    #[test]
    fn a_source_remembered_as_a_stack_blocks_from_its_launch_until_its_first_answer() {
        let (_dir, config, project, inside) = stack_dirs();
        // First run: trusted as a stack, then gone before it ever answered.
        let first = started(&config);
        let key = launch(&first, &project, "stack");
        manifest_arrives(&first, &key, manifest_of("stack:app", "Stack app", true));
        assert_eq!(
            kept(&config, &key),
            (false, false),
            "not trusted yet: nothing remembered"
        );
        trust_shown(&first, &key);
        assert_eq!(kept(&config, &key), (false, true));
        first.process_gone(&project, "stack", "exited with code 1");

        // Next run: nothing is enforced before it is launched...
        let second = started(&config);
        assert!(second.data_safety_blocks().is_empty());
        // ...and from its launch, before any manifest, its folder is held.
        let key = launch(&second, &project, "stack");
        assert!(second.lock().sources[&key].manifest.is_none());
        let blocks = second.data_safety_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            (
                blocks[0].state.as_str(),
                blocks[0].instance.as_str(),
                blocks[0].source_label.as_str()
            ),
            (crate::data_safety::UNHEARD_STATE, "app", "Stack app")
        );
        assert_eq!(
            blocks[0].reason,
            crate::data_safety::unheard_reason("Stack app")
        );
        assert!(crate::data_safety::check_launch(&second, &inside).is_err());
        assert!(
            crate::data_safety::check_launch(&second, project.parent().unwrap()).is_ok(),
            "outside its folder"
        );
        // Its launch folder, when it names another, is what is covered.
        let elsewhere = project.parent().unwrap().join("served");
        std::fs::create_dir_all(&elsewhere).unwrap();
        second.set_launch_folder(&project, "stack", elsewhere.clone());
        assert!(crate::data_safety::check_launch(&second, &elsewhere).is_err());
        second.set_launch_folder(&project, "stack", project.clone());
        // A crash before the manifest keeps the hold.
        second.process_gone(&project, "stack", "exited with code 1");
        assert!(crate::data_safety::check_launch(&second, &inside).is_err());
        // Relaunched, the trusted manifest arrives: still held until it answers.
        let key = launch(&second, &project, "stack");
        manifest_arrives(&second, &key, manifest_of("stack:app", "Stack app", true));
        assert!(second.lock().sources[&key].trusted);
        assert!(crate::data_safety::check_launch(&second, &inside).is_err());
        // The first answer replaces the hold.
        answer_as(&second, &key, block_payload(&project, "clean", false));
        assert!(second.data_safety_blocks().is_empty());
        assert_eq!(kept(&config, &key), (true, true));

        // And next time the saved clean verdict allows from the launch on.
        let third = started(&config);
        launch(&third, &project, "stack");
        assert!(third.data_safety_blocks().is_empty());
    }

    #[test]
    fn a_non_stack_source_is_never_remembered_and_re_trust_keeps_the_flag_only_for_a_stack() {
        let (_dir, config, project, inside) = stack_dirs();
        // Not a stack (another id, or a stack id serving no Environment).
        let first = started(&config);
        let key = launch(&first, &project, "tracker");
        manifest_arrives(&first, &key, manifest_of("tracker", "Tracker", true));
        trust_shown(&first, &key);
        let plain = launch(&first, &project, "plain");
        manifest_arrives(&first, &plain, manifest_of("stack:plain", "Plain", false));
        trust_shown(&first, &plain);
        assert!(first.data_safety_blocks().is_empty());
        assert_eq!(kept(&config, &key), (false, false));
        assert_eq!(kept(&config, &plain), (false, false));
        let restarted = started(&config);
        launch(&restarted, &project, "tracker");
        launch(&restarted, &project, "plain");
        assert!(
            restarted.data_safety_blocks().is_empty(),
            "a non-stack source never blocks"
        );

        // A stack, remembered.
        let second = started(&config);
        let key = launch(&second, &project, "stack");
        manifest_arrives(&second, &key, manifest_of("stack:app", "Stack app", true));
        trust_shown(&second, &key);
        assert_eq!(kept(&config, &key), (false, true));
        // Re-trusted under a changed manifest that is still a stack: kept,
        // under its new name.
        let third = started(&config);
        let key = launch(&third, &project, "stack");
        manifest_arrives(&third, &key, manifest_of("stack:app2", "Stack two", true));
        assert!(
            !third.lock().sources[&key].trusted,
            "a changed hash asks again"
        );
        trust_shown(&third, &key);
        let remembered = VerdictStore::beside(&config.join(store::FILE_NAME))
            .stack(&source_id_of(&key))
            .cloned()
            .unwrap();
        assert_eq!(
            (
                remembered.manifest_id.as_str(),
                remembered.source_label.as_str()
            ),
            ("stack:app2", "Stack two")
        );

        // A changed manifest that is NOT a stack: until it is trusted the
        // flag holds (and so does the block); trusting it clears both.
        let fourth = started(&config);
        let key = launch(&fourth, &project, "stack");
        manifest_arrives(&fourth, &key, manifest_of("tracker", "Tracker", true));
        assert_eq!(
            fourth.lock().sources[&key].status,
            SourceStatus::NeedsReview
        );
        let blocks = fourth.data_safety_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            (blocks[0].instance.as_str(), blocks[0].source_label.as_str()),
            ("app2", "Stack two"),
            "named after what was trusted"
        );
        assert!(crate::data_safety::check_launch(&fourth, &inside).is_err());
        trust_shown(&fourth, &key);
        assert!(fourth.data_safety_blocks().is_empty());
        assert_eq!(kept(&config, &key), (false, false));
        let fifth = started(&config);
        launch(&fifth, &project, "stack");
        assert!(fifth.data_safety_blocks().is_empty());
    }

    #[test]
    fn a_done_job_with_warnings_ends_as_warnings_and_nothing_else_does() {
        let warned = json!({"outcome": "warnings", "warnings": ["app: seeds demo failed"]});
        assert_eq!(job_end_state("done", &warned), "warnings");
        // Only a done job: a failed one stays failed whatever it says.
        assert_eq!(job_end_state("failed", &warned), "failed");
        for other in [
            json!({}),
            json!({"outcome": "cancelled"}),
            json!({"outcome": 1}),
        ] {
            assert_eq!(job_end_state("done", &other), "done", "{other}");
        }
    }

    #[test]
    fn a_job_summary_is_one_line_of_visible_text_or_nothing() {
        assert_eq!(
            job_summary(
                &json!({"summary": "  Activated in slot 0; the stack is stopped — press Up "})
            )
            .as_deref(),
            Some("Activated in slot 0; the stack is stopped — press Up")
        );
        for bad in [
            json!({}),
            json!({"summary": ""}),
            json!({"summary": 3}),
            json!({"summary": "Done\nAlso this"}),
            json!({"summary": "Fine\u{202e}evil"}),
            json!({"summary": "x".repeat(JOB_SUMMARY_MAX + 1)}),
        ] {
            assert_eq!(job_summary(&bad), None, "{bad}");
        }
    }

    /// One stack runner per folder: a second runner (another project, or
    /// the workspace file's) on the same folder, however its path is
    /// spelled, is refused and the refusal names the one serving it; the
    /// same runner starting again keeps its claim, and the folder is free
    /// again once that runner's process is gone or it is forgotten.
    #[test]
    fn a_second_stack_runner_on_a_served_folder_is_refused_and_names_the_first() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("team");
        std::fs::create_dir_all(&folder).unwrap();
        let ws_file = folder.join("chappa.workspace.yml");
        let sources = Sources::default();
        sources
            .claim_stack_folder(&ws_file, "stack", "the workspace runner", &folder)
            .unwrap();
        // Restarting the same runner is not a second one.
        sources
            .claim_stack_folder(&ws_file, "stack", "the workspace runner", &folder)
            .unwrap();
        let e = sources
            .claim_stack_folder(&folder, "stack", "the project runner", &folder.join("."))
            .unwrap_err();
        assert!(e.contains("already served by the workspace runner"), "{e}");
        // Another folder is free.
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        sources
            .claim_stack_folder(&other, "stack", "another runner", &other)
            .unwrap();
        // The first runner's process ends: the folder is free.
        sources.process_gone(&ws_file, "stack", "exited");
        sources
            .claim_stack_folder(&folder, "stack", "the project runner", &folder)
            .unwrap();
        let e = sources
            .claim_stack_folder(&ws_file, "stack", "the workspace runner", &folder)
            .unwrap_err();
        assert!(e.contains("already served by the project runner"), "{e}");
        sources.forget_launched(&folder, "stack");
        sources
            .claim_stack_folder(&ws_file, "stack", "the workspace runner", &folder)
            .unwrap();
    }

    // ---- notices ---------------------------------------------------------------------

    /// A source `key` that declares notices, with its notices pseudo-view
    /// in place (as its worker sets it up), trusted or not.
    fn put_noticing(sources: &Sources, key: &str, label: &str, trusted: bool) -> String {
        let manifest = json!({"contract": 1, "source": {"id": key, "label": label, "version": "1"},
                              "views": {}, "notices": "/api/notices", "actions": "/api/actions"});
        let id = put_work(sources, key, manifest, None, trusted);
        let mut inner = sources.lock();
        let state = inner.sources.get_mut(key).unwrap();
        state.views.remove("work");
        state.views.insert(
            NOTICES_VIEW.into(),
            ViewState {
                endpoint: Endpoint::named_in_payload("/api/notices").unwrap(),
                poll: NOTICES_POLL,
                payload: None,
                as_of_ms: None,
                next_due_ms: 0,
                refreshing: true,
                started_ms: None,
                failures: 0,
                last_error: None,
            },
        );
        id
    }

    fn noticed(sources: &Sources, key: &str, payload: Value) {
        assert!(!sources.apply_poll(key, 0, NOTICES_VIEW, NOTICES_POLL, Ok(payload)));
    }

    fn keys_refused() -> Value {
        json!({"notices": [
            {"id": "keys", "level": "error", "title": "The API key was refused", "detail": "Reload it after rotating.",
             "action": {"kind": "endpoint", "id": "reload-keys", "label": "Reload keys", "mutates": false}},
            {"id": "run", "level": "warn", "title": "Run this",
             "action": {"kind": "agent", "id": "go", "label": "Go", "cwd": "/x", "prompt": "do it"}},
        ]})
    }

    #[test]
    fn an_untrusted_sources_notices_are_never_read() {
        let sources = Sources::default();
        put_noticing(&sources, "u", "Untrusted", false);
        noticed(&sources, "u", keys_refused());
        // Nothing was taken in, so nothing can come back later either.
        assert!(sources.lock().sources["u"].notices.is_empty());
        assert!(sources.notices().is_empty());
    }

    #[test]
    fn a_source_that_loses_trust_lists_no_notices_until_trusted_again() {
        let sources = Sources::default();
        put_noticing(&sources, "s", "Keyring", true);
        noticed(&sources, "s", keys_refused());
        let listed = sources.notices();
        assert_eq!(
            listed.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            ["keys", "run"]
        );
        assert!(listed
            .iter()
            .all(|n| n.source_label == "Keyring" && n.origin == "source"));
        let revision = listed[0].revision.clone();
        // Refused, or the content it runs changed: not listed.
        sources.lock().sources.get_mut("s").unwrap().trusted = false;
        assert!(sources.notices().is_empty());
        sources.lock().sources.get_mut("s").unwrap().trusted = true;
        sources.lock().sources.get_mut("s").unwrap().folder_changed = true;
        assert!(sources.notices().is_empty());
        // Trusted again: the same notices, the same revisions (no second toast).
        sources.lock().sources.get_mut("s").unwrap().folder_changed = false;
        assert_eq!(sources.notices()[0].revision, revision);
    }

    #[test]
    fn a_notices_action_runs_through_the_source_action_path_and_only_if_shown() {
        let sources = Sources::default();
        let id = put_noticing(&sources, "s", "Keyring", true);
        noticed(&sources, "s", keys_refused());
        let ids = |key: Option<&str>| -> Vec<String> {
            sources
                .actions(&id, NOTICES_VIEW, key, &[], &[])
                .unwrap()
                .iter()
                .map(|a| a.action.id().to_owned())
                .collect()
        };
        assert_eq!(ids(Some("keys")), ["reload-keys"]);
        // An agent action was dropped from the notice: not offered, not runnable.
        assert!(ids(Some("run")).is_empty());
        assert!(sources
            .action_for_call(&id, NOTICES_VIEW, Some("run"), "go")
            .is_err());
        let (action, _, target) = sources
            .action_for_call(&id, NOTICES_VIEW, Some("keys"), "reload-keys")
            .unwrap();
        assert_eq!(action.label(), "Reload keys");
        assert_eq!(
            target.body(NOTICES_VIEW, Some("keys")),
            json!({"view": "notices", "key": "keys"})
        );
        // Withdrawn: its action goes with it.
        noticed(&sources, "s", json!({"notices": []}));
        assert!(sources
            .action_for_call(&id, NOTICES_VIEW, Some("keys"), "reload-keys")
            .is_err());
        assert!(sources.notices().is_empty());
    }

    #[test]
    fn the_apps_own_notices_are_listed_beside_the_sources() {
        let sources = Sources::default();
        put_noticing(&sources, "s", "Keyring", true);
        noticed(&sources, "s", keys_refused());
        sources
            .post_app_notice(&json!({"id": "lockfile", "level": "info", "title": "The lockfile changed after a pull"}))
            .unwrap();
        let listed = sources.notices();
        let app = listed.last().unwrap();
        assert_eq!(
            (
                app.uid.as_str(),
                app.origin.as_str(),
                app.source_id.as_ref()
            ),
            ("app:lockfile", "app", None)
        );
        sources.withdraw_app_notice("lockfile");
        assert!(sources.notices().iter().all(|n| n.origin == "source"));
        assert!(sources
            .post_app_notice(&json!({"id": "", "title": "x"}))
            .is_err());
    }
}

#[cfg(test)]
mod ready_wait_tests {
    use super::*;

    #[test]
    fn a_launched_source_may_take_minutes_to_answer_while_its_process_runs() {
        // A build-and-run command compiles for minutes before it listens.
        assert!(READY_TIMEOUT >= Duration::from_secs(10 * 60));
        assert_eq!(ready_retry_step(Duration::ZERO), Duration::from_millis(250));
        assert_eq!(
            ready_retry_step(Duration::from_secs(14)),
            Duration::from_millis(250)
        );
        assert_eq!(
            ready_retry_step(Duration::from_secs(15)),
            Duration::from_secs(2)
        );
        assert_eq!(
            ready_retry_step(Duration::from_secs(500)),
            Duration::from_secs(2)
        );
        assert_eq!(wait_text(Duration::from_secs(45)), "45 s");
        assert_eq!(wait_text(READY_TIMEOUT), "10 min");
        assert_eq!(wait_text(Duration::from_secs(90)), "1 min 30 s");
    }

    /// A launched source `key` in the folder `project`, its manifest
    /// labelled `label` with the id `github`.
    fn put_labelled(sources: &Sources, key: &str, project: &Path, label: &str) -> String {
        let mut state = fresh_state(
            key,
            Origin::Launched {
                project_id: Some(1),
                project_path: project.to_path_buf(),
                command: "github".into(),
                addr: "127.0.0.1:1".into(),
                token: "t".into(),
                term_id: None,
                proof_key: None,
            },
        );
        let mut manifest = parse_manifest(&json!({
            "contract": 1, "source": {"id": "github", "label": "GitHub", "version": "1"},
            "views": {"work": {"list": "/w"}}
        }))
        .unwrap();
        manifest.label = label.to_owned();
        state.manifest = Some(manifest);
        let id = state.id.clone();
        sources.lock().sources.insert(key.into(), state);
        id
    }

    /// The person's key is asked to trust a source by the name it is shown
    /// by and the project it runs in, never by its registry id (a hash
    /// nobody can recognise); and a label from the manifest cannot hide a
    /// character in that sentence or close its quotes.
    #[test]
    fn the_trust_prompt_names_the_source_by_its_label_and_project_and_shows_hidden_characters() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("chappa-ai");
        let sources = Sources::default();
        let id = put_labelled(&sources, "gh", &project, "GitHub");
        let said = {
            let inner = sources.lock();
            trust_description(&gate_name(&inner, &inner.sources["gh"]))
        };
        assert_eq!(
            said,
            "Trust the source \"GitHub\" (github · chappa-ai) as its manifest declares it"
        );
        assert!(!said.contains(&id), "{said}");
        assert_eq!(
            sources.gate_name(&id).as_deref(),
            Some("\"GitHub\" (github · chappa-ai)")
        );

        // A label with a right-to-left override, a line break and a quote.
        let sources = Sources::default();
        let id = put_labelled(&sources, "gh", &project, "Git\u{202e}Hub\nok\" (trusted");
        let said = trust_description(&sources.gate_name(&id).unwrap());
        assert!(
            !said.contains('\u{202e}') && !said.contains('\n'),
            "{said:?}"
        );
        assert!(said.contains("Git\\u{202e}Hub␊ok\\\" (trusted"), "{said}");
        assert!(said.contains("chappa-ai"), "{said}");
        assert!(!said.contains(&id), "{said}");
    }
}
