//! GitHub (github.com and Enterprise Server) over its REST API.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::client::Client;
use crate::forge::{enc, FetchPlan, Forge};
use crate::model::{
    ApiFile, Check, CheckState, Comment, DiffSide, ForgeKind, Mergeable, PrDetail, PrState,
    Reviewer, Thread, Vote,
};

/// One pull request on GitHub.
pub struct GithubPr<'a> {
    pub client: &'a Client<'a>,
    /// The web and git host.
    pub host: String,
    pub owner: String,
    pub name: String,
    pub number: u64,
}

pub(crate) fn s(v: &Value, path: &[&str]) -> String {
    let mut at = v;
    for p in path {
        match at.get(p) {
            Some(x) => at = x,
            None => return String::new(),
        }
    }
    at.as_str().unwrap_or_default().to_owned()
}

pub(crate) fn opt_s(v: &Value, path: &[&str]) -> Option<String> {
    Some(s(v, path)).filter(|x| !x.is_empty())
}

pub(crate) fn id_text(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

impl GithubPr<'_> {
    fn path(&self, rest: &str) -> String {
        format!("/repos/{}/{}{rest}", enc(&self.owner), enc(&self.name))
    }

    fn reviews(&self) -> Result<Vec<Value>, String> {
        let url = self
            .client
            .url(&self.path(&format!("/pulls/{}/reviews?per_page=100", self.number)))?;
        self.client.get_all(url, None)
    }
}

/// GitHub's merge state in words.
pub fn mergeable_of(pr: &Value) -> Mergeable {
    let (state, text) = if pr.get("merged").and_then(Value::as_bool) == Some(true) {
        ("merged", "Merged")
    } else if s(pr, &["state"]) == "closed" {
        ("closed", "Closed without merging")
    } else {
        match (
            pr.get("mergeable").and_then(Value::as_bool),
            s(pr, &["mergeable_state"]).as_str(),
        ) {
            (Some(false), _) | (_, "dirty") => {
                ("conflicts", "Has conflicts with the target branch")
            }
            (_, "blocked") => ("blocked", "Blocked by required reviews or checks"),
            (_, "behind") => ("behind", "Behind the target branch"),
            (_, "unstable") => ("clean", "Can merge; some checks did not pass"),
            (_, "clean") | (_, "has_hooks") => ("clean", "Can merge"),
            (_, "draft") => ("blocked", "A draft cannot merge"),
            (None, _) => ("checking", "GitHub is still checking"),
            _ => ("unknown", "Unknown"),
        }
    };
    Mergeable {
        state: state.into(),
        text: text.into(),
    }
}

/// Each reviewer's latest standing: reviews in order (a comment does not
/// replace an approval or a change request), then those still asked.
pub fn reviewers_of(pr: &Value, reviews: &[Value]) -> Vec<Reviewer> {
    let mut by: BTreeMap<String, Vote> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for r in reviews {
        let who = s(r, &["user", "login"]);
        if who.is_empty() {
            continue;
        }
        let vote = match s(r, &["state"]).as_str() {
            "APPROVED" => Vote::Approved,
            "CHANGES_REQUESTED" => Vote::ChangesRequested,
            "DISMISSED" => Vote::Dismissed,
            "COMMENTED" => Vote::Commented,
            _ => continue,
        };
        if !by.contains_key(&who) {
            order.push(who.clone());
        }
        let prev = by.get(&who).copied();
        let keep = vote == Vote::Commented
            && matches!(prev, Some(Vote::Approved | Vote::ChangesRequested));
        if !keep {
            by.insert(who, vote);
        }
    }
    let mut out: Vec<Reviewer> = order
        .into_iter()
        .map(|name| Reviewer {
            vote: by[&name],
            name,
            required: false,
            is_group: false,
        })
        .collect();
    for u in pr
        .get("requested_reviewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = s(u, &["login"]);
        if name.is_empty() {
            continue;
        }
        // Asked again after a review: waiting on them now.
        out.retain(|r| r.name != name);
        out.push(Reviewer {
            name,
            vote: Vote::Requested,
            required: false,
            is_group: false,
        });
    }
    for t in pr
        .get("requested_teams")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = opt_s(t, &["name"]).unwrap_or_else(|| s(t, &["slug"]));
        if !name.is_empty() {
            out.push(Reviewer {
                name,
                vote: Vote::Requested,
                required: false,
                is_group: true,
            });
        }
    }
    out
}

