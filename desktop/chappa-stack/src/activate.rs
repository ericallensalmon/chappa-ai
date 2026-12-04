//! Activate in one confirm, and the checkout plan that takes an item's real
//! branches.
//!
//! **Which branch.** For each repo of the stack, the item's branch comes
//! from, in order: the head branch of its pull requests in that repo (the
//! newest open one first), the branches the item's source lists for it, and
//! only then the stack's naming pattern. The app sends what it knows with
//! every call on a Work row: the owner's row (`target.item`, with its `prs`
//! and `branches`) and the pull requests the PRs view joins to the item
//! (`target.prs`, with their `sourceBranch`, `state` and `lastTouchedUtc`).
//! All of it is untrusted: every branch name is checked against git's rules
//! before it is used, and nothing from it reaches a shell.
//!
//! **Which repo.** A pull request names its repo the forge's way
//! (`org/ShopNextGeneration`), a stack by its clone's folder (`shop`). A
//! clone answers to the names its remotes give it (`git remote -v`, https
//! and ssh forms, any case), to the `work.repos.<name>.remote` override, and
//! to the names listed in `work.repos.<name>.aliases`. The plan says which
//! name matched.
//!
//! **A branch already checked out elsewhere.** git refuses a second
//! worktree of a branch. When another worktree of the clone has it
//! (`git worktree list --porcelain`), the plan offers to use that worktree
//! where it is (recorded in the item like a checkout the app made, and never
//! removed by an archive) or to move it into the item folder; a worktree
//! with uncommitted changes can only be used, never moved, and nothing is
//! ever reset, stashed or discarded. A branch checked out in the shared
//! clone itself cannot be taken over.
//!
//! **One confirm.** Activate shows every step before anything runs: create
//! the item folder (on a tracker's row that has none yet), check out or
//! take over each repo with a branch or pull request, save the state of the
//! item the slot leaves, bind the slot, and Up. The steps run in that order
//! as one job, which stops at the first failure and says what is left.
//!
//! The app asks for the confirm first (`preview: true` on the action): the
//! call carries the row's data, and the answer is the question with the
//! choices it needs (which branch when a repo has several, use or move a
//! worktree). The confirmed call is planned again, checked against the
//! fingerprint of what was shown, and only then accepted.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

use stack_core::definition::ANY_SOURCE;
use stack_core::intent::ActiveRecord;
use stack_core::workspace::{
    classify_remote, is_valid_branch, item_dir_name, override_hosts, same_dir, ItemRecord, ItemRef,
    ItemRepo, WorktreeEntry,
};

use crate::project::Loaded;
use crate::records::JobWork;
use crate::workspaces::{
    activation, add_repo_confirm, clone_dir, fingerprint, job, last_up_item, parse_target_item,
    pattern_branch, planned_checkout, refused, Accepted, Checkout, CheckoutHow, Git, WorkInputs,
    ADD_REPO_PREFIX,
};

/// The longest list of pull requests or branches read from a call.
const LINKS_CAP: usize = 100;
/// The input naming the branch of a repo, `branch:<repo>`.
pub const BRANCH_INPUT: &str = "branch:";
/// The input choosing what happens to a worktree that has the branch.
pub const WORKTREE_INPUT: &str = "worktree:";
pub const USE: &str = "use";
pub const MOVE: &str = "move";

// ------------------------------------------------------------ repo names

/// One name a clone answers to in pull requests and the source's branches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoName {
    /// `None` for an alias: it matches on any forge.
    pub forge: Option<String>,
    pub name: String,
    /// How the name was found: `remote origin`, `declared remote`, `alias`.
    pub how: String,
}

impl RepoName {
    pub fn matches(&self, forge: &str, repo: &str) -> bool {
        self.forge
            .as_deref()
            .is_none_or(|f| f.eq_ignore_ascii_case(forge))
            && self.name.eq_ignore_ascii_case(repo)
    }

    /// "owner/api (remote origin)".
    pub fn shown(&self) -> String {
        format!("{} ({})", self.name, self.how)
    }
}

/// The names `repo` answers to: the `work.repos` remote override, every
/// remote of its clone (origin first, as git lists them), then its declared
/// aliases. A remote git cannot be asked about leaves the others.
pub fn repo_names(git: &Git<'_>, loaded: &Loaded, repo: &str) -> Vec<RepoName> {
    let work = loaded.stack.work_def();
    let hosts = override_hosts(work.repos.values().filter_map(|r| r.remote.clone()));
    let mut out: Vec<RepoName> = Vec::new();
    let push = |n: RepoName, out: &mut Vec<RepoName>| {
        if !out.iter().any(|o| {
            o.forge.as_deref().map(str::to_ascii_lowercase)
                == n.forge.as_deref().map(str::to_ascii_lowercase)
                && o.name.eq_ignore_ascii_case(&n.name)
        }) {
            out.push(n);
        }
    };
    let declared = work.repos.get(repo);
    if let Some(id) = declared
        .and_then(|o| o.remote.as_deref())
        .and_then(|url| classify_remote(url, &hosts))
    {
        push(
            RepoName {
                forge: Some(id.forge),
                name: id.repo,
                how: "declared remote".into(),
            },
            &mut out,
        );
    }
    if let Some(clone) = clone_dir(loaded, repo) {
        let mut remotes = git.remotes(&clone).unwrap_or_default();
        // origin first, whatever order git keeps them in.
        remotes.sort_by_key(|(n, _)| n != "origin");
        for (remote, url) in remotes {
            if let Some(id) = classify_remote(&url, &hosts) {
                push(
                    RepoName {
                        forge: Some(id.forge),
                        name: id.repo,
                        how: format!("remote {remote}"),
                    },
                    &mut out,
                );
            }
        }
    }
    for alias in declared.map(|o| o.aliases.clone()).unwrap_or_default() {
        if stack_core::definition::alias_problem(&alias).is_none() {
            push(
                RepoName {
                    forge: None,
                    name: alias,
                    how: "alias".into(),
                },
                &mut out,
            );
        }
    }
    out
}

