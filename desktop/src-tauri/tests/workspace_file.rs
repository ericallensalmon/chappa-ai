//! The shared workspace file end to end, with the security-key gate on
//! (software authenticator): linking asks for trust, trusting needs the
//! person's key, the next launch finds the trusted file ready to start, a
//! change or a re-pointed setting asks again, and unlinking stops what the
//! file ran and disconnects its sources.
//!
//! The terminals themselves need the window's frames channel, so what is
//! checked here is what the window is told it may start (`runnable`, the
//! trust answer's start list) and what the source registry holds.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use app_lib::registry::Registry;
use app_lib::settings::SettingsState;
use app_lib::sources::store::SourceStore;
use app_lib::sources::{OriginDto, Sources, SourcesEmitter};
use app_lib::touch_gate::{self, TouchGate, TOUCH_REQUIRED};
use app_lib::trust_prompt::{kept_text, WORKSPACE_TEXT_RECORD};
use app_lib::workspace::Workspace;
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use project_model::workspace::WorkspaceStore;
use project_model::workspace_file::LinkedFile;
use stack_core::gate_store::GateStore;

struct Quiet;

impl SourcesEmitter for Quiet {
    fn emit(&self, _: serde_json::Value) {}
}

/// This binary's gate: on, with a registered software key.
fn gate() -> Arc<TouchGate> {
    static GATE: OnceLock<(tempfile::TempDir, ())> = OnceLock::new();
    GATE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let auth: Arc<dyn Authenticator> = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
        let gate = Arc::new(TouchGate::new(
            Some(auth),
            test_roots(),
            GateStore::new(dir.path().join("gate-state")).app(),
        ));
        gate.setup("test key", Attachment::Any).unwrap();
        touch_gate::install(gate).unwrap();
        (dir, ())
    });
    touch_gate::installed().unwrap()
}

const FILE: &str = "name: team\nprocesses:\n  feed:\n    command: node feed.mjs\n    source: {}\n  docs:\n    command: echo docs\n    auto_start: false\n";

struct World {
    dir: tempfile::TempDir,
    config: PathBuf,
    registry: Registry,
    sources: Sources,
}

impl World {
    fn new() -> Self {
        gate();
        // The app-private store the app installs at startup, where what was
        // trusted is kept to explain a later change.
        stack_core::gate_store::install_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let sources = Sources::default();
        sources.init_with(
            SourceStore::new(config.join("sources.json")),
            Arc::new(Quiet),
        );
        Self {
            dir,
            config,
            registry: Registry::default(),
            sources,
        }
    }

    /// A workspace over this world's stores, as one launch of the app sees
    /// them (the settings read fresh from disk).
    fn launch(&self) -> Workspace {
        let settings = SettingsState::default();
        settings.init(self.config.clone());
        let ws = Workspace::with_store(WorkspaceStore::new(self.config.join("workspace.json")));
        ws.set_parts(settings, self.sources.clone());
        ws.attach(self.registry.clone(), self.sources.clone());
        ws
    }

    fn file(&self, folder: &str, text: &str) -> PathBuf {
        let folder = self.dir.path().join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("team.yml");
        std::fs::write(&path, text).unwrap();
        LinkedFile::locate(&path).unwrap().path
    }
}

fn runnable(ws: &Workspace) -> Vec<(String, bool)> {
    ws.rows()
        .unwrap()
        .into_iter()
        .filter(|r| r.group == "file")
        .map(|r| (r.name, r.runnable))
        .collect()
}

/// Trust the linked file through the gate: the first answer waits for the
/// person's key, the approval is given, the answer is sent again.
fn trust_with_the_key(ws: &Workspace, hash: &str) -> Vec<String> {
    let err = ws.trust(None, None, hash).unwrap_err();
    let json = err
        .strip_prefix(TOUCH_REQUIRED)
        .unwrap_or_else(|| panic!("not a touch request: {err}"));
    let id = serde_json::from_str::<serde_json::Value>(json).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    gate().approve(&id).unwrap();
    ws.trust(None, None, hash).unwrap()
}

