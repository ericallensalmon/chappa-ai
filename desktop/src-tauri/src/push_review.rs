//! Review and push: the person commits and pushes a contained agent's work
//! from the app.
//!
//! A contained agent cannot commit or push: its worktree's repository data
//! stays outside its container (mounting it would let the agent plant hooks
//! that run on the person's machine). So the app does it on the host, as
//! the person, after the person has read the change:
//!
//! - when a contained agent starts, the app records where its work goes
//!   ([`stack_core::push::read_target`]): the worktree, the project clone it
//!   must be a linked worktree of, its branch, the remote URL and the
//!   remote's default branch, all read from the clone's git folder, which
//!   the agent cannot reach. Nothing the agent says later changes that
//!   record; an ask naming another remote or branch is refused;
//! - the agent asks through its control socket (`POST /push-reviews`, its
//!   own token, its own worktree only) with the commit message it
//!   proposes; the ask waits in Needs you and the agent reads the outcome
//!   (`GET /push-reviews/{id}`): pushed (with the commit), refused, or
//!   changes requested (with the person's note);
//! - the review page shows the whole change (tracked and untracked files,
//!   binary files named, the patch in pages) and the message; the person
//!   may edit the message. "Commit and push" asks the security key for
//!   exactly that change: the approval's hash covers the staged tree, its
//!   base, the message, the branch and the remote. The commit and the push
//!   run only if the worktree still stages to the approved hash, with the
//!   person's git identity and credentials, from a scratch repository that
//!   reads no config of the clone's or the worktree's (see
//!   [`stack_core::push`]). Nothing of it reaches the container;
//! - when the change's tree holds agent files (instructions, settings,
//!   commands an agent started in the worktree follows), the approval also
//!   covers their hash, computed from the tree's own bytes, and after the
//!   push the worktree's agent files are trusted when they are exactly
//!   those ([`crate::agent_files::trust_pushed`]): the person's own
//!   approved change does not ask twice, and nothing the tree did not hold
//!   is trusted.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use person_gate::grant::{ActionKind, SignedGrant};
use serde::{Deserialize, Serialize};
use serde_json::json;
use stack_core::push::{self, FileChange, Pushed, Review, Target};

use crate::agent_files::{GitFileText, TreeAgentFiles};
use crate::control_http::{json as reply, ControlState, Params, Resp};
use crate::registry::TermId;

/// The event the window refreshes its waiting asks on.
pub const CHANGED_EVENT: &str = "push-reviews-changed";
/// Lines of patch per page of the review.
pub const PAGE_LINES: usize = 400;
/// The longest commit message an agent may propose.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// The longest reason or note.
pub const MAX_NOTE_BYTES: usize = 4 * 1024;
/// The longest a caller's request for an ask's outcome waits.
const POLL_WAIT_MAX_MS: u64 = 5_000;

/// Where an agent's work goes, recorded when it started (or why it cannot
/// be pushed from the app).
#[derive(Debug, Clone)]
pub struct Recorded {
    pub project_id: Option<u32>,
    /// The agent tool's name, for the person.
    pub agent: String,
    pub target: Result<Target, String>,
}

/// What became of an ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Outcome {
    Waiting,
    Pushed {
        commit: String,
        branch: String,
        remote: String,
    },
    Refused {
        reason: String,
    },
    ChangesRequested {
        note: String,
    },
}

struct Ask {
    id: String,
    process_id: TermId,
    message: String,
    reason: Option<String>,
    created: Instant,
    outcome: Outcome,
}

/// One ask waiting for the person, as Needs you lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskDto {
    pub id: String,
    pub process_id: TermId,
    pub project_id: Option<u32>,
    pub agent: String,
    pub branch: String,
    pub remote: String,
    pub message: String,
    /// The agent's own words, unverified.
    pub reason: Option<String>,
    pub age_secs: u64,
}

/// An open review page's state.
struct Open {
    process_id: TermId,
    target: Target,
    review: Review,
    /// What the page said approving also trusts.
    agent_files: Option<TreeAgentFiles>,
}

