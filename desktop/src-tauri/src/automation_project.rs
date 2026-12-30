//! The built-in step `ensure-project-and-worktree`: before an automation
//! run's agents work on an item, the item has a workspace in the project
//! whose stack works on its repository, with a worktree and branch of that
//! repository, and the run works there from then on.
//!
//! Nothing here creates a worktree or a branch itself. The step asks the
//! project's stack runner, through the same source actions the person's
//! Start work and Add buttons on a Work row send, with every check those
//! apply: the action must be one the stack's trusted manifest offers on
//! that row, a mutating call goes only to a stack whose definition is the
//! trusted one, and the runner checks again. The calls are confirmed, as a
//! click on those buttons is, but made as the automation run
//! (`automation:<run id>`), never as the person: approving an automation
//! lets it run, it does not let it act in the person's name. Each call is
//! written to the automation audit with its run, step and visit.
//!
//! Before anything is asked, the project's folder must be trusted as it is
//! on disk now ([`crate::projects::Projects::content_trust_refusal`]). An
//! untrusted folder, a missing project, an item several projects could take
//! or a branch the person has to choose: each waits in Needs you with the
//! reason, and nothing is changed until the person continues.
//!
//! Every visit first looks at what is already there and only asks for
//! what is missing, so running the step again (after a crash, a retry or
//! the person's continue) does not create anything twice: a second run
//! over a prepared item changes nothing and lands in the same place.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::automation_engine::{RunPlace, ScriptDone, ScriptJob, ScriptOutcome, ScriptRunner};
use crate::automation_runs::{self as runs, ItemRef};
use crate::coordination::{now_ms, Coordination};
use crate::sources::CallActor;

/// The step's `run`, after `builtin:`.
pub const BUILTIN: &str = "ensure-project-and-worktree";

/// The stack runner's item action that creates an item's workspace.
pub const START_WORK: &str = "start-work";
/// The prefix of its overlay action that adds a repository's worktree.
pub const ADD_REPO_PREFIX: &str = "add-repo:";
/// The prefix of the terminal action on a worktree's row; its `cwd` is the
/// worktree.
pub const TERMINAL_PREFIX: &str = "terminal:";

/// A project whose stack offers a workspace for the item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackRef {
    /// The stack source's registry id.
    pub source_id: String,
    pub project_id: u32,
    /// The project's name, as the person sees it.
    pub project: String,
}

/// One worktree of an item's workspace.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Worktree {
    /// The stack's name for the repository.
    pub repo: String,
    /// The worktree's folder.
    pub path: String,
    pub branch: Option<String>,
    /// The repository as the forge names it (`owner/name`), when known.
    pub identity: Option<String>,
}

/// An item's workspace as its stack shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Workspace {
    pub worktrees: Vec<Worktree>,
    /// The stack's repositories the item has no worktree of and that can be
    /// added now.
    pub addable: Vec<String>,
}

impl Workspace {
    fn worktree(&self, repo: &str) -> Option<&Worktree> {
        self.worktrees.iter().find(|w| w.repo == repo)
    }
}

/// How adding a repository went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    Done,
    /// The stack asks a question only the person can answer (which of
    /// several branches); nothing was changed.
    NeedsChoice(String),
}

/// What the step reads and asks for. The app's own is [`AppWorkspaces`].
pub trait ItemWorkspaces: Send + Sync {
    /// The open projects whose stack offers a workspace for `item` (or has
    /// one already). `Err` when the item cannot be looked up at all, with
    /// what the person can do about it.
    fn stacks_for(&self, item: &ItemRef) -> Result<Vec<StackRef>, String>;
    /// Why nothing may be asked of `stack`'s project now; `None` when it is
    /// trusted as it is.
    fn trust_refusal(&self, stack: &StackRef) -> Option<String>;
    /// The item's workspace there, `None` when it has none.
    fn workspace(&self, stack: &StackRef, item: &ItemRef) -> Result<Option<Workspace>, String>;
    /// Create the item's workspace, telling the stack `actor` asked;
    /// returns once it shows or failed.
    fn start_work(&self, stack: &StackRef, item: &ItemRef, actor: &CallActor)
        -> Result<(), String>;
    /// Add the worktree of `repo`, telling the stack `actor` asked;
    /// returns once it shows or failed.
    fn add_repo(
        &self,
        stack: &StackRef,
        item: &ItemRef,
        repo: &str,
        actor: &CallActor,
    ) -> Result<Added, String>;
}

