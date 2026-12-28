//! Editing commands in the app when `chappa.yml` was changed outside it.
//!
//! The rows the person sees are read from the project file; the editor's
//! save must work on those same rows, must never write an older set of
//! commands back over the file, and must not make a command that arrived
//! through an untrusted edit runnable just because it was saved in the app.
//!
//! Driven through the real project registry with a temp project and
//! projects.json, the way the editor's save and duplicate do (minus the
//! reload of an open project's rows, which needs the window).

use std::path::{Path, PathBuf};

use app_lib::projects::{ProcessDefDto, Projects};
use app_lib::stack_trust::trust_hash_on_disk;
use project_model::projects::ProjectStore;
use project_model::yml::{ProjectYml, CHAPPA_YML_NAME};

const ORIGINAL: &str = "processes:\n  web:\n    command: npm run dev\n    auto_start: false\n";

/// The original file plus a command added by another editor.
const EXTERNAL: &str = "processes:\n  web:\n    command: npm run dev\n    auto_start: false\n  worker:\n    command: node worker.js\n    auto_start: false\n";

fn dto(name: &str, command: &str) -> ProcessDefDto {
    ProcessDefDto {
        name: name.into(),
        command: command.into(),
        working_dir: None,
        auto_start: false,
        auto_restart: false,
        restart_when_changed: Vec::new(),
        env: Vec::new(),
        notify: None,
        source: None,
    }
}

/// One stored project whose working copy holds ORIGINAL, trusted when
/// `trusted`. Returns the registry, the project id and its root.
fn project(dir: &Path, folder: &str, store: &mut ProjectStore, trusted: bool) -> (u32, PathBuf) {
    let root = dir.join(folder);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(CHAPPA_YML_NAME), ORIGINAL).unwrap();
    let id = store.add(root.clone(), folder.into(), None).unwrap().id;
    store
        .set_processes(id, ProjectYml::from_str(ORIGINAL).unwrap().processes)
        .unwrap();
    if trusted {
        store
            .mark_trusted(id, trust_hash_on_disk(&root).unwrap())
            .unwrap();
    }
    (id, root)
}

fn on_disk(root: &Path) -> ProjectYml {
    ProjectYml::load_result(root).unwrap()
}

/// Whether what is on disk now is the project's trusted content (what
/// every start checks against).
fn disk_trusted(projects: &Projects, id: u32, root: &Path) -> bool {
    let hash = trust_hash_on_disk(root).unwrap();
    projects.store_access(|s| s.is_trusted(id, &hash)).unwrap()
}

/// The reported failure: a command added to `chappa.yml` outside the app
/// (shown in the rows) is edited in the app while the working copy in
/// projects.json still holds the older set. The save finds it, and the
/// working copy follows the file.
#[test]
fn editing_a_command_added_outside_the_app_saves_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let projects = Projects::with_store(store);
    std::fs::write(root.join(CHAPPA_YML_NAME), EXTERNAL).unwrap();

    projects
        .save_process_definition(id, Some("worker"), dto("worker", "node worker.js --watch"))
        .expect("the command the rows show is the command the save edits");
    let yml = on_disk(&root);
    assert_eq!(yml.processes["worker"].command, "node worker.js --watch");
    assert_eq!(yml.processes["web"].command, "npm run dev");
    let stored = projects.store_access(|s| s.process_defs(id)).unwrap();
    assert_eq!(stored, yml.processes);
}

/// Editing a command the working copy knows never writes the older set
/// back over the file: the command added outside the app is still there,
/// and so is a delete of another command.
#[test]
fn an_in_app_edit_never_drops_a_command_added_outside_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let projects = Projects::with_store(store);
    std::fs::write(root.join(CHAPPA_YML_NAME), EXTERNAL).unwrap();

    projects
        .save_process_definition(id, Some("web"), dto("web", "npm start"))
        .unwrap();
    let yml = on_disk(&root);
    assert_eq!(
        yml.processes.keys().collect::<Vec<_>>(),
        vec!["web", "worker"]
    );
    assert_eq!(yml.processes["web"].command, "npm start");
    assert_eq!(yml.processes["worker"].command, "node worker.js");

    // A new command lands after it, too.
    projects
        .save_process_definition(id, None, dto("lint", "npm run lint"))
        .unwrap();
    assert_eq!(
        on_disk(&root).processes.keys().collect::<Vec<_>>(),
        vec!["web", "worker", "lint"]
    );
}