/// The first of `names` that names `{forge, repo}`.
pub fn matching<'a>(names: &'a [RepoName], forge: &str, repo: &str) -> Option<&'a RepoName> {
    names.iter().find(|n| n.matches(forge, repo))
}

// ------------------------------------------------- what the call carries

/// A pull request of the item, as the call carried it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedPr {
    pub forge: String,
    pub repo: String,
    /// As the forge shows it (`#12`, `!345`, or a bare number).
    pub number: String,
    /// Its head branch, when known and a usable branch name.
    pub branch: Option<String>,
    /// `open`, `draft`, `merged`, `closed`, or unknown.
    pub state: Option<String>,
    pub updated: Option<String>,
}

impl LinkedPr {
    /// "PR #12", "PR !345".
    pub fn shown(&self) -> String {
        if self.number.starts_with(['#', '!']) {
            format!("PR {}", self.number)
        } else {
            format!("PR #{}", self.number)
        }
    }

    fn id(&self) -> (String, String, String) {
        (
            self.forge.to_ascii_lowercase(),
            self.repo.to_ascii_lowercase(),
            self.number.trim_start_matches(['#', '!']).to_string(),
        )
    }

    /// Whether its branch may still be worked on: not merged or closed.
    fn live(&self) -> bool {
        !matches!(self.state.as_deref(), Some("merged" | "closed"))
    }
}

/// A branch the item's source lists for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedBranch {
    pub forge: String,
    pub repo: String,
    pub branch: String,
}

/// The item's pull requests and branches, from a call's target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemLinks {
    pub prs: Vec<LinkedPr>,
    pub branches: Vec<LinkedBranch>,
}

fn text(v: &Value, name: &str, cap: usize) -> Option<String> {
    v.get(name)
        .and_then(Value::as_str)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && s.chars().count() <= cap && !s.chars().any(char::is_control))
        .map(str::to_string)
}

fn branch_of(v: &Value, name: &str) -> Option<String> {
    text(v, name, 256)
        .map(|b| {
            b.strip_prefix("refs/heads/")
                .map(str::to_string)
                .unwrap_or(b)
        })
        .filter(|b| is_valid_branch(b))
}

fn pr_of(p: &Value) -> Option<LinkedPr> {
    let number = match p.get("number") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return None,
    };
    if number.is_empty() || number.len() > 40 || number.chars().any(char::is_control) {
        return None;
    }
    Some(LinkedPr {
        forge: text(p, "forge", 40)?,
        repo: text(p, "repo", 200)?,
        number,
        branch: branch_of(p, "sourceBranch"),
        state: text(p, "state", 20)
            .or_else(|| text(p, "status", 20))
            .map(|s| s.to_ascii_lowercase()),
        updated: text(p, "lastTouchedUtc", 40).or_else(|| text(p, "created", 40)),
    })
}

/// What a call's target says about the item's pull requests and branches:
/// `target.item.prs`, `target.prs` (the app's joined PR rows, which know
/// head branches and states), and `target.item.branches`. One PR named in
/// both is one entry, each field from whichever has it. Entries that do not
/// read are skipped; at most 100 of each are read.
pub fn item_links(target: &Value) -> ItemLinks {
    let list = |v: Option<&Value>| -> Vec<Value> {
        v.and_then(Value::as_array)
            .map(|a| a.iter().take(LINKS_CAP).cloned().collect())
            .unwrap_or_default()
    };
    let item = target.get("item").filter(|i| i.is_object());
    let mut prs: Vec<LinkedPr> = Vec::new();
    for p in list(item.and_then(|i| i.get("prs")))
        .iter()
        .chain(list(target.get("prs")).iter())
        .filter_map(pr_of)
    {
        match prs.iter_mut().find(|q| q.id() == p.id()) {
            Some(q) => {
                q.branch = q.branch.take().or(p.branch);
                q.state = p.state.or(q.state.take());
                q.updated = p.updated.or(q.updated.take());
            }
            None => prs.push(p),
        }
    }
    let branches = list(item.and_then(|i| i.get("branches")))
        .iter()
        .filter_map(|b| {
            Some(LinkedBranch {
                forge: text(b, "forge", 40)?,
                repo: text(b, "repo", 200)?,
                branch: branch_of(b, "branch")?,
            })
        })
        .collect();
    ItemLinks { prs, branches }
}

// ------------------------------------------------------------ candidates

/// One branch the item has in a repo, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub branch: String,
    /// "from PR #12", "from draft PR #3", "known branch".
    pub origin: String,
    /// The name of the repo that matched ("owner/api (remote origin)").
    pub matched: String,
}

