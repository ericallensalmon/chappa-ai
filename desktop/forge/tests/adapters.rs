//! The adapters read recorded GitHub and Azure DevOps replies; no network.

mod common;

use common::{ado_host, github_host, Recorded};
use forge::client::{Client, Reply};
use forge::forge::forge_for;
use forge::hosts::PrRef;
use forge::model::{CheckState, DiffSide, ForgeKind, PrState, Vote};
use forge::secret::{Secret, Source};

fn gh_ref() -> PrRef {
    PrRef {
        kind: ForgeKind::Github,
        host: "github.com".into(),
        repo: "o/r".into(),
        number: 7,
    }
}

fn ado_ref() -> PrRef {
    PrRef {
        kind: ForgeKind::Ado,
        host: "dev.azure.com".into(),
        repo: "org/proj/repo".into(),
        number: 42,
    }
}

#[test]
fn github_reads_the_pull_request_its_files_threads_and_checks() {
    let t = Recorded::load("github.json", "tok");
    let host = github_host();
    let secret = Secret::new("ghp_secret1", Source::Pat).unwrap();
    let client = Client::new(host.kind, &host.api_base, &t, Some(secret)).unwrap();
    let f = forge_for(&host, &gh_ref(), &client).unwrap();

    let d = f.detail().unwrap();
    assert_eq!(d.title, "Add the widget");
    assert_eq!(d.state, PrState::Open);
    assert_eq!(d.author, "alice");
    assert_eq!(
        (d.source_branch.as_str(), d.target_branch.as_str()),
        ("feature/widget", "main")
    );
    assert_eq!(d.mergeable.state, "blocked");
    let votes: Vec<(&str, Vote, bool)> = d
        .reviewers
        .iter()
        .map(|r| (r.name.as_str(), r.vote, r.is_group))
        .collect();
    assert_eq!(
        votes,
        [
            ("bob", Vote::Approved, false),
            ("dave", Vote::ChangesRequested, false),
            ("carol", Vote::Requested, false),
            ("Core", Vote::Requested, true),
        ],
        "a later comment does not undo an approval"
    );

    let files = f.files(&d).unwrap();
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        ["src/widget.rs", "src/new_name.rs", "README.md", "logo.png"],
        "both pages"
    );
    assert_eq!(files[1].old_path.as_deref(), Some("src/old_name.rs"));
    assert_eq!(files[3].status, "deleted");

    let threads = f.threads(&d).unwrap();
    assert_eq!(
        threads.len(),
        4,
        "three review threads and one conversation comment"
    );
    assert_eq!(threads[0].comments.len(), 2, "the reply joins its thread");
    assert_eq!(
        (threads[0].line, threads[0].side),
        (Some(12), DiffSide::Right)
    );
    assert!(threads[1].outdated && threads[1].side == DiffSide::Left);
    assert_eq!(threads[3].path, None);

    let set = forge::session::sort_threads(
        threads,
        &files
            .iter()
            .map(forge::model::ChangedFile::from_api)
            .collect::<Vec<_>>(),
    );
    assert_eq!(set.inline.len(), 1);
    assert_eq!(
        set.outdated.len(),
        2,
        "outdated, and on a file no longer changed"
    );
    assert_eq!(set.general.len(), 1);

    let checks = f.checks(&d).unwrap();
    let states: Vec<(&str, CheckState)> =
        checks.iter().map(|c| (c.name.as_str(), c.state)).collect();
    assert_eq!(
        states,
        [
            ("build", CheckState::Success),
            ("test", CheckState::Failure),
            ("lint", CheckState::Pending),
            ("ci/legacy", CheckState::Pending),
        ]
    );

    let plan = f.fetch_plan(&d, &host.git_origin()).unwrap();
    assert_eq!(plan.url, "https://github.com/o/r.git");
    assert_eq!(plan.head_ref, "refs/pull/7/head");
    assert_eq!(plan.target_ref, "refs/heads/main");

    // Every request went to the API base with the token as a bearer.
    for (url, headers) in t.seen.lock().unwrap().iter() {
        assert!(
            url.starts_with("https://api.github.com/repos/o/r/"),
            "{url}"
        );
        assert!(headers.contains(&("Authorization".into(), "Bearer ghp_secret1".into())));
    }
}

