//! The copies of trusted files a project's trust prompt shows line changes
//! from: kept when the person trusts, shown under the changed file, and
//! removed with the project.

use std::path::Path;

use app_lib::projects::Projects;
use app_lib::registry::Registry;
use app_lib::stack_trust::HashTail;
use app_lib::stack_trust::{keep_trusted_content, trusted_copies, SCRIPTS_RECORD};
use app_lib::trust_prompt::{
    file_prompt, keep_text, kept_text, listed, text_change, FileInputs, Previous, PromptKind,
    PROJECT_TEXT_RECORD, TEXT_NOT_KEPT,
};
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
        file_text: None,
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
    // So does the project file's own trusted text.
    keep_text(
        &root,
        PROJECT_TEXT_RECORD,
        b"processes: {}
",
        &HashTail::default(),
    );
    assert!(kept_text(&root, PROJECT_TEXT_RECORD).is_some());

    let mut store = ProjectStore::new(tmp.path().join("projects.json"));
    let id = store.add(root.clone(), "app".into(), None).unwrap().id;
    let projects = Projects::with_store(store);
    projects.remove_project(&Registry::default(), id).unwrap();

    assert_eq!(trusted_copies(&root, SCRIPTS_RECORD), None);
    assert_eq!(kept_copies(&root, "source-content-x"), None);
    assert_eq!(kept_text(&root, PROJECT_TEXT_RECORD), None);
    // The hash-only record stays (it holds no file content).
    assert!(app_lib::stack_trust::trusted_scripts(&root, SCRIPTS_RECORD).is_some());
}

/// A project file's own lines: the text kept when it was trusted (with the
/// rest of what its trust hash covers) against exactly the bytes the next
/// prompt's hash is computed from; a copy that does not give the trusted
/// hash is no baseline.
#[test]
fn the_project_prompt_shows_the_files_own_lines_from_the_text_kept_when_trusted() {
    stack_core::gate_store::install_for_tests();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(
        root.join("scripts/up.js"),
        "start();
",
    )
    .unwrap();
    let before = "processes:
  up:
    command: node scripts/up.js
    auto_start: true
";
    std::fs::write(root.join("chappa.yml"), before).unwrap();
    // What trusting records and keeps, from one read.
    let (yml, _, bytes) = ProjectYml::load_with_bytes(root).unwrap();
    let scripts = app_lib::stack_trust::command_scripts(root, &yml.processes);
    let tail = HashTail::project(&[], None, &scripts);
    let trusted = tail.hash(&project_model::yml::trust_file_hash(&bytes));
    assert_eq!(
        trusted,
        app_lib::stack_trust::project_trust_hash(
            &project_model::yml::trust_file_hash(&bytes),
            &[],
            None,
            &scripts
        )
    );
    keep_text(root, PROJECT_TEXT_RECORD, &bytes, &tail);

    std::fs::write(
        root.join("chappa.yml"),
        before.replace(
            "    auto_start: true
",
            "    auto_start: true
    stop_grace: 0
",
        ),
    )
    .unwrap();
    let (_, _, now) = ProjectYml::load_with_bytes(root).unwrap();
    let kept = kept_text(root, PROJECT_TEXT_RECORD);
    let change = text_change("chappa.yml", Some(&now), kept.as_ref(), Some(&trusted))
        .expect("the file's own lines are shown");
    let lines: Vec<(LineKind, &str)> = change
        .diff
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .filter(|l| l.kind != LineKind::Context)
        .map(|l| (l.kind, l.text.as_str()))
        .collect();
    assert_eq!(lines, [(LineKind::Added, "    stop_grace: 0")]);

    // The copy rewritten to read as the edited file: no baseline.
    keep_text(root, PROJECT_TEXT_RECORD, &now, &tail);
    let forged = kept_text(root, PROJECT_TEXT_RECORD);
    let change = text_change("chappa.yml", Some(&now), forged.as_ref(), Some(&trusted)).unwrap();
    assert!(change.diff.hunks.is_empty(), "{change:?}");
    assert_eq!(change.diff.notes, [TEXT_NOT_KEPT]);
}