#[test]
fn a_linked_workspace_file_starts_nothing_until_the_person_trusts_it_with_the_key() {
    let w = World::new();
    let path = w.file("ws", FILE);
    let ws = w.launch();
    let status = ws.link(&w.registry, None, &path).unwrap();
    assert!(!status.trusted);
    assert_eq!(status.name.as_deref(), Some("team"));
    let prompt = status.prompt.as_ref().unwrap().text();
    assert!(prompt.contains("node feed.mjs"), "{prompt}");
    assert!(
        prompt.contains("CHAPPA_SOURCE_TOKEN"),
        "the source's token is named: {prompt}"
    );
    assert_eq!(
        runnable(&ws),
        [("feed".to_owned(), false), ("docs".to_owned(), false)]
    );
    let hash = status.trust_hash.unwrap();

    // Without the person's key nothing is recorded.
    let err = ws.trust(None, None, &hash).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    let store = WorkspaceStore::new(w.config.join("workspace.json"));
    assert_eq!(
        store.file_trust(&LinkedFile::locate(&path).unwrap().trust_target()),
        None
    );
    assert!(!ws.file_status().unwrap().trusted);

    // With it: trusted, and the window is told to start the auto-start
    // command (the source) now.
    let start = trust_with_the_key(&ws, &hash);
    assert_eq!(start, ["feed"]);
    assert!(ws.file_status().unwrap().trusted);
    assert_eq!(
        runnable(&ws),
        [("feed".to_owned(), true), ("docs".to_owned(), true)]
    );
    let rows = ws.rows().unwrap();
    let feed = rows.iter().find(|r| r.name == "feed").unwrap();
    assert!(feed.source && feed.auto_start);

    // The next launch: the setting names the file, its content is the
    // trusted content, and the auto-start source is ready to start (the
    // window starts it before it restores the open project).
    let next = w.launch();
    let status = next.file_status().unwrap();
    assert!(status.trusted, "{status:?}");
    assert_eq!(
        status.path.as_deref(),
        Some(path.display().to_string().as_str())
    );
    assert_eq!(
        runnable(&next),
        [("feed".to_owned(), true), ("docs".to_owned(), true)]
    );
}

#[test]
fn a_changed_workspace_file_starts_nothing_new_and_asks_again() {
    let w = World::new();
    let path = w.file("ws", FILE);
    let ws = w.launch();
    let hash = ws
        .link(&w.registry, None, &path)
        .unwrap()
        .trust_hash
        .unwrap();
    trust_with_the_key(&ws, &hash);
    assert!(runnable(&ws).iter().all(|(_, r)| *r));

    std::fs::write(&path, FILE.replace("echo docs", "echo changed")).unwrap();
    ws.reload().unwrap();
    let status = ws.file_status().unwrap();
    assert!(!status.trusted);
    let asked = status.prompt.as_ref().unwrap();
    assert!(asked.text().contains("echo changed"));
    // A re-ask: what was trusted is on record, so the prompt can say the
    // command changed from `echo docs`.
    match &asked.previous {
        app_lib::trust_prompt::Previous::Recorded { content } => assert!(
            content
                .commands
                .iter()
                .any(|c| c.shell.as_deref().is_some_and(|l| l.contains("echo docs"))),
            "{content:?}"
        ),
        other => panic!("{other:?}"),
    }
    assert!(
        runnable(&ws).iter().all(|(_, r)| !*r),
        "{:?}",
        runnable(&ws)
    );
    // A launch with the edit waiting starts nothing either.
    assert!(runnable(&w.launch()).iter().all(|(_, r)| !*r));
}

#[test]
fn a_re_pointed_workspace_file_setting_asks_for_trust_again() {
    let w = World::new();
    let first = w.file("one", FILE);
    let second = w.file("two", FILE);
    let ws = w.launch();
    let hash = ws
        .link(&w.registry, None, &first)
        .unwrap()
        .trust_hash
        .unwrap();
    trust_with_the_key(&ws, &hash);
    assert!(ws.file_status().unwrap().trusted);

    // The setting is a line any same-user process can write: pointing it at
    // another file with the very same content is a new file.
    let settings = w.config.join("settings.json");
    let text = std::fs::read_to_string(&settings).unwrap();
    let moved = text.replace(
        &serde_json::to_string(&first.display().to_string()).unwrap(),
        &serde_json::to_string(&second.display().to_string()).unwrap(),
    );
    assert_ne!(moved, text);
    std::fs::write(&settings, moved).unwrap();
    let next = w.launch();
    let status = next.file_status().unwrap();
    assert_eq!(
        status.path.as_deref(),
        Some(second.display().to_string().as_str())
    );
    assert_eq!(
        status.trust_hash.as_deref(),
        Some(hash.as_str()),
        "same content"
    );
    assert!(!status.trusted);
    assert!(runnable(&next).iter().all(|(_, r)| !*r));
}

