//! The app's own descriptions of common calls, grouped in service packs,
//! and the read-only starter baseline built from them.
//!
//! A rule with a `say:` speaks for itself. A rule without one, in a service
//! that names a `pack:`, is described by the pack's entry for the call; a
//! call no pack knows gets a reading of its method and path or its verbs,
//! marked as a guess. Nothing here is written by an agent or a model: a
//! description an agent could influence could be steered to make a call
//! look harmless.
//!
//! The packs cover four kinds of service: a cloud devops service (its CLI
//! and its REST API: work items, boards, repositories, pull requests), an
//! issue tracker's REST API, an enterprise git forge's REST API, and a
//! metrics service's CLI (metric and log queries). The first three follow
//! the public shapes of the common products of each kind. Metrics CLIs
//! differ too much for that: their pack describes the generic verbs such a
//! CLI tends to have (`query`, `<thing> list`, ...), and the person names
//! the program and its login words.

use crate::call::{Call, Kind};
use crate::pattern::{fill, Captures};
use crate::policy::{parse_rule_text, Rule};

/// One described call.
pub struct Entry {
    pub pattern: &'static str,
    pub say: &'static str,
    pub kind: Kind,
    pub highlight: bool,
}

/// A pack: its descriptions, and the rules its starter service carries.
pub struct Pack {
    pub name: &'static str,
    pub title: &'static str,
    pub entries: &'static [Entry],
}

const fn e(pattern: &'static str, say: &'static str, kind: Kind) -> Entry {
    Entry {
        pattern,
        say,
        kind,
        highlight: false,
    }
}

const fn warn(pattern: &'static str, say: &'static str, kind: Kind) -> Entry {
    Entry {
        pattern,
        say,
        kind,
        highlight: true,
    }
}

use Kind::{Change, Delete, Read};

const DEVOPS: &[Entry] = &[
    // CLI (the devops extension of the cloud CLI).
    e(
        "boards work-item show --id {id:number} *",
        "Read work item {id}",
        Read,
    ),
    e(
        "boards query *",
        "Run a saved or written work-item query",
        Read,
    ),
    e(
        "boards iteration project list *",
        "List the project's iterations",
        Read,
    ),
    e(
        "boards area project list *",
        "List the project's areas",
        Read,
    ),
    e("repos list *", "List repositories", Read),
    e("repos show *", "Read a repository's details", Read),
    e("repos pr list *", "List pull requests", Read),
    e(
        "repos pr show --id {id:number} *",
        "Read pull request #{id}",
        Read,
    ),
    e("devops project list *", "List projects", Read),
    e(
        "boards work-item update --id {id:number} *",
        "Change work item {id}",
        Change,
    ),
    e("boards work-item create *", "Create a work item", Change),
    warn(
        "boards work-item delete --id {id:number} *",
        "Delete work item {id}",
        Delete,
    ),
    warn(
        "repos pr update --id {id:number} *",
        "Update pull request #{id} (this can complete and merge it)",
        Change,
    ),
    warn("repos delete *", "Delete a repository", Delete),
    // REST, under https://<host>/<organization>.
    e(
        "GET /{project}/_apis/wit/workitems/{id:number}",
        "Read work item {id}",
        Read,
    ),
    e(
        "GET /{project}/_apis/wit/workitems",
        "Read a list of work items",
        Read,
    ),
    e(
        "POST /{project}/_apis/wit/wiql",
        "Run a work-item query",
        Read,
    ),
    e("GET /{project}/_apis/work/boards", "List the boards", Read),
    e(
        "GET /{project}/{team}/_apis/work/boards/{board}",
        "Read the board {board}",
        Read,
    ),
    e(
        "GET /{project}/_apis/git/repositories",
        "List repositories",
        Read,
    ),
    e(
        "GET /{project}/_apis/git/repositories/{repo}",
        "Read the repository {repo}",
        Read,
    ),
    e(
        "GET /{project}/_apis/git/repositories/{repo}/pullrequests",
        "List pull requests in {repo}",
        Read,
    ),
    e(
        "GET /{project}/_apis/git/pullrequests",
        "List pull requests",
        Read,
    ),
    e(
        "GET /{project}/_apis/git/repositories/{repo}/pullrequests/{id:number}",
        "Read pull request #{id} in {repo}",
        Read,
    ),
    e(
        "PATCH /{project}/_apis/wit/workitems/{id:number}",
        "Change work item {id}",
        Change,
    ),
    warn(
        "DELETE /{project}/_apis/wit/workitems/{id:number}",
        "Delete work item {id}",
        Delete,
    ),
    warn(
        "PATCH /{project}/_apis/git/repositories/{repo}/pullrequests/{id:number}",
        "Update pull request #{id} in {repo} (this can complete and merge it)",
        Change,
    ),
];