/// An untrusted external edit (waiting for its trust prompt) stays
/// untrusted through an in-app save, whether the save touches the new
/// command or another one: nothing it brought in can start until the
/// person answers the prompt for the file as it now is.
#[test]
fn an_in_app_save_does_not_make_an_untrusted_external_command_runnable() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let projects = Projects::with_store(store);
    assert!(disk_trusted(&projects, id, &root));
    std::fs::write(root.join(CHAPPA_YML_NAME), EXTERNAL).unwrap();
    assert!(!disk_trusted(&projects, id, &root));

    projects
        .save_process_definition(id, Some("web"), dto("web", "npm start"))
        .unwrap();
    assert!(on_disk(&root).processes.contains_key("worker"));
    assert!(
        !disk_trusted(&projects, id, &root),
        "saving another command must not trust the external one"
    );

    projects
        .save_process_definition(id, Some("worker"), dto("worker", "node worker.js -v"))
        .unwrap();
    assert!(
        !disk_trusted(&projects, id, &root),
        "saving the external command must not trust it"
    );
}

/// The trusted path is unchanged: an in-app edit of trusted content is the
/// person's own and stays trusted.
#[test]
fn an_in_app_edit_of_trusted_content_stays_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let projects = Projects::with_store(store);

    projects
        .save_process_definition(id, Some("web"), dto("web", "npm start"))
        .unwrap();
    assert_eq!(on_disk(&root).processes["web"].command, "npm start");
    assert!(disk_trusted(&projects, id, &root));
}

/// A command's `notify:` decides only what the sidebar marks, so editing it
/// in another editor never asks for trust again: added, changed and
/// removed, the file stays trusted. A runnable change made with it is still
/// untrusted.
#[test]
fn editing_a_commands_notify_outside_the_app_keeps_the_project_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let projects = Projects::with_store(store);
    assert!(disk_trusted(&projects, id, &root));
    for notify in ["output", "prompts"] {
        let edited = ORIGINAL.replace(
            "    auto_start: false\n",
            &format!("    auto_start: false\n    notify: {notify}\n"),
        );
        std::fs::write(root.join(CHAPPA_YML_NAME), &edited).unwrap();
        assert!(disk_trusted(&projects, id, &root), "notify: {notify}");
    }
    std::fs::write(root.join(CHAPPA_YML_NAME), ORIGINAL).unwrap();
    assert!(disk_trusted(&projects, id, &root));

    let with_change = ORIGINAL
        .replace(
            "    auto_start: false\n",
            "    auto_start: false\n    notify: output\n",
        )
        .replace("npm run dev", "npm run dev -- --host 0.0.0.0");
    std::fs::write(root.join(CHAPPA_YML_NAME), with_change).unwrap();
    assert!(!disk_trusted(&projects, id, &root));
}

/// The editor's `notify` lands in the file as written, `null` takes the
/// key out again, and the app's own edit of trusted content stays trusted.
#[test]
fn the_editor_writes_and_clears_a_commands_notify() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let projects = Projects::with_store(store);

    let mut quiet = dto("web", "npm run dev");
    quiet.notify = Some(project_model::yml::ActivityNotice::Output);
    projects
        .save_process_definition(id, Some("web"), quiet)
        .unwrap();
    let text = std::fs::read_to_string(root.join(CHAPPA_YML_NAME)).unwrap();
    assert!(text.contains("notify: output"), "{text}");
    assert!(disk_trusted(&projects, id, &root));

    projects
        .save_process_definition(id, Some("web"), dto("web", "npm run dev"))
        .unwrap();
    let text = std::fs::read_to_string(root.join(CHAPPA_YML_NAME)).unwrap();
    assert!(!text.contains("notify"), "{text}");
    assert!(disk_trusted(&projects, id, &root));
}

/// A command copied out of a project whose file holds an untrusted edit is
/// not trusted in the trusted project it lands in, and the copy is read
/// from the source's file (the rows the person picked from), not from an
/// older working copy.
#[test]
fn a_copy_of_an_untrusted_command_is_not_trusted_where_it_lands() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (source, source_root) = project(dir.path(), "source", &mut store, true);
    let (target, target_root) = project(dir.path(), "target", &mut store, true);
    let projects = Projects::with_store(store);
    std::fs::write(source_root.join(CHAPPA_YML_NAME), EXTERNAL).unwrap();

    projects
        .duplicate_process_definitions(source, vec!["worker".into()], target)
        .expect("the source's rows are read from its file");
    assert_eq!(
        on_disk(&target_root).processes["worker"].command,
        "node worker.js"
    );
    assert!(
        !disk_trusted(&projects, target, &target_root),
        "an untrusted command must not become runnable by being copied"
    );

    // From trusted content into a trusted project: the person's own edit.
    let mut store2 = ProjectStore::new(dir.path().join("projects2.json"));
    let (a, _) = project(&dir.path().join("two"), "a", &mut store2, true);
    let (b, b_root) = project(&dir.path().join("two"), "b", &mut store2, true);
    let projects2 = Projects::with_store(store2);
    projects2
        .duplicate_process_definitions(a, vec!["web".into()], b)
        .unwrap();
    assert!(on_disk(&b_root).processes.contains_key("web copy"));
    assert!(disk_trusted(&projects2, b, &b_root));
}