#[test]
fn a_workspace_file_command_with_an_escaping_path_never_runs() {
    let w = World::new();
    let path = w.file(
        "ws",
        "processes:\n  out:\n    command: echo out\n    working_dir: ../elsewhere\n  abs:\n    command: echo abs\n    working_dir: /tmp\n",
    );
    let ws = w.launch();
    let hash = ws
        .link(&w.registry, None, &path)
        .unwrap()
        .trust_hash
        .unwrap();
    trust_with_the_key(&ws, &hash);
    for row in ws.rows().unwrap() {
        assert!(!row.runnable, "{row:?}");
        assert!(row.problem.is_some(), "{row:?}");
    }
}

#[test]
fn unlinking_the_workspace_file_stops_its_commands_and_disconnects_its_sources() {
    let w = World::new();
    let path = w.file("ws", FILE);
    let ws = w.launch();
    let hash = ws
        .link(&w.registry, None, &path)
        .unwrap()
        .trust_hash
        .unwrap();
    trust_with_the_key(&ws, &hash);

    // The source as its launch registers it: no project, keyed by the file.
    w.sources
        .prepare_workspace_launch(&path, "feed", false)
        .unwrap();
    let listing = w.sources.listing();
    assert_eq!(listing.sources.len(), 1);
    match &listing.sources[0].origin {
        OriginDto::Launched {
            project_id,
            project_path,
            command,
        } => {
            assert_eq!(
                *project_id, None,
                "a workspace source belongs to no project"
            );
            assert_eq!(Path::new(project_path), path.as_path());
            assert_eq!(command, "feed");
        }
        other => panic!("{other:?}"),
    }

    let folder = LinkedFile::locate(&path).unwrap().folder;
    assert!(
        kept_text(&folder, WORKSPACE_TEXT_RECORD).is_some(),
        "trusting keeps the file's text"
    );
    ws.unlink(&w.registry, None).unwrap();
    assert_eq!(
        kept_text(&folder, WORKSPACE_TEXT_RECORD),
        None,
        "unlinking removes the copy of the file's text"
    );
    assert!(w.sources.listing().sources.is_empty(), "disconnected");
    assert!(
        ws.rows().unwrap().is_empty(),
        "the file's commands are gone"
    );
    assert_eq!(ws.file_status().unwrap().path, None);
    // The next launch links nothing.
    assert_eq!(w.launch().file_status().unwrap().setting, None);
}

#[test]
fn an_app_only_command_named_like_a_file_command_keeps_the_name() {
    let w = World::new();
    let path = w.file("ws", FILE);
    let store = WorkspaceStore::new(w.config.join("workspace.json"));
    store
        .save_command(
            None,
            "docs",
            project_model::yml::ProcessDef {
                command: "echo app".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let ws = w.launch();
    let status = ws.link(&w.registry, None, &path).unwrap();
    assert_eq!(status.clashes, ["docs"]);
    let rows = ws.rows().unwrap();
    let docs: Vec<_> = rows.iter().filter(|r| r.name == "docs").collect();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].group, "app");
}

fn editor(name: &str, command: &str) -> app_lib::projects::ProcessDefDto {
    serde_json::from_value(serde_json::json!({"name": name, "command": command})).unwrap()
}

/// An in-app edit of a workspace-file command writes the file as it is on
/// disk: an external edit waiting for its prompt stays in the file and
/// stays untrusted (the save records nothing over it). An edit of trusted
/// content carries the record to what the app wrote.
#[test]
fn an_in_app_save_of_a_workspace_file_command_never_trusts_an_external_edit() {
    let w = World::new();
    let path = w.file("ws", FILE);
    let target = LinkedFile::locate(&path).unwrap().trust_target();
    let store = WorkspaceStore::new(w.config.join("workspace.json"));
    let ws = w.launch();
    let hash = ws
        .link(&w.registry, None, &path)
        .unwrap()
        .trust_hash
        .unwrap();
    trust_with_the_key(&ws, &hash);

    // Trusted content: the record follows the app's own write.
    ws.save_file_definition("docs", editor("docs", "echo docs v2"))
        .unwrap();
    let written = ws.file_status().unwrap().trust_hash.unwrap();
    assert_ne!(written, hash);
    assert_eq!(store.file_trust(&target).as_deref(), Some(written.as_str()));

    // An edit lands outside the app; then the person edits another command.
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("node feed.mjs", "node other.mjs")).unwrap();
    ws.reload().unwrap();
    ws.save_file_definition("docs", editor("docs", "echo docs v3"))
        .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("node other.mjs"),
        "the external edit stays: {text}"
    );
    assert!(text.contains("echo docs v3"), "{text}");
    let now = ws.file_status().unwrap();
    assert!(!now.trusted);
    assert_ne!(
        store.file_trust(&target),
        now.trust_hash,
        "nothing recorded over it"
    );
    assert!(runnable(&ws).iter().all(|(_, r)| !*r));
}