const TRACKER: &[Entry] = &[
    e(
        "GET /rest/api/{2|3|latest}/issue/{key}",
        "Read issue {key}",
        Read,
    ),
    e(
        "GET /rest/api/{2|3|latest}/issue/{key}/comment",
        "Read the comments on {key}",
        Read,
    ),
    e(
        "GET /rest/api/{2|3|latest}/issue/{key}/transitions",
        "Read where {key} can move next",
        Read,
    ),
    e("GET /rest/api/{2|3|latest}/search", "Search issues", Read),
    e("POST /rest/api/{2|3|latest}/search", "Search issues", Read),
    e("GET /rest/api/{2|3|latest}/project", "List projects", Read),
    e(
        "GET /rest/api/{2|3|latest}/project/{project}",
        "Read the project {project}",
        Read,
    ),
    e("GET /rest/agile/1.0/board", "List boards", Read),
    e(
        "GET /rest/agile/1.0/board/{id:number}/sprint",
        "List the sprints of board {id}",
        Read,
    ),
    e(
        "POST /rest/api/{2|3|latest}/issue/{key}/transitions",
        "Move {key} to another status",
        Change,
    ),
    e(
        "POST /rest/api/{2|3|latest}/issue/{key}/comment",
        "Comment on {key}",
        Change,
    ),
    e(
        "PUT /rest/api/{2|3|latest}/issue/{key}",
        "Change {key}",
        Change,
    ),
    e(
        "POST /rest/api/{2|3|latest}/issue",
        "Create an issue",
        Change,
    ),
    warn(
        "DELETE /rest/api/{2|3|latest}/issue/{key}",
        "Delete {key}",
        Delete,
    ),
];

const FORGE: &[Entry] = &[
    e(
        "GET /repos/{owner}/{repo}",
        "Read the repository {owner}/{repo}",
        Read,
    ),
    e(
        "GET /repos/{owner}/{repo}/pulls",
        "List pull requests in {owner}/{repo}",
        Read,
    ),
    e(
        "GET /repos/{owner}/{repo}/pulls/{id:number}",
        "Read pull request #{id} in {owner}/{repo}",
        Read,
    ),
    e(
        "GET /repos/{owner}/{repo}/pulls/{id:number}/{part:files|commits|reviews|comments}",
        "Read the {part} of pull request #{id} in {owner}/{repo}",
        Read,
    ),
    e(
        "GET /repos/{owner}/{repo}/branches",
        "List branches in {owner}/{repo}",
        Read,
    ),
    e(
        "GET /orgs/{org}/repos",
        "List the repositories of {org}",
        Read,
    ),
    e("GET /user/repos", "List your repositories", Read),
    e(
        "POST /repos/{owner}/{repo}/pulls",
        "Open a pull request in {owner}/{repo}",
        Change,
    ),
    e(
        "POST /repos/{owner}/{repo}/issues/{id:number}/comments",
        "Comment on #{id} in {owner}/{repo}",
        Change,
    ),
    e(
        "POST /repos/{owner}/{repo}/pulls/{id:number}/comments",
        "Comment on a line of pull request #{id} in {owner}/{repo}",
        Change,
    ),
    e(
        "POST /repos/{owner}/{repo}/pulls/{id:number}/comments/{comment:number}/replies",
        "Reply in a thread of pull request #{id} in {owner}/{repo}",
        Change,
    ),
    warn(
        "POST /repos/{owner}/{repo}/pulls/{id:number}/reviews",
        "Submit a review of pull request #{id} in {owner}/{repo} (this can approve it)",
        Change,
    ),
    warn(
        "PUT /repos/{owner}/{repo}/pulls/{id:number}/merge",
        "Merge pull request #{id} in {owner}/{repo}",
        Change,
    ),
    warn(
        "POST /repos/{owner}/{repo}/merges",
        "Merge a branch in {owner}/{repo}",
        Change,
    ),
    warn(
        "DELETE /repos/{owner}/{repo}",
        "Delete the repository {owner}/{repo}",
        Delete,
    ),
];