#[test]
fn azure_devops_reads_the_pull_request_its_files_threads_and_checks() {
    let t = Recorded::load("ado.json", "tok");
    let host = ado_host();
    let secret = Secret::new("adopat", Source::Pat).unwrap();
    let client = Client::new(host.kind, &host.api_base, &t, Some(secret)).unwrap();
    let f = forge_for(&host, &ado_ref(), &client).unwrap();

    let d = f.detail().unwrap();
    assert_eq!(d.state, PrState::Draft);
    assert_eq!(d.mergeable.state, "conflicts");
    assert_eq!(
        (d.source_branch.as_str(), d.target_branch.as_str()),
        ("fix/parser", "main")
    );
    assert_eq!(
        d.web_url,
        "https://dev.azure.com/org/proj/_git/repo/pullrequest/42"
    );
    assert_eq!(d.reviewers[0].vote, Vote::Approved);
    assert!(d.reviewers[0].required);
    assert_eq!(d.reviewers[1].vote, Vote::Waiting);
    assert!(d.reviewers[2].is_group);

    let files = f.files(&d).unwrap();
    let paths: Vec<(&str, &str)> = files
        .iter()
        .map(|f| (f.path.as_str(), f.status.as_str()))
        .collect();
    assert_eq!(
        paths,
        [
            ("src/parser.rs", "modified"),
            ("src/lexer.rs", "added"),
            ("docs/new.md", "renamed"),
            ("old.txt", "deleted"),
        ],
        "folders left out, both pages read"
    );
    assert_eq!(files[2].old_path.as_deref(), Some("docs/old.md"));

    let threads = f.threads(&d).unwrap();
    assert_eq!(threads.len(), 3, "system and deleted threads left out");
    assert_eq!(threads[0].path.as_deref(), Some("src/parser.rs"));
    assert_eq!(
        (threads[0].line, threads[0].original_line),
        (Some(10), Some(8))
    );
    assert_eq!(threads[1].side, DiffSide::Left);
    assert!(threads[1].resolved);
    assert_eq!(threads[2].path, None);

    let checks = f.checks(&d).unwrap();
    let got: Vec<(&str, CheckState, &str, bool)> = checks
        .iter()
        .map(|c| (c.name.as_str(), c.state, c.kind.as_str(), c.blocking))
        .collect();
    assert_eq!(
        got,
        [
            (
                "Minimum number of reviewers",
                CheckState::Success,
                "policy",
                true
            ),
            ("Build: CI", CheckState::Pending, "build", true),
            ("ci/lint", CheckState::Failure, "status", false),
        ],
        "a disabled policy is left out"
    );

    let plan = f.fetch_plan(&d, &host.git_origin()).unwrap();
    assert_eq!(plan.url, "https://dev.azure.com/org/proj/_git/repo");
    assert_eq!(plan.head_ref, "refs/pull/42/merge");
    assert!(plan.head_is_merge);
    assert_eq!(plan.head_fallback.as_deref(), Some("refs/heads/fix/parser"));

    // A personal access token goes as Basic with an empty user.
    let seen = t.seen.lock().unwrap();
    assert!(seen
        .iter()
        .all(|(_, h)| h.contains(&("Authorization".into(), "Basic OmFkb3BhdA==".into()))));
}

#[test]
fn the_sign_in_test_names_who_signed_in() {
    let t = Recorded::load("github.json", "tok");
    let who = forge::session::test_sign_in(&github_host(), &t, &common::Fixed("ghp_x")).unwrap();
    assert_eq!(who.who, "alice");
    let t = Recorded::load("ado.json", "tok");
    let who = forge::session::test_sign_in(&ado_host(), &t, &common::Fixed("pat")).unwrap();
    assert_eq!(who.who, "Erin Example");
    let mut no_org = ado_host();
    no_org.organization = None;
    assert!(forge::session::test_sign_in(&no_org, &t, &common::Fixed("pat")).is_err());
}

fn reply(status: u16, body: &str) -> Reply {
    Reply {
        status,
        body: body.into(),
        ..Reply::default()
    }
}

#[test]
fn forge_errors_read_as_sentences() {
    let host = github_host();
    let key = "/repos/o/r/pulls/7";
    let cases: Vec<(Reply, &str)> = vec![
        (
            reply(401, r#"{"message":"Bad credentials"}"#),
            "refused the sign-in",
        ),
        (
            reply(404, r#"{"message":"Not Found"}"#),
            "no such pull request",
        ),
        (
            Reply {
                rate_remaining: Some("0".into()),
                rate_reset: Some("1700000000".into()),
                ..reply(403, r#"{"message":"API rate limit exceeded"}"#)
            },
            "rate limit is used up until 1700000000",
        ),
        (reply(429, "{}"), "rate limit"),
        (reply(500, r#"{"message":"boom"}"#), "answered 500: boom"),
        (reply(203, "<html>sign in</html>"), "not data"),
    ];
    for (r, want) in cases {
        let mut t = Recorded::empty();
        t.put(key, r);
        let client = Client::new(host.kind, &host.api_base, &t, None).unwrap();
        let f = forge_for(&host, &gh_ref(), &client).unwrap();
        let err = f.detail().unwrap_err();
        assert!(err.contains(want), "{err} (wanted {want})");
    }
}