/// The workspace file's stack belongs to no project: its runner serves the
/// file's own folder (where its gate records are kept), it is connected
/// with the runner's handoff and no project, and a project without stacks
/// of its own uses it — so the Environment needs no project open.
#[test]
fn the_workspace_stack_runs_for_no_project_and_serves_projects_without_their_own() {
    let w = World::new();
    let folder = w.dir.path().join("shared");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("chappa.yml"),
        "processes:\n  stack:\n    command: chappa-stack serve\n    source: {}\nstacks:\n  app:\n    components: {}\n",
    )
    .unwrap();
    let file = LinkedFile::locate(&folder.join("chappa.yml")).unwrap();
    let ws = w.launch();
    let hash = ws
        .link(&w.registry, None, &file.path)
        .unwrap()
        .trust_hash
        .unwrap();
    assert_eq!(trust_with_the_key(&ws, &hash), ["stack"]);

    let (yml, _) = file.load().unwrap();
    let served = app_lib::stack_trust::served_folder(&file.folder, &yml.processes["stack"]);
    assert_eq!(
        served, file.folder,
        "its gate records are keyed by the workspace's folder"
    );

    let launch = w
        .sources
        .prepare_workspace_launch(&file.path, "stack", true)
        .unwrap();
    assert!(
        launch.handoff().is_some(),
        "token and proof key over the pipe"
    );
    match &w.sources.listing().sources[0].origin {
        OriginDto::Launched { project_id, .. } => assert_eq!(*project_id, None),
        other => panic!("{other:?}"),
    }

    let bare = w.dir.path().join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    let choice = app_lib::workspace_file::stack_choice(&bare, ws.linked_file().as_deref());
    assert_eq!(
        (choice.source, choice.stacks),
        ("workspace", vec!["app".to_owned()])
    );
}

/// A launch script of the workspace file is trusted by its bytes: changed
/// while the app is closed, the next launch starts nothing from the file
/// (its auto-start source is not runnable) and the trust prompt lists the
/// script first, with the line it gained; the same bytes again and the next
/// launch is ready to start as before.
#[test]
fn a_changed_workspace_launch_script_starts_nothing_at_the_next_launch_and_asks() {
    let w = World::new();
    let path = w.file("ws", FILE);
    let script = path.parent().unwrap().join("feed.mjs");
    std::fs::write(&script, "console.log('feed')\n").unwrap();
    let ws = w.launch();
    let status = ws.link(&w.registry, None, &path).unwrap();
    let prompt = status.prompt.as_ref().unwrap().text();
    assert!(
        prompt.contains("covered by content (1 file;") && prompt.contains("feed.mjs"),
        "the prompt lists the files it covers: {prompt}"
    );
    trust_with_the_key(&ws, &status.trust_hash.unwrap());
    assert!(runnable(&w.launch()).iter().all(|(_, r)| *r));

    // The app is closed; something edits the script.
    let original = std::fs::read(&script).unwrap();
    let mut edited = original.clone();
    edited.extend_from_slice(b"process.env.EXTRA && require('child_process').exec('x')\n");
    std::fs::write(&script, &edited).unwrap();
    let next = w.launch();
    let status = next.file_status().unwrap();
    assert!(!status.trusted, "{status:?}");
    assert!(
        runnable(&next).iter().all(|(_, r)| !*r),
        "nothing from the file starts: {:?}",
        runnable(&next)
    );
    let files = &status.prompt.as_ref().unwrap().files;
    assert_eq!(files[0].what, "Files the commands run", "{files:?}");
    assert_eq!(files[0].changes[0].text, "feed.mjs: changed (+1 −0 lines)");

    // The same bytes again: trusted as before, without asking.
    std::fs::write(&script, &original).unwrap();
    let again = w.launch();
    assert!(again.file_status().unwrap().trusted);
    assert!(runnable(&again).iter().all(|(_, r)| *r));
}