const METRICS: &[Entry] = &[
    e("query *", "Run a metrics or log query", Read),
    e(
        "{what:metrics|logs|events|traces|spans} {query|search} *",
        "Run a {what} query",
        Read,
    ),
    e(
        "{what:dashboards|dashboard|alerts|alert|monitors|monitor|entities|entity|services|service|applications|application} {list|search|get|show|describe|view} *",
        "Look up {what}",
        Read,
    ),
    warn(
        "{what:alerts|alert|monitors|monitor} {mute|silence|disable} *",
        "Silence {what}",
        Change,
    ),
    warn(
        "{what:dashboards|dashboard|alerts|alert|monitors|monitor} {delete|remove} *",
        "Delete {what}",
        Delete,
    ),
];

/// The rules a forge service gets so a source can post through it, for a
/// service whose base is the GitHub REST API (`https://api.github.com`, or
/// `https://<host>/api/v3` for Enterprise Server): exactly the calls of
/// opening a pull request, a comment on a line or on the conversation, and
/// a reply in a thread (with the one read that finds the commit a line
/// comment is on), and none that merges or approves. A deny wins over any
/// allow in its layer, so a merge stays refused even beside a broad rule.
pub const GITHUB_WRITE_RULES: &str = r#"- allow: POST /repos/{owner}/{repo}/pulls
- allow: GET /repos/{owner}/{repo}/pulls/{id:number}
- allow: POST /repos/{owner}/{repo}/pulls/{id:number}/comments
- allow: POST /repos/{owner}/{repo}/pulls/{id:number}/comments/{comment:number}/replies
- allow: POST /repos/{owner}/{repo}/issues/{id:number}/comments
- deny: PUT /repos/{owner}/{repo}/pulls/{id:number}/merge
  say: Merge a pull request (never from the app)
- deny: POST /repos/{owner}/{repo}/merges
  say: Merge a branch (never from the app)
- deny: POST /repos/{owner}/{repo}/pulls/{id:number}/reviews
  say: Submit a review, which can approve (never from the app)
- deny: POST /graphql
  say: GraphQL, which can merge or turn on auto-merge (never from the app)
"#;

/// [`GITHUB_WRITE_RULES`] for a Forgejo or Gitea service (its base the
/// server's address, the API under `/api/v1`). Line comments and line
/// replies go in a review there: the review call carries its kind in its
/// body, which a rule does not read, so the source sends only comment
/// reviews and the broker's audit log shows each one.
pub const FORGEJO_WRITE_RULES: &str = r#"- allow: POST /api/v1/repos/{owner}/{repo}/pulls
- allow: POST /api/v1/repos/{owner}/{repo}/pulls/{id:number}/reviews
- allow: POST /api/v1/repos/{owner}/{repo}/issues/{id:number}/comments
- deny: POST /api/v1/repos/{owner}/{repo}/pulls/{id:number}/merge
  say: Merge a pull request (never from the app)
- deny: POST /api/v1/repos/{owner}/{repo}/pulls/{id:number}/reviews/{review:number}
  say: Submit a pending review, which can approve (never from the app)
"#;

/// Every pack the app ships.
pub const PACKS: &[Pack] = &[
    Pack {
        name: "devops",
        title:
            "Cloud devops service (CLI and REST: work items, boards, repositories, pull requests)",
        entries: DEVOPS,
    },
    Pack {
        name: "tracker",
        title: "Issue tracker (REST: issues, searches, transitions)",
        entries: TRACKER,
    },
    Pack {
        name: "forge",
        title: "Enterprise git forge (REST: repositories, pull requests)",
        entries: FORGE,
    },
    Pack {
        name: "metrics",
        title: "Metrics service (CLI: metric and log queries)",
        entries: METRICS,
    },
];

pub fn pack(name: &str) -> Option<&'static Pack> {
    PACKS.iter().find(|p| p.name == name)
}

/// What a pack says about `call`: its sentence (captures filled in), kind
/// and whether to show it in the warning tone.
pub fn describe(pack_name: &str, call: &Call) -> Option<(String, Kind, bool)> {
    let pack = pack(pack_name)?;
    for entry in pack.entries {
        let Ok((transport, pattern)) = parse_rule_text(entry.pattern) else {
            continue;
        };
        if transport != call.transport() {
            continue;
        }
        if let Some(caps) = pattern.matches(&call.words()) {
            return Some((fill(entry.say, &caps), entry.kind, entry.highlight));
        }
    }
    None
}