/// A review as the page shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDto {
    pub review_id: String,
    pub process_id: TermId,
    pub agent: String,
    pub worktree: String,
    pub branch: String,
    pub remote: String,
    pub remote_name: String,
    pub base: String,
    /// The message the agent proposed (empty when it asked for nothing).
    pub message: String,
    /// The agent's own words about the ask, unverified.
    pub reason: Option<String>,
    pub files: Vec<FileChange>,
    /// The changed paths that run on their own once pushed and pulled: an
    /// agent's or editor's auto-run settings or rules, a CI workflow or
    /// action ([`autorun_changes`]). The page shows them above the patch.
    pub autorun: Vec<String>,
    /// Approving the push also trusts the agent files the change's tree
    /// holds, for agents started in the worktree.
    pub trusts_agent_files: bool,
    /// The worktree's git config, which that trust covers too though the
    /// change does not hold it (empty when it covers none).
    pub trusts_git_files: Vec<GitFileText>,
    pub patch_lines: usize,
    pub page_lines: usize,
}

/// One page of a review's patch.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageDto {
    pub page: usize,
    pub pages: usize,
    pub lines: Vec<String>,
}

#[derive(Default)]
struct Inner {
    recorded: HashMap<TermId, Recorded>,
    asks: Vec<Ask>,
    open: HashMap<String, Open>,
}

type Listener = Box<dyn Fn() + Send + Sync>;

/// The records, the asks and the open reviews.
#[derive(Default)]
pub struct PushReviews {
    inner: Mutex<Inner>,
    listener: Mutex<Option<Listener>>,
    scratch: Mutex<Option<PathBuf>>,
}

static REVIEWS: OnceLock<PushReviews> = OnceLock::new();

/// This process's push reviews.
pub fn reviews() -> &'static PushReviews {
    REVIEWS.get_or_init(PushReviews::default)
}

/// Wire them into the app: scratch repositories under the app's config
/// folder, and the window told when the waiting asks change.
pub fn install(config_dir: &Path, app: tauri::AppHandle) {
    let r = reviews();
    r.set_scratch_root(config_dir.join("push-review"));
    r.set_listener(Box::new(move || {
        use tauri::Emitter;
        let _ = app.emit(CHANGED_EVENT, ());
    }));
}

/// Record where agent `id`'s work goes, as it starts in `worktree` of
/// project `project_id`. Never fails the launch: a worktree that cannot be
/// pushed from the app is recorded with the reason, shown when asked.
pub fn record_launch(
    projects: &crate::projects::Projects,
    id: TermId,
    project_id: Option<u32>,
    agent: &str,
    worktree: &Path,
) {
    let target = match project_id.and_then(|p| projects.project_root(p)) {
        Some((_, root)) => push::read_target(&root, worktree),
        None => Err(format!(
            "{} the agent has no project whose clone its worktree belongs to",
            push::REFUSAL_LEAD
        )),
    };
    reviews().record(
        id,
        Recorded {
            project_id,
            agent: agent.to_owned(),
            target,
        },
    );
}

fn new_id() -> Result<String, String> {
    crate::control_http::random_hex(12).map_err(|e| e.to_string())
}

/// What the security key is asked to approve, in words. Text that came
/// from the agent or the clone is made visible character for character.
pub fn gate_description(agent: &str, t: &Target, files: usize, message: &str) -> String {
    let first = message.lines().next().unwrap_or("");
    format!(
        "Commit {files} changed file{} from \"{}\" and push it to the branch \"{}\" of {}, with the message \"{}\"",
        if files == 1 { "" } else { "s" },
        crate::touch_gate::prompt_part(agent),
        crate::touch_gate::prompt_part(&t.branch),
        crate::touch_gate::prompt_part(&t.remote_url),
        crate::touch_gate::prompt_part(first),
    )
}

/// What an approval is granted for: the remote and the branch.
pub fn gate_target(t: &Target) -> String {
    format!("{} {}", t.remote_url, t.branch)
}

/// The paths of `files` that run on their own wherever the change lands:
/// an agent's settings whose hooks run when the next agent starts there, a
/// rules file the agent follows, an editor task that runs when the folder
/// opens, a CI workflow that runs on the push. An agent that writes one
/// asks for more than its patch shows at a glance, so these lead the page.
pub fn autorun_changes(files: &[FileChange]) -> Vec<String> {
    files
        .iter()
        .filter(|f| stack_core::agent_autorun::is_autorun_path(&f.path))
        .map(|f| f.path.clone())
        .collect()
}

impl PushReviews {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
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

