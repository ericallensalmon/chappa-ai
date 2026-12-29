//! Templates: reading them, checking them, and the ones shipped with the app.

use std::collections::BTreeSet;

use automation::template::{
    check, parse_templates, shipped, Ends, Template, ROLES, SECTION, SHIPPED_FILES,
};

fn one(text: &str) -> Template {
    let mut all = parse_templates(text).unwrap();
    assert_eq!(all.len(), 1);
    all.remove(0)
}

fn shipped_text(file: &str) -> &'static str {
    SHIPPED_FILES
        .iter()
        .find(|(f, _)| *f == file)
        .map(|(_, t)| *t)
        .unwrap()
}

/// Every shipped template reads, passes the validator and dry-runs each of
/// its examples to the end and path it names; together they name every
/// role the setup screen lists. The same check refuses a shipped template
/// with its visit limit taken out.
#[test]
fn every_shipped_template_passes_validation_and_its_dry_runs() {
    for (file, text) in SHIPPED_FILES {
        let parsed = parse_templates(text).unwrap_or_else(|e| panic!("{file}: {e}"));
        assert_eq!(parsed.len(), 1, "{file} holds one template");
    }
    let all = shipped();
    let ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["item-to-pr", "my-pr-feedback", "review-requests"]);
    let mut roles = BTreeSet::new();
    for t in &all {
        let problems = check(t);
        assert!(problems.is_empty(), "{}: {problems:?}", t.id);
        assert!(t.examples.len() >= 2, "{}: an example per path", t.id);
        assert!(t.automation.label.is_some(), "{}", t.id);
        roles.extend(t.roles());
    }
    let listed: BTreeSet<String> = ROLES.iter().map(|(r, _)| (*r).to_owned()).collect();
    assert_eq!(
        roles, listed,
        "the shipped templates name exactly the listed roles"
    );

    // Negative control: the fix loop without its visit limit is refused.
    let unbounded = shipped_text("item-to-pr.yml").replace(
        "when: { findings.blocking: { gt: 0 }, visits: { lt: 3 } }",
        "when: { findings.blocking: { gt: 0 } }",
    );
    assert_ne!(unbounded, shipped_text("item-to-pr.yml"));
    let problems = check(&one(&unbounded));
    assert!(problems.iter().any(|p| p.contains("visit")), "{problems:?}");
}

/// An example that dry-runs to another end, or along another path, than it
/// names keeps the template from being used.
#[test]
fn a_template_whose_example_ends_elsewhere_fails_its_check() {
    let text = shipped_text("review-requests.yml");
    let t = one(text);
    assert!(check(&t).is_empty());

    let wrong_end = one(&text.replacen("ends: done", "ends: park", 1));
    let problems = check(&wrong_end);
    assert!(
        problems.iter().any(|p| p.contains("not park")),
        "{problems:?}"
    );

    let wrong_path = one(&text.replacen("path: [review, post]", "path: [review]", 1));
    let problems = check(&wrong_path);
    assert!(
        problems.iter().any(|p| p.contains("visits [review, post]")),
        "{problems:?}"
    );
}

const SMALL: &str = r#"
automation_templates:
  tiny:
    version: 2
    automation:
      label: Tiny
      entry: [{ on: manual, at: work }]
      steps:
        work:
          kind: agent
          role: worker
          prompt: Do it.
          next: [{ otherwise: done }]
    examples:
      - name: it runs once
        on: manual
        ends: done
        path: [work]
"#;

#[test]
fn a_template_reads_its_version_roles_and_examples() {
    let t = one(SMALL);
    assert_eq!(t.id, "tiny");
    assert_eq!(t.version, 2);
    assert_eq!(t.roles().into_iter().collect::<Vec<_>>(), ["worker"]);
    assert_eq!(t.examples.len(), 1);
    assert_eq!(t.examples[0].ends, Ends::Done);
    assert!(check(&t).is_empty(), "{:?}", check(&t));
}

/// The hash a copy records follows the automation, not the version label:
/// a change without a new version still shows as a change.
#[test]
fn a_template_hash_moves_with_its_automation_and_not_its_version() {
    let t = one(SMALL);
    let relabelled = one(&SMALL.replace("version: 2", "version: 3"));
    assert_eq!(t.hash(), relabelled.hash());
    let changed = one(&SMALL.replace("prompt: Do it.", "prompt: Do it twice."));
    assert_ne!(t.hash(), changed.hash());
}

#[test]
fn a_template_without_examples_a_version_or_a_known_shape_is_refused() {
    let no_examples = SMALL.split("    examples:").next().unwrap().to_owned();
    let t = one(&no_examples);
    assert!(
        check(&t).iter().any(|p| p.contains("example")),
        "{:?}",
        check(&t)
    );

    let no_version = SMALL.replace("    version: 2\n", "");
    assert!(parse_templates(&no_version)
        .unwrap_err()
        .to_string()
        .contains("version"));

    let unknown = SMALL.replace("    version: 2\n", "    version: 2\n    activate: true\n");
    assert!(parse_templates(&unknown)
        .unwrap_err()
        .to_string()
        .contains("activate"));

    let bad_end = SMALL.replace("ends: done", "ends: somewhere");
    assert!(parse_templates(&bad_end).is_err());

    let other_key = SMALL.replace(SECTION, "automations");
    assert!(parse_templates(&other_key).is_err());
}