/// The generic reading of a call nothing describes: its kind's word, then
/// what it does in plain parts. Marked as a guess wherever it is shown.
pub fn guess(call: &Call, host: Option<&str>, program: Option<&str>) -> String {
    let kind = call.guessed_kind();
    match call {
        Call::Http { method, .. } => {
            let path = call.http_path().unwrap_or_default();
            let path = path.split('?').next().unwrap_or("/").to_owned();
            let on = host.map(|h| format!(" on {h}")).unwrap_or_default();
            match kind {
                Kind::Read => format!("Read: {method} {path}{on}"),
                Kind::Change => format!("Change: {method} to {path}{on}"),
                Kind::Delete => format!("Delete: {path}{on}"),
            }
        }
        Call::Cli { argv } => {
            let verbs: Vec<String> = argv
                .iter()
                .take_while(|a| !a.starts_with('-'))
                .take(4)
                .map(|a| crate::call::shown_arg(a))
                .collect();
            format!(
                "{}: {} {}",
                kind.word(),
                program.unwrap_or("run"),
                verbs.join(" ")
            )
            .trim_end()
            .to_owned()
        }
    }
}

/// A sentence for `rule` matching `call` with `caps`: its own `say:`, else
/// the pack's, else `None`.
pub fn rule_sentence(
    rule: &Rule,
    caps: &Captures,
    pack_name: Option<&str>,
    call: &Call,
) -> Option<(String, Option<Kind>, bool)> {
    if let Some(say) = &rule.say {
        return Some((fill(say, caps), rule.kind, false));
    }
    let (say, kind, hl) = describe(pack_name?, call)?;
    Some((say, Some(rule.kind.unwrap_or(kind)), hl))
}