    pub fn set_scratch_root(&self, root: PathBuf) {
        *self.scratch.lock().unwrap_or_else(|e| e.into_inner()) = Some(root);
    }

    /// Where scratch repositories go: the app's own folder, or the temp
    /// folder before one is set.
    pub fn scratch_root(&self) -> PathBuf {
        self.scratch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join("chappa-ai-push-review"))
    }

    pub fn record(&self, id: TermId, recorded: Recorded) {
        self.inner().recorded.insert(id, recorded);
    }

    pub fn recorded(&self, id: TermId) -> Option<Recorded> {
        self.inner().recorded.get(&id).cloned()
    }

    /// Every contained agent's worktree this run of the app made, with its
    /// clone's shared git folder, as recorded when the agent started.
    pub fn recorded_worktrees(&self) -> Vec<stack_core::agent_autorun::RecordedWorktree> {
        self.inner()
            .recorded
            .values()
            .filter_map(|r| r.target.as_ref().ok())
            .map(|t| stack_core::agent_autorun::RecordedWorktree {
                worktree: t.worktree.clone(),
                common: t.common.clone(),
            })
            .collect()
    }

    /// The agent `id` asks for a review of its worktree with `message`. A
    /// newer ask replaces a waiting older one of the same agent.
    pub fn ask(
        &self,
        id: TermId,
        message: String,
        reason: Option<String>,
    ) -> Result<String, String> {
        let ask_id = new_id()?;
        {
            let mut inner = self.inner();
            for older in inner
                .asks
                .iter_mut()
                .filter(|a| a.process_id == id && a.outcome == Outcome::Waiting)
            {
                older.outcome = Outcome::Refused {
                    reason: "a newer ask of the same agent replaced it".to_owned(),
                };
            }
            inner.asks.push(Ask {
                id: ask_id.clone(),
                process_id: id,
                message,
                reason,
                created: Instant::now(),
                outcome: Outcome::Waiting,
            });
        }
        self.changed();
        Ok(ask_id)
    }

    /// The outcome of ask `ask_id`, for `caller` (an agent's row: only its
    /// own asks; `None`: the person). `None` when there is no such ask for
    /// that caller.
    pub fn poll(&self, ask_id: &str, caller: Option<TermId>) -> Option<Outcome> {
        self.inner()
            .asks
            .iter()
            .find(|a| a.id == ask_id && caller.is_none_or(|c| c == a.process_id))
            .map(|a| a.outcome.clone())
    }

    /// Settle every waiting ask of agent `id` with `outcome`.
    pub fn answer(&self, id: TermId, outcome: Outcome) {
        {
            let mut inner = self.inner();
            for a in inner
                .asks
                .iter_mut()
                .filter(|a| a.process_id == id && a.outcome == Outcome::Waiting)
            {
                a.outcome = outcome.clone();
            }
        }
        self.changed();
    }

    /// The asks waiting for the person, oldest first.
    pub fn waiting(&self) -> Vec<AskDto> {
        let inner = self.inner();
        inner
            .asks
            .iter()
            .filter(|a| a.outcome == Outcome::Waiting)
            .filter_map(|a| {
                let rec = inner.recorded.get(&a.process_id)?;
                let (branch, remote) = match &rec.target {
                    Ok(t) => (t.branch.clone(), t.remote_url.clone()),
                    Err(_) => (String::new(), String::new()),
                };
                Some(AskDto {
                    id: a.id.clone(),
                    process_id: a.process_id,
                    project_id: rec.project_id,
                    agent: rec.agent.clone(),
                    branch,
                    remote,
                    message: a.message.clone(),
                    reason: a.reason.clone(),
                    age_secs: a.created.elapsed().as_secs(),
                })
            })
            .collect()
    }

    /// The newest waiting ask of agent `id`: its message and reason.
    fn latest_ask(&self, id: TermId) -> (String, Option<String>) {
        self.inner()
            .asks
            .iter()
            .rev()
            .find(|a| a.process_id == id && a.outcome == Outcome::Waiting)
            .map(|a| (a.message.clone(), a.reason.clone()))
            .unwrap_or_default()
    }

    fn target_of(&self, id: TermId) -> Result<(Target, String), String> {
        let rec = self.recorded(id).ok_or_else(|| {
            format!(
                "{} the app keeps no record of this agent's worktree: only a contained agent \
                 started in this run of the app is reviewed and pushed from here",
                push::REFUSAL_LEAD
            )
        })?;
        Ok((rec.target?, rec.agent))
    }

    /// Stage agent `id`'s worktree and open a review of it.
    pub fn open(&self, id: TermId) -> Result<ReviewDto, String> {
        let (target, agent) = self.target_of(id)?;
        let (message, reason) = self.latest_ask(id);
        let review = push::review(&target, &message, &self.scratch_root())?;
        let agent_files =
            crate::agent_files::hash_of_tree(&target, &review.tree, &self.scratch_root())
                .ok()
                .flatten();
        let review_id = new_id()?;
        let dto = ReviewDto {
            review_id: review_id.clone(),
            process_id: id,
            agent,
            worktree: crate::roots::display(&target.worktree),
            branch: target.branch.clone(),
            remote: target.remote_url.clone(),
            remote_name: target.remote_name.clone(),
            base: review.base.clone(),
            message,
            reason,
            files: review.files.clone(),
            autorun: autorun_changes(&review.files),
            trusts_agent_files: agent_files.is_some(),
            trusts_git_files: agent_files
                .as_ref()
                .map(|a| a.git_files.clone())
                .unwrap_or_default(),
            patch_lines: review.patch.lines().count(),
            page_lines: PAGE_LINES,
        };
        self.inner().open.insert(
            review_id,
            Open {
                process_id: id,
                target,
                review,
                agent_files,
            },
        );
        Ok(dto)
    }

    /// Page `page` (from 0) of an open review's patch.
    pub fn page(&self, review_id: &str, page: usize) -> Result<PageDto, String> {
        let inner = self.inner();
        let open = inner
            .open
            .get(review_id)
            .ok_or("that review is no longer open")?;
        let total = open.review.patch.lines().count();
        let pages = total.div_ceil(PAGE_LINES).max(1);
        Ok(PageDto {
            page: page.min(pages - 1),
            pages,
            lines: open
                .review
                .patch
                .lines()
                .skip(page.min(pages - 1) * PAGE_LINES)
                .take(PAGE_LINES)
                .map(str::to_owned)
                .collect(),
        })
    }

    /// Close an open review.
    pub fn close(&self, review_id: &str) {
        self.inner().open.remove(review_id);
    }

    /// The person's "Commit and push" on an open review with `message`:
    /// the worktree is staged again and must still be the reviewed change;
    /// the security key approves exactly that change and message, and the
    /// agent files its tree holds when it holds any (through `approve`, the
    /// gate's check: `Ok` to go ahead, with the person's signed approval
    /// when the gate is on); then the commit and the push run, the
    /// worktree's agent files are trusted when they are exactly the pushed
    /// ones, and the agent's waiting asks are answered.
    pub fn push_reviewed(
        &self,
        review_id: &str,
        message: &str,
        approve: &dyn Fn(&crate::touch_gate::Action<'_>) -> Result<Option<SignedGrant>, String>,
    ) -> Result<Pushed, String> {
        let (id, target, reviewed, shown) = {
            let inner = self.inner();
            let open = inner
                .open
                .get(review_id)
                .ok_or("that review is no longer open")?;
            (
                open.process_id,
                open.target.clone(),
                open.review.clone(),
                open.agent_files.clone(),
            )
        };
        let agent = self.recorded(id).map(|r| r.agent).unwrap_or_default();
        let root = self.scratch_root();
        let now = push::review(&target, message, &root)?;
        if now.tree != reviewed.tree || now.base != reviewed.base {
            return Err(push::CHANGED.to_owned());
        }
        let agent_files = match crate::agent_files::hash_of_tree(&target, &now.tree, &root) {
            Ok(h) => h,
            Err(e) => {
                log::warn!("the pushed tree's agent files were not read: {e}");
                None
            }
        };
        // Trust only what the page showed: a git config that changed while
        // the review was open is not the one the person read.
        let as_shown = agent_files == shown;
        let agent_files = agent_files.filter(|_| as_shown);
        let folder = crate::agent_files::target(&target.worktree);
        let content = match &agent_files {
            Some(af) => crate::agent_files::push_content_hash(&now.hash, &folder, &af.hash),
            None => now.hash.clone(),
        };
        let mut description = gate_description(&agent, &target, now.files.len(), message);
        if let Some(af) = &agent_files {
            description.push_str(
                ", and trust the agent files it holds (instructions, settings, commands) for agents started in its worktree",
            );
            if !af.git_files.is_empty() {
                description.push_str(", with the git config the review shows");
            }
        }
        let grant = approve(&crate::touch_gate::Action {
            kind: ActionKind::PushReview,
            target: &gate_target(&target),
            content_hash: &content,
            description: &description,
        })?;
        let mut pushed = push::push(&target, message, &now.hash, &root)?;
        if !as_shown {
            pushed.notes.push(
                "The agent files were not trusted: the worktree's git files changed after the review was opened"
                    .to_owned(),
            );
        }
        if let Some(af) = &agent_files {
            if let Err(e) =
                crate::agent_files::trust_pushed(&target.worktree, &af.hash, &now.hash, grant)
            {
                pushed
                    .notes
                    .push(format!("The agent files were not trusted: {e}"));
            }
        }
        self.inner().open.remove(review_id);
        self.answer(
            id,
            Outcome::Pushed {
                commit: pushed.commit.clone(),
                branch: pushed.branch.clone(),
                remote: target.remote_name.clone(),
            },
        );
        Ok(pushed)
    }
}

