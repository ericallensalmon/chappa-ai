//! A source shipped with the app, from the launch's side: it runs the app's
//! own copy of its files, written back before every start, and a definition
//! cannot point it at anything else.

use std::path::Path;
use std::sync::{Arc, Mutex};

use app_lib::sources::shipped::FILES;
use app_lib::sources::store::SourceStore;
use app_lib::sources::{SourceCommand, Sources, SourcesEmitter};
use serde_json::Value;
use term_core::pty::PtySpec;

struct Quiet(Mutex<Vec<Value>>);

impl SourcesEmitter for Quiet {
    fn emit(&self, payload: Value) {
        self.0.lock().unwrap().push(payload);
    }
}

fn started(config: &Path) -> Sources {
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(config.join("sources.json")),
        Arc::new(Quiet(Mutex::new(Vec::new()))),
    );
    sources
}

fn launch(sources: &Sources, project: &Path, command: &SourceCommand) -> Result<PtySpec, String> {
    sources
        .prepare_launch(1, project, "forgejo", false)
        .unwrap();
    let mut spec = PtySpec {
        command: command.words[0].clone(),
        args: command.words[1..].to_vec(),
        cwd: Some(project.to_path_buf()),
        env: Vec::new(),
        cols: 80,
        rows: 24,
        handoff: None,
        run_as: None,
    };
    sources
        .guard_launch(project, "forgejo", project, command, &mut spec)
        .map(|()| spec)
}

fn shipped_file(config: &Path, rel: &str) -> std::path::PathBuf {
    config.join("shipped-sources").join(rel)
}

#[test]
fn a_shipped_source_runs_the_apps_own_files_written_back_before_each_start() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let config = dir.path().join("config");
    let sources = started(&config);
    let command = SourceCommand::argv(&["node".to_owned()], &[]).shipped("forgejo");

    let spec = launch(&sources, &project, &command).expect("a shipped source starts");
    let script = shipped_file(&config, "forgejo/index.mjs");
    let script = std::fs::canonicalize(&script).unwrap_or(script);
    let named = spec.args.iter().any(|a| {
        let p = Path::new(a);
        std::fs::canonicalize(p).is_ok_and(|p| p == script)
            || a.ends_with("index.mjs") && a.contains("shipped-sources")
    });
    assert!(named, "the shipped script is what runs: {:?}", spec.args);
    for (rel, text) in FILES {
        assert_eq!(
            std::fs::read_to_string(shipped_file(&config, rel)).unwrap(),
            *text,
            "{rel}"
        );
    }

    // Changed on disk: written back before the next start, so the changed
    // file never runs as the app's own.
    let api = shipped_file(&config, "forgejo/api.mjs");
    std::fs::write(&api, "process.exit(0);\n").unwrap();
    launch(&sources, &project, &command).expect("starts again");
    let (_, text) = FILES.iter().find(|(r, _)| *r == "forgejo/api.mjs").unwrap();
    assert_eq!(std::fs::read_to_string(&api).unwrap(), *text);
}

#[test]
fn a_shipped_source_cannot_be_pointed_at_another_script_or_name() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("other.mjs"), "console.log(1);\n").unwrap();
    let sources = started(&dir.path().join("config"));

    let with_script = SourceCommand::argv(
        &[
            "node".to_owned(),
            project.join("other.mjs").to_string_lossy().into_owned(),
        ],
        &[],
    )
    .shipped("forgejo");
    assert!(launch(&sources, &project, &with_script).is_err());

    let unknown = SourceCommand::argv(&["node".to_owned()], &[]).shipped("../forgejo");
    assert!(launch(&sources, &project, &unknown).is_err());

    let not_node = SourceCommand::argv(&["python".to_owned()], &[]).shipped("forgejo");
    assert!(launch(&sources, &project, &not_node).is_err());

    let with_root = SourceCommand::argv(&["node".to_owned()], &[])
        .shipped("forgejo")
        .with_root("x");
    assert!(launch(&sources, &project, &with_root).is_err());
}
