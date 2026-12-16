//! Azure DevOps over its REST API (7.x).

use serde_json::Value;

use crate::client::Client;
use crate::forge::{enc, FetchPlan, Forge};
use crate::github::{id_text, opt_s, s};
use crate::model::{
    AdoIds, ApiFile, Check, CheckState, Comment, DiffSide, ForgeKind, Mergeable, PrDetail, PrState,
    Reviewer, Thread, Vote,
};

const API: &str = "api-version=7.1";
const API_PREVIEW: &str = "api-version=7.1-preview.1";

/// One pull request on Azure DevOps.
pub struct AdoPr<'a> {
    pub client: &'a Client<'a>,
    pub host: String,
    pub org: String,
    pub project: String,
    pub repo: String,
    pub number: u64,
}

impl AdoPr<'_> {
    fn pr_path(&self, rest: &str) -> String {
        format!(
            "/{}/{}/_apis/git/repositories/{}/pullrequests/{}{rest}",
            enc(&self.org),
            enc(&self.project),
            enc(&self.repo),
            self.number
        )
    }

    fn get_list(&self, path: &str) -> Result<Vec<Value>, String> {
        let url = self.client.url(path)?;
        self.client.get_all(url, Some("value"))
    }
}

/// A reviewer's vote: 10 approved, 5 approved with suggestions, 0 none,
/// -5 waiting for the author, -10 rejected.
pub fn vote_of(n: i64) -> Vote {
    match n {
        10 => Vote::Approved,
        5 => Vote::ApprovedWithSuggestions,
        -5 => Vote::Waiting,
        -10 => Vote::Rejected,
        _ => Vote::None,
    }
}

/// A branch name from a `refs/heads/…` name.
fn branch(r: &str) -> String {
    r.strip_prefix("refs/heads/").unwrap_or(r).to_owned()
}

/// A pull request reply read.
pub fn detail_of(host: &str, repo: &str, number: u64, pr: &Value, web_base: &str) -> PrDetail {
    let status = s(pr, &["status"]);
    let state = match status.as_str() {
        "completed" => PrState::Merged,
        "abandoned" => PrState::Closed,
        _ if pr.get("isDraft").and_then(Value::as_bool) == Some(true) => PrState::Draft,
        _ => PrState::Open,
    };
    let (m_state, m_text) = match (status.as_str(), s(pr, &["mergeStatus"]).as_str()) {
        ("completed", _) => ("merged", "Merged"),
        ("abandoned", _) => ("closed", "Abandoned"),
        (_, "succeeded") => ("clean", "Can merge"),
        (_, "conflicts") => ("conflicts", "Has conflicts with the target branch"),
        (_, "rejectedByPolicy") => ("blocked", "Blocked by a branch policy"),
        (_, "queued") => ("checking", "Azure DevOps is still checking"),
        (_, "failure") => ("unknown", "The merge check failed"),
        _ => ("unknown", "Not checked yet"),
    };
    let reviewers = pr
        .get("reviewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|r| Reviewer {
            name: s(r, &["displayName"]),
            vote: vote_of(r.get("vote").and_then(Value::as_i64).unwrap_or(0)),
            required: r.get("isRequired").and_then(Value::as_bool) == Some(true),
            is_group: r.get("isContainer").and_then(Value::as_bool) == Some(true),
        })
        .filter(|r| !r.name.is_empty())
        .collect();
    let parts: Vec<&str> = repo.split('/').collect();
    let web_url = if parts.len() == 3 {
        format!(
            "{web_base}/{}/{}/_git/{}/pullrequest/{number}",
            enc(parts[0]),
            enc(parts[1]),
            enc(parts[2])
        )
    } else {
        String::new()
    };
    let ids = AdoIds {
        project_id: s(pr, &["repository", "project", "id"]),
        repository_id: s(pr, &["repository", "id"]),
    };
    PrDetail {
        kind: ForgeKind::Ado,
        host: host.to_owned(),
        repo: repo.to_owned(),
        number,
        title: s(pr, &["title"]),
        description: s(pr, &["description"]),
        state,
        author: s(pr, &["createdBy", "displayName"]),
        source_branch: branch(&s(pr, &["sourceRefName"])),
        target_branch: branch(&s(pr, &["targetRefName"])),
        head_sha: s(pr, &["lastMergeSourceCommit", "commitId"]),
        target_sha: opt_s(pr, &["lastMergeTargetCommit", "commitId"]),
        reviewers,
        mergeable: Mergeable {
            state: m_state.into(),
            text: m_text.into(),
        },
        web_url,
        created: opt_s(pr, &["creationDate"]),
        updated: None,
        ado_ids: Some(ids),
    }
}

