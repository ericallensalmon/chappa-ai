//! The publishing steps: open a pull request (draft or ready) or push the
//! branch only (`builtin:publish-pr`), push follow-up commits
//! (`builtin:push-branch`), post a drafted review (`builtin:post-review`)
//! and replies (`builtin:draft-replies`).
//!
//! A publishing step never posts what it made straight away. It leaves
//! **drafts** (`automation_drafts`): each with the item version it was made
//! against, what it would post, and where. Then:
//!
//! - **By default every post and every push waits for the person.** The
//!   run waits in Needs you; on the run's page the person reads each
//!   draft, edits it, posts it (a forge write is previewed and confirmed as
//!   any other is; a push asks for the security key over exactly the
//!   change), discards it, or reruns the step that made it. Continuing the
//!   run goes on once no draft of the step is left waiting.
//! - **With automatic posting on** (a per-automation grant, approved with
//!   the security key, bound to exactly the automation's publishing
//!   configuration, forge, repository pattern, branch prefix and allowed
//!   writes: [`crate::automation_autopost`]) the app supplies the
//!   confirmation and posts as the automation run (`automation:<run>`),
//!   never as the person. Only what the grant covers goes: a write it does
//!   not allow, a repository outside its pattern, a branch outside its
//!   prefix, and a draft made against an older version of its item (the
//!   item changed since) wait for the person as above.
//! - **A push to the remote's default branch is refused** either way, and
//!   no definition can name a merge, a target branch or a protected branch.
//!
//! The comment kind label (`[nit]`) and the addressee (`address_to`) are
//! added when a draft is posted, not when it is made, so what the person
//! edits is the text alone. Agents never post: they report findings and
//! verdicts, and only this step, run by the engine, turns them into drafts;
//! no forge credential reaches an agent. Every automatic post and push is
//! written to the automation audit.
//!
//! A posted or discarded draft is kept for 30 days; one still waiting is
//! kept until it is posted or discarded.

use std::sync::{Arc, Mutex};

use automation::model::{
    Automation, DRAFT_REPLIES, MODE_BRANCH_ONLY, MODE_DRAFT, POST_REVIEW, PUBLISH_PR, PUSH_BRANCH,
};
use automation::report::StepReport;
use serde::Serialize;
use serde_json::{json, Value};

use crate::automation_approval::Gate;
use crate::automation_autopost::{AutoPostStore, ForgeSource};
use crate::automation_engine::feedback;
use crate::automation_engine::{
    Checks, FailingCheck, ScriptDone, ScriptJob, ScriptOutcome, ScriptRunner,
};
use crate::automation_runs::{
    self as runs, DraftRow, NewDraft, RunRow, DRAFT_DISCARDED, DRAFT_KIND_PR, DRAFT_KIND_PUSH,
    DRAFT_KIND_REPLY, DRAFT_KIND_REVIEW, DRAFT_POSTED, DRAFT_STALE,
};
use crate::coordination::{now_ms, Coordination};
use crate::sources::writes::{
    label_text, valid_login, Addressing, AutoPostProof, ForgeWrite, LineComment, OpenPr, Reply,
    ReviewComments, Side, Thread, WriteOp, WritePreview,
};
use crate::sources::CallActor;
use crate::touch_gate::Action;

/// The longest commit message or pull request title a step makes.
const TITLE_MAX: usize = 200;
/// The most line comments one review draft holds.
const COMMENTS_MAX: usize = crate::sources::writes::MAX_COMMENTS;
/// The longest text of a draft, as made.
const TEXT_MAX: usize = crate::sources::writes::MAX_TEXT;

// ---- the seam to the forge and the worktree ---------------------------------------

/// Where a run's worktree pushes, read from the project's clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushTarget {
    pub branch: String,
    /// The remote's default branch, when the clone knows it.
    pub default_branch: Option<String>,
    pub remote_name: String,
    pub remote_url: String,
    /// The repository as the forge names it (`owner/name`), when the URL
    /// says.
    pub repo: Option<String>,
}

/// A push as the person reviews it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushReview {
    pub base: String,
    pub files: Vec<stack_core::push::FileChange>,
    /// What an approval of exactly this push covers.
    pub hash: String,
}

/// Who a write is made for.
pub enum Poster<'a> {
    /// The person, with the digest of the preview they confirmed.
    Person { confirmed: Option<&'a str> },
    /// The automation run, under its automatic posting.
    Auto(&'a AutoPostProof),
}

/// Who a push is made for.
pub enum Pusher<'a> {
    /// The person, whose approval with the security key `approve` asks for.
    Person(&'a dyn Fn(&Action<'_>) -> Result<(), String>),
    /// The automation run, under its automatic posting.
    Auto(&'a AutoPostProof),
}

/// What a write did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Posted {
    /// The number of what it opened (a pull request's), when the source
    /// says.
    pub number: Option<u64>,
    /// It may or may not have happened; never tried again by itself.
    pub uncertain: bool,
}

/// The forge and the worktree, as the publishing steps reach them. The
/// app's is [`AppForge`].
pub trait Forge: Send + Sync {
    /// The trusted sources and what each declares.
    fn sources(&self) -> Vec<ForgeSource>;
    /// Where the worktree `work_dir` of project `project_id` pushes.
    fn push_target(&self, project_id: u32, work_dir: &str) -> Result<PushTarget, String>;
    /// The change pushing it with `message` would make.
    fn review_push(
        &self,
        project_id: u32,
        work_dir: &str,
        message: &str,
    ) -> Result<PushReview, String>;
    /// Commit the worktree and push it, when what it stages is exactly
    /// `reviewed` (a [`PushReview::hash`]); answers the pushed commit.
    fn push(
        &self,
        project_id: u32,
        work_dir: &str,
        message: &str,
        reviewed: &str,
        who: Pusher<'_>,
    ) -> Result<String, String>;
    /// The person's preview of `write` through `source_id`.
    fn preview(
        &self,
        source_id: &str,
        write: ForgeWrite,
        addressing: &Addressing,
    ) -> Result<WritePreview, String>;
    /// Post `write` through `source_id`.
    fn post(
        &self,
        source_id: &str,
        write: ForgeWrite,
        addressing: &Addressing,
        who: Poster<'_>,
    ) -> Result<Posted, String>;
    /// The checks of pull request `number` of `repo` as `source_id` lists
    /// it.
    fn checks(&self, source_id: &str, repo: &str, number: u64) -> Option<Checks>;
}

// ---- reading what a draft posts -----------------------------------------------------

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn bounded(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn one_line(s: &str) -> String {
    bounded(
        &s.split(['\n', '\r'])
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        TITLE_MAX,
    )
}

/// `owner/name` from a remote URL (`https://host/owner/name.git`,
/// `git@host:owner/name.git`, `ssh://git@host/owner/name`).
pub fn repo_of_url(url: &str) -> Option<String> {
    let rest = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?.1,
        None => url.split_once(':')?.1,
    };
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.rsplit('/');
    let name = parts.next()?;
    let owner = parts.next()?;
    let repo = format!("{owner}/{name}");
    crate::sources::writes::valid_repo(&repo).then_some(repo)
}