/// A rename in the app writes `name:` into the project file (the name the
/// file gives wins at every load, so a rename kept only in the stored row
/// was undone at the next open), keeps the trust of a trusted project, and
/// leaves the commands as they were.
#[test]
fn renaming_a_project_writes_its_name_into_the_project_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let projects = Projects::with_store(store);

    projects.rename_project(id, "  Web app ").unwrap();
    let yml = on_disk(&root);
    assert_eq!(yml.name.as_deref(), Some("Web app"));
    assert_eq!(yml.processes["web"].command, "npm run dev");
    let stored = projects
        .store_access(|s| s.get(id).map(|p| p.name.clone()))
        .unwrap();
    assert_eq!(stored.as_deref(), Some("Web app"));
    assert!(
        disk_trusted(&projects, id, &root),
        "a rename made in the app must not ask for trust again"
    );

    // A blank name changes nothing, on disk or in the row.
    assert!(projects.rename_project(id, "   ").is_err());
    assert_eq!(on_disk(&root).name.as_deref(), Some("Web app"));
}

/// The rename drafts from the file on disk: a command added there outside
/// the app survives it, and that edit, untrusted, is not trusted by being
/// renamed. A project without a project file only renames its row: a name
/// alone does not create the file.
#[test]
fn a_rename_keeps_an_outside_edit_untrusted_and_never_creates_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let bare = dir.path().join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    let bare_id = store.add(bare.clone(), "bare".into(), None).unwrap().id;
    let projects = Projects::with_store(store);

    std::fs::write(root.join(CHAPPA_YML_NAME), EXTERNAL).unwrap();
    projects.rename_project(id, "Renamed").unwrap();
    let yml = on_disk(&root);
    assert_eq!(yml.name.as_deref(), Some("Renamed"));
    assert_eq!(yml.processes["worker"].command, "node worker.js");
    assert!(
        !disk_trusted(&projects, id, &root),
        "an untrusted edit must not become runnable by a rename"
    );

    projects.rename_project(bare_id, "Bare one").unwrap();
    assert!(!bare.join(CHAPPA_YML_NAME).exists());
    let stored = projects
        .store_access(|s| s.get(bare_id).map(|p| p.name.clone()))
        .unwrap();
    assert_eq!(stored.as_deref(), Some("Bare one"));
}

/// A project whose folder is gone (moved, deleted, a drive not connected)
/// keeps its stored commands; an edit or a copy into it refuses with that
/// reason and recreates neither the folder nor a `chappa.yml` in it. A
/// rename only renames the row.
#[test]
fn a_missing_project_folder_refuses_edits_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "gone", &mut store, true);
    let (source, _) = project(dir.path(), "source", &mut store, true);
    let projects = Projects::with_store(store);
    std::fs::remove_dir_all(&root).unwrap();

    let err = projects
        .save_process_definition(id, None, dto("new", "echo hi"))
        .unwrap_err();
    assert!(err.contains("is unavailable"), "{err}");
    let err = projects
        .save_process_definition(id, Some("web"), dto("web", "npm start"))
        .unwrap_err();
    assert!(err.contains("is unavailable"), "{err}");
    let err = projects
        .duplicate_process_definitions(source, vec!["web".into()], id)
        .unwrap_err();
    assert!(err.contains("is unavailable"), "{err}");
    projects.rename_project(id, "Still here").unwrap();
    assert!(!root.exists(), "nothing may recreate the folder");

    let stored = projects
        .store_access(|s| s.process_defs(id).keys().cloned().collect::<Vec<_>>())
        .unwrap();
    assert_eq!(
        stored,
        vec!["web".to_owned()],
        "the stored commands are kept"
    );
}

/// Add source writes a source the way the person would by hand: a
/// shipped one by name, with its needs, and no path or token anywhere; an
/// edit that says nothing about `source:` keeps it.
#[test]
fn an_added_source_is_written_with_its_shipped_name_and_needs_and_an_edit_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let (id, root) = project(dir.path(), "app", &mut store, true);
    let projects = Projects::with_store(store);
    let mut def = dto("forgejo", "node");
    def.env = vec![("CHAPPA_FORGEJO_REPOS".into(), "owner/app".into())];
    def.source = Some(app_lib::projects::SourceDefDto {
        shipped: Some("forgejo".into()),
        needs: vec!["service:forgejo".into()],
    });
    projects.save_process_definition(id, None, def).unwrap();
    let text = std::fs::read_to_string(root.join(CHAPPA_YML_NAME)).unwrap();
    let source = on_disk(&root).processes["forgejo"].source.clone().unwrap();
    assert_eq!(source.shipped().unwrap().as_deref(), Some("forgejo"));
    assert_eq!(source.needs().unwrap(), ["service:forgejo"]);
    assert!(
        disk_trusted(&projects, id, &root),
        "the app's own write: {text}"
    );

    projects
        .save_process_definition(id, Some("forgejo"), dto("forgejo", "node"))
        .unwrap();
    let kept = on_disk(&root).processes["forgejo"].source.clone().unwrap();
    assert_eq!(kept.shipped().unwrap().as_deref(), Some("forgejo"));
}