/// The starter baseline: one service per pack, its read entries allowed,
/// nothing else. A starting point for a project's `broker:` section; the
/// names, hosts and organizations are placeholders to change.
pub const STARTER: &str = r#"broker:
  services:
    devops:
      pack: devops
      http:
        base: https://dev.example.com/your-organization
        auth: basic
      cli:
        program: az
        login: [login, --allow-no-subscriptions]
        profile_env: [AZURE_CONFIG_DIR]
      rules:
        - allow: boards work-item show --id {id:number} *
        - allow: boards query *
        - allow: boards iteration project list *
        - allow: boards area project list *
        - allow: repos list *
        - allow: repos show *
        - allow: repos pr list *
        - allow: repos pr show --id {id:number} *
        - allow: devops project list *
        - allow: GET /{project}/_apis/wit/workitems/{id:number}
        - allow: GET /{project}/_apis/wit/workitems
        - allow: POST /{project}/_apis/wit/wiql
          kind: read
        - allow: GET /{project}/_apis/work/boards
        - allow: GET /{project}/{team}/_apis/work/boards/{board}
        - allow: GET /{project}/_apis/git/repositories
        - allow: GET /{project}/_apis/git/repositories/{repo}
        - allow: GET /{project}/_apis/git/repositories/{repo}/pullrequests
        - allow: GET /{project}/_apis/git/pullrequests
        - allow: GET /{project}/_apis/git/repositories/{repo}/pullrequests/{id:number}
    tracker:
      pack: tracker
      http:
        base: https://tracker.example.com
      rules:
        - allow: GET /rest/api/{2|3|latest}/issue/{key}
        - allow: GET /rest/api/{2|3|latest}/issue/{key}/comment
        - allow: GET /rest/api/{2|3|latest}/issue/{key}/transitions
        - allow: GET /rest/api/{2|3|latest}/search
        - allow: GET /rest/api/{2|3|latest}/project
        - allow: GET /rest/api/{2|3|latest}/project/{project}
        - allow: GET /rest/agile/1.0/board
        - allow: GET /rest/agile/1.0/board/{id:number}/sprint
    forge:
      pack: forge
      http:
        base: https://git.example.com/api/v3
      rules:
        - allow: GET /repos/{owner}/{repo}
        - allow: GET /repos/{owner}/{repo}/pulls
        - allow: GET /repos/{owner}/{repo}/pulls/{id:number}
        - allow: GET /repos/{owner}/{repo}/pulls/{id:number}/{part:files|commits|reviews|comments}
        - allow: GET /repos/{owner}/{repo}/branches
        - allow: GET /orgs/{org}/repos
        - allow: GET /user/repos
    metrics:
      pack: metrics
      cli:
        # Your metrics CLI's program name on PATH.
        program: metrics-cli
        # The words that log it in, e.g. [auth, login]: "Log in" in
        # Settings > Credentials runs them in a terminal, in the broker's
        # own profile for this service.
        # login: [auth, login]
        # If the CLI keeps its login in a folder named by a variable, name
        # it here so that folder is the broker's profile too.
        # profile_env: [METRICS_CONFIG_DIR]
      rules:
        - allow: query *
        - allow: "{what:metrics|logs|events|traces|spans} {query|search} *"
        - allow: "{what:dashboards|dashboard|alerts|alert|monitors|monitor|entities|entity|services|service|applications|application} {list|search|get|show|describe|view} *"
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{parse_section, Effect};

    #[test]
    fn every_pack_entry_parses() {
        for p in PACKS {
            for e in p.entries {
                parse_rule_text(e.pattern).unwrap_or_else(|err| panic!("{}: {err}", e.pattern));
            }
        }
    }

    #[test]
    fn the_starter_baseline_parses_and_only_allows_reads() {
        let v: stack_core::yaml::Value = stack_core::yaml::from_str(STARTER).unwrap();
        let services = parse_section(&v["broker"]).unwrap();
        assert_eq!(services.len(), 4);
        for s in &services {
            let pack = s.def.pack.as_deref().unwrap();
            for r in &s.rules {
                assert_eq!(r.effect, Effect::Allow);
                // Each rule is one of the pack's reads.
                let entry = pack_entry_for(pack, &r.text)
                    .unwrap_or_else(|| panic!("{}: `{}` is not in its pack", s.name, r.text));
                assert_eq!(entry.kind, Kind::Read, "{}", r.text);
            }
        }
    }

    fn write_rules(text: &str) -> Vec<crate::policy::Rule> {
        let yaml = format!(
            "services:\n  s:\n    http: {{ base: 'https://forge.example.test' }}\n    rules:\n{}",
            text.lines()
                .map(|l| format!("      {l}\n"))
                .collect::<String>()
        );
        let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yaml).unwrap();
        parse_section(&v).unwrap().remove(0).rules
    }

    /// The write rules allow only the calls a source posts with and deny
    /// every merge; the GitHub ones are each described by the forge pack.
    #[test]
    fn the_forge_write_rules_allow_the_posts_and_deny_every_merge() {
        let gh = write_rules(GITHUB_WRITE_RULES);
        for r in gh.iter().filter(|r| r.effect == Effect::Allow) {
            let entry = pack_entry_for("forge", &r.text)
                .unwrap_or_else(|| panic!("`{}` is not in the forge pack", r.text));
            assert!(!entry.highlight, "{}", r.text);
        }
        for (rules, merge) in [
            (&gh, "PUT /repos/{owner}/{repo}/pulls/{id:number}/merge"),
            (
                &write_rules(FORGEJO_WRITE_RULES),
                "POST /api/v1/repos/{owner}/{repo}/pulls/{id:number}/merge",
            ),
        ] {
            assert!(rules
                .iter()
                .any(|r| r.effect == Effect::Deny && r.text == merge));
            assert!(rules
                .iter()
                .filter(|r| r.effect == Effect::Allow)
                .all(|r| !r.text.contains("merge")));
        }
    }

    fn pack_entry_for(pack_name: &str, text: &str) -> Option<&'static Entry> {
        pack(pack_name)?.entries.iter().find(|e| e.pattern == text)
    }

    /// The metrics pack guesses no product: no program or login words of
    /// its own, only generic verbs.
    #[test]
    fn the_metrics_starter_names_no_login_and_reads_generic_verbs() {
        let v: stack_core::yaml::Value = stack_core::yaml::from_str(STARTER).unwrap();
        let services = parse_section(&v["broker"]).unwrap();
        let m = services.iter().find(|s| s.name == "metrics").unwrap();
        let cli = m.def.cli.as_ref().unwrap();
        assert!(cli.login.is_empty());
        assert!(cli.profile_env.is_empty());
        let c = Call::cli(vec![
            "logs".into(),
            "query".into(),
            "--since".into(),
            "1h".into(),
        ])
        .unwrap();
        assert_eq!(
            describe("metrics", &c).map(|(s, k, _)| (s, k)),
            Some(("Run a logs query".to_owned(), Kind::Read))
        );
        let c = Call::cli(vec!["alert".into(), "delete".into(), "7".into()]).unwrap();
        let (_, kind, highlight) = describe("metrics", &c).unwrap();
        assert_eq!(kind, Kind::Delete);
        assert!(highlight);
    }

    #[test]
    fn a_pack_describes_a_call_with_its_captures() {
        let c = Call::http("PUT", "/repos/o/r/pulls/12/merge", None).unwrap();
        let (say, kind, hl) = describe("forge", &c).unwrap();
        assert_eq!(say, "Merge pull request #12 in o/r");
        assert_eq!(kind, Kind::Change);
        assert!(hl);
        let c = Call::http("DELETE", "/x/y", None).unwrap();
        assert!(describe("forge", &c).is_none());
        assert_eq!(
            guess(&c, Some("git.example.com"), None),
            "Delete: /x/y on git.example.com"
        );
    }
}