/// A change entry of an iteration read.
pub fn file_of(e: &Value) -> Option<ApiFile> {
    if e.get("item")
        .and_then(|i| i.get("isFolder"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return None;
    }
    let path = s(e, &["item", "path"]);
    let path = path.trim_start_matches('/').to_owned();
    if path.is_empty() {
        return None;
    }
    let change = s(e, &["changeType"]);
    let status = if change.contains("rename") {
        "renamed"
    } else if change.contains("add") {
        "added"
    } else if change.contains("delete") {
        "deleted"
    } else {
        "modified"
    };
    Some(ApiFile {
        path,
        old_path: opt_s(e, &["originalPath"]).map(|p| p.trim_start_matches('/').to_owned()),
        status: status.into(),
        additions: None,
        deletions: None,
    })
}

/// Threads read: system threads (votes, pushes) and deleted ones left out.
pub fn threads_of(list: &[Value]) -> Vec<Thread> {
    let mut out = Vec::new();
    for t in list {
        if t.get("isDeleted").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let comments: Vec<Comment> = t
            .get("comments")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|c| s(c, &["commentType"]) != "system")
            .filter(|c| c.get("isDeleted").and_then(Value::as_bool) != Some(true))
            .map(|c| Comment {
                id: id_text(c.get("id").unwrap_or(&Value::Null)),
                author: s(c, &["author", "displayName"]),
                body: s(c, &["content"]),
                created: opt_s(c, &["publishedDate"]),
            })
            .collect();
        if comments.is_empty() {
            continue;
        }
        let ctx = t.get("threadContext").filter(|c| !c.is_null());
        let path = ctx
            .and_then(|c| opt_s(c, &["filePath"]))
            .map(|p| p.trim_start_matches('/').to_owned());
        let right = ctx.and_then(|c| c.pointer("/rightFileStart/line").and_then(Value::as_u64));
        let left = ctx.and_then(|c| c.pointer("/leftFileStart/line").and_then(Value::as_u64));
        let (side, line) = match (right, left) {
            (Some(r), _) => (DiffSide::Right, Some(r)),
            (None, Some(l)) => (DiffSide::Left, Some(l)),
            _ => (DiffSide::Right, None),
        };
        let tracking = t.pointer("/pullRequestThreadContext/trackingCriteria");
        let original_line = tracking
            .and_then(|c| {
                c.pointer("/origRightFileStart/line")
                    .or_else(|| c.pointer("/origLeftFileStart/line"))
            })
            .and_then(Value::as_u64)
            .or(line);
        let status = opt_s(t, &["status"]);
        let resolved = matches!(
            status.as_deref(),
            Some("fixed" | "closed" | "wontFix" | "byDesign")
        );
        out.push(Thread {
            id: id_text(t.get("id").unwrap_or(&Value::Null)),
            path,
            side,
            line,
            original_line,
            // Marked outdated later when its file is no longer in the
            // change; Azure DevOps moves an anchor with the code itself.
            outdated: false,
            resolved,
            status,
            comments,
        });
    }
    out
}