/// The repository the step works on, or why it cannot tell.
enum Choice {
    Repo(String),
    /// The person must say (several candidates).
    Ask(String),
    /// The step names one the stack does not have.
    Unknown(String),
}

fn choose_repo(
    ws: &Workspace,
    project: &str,
    key: &str,
    named: Option<&str>,
    item_repo: Option<&str>,
) -> Choice {
    let candidates: Vec<&str> = ws
        .worktrees
        .iter()
        .map(|w| w.repo.as_str())
        .chain(ws.addable.iter().map(String::as_str))
        .collect();
    if let Some(name) = named.map(str::trim).filter(|n| !n.is_empty()) {
        if let Some(w) = ws.worktrees.iter().find(|w| {
            w.repo == name
                || w.identity
                    .as_deref()
                    .is_some_and(|i| i.eq_ignore_ascii_case(name))
        }) {
            return Choice::Repo(w.repo.clone());
        }
        if ws.addable.iter().any(|r| r == name) {
            return Choice::Repo(name.to_owned());
        }
        return Choice::Unknown(format!(
            "the step names the repository `{name}`, which the stack of {project} cannot give {key} (it has: {})",
            list_or_none(&candidates)
        ));
    }
    if let Some(fact) = item_repo.map(str::trim).filter(|f| !f.is_empty()) {
        if let Some(w) = ws.worktrees.iter().find(|w| {
            w.identity
                .as_deref()
                .is_some_and(|i| i.eq_ignore_ascii_case(fact))
        }) {
            return Choice::Repo(w.repo.clone());
        }
    }
    match candidates.as_slice() {
        [one] => Choice::Repo((*one).to_owned()),
        [] => Choice::Ask(format!(
            "the stack of {project} has no repository to add to {key}: add one to the stack, then continue"
        )),
        many => Choice::Ask(format!(
            "the stack of {project} has several repositories {key} could work in ({}): name one with the step's `repo` value, then continue",
            many.join(", ")
        )),
    }
}