/// The branches `links` gives the repo `names` names, best first: the head
/// branches of its live pull requests (open before draft, newest first),
/// then the source's known branches. Each branch once.
pub fn candidates(names: &[RepoName], links: &ItemLinks) -> Vec<Candidate> {
    let mut prs: Vec<(&LinkedPr, &RepoName)> = links
        .prs
        .iter()
        .filter(|p| p.live() && p.branch.is_some())
        .filter_map(|p| matching(names, &p.forge, &p.repo).map(|n| (p, n)))
        .collect();
    let number =
        |p: &LinkedPr| -> u64 { p.number.trim_start_matches(['#', '!']).parse().unwrap_or(0) };
    prs.sort_by(|(a, _), (b, _)| {
        let draft = |p: &LinkedPr| p.state.as_deref() == Some("draft");
        draft(a)
            .cmp(&draft(b))
            .then_with(|| b.updated.cmp(&a.updated))
            .then_with(|| number(b).cmp(&number(a)))
    });
    let mut out: Vec<Candidate> = Vec::new();
    for (p, n) in prs {
        let branch = p.branch.clone().expect("filtered");
        if out.iter().any(|c| c.branch == branch) {
            continue;
        }
        let draft = if p.state.as_deref() == Some("draft") {
            "draft "
        } else {
            ""
        };
        out.push(Candidate {
            branch,
            origin: format!("from {draft}{}", p.shown()),
            matched: n.shown(),
        });
    }
    for b in &links.branches {
        let Some(n) = matching(names, &b.forge, &b.repo) else {
            continue;
        };
        if out.iter().any(|c| c.branch == b.branch) {
            continue;
        }
        out.push(Candidate {
            branch: b.branch.clone(),
            origin: "known branch".into(),
            matched: n.shown(),
        });
    }
    out
}

// --------------------------------------------------------- the repo step

/// The worktree of `clone` that has `branch` checked out, if any.
pub fn checked_out_at(
    git: &Git<'_>,
    clone: &Path,
    branch: &str,
) -> Result<Option<WorktreeEntry>, String> {
    Ok(git
        .worktree_list(clone)?
        .into_iter()
        .find(|e| e.branch.as_deref() == Some(branch)))
}

/// A worktree that already has a candidate branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elsewhere {
    pub path: PathBuf,
    pub dirty: u32,
    /// Why it cannot be taken over at all (the clone's own working tree,
    /// a folder that is gone, not a worktree of this clone).
    pub blocked: Option<String>,
    /// Why it can be used but not moved (uncommitted changes, locked).
    pub stays: Option<String>,
}

/// One repo of the plan: its candidates (the first is the default), and
/// per candidate branch the worktree that already has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoStep {
    pub repo: String,
    pub candidates: Vec<Candidate>,
    pub elsewhere: IndexMap<String, Elsewhere>,
}

/// Where each candidate branch of `repo` is checked out already, asked live.
pub fn repo_step(
    git: &Git<'_>,
    loaded: &Loaded,
    repo: &str,
    candidates: Vec<Candidate>,
) -> RepoStep {
    let mut elsewhere = IndexMap::new();
    if let Some(clone) = clone_dir(loaded, repo) {
        let list = git.worktree_list(&clone).unwrap_or_default();
        for c in &candidates {
            let Some(e) = list
                .iter()
                .find(|e| e.branch.as_deref() == Some(c.branch.as_str()))
            else {
                continue;
            };
            let mut found = Elsewhere {
                path: e.path.clone(),
                dirty: 0,
                blocked: None,
                stays: None,
            };
            if same_dir(&e.path, &clone) {
                found.blocked = Some(format!(
                    "`{}` is checked out in the shared clone itself ({}); switch the clone to another branch first",
                    c.branch,
                    clone.display()
                ));
            } else if e.prunable || !e.path.is_dir() {
                found.blocked = Some(format!(
                    "`{}` is registered to a worktree that is gone ({}); `git worktree prune` in {} forgets it",
                    c.branch,
                    e.path.display(),
                    clone.display()
                ));
            } else if let Err(why) = stack_core::git::common_dir(&clone)
                .ok_or_else(|| "the clone has no git folder".to_string())
                .and_then(|common| stack_core::git::check_worktree_link(&e.path, &[common]))
            {
                found.blocked = Some(why);
            } else {
                match git.uncommitted(&e.path) {
                    Ok(0) => {}
                    Ok(n) => {
                        found.dirty = n;
                        found.stays = Some(format!(
                            "{n} uncommitted change{}",
                            if n == 1 { "" } else { "s" }
                        ));
                    }
                    Err(why) => found.blocked = Some(why),
                }
                if found.stays.is_none() && e.locked {
                    found.stays = Some("locked".into());
                }
            }
            elsewhere.insert(c.branch.clone(), found);
        }
    }
    RepoStep {
        repo: repo.to_string(),
        candidates,
        elsewhere,
    }
}