/// A pull request item's key, `forge:owner/name:number`, read. The number
/// may keep the mark its source shows it with (`#12`, `!12`).
pub fn pr_of_key(key: &str) -> Option<(String, u64)> {
    let (rest, number) = key.rsplit_once(':')?;
    let (_, repo) = rest.split_once(':')?;
    let number = number.strip_prefix(['#', '!']).unwrap_or(number);
    let number = number.parse::<u64>().ok().filter(|n| *n > 0)?;
    crate::sources::writes::valid_repo(repo).then(|| (repo.to_owned(), number))
}

/// The addressee a draft was made with, when it names one forge login.
fn addressing_of(d: &DraftRow) -> Result<Addressing, String> {
    let addressee = text(&d.payload, "addressTo").map(str::to_owned);
    if let Some(who) = &addressee {
        if !valid_login(who) {
            return Err(format!(
                "`address_to: {who}` is not one forge login; nothing was posted"
            ));
        }
    }
    Ok(Addressing {
        addressee,
        kind: None,
    })
}

/// The forge write a draft posts.
pub fn write_of(d: &DraftRow) -> Result<ForgeWrite, String> {
    prepared(d).map(|(w, _)| w)
}

/// The forge write a draft posts and the addressing the post applies. A
/// review's comments each carry their own kind label, so they are labelled
/// here (`[kind] @who text`) and the post adds nothing more.
pub fn prepared(d: &DraftRow) -> Result<(ForgeWrite, Addressing), String> {
    let addressing = addressing_of(d)?;
    let p = &d.payload;
    let repo = text(p, "repo")
        .ok_or("the draft names no repository")?
        .to_owned();
    match d.kind.as_str() {
        DRAFT_KIND_PR => Ok((ForgeWrite::OpenPr(OpenPr {
            repo,
            head: text(p, "head").ok_or("the draft names no branch")?.to_owned(),
            base: text(p, "base")
                .ok_or("the draft names no branch to merge into: the remote did not say its default branch")?
                .to_owned(),
            title: one_line(d.title.as_deref().unwrap_or("")),
            body: d.body.clone(),
            draft: p.get("draft").and_then(Value::as_bool).unwrap_or(true),
        }), addressing)),
        DRAFT_KIND_REVIEW => {
            let number = p["number"].as_u64().ok_or("the draft names no pull request")?;
            let comments = p["comments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let kind = text(c, "kind").map(str::to_owned);
                    let body = text(c, "body").unwrap_or("");
                    // The kind label and the addressee go on at post time.
                    let body = label_text(
                        body,
                        &Addressing {
                            addressee: addressing.addressee.clone(),
                            kind,
                        },
                    );
                    Ok(LineComment {
                        path: text(c, "path").ok_or("a comment names no file")?.to_owned(),
                        line: c["line"]
                            .as_u64()
                            .and_then(|l| u32::try_from(l).ok())
                            .ok_or("a comment names no line")?,
                        side: Side::Right,
                        body,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let body = (!d.body.trim().is_empty()).then(|| label_text(&d.body, &addressing));
            Ok((
                ForgeWrite::ReviewComments(ReviewComments {
                    repo,
                    number,
                    body,
                    comments,
                }),
                Addressing::default(),
            ))
        }
        DRAFT_KIND_REPLY => {
            // A reply to a review comment goes into that comment's thread;
            // one without a comment to answer goes on the conversation.
            let line = p["line"].as_u64().and_then(|l| u32::try_from(l).ok());
            let thread = match (p["commentId"].as_u64(), text(p, "path"), line) {
                (Some(id), Some(path), Some(line)) => Thread::Line {
                    comment_id: Some(id),
                    path: path.to_owned(),
                    line,
                    side: Side::Right,
                },
                _ => Thread::Conversation,
            };
            Ok((
                ForgeWrite::Reply(Reply {
                    repo,
                    number: p["number"]
                        .as_u64()
                        .ok_or("the draft names no pull request")?,
                    thread,
                    body: d.body.clone(),
                }),
                addressing,
            ))
        }
        other => Err(format!("a `{other}` draft is not a forge write")),
    }
}

/// A draft as a person reads it.
fn label(d: &DraftRow) -> String {
    match d.kind.as_str() {
        DRAFT_KIND_PUSH => format!(
            "the push of `{}`",
            text(&d.payload, "branch").unwrap_or("?")
        ),
        DRAFT_KIND_PR => "the pull request".into(),
        DRAFT_KIND_REVIEW => "the review".into(),
        DRAFT_KIND_REPLY => "a reply".into(),
        other => format!("a `{other}` draft"),
    }
}

/// Why a push of `branch` to a remote whose default is `default` is
/// refused, if it is. Refused for the person and for the automation alike.
pub fn default_branch_refusal(branch: &str, default: Option<&str>) -> Option<String> {
    let default = default?;
    (branch == default).then(|| {
        format!(
            "`{branch}` is the remote's default branch; an automation never pushes to it, even when a person says go"
        )
    })
}

// ---- the step ----------------------------------------------------------------------

/// Runs the publishing steps and hands every other script to `other`.
pub struct PublishStep {
    pub store: Coordination,
    pub forge: Arc<dyn Forge>,
    /// The automatic-posting records; `None`: the installed store's.
    pub auto_post: Option<AutoPostStore>,
    pub gate: Arc<dyn Gate + Send + Sync>,
    pub other: Arc<dyn ScriptRunner>,
}

fn builtin_of(run: &str) -> Option<&'static str> {
    let name = run.strip_prefix("builtin:")?;
    automation::model::PUBLISHING_BUILTINS
        .into_iter()
        .find(|b| *b == name)
}

impl ScriptRunner for PublishStep {
    fn run(&self, job: ScriptJob, done: ScriptDone) {
        let Some(builtin) = builtin_of(&job.run) else {
            return self.other.run(job, done);
        };
        // Posting waits on the forge and git: never on the engine's thread.
        let me = Worker {
            store: self.store.clone(),
            forge: Arc::clone(&self.forge),
            auto_post: self.auto_post.clone(),
            gate: Arc::clone(&self.gate),
        };
        let slot = Arc::new(Mutex::new(Some(done)));
        let mine = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("automation-publish-step".into())
            .spawn(move || {
                let outcome = me.visit(builtin, &job);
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

    fn checks(&self, pr: &str, source_id: Option<&str>) -> Option<Checks> {
        let (repo, number) = pr.rsplit_once('#')?;
        let number = number.parse().ok()?;
        self.forge.checks(source_id?, repo, number)
    }
}

struct Worker {
    store: Coordination,
    forge: Arc<dyn Forge>,
    auto_post: Option<AutoPostStore>,
    gate: Arc<dyn Gate + Send + Sync>,
}

/// The run's definition, as the engine checks it before every visit.
fn definition(run: &RunRow) -> Result<Automation, String> {
    let a = automation::parse_canonical(run.definition.as_bytes()).map_err(|e| e.to_string())?;
    if automation::content_hash(&a) != run.automation_hash {
        return Err("its stored definition no longer matches the one it started with".into());
    }
    Ok(a)
}

/// A draft about to be written.
struct Made {
    kind: &'static str,
    target: Option<String>,
    title: Option<String>,
    body: String,
    payload: Value,
}

impl Worker {
    fn visit(&self, builtin: &str, job: &ScriptJob) -> ScriptOutcome {
        match self.visit_inner(builtin, job) {
            Ok(outcome) => outcome,
            Err(e) => ScriptOutcome::Failed(e),
        }
    }

    fn visit_inner(&self, builtin: &str, job: &ScriptJob) -> Result<ScriptOutcome, String> {
        let (run, visits, mine) = self
            .store
            .with_tx(|tx| {
                Ok((
                    runs::load_run(tx, &job.run_id)?,
                    runs::visits_of(tx, &job.run_id)?,
                    runs::drafts_of_visit(tx, job.visit_id)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let Some(run) = run else {
            return Ok(ScriptOutcome::Unavailable(
                "the automation run is gone".into(),
            ));
        };
        let a = match definition(&run) {
            Ok(a) => a,
            Err(why) => return Ok(ScriptOutcome::Unavailable(why)),
        };
        if mine.is_empty() {
            let made = match self.make(builtin, &run, &a, &visits, job) {
                Ok(made) => made,
                Err(outcome) => return Ok(outcome),
            };
            let now = now_ms();
            self.store
                .with_tx(|tx| {
                    // What an earlier visit of this step left waiting is
                    // replaced by what this one made.
                    for old in runs::drafts_of(tx, &run.id)? {
                        let earlier = old.visit_id.is_some_and(|v| v != job.visit_id)
                            && visits
                                .iter()
                                .any(|v| Some(v.id) == old.visit_id && v.step == job.step);
                        if earlier && old.is_open() {
                            runs::close_draft(tx, old.id, DRAFT_DISCARDED, None, None, now)?;
                        }
                    }
                    for m in &made {
                        runs::insert_draft(
                            tx,
                            &NewDraft {
                                run_id: &run.id,
                                visit_id: Some(job.visit_id),
                                kind: m.kind,
                                item_version: run.item.version.as_deref(),
                                target: m.target.as_deref(),
                                title: m.title.as_deref(),
                                body: &m.body,
                                payload: Some(&m.payload),
                            },
                            now,
                        )?;
                    }
                    runs::audit(
                        tx,
                        &runs::Audit {
                            run_id: Some(&run.id),
                            visit_id: Some(job.visit_id),
                            step: Some(&job.step),
                            action: "drafts-made",
                            actor: "automation",
                            detail: Some(json!({
                                "kinds": made.iter().map(|m| m.kind).collect::<Vec<_>>()
                            })),
                            ..runs::Audit::default()
                        },
                        now,
                    )
                })
                .map_err(|e| e.to_string())?;
        }
        self.post_what_it_may(&run, &a, job)
    }

    /// Post every waiting draft of the visit that automatic posting covers;
    /// the rest wait for the person.
    fn post_what_it_may(
        &self,
        run: &RunRow,
        a: &Automation,
        job: &ScriptJob,
    ) -> Result<ScriptOutcome, String> {
        let (open, latest) = self.open_drafts(run, job.visit_id)?;
        if open.is_empty() {
            return Ok(ScriptOutcome::Done(automation::report::Outcome::Pass));
        }
        let proof = self.proof(run, a);
        let mut waiting: Vec<String> = Vec::new();
        // Pushes first: a pull request needs its branch on the remote.
        let mut order = open.clone();
        order.sort_by_key(|d| (d.kind != DRAFT_KIND_PUSH, d.id));
        for d in &order {
            let refusal = match &proof {
                Err(why) => Some(why.clone()),
                Ok(p) => self.auto_refusal(run, d, p, latest.as_deref()),
            };
            if let Some(why) = refusal {
                waiting.push(format!("{}: {why}", label(d)));
                continue;
            }
            let p = proof.as_ref().expect("no refusal implies a proof");
            if let Err(why) = self.post_auto(run, job, d, p) {
                waiting.push(format!("{}: {why}", label(d)));
            }
        }
        let (still, _) = self.open_drafts(run, job.visit_id)?;
        if still.is_empty() {
            return Ok(ScriptOutcome::Done(automation::report::Outcome::Pass));
        }
        let n = still.len();
        let what = if n == 1 {
            "1 draft waits".to_owned()
        } else {
            format!("{n} drafts wait")
        };
        let why = waiting
            .first()
            .map(|w| format!(" ({w})"))
            .unwrap_or_default();
        Ok(ScriptOutcome::NeedsPerson(format!(
            "{what} for you to post or discard on the run's page{why}; then continue"
        )))
    }

    fn open_drafts(
        &self,
        run: &RunRow,
        visit_id: i64,
    ) -> Result<(Vec<DraftRow>, Option<String>), String> {
        self.store
            .with_tx(|tx| {
                Ok((
                    runs::drafts_of_visit(tx, visit_id)?
                        .into_iter()
                        .filter(DraftRow::is_open)
                        .collect(),
                    runs::latest_item_version(tx, run)?,
                ))
            })
            .map_err(|e| e.to_string())
    }

    fn proof(&self, run: &RunRow, a: &Automation) -> Result<AutoPostProof, String> {
        let store = match &self.auto_post {
            Some(s) => s.clone(),
            None => AutoPostStore::app()?,
        };
        store.proof(
            &run.id,
            &run.automation_id,
            a,
            &self.forge.sources(),
            &*self.gate,
        )
    }

    /// Why automatic posting does not cover draft `d`, if it does not.
    fn auto_refusal(
        &self,
        run: &RunRow,
        d: &DraftRow,
        proof: &AutoPostProof,
        latest: Option<&str>,
    ) -> Option<String> {
        if d.status == DRAFT_STALE || d.item_version.as_deref() != latest {
            return Some(
                "the item changed after this draft was made, so it asks you before it is posted"
                    .into(),
            );
        }
        if d.payload.get("uncertain").is_some() {
            return Some(
                "an earlier post of it may or may not have gone through; look on the forge first"
                    .into(),
            );
        }
        if d.kind == DRAFT_KIND_PUSH {
            if !proof.allows_push() {
                return Some("the automatic posting does not allow pushing".into());
            }
            let branch = text(&d.payload, "branch").unwrap_or("");
            if !proof.allows_branch(branch) {
                return Some(format!(
                    "`{branch}` is not under the branch prefix the automatic posting covers"
                ));
            }
            if let Some(why) = default_branch_refusal(branch, text(&d.payload, "defaultBranch")) {
                return Some(why);
            }
            return None;
        }
        let Some(source) = d.target.as_deref() else {
            return Some("no forge source is known for it".into());
        };
        let manifest = self
            .forge
            .sources()
            .into_iter()
            .find(|s| s.id == source)
            .map(|s| s.manifest_id);
        if manifest.as_deref() != Some(proof.forge()) {
            return Some(format!(
                "it would go through another source than `{}`",
                proof.forge()
            ));
        }
        if d.kind == DRAFT_KIND_PR {
            // Its branch goes first, and must have gone.
            let pushed = self
                .store
                .with_tx(|tx| runs::drafts_of(tx, &run.id))
                .map(|all| {
                    all.iter()
                        .filter(|o| o.visit_id == d.visit_id && o.kind == DRAFT_KIND_PUSH)
                        .all(|o| o.status == DRAFT_POSTED)
                })
                .unwrap_or(false);
            if !pushed {
                return Some("its branch was not pushed".into());
            }
        }
        match write_of(d) {
            Ok(w) => proof.refusal(&w),
            Err(why) => Some(why),
        }
    }

    fn post_auto(
        &self,
        run: &RunRow,
        job: &ScriptJob,
        d: &DraftRow,
        proof: &AutoPostProof,
    ) -> Result<(), String> {
        let who = CallActor::Automation(run.id.clone()).header_value();
        let posted_ref = if d.kind == DRAFT_KIND_PUSH {
            let (project_id, work_dir) = place_of(run)?;
            // Read again just before the push: the branch it goes to is the
            // worktree's now, and must still be under the prefix and not
            // the default.
            let t = self.forge.push_target(project_id, &work_dir)?;
            if Some(t.branch.as_str()) != text(&d.payload, "branch") {
                return Err(format!(
                    "the worktree is on `{}` now, not on the branch the draft was made for",
                    t.branch
                ));
            }
            if let Some(why) = default_branch_refusal(&t.branch, t.default_branch.as_deref()) {
                return Err(why);
            }
            if !proof.allows_branch(&t.branch) {
                return Err(format!(
                    "`{}` is not under the branch prefix the automatic posting covers",
                    t.branch
                ));
            }
            let reviewed = self.forge.review_push(project_id, &work_dir, &d.body)?;
            self.audit(
                run,
                job,
                "auto-push",
                &who,
                json!({"draft": d.id, "branch": t.branch}),
            );
            let commit = self.forge.push(
                project_id,
                &work_dir,
                &d.body,
                &reviewed.hash,
                Pusher::Auto(proof),
            )?;
            Some(commit)
        } else {
            let source = d.target.clone().ok_or("no forge source is known for it")?;
            let (write, addressing) = prepared(d)?;
            let repo = repo_of_write(&write);
            self.audit(
                run,
                job,
                "auto-post",
                &who,
                json!({"draft": d.id, "op": write.op().as_str(), "repo": repo}),
            );
            let posted = self
                .forge
                .post(&source, write, &addressing, Poster::Auto(proof))?;
            if posted.uncertain {
                self.mark_uncertain(d)?;
                return Err(
                    "no answer from the forge: it may or may not have been posted, so it is not tried again"
                        .into(),
                );
            }
            ref_of_post(d, &repo, posted.number)
        };
        let now = now_ms();
        self.store
            .with_tx(|tx| {
                runs::close_draft(
                    tx,
                    d.id,
                    DRAFT_POSTED,
                    posted_ref.as_deref(),
                    Some(&who),
                    now,
                )?;
                runs::audit(
                    tx,
                    &runs::Audit {
                        run_id: Some(&run.id),
                        visit_id: Some(job.visit_id),
                        step: Some(&job.step),
                        action: "draft-posted",
                        actor: &who,
                        output_ref: posted_ref.as_deref(),
                        detail: Some(json!({"draft": d.id, "kind": d.kind})),
                        ..runs::Audit::default()
                    },
                    now,
                )
            })
            .map_err(|e| e.to_string())
    }

    fn mark_uncertain(&self, d: &DraftRow) -> Result<(), String> {
        let mut payload = d.payload.clone();
        payload["uncertain"] = Value::Bool(true);
        self.store
            .with_tx(|tx| runs::set_draft_payload(tx, d.id, &payload, now_ms()))
            .map_err(|e| e.to_string())
    }

    fn audit(&self, run: &RunRow, job: &ScriptJob, action: &str, actor: &str, detail: Value) {
        let written = self.store.with_tx(|tx| {
            runs::audit(
                tx,
                &runs::Audit {
                    run_id: Some(&run.id),
                    visit_id: Some(job.visit_id),
                    step: Some(&job.step),
                    action,
                    actor,
                    detail: Some(detail),
                    ..runs::Audit::default()
                },
                now_ms(),
            )
        });
        if let Err(e) = written {
            log::error!("[automation] could not write the audit of a post: {e}");
        }
    }

    // ---- making the drafts ----

    fn make(
        &self,
        builtin: &str,
        run: &RunRow,
        a: &Automation,
        visits: &[runs::VisitRow],
        job: &ScriptJob,
    ) -> Result<Vec<Made>, ScriptOutcome> {
        let address_to = job
            .values
            .get("address_to")
            .map(|s| s.trim().trim_start_matches('@').to_owned())
            .filter(|s| !s.is_empty());
        let feedback = if run.trigger == feedback::TRIGGER {
            Some(
                self.store
                    .with_tx(|tx| feedback::received_of(tx, &run.id))
                    .map_err(|e| ScriptOutcome::Failed(e.to_string()))?,
            )
        } else {
            None
        };
        match builtin {
            PUBLISH_PR | PUSH_BRANCH => {
                // Review feedback is pushed only when a comment of the
                // run's batch was judged valid: a not-valid verdict, or
                // none, never pushes, whatever the routing says.
                if let Some(batch) = &feedback {
                    if let Some(why) = feedback::push_refusal(visits, batch) {
                        self.audit(
                            run,
                            job,
                            "push-skipped",
                            "automation",
                            json!({ "why": why }),
                        );
                        return Ok(Vec::new());
                    }
                }
                let (project_id, work_dir) = place_of(run).map_err(ScriptOutcome::Unavailable)?;
                let t = self
                    .forge
                    .push_target(project_id, &work_dir)
                    .map_err(ScriptOutcome::Failed)?;
                let message = one_line(&format!("{}: {}", run.item.key, run.item.title));
                let repo = t.repo.clone().or_else(|| fact(run, "item.repo"));
                let mut made = vec![Made {
                    kind: DRAFT_KIND_PUSH,
                    target: None,
                    title: Some(t.branch.clone()),
                    body: message,
                    payload: json!({
                        "branch": t.branch,
                        "defaultBranch": t.default_branch,
                        "remote": t.remote_name,
                        "repo": repo,
                    }),
                }];
                let mode = job
                    .values
                    .get("mode")
                    .map(String::as_str)
                    .unwrap_or(MODE_DRAFT);
                if builtin == PUBLISH_PR && mode != MODE_BRANCH_ONLY {
                    let base = fact(run, "run.base")
                        .filter(|b| Some(b.as_str()) != Some(t.branch.as_str()))
                        .or(t.default_branch.clone());
                    let title = if run.item.title.trim().is_empty() {
                        run.item.key.clone()
                    } else {
                        run.item.title.clone()
                    };
                    made.push(Made {
                        kind: DRAFT_KIND_PR,
                        target: self.source_for(a, run, WriteOp::OpenPr),
                        title: Some(one_line(&title)),
                        body: pr_body(run, visits),
                        payload: json!({
                            "repo": repo,
                            "head": t.branch,
                            "base": base,
                            "draft": mode == MODE_DRAFT,
                            "addressTo": address_to,
                        }),
                    });
                }
                Ok(made)
            }
            POST_REVIEW => {
                if fact(run, "pr.role").as_deref() == Some("mine") {
                    return Err(ScriptOutcome::Unavailable(
                        "this pull request is the person's own: a review of it is not posted"
                            .into(),
                    ));
                }
                let (repo, number) = self.pr_of(run)?;
                let Some(findings) = last_report(visits, |r| r.findings.clone()) else {
                    return Ok(Vec::new());
                };
                let open: Vec<_> = findings.into_iter().filter(|f| f.is_open()).collect();
                if open.is_empty() {
                    return Ok(Vec::new());
                }
                let mut comments = Vec::new();
                let mut summary = Vec::new();
                for f in &open {
                    let mut body = f.claim.clone();
                    if let Some(s) = &f.suggestion {
                        body.push_str("\n\n");
                        body.push_str(s);
                    }
                    let body = bounded(&body, TEXT_MAX);
                    match (&f.file, f.line) {
                        (Some(path), Some(line)) if comments.len() < COMMENTS_MAX => {
                            comments.push(json!({
                                "path": path,
                                "line": line,
                                "kind": f.kind.as_str(),
                                "body": body,
                            }))
                        }
                        _ => summary.push(format!("- [{}] {}", f.kind.as_str(), body)),
                    }
                }
                Ok(vec![Made {
                    kind: DRAFT_KIND_REVIEW,
                    target: self.source_for(a, run, WriteOp::ReviewComments),
                    title: Some(format!("Review of {repo}#{number}")),
                    body: bounded(&summary.join("\n"), TEXT_MAX),
                    payload: json!({
                        "repo": repo,
                        "number": number,
                        "comments": comments,
                        "addressTo": address_to,
                    }),
                }])
            }
            DRAFT_REPLIES => {
                let (repo, number) = self.pr_of(run)?;
                let Some(verdicts) = last_report(visits, |r| r.verdicts.clone()) else {
                    return Ok(Vec::new());
                };
                let target = self.source_for(a, run, WriteOp::Reply);
                let reply = |thread: &str,
                             v: &automation::report::Verdict,
                             c: Option<&feedback::Comment>| {
                    let body = if v.reason.trim().is_empty() {
                        if v.valid {
                            "Done.".to_owned()
                        } else {
                            "Not changed.".to_owned()
                        }
                    } else {
                        bounded(&v.reason, TEXT_MAX)
                    };
                    Made {
                        kind: DRAFT_KIND_REPLY,
                        target: target.clone(),
                        title: Some(bounded(thread, TITLE_MAX)),
                        body,
                        payload: json!({
                            "repo": repo,
                            "number": number,
                            "thread": thread,
                            "valid": v.valid,
                            "addressTo": address_to,
                            "commentId": c.map(|c| c.id),
                            "path": c.and_then(|c| c.path.clone()),
                            "line": c.and_then(|c| c.line),
                        }),
                    }
                };
                // One reply per thread: the latest verdict on it.
                Ok(match &feedback {
                    Some(batch) => feedback::verdicts_by_thread(&verdicts, batch)
                        .into_iter()
                        .map(|(c, v)| reply(&c.thread, v, Some(c)))
                        .collect(),
                    None => {
                        let mut seen = std::collections::BTreeSet::new();
                        let mut latest: Vec<&automation::report::Verdict> = verdicts
                            .iter()
                            .rev()
                            .filter(|v| seen.insert(v.thread.as_str()))
                            .collect();
                        latest.reverse();
                        latest
                            .into_iter()
                            .map(|v| reply(&v.thread, v, None))
                            .collect()
                    }
                })
            }
            other => Err(ScriptOutcome::Unavailable(format!(
                "there is no publishing step `{other}`"
            ))),
        }
    }

    fn pr_of(&self, run: &RunRow) -> Result<(String, u64), ScriptOutcome> {
        if run.item.kind != "pr" {
            return Err(ScriptOutcome::Unavailable(
                "this step posts on a pull request, and the run's item is not one".into(),
            ));
        }
        pr_of_key(&run.item.key).ok_or_else(|| {
            ScriptOutcome::Unavailable("the run's pull request cannot be told from its key".into())
        })
    }

    /// The source a write goes through: the forge the `publish` section
    /// names; without one, the item's own source when it declares the
    /// write, else the one trusted source that does.
    fn source_for(&self, a: &Automation, run: &RunRow, op: WriteOp) -> Option<String> {
        let sources = self.forge.sources();
        if let Some(p) = &a.publish {
            let mut named = sources.iter().filter(|s| s.manifest_id == p.forge);
            return match (named.next(), named.next()) {
                (Some(s), None) => Some(s.id.clone()),
                _ => None,
            };
        }
        let declares = |s: &&ForgeSource| s.writes.find(op).is_some();
        if let Some(own) = sources
            .iter()
            .filter(declares)
            .find(|s| s.id == run.item.source_id)
        {
            return Some(own.id.clone());
        }
        let mut all = sources.iter().filter(declares);
        match (all.next(), all.next()) {
            (Some(s), None) => Some(s.id.clone()),
            _ => None,
        }
    }
}

fn fact(run: &RunRow, name: &str) -> Option<String> {
    run.run_facts
        .get(name)
        .or_else(|| run.item_facts.get(name))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
}

fn place_of(run: &RunRow) -> Result<(u32, String), String> {
    match (run.project_id, run.work_dir.clone()) {
        (Some(p), Some(w)) => Ok((p, w)),
        _ => Err(
            "the run has no worktree to publish from: a step that prepares one (builtin:ensure-project-and-worktree) comes first"
                .into(),
        ),
    }
}

fn repo_of_write(w: &ForgeWrite) -> String {
    match w {
        ForgeWrite::OpenPr(w) => w.repo.clone(),
        ForgeWrite::ReviewComments(w) => w.repo.clone(),
        ForgeWrite::Reply(w) => w.repo.clone(),
    }
}

/// What a posted forge draft made: the pull request it opened or posted on.
fn ref_of_post(d: &DraftRow, repo: &str, number: Option<u64>) -> Option<String> {
    let number = number.or_else(|| d.payload["number"].as_u64())?;
    Some(format!("{repo}#{number}"))
}

/// The latest report of the run's visits that carries what `pick` reads.
fn last_report<T>(visits: &[runs::VisitRow], pick: impl Fn(&StepReport) -> Option<T>) -> Option<T> {
    visits.iter().rev().find_map(|v| {
        let r = StepReport::from_json(v.report.as_ref()?).ok()?;
        pick(&r)
    })
}

/// A pull request's text: what the run's agents last summarised, and the
/// item it is for.
fn pr_body(run: &RunRow, visits: &[runs::VisitRow]) -> String {
    let mut parts = Vec::new();
    if let Some(s) = last_report(visits, |r| r.summary.clone().or_else(|| r.plan.clone())) {
        parts.push(s);
    }
    match &run.item.url {
        Some(url) => parts.push(format!("For {} ({url}).", run.item.key)),
        None => parts.push(format!("For {}.", run.item.key)),
    }
    bounded(&parts.join("\n\n"), TEXT_MAX)
}

// ---- what the run's page shows and asks -------------------------------------------

/// One draft, as the run's page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftDto {
    pub id: i64,
    pub step: Option<String>,
    pub visit: Option<i64>,
    pub kind: String,
    pub status: String,
    pub title: Option<String>,
    pub body: String,
    /// The source a forge write goes through.
    pub target: Option<String>,
    /// Made against an older version of the item than the newest one seen:
    /// posting it asks first.
    pub older_item: bool,
    pub posted_ref: Option<String>,
    pub posted_by: Option<String>,
    pub created_utc: String,
    /// What it posts beyond its text (repository, branches, comments).
    pub payload: Value,
}

fn iso(ms: i64) -> String {
    crate::sources::iso_utc(u64::try_from(ms).unwrap_or(0))
}

/// The drafts of a run, as its page shows them.
pub fn draft_dtos(
    drafts: &[DraftRow],
    visits: &[runs::VisitRow],
    latest: Option<&str>,
) -> Vec<DraftDto> {
    drafts
        .iter()
        .map(|d| {
            let visit = d.visit_id.and_then(|id| visits.iter().find(|v| v.id == id));
            DraftDto {
                id: d.id,
                step: visit.map(|v| v.step.clone()),
                visit: visit.map(|v| v.visit),
                kind: d.kind.clone(),
                status: d.status.clone(),
                title: d.title.clone(),
                body: d.body.clone(),
                target: d.target.clone(),
                older_item: d.is_open()
                    && (d.status == DRAFT_STALE || d.item_version.as_deref() != latest),
                posted_ref: d.posted_ref.clone(),
                posted_by: d.posted_by.clone(),
                created_utc: iso(d.created_at),
                payload: d.payload.clone(),
            }
        })
        .collect()
}

/// What the person sees before they post a draft.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum DraftPreviewDto {
    /// A forge write, as the source will make it.
    Write { preview: WritePreview },
    /// A push: the branch, where it goes and the change.
    Push {
        branch: String,
        remote: String,
        files: Vec<stack_core::push::FileChange>,
        /// Why it would be refused, when it would be.
        refused: Option<String>,
    },
}

/// A person's actions on drafts.
pub struct Drafts<'a> {
    pub store: &'a Coordination,
    pub forge: &'a dyn Forge,
}

impl Drafts<'_> {
    fn load(&self, id: i64) -> Result<(DraftRow, RunRow, Option<String>), String> {
        self.store
            .with_tx(|tx| {
                let d = runs::load_draft(tx, id)?.ok_or_else(|| {
                    crate::coordination::CoordError::NotFound(format!("no draft {id}"))
                })?;
                let run = runs::load_run(tx, &d.run_id)?.ok_or_else(|| {
                    crate::coordination::CoordError::NotFound("the automation run is gone".into())
                })?;
                let latest = runs::latest_item_version(tx, &run)?;
                Ok((d, run, latest))
            })
            .map_err(|e| e.to_string())
    }

    fn open(&self, id: i64) -> Result<(DraftRow, RunRow, Option<String>), String> {
        let (d, run, latest) = self.load(id)?;
        if !d.is_open() {
            return Err(format!("that draft was already {}", d.status));
        }
        Ok((d, run, latest))
    }

    /// Change an open draft's text.
    pub fn edit(&self, id: i64, title: Option<&str>, body: &str) -> Result<(), String> {
        if body.len() > TEXT_MAX || title.is_some_and(|t| t.len() > TITLE_MAX * 2) {
            return Err("the draft is too long".into());
        }
        let (d, _, _) = self.open(id)?;
        if d.kind == DRAFT_KIND_PUSH && body.trim().is_empty() {
            return Err("a push needs a commit message".into());
        }
        let n = self
            .store
            .with_tx(|tx| runs::edit_draft(tx, id, title, body, now_ms()))
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("that draft is no longer waiting".into());
        }
        Ok(())
    }

    /// Set an open draft aside.
    pub fn discard(&self, id: i64) -> Result<(), String> {
        let (d, run, _) = self.open(id)?;
        let now = now_ms();
        self.store
            .with_tx(|tx| {
                runs::close_draft(tx, id, DRAFT_DISCARDED, None, None, now)?;
                runs::audit(
                    tx,
                    &runs::Audit {
                        run_id: Some(&run.id),
                        visit_id: d.visit_id,
                        action: "draft-discarded",
                        actor: "person",
                        detail: Some(json!({"draft": id, "kind": d.kind})),
                        ..runs::Audit::default()
                    },
                    now,
                )
            })
            .map_err(|e| e.to_string())
    }

    /// What posting draft `id` would do. A forge write's preview is kept
    /// for the one confirmed post of exactly it.
    pub fn preview(&self, id: i64) -> Result<DraftPreviewDto, String> {
        let (d, run, _) = self.open(id)?;
        if d.kind == DRAFT_KIND_PUSH {
            let (project_id, work_dir) = place_of(&run)?;
            let t = self.forge.push_target(project_id, &work_dir)?;
            let r = self.forge.review_push(project_id, &work_dir, &d.body)?;
            return Ok(DraftPreviewDto::Push {
                refused: default_branch_refusal(&t.branch, t.default_branch.as_deref()),
                branch: t.branch,
                remote: t.remote_name,
                files: r.files,
            });
        }
        let source = d
            .target
            .clone()
            .ok_or("no forge source is known for this draft")?;
        let (write, addressing) = prepared(&d)?;
        let preview = self.forge.preview(&source, write, &addressing)?;
        Ok(DraftPreviewDto::Write { preview })
    }

    /// The person posts draft `id`: a forge write confirmed over the digest
    /// its preview showed (`confirmed`), a push approved with the security
    /// key through `approve`. A draft made against an older item version
    /// needs `older_ok`. A push to the remote's default branch is refused.
    pub fn post(
        &self,
        id: i64,
        confirmed: Option<&str>,
        older_ok: bool,
        approve: &dyn Fn(&Action<'_>) -> Result<(), String>,
    ) -> Result<Option<String>, String> {
        let (d, run, latest) = self.open(id)?;
        let older = d.status == DRAFT_STALE || d.item_version.as_deref() != latest.as_deref();
        if older && !older_ok {
            return Err(
                "the item changed after this draft was made; confirm to post it anyway".into(),
            );
        }
        let who = CallActor::human().header_value();
        let posted_ref = if d.kind == DRAFT_KIND_PUSH {
            let (project_id, work_dir) = place_of(&run)?;
            let t = self.forge.push_target(project_id, &work_dir)?;
            if let Some(why) = default_branch_refusal(&t.branch, t.default_branch.as_deref()) {
                return Err(why);
            }
            let r = self.forge.review_push(project_id, &work_dir, &d.body)?;
            Some(self.forge.push(
                project_id,
                &work_dir,
                &d.body,
                &r.hash,
                Pusher::Person(approve),
            )?)
        } else {
            if d.kind == DRAFT_KIND_PR {
                let waiting = self
                    .store
                    .with_tx(|tx| runs::drafts_of(tx, &run.id))
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .any(|o| o.visit_id == d.visit_id && o.kind == DRAFT_KIND_PUSH && o.is_open());
                if waiting {
                    return Err("push its branch first".into());
                }
            }
            let source = d
                .target
                .clone()
                .ok_or("no forge source is known for this draft")?;
            let (write, addressing) = prepared(&d)?;
            let repo = repo_of_write(&write);
            let posted =
                self.forge
                    .post(&source, write, &addressing, Poster::Person { confirmed })?;
            if posted.uncertain {
                let mut payload = d.payload.clone();
                payload["uncertain"] = Value::Bool(true);
                self.store
                    .with_tx(|tx| runs::set_draft_payload(tx, d.id, &payload, now_ms()))
                    .map_err(|e| e.to_string())?;
                return Err(crate::source_actions::UNCERTAIN_MESSAGE.into());
            }
            ref_of_post(&d, &repo, posted.number)
        };
        let now = now_ms();
        self.store
            .with_tx(|tx| {
                runs::close_draft(
                    tx,
                    d.id,
                    DRAFT_POSTED,
                    posted_ref.as_deref(),
                    Some(&who),
                    now,
                )?;
                runs::audit(
                    tx,
                    &runs::Audit {
                        run_id: Some(&run.id),
                        visit_id: d.visit_id,
                        action: "draft-posted",
                        actor: "person",
                        output_ref: posted_ref.as_deref(),
                        detail: Some(json!({"draft": d.id, "kind": d.kind, "by": who})),
                        ..runs::Audit::default()
                    },
                    now,
                )
            })
            .map_err(|e| e.to_string())?;
        Ok(posted_ref)
    }

    /// The step and visit that made draft `id`, for a rerun of it.
    pub fn made_by(&self, id: i64) -> Result<(String, String), String> {
        let (d, run, _) = self.load(id)?;
        let visit_id = d.visit_id.ok_or("this draft was not made by a step")?;
        let step = self
            .store
            .with_tx(|tx| runs::load_visit(tx, visit_id))
            .map_err(|e| e.to_string())?
            .map(|v| v.step)
            .ok_or("the step that made it is gone")?;
        Ok((run.id, step))
    }
}

/// Delete the posted and discarded drafts whose 30 days are up at `now`;
/// answers how many. A draft still waiting is kept.
pub fn purge_drafts(store: &Coordination, now: i64) -> Result<usize, String> {
    store
        .with_tx(|tx| runs::purge_drafts(tx, now))
        .map_err(|e| e.to_string())
}

// ---- the app's forge ------------------------------------------------------------------

/// The forge through the app's trusted sources (each write through its
/// declared endpoint and broker service), and pushes through the app's
/// push path (a scratch repository, the person's git identity and
/// credentials, never forced).
pub struct AppForge {
    pub deps: crate::source_actions::ActionDeps,
}

impl AppForge {
    fn target(&self, project_id: u32, work_dir: &str) -> Result<stack_core::push::Target, String> {
        let (_, root) = self
            .deps
            .projects
            .project_root(project_id)
            .ok_or("the run's project is not open")?;
        stack_core::push::read_target(&root, std::path::Path::new(work_dir))
    }
}

impl Forge for AppForge {
    fn sources(&self) -> Vec<ForgeSource> {
        crate::automation_autopost::app_sources(&self.deps.sources)
    }

    fn push_target(&self, project_id: u32, work_dir: &str) -> Result<PushTarget, String> {
        let t = self.target(project_id, work_dir)?;
        Ok(PushTarget {
            repo: repo_of_url(&t.remote_url),
            branch: t.branch,
            default_branch: t.default_branch,
            remote_name: t.remote_name,
            remote_url: t.remote_url,
        })
    }

    fn review_push(
        &self,
        project_id: u32,
        work_dir: &str,
        message: &str,
    ) -> Result<PushReview, String> {
        let t = self.target(project_id, work_dir)?;
        let r =
            stack_core::push::review(&t, message, &crate::push_review::reviews().scratch_root())?;
        Ok(PushReview {
            base: r.base,
            files: r.files,
            hash: r.hash,
        })
    }

    fn push(
        &self,
        project_id: u32,
        work_dir: &str,
        message: &str,
        reviewed: &str,
        who: Pusher<'_>,
    ) -> Result<String, String> {
        let t = self.target(project_id, work_dir)?;
        if let Some(why) = default_branch_refusal(&t.branch, t.default_branch.as_deref()) {
            return Err(why);
        }
        if let Pusher::Auto(proof) = &who {
            if !proof.allows_push() || !proof.allows_branch(&t.branch) {
                return Err(format!(
                    "the automatic posting does not cover a push of `{}`",
                    t.branch
                ));
            }
        }
        if let Pusher::Person(approve) = who {
            let scratch = crate::push_review::reviews().scratch_root();
            let files = stack_core::push::review(&t, message, &scratch)?.files.len();
            approve(&Action {
                kind: person_gate::grant::ActionKind::PushReview,
                target: &crate::push_review::gate_target(&t),
                content_hash: reviewed,
                description: &crate::push_review::gate_description(
                    "an automation run",
                    &t,
                    files,
                    message,
                ),
            })?;
        }
        let pushed = stack_core::push::push(
            &t,
            message,
            reviewed,
            &crate::push_review::reviews().scratch_root(),
        )?;
        for note in &pushed.notes {
            log::warn!("[automation] after a push: {note}");
        }
        Ok(pushed.commit)
    }

    fn preview(
        &self,
        source_id: &str,
        write: ForgeWrite,
        addressing: &Addressing,
    ) -> Result<WritePreview, String> {
        crate::source_actions::preview_write(
            &self.deps,
            &CallActor::human(),
            source_id,
            write,
            addressing,
        )
    }

    fn post(
        &self,
        source_id: &str,
        write: ForgeWrite,
        addressing: &Addressing,
        who: Poster<'_>,
    ) -> Result<Posted, String> {
        use crate::source_actions::ActionOutcome;
        let done = match who {
            Poster::Person { confirmed } => crate::source_actions::run_write_numbered(
                &self.deps,
                &CallActor::human(),
                source_id,
                write,
                addressing,
                confirmed,
            )?,
            Poster::Auto(proof) => crate::source_actions::run_write_auto(
                &self.deps, proof, source_id, write, addressing,
            )?,
        };
        Ok(Posted {
            number: done.number,
            uncertain: matches!(done.outcome, ActionOutcome::Uncertain { .. }),
        })
    }

    fn checks(&self, source_id: &str, repo: &str, number: u64) -> Option<Checks> {
        let payload = self.deps.sources.view(source_id, "prs").ok()?.payload?;
        let row = payload["items"].as_array()?.iter().find(|row| {
            let same_repo = row["repo"]
                .as_str()
                .is_some_and(|r| r.eq_ignore_ascii_case(repo));
            let same_number = row["number"].as_u64() == Some(number)
                || row["number"].as_str() == Some(number.to_string().as_str());
            same_repo && same_number
        })?;
        Some(checks_of_row(row))
    }
}

/// The checks of a pull request row (`checks: {state, failing}`), each
/// failing check a name or `{name, url}`. A check without a link of its
/// own links to the pull request.
pub fn checks_of_row(row: &Value) -> Checks {
    let pr_url = row["url"].as_str().map(str::to_owned);
    let failing = row["checks"]["failing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| match c {
            Value::String(name) => Some(FailingCheck {
                name: bounded(name, TITLE_MAX),
                url: pr_url.clone(),
            }),
            Value::Object(_) => Some(FailingCheck {
                name: bounded(text(c, "name")?, TITLE_MAX),
                url: text(c, "url").map(str::to_owned).or_else(|| pr_url.clone()),
            }),
            _ => None,
        })
        .take(COMMENTS_MAX)
        .collect();
    Checks {
        state: row["checks"]["state"].as_str().unwrap_or("").to_owned(),
        failing,
    }
}

/// The app's script runner for publishing steps, every other script to
/// `other`.
pub fn app_scripts(app: &tauri::AppHandle, other: Arc<dyn ScriptRunner>) -> Arc<dyn ScriptRunner> {
    use tauri::Manager;
    Arc::new(PublishStep {
        store: app.state::<Coordination>().inner().clone(),
        forge: Arc::new(AppForge {
            deps: app_deps(app),
        }),
        auto_post: None,
        gate: Arc::new(crate::automation_approval::InstalledGate),
        other,
    })
}

fn app_deps(app: &tauri::AppHandle) -> crate::source_actions::ActionDeps {
    use tauri::Manager;
    crate::source_actions::ActionDeps {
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
    }
}

// ---- the window's commands ---------------------------------------------------------

fn with_drafts<T: Send + 'static>(
    app: tauri::AppHandle,
    f: impl FnOnce(&Drafts<'_>, &tauri::AppHandle) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    use tauri::{Emitter, Manager};
    let store = app.state::<Coordination>().inner().clone();
    let forge = AppForge {
        deps: app_deps(&app),
    };
    let drafts = Drafts {
        store: &store,
        forge: &forge,
    };
    let out = f(&drafts, &app);
    let _ = app.emit(crate::automation_engine::AUTOMATION_RUNS_EVENT, ());
    out
}

/// Change a waiting draft's text.
#[tauri::command]
pub async fn automation_draft_edit(
    window: tauri::Window,
    app: tauri::AppHandle,
    id: i64,
    title: Option<String>,
    body: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        with_drafts(app, move |d, _| d.edit(id, title.as_deref(), &body))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Set a waiting draft aside.
#[tauri::command]
pub async fn automation_draft_discard(
    window: tauri::Window,
    app: tauri::AppHandle,
    id: i64,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || with_drafts(app, move |d, _| d.discard(id)))
        .await
        .map_err(|e| e.to_string())?
}

/// What posting a draft would do.
#[tauri::command]
pub async fn automation_draft_preview(
    window: tauri::Window,
    app: tauri::AppHandle,
    id: i64,
) -> Result<DraftPreviewDto, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || with_drafts(app, move |d, _| d.preview(id)))
        .await
        .map_err(|e| e.to_string())?
}

/// Post a draft as the person. A forge write names the digest of the
/// preview the person confirmed; a push is gated: the first answer is the
/// gate's "touch required" for exactly that change, the window has the
/// person approve it, then asks again.
#[tauri::command]
pub async fn automation_draft_post(
    window: tauri::Window,
    app: tauri::AppHandle,
    id: i64,
    digest: Option<String>,
    older_ok: bool,
) -> Result<Option<String>, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        with_drafts(app, move |d, _| {
            d.post(id, digest.as_deref(), older_ok, &|a| {
                crate::touch_gate::require_signed(a, &crate::touch_gate::Requester::Window, false)
                    .map(|_| ())
            })
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Set a waiting draft aside and run the step that made it again.
#[tauri::command]
pub async fn automation_draft_rerun(
    window: tauri::Window,
    app: tauri::AppHandle,
    id: i64,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        with_drafts(app, move |d, app| {
            use tauri::Manager;
            let (run_id, step) = d.made_by(id)?;
            let engine = app.state::<crate::automation_engine::Engine>();
            let run = engine.run(&run_id).map_err(String::from)?;
            engine
                .act(
                    &run_id,
                    run.revision,
                    crate::automation_engine::RunAction::Rerun { step },
                )
                .map_err(String::from)?;
            // The rerun's visit replaces what this one left; set it aside
            // now so it cannot be posted beside the new one.
            if d.open(id).is_ok() {
                d.discard(id)?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_url_names_its_repository() {
        for (url, repo) in [
            ("https://github.com/acme/app.git", Some("acme/app")),
            ("https://github.com/acme/app", Some("acme/app")),
            ("git@github.com:acme/app.git", Some("acme/app")),
            ("ssh://git@forge.lan:2222/acme/app.git", Some("acme/app")),
            ("https://forge.lan/group/sub/app.git", Some("sub/app")),
            ("https://github.com/", None),
            ("/srv/git/app.git", None),
        ] {
            assert_eq!(repo_of_url(url).as_deref(), repo, "{url}");
        }
    }

    #[test]
    fn a_pull_request_rows_failing_checks_carry_their_names_and_links() {
        let row = serde_json::json!({
            "url": "https://forge.example/acme/app/pull/7",
            "checks": {"state": "failing", "failing": ["lint", {"name": "build", "url": "https://ci.example/1"}, 3]},
        });
        let c = checks_of_row(&row);
        assert_eq!(c.state, "failing");
        assert_eq!(
            c.failing,
            vec![
                FailingCheck {
                    name: "lint".into(),
                    url: Some("https://forge.example/acme/app/pull/7".into())
                },
                FailingCheck {
                    name: "build".into(),
                    url: Some("https://ci.example/1".into())
                },
            ]
        );
        assert_eq!(checks_of_row(&serde_json::json!({})).state, "");
    }

    #[test]
    fn a_pull_request_key_names_its_repository_and_number() {
        assert_eq!(
            pr_of_key("github:acme/app:42"),
            Some(("acme/app".into(), 42))
        );
        assert_eq!(
            pr_of_key("github:acme/app:#42"),
            Some(("acme/app".into(), 42))
        );
        assert_eq!(pr_of_key("forge:acme/app:!3"), Some(("acme/app".into(), 3)));
        assert_eq!(pr_of_key("github:acme/app:##4"), None);
        assert_eq!(pr_of_key("github:acme/app:0"), None);
        assert_eq!(pr_of_key("github:acme:42"), None);
        assert_eq!(pr_of_key("W-1"), None);
    }

    /// A push to the remote's default branch is refused whoever asks; any
    /// other branch is not, and a remote that names no default refuses
    /// nothing here (the push itself refuses then).
    #[test]
    fn a_push_to_the_default_branch_is_refused() {
        assert!(default_branch_refusal("main", Some("main")).is_some());
        assert!(default_branch_refusal("automation/w-1", Some("main")).is_none());
        assert!(default_branch_refusal("main", None).is_none());
    }
}
