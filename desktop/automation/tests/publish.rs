//! The `publish` section: what it can say, what it cannot (a merge, a
//! default or protected branch), and the automatic-posting document whose
//! hash changes with every field it binds.

use automation::canonical::canonical_bytes;
use automation::parse::{parse_automation, parse_canonical};
use automation::publish::auto_post_document;
use automation::validate::{validate, Code};
use serde_json::json;

/// A work item to a draft pull request, with a `publish` section made of
/// `publish` (the section's body).
fn with_publish(publish: &str) -> String {
    format!(
        r#"
entry: [{{ on: work-item, at: build }}]
steps:
  build:
    kind: agent
    role: worker
    prompt: Build it.
    next: [{{ otherwise: publish }}]
  publish:
    kind: script
    run: builtin:publish-pr
    values:
      - when: {{ item.labels: {{ has: ready }} }}
        set: {{ mode: ready }}
      - otherwise: {{ mode: draft, address_to: alice }}
    next: [{{ otherwise: done }}]
publish:
{publish}
"#
    )
}

const GOOD: &str = r#"  forge: github
  repos: "acme/*"
  branch_prefix: automation/
  writes: [push, open-pr]"#;

fn codes(body: &str) -> Vec<Code> {
    let a = parse_automation(body).unwrap_or_else(|e| panic!("{e}\n{body}"));
    validate(&a).into_iter().map(|p| p.code).collect()
}

#[test]
fn a_publish_section_reads_round_trips_and_has_no_problems() {
    let a = parse_automation(&with_publish(GOOD)).unwrap();
    let p = a.publish.as_ref().unwrap();
    assert_eq!(p.forge, "github");
    assert_eq!(p.repos, "acme/*");
    assert_eq!(p.branch_prefix, "automation/");
    assert_eq!(p.writes, ["open-pr", "push"], "sorted");
    assert_eq!(validate(&a), vec![]);
    assert_eq!(parse_canonical(&canonical_bytes(&a)).unwrap(), a);
}

#[test]
fn a_definition_without_a_publish_section_keeps_its_canonical_bytes() {
    let body = "entry: [{ on: manual, at: a }]\nsteps:\n  a: { kind: script, run: builtin:classify, next: [{ otherwise: done }] }\n";
    let a = parse_automation(body).unwrap();
    assert!(a.publish.is_none());
    let text = String::from_utf8(canonical_bytes(&a)).unwrap();
    assert!(!text.contains("publish"), "{text}");
}

/// A merge, a target branch, a list of protected branches to skip: none
/// can be written. An unknown key is refused when the file is read; a
/// merge among the writes, or a prefix that could name a default or
/// protected branch, is refused by the validator.
#[test]
fn merging_and_default_or_protected_branches_are_not_expressible() {
    for key in [
        "  target: main",
        "  base: main",
        "  merge: true",
        "  protected: [release]",
    ] {
        let body = with_publish(&format!("{GOOD}\n{key}"));
        let err = parse_automation(&body).unwrap_err();
        assert!(err.message.contains("unknown key"), "{key}: {err}");
    }
    let merge = with_publish(
        "  forge: github\n  repos: acme/app\n  branch_prefix: automation/\n  writes: [push, open-pr, merge]",
    );
    assert!(codes(&merge).contains(&Code::NotExpressible), "merge");
    for prefix in [
        "main/",
        "Master/",
        "release/",
        "refs/heads/",
        "gh-pages/",
        "develop/x/",
    ] {
        let body = with_publish(&format!(
            "  forge: github\n  repos: acme/app\n  branch_prefix: {prefix}\n  writes: [push, open-pr]"
        ));
        assert!(codes(&body).contains(&Code::NotExpressible), "{prefix}");
    }
    // Without the trailing slash a prefix could be a whole branch name.
    for prefix in ["main", "automation", "\"\""] {
        let body = with_publish(&format!(
            "  forge: github\n  repos: acme/app\n  branch_prefix: {prefix}\n  writes: [push, open-pr]"
        ));
        let found = codes(&body);
        assert!(
            found.contains(&Code::Publish) || found.contains(&Code::NotExpressible),
            "{prefix}: {found:?}"
        );
    }
    // The negative control: the same section with a prefix of its own is
    // fine.
    assert_eq!(codes(&with_publish(GOOD)), vec![]);
}