/// A name usable in an input (`[A-Za-z0-9._:/-]`).
fn input_part(repo: &str) -> String {
    repo.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl RepoStep {
    fn branch_input(&self) -> String {
        format!("{BRANCH_INPUT}{}", input_part(&self.repo))
    }

    fn worktree_input(&self) -> String {
        format!("{WORKTREE_INPUT}{}", input_part(&self.repo))
    }

    /// Whether moving is a choice for any candidate (a clean worktree that
    /// has it), so the dialog asks.
    fn asks_move(&self) -> bool {
        self.elsewhere
            .values()
            .any(|e| e.blocked.is_none() && e.stays.is_none())
    }

    /// The confirm's line for this repo.
    pub fn line(&self) -> String {
        let one = |c: &Candidate| -> String {
            let mut s = format!("`{}` ({})", c.branch, c.origin);
            if let Some(e) = self.elsewhere.get(&c.branch) {
                s.push_str(&match (&e.blocked, &e.stays) {
                    (Some(why), _) => format!(", cannot be checked out: {why}"),
                    (None, Some(why)) => format!(
                        ", already checked out at {} ({why}): used where it is",
                        e.path.display()
                    ),
                    (None, None) => format!(
                        ", already checked out at {}: used where it is, or moved here",
                        e.path.display()
                    ),
                });
            }
            s
        };
        let matched = &self.candidates[0].matched;
        if self.candidates.len() == 1 {
            format!(
                "{}: check out {}; matched {matched}",
                self.repo,
                one(&self.candidates[0])
            )
        } else {
            format!(
                "{}: check out one of {} (chosen below, the first by default); matched {matched}",
                self.repo,
                self.candidates
                    .iter()
                    .map(one)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }

    /// The dialog inputs this repo needs: the branch when there are several,
    /// use-or-move when a clean worktree already has one.
    pub fn inputs(&self) -> Vec<Value> {
        let mut out = Vec::new();
        if self.candidates.len() > 1 {
            out.push(json!({
                "name": self.branch_input(),
                "label": format!("{} branch", self.repo),
                "kind": "choice",
                "required": true,
                "default": self.candidates[0].branch,
                "options": self.candidates.iter().map(|c| json!({
                    "value": c.branch,
                    "label": format!("{} ({})", c.branch, c.origin),
                })).collect::<Vec<_>>(),
            }));
        }
        if self.asks_move() {
            out.push(json!({
                "name": self.worktree_input(),
                "label": format!("{}: the worktree that has the branch", self.repo),
                "kind": "choice",
                "required": true,
                "default": USE,
                "options": [
                    { "value": USE, "label": "Use the worktree where it is" },
                    { "value": MOVE, "label": "Move it into the item folder" },
                ],
            }));
        }
        out
    }

    /// Any candidate that cannot be checked out at all, as the reason.
    pub fn blocked(&self, branch: &str) -> Option<&str> {
        self.elsewhere
            .get(branch)
            .and_then(|e| e.blocked.as_deref())
    }

    /// The checkout the person chose (`params`), checked against what was
    /// offered: a branch that was not a candidate, or `move` for a worktree
    /// that may only be used, is refused.
    pub fn chosen(&self, params: &Value) -> Result<Checkout, String> {
        let pick = params.get(self.branch_input()).and_then(Value::as_str);
        let c = match pick {
            None => &self.candidates[0],
            Some(b) => self
                .candidates
                .iter()
                .find(|c| c.branch == b)
                .ok_or_else(|| format!("`{b}` is not a branch offered for {}", self.repo))?,
        };
        if let Some(why) = self.blocked(&c.branch) {
            return Err(format!("{}: {why}", self.repo));
        }
        let mode = params.get(self.worktree_input()).and_then(Value::as_str);
        let how = match (self.elsewhere.get(&c.branch), mode) {
            (None, _) => CheckoutHow::Existing,
            (Some(e), None | Some(USE)) => CheckoutHow::Adopt {
                path: e.path.clone(),
            },
            (Some(e), Some(MOVE)) => {
                if let Some(why) = &e.stays {
                    return Err(format!(
                        "{}: the worktree at {} is {why}, so it can only be used where it is, never moved",
                        self.repo,
                        e.path.display()
                    ));
                }
                CheckoutHow::Move {
                    from: e.path.clone(),
                }
            }
            (Some(_), Some(other)) => {
                return Err(format!("{}: `{other}` is neither use nor move", self.repo))
            }
        };
        Ok(Checkout {
            repo: self.repo.clone(),
            branch: c.branch.clone(),
            how,
            origin: Some(c.origin.clone()),
        })
    }
}

/// The repos of the stack `rec` (or a new item) has no worktree for, each
/// with the branches `links` gives it; repos without any are left out.
pub fn plan_repos(
    git: &Git<'_>,
    loaded: &Loaded,
    has: &dyn Fn(&str) -> bool,
    links: &ItemLinks,
) -> Vec<RepoStep> {
    let mut out = Vec::new();
    for repo in loaded.stack.repos().keys() {
        if has(repo) {
            continue;
        }
        let names = repo_names(git, loaded, repo);
        let found = candidates(&names, links);
        if found.is_empty() {
            continue;
        }
        out.push(repo_step(git, loaded, repo, found));
    }
    out
}

// ------------------------------------------------------------- the job

/// The record of an item that does not have a folder yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewItem {
    pub source: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<stack_core::workspace::ItemStatus>,
}

/// What one Activate does, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivateOp {
    /// The item folder's name.
    pub item: String,
    /// Create the folder and its record first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<NewItem>,
    pub checkouts: Vec<Checkout>,
    /// Save the stack state of the item the slot leaves, after the
    /// checkouts and before the binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save: Option<crate::states::SaveSpec>,
    /// Who asked, for the binding's record.
    pub actor: String,
}

impl ActivateOp {
    /// Every step's name, in order, for "what is left".
    pub fn steps(&self, slot: u32) -> Vec<String> {
        let mut out = Vec::new();
        if self.create.is_some() {
            out.push(format!("create the workspace {}", self.item));
        }
        for c in &self.checkouts {
            out.push(format!("{}: {}", c.repo, add_repo_confirm(c)));
        }
        if let Some(s) = &self.save {
            out.push(format!("save the stack state of {}", s.item));
        }
        out.push(format!("bind slot {slot} to {}", self.item));
        out.push("Up".into());
        out
    }
}

/// The git half of an Activate: create the folder, then each checkout, in
/// order, stopping at the first failure with what is left.
pub fn run_git(
    world: &crate::world::World,
    loaded: &Loaded,
    op: &ActivateOp,
    say: &mut dyn FnMut(&str),
) -> Result<(), (i32, String)> {
    let git = Git::new(&*world.git_cli, loaded);
    let now = world.clock.now_utc();
    let work_dir = loaded.work_dir();
    let dir = ItemRecord::dir(&work_dir, &op.item);
    let steps = op.steps(loaded.slot);
    let left = |done: usize| -> String { format!("not done: {}", steps[done..].join("; ")) };
    let mut done = 0;
    if let Some(n) = &op.create {
        match ItemRecord::load(&dir) {
            Ok(Some(rec)) if rec.item_ref.source == n.source && rec.item_ref.key == n.key => {
                say(&format!("· {} exists already", dir.display()));
            }
            Ok(Some(rec)) => {
                return Err((
                    2,
                    format!(
                        "the folder {} belongs to {}:{}; nothing was created ({})",
                        op.item,
                        rec.item_ref.source,
                        rec.item_ref.key,
                        left(0)
                    ),
                ))
            }
            Ok(None) => {
                let mut rec = ItemRecord::new(
                    ItemRef {
                        source: n.source.clone(),
                        key: n.key.clone(),
                    },
                    &op.item,
                    &now,
                );
                rec.title = n.title.clone();
                rec.url = n.url.clone();
                rec.status = n.status.clone();
                fs::create_dir_all(&dir)
                    .map_err(|e| e.to_string())
                    .and_then(|_| rec.save(&dir))
                    .map_err(|e| {
                        (
                            1,
                            format!("cannot create {}: {e} ({})", dir.display(), left(0)),
                        )
                    })?;
                say(&format!("✓ created {}", dir.display()));
            }
            Err(e) => return Err((2, format!("{e} ({})", left(0)))),
        }
        done += 1;
    }
    let mut rec = ItemRecord::load(&dir)
        .map_err(|e| (2, e))?
        .ok_or_else(|| (2, format!("no workspace {} ({})", op.item, left(done))))?;
    for c in &op.checkouts {
        if rec.repos.contains_key(&c.repo) {
            say(&format!("· {}: already has a worktree", c.repo));
            done += 1;
            continue;
        }
        if let Err(e) = crate::workspaces::add_worktree(&git, loaded, &dir, &mut rec, c, &now, say)
        {
            say(&format!("✗ {}: {e}", c.repo));
            return Err((
                1,
                format!("{}: {e}; stopped there ({})", c.repo, left(done)),
            ));
        }
        done += 1;
    }
    Ok(())
}

/// Record the slot as bound to the item before its Up: should the Up fail,
/// the binding says what the slot works on and the Environment shows it as
/// without Up, which is what is left.
pub fn bind_first(loaded: &Loaded, op: &ActivateOp, now: &str) -> Result<(), String> {
    let gate = loaded.gate()?;
    let mut active = ActiveRecord::load(&gate).map_err(|e| e.to_string())?;
    active.set_without_up(loaded.slot, &op.item, &loaded.instance_id(), now, &op.actor);
    active.save(&gate).map_err(|e| e.to_string())
}

// ------------------------------------------------------------ the calls

/// The answer to a preview call: the confirm, its params, its inputs.
pub fn preview_reply(confirm: String, params: Value, inputs: Vec<Value>) -> Accepted {
    let mut v = json!({ "confirm": confirm, "params": params });
    if !inputs.is_empty() {
        v["inputs"] = Value::Array(inputs);
    }
    Accepted::Preview(v)
}

/// The numbered list of an Activate's steps, then the closing note.
fn numbered(head: &str, steps: &[String]) -> String {
    let mut out = format!("{head}\n");
    for (i, s) in steps.iter().enumerate() {
        out.push_str(&format!("{}. {s}\n", i + 1));
    }
    out.push_str("It stops at the first step that fails and says what is left.");
    out
}

/// What an Activate with checkouts would do, as its confirm and its parts.
struct Planned {
    confirm: String,
    inputs: Vec<Value>,
    steps: Vec<RepoStep>,
    save: Option<crate::states::SaveSpec>,
}

/// Plan an Activate of `rec` (which may be a record not saved yet) whose
/// repos `steps` are checked out first.
#[allow(clippy::too_many_arguments)]
fn plan_activate(
    inp: &WorkInputs<'_, '_>,
    obs: &stack_core::runner::Observation,
    rec: &ItemRecord,
    create: bool,
    steps: Vec<RepoStep>,
    no_save: bool,
) -> Result<Planned, (u16, &'static str, String)> {
    let loaded = inp.loaded;
    // What Up builds, read off the record as it will be once checked out.
    let mut after = rec.clone();
    for s in &steps {
        let c = &s.candidates[0];
        after.repos.insert(
            s.repo.clone(),
            ItemRepo {
                branch: c.branch.clone(),
                path: PathBuf::new(),
                c8: String::new(),
                base: String::new(),
                created_utc: String::new(),
                origin: None,
                adopted: false,
            },
        );
    }
    for s in &steps {
        if let Some(why) = s.blocked(&s.candidates[0].branch) {
            if s.candidates.len() == 1 {
                return Err((409, "blocked", format!("{}: {why}", s.repo)));
            }
        }
    }
    let (_, up) = activation(loaded, inp.runner, obs, &after);
    let up = up
        .split_once(": ")
        .map(|(_, rest)| rest.to_string())
        .unwrap_or(up);
    let prev = last_up_item(loaded, obs)
        .filter(|p| *p != rec.key)
        .map(str::to_string);
    let mut lines = Vec::new();
    if create {
        lines.push(format!(
            "Create the workspace {}",
            loaded.work_dir().join(&rec.key).display()
        ));
    }
    lines.extend(steps.iter().map(RepoStep::line));
    let save = match &prev {
        Some(p) if !no_save => {
            lines.push(format!(
                "Save the stack state of {p} (if that fails, nothing after it runs)"
            ));
            Some(crate::states::SaveSpec {
                item: p.clone(),
                reason: stack_core::states::SaveReason::BeforeRebind,
                skip_in_volume: false,
            })
        }
        Some(p) => {
            lines.push(format!("(the stack state of {p} is not saved first)"));
            None
        }
        None => None,
    };
    lines.push(format!("Bind slot {} to {}", loaded.slot, rec.item_ref.key));
    // On a stopped stack the activation starts nothing: said plainly.
    if crate::workspaces::stays_stopped(obs, None) {
        lines.push(format!(
            "Record what runs from it: {up} {}",
            crate::workspaces::STAYS_STOPPED
        ));
    } else {
        lines.push(format!("Up: {up}"));
    }
    let confirm = numbered(
        &format!(
            "Activate {} in slot {}, in this order:",
            rec.item_ref.key, loaded.slot
        ),
        &lines,
    );
    let inputs = steps.iter().flat_map(RepoStep::inputs).collect();
    Ok(Planned {
        confirm,
        inputs,
        steps,
        save,
    })
}

/// `activate` / `activate-no-save` on an item that has a workspace: with
/// checkouts to make, the one-confirm plan; without, `None` (the plain
/// activation of the worktrees it has).
#[allow(clippy::too_many_arguments)]
pub fn activate_item(
    world: &crate::world::World,
    inp: &WorkInputs<'_, '_>,
    obs: &stack_core::runner::Observation,
    rec: &ItemRecord,
    target: &Value,
    params: &Value,
    id: &str,
    no_save: bool,
    preview: bool,
    confirmed: bool,
    actor: &str,
) -> Option<Accepted> {
    let git = Git::new(&*world.git_cli, inp.loaded);
    let links = item_links(target);
    let steps = plan_repos(&git, inp.loaded, &|r| rec.repos.contains_key(r), &links);
    if steps.is_empty() {
        return None;
    }
    Some(finish(
        inp, obs, rec, None, steps, id, no_save, preview, confirmed, params, actor,
    ))
}

/// `activate` from a tracker's row with no workspace yet: the folder is
/// the plan's first step.
#[allow(clippy::too_many_arguments)]
pub fn activate_new(
    world: &crate::world::World,
    inp: &WorkInputs<'_, '_>,
    target: &Value,
    params: &Value,
    id: &str,
    no_save: bool,
    preview: bool,
    confirmed: bool,
    actor: &str,
) -> Accepted {
    if target.get("view").and_then(Value::as_str) != Some("work") {
        return refused(
            404,
            "unknown-target",
            "Activate is offered on Work rows only",
        );
    }
    let t = match parse_target_item(target) {
        Ok(t) => t,
        Err(e) => return refused(400, "bad-item", e),
    };
    let work = inp.loaded.stack.work_def();
    if !work
        .sources
        .iter()
        .any(|s| s == ANY_SOURCE || *s == t.source)
    {
        return refused(
            409,
            "not-offered",
            format!("Activate is not offered on rows of `{}`", t.source),
        );
    }
    let key = match item_dir_name(&t.key) {
        Ok(k) => k,
        Err(e) => return refused(400, "bad-item", e),
    };
    let work_dir = inp.loaded.work_dir();
    if ItemRecord::archived_dir(&work_dir, &key).exists() {
        return refused(
            409,
            "archived",
            format!("{key} is archived; restore it from the Archived panel"),
        );
    }
    match ItemRecord::load(&ItemRecord::dir(&work_dir, &key)) {
        Ok(None) => {}
        Ok(Some(rec)) => {
            return refused(
                409,
                "conflict",
                format!(
                    "the folder {key} belongs to {}:{}; nothing was created",
                    rec.item_ref.source, rec.item_ref.key
                ),
            )
        }
        Err(e) => return refused(500, "workspace", e),
    }
    let Some(obs) = inp.obs else {
        return refused(409, "observe", "cannot look at the stack now");
    };
    let mut rec = ItemRecord::new(
        ItemRef {
            source: t.source.clone(),
            key: t.key.clone(),
        },
        &key,
        inp.now_utc,
    );
    rec.title = t.title.clone();
    rec.url = t.url.clone();
    rec.status = t.status.clone();
    let git = Git::new(&*world.git_cli, inp.loaded);
    let steps = plan_repos(&git, inp.loaded, &|_| false, &item_links(target));
    if steps.is_empty() {
        return refused(
            409,
            "nothing-to-activate",
            format!(
                "{} has no branch or pull request in any repo of stack {}; use Start work, then add a repo",
                t.key, inp.loaded.stack_name
            ),
        );
    }
    let create = NewItem {
        source: t.source,
        key: t.key,
        title: t.title,
        url: t.url,
        status: t.status,
    };
    finish(
        inp,
        obs,
        &rec,
        Some(create),
        steps,
        id,
        no_save,
        preview,
        confirmed,
        params,
        actor,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish(
    inp: &WorkInputs<'_, '_>,
    obs: &stack_core::runner::Observation,
    rec: &ItemRecord,
    create: Option<NewItem>,
    steps: Vec<RepoStep>,
    id: &str,
    no_save: bool,
    preview: bool,
    confirmed: bool,
    params: &Value,
    actor: &str,
) -> Accepted {
    if no_save
        && last_up_item(inp.loaded, obs)
            .filter(|p| *p != rec.key)
            .is_none()
    {
        return refused(
            409,
            "not-offered",
            "no other item has the slot, so there is nothing to save",
        );
    }
    let planned = match plan_activate(inp, obs, rec, create.is_some(), steps, no_save) {
        Ok(p) => p,
        Err((status, kind, why)) => return refused(status, kind, why),
    };
    let fp = fingerprint(&obs.state.fingerprint(), &planned.confirm);
    if preview {
        return preview_reply(
            planned.confirm,
            json!({ "fingerprint": fp }),
            planned.inputs,
        );
    }
    if !confirmed {
        return refused(
            409,
            "confirmation-required",
            "a mutating action must be confirmed",
        );
    }
    if params.get("fingerprint").and_then(Value::as_str) != Some(fp.as_str()) {
        return refused(
            409,
            "stale-plan",
            format!(
                "the stack, the item or its branches changed since this was shown; what would run now is: {}",
                planned.confirm
            ),
        );
    }
    let mut checkouts = Vec::new();
    for s in &planned.steps {
        match s.chosen(params) {
            Ok(c) => checkouts.push(c),
            Err(why) => return refused(409, "bad-choice", why),
        }
    }
    let op = ActivateOp {
        item: rec.key.clone(),
        create,
        checkouts,
        save: planned.save,
        actor: actor.to_string(),
    };
    job(
        id,
        &rec.key,
        "Activate",
        planned.confirm,
        JobWork::Activate { op: Box::new(op) },
    )
}

/// `add-repo:<repo>` when the call carries the item's branches: the real
/// branch (and the worktree that may have it) instead of the pattern's.
/// `None` when the item has no branch or pull request in that repo: the
/// pattern's checkout, as before.
#[allow(clippy::too_many_arguments)]
pub fn add_repo(
    world: &crate::world::World,
    inp: &WorkInputs<'_, '_>,
    rec: &ItemRecord,
    repo: &str,
    target: &Value,
    params: &Value,
    preview: bool,
    confirmed: bool,
) -> Option<Accepted> {
    let git = Git::new(&*world.git_cli, inp.loaded);
    let names = repo_names(&git, inp.loaded, repo);
    let found = candidates(&names, &item_links(target));
    if found.is_empty() {
        if preview {
            // The pattern's checkout, with the params the list carried.
            let c = planned_checkout(inp.loaded, inp.facts, rec, repo)?;
            let expect = match c.how {
                CheckoutHow::Create { .. } => "new",
                _ => "existing",
            };
            let mut confirm = add_repo_confirm(&c);
            if let Ok(b) = pattern_branch(inp.loaded, rec) {
                if b == c.branch {
                    confirm.push_str(
                        " (new from pattern: the item has no branch or pull request there)",
                    );
                }
            }
            return Some(preview_reply(
                confirm,
                json!({ "repo": repo, "expect": expect, "branch": c.branch }),
                Vec::new(),
            ));
        }
        return None;
    }
    let step = repo_step(&git, inp.loaded, repo, found);
    if step.candidates.len() == 1 {
        if let Some(why) = step.blocked(&step.candidates[0].branch) {
            return Some(refused(409, "blocked", format!("{repo}: {why}")));
        }
    }
    let confirm = format!("Add {} to {}: {}", repo, rec.item_ref.key, step.line());
    let fp = fingerprint("add-repo", &confirm);
    if preview {
        return Some(preview_reply(
            confirm,
            json!({ "repo": repo, "fingerprint": fp }),
            step.inputs(),
        ));
    }
    // A call shaped like the list's pattern checkout (no fingerprint) is
    // answered the old way: the item's branches were not what it showed.
    params.get("fingerprint")?;
    if !confirmed {
        return Some(refused(
            409,
            "confirmation-required",
            "a mutating action must be confirmed",
        ));
    }
    if params.get("fingerprint").and_then(Value::as_str) != Some(fp.as_str()) {
        return Some(refused(
            409,
            "stale-plan",
            format!("this changed since it was shown; now: {confirm}"),
        ));
    }
    let c = match step.chosen(params) {
        Ok(c) => c,
        Err(why) => return Some(refused(409, "bad-choice", why)),
    };
    Some(job(
        &format!("{ADD_REPO_PREFIX}{repo}"),
        &rec.key,
        &format!("Add {repo}"),
        confirm,
        JobWork::Workspace {
            op: crate::workspaces::WorkspaceOp::AddRepo {
                item: rec.key.clone(),
                checkout: c,
            },
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(forge: Option<&str>, n: &str, how: &str) -> RepoName {
        RepoName {
            forge: forge.map(str::to_string),
            name: n.into(),
            how: how.into(),
        }
    }

    #[test]
    fn the_newest_open_pull_request_comes_first_then_known_branches() {
        let target = json!({
            "item": {
                "prs": [
                    { "forge": "github", "repo": "owner/api", "number": "#3", "status": "open" },
                    { "forge": "github", "repo": "owner/api", "number": 4, "sourceBranch": "refs/heads/old", "status": "merged" },
                    { "forge": "github", "repo": "Owner/API", "number": "#9", "sourceBranch": "draft-one", "status": "draft" },
                    { "forge": "github", "repo": "owner/other", "number": "#5", "sourceBranch": "elsewhere" }
                ],
                "branches": [
                    { "forge": "github", "repo": "owner/api", "branch": "known/one" },
                    { "forge": "github", "repo": "owner/api", "branch": "bad..name" },
                    { "forge": "github", "repo": "owner/api", "branch": "newer" }
                ]
            },
            "prs": [
                { "forge": "github", "repo": "owner/api", "number": "#3", "sourceBranch": "newer", "state": "open", "lastTouchedUtc": "2026-11-20T00:00:00Z" },
                { "forge": "github", "repo": "owner/api", "number": "#2", "sourceBranch": "older", "state": "open", "lastTouchedUtc": "2026-11-01T00:00:00Z" },
                { "forge": "github", "repo": "owner/api", "number": "#8", "sourceBranch": "x; rm -rf /", "state": "open" }
            ]
        });
        let links = item_links(&target);
        let pr3 = links.prs.iter().find(|p| p.number == "#3").unwrap();
        assert_eq!(
            pr3.branch.as_deref(),
            Some("newer"),
            "the joined row knows the branch"
        );
        assert_eq!(pr3.state.as_deref(), Some("open"));
        assert!(links
            .prs
            .iter()
            .all(|p| p.branch.as_deref() != Some("x; rm -rf /")));
        assert_eq!(
            links.branches.len(),
            2,
            "an unusable branch name is dropped"
        );

        let names = vec![name(Some("github"), "owner/api", "remote origin")];
        let got = candidates(&names, &links);
        let shown: Vec<(&str, &str)> = got
            .iter()
            .map(|c| (c.branch.as_str(), c.origin.as_str()))
            .collect();
        assert_eq!(
            shown,
            vec![
                ("newer", "from PR #3"),
                ("older", "from PR #2"),
                ("draft-one", "from draft PR #9"),
                ("known/one", "known branch"),
            ]
        );
        assert_eq!(got[0].matched, "owner/api (remote origin)");
        // A repo no name matches has nothing.
        assert!(candidates(
            &[name(Some("github"), "owner/web", "remote origin")],
            &links
        )
        .is_empty());
        // Another forge does not match a forge-bound name; an alias matches any forge.
        assert!(candidates(
            &[name(Some("azure-devops"), "owner/api", "remote origin")],
            &links
        )
        .is_empty());
        let by_alias = candidates(&[name(None, "OWNER/api", "alias")], &links);
        assert_eq!(by_alias[0].matched, "OWNER/api (alias)");
    }

    #[test]
    fn a_choice_outside_what_was_offered_and_moving_a_dirty_worktree_are_refused() {
        let mut elsewhere = IndexMap::new();
        elsewhere.insert(
            "b".to_string(),
            Elsewhere {
                path: PathBuf::from("/wt/b"),
                dirty: 2,
                blocked: None,
                stays: Some("2 uncommitted changes".into()),
            },
        );
        elsewhere.insert(
            "c".to_string(),
            Elsewhere {
                path: PathBuf::from("/wt/c"),
                dirty: 0,
                blocked: None,
                stays: None,
            },
        );
        let cand = |b: &str| Candidate {
            branch: b.into(),
            origin: "known branch".into(),
            matched: "o/r (alias)".into(),
        };
        let step = RepoStep {
            repo: "api".into(),
            candidates: vec![cand("a"), cand("b"), cand("c")],
            elsewhere,
        };
        let inputs = step.inputs();
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0]["name"], "branch:api");
        assert_eq!(inputs[0]["default"], "a");
        assert_eq!(inputs[1]["name"], "worktree:api");
        assert_eq!(inputs[1]["default"], USE);

        let c = step.chosen(&json!({})).unwrap();
        assert_eq!((c.branch.as_str(), &c.how), ("a", &CheckoutHow::Existing));
        assert!(step.chosen(&json!({ "branch:api": "zzz" })).is_err());
        let used = step.chosen(&json!({ "branch:api": "b" })).unwrap();
        assert_eq!(
            used.how,
            CheckoutHow::Adopt {
                path: PathBuf::from("/wt/b")
            }
        );
        let e = step
            .chosen(&json!({ "branch:api": "b", "worktree:api": "move" }))
            .unwrap_err();
        assert!(e.contains("never moved"), "{e}");
        let moved = step
            .chosen(&json!({ "branch:api": "c", "worktree:api": "move" }))
            .unwrap();
        assert_eq!(
            moved.how,
            CheckoutHow::Move {
                from: PathBuf::from("/wt/c")
            }
        );
        assert!(step
            .chosen(&json!({ "branch:api": "c", "worktree:api": "reset" }))
            .is_err());
        assert!(
            step.line().contains("used where it is, or moved here"),
            "{}",
            step.line()
        );
        assert!(
            step.line()
                .contains("(2 uncommitted changes): used where it is"),
            "{}",
            step.line()
        );
    }
}