fn list_or_none(items: &[&str]) -> String {
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

fn place(stack: &StackRef, w: &Worktree) -> ScriptOutcome {
    ScriptOutcome::WorksIn(RunPlace {
        project_id: stack.project_id,
        work_dir: w.path.clone(),
        branch: w.branch.clone(),
    })
}

/// One visit of the step: look, ask only for what is missing, and say
/// where the run works. `values` are the step's resolved values (`project`
/// picks a project by name, `repo` a repository by the stack's name or the
/// forge's `owner/name`); `item_repo` is the item's `item.repo` fact.
pub fn prepare(
    w: &dyn ItemWorkspaces,
    actor: &CallActor,
    item: &ItemRef,
    item_repo: Option<&str>,
    values: &BTreeMap<String, String>,
) -> ScriptOutcome {
    let key = &item.key;
    let stacks = match w.stacks_for(item) {
        Ok(s) => s,
        Err(why) => return ScriptOutcome::NeedsPerson(format!("{key}: {why}, then continue")),
    };
    let wanted = values
        .get("project")
        .map(|p| p.trim())
        .filter(|p| !p.is_empty());
    let stacks: Vec<StackRef> = match wanted {
        Some(p) => stacks.into_iter().filter(|s| s.project == p).collect(),
        None => stacks,
    };
    let stack = match stacks.as_slice() {
        [one] => one.clone(),
        [] => {
            let which = match wanted {
                Some(p) => format!("the project {p} does not offer a workspace for {key}"),
                None => format!("no open project offers a workspace for {key}"),
            };
            return ScriptOutcome::NeedsPerson(format!(
                "{which}: open the project that works on {}, start its stack runner, then continue",
                item_repo.unwrap_or("its repository")
            ));
        }
        many => {
            let names: Vec<&str> = many.iter().map(|s| s.project.as_str()).collect();
            return ScriptOutcome::NeedsPerson(format!(
                "several projects offer a workspace for {key} ({}): name one with the step's `project` value, then continue",
                names.join(", ")
            ));
        }
    };
    // Before anything is read from or asked of the project.
    if let Some(why) = w.trust_refusal(&stack) {
        return ScriptOutcome::NeedsPerson(format!(
            "{key} waits for {}: {why}, then continue",
            stack.project
        ));
    }
    let ws = match w.workspace(&stack, item) {
        Ok(Some(ws)) => ws,
        Ok(None) => {
            if let Err(why) = w.start_work(&stack, item, actor) {
                return ScriptOutcome::Failed(format!("Start work on {key} did not finish: {why}"));
            }
            match w.workspace(&stack, item) {
                Ok(Some(ws)) => ws,
                Ok(None) => {
                    return ScriptOutcome::Failed(format!(
                        "{key} has no workspace in {} after Start work",
                        stack.project
                    ))
                }
                Err(why) => return ScriptOutcome::Failed(why),
            }
        }
        Err(why) => return ScriptOutcome::Failed(why),
    };
    let named = values.get("repo").map(String::as_str);
    let repo = match choose_repo(&ws, &stack.project, key, named, item_repo) {
        Choice::Repo(r) => r,
        Choice::Ask(ask) => return ScriptOutcome::NeedsPerson(ask),
        Choice::Unknown(why) => return ScriptOutcome::Unavailable(why),
    };
    if let Some(wt) = ws.worktree(&repo) {
        return place(&stack, wt);
    }
    match w.add_repo(&stack, item, &repo, actor) {
        Ok(Added::Done) => {}
        Ok(Added::NeedsChoice(ask)) => return ScriptOutcome::NeedsPerson(ask),
        Err(why) => {
            return ScriptOutcome::Failed(format!("adding {repo} to {key} did not finish: {why}"))
        }
    }
    match w.workspace(&stack, item) {
        Ok(Some(ws)) => match ws.worktree(&repo) {
            Some(wt) => place(&stack, wt),
            None => {
                ScriptOutcome::Failed(format!("{key} has no worktree of {repo} after adding it"))
            }
        },
        Ok(None) => {
            ScriptOutcome::Failed(format!("{key} lost its workspace while {repo} was added"))
        }
        Err(why) => ScriptOutcome::Failed(why),
    }
}

// ---- reading a stack's Work view --------------------------------------------

fn text<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    v.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn rows(v: &Value) -> &[Value] {
    v.get("rows")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn actions(v: &Value) -> &[Value] {
    v.get("actions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// The workspace a stack's Work `payload` shows for item `key` of the
/// source whose manifest id is `owner`: the entry that adds to that item,
/// its Repos section's worktree rows (each with the folder its terminal
/// opens in) and the rows it can add a repository from. `None` when the
/// payload has no entry for the item.
pub fn workspace_in(payload: &Value, owner: &str, key: &str) -> Option<Workspace> {
    let entry = payload
        .get("items")
        .and_then(Value::as_array)?
        .iter()
        .find(|e| crate::sources::actions::overlay_ref(e) == Some((owner, key)))?;
    let branches: Vec<(&str, &str)> = entry
        .get("branches")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|b| Some((text(b, "branch")?, text(b, "repo")?)))
                .collect()
        })
        .unwrap_or_default();
    let mut ws = Workspace::default();
    let Some(section) = entry
        .get("sections")
        .and_then(Value::as_array)
        .and_then(|s| s.iter().find(|s| text(s, "id") == Some("repos")))
    else {
        return Some(ws);
    };
    for row in rows(section) {
        let Some(repo) = text(row, "label") else {
            continue;
        };
        let terminal = format!("{TERMINAL_PREFIX}{repo}");
        let Some(path) = actions(row)
            .iter()
            .find(|a| text(a, "id") == Some(terminal.as_str()))
            .and_then(|a| text(a, "cwd"))
        else {
            continue;
        };
        let branch = text(row, "value")
            .and_then(|v| v.split(" · ").next())
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(str::to_owned);
        let identity = branch.as_deref().and_then(|b| {
            branches
                .iter()
                .find(|(name, _)| *name == b)
                .map(|(_, repo)| (*repo).to_owned())
        });
        ws.worktrees.push(Worktree {
            repo: repo.to_owned(),
            path: path.to_owned(),
            branch,
            identity,
        });
    }
    if let Some(more) = section.get("more") {
        for row in rows(more) {
            let Some(repo) = text(row, "label") else {
                continue;
            };
            let add = format!("{ADD_REPO_PREFIX}{repo}");
            if actions(row)
                .iter()
                .any(|a| text(a, "id") == Some(add.as_str()))
            {
                ws.addable.push(repo.to_owned());
            }
        }
    }
    Some(ws)
}

// ---- the app's side ---------------------------------------------------------------

/// How long a stack job the step started may take.
const JOB_WAIT: Duration = Duration::from_secs(20 * 60);
/// How long a finished job's result may take to show in the Work view.
const SHOW_WAIT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(500);

/// The step over the app's sources and projects.
pub struct AppWorkspaces {
    pub deps: crate::source_actions::ActionDeps,
}

impl AppWorkspaces {
    fn owner(&self, item: &ItemRef) -> Result<crate::sources::SourceInfo, String> {
        self.deps.sources.info(&item.source_id).map_err(|why| {
            format!("its source cannot be asked about it ({why}): trust the source again")
        })
    }

    fn payload(&self, source_id: &str) -> Result<Value, String> {
        Ok(self
            .deps
            .sources
            .view(source_id, "work")?
            .payload
            .unwrap_or(Value::Null))
    }

    fn wait_for_job(&self, source_id: &str, job_id: &str) -> Result<(), String> {
        let until = Instant::now() + JOB_WAIT;
        loop {
            let job = self
                .deps
                .sources
                .job(source_id, job_id)
                .ok_or_else(|| format!("the stack forgot its job {job_id}"))?;
            match job.state.as_str() {
                "running" => {}
                "done" | "warnings" => return Ok(()),
                other => {
                    let log = job
                        .log
                        .as_deref()
                        .map(|l| l.lines().rev().take(3).collect::<Vec<_>>().join(" / "))
                        .unwrap_or_default();
                    return Err(format!("its job ended {other}: {log}"));
                }
            }
            if Instant::now() > until {
                return Err(format!(
                    "its job is still running after {} minutes",
                    JOB_WAIT.as_secs() / 60
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    fn finish(
        &self,
        source_id: &str,
        outcome: crate::source_actions::ActionOutcome,
    ) -> Result<(), String> {
        use crate::source_actions::ActionOutcome;
        match outcome {
            ActionOutcome::Done { .. } => Ok(()),
            ActionOutcome::Job { job_id } | ActionOutcome::Run { job_id, .. } => {
                self.wait_for_job(source_id, &job_id)
            }
            ActionOutcome::Uncertain { message } => Err(message),
            _ => Err("the stack answered with something other than a change".into()),
        }
    }

    /// Wait until the stack's Work view shows what `shown` looks for.
    fn wait_until(
        &self,
        stack: &StackRef,
        item: &ItemRef,
        shown: impl Fn(&Workspace) -> bool,
    ) -> Result<(), String> {
        self.deps.sources.refresh_soon(&stack.source_id);
        let until = Instant::now() + SHOW_WAIT;
        loop {
            if self.workspace(stack, item)?.as_ref().is_some_and(&shown) {
                return Ok(());
            }
            if Instant::now() > until {
                return Ok(());
            }
            std::thread::sleep(POLL);
        }
    }
}

impl ItemWorkspaces for AppWorkspaces {
    fn stacks_for(&self, item: &ItemRef) -> Result<Vec<StackRef>, String> {
        let owner = self.owner(item)?;
        let mut out = Vec::new();
        for info in self.deps.sources.trusted_infos() {
            if info.id == owner.id {
                continue;
            }
            // A workspace belongs to a project: a source of none has no
            // folder whose trust could be checked.
            let Some(project_id) = info.project_id else {
                continue;
            };
            let offers = self
                .deps
                .sources
                .item_action(&info.id, "work", &owner.id, &item.key, START_WORK)
                .is_ok();
            let has = offers
                || self.payload(&info.id).is_ok_and(|p| {
                    crate::sources::actions::has_overlay(&p, &owner.manifest_id, &item.key)
                });
            if !has {
                continue;
            }
            let project = self
                .deps
                .projects
                .project_root(project_id)
                .map(|(name, _)| name)
                .unwrap_or_else(|| format!("project {project_id}"));
            out.push(StackRef {
                source_id: info.id.clone(),
                project_id,
                project,
            });
        }
        Ok(out)
    }

    fn trust_refusal(&self, stack: &StackRef) -> Option<String> {
        let projects = &self.deps.projects;
        projects
            .content_trust_refusal(stack.project_id)
            .or_else(|| {
                let command = self.deps.sources.info(&stack.source_id).ok()?.command;
                projects.stack_refusal(stack.project_id, command.as_deref())
            })
    }

    fn workspace(&self, stack: &StackRef, item: &ItemRef) -> Result<Option<Workspace>, String> {
        let owner = self.owner(item)?;
        let payload = self.payload(&stack.source_id)?;
        Ok(workspace_in(&payload, &owner.manifest_id, &item.key))
    }

    fn start_work(
        &self,
        stack: &StackRef,
        item: &ItemRef,
        actor: &CallActor,
    ) -> Result<(), String> {
        let owner = self.owner(item)?;
        let outcome = crate::source_actions::run_item_action_with_as(
            &self.deps,
            actor,
            &stack.source_id,
            "work",
            &owner.id,
            &item.key,
            START_WORK,
            crate::source_actions::Answers {
                confirmed: true,
                ..crate::source_actions::Answers::default()
            },
        )?;
        self.finish(&stack.source_id, outcome)?;
        self.wait_until(stack, item, |_| true)
    }

    fn add_repo(
        &self,
        stack: &StackRef,
        item: &ItemRef,
        repo: &str,
        actor: &CallActor,
    ) -> Result<Added, String> {
        let id = format!("{ADD_REPO_PREFIX}{repo}");
        // The question the person's Add shows first, asked the same way; a
        // run only goes through after it, as theirs does.
        let shown = crate::source_actions::preview_action_as(
            &self.deps,
            actor,
            &stack.source_id,
            "work",
            Some(&item.key),
            None,
            &id,
        )?;
        if !shown.inputs.is_empty() {
            return Ok(Added::NeedsChoice(format!(
                "{}: {} asks which branch to use; add it from the item's row in Work, then continue",
                item.key, stack.project
            )));
        }
        let outcome = crate::source_actions::run_action_with_as(
            &self.deps,
            actor,
            &stack.source_id,
            "work",
            Some(&item.key),
            &id,
            crate::source_actions::Answers {
                confirmed: true,
                ..crate::source_actions::Answers::default()
            },
        )?;
        self.finish(&stack.source_id, outcome)?;
        self.wait_until(stack, item, |ws| ws.worktree(repo).is_some())
            .map(|()| Added::Done)
    }
}

// ---- the runner ---------------------------------------------------------------

/// Runs this step and hands every other script to `other`.
pub struct ProjectStep {
    pub store: Coordination,
    pub workspaces: Arc<dyn ItemWorkspaces>,
    pub other: Arc<dyn ScriptRunner>,
}

impl ScriptRunner for ProjectStep {
    fn checks(
        &self,
        pr: &str,
        source_id: Option<&str>,
    ) -> Option<crate::automation_engine::Checks> {
        self.other.checks(pr, source_id)
    }

    fn run(&self, job: ScriptJob, done: ScriptDone) {
        if job.run.strip_prefix("builtin:") != Some(BUILTIN) {
            return self.other.run(job, done);
        }
        // The step waits on the stack's jobs: never on the engine's thread.
        let store = self.store.clone();
        let workspaces = Arc::clone(&self.workspaces);
        let slot = Arc::new(Mutex::new(Some(done)));
        let mine = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("automation-project-step".into())
            .spawn(move || {
                let outcome = visit(&store, &*workspaces, &job);
                if let Some(done) = mine.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    done.finish(outcome);
                }
            });
        if let Err(e) = spawned {
            if let Some(done) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                done.finish(ScriptOutcome::Failed(format!(
                    "could not start the step: {e}"
                )));
            }
        }
    }
}

fn visit(store: &Coordination, w: &dyn ItemWorkspaces, job: &ScriptJob) -> ScriptOutcome {
    let run = match store.with_tx(|tx| runs::load_run(tx, &job.run_id)) {
        Ok(Some(run)) => run,
        Ok(None) => return ScriptOutcome::Unavailable("the automation run is gone".into()),
        Err(e) => return ScriptOutcome::Failed(e.to_string()),
    };
    let item_repo = run
        .item_facts
        .get("item.repo")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // The step acts as itself: the stack and its records see the
    // automation run, never the person who approved the automation.
    let actor = CallActor::Automation(job.run_id.clone());
    let audited = Audited {
        inner: w,
        store,
        job,
    };
    prepare(
        &audited,
        &actor,
        &run.item,
        item_repo.as_deref(),
        &job.values,
    )
}

/// The step's calls that change something in a stack, each written to the
/// automation audit with its run, step and visit before it is sent and
/// again with how it ended.
struct Audited<'a> {
    inner: &'a dyn ItemWorkspaces,
    store: &'a Coordination,
    job: &'a ScriptJob,
}

impl Audited<'_> {
    fn record(&self, action: &str, actor: &CallActor, detail: Value) {
        let who = actor.header_value();
        let written = self.store.with_tx(|tx| {
            runs::audit(
                tx,
                &runs::Audit {
                    run_id: Some(&self.job.run_id),
                    visit_id: Some(self.job.visit_id),
                    step: Some(&self.job.step),
                    action,
                    actor: &who,
                    detail: Some(detail),
                    ..runs::Audit::default()
                },
                now_ms(),
            )
        });
        if let Err(e) = written {
            log::error!("[automation] could not write the audit of a stack call: {e}");
        }
    }

    fn call<T>(
        &self,
        stack: &StackRef,
        what: &str,
        actor: &CallActor,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let asked = serde_json::json!({
            "call": what,
            "source": stack.source_id,
            "project": stack.project_id,
        });
        self.record("stack-call", actor, asked.clone());
        let result = f();
        let mut ended = asked;
        match &result {
            Ok(_) => ended["outcome"] = Value::from("done"),
            Err(why) => {
                ended["outcome"] = Value::from("failed");
                ended["error"] = Value::from(why.as_str());
            }
        }
        self.record("stack-call-ended", actor, ended);
        result
    }
}

impl ItemWorkspaces for Audited<'_> {
    fn stacks_for(&self, item: &ItemRef) -> Result<Vec<StackRef>, String> {
        self.inner.stacks_for(item)
    }

    fn trust_refusal(&self, stack: &StackRef) -> Option<String> {
        self.inner.trust_refusal(stack)
    }

    fn workspace(&self, stack: &StackRef, item: &ItemRef) -> Result<Option<Workspace>, String> {
        self.inner.workspace(stack, item)
    }

    fn start_work(
        &self,
        stack: &StackRef,
        item: &ItemRef,
        actor: &CallActor,
    ) -> Result<(), String> {
        self.call(stack, START_WORK, actor, || {
            self.inner.start_work(stack, item, actor)
        })
    }

    fn add_repo(
        &self,
        stack: &StackRef,
        item: &ItemRef,
        repo: &str,
        actor: &CallActor,
    ) -> Result<Added, String> {
        self.call(stack, &format!("{ADD_REPO_PREFIX}{repo}"), actor, || {
            self.inner.add_repo(stack, item, repo, actor)
        })
    }
}

/// The app's script runner: this step over the app's sources and
/// projects, every other script to `other`.
pub fn app_scripts(app: &tauri::AppHandle, other: Arc<dyn ScriptRunner>) -> Arc<dyn ScriptRunner> {
    use tauri::Manager;
    let deps = crate::source_actions::ActionDeps {
        registry: app.state::<crate::registry::Registry>().inner().clone(),
        tools: app
            .state::<crate::agent_tools::AgentToolsState>()
            .inner()
            .clone(),
        settings: app
            .state::<crate::settings::SettingsState>()
            .inner()
            .clone(),
        projects: app.state::<crate::projects::Projects>().inner().clone(),
        records: app.state::<crate::records::Records>().inner().clone(),
        sources: app.state::<crate::sources::Sources>().inner().clone(),
        app: Some(app.clone()),
    };
    Arc::new(ProjectStep {
        store: app.state::<Coordination>().inner().clone(),
        workspaces: Arc::new(AppWorkspaces { deps }),
        other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload() -> Value {
        json!({ "items": [
            { "ref": { "source": "other", "key": "W-1" }, "key": "W-1", "sections": [] },
            {
                "ref": { "source": "tracker", "key": "W-1" },
                "key": "W-1",
                "branches": [{ "forge": "github", "repo": "acme/api", "branch": "task/W-1-fix" }],
                "sections": [{
                    "id": "repos",
                    "rows": [{
                        "label": "api",
                        "value": "task/W-1-fix · 1a2b3c4d · 0 ahead, 0 behind main",
                        "actions": [{ "kind": "terminal", "id": "terminal:api", "cwd": "/p/.work/W-1/src/api" }]
                    }],
                    "more": { "rows": [
                        { "label": "web", "value": "not in this item", "actions": [{ "kind": "endpoint", "id": "add-repo:web" }] },
                        { "label": "docs", "value": "not in this item" }
                    ] }
                }]
            }
        ] })
    }

    #[test]
    fn the_work_view_entry_of_the_item_gives_its_worktrees_and_what_can_be_added() {
        let ws = workspace_in(&payload(), "tracker", "W-1").unwrap();
        assert_eq!(
            ws.worktrees,
            vec![Worktree {
                repo: "api".into(),
                path: "/p/.work/W-1/src/api".into(),
                branch: Some("task/W-1-fix".into()),
                identity: Some("acme/api".into()),
            }]
        );
        assert_eq!(ws.addable, vec!["web".to_owned()]);
        // Another source's item with the same key is another item.
        assert_eq!(
            workspace_in(&payload(), "other", "W-1"),
            Some(Workspace::default())
        );
        assert_eq!(workspace_in(&payload(), "tracker", "W-2"), None);
        assert_eq!(workspace_in(&Value::Null, "tracker", "W-1"), None);
    }

    fn ws(worktrees: &[(&str, Option<&str>)], addable: &[&str]) -> Workspace {
        Workspace {
            worktrees: worktrees
                .iter()
                .map(|(r, id)| Worktree {
                    repo: (*r).into(),
                    path: format!("/w/{r}"),
                    branch: Some("b".into()),
                    identity: id.map(str::to_owned),
                })
                .collect(),
            addable: addable.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn chosen(c: Choice) -> Result<String, String> {
        match c {
            Choice::Repo(r) => Ok(r),
            Choice::Ask(a) | Choice::Unknown(a) => Err(a),
        }
    }

    #[test]
    fn the_repository_is_the_named_one_the_items_own_or_the_only_one() {
        let two = ws(&[("api", Some("acme/api"))], &["web"]);
        assert_eq!(
            chosen(choose_repo(&two, "p", "K", Some("web"), None)),
            Ok("web".into())
        );
        assert_eq!(
            chosen(choose_repo(&two, "p", "K", Some("ACME/api"), None)),
            Ok("api".into())
        );
        assert!(matches!(
            choose_repo(&two, "p", "K", Some("nope"), None),
            Choice::Unknown(_)
        ));
        assert_eq!(
            chosen(choose_repo(&two, "p", "K", None, Some("acme/api"))),
            Ok("api".into())
        );
        assert!(matches!(
            choose_repo(&two, "p", "K", None, None),
            Choice::Ask(_)
        ));
        assert_eq!(
            chosen(choose_repo(&ws(&[], &["web"]), "p", "K", None, None)),
            Ok("web".into())
        );
        assert!(matches!(
            choose_repo(&ws(&[], &[]), "p", "K", None, None),
            Choice::Ask(_)
        ));
    }
}