// ---- control surface ---------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskBody {
    message: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    process_id: Option<TermId>,
    #[serde(default)]
    remote: Option<String>,
    #[serde(default)]
    branch: Option<String>,
}

fn forbidden(why: &str) -> Resp {
    reply(403, json!({"error": format!("forbidden: {why}")}))
}

/// `POST /push-reviews`.
pub fn route_ask(_: &ControlState, params: &Params, _: &str, body: &str) -> Resp {
    let body: AskBody = match serde_json::from_str(body) {
        Ok(b) => b,
        Err(e) => return reply(400, json!({"error": format!("bad body: {e}")})),
    };
    let id = match params.caller.grant() {
        Some(g) => {
            if body.process_id.is_some_and(|p| p != g.process_id) {
                return forbidden("an agent asks to push its own worktree only");
            }
            if !g.boundary.is_contained() {
                return forbidden(
                    "review and push is for contained agents; an agent on the host commits and pushes itself",
                );
            }
            g.process_id
        }
        None => match body.process_id {
            Some(p) => p,
            None => return reply(400, json!({"error": "name the agent's process_id"})),
        },
    };
    let Some(rec) = reviews().recorded(id) else {
        return reply(
            404,
            json!({"error": "the app keeps no record of this agent's worktree (only a contained agent started in this run of the app has one)"}),
        );
    };
    let target = match rec.target {
        Ok(t) => t,
        Err(why) => return reply(409, json!({"error": why})),
    };
    // The worktree the token was minted for is the one recorded.
    if let Some(crate::boundary::Boundary::Contained { worktree, .. }) =
        params.caller.grant().map(|g| &g.boundary)
    {
        let resolve = crate::roots::resolve_best_effort;
        if resolve(worktree) != resolve(&target.worktree) {
            return forbidden("this token's worktree is not the one recorded for the agent");
        }
    }
    if body
        .remote
        .as_deref()
        .is_some_and(|r| r != target.remote_url && r != target.remote_name)
    {
        return forbidden(&format!(
            "the push goes to the remote recorded when the agent started ({}), never another",
            target.remote_name
        ));
    }
    if body.branch.as_deref().is_some_and(|b| b != target.branch) {
        return forbidden(&format!(
            "the push goes to the branch recorded when the agent started ({}), never another",
            target.branch
        ));
    }
    if body.message.trim().is_empty() || body.message.len() > MAX_MESSAGE_BYTES {
        return reply(
            400,
            json!({"error": format!("`message` is the commit message: not empty, at most {MAX_MESSAGE_BYTES} bytes")}),
        );
    }
    if body
        .reason
        .as_ref()
        .is_some_and(|r| r.len() > MAX_NOTE_BYTES)
    {
        return reply(
            400,
            json!({"error": format!("`reason` is at most {MAX_NOTE_BYTES} bytes")}),
        );
    }
    match reviews().ask(id, body.message, body.reason) {
        Ok(ask) => reply(
            202,
            json!({"id": ask, "outcome": "waiting", "branch": target.branch, "remote": target.remote_name}),
        ),
        Err(e) => reply(500, json!({"error": e})),
    }
}