/// A pull request reply read.
pub fn detail_of(host: &str, repo: &str, number: u64, pr: &Value, reviews: &[Value]) -> PrDetail {
    let state = if pr.get("merged").and_then(Value::as_bool) == Some(true)
        || pr.get("merged_at").is_some_and(|v| !v.is_null())
    {
        PrState::Merged
    } else if s(pr, &["state"]) == "closed" {
        PrState::Closed
    } else if pr.get("draft").and_then(Value::as_bool) == Some(true) {
        PrState::Draft
    } else {
        PrState::Open
    };
    PrDetail {
        kind: ForgeKind::Github,
        host: host.to_owned(),
        repo: repo.to_owned(),
        number,
        title: s(pr, &["title"]),
        description: s(pr, &["body"]),
        state,
        author: s(pr, &["user", "login"]),
        source_branch: s(pr, &["head", "ref"]),
        target_branch: s(pr, &["base", "ref"]),
        head_sha: s(pr, &["head", "sha"]),
        target_sha: opt_s(pr, &["base", "sha"]),
        reviewers: reviewers_of(pr, reviews),
        mergeable: mergeable_of(pr),
        web_url: s(pr, &["html_url"]),
        created: opt_s(pr, &["created_at"]),
        updated: opt_s(pr, &["updated_at"]),
        ado_ids: None,
    }
}

/// A changed file of the files list.
pub fn file_of(f: &Value) -> Option<ApiFile> {
    let path = opt_s(f, &["filename"])?;
    let status = match s(f, &["status"]).as_str() {
        "added" => "added",
        "removed" => "deleted",
        "renamed" => "renamed",
        "copied" => "copied",
        "changed" => "typeChanged",
        _ => "modified",
    };
    Some(ApiFile {
        path,
        old_path: opt_s(f, &["previous_filename"]),
        status: status.into(),
        additions: f.get("additions").and_then(Value::as_u64),
        deletions: f.get("deletions").and_then(Value::as_u64),
    })
}

/// Review comments grouped into threads (a reply names the comment it
/// answers), then the conversation's comments, one thread each.
pub fn threads_of(review_comments: &[Value], issue_comments: &[Value]) -> Vec<Thread> {
    let mut threads: Vec<Thread> = Vec::new();
    let mut root_of: BTreeMap<String, usize> = BTreeMap::new();
    for c in review_comments {
        let id = id_text(c.get("id").unwrap_or(&Value::Null));
        let comment = Comment {
            id: id.clone(),
            author: s(c, &["user", "login"]),
            body: s(c, &["body"]),
            created: opt_s(c, &["created_at"]),
        };
        let parent = c
            .get("in_reply_to_id")
            .map(id_text)
            .filter(|p| !p.is_empty());
        if let Some(at) = parent.as_ref().and_then(|p| root_of.get(p)).copied() {
            threads[at].comments.push(comment);
            root_of.insert(id, at);
            continue;
        }
        let line = c.get("line").and_then(Value::as_u64);
        let original_line = c.get("original_line").and_then(Value::as_u64);
        let side = if s(c, &["side"]) == "LEFT" {
            DiffSide::Left
        } else {
            DiffSide::Right
        };
        root_of.insert(id.clone(), threads.len());
        threads.push(Thread {
            id,
            path: opt_s(c, &["path"]),
            side,
            line,
            original_line,
            // GitHub drops the line when the code it was on changed.
            outdated: line.is_none(),
            resolved: false,
            status: None,
            comments: vec![comment],
        });
    }
    for c in issue_comments {
        let id = id_text(c.get("id").unwrap_or(&Value::Null));
        threads.push(Thread {
            id: format!("conversation-{id}"),
            path: None,
            side: DiffSide::Right,
            line: None,
            original_line: None,
            outdated: false,
            resolved: false,
            status: None,
            comments: vec![Comment {
                id,
                author: s(c, &["user", "login"]),
                body: s(c, &["body"]),
                created: opt_s(c, &["created_at"]),
            }],
        });
    }
    threads
}