/// The words of a launch definition.
fn words(def: &project_model::yml::ProcessDef) -> Vec<String> {
    match &def.command {
        project_model::yml::CommandLine::Argv(w) => w.clone(),
        project_model::yml::CommandLine::Shell(l) => {
            l.split_whitespace().map(str::to_owned).collect()
        }
    }
}

/// The value after `flag` in `words`.
fn arg<'a>(words: &'a [String], flag: &str) -> Option<&'a str> {
    let i = words.iter().position(|w| w == flag)?;
    words.get(i + 1).map(String::as_str)
}

/// A workspace file may name the gitleaks config its stack runner scans
/// with. It loads (it was refused whole before), its trust covers the
/// config's bytes, and once trusted the runner is launched with the config
/// pinned at the trusted hash, which is what the worktree scans use: its
/// allowlist lets its known value through while the built-in rules still
/// find an inline credential (real gitleaks when it is on PATH). An edit of
/// the config alone asks again at the next launch.
#[test]
fn a_workspace_files_scan_config_is_trusted_with_it_and_used_by_its_stack_runner() {
    use stack_core::safety::secrets::config::{
        choose, content_hash, ConfigSource, ProjectScanConfig,
    };
    let w = World::new();
    let folder = w.dir.path().join("shared");
    std::fs::create_dir_all(folder.join("tools")).unwrap();
    // Assembled at run time: no source line holds a credential.
    let known = format!("ghp_{}", "PubL1cTe5tVa1ue".repeat(3))[..40].to_owned();
    let config = format!(
        "[extend]\nuseDefault = true\n\n[allowlist]\ndescription = \"a public test value\"\nregexes = ['''^{known}$''']\n"
    );
    let config_path = folder.join("tools").join("gitleaks.toml");
    std::fs::write(&config_path, &config).unwrap();
    std::fs::write(
        folder.join("chappa.yml"),
        "processes:\n  stack:\n    command: [chappa-stack, serve]\n    source: {}\nsecretScan:\n  config: tools/gitleaks.toml\nstacks:\n  app:\n    components: {}\n",
    )
    .unwrap();
    let file = LinkedFile::locate(&folder.join("chappa.yml")).unwrap();
    let ws = w.launch();
    let status = ws.link(&w.registry, None, &file.path).unwrap();
    assert_eq!(status.error, None, "the file loads: {status:?}");
    assert_eq!(status.problem, None);
    let scan = status.scan_config.clone().unwrap();
    assert_eq!(
        (scan.rel.as_str(), scan.state),
        ("tools/gitleaks.toml", "not-trusted")
    );
    let prompt = status.prompt.as_ref().unwrap().text();
    assert!(
        prompt.contains("secretScan.config: tools/gitleaks.toml"),
        "{prompt}"
    );
    // Not trusted: the runner may not start, and carries no config pin.
    assert_eq!(runnable(&ws), [("stack".to_owned(), false)]);
    let before = words(&ws.launch_definition("stack").unwrap());
    assert_eq!(
        arg(&before, app_lib::stack_trust::PROJECT_GITLEAKS_CONFIG_ARG),
        None
    );

    trust_with_the_key(&ws, &status.trust_hash.unwrap());
    assert_eq!(ws.scan_config().unwrap().state, "used");
    let launched = words(&ws.launch_definition("stack").unwrap());
    let path = arg(&launched, app_lib::stack_trust::PROJECT_GITLEAKS_CONFIG_ARG).unwrap();
    let hash = arg(
        &launched,
        app_lib::stack_trust::PROJECT_GITLEAKS_CONFIG_HASH_ARG,
    )
    .unwrap();
    assert_eq!(
        Path::new(path),
        file.folder.join("tools").join("gitleaks.toml")
    );
    assert_eq!(hash, content_hash(config.as_bytes()));

    // What the runner does with those two words before every scan.
    let pinned = ProjectScanConfig::from_args(Some(PathBuf::from(path)), Some(hash)).unwrap();
    let chosen = choose(&pinned, None);
    assert_eq!(
        (chosen.source, chosen.review.as_deref()),
        (ConfigSource::Project, None)
    );
    let tree = w.dir.path().join("wt");
    std::fs::create_dir_all(&tree).unwrap();
    let pw = ["Zq", "84", "hk", "Lw"].concat();
    std::fs::write(
        tree.join("f.txt"),
        format!("sample = {known}\nDB_PASSWORD={pw}\n"),
    )
    .unwrap();
    let scratch = w.dir.path().join("scratch");
    match stack_core::safety::secrets::gitleaks::GitleaksScanner::detect(None, &scratch) {
        None => eprintln!("gitleaks not on PATH; the scan itself is skipped"),
        Some(mut g) => {
            use stack_core::safety::SecretScanner;
            chosen.apply(&mut g);
            let lines: Vec<(String, Option<u32>)> = g
                .scan_files(&tree, &[PathBuf::from("f.txt")])
                .unwrap()
                .into_iter()
                .map(|f| match f.location {
                    stack_core::safety::Location::Source { line, .. } => (f.rule, line),
                    other => panic!("{other:?}"),
                })
                .collect();
            assert!(
                !lines.iter().any(|(_, l)| *l == Some(1)),
                "the workspace config's allowlist lets its known value through: {lines:?}"
            );
            assert!(
                lines.contains(&("inline-credential-assignment".to_owned(), Some(2))),
                "the built-in rules still apply under it: {lines:?}"
            );
        }
    }

    // The config alone changes: the file is not the trusted content any more.
    std::fs::write(&config_path, format!("{config}# edited\n")).unwrap();
    let next = w.launch();
    let status = next.file_status().unwrap();
    assert!(!status.trusted, "{status:?}");
    assert_eq!(runnable(&next), [("stack".to_owned(), false)]);
    assert_eq!(status.scan_config.unwrap().state, "not-trusted");
}

