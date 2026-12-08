//! The copies of trusted files a project's trust prompt shows line changes
//! from: kept when the person trusts, shown under the changed file, and
//! removed with the project.

use std::path::Path;

use app_lib::projects::Projects;
use app_lib::registry::Registry;
use app_lib::stack_trust::{keep_trusted_content, trusted_copies, SCRIPTS_RECORD};
use app_lib::trust_prompt::{file_prompt, listed, FileInputs, Previous, PromptKind};
use project_model::projects::ProjectStore;
use project_model::yml::ProjectYml;
use stack_core::content_diff::{kept_copies, LineKind};

fn yml() -> ProjectYml {
    ProjectYml::parse("processes:\n  up:\n    command: node scripts/up.js\n    auto_start: true\n")
        .unwrap()
}

/// The project's prompt as it would be drawn now.
fn prompt(root: &Path, yml: &ProjectYml) -> app_lib::trust_prompt::TrustPrompt {
    let scripts = app_lib::stack_trust::command_scripts(root, &yml.processes);
    file_prompt(FileInputs {
        kind: PromptKind::Project,
        root,
        commands: listed(&yml.processes, &[]),
        stacks: &[],
        scripts: &scripts,
        scripts_record: SCRIPTS_RECORD,
        notes: Vec::new(),
        previous: Previous::of(true, None),
    })
}

#[test]
fn the_project_prompt_shows_a_changed_files_lines_from_the_copy_kept_when_trusted() {
    stack_core::gate_store::install_for_tests();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(root.join("scripts/up.js"), "start();\nserve();\n").unwrap();
    let yml = yml();
    let scripts = app_lib::stack_trust::command_scripts(root, &yml.processes);
    keep_trusted_content(root, SCRIPTS_RECORD, &scripts, &[]);
    assert!(trusted_copies(root, SCRIPTS_RECORD).is_some());

    std::fs::write(root.join("scripts/up.js"), "start();\nsteal();\n").unwrap();
    let p = prompt(root, &yml);
    let change = &p.files[0].changes[0];
    assert!(
        change.text.starts_with("scripts/up.js: changed"),
        "{change:?}"
    );
    let diff = change
        .diff
        .as_ref()
        .expect("the changed file carries its diff");
    let lines: Vec<(LineKind, &str)> = diff
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .map(|l| (l.kind, l.text.as_str()))
        .collect();
    assert_eq!(
        lines,
        [
            (LineKind::Context, "start();"),
            (LineKind::Removed, "serve();"),
            (LineKind::Added, "steal();"),
        ]
    );
    // Trusting again replaces the copies with the new text.
    let scripts = app_lib::stack_trust::command_scripts(root, &yml.processes);
    keep_trusted_content(root, SCRIPTS_RECORD, &scripts, &[]);
    assert!(prompt(root, &yml).files[0].changes.is_empty());
}

#[test]
fn copies_of_trusted_files_go_with_the_removed_project() {
    stack_core::gate_store::install_for_tests();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(root.join("scripts/up.js"), "start();\n").unwrap();
    let yml = yml();
    let scripts = app_lib::stack_trust::command_scripts(&root, &yml.processes);
    keep_trusted_content(&root, SCRIPTS_RECORD, &scripts, &[]);
    // A source's copies live under the same project.
    stack_core::content_diff::keep_copies(&root, "source-content-x", &scripts.copies()).unwrap();
    assert!(trusted_copies(&root, SCRIPTS_RECORD).is_some());
    assert!(kept_copies(&root, "source-content-x").is_some());

    let mut store = ProjectStore::new(tmp.path().join("projects.json"));
    let id = store.add(root.clone(), "app".into(), None).unwrap().id;
    let projects = Projects::with_store(store);
    projects.remove_project(&Registry::default(), id).unwrap();

    assert_eq!(trusted_copies(&root, SCRIPTS_RECORD), None);
    assert_eq!(kept_copies(&root, "source-content-x"), None);
    // The hash-only record stays (it holds no file content).
    assert!(app_lib::stack_trust::trusted_scripts(&root, SCRIPTS_RECORD).is_some());
}