/// Pull request statuses and policy evaluations read.
pub fn checks_of(statuses: &[Value], policies: &[Value]) -> Vec<Check> {
    let mut out = Vec::new();
    for p in policies {
        if p.pointer("/configuration/isEnabled")
            .and_then(Value::as_bool)
            == Some(false)
        {
            continue;
        }
        let state = match s(p, &["status"]).as_str() {
            "approved" => CheckState::Success,
            "rejected" => CheckState::Failure,
            "broken" => CheckState::Error,
            "notApplicable" => CheckState::Skipped,
            _ => CheckState::Pending,
        };
        let kind_name = s(p, &["configuration", "type", "displayName"]);
        let named = opt_s(p, &["context", "buildDefinitionName"])
            .or_else(|| opt_s(p, &["configuration", "settings", "displayName"]));
        let name = match named {
            Some(n) if !kind_name.is_empty() => format!("{kind_name}: {n}"),
            Some(n) => n,
            None => kind_name,
        };
        let is_build = p.pointer("/context/buildId").is_some();
        out.push(Check {
            name,
            state,
            description: String::new(),
            kind: if is_build { "build" } else { "policy" }.into(),
            blocking: p
                .pointer("/configuration/isBlocking")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    for st in statuses {
        let state = match s(st, &["state"]).as_str() {
            "succeeded" => CheckState::Success,
            "failed" => CheckState::Failure,
            "error" => CheckState::Error,
            "notApplicable" => CheckState::Skipped,
            "pending" | "notSet" => CheckState::Pending,
            _ => CheckState::Neutral,
        };
        let genre = s(st, &["context", "genre"]);
        let name = s(st, &["context", "name"]);
        out.push(Check {
            name: if genre.is_empty() {
                name
            } else {
                format!("{genre}/{name}")
            },
            state,
            description: s(st, &["description"]),
            kind: "status".into(),
            blocking: false,
        });
    }
    out
}

impl Forge for AdoPr<'_> {
    fn detail(&self) -> Result<PrDetail, String> {
        let url = self.client.url(&format!("{}?{API}", self.pr_path("")))?;
        let (pr, _) = self.client.get_json(url)?;
        let repo = format!("{}/{}/{}", self.org, self.project, self.repo);
        let web = format!("https://{}", self.host);
        Ok(detail_of(&self.host, &repo, self.number, &pr, &web))
    }

    fn files(&self, _: &PrDetail) -> Result<Vec<ApiFile>, String> {
        let its = self.get_list(&format!("{}?{API}", self.pr_path("/iterations")))?;
        let Some(last) = its.iter().filter_map(|i| i.get("id")?.as_u64()).max() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut skip = 0u64;
        for _ in 0..crate::client::MAX_PAGES {
            let url = self.client.url(&format!(
                "{}?{API}&$top=2000&$skip={skip}&$compareTo=0",
                self.pr_path(&format!("/iterations/{last}/changes"))
            ))?;
            let (v, _) = self.client.get_json(url)?;
            let entries = v
                .get("changeEntries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            out.extend(entries.iter().filter_map(file_of));
            match v.get("nextSkip").and_then(Value::as_u64) {
                Some(n) if n > skip && !entries.is_empty() => skip = n,
                _ => break,
            }
        }
        Ok(out)
    }

    fn threads(&self, _: &PrDetail) -> Result<Vec<Thread>, String> {
        let list = self.get_list(&format!("{}?{API}", self.pr_path("/threads")))?;
        Ok(threads_of(&list))
    }

    fn checks(&self, d: &PrDetail) -> Result<Vec<Check>, String> {
        let statuses = self.get_list(&format!("{}?{API}", self.pr_path("/statuses")))?;
        let policies = match d.ado_ids.as_ref().filter(|i| !i.project_id.is_empty()) {
            Some(ids) => {
                let artifact = format!(
                    "vstfs:///CodeReview/CodeReviewId/{}/{}",
                    ids.project_id, self.number
                );
                self.get_list(&format!(
                    "/{}/{}/_apis/policy/evaluations?artifactId={}&{API_PREVIEW}",
                    enc(&self.org),
                    enc(&self.project),
                    enc(&artifact)
                ))?
            }
            None => Vec::new(),
        };
        Ok(checks_of(&statuses, &policies))
    }

    fn fetch_plan(&self, d: &PrDetail, git_origin: &str) -> Result<FetchPlan, String> {
        if !stack_core::workspace::is_valid_branch(&d.target_branch) {
            return Err(format!(
                "`{}` is not a branch name this fetches",
                d.target_branch
            ));
        }
        Ok(FetchPlan {
            url: format!(
                "{git_origin}/{}/{}/_git/{}",
                enc(&self.org),
                enc(&self.project),
                enc(&self.repo)
            ),
            head_ref: format!("refs/pull/{}/merge", self.number),
            target_ref: format!("refs/heads/{}", d.target_branch),
            head_is_merge: true,
            expected_head: d.head_sha.clone(),
            head_fallback: Some(format!("refs/heads/{}", d.source_branch))
                .filter(|_| stack_core::workspace::is_valid_branch(&d.source_branch)),
        })
    }
}

/// Who the token signs in as (the sign-in test), in `org`.
pub fn whoami(client: &Client, org: &str) -> Result<String, String> {
    let url = client.url(&format!("/{}/_apis/connectionData?{API_PREVIEW}", enc(org)))?;
    let (v, _) = client.get_json(url)?;
    Ok(opt_s(&v, &["authenticatedUser", "providerDisplayName"])
        .unwrap_or_else(|| s(&v, &["authenticatedUser", "customDisplayName"])))
}