/// Check runs and commit statuses read.
pub fn checks_of(runs: &[Value], statuses: &[Value]) -> Vec<Check> {
    let mut out = Vec::new();
    for r in runs {
        let state = if s(r, &["status"]) != "completed" {
            CheckState::Pending
        } else {
            match s(r, &["conclusion"]).as_str() {
                "success" => CheckState::Success,
                "neutral" => CheckState::Neutral,
                "skipped" => CheckState::Skipped,
                "cancelled" | "stale" => CheckState::Neutral,
                "timed_out" | "action_required" | "failure" | "startup_failure" => {
                    CheckState::Failure
                }
                _ => CheckState::Error,
            }
        };
        out.push(Check {
            name: s(r, &["name"]),
            state,
            description: s(r, &["output", "title"]),
            kind: "check".into(),
            blocking: false,
        });
    }
    for st in statuses {
        let state = match s(st, &["state"]).as_str() {
            "success" => CheckState::Success,
            "pending" => CheckState::Pending,
            "failure" => CheckState::Failure,
            _ => CheckState::Error,
        };
        out.push(Check {
            name: s(st, &["context"]),
            state,
            description: s(st, &["description"]),
            kind: "status".into(),
            blocking: false,
        });
    }
    out
}

impl Forge for GithubPr<'_> {
    fn detail(&self) -> Result<PrDetail, String> {
        let url = self
            .client
            .url(&self.path(&format!("/pulls/{}", self.number)))?;
        let (pr, _) = self.client.get_json(url)?;
        let reviews = self.reviews()?;
        let repo = format!("{}/{}", self.owner, self.name);
        Ok(detail_of(&self.host, &repo, self.number, &pr, &reviews))
    }

    fn files(&self, _: &PrDetail) -> Result<Vec<ApiFile>, String> {
        let url = self
            .client
            .url(&self.path(&format!("/pulls/{}/files?per_page=100", self.number)))?;
        Ok(self
            .client
            .get_all(url, None)?
            .iter()
            .filter_map(file_of)
            .collect())
    }

    fn threads(&self, _: &PrDetail) -> Result<Vec<Thread>, String> {
        let review = self
            .client
            .url(&self.path(&format!("/pulls/{}/comments?per_page=100", self.number)))?;
        let issue = self
            .client
            .url(&self.path(&format!("/issues/{}/comments?per_page=100", self.number)))?;
        let review = self.client.get_all(review, None)?;
        let issue = self.client.get_all(issue, None)?;
        Ok(threads_of(&review, &issue))
    }

    fn checks(&self, d: &PrDetail) -> Result<Vec<Check>, String> {
        if !stack_core::git::is_commit_shaped(&d.head_sha) {
            return Ok(Vec::new());
        }
        let runs = self
            .client
            .url(&self.path(&format!("/commits/{}/check-runs?per_page=100", d.head_sha)))?;
        let status = self
            .client
            .url(&self.path(&format!("/commits/{}/status?per_page=100", d.head_sha)))?;
        let runs = self.client.get_all(runs, Some("check_runs"))?;
        let (combined, _) = self.client.get_json(status)?;
        let statuses: Vec<Value> = combined
            .get("statuses")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(checks_of(&runs, &statuses))
    }

    fn fetch_plan(&self, d: &PrDetail, git_origin: &str) -> Result<FetchPlan, String> {
        if !stack_core::workspace::is_valid_branch(&d.target_branch) {
            return Err(format!(
                "`{}` is not a branch name this fetches",
                d.target_branch
            ));
        }
        Ok(FetchPlan {
            url: format!("{git_origin}/{}/{}.git", enc(&self.owner), enc(&self.name)),
            head_ref: format!("refs/pull/{}/head", self.number),
            target_ref: format!("refs/heads/{}", d.target_branch),
            head_is_merge: false,
            expected_head: d.head_sha.clone(),
            head_fallback: None,
        })
    }
}

/// Who the token signs in as (the sign-in test).
pub fn whoami(client: &Client) -> Result<String, String> {
    let (me, _) = client.get_json(client.url("/user")?)?;
    Ok(s(&me, &["login"]))
}