#[test]
fn a_publishing_step_needs_the_writes_it_makes() {
    let no_open = with_publish(
        "  forge: github\n  repos: acme/app\n  branch_prefix: automation/\n  writes: [push]",
    );
    assert_eq!(codes(&no_open), vec![Code::Publish]);
    let unknown = with_publish(
        "  forge: github\n  repos: acme/app\n  branch_prefix: automation/\n  writes: [push, open-pr, delete-branch]",
    );
    assert_eq!(codes(&unknown), vec![Code::Publish]);
    let bad_repo = with_publish(
        "  forge: github\n  repos: acme\n  branch_prefix: automation/\n  writes: [push, open-pr]",
    );
    assert_eq!(codes(&bad_repo), vec![Code::Publish]);
}

#[test]
fn a_publish_mode_is_draft_ready_or_branch_only() {
    let body = with_publish(GOOD).replace("mode: ready", "mode: merged");
    assert_eq!(codes(&body), vec![Code::Publish]);
    let branch_only = with_publish(
        "  forge: github\n  repos: acme/app\n  branch_prefix: automation/\n  writes: [push]",
    )
    .replace("mode: ready", "mode: branch-only")
    .replace("mode: draft", "mode: branch-only");
    assert_eq!(codes(&branch_only), vec![], "branch-only opens nothing");
}

/// The `ci` gate waits for the checks of a draft pull request the run
/// opened, so it is only available with a step that publishes one.
#[test]
fn the_ci_gate_needs_a_step_that_publishes_a_draft() {
    let gated = |modes: &str| {
        format!(
            r#"
entry: [{{ on: work-item, at: publish }}]
steps:
  publish:
    kind: script
    run: builtin:publish-pr
    values: [{{ otherwise: {{ mode: {modes} }} }}]
    next: [{{ otherwise: ready }}]
  ready:
    kind: script
    run: builtin:classify
    gate: ci
    next: [{{ otherwise: done }}]
"#
        )
    };
    assert_eq!(codes(&gated("draft")), vec![]);
    assert_eq!(codes(&gated("ready")), vec![Code::GateUnavailable]);
    assert_eq!(codes(&gated("branch-only")), vec![Code::GateUnavailable]);
}

fn doc_of(body: &str, forge: &serde_json::Value) -> String {
    let a = parse_automation(body).unwrap();
    auto_post_document("ship", &a, forge).unwrap().hash
}

/// The automatic-posting grant binds the exact publish configuration, the
/// forge, the repository pattern, the branch prefix and the writes
/// allowed: changing any one of them is another document. Changing a step
/// that does not publish is not.
#[test]
fn the_auto_post_document_changes_with_every_field_it_binds() {
    let forge = json!({"source": "github", "writes": [{"op": "open-pr", "path": "/api/writes/open-pr", "service": "github-writes"}]});
    let base = with_publish(GOOD);
    let h = doc_of(&base, &forge);
    assert_eq!(h, doc_of(&base, &forge), "stable");
    let changed = [
        ("forge", GOOD.replace("forge: github", "forge: forgejo")),
        ("repos", GOOD.replace("acme/*", "acme/app")),
        (
            "branch_prefix",
            GOOD.replace("automation/", "automation/bot/"),
        ),
        (
            "writes",
            GOOD.replace("[push, open-pr]", "[push, open-pr, reply]"),
        ),
    ];
    for (field, publish) in changed {
        assert_ne!(h, doc_of(&with_publish(&publish), &forge), "{field}");
    }
    assert_ne!(
        h,
        doc_of(&base.replace("mode: draft,", "mode: ready,"), &forge),
        "mode"
    );
    assert_ne!(
        h,
        doc_of(
            &base.replace("address_to: alice", "address_to: bob"),
            &forge
        ),
        "address_to"
    );
    let other_service = json!({"source": "github", "writes": [{"op": "open-pr", "path": "/api/writes/open-pr", "service": "other"}]});
    assert_ne!(h, doc_of(&base, &other_service), "the broker service");
    // A step that posts nothing is not part of it.
    assert_eq!(
        h,
        doc_of(&base.replace("Build it.", "Build it well."), &forge),
        "a non-publishing step"
    );
    let none = parse_automation("entry: [{ on: manual, at: a }]\nsteps:\n  a: { kind: script, run: builtin:classify, next: [{ otherwise: done }] }\n").unwrap();
    assert!(auto_post_document("x", &none, &forge).is_none());
}
