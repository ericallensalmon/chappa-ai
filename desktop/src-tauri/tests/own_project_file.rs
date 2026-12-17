//! This repository's own `chappa.yml` stays valid: it parses as a project
//! file, its stack validates with no error, its trust prompt lists every
//! command, stack component and job, and its broker rules read GitHub,
//! hold every write for the person and refuse the rest.

use std::path::{Path, PathBuf};

use broker::call::Call;
use broker::decide::{decide, Layer};
use broker::policy::{parse_section, Effect};
use project_model::yml::ProjectYml;
use stack_core::definition::{has_errors, validate, Severity, StacksDocument, ValidationContext};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn project() -> ProjectYml {
    let text = std::fs::read_to_string(repo_root().join("chappa.yml")).unwrap();
    ProjectYml::parse(&text).unwrap()
}

#[test]
fn the_repositorys_own_project_file_parses_and_its_stack_validates() {
    let root = repo_root();
    let yml = project();
    let names: Vec<&str> = yml.processes.keys().map(String::as_str).collect();
    assert_eq!(names, ["chappa-ai dev", "github", "stack", "ui-dev"]);
    let github = &yml.processes["github"];
    assert!(github.is_source());
    assert_eq!(
        github.source.as_ref().unwrap().root().unwrap().as_deref(),
        Some("desktop/sources")
    );
    assert!(root.join("desktop/sources/github/index.mjs").is_file());
    assert!(app_lib::stack_trust::is_stack_serve(
        &yml.processes["stack"]
    ));

    let (_, doc) = StacksDocument::load_from_project(&root).unwrap().unwrap();
    let gitignore = std::fs::read_to_string(root.join(".gitignore")).unwrap();
    let found = validate(
        &doc,
        &ValidationContext {
            gitignore: Some(&gitignore),
        },
    );
    assert!(!has_errors(&found), "{found:#?}");
    assert!(
        found.iter().all(|d| d.severity != Severity::Warning),
        "{found:#?}"
    );
    let ui = &doc.stacks["dev"].components["ui"];
    let jobs: Vec<&str> = ui.jobs.keys().map(String::as_str).collect();
    assert_eq!(jobs, ["test-ui", "check-ui", "test-core"]);
}

#[test]
fn the_repositorys_own_trust_prompt_lists_its_commands_stack_and_jobs() {
    let root = repo_root();
    let yml = project();
    let stacks = app_lib::stack_trust::stack_sources(&root, &yml.processes);
    assert_eq!(stacks.len(), 1);
    assert!(
        matches!(stacks[0].definition, Ok(Some(_))),
        "{:?}",
        stacks[0].definition.as_ref().err()
    );
    let scripts = app_lib::stack_trust::command_scripts(&root, &yml.processes);
    let notes = broker::policy::trust_lines(yml.broker.as_ref().unwrap())
        .into_iter()
        .map(|text| app_lib::trust_prompt::PromptNote {
            warn: false,
            text,
            file: None,
        })
        .collect();
    let prompt = app_lib::trust_prompt::file_prompt(app_lib::trust_prompt::FileInputs {
        kind: app_lib::trust_prompt::PromptKind::Project,
        root: &root,
        commands: app_lib::trust_prompt::listed(&yml.processes, &[]),
        stacks: &stacks,
        scripts: &scripts,
        scripts_record: app_lib::stack_trust::SCRIPTS_RECORD,
        notes,
        previous: app_lib::trust_prompt::Previous::of(false, None),
        file_text: None,
    });
    let text = serde_json::to_string(&prompt).unwrap();
    for name in ["chappa-ai dev", "github", "stack", "ui-dev"] {
        assert!(
            prompt.commands.iter().any(|c| c.name == name),
            "{name}: {text}"
        );
    }
    let source = prompt.commands.iter().find(|c| c.name == "github").unwrap();
    assert!(source.source);
    assert!(
        source.hold.as_deref().unwrap().contains("desktop/sources"),
        "{:?}",
        source.hold
    );
    // Every job is on the prompt with its image, and the broker's rules as
    // written.
    for shown in [
        "test-ui",
        "check-ui",
        "test-core",
        "docker.io/library/node:22-bookworm-slim",
        "docker.io/library/rust:1-bookworm",
        "broker service github: cli gh as a GitHub App on github.com",
        "gate: pr create --repo {repo} --head {branch} *",
        "deny: api *",
    ] {
        assert!(text.contains(shown), "{shown} is not on the prompt: {text}");
    }
}

fn cli(words: &str) -> Call {
    Call::Cli {
        argv: words.split(' ').map(str::to_owned).collect(),
    }
}

#[test]
fn the_repositorys_own_broker_rules_read_github_ask_for_writes_and_refuse_the_rest() {
    let yml = project();
    let services = parse_section(yml.broker.as_ref().unwrap()).unwrap();
    let gh = services.iter().find(|s| s.name == "github").unwrap();
    // It acts as a GitHub App on github.com, found per repository; the
    // app's id is the person's (kept with the key in Settings), so the
    // committed file names none, and no CLI login is needed.
    let app = gh.def.github_app.as_ref().unwrap();
    assert_eq!(app.host(), "github.com");
    assert_eq!(app.installation(), Ok(broker::policy::Installation::Auto));
    assert_eq!(app.app_id, None);
    assert!(gh.def.cli.as_ref().unwrap().login.is_empty());
    assert!(gh.def.http.is_none());
    let verdict = |words: &str| decide(gh, Layer::Baseline, &[], &cli(words), false, None);
    for read in [
        "pr view 12 --repo o/r",
        "pr diff 12 --repo o/r",
        "pr checks 12 --repo o/r",
        "pr list --repo o/r --author @me",
        "run list --repo o/r --branch fix",
        "run view 99 --repo o/r --log-failed",
        "issue view 3 --repo o/r",
        "repo view o/r",
    ] {
        assert_eq!(verdict(read).effect, Effect::Allow, "{read}");
    }
    for (write, say) in [
        (
            "pr create --repo o/r --head fix --title T --body B",
            "Open a pull request in o/r from the branch fix",
        ),
        (
            "pr create --title T --body B --repo o/r",
            "Open a pull request on GitHub (the title, body and branches are in the command)",
        ),
        (
            "pr review 12 --comment --body B --repo o/r",
            "Post a review with comments on pull request #12",
        ),
        (
            "pr review 12 --request-changes --body B",
            "Ask for changes on pull request #12 in a review",
        ),
        ("pr comment 12 --body B", "Comment on pull request #12"),
        ("issue comment 3 --body B", "Comment on issue #3"),
        ("run rerun 99 --failed", "Run GitHub Actions run 99 again"),
        (
            "workflow run ci.yml --ref fix",
            "Start the GitHub Actions workflow ci.yml",
        ),
    ] {
        let v = verdict(write);
        assert_eq!(v.effect, Effect::Gate, "{write}");
        assert_eq!(v.say, say, "{write}");
    }
    for refused in [
        "pr review 12 --approve",
        "pr merge 12 --squash",
        "api -X DELETE repos/o/r",
        "api repos/o/r/actions/secrets",
        "secret list",
        "variable set X",
        "auth token",
        "auth status --show-token",
        "repo delete o/r --yes",
        "config set editor vi",
        "gist create f",
    ] {
        assert_eq!(verdict(refused).effect, Effect::Deny, "{refused}");
    }
    // A credential-printing call is refused by the broker's own locked
    // layer, before these rules are read.
    assert_eq!(verdict("auth token").layer, Layer::Builtin);
}