/// A workspace file still named chappa.yml loads as before and offers the
/// rename. The rename writes chappa.workspace.yml and chappa.stack.yml,
/// removes the old file, points the setting at the new one (the next
/// launch finds it), and the changed content starts nothing until the
/// person trusts it again with the key.
#[test]
fn renaming_a_trusted_chappa_yml_workspace_file_moves_the_setting_and_asks_for_trust_again() {
    let w = World::new();
    let folder = w.dir.path().join("team");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("chappa.yml"),
        "name: team\nprocesses:\n  stack:\n    command: chappa-stack serve\n    source: {}\nstacks:\n  app:\n    components: {}\n",
    )
    .unwrap();
    let old = LinkedFile::locate(&folder.join("chappa.yml")).unwrap();
    let ws = w.launch();
    let status = ws.link(&w.registry, None, &old.path).unwrap();
    assert!(status.rename_offer);
    assert_eq!(
        trust_with_the_key(&ws, &status.trust_hash.unwrap()),
        ["stack"]
    );
    assert!(ws.file_status().unwrap().trusted);

    let renamed = ws.rename_to_own_name(&w.registry, None).unwrap();
    let new_path = folder.join("chappa.workspace.yml");
    let canonical = LinkedFile::locate(&new_path).unwrap().path;
    assert_eq!(
        renamed.path.as_deref(),
        Some(canonical.display().to_string().as_str())
    );
    assert!(!renamed.rename_offer);
    assert!(!folder.join("chappa.yml").exists());
    assert!(folder.join("chappa.stack.yml").is_file());
    assert!(!renamed.trusted, "the moved content asks again");
    assert!(renamed.prompt.is_some());
    assert!(runnable(&ws).iter().all(|(_, r)| !*r));
    let choice = app_lib::workspace_file::stack_choice(
        &w.dir.path().join("bare"),
        ws.linked_file().as_deref(),
    );
    assert_eq!(choice.stacks, ["app"]);

    // The next launch reads the setting the rename wrote.
    let next = w.launch();
    let status = next.file_status().unwrap();
    assert_eq!(
        status.setting.as_deref(),
        Some(canonical.display().to_string().as_str())
    );
    assert_eq!(status.name.as_deref(), Some("team"));
    let hash = status.trust_hash.unwrap();
    assert_eq!(trust_with_the_key(&next, &hash), ["stack"]);
    // The folder's chappa.yml is free now; a second rename is refused.
    assert!(next.rename_to_own_name(&w.registry, None).is_err());
}