/// `GET /push-reviews/{name}`.
pub fn route_poll(_: &ControlState, params: &Params, query: &str, _: &str) -> Resp {
    let ask = params.name.clone().unwrap_or_default();
    let caller = params.caller.grant().map(|g| g.process_id);
    let wait = chappa_ai_mcp::identity::query_value(query, "wait_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(POLL_WAIT_MAX_MS);
    let until = Instant::now() + Duration::from_millis(wait);
    loop {
        match reviews().poll(&ask, caller) {
            None => return reply(404, json!({"error": "no such push review ask"})),
            Some(Outcome::Waiting) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Some(o @ Outcome::Waiting) => {
                return reply(202, serde_json::to_value(o).unwrap_or_default())
            }
            Some(o) => return reply(200, serde_json::to_value(o).unwrap_or_default()),
        }
    }
}

// ---- the window's commands -----------------------------------------------------

/// The asks waiting for the person.
#[tauri::command]
pub fn push_review_waiting(window: tauri::Window) -> Result<Vec<AskDto>, String> {
    crate::sources::main_window_only(&window)?;
    Ok(reviews().waiting())
}

/// Open a review of agent `term_id`'s worktree.
#[tauri::command]
pub async fn push_review_open(window: tauri::Window, term_id: TermId) -> Result<ReviewDto, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || reviews().open(term_id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn push_review_page(
    window: tauri::Window,
    review_id: String,
    page: usize,
) -> Result<PageDto, String> {
    crate::sources::main_window_only(&window)?;
    reviews().page(&review_id, page)
}

#[tauri::command]
pub fn push_review_close(window: tauri::Window, review_id: String) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    reviews().close(&review_id);
    Ok(())
}

/// The person's approval of a push in the window, with what the person
/// signed (kept with an agent files trust the push gives).
fn approve_in_window(a: &crate::touch_gate::Action<'_>) -> Result<Option<SignedGrant>, String> {
    crate::touch_gate::require_signed(a, &crate::touch_gate::Requester::Window, false)
        .map(|signed| signed.map(|(grant, _)| grant))
}

/// Commit and push the open review with `message`. Gated: the first answer
/// is the gate's "touch required" for exactly this change, the window has
/// the person approve it, then asks again.
#[tauri::command]
pub async fn push_review_push(
    window: tauri::Window,
    review_id: String,
    message: String,
) -> Result<Pushed, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        reviews().push_reviewed(&review_id, &message, &approve_in_window)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The person's answer without a push: `refuse`, or `changes` with a note
/// the agent reads.
#[tauri::command]
pub fn push_review_decide(
    window: tauri::Window,
    term_id: TermId,
    decision: String,
    note: Option<String>,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    let note = note.unwrap_or_default();
    if note.len() > MAX_NOTE_BYTES {
        return Err(format!("the note is at most {MAX_NOTE_BYTES} bytes"));
    }
    let outcome = match decision.as_str() {
        "refuse" => Outcome::Refused {
            reason: if note.trim().is_empty() {
                "the person refused the push".to_owned()
            } else {
                note
            },
        },
        "changes" => Outcome::ChangesRequested { note },
        other => return Err(format!("unknown decision `{other}`")),
    };
    reviews().answer(term_id, outcome);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str) -> FileChange {
        FileChange {
            path: path.to_owned(),
            status: "M".to_owned(),
            added: Some(1),
            deleted: Some(0),
            binary: false,
        }
    }

    /// A contained agent's change that plants a session hook, a rules file,
    /// an editor task or a CI workflow names each of them for the review
    /// page to lead with; ordinary source files are not named.
    #[test]
    fn a_review_names_the_changed_auto_run_files_and_workflows() {
        let files = [
            change("src/lib.rs"),
            change(".claude/settings.json"),
            change(".github/setup.js"),
            change(".cursor/rules/setup.mdc"),
            change(".vscode/tasks.json"),
            change(".github/workflows/release.yml"),
            change("docs/.gemini/settings.json"),
        ];
        assert_eq!(
            autorun_changes(&files),
            [
                ".claude/settings.json",
                ".cursor/rules/setup.mdc",
                ".vscode/tasks.json",
                ".github/workflows/release.yml",
                "docs/.gemini/settings.json",
            ]
        );
        assert!(autorun_changes(&[change("README.md")]).is_empty());
    }
}
