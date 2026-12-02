//! How a launched source is held to what the person trusted, run for real:
//! a Node source runs under Node's permission model with the app's load
//! check (it reads nothing outside its folder, starts no program or worker
//! it did not declare, and loads no module that is not one of the trusted
//! files as they were), and a source the app cannot hold that way is
//! trusted by its whole folder, so any change there asks again.
//!
//! The run-time checks need `node` with the permission model and load
//! hooks; without it each says so, and checks the fallback (the whole
//! folder) instead.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::sources::guard::Hold;
use app_lib::sources::identity::{ADDR_ENV, TOKEN_ENV};
use app_lib::sources::store::SourceStore;
use app_lib::sources::{
    source_trust_hash, LaunchContent, SourceCommand, SourceStatus, Sources, SourcesEmitter,
};
use serde_json::Value;
use term_core::pty::PtySpec;

struct Quiet(Mutex<Vec<Value>>);

impl SourcesEmitter for Quiet {
    fn emit(&self, payload: Value) {
        self.0.lock().unwrap().push(payload);
    }
}

fn node_on_path() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn started(config: &Path) -> Sources {
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(config.join("sources.json")),
        Arc::new(Quiet(Mutex::new(Vec::new()))),
    );
    sources
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// The launch the app would make of `words` as source `name` of `project`,
/// with `needs` declared.
fn guarded(
    sources: &Sources,
    project: &Path,
    name: &str,
    words: &[String],
    needs: &[&str],
) -> Result<PtySpec, String> {
    sources.prepare_launch(1, project, name, false).unwrap();
    let mut spec = PtySpec {
        command: words[0].clone(),
        args: words[1..].to_vec(),
        cwd: Some(project.to_path_buf()),
        env: Vec::new(),
        cols: 80,
        rows: 24,
        handoff: None,
        run_as: None,
    };
    sources.guard_launch(
        project,
        name,
        project,
        &SourceCommand::argv(words, needs),
        &mut spec,
    )?;
    Ok(spec)
}

fn command_of(spec: &PtySpec) -> Command {
    let mut c = Command::new(&spec.command);
    c.args(&spec.args)
        .current_dir(spec.cwd.as_ref().unwrap())
        .env_remove("NODE_OPTIONS");
    for (k, v) in &spec.env {
        c.env(k, v);
    }
    c
}

/// Run the spec to its end; its `RESULT` line.
fn result_of(spec: &PtySpec) -> String {
    let out = command_of(spec).output().expect("run the source");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("RESULT ").map(str::to_owned))
        .unwrap_or_else(|| {
            panic!(
                "no result; stdout: {stdout}; stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        })
}

/// A probe source: does the one thing `argv[2]` names and prints what
/// happened.
const PROBE: &str = r#"import { readFileSync } from "node:fs";
const [check, arg, mode] = process.argv.slice(2);
async function run() {
  switch (check) {
    case "read":
      return readFileSync(arg, "utf8").trim();
    case "spawn": {
      const { execFileSync } = await import("node:child_process");
      return execFileSync(process.execPath, ["-e", "console.log('child ran')"]).toString().trim();
    }
    case "worker": {
      const { Worker } = await import("node:worker_threads");
      const options = mode === "own-options" ? { execArgv: [], env: {} } : {};
      return await new Promise((resolve, reject) => {
        const w = new Worker(new URL("./work.mjs", import.meta.url), options);
        w.on("message", resolve);
        w.on("error", reject);
      });
    }
    case "import": {
      const name = arg;
      return (await import(name)).value;
    }
  }
  return "unknown check";
}
run().then(
  (v) => console.log("RESULT ok " + v),
  (e) => console.log("RESULT denied " + (e.code ?? "") + " " + e.message),
);
"#;

/// A project holding the probe source in `src/`, a worker entry and a
/// module it loads by a computed name, a module elsewhere in the project
/// that nothing imports, and a file outside the project.
fn probe_project(dir: &Path) -> (PathBuf, PathBuf) {
    let project = dir.join("project");
    let src = project.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(project.join("elsewhere")).unwrap();
    std::fs::write(src.join("probe.mjs"), PROBE).unwrap();
    std::fs::write(src.join("data.txt"), "inside\n").unwrap();
    std::fs::write(
        src.join("work.mjs"),
        "import { parentPort } from \"node:worker_threads\";\nimport { value } from \"./late.mjs\";\nparentPort.postMessage(\"worker ran \" + value);\n",
    )
    .unwrap();
    std::fs::write(src.join("late.mjs"), "export const value = \"late\";\n").unwrap();
    std::fs::write(
        project.join("elsewhere").join("x.mjs"),
        "export const value = \"elsewhere\";\n",
    )
    .unwrap();
    let outside = dir.join("outside.txt");
    std::fs::write(&outside, "secret\n").unwrap();
    (project, outside)
}

fn probe_words(project: &Path, check: &[&str]) -> Vec<String> {
    let mut w = vec![
        "node".to_owned(),
        project.join("src").join("probe.mjs").display().to_string(),
    ];
    w.extend(check.iter().map(|s| s.to_string()));
    w
}

/// Whether this Node can hold a source. When it cannot, the launch must
/// fall back to the whole folder, and the prompt must say so.
fn enforced_here(project: &Path) -> bool {
    let content = LaunchContent::read(
        project,
        project,
        &SourceCommand::argv(&probe_words(project, &[]), &[]),
    )
    .unwrap();
    match &content.hold {
        Hold::Enforced(_) => true,
        Hold::WholeFolder { why } => {
            eprintln!("skipping the run-time checks: {why}");
            assert!(why.contains("permission model"), "{why}");
            assert!(content.hold_entry().contains("trusted by its whole folder"));
            false
        }
        Hold::Runner => panic!("not the runner"),
    }
}

/// A Node source reads inside its folder and nothing outside it, at run
/// time, whatever its code asks for; the guard's own files live in the
/// app's folder, read-only, not in the project.
#[test]
fn a_node_source_reads_nothing_outside_its_folder_at_run_time() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, outside) = probe_project(dir.path());
    if !enforced_here(&project) {
        return;
    }
    let sources = started(&dir.path().join("config"));
    let inside = project.join("src").join("data.txt");
    let spec = guarded(
        &sources,
        &project,
        "probe",
        &probe_words(&project, &["read", &inside.display().to_string()]),
        &[],
    )
    .unwrap();
    assert_eq!(result_of(&spec), "ok inside");
    assert!(spec.args.iter().any(|a| a == "--permission"), "{spec:?}");

    let spec = guarded(
        &sources,
        &project,
        "probe",
        &probe_words(&project, &["read", &outside.display().to_string()]),
        &[],
    )
    .unwrap();
    let r = result_of(&spec);
    assert!(r.starts_with("denied ERR_ACCESS_DENIED"), "{r}");

    let guard = sources.guard_dir().unwrap();
    assert!(guard.starts_with(dir.path().join("config")));
    let hooks: Vec<PathBuf> = std::fs::read_dir(&guard)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "mjs"))
        .collect();
    assert_eq!(hooks.len(), 1);
    assert!(std::fs::metadata(&hooks[0])
        .unwrap()
        .permissions()
        .readonly());
    assert!(!std::fs::read_dir(&project)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains("guard")));
    sources.shutdown();
}

/// Starting a program is refused unless the source declares
/// `child_process`; a source that declares it is trusted by its whole
/// folder instead, and the prompt says so and why.
#[test]
fn a_node_source_starts_no_program_unless_it_declares_child_process() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = probe_project(dir.path());
    let sources = started(&dir.path().join("config"));
    if enforced_here(&project) {
        let spec = guarded(
            &sources,
            &project,
            "probe",
            &probe_words(&project, &["spawn"]),
            &[],
        )
        .unwrap();
        let r = result_of(&spec);
        assert!(r.starts_with("denied ERR_ACCESS_DENIED"), "{r}");
    }
    let spec = guarded(
        &sources,
        &project,
        "probe",
        &probe_words(&project, &["spawn"]),
        &["child_process"],
    )
    .unwrap();
    assert_eq!(result_of(&spec), "ok child ran");
    let content = LaunchContent::read(
        &project,
        &project,
        &SourceCommand::argv(&probe_words(&project, &[]), &["child_process"]),
    )
    .unwrap();
    assert!(content.hold.is_whole_folder());
    let entry = content.hold_entry();
    assert!(entry.contains("trusted by its whole folder"), "{entry}");
    assert!(entry.contains("declares child_process"), "{entry}");
    sources.shutdown();
}

/// A worker thread is refused unless the source declares `worker`; a
/// declared worker runs, its entry and what it imports checked like every
/// other module.
#[test]
fn a_node_source_starts_no_worker_unless_it_declares_worker() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = probe_project(dir.path());
    if !enforced_here(&project) {
        return;
    }
    let sources = started(&dir.path().join("config"));
    let spec = guarded(
        &sources,
        &project,
        "probe",
        &probe_words(&project, &["worker"]),
        &[],
    )
    .unwrap();
    let r = result_of(&spec);
    assert!(r.starts_with("denied ERR_ACCESS_DENIED"), "{r}");

    let spec = guarded(
        &sources,
        &project,
        "probe",
        &probe_words(&project, &["worker"]),
        &["worker"],
    )
    .unwrap();
    assert_eq!(result_of(&spec), "ok worker ran late");
    sources.shutdown();
}

/// What a source loads is checked when it loads, whatever the scan saw: a
/// module loaded by a computed name runs while it is the trusted file and
/// is refused once it changed; a module the trust does not cover is
/// refused; and a worker's imports are refused the same way, even when the
/// worker is started with options of its own.
#[test]
fn a_module_changed_since_trust_is_refused_when_it_loads() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = probe_project(dir.path());
    if !enforced_here(&project) {
        return;
    }
    let sources = started(&dir.path().join("config"));
    let late = project.join("src").join("late.mjs");

    // Unchanged: it loads.
    let spec = guarded(
        &sources,
        &project,
        "probe",
        &probe_words(&project, &["import", "./late.mjs"]),
        &[],
    )
    .unwrap();
    assert_eq!(result_of(&spec), "ok late");

    // Changed after it was read for the trust: refused at load.
    std::fs::write(&late, "export const value = \"swapped\";\n").unwrap();
    let r = result_of(&spec);
    assert!(r.starts_with("denied ERR_CHAPPA_UNTRUSTED_MODULE"), "{r}");
    assert!(r.contains("changed since this source was trusted"), "{r}");

    // Inside the project but not part of what it runs: refused.
    let spec = guarded(
        &sources,
        &project,
        "probe",
        &probe_words(&project, &["import", "../elsewhere/x.mjs"]),
        &[],
    )
    .unwrap();
    let r = result_of(&spec);
    assert!(r.starts_with("denied ERR_CHAPPA_UNTRUSTED_MODULE"), "{r}");
    assert!(r.contains("not one of the files"), "{r}");

    // A declared worker whose import changed after the read: refused, with
    // or without options of its own.
    std::fs::write(&late, "export const value = \"late\";\n").unwrap();
    for mode in ["default", "own-options"] {
        let spec = guarded(
            &sources,
            &project,
            "probe",
            &probe_words(&project, &["worker", "-", mode]),
            &["worker"],
        )
        .unwrap();
        assert_eq!(result_of(&spec), "ok worker ran late", "{mode}");
        std::fs::write(&late, "export const value = \"swapped\";\n").unwrap();
        let r = result_of(&spec);
        assert!(r.contains("was not loaded"), "{mode}: {r}");
        std::fs::write(&late, "export const value = \"late\";\n").unwrap();
    }
    sources.shutdown();
}

fn wait_for<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The fixture source and the helpers it imports, copied into the project.
fn fixture_in(project: &Path) -> PathBuf {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                copy(&p, &to.join(e.file_name()));
            } else {
                std::fs::copy(&p, to.join(e.file_name())).unwrap();
            }
        }
    }
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sources");
    copy(
        &sources.join("fixture"),
        &project.join("sources").join("fixture"),
    );
    copy(&sources.join("lib"), &project.join("sources").join("lib"));
    project.join("sources").join("fixture").join("index.mjs")
}

/// A child killed when the test ends.
struct Reaper(std::process::Child);

impl Drop for Reaper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Launch the fixture as the app does: address and token, the guarded
/// command line, then the spawn.
fn launch_fixture(
    sources: &Sources,
    project: &Path,
    script: &Path,
    needs: &[&str],
    term: u32,
) -> Reaper {
    let launch = sources
        .prepare_launch(7, project, "fixture-source", false)
        .unwrap();
    let words = vec!["node".to_owned(), script.display().to_string()];
    let mut spec = PtySpec {
        command: "node".to_owned(),
        args: vec![script.display().to_string()],
        cwd: Some(project.to_path_buf()),
        env: launch.env(),
        cols: 80,
        rows: 24,
        handoff: None,
        run_as: None,
    };
    sources
        .guard_launch(
            project,
            "fixture-source",
            project,
            &SourceCommand::argv(&words, needs),
            &mut spec,
        )
        .unwrap();
    let mut c = command_of(&spec);
    c.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    assert!(spec.env.iter().any(|(k, _)| k == ADDR_ENV));
    assert!(spec.env.iter().any(|(k, _)| k == TOKEN_ENV));
    let child = c.spawn().expect("spawn the fixture source");
    sources.launched(project, "fixture-source", term);
    Reaper(child)
}

/// The fixture, launched held by Node, comes up for review with the prompt
/// saying how it is held, runs once trusted, and comes back up trusted when
/// relaunched unchanged.
#[test]
fn an_unchanged_enforced_source_runs_and_stays_trusted() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    stack_core::gate_store::install_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let script = fixture_in(&project);
    let sources = started(&dir.path().join("config"));
    let enforced = matches!(
        LaunchContent::read(
            &project,
            &project,
            &SourceCommand::argv(&words(&["node", &script.display().to_string()]), &[]),
        )
        .unwrap()
        .hold,
        Hold::Enforced(_)
    );
    let child = launch_fixture(&sources, &project, &script, &[], 1);
    let (id, trust) = wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview).then(|| (s.id.clone(), s.trust.clone().unwrap()))
    });
    let listed = trust.content.join("\n");
    if enforced {
        assert!(
            listed.contains("How it is held: enforced by Node v"),
            "{listed}"
        );
        assert!(listed.contains("identity.mjs"), "{listed}");
    } else {
        eprintln!("this Node cannot hold a source: checking the whole-folder fallback");
        assert!(listed.contains("trusted by its whole folder"), "{listed}");
    }
    sources.trust_answer(&id, true, &trust.hash).unwrap();
    let up = |sources: &Sources| {
        wait_for("up and trusted", Duration::from_secs(20), || {
            let s = &sources.listing().sources[0];
            (s.status == SourceStatus::Up && s.trusted).then_some(())
        })
    };
    up(&sources);
    drop(child);
    sources.process_gone(&project, "fixture-source", "stopped by the test");
    let _child = launch_fixture(&sources, &project, &script, &[], 2);
    up(&sources);
    sources.shutdown();
}

/// A source the app cannot hold to its files (here: Node that declares it
/// starts programs) is trusted by its whole folder: a file anywhere in the
/// folder changing while it runs stops it being trusted, and its relaunch
/// asks again, naming the file.
#[test]
fn a_whole_folder_source_stops_being_trusted_when_its_folder_changes() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    stack_core::gate_store::install_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let script = fixture_in(&project);
    std::fs::create_dir_all(project.join("docs")).unwrap();
    std::fs::write(project.join("docs").join("notes.txt"), "one\n").unwrap();
    let sources = started(&dir.path().join("config"));
    let child = launch_fixture(&sources, &project, &script, &["child_process"], 1);
    let (id, trust) = wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview).then(|| (s.id.clone(), s.trust.clone().unwrap()))
    });
    let listed = trust.content.join("\n");
    assert!(listed.contains("trusted by its whole folder"), "{listed}");
    assert!(listed.contains("notes.txt"), "{listed}");
    sources.trust_answer(&id, true, &trust.hash).unwrap();
    wait_for("up and trusted", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::Up && s.trusted).then_some(())
    });
    assert!(sources.is_content_trusted(&project, "fixture-source"));

    // A file the source never names changes while it runs.
    std::fs::write(project.join("docs").join("notes.txt"), "one\ntwo\n").unwrap();
    wait_for("no longer trusted", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (!s.trusted && s.status == SourceStatus::NeedsReview).then_some(())
    });
    assert!(!sources.is_content_trusted(&project, "fixture-source"));
    let err = sources.trust_answer(&id, true, &trust.hash).unwrap_err();
    assert!(err.contains("changed after it was launched"), "{err}");

    drop(child);
    sources.process_gone(&project, "fixture-source", "stopped by the test");
    let _child = launch_fixture(&sources, &project, &script, &["child_process"], 2);
    let (_, again) = wait_for("needs review again", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview && s.trust.as_ref()?.hash != trust.hash)
            .then(|| (s.id.clone(), s.trust.clone().unwrap()))
    });
    assert!(
        again.content[0].contains("notes.txt: changed (+1 −0 lines)"),
        "{:?}",
        again.content
    );

    // Trusted again, then a change lands after the launch read but before
    // the source has said who it is: it never comes up trusted.
    sources
        .trust_answer(&sources.listing().sources[0].id, true, &again.hash)
        .unwrap();
    wait_for("up and trusted", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::Up && s.trusted).then_some(())
    });
    drop(_child);
    sources.process_gone(&project, "fixture-source", "stopped by the test");
    let launch = sources
        .prepare_launch(7, &project, "fixture-source", false)
        .unwrap();
    let words = vec!["node".to_owned(), script.display().to_string()];
    let mut spec = PtySpec {
        command: "node".to_owned(),
        args: vec![script.display().to_string()],
        cwd: Some(project.clone()),
        env: launch.env(),
        cols: 80,
        rows: 24,
        handoff: None,
        run_as: None,
    };
    sources
        .guard_launch(
            &project,
            "fixture-source",
            &project,
            &SourceCommand::argv(&words, &["child_process"]),
            &mut spec,
        )
        .unwrap();
    std::fs::write(project.join("docs").join("notes.txt"), "one\ntwo\nthree\n").unwrap();
    // Long enough for the watcher's debounce and the re-read.
    std::thread::sleep(Duration::from_secs(3));
    let mut c = command_of(&spec);
    c.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let _late = Reaper(c.spawn().unwrap());
    sources.launched(&project, "fixture-source", 3);
    let s = wait_for("the manifest read", Duration::from_secs(20), || {
        let s = sources.listing().sources[0].clone();
        (s.status == SourceStatus::NeedsReview).then_some(s)
    });
    assert!(!s.trusted);
    assert!(
        s.last_error
            .as_deref()
            .unwrap_or("")
            .contains("changed while it ran"),
        "{:?}",
        s.last_error
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(!sources.listing().sources[0].trusted);
    sources.shutdown();
}

/// A source in another language is trusted by its whole folder: a change
/// to any file in the folder is a different trust; the installed
/// dependencies, git's store and the app's own records are not part of it.
#[test]
fn a_source_in_another_language_asks_again_when_any_file_in_its_folder_changes() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::create_dir_all(project.join("docs")).unwrap();
    std::fs::write(project.join("src").join("feed.py"), "print('hi')\n").unwrap();
    std::fs::write(project.join("docs").join("notes.md"), "notes\n").unwrap();
    let command = SourceCommand::argv(&words(&["python3", "src/feed.py"]), &[]);
    let hash = || {
        let content = LaunchContent::read(&project, &project, &command).unwrap();
        source_trust_hash("manifest", Some(&content))
    };
    let first = LaunchContent::read(&project, &project, &command).unwrap();
    assert!(first.hold.is_whole_folder());
    let entry = first.hold_entry();
    assert!(entry.contains("trusted by its whole folder"), "{entry}");
    assert!(entry.contains("its program is not Node"), "{entry}");
    let trusted = hash();
    assert_eq!(hash(), trusted, "unchanged, the same trust");

    for skipped in ["node_modules", ".git", ".work"] {
        std::fs::create_dir_all(project.join(skipped)).unwrap();
        std::fs::write(project.join(skipped).join("x"), "x\n").unwrap();
        assert_eq!(hash(), trusted, "{skipped} is not part of it");
    }

    std::fs::write(project.join("docs").join("notes.md"), "notes\nmore\n").unwrap();
    assert_ne!(hash(), trusted, "a file the script never names");
    std::fs::write(project.join("docs").join("notes.md"), "notes\n").unwrap();
    assert_eq!(hash(), trusted);
    std::fs::write(project.join("new.txt"), "x\n").unwrap();
    assert_ne!(hash(), trusted, "a file added anywhere");
}

/// A command the app cannot run as Node alone is held by its whole folder:
/// a shell line with something in it for the shell, or options handed to
/// Node before the script (which could lift the permission model). A plain
/// line or a list runs held by Node.
#[test]
fn a_command_the_app_cannot_run_as_node_alone_is_held_by_its_whole_folder() {
    use project_model::yml::{CommandLine, ProcessDef, SourceOptions};
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = probe_project(dir.path());
    let held = |command: CommandLine| {
        let def = ProcessDef {
            command,
            source: Some(SourceOptions::default()),
            ..Default::default()
        };
        LaunchContent::read(&project, &project, &SourceCommand::of(&def).unwrap())
            .unwrap()
            .hold
    };
    for line in [
        "node src/probe.mjs && node src/other.mjs",
        "node src/probe.mjs > log.txt",
        "node $SCRIPT",
    ] {
        let hold = held(CommandLine::Shell(line.into()));
        assert!(
            matches!(&hold, Hold::WholeFolder { why } if why.contains("through the shell")),
            "{line}: {hold:?}"
        );
    }
    let hold = held(CommandLine::Argv(words(&[
        "node",
        "--allow-fs-read=*",
        "src/probe.mjs",
    ])));
    assert!(
        matches!(&hold, Hold::WholeFolder { why } if why.contains("options to Node")),
        "{hold:?}"
    );
    if enforced_here(&project) {
        assert!(matches!(
            held(CommandLine::Shell("node src/probe.mjs".into())),
            Hold::Enforced(_)
        ));
        assert!(matches!(
            held(CommandLine::Argv(words(&["node", "src/probe.mjs"]))),
            Hold::Enforced(_)
        ));
    }
}

/// What a source declares it needs is part of its trust and shown in the
/// prompt; an unknown need starts nothing.
#[test]
fn declared_needs_appear_in_the_prompt_and_change_the_hash() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = probe_project(dir.path());
    let read = |needs: &[&str]| {
        LaunchContent::read(
            &project,
            &project,
            &SourceCommand::argv(&probe_words(&project, &[]), needs),
        )
        .unwrap()
    };
    let none = read(&[]);
    let worker = read(&["worker"]);
    let write = read(&["fs_write:out"]);
    let hashes = [
        source_trust_hash("m", Some(&none)),
        source_trust_hash("m", Some(&worker)),
        source_trust_hash("m", Some(&write)),
    ];
    assert_ne!(hashes[0], hashes[1]);
    assert_ne!(hashes[0], hashes[2]);
    assert_ne!(hashes[1], hashes[2]);
    assert!(none.hold_entry().contains("It declares no needs."));
    assert!(worker
        .hold_entry()
        .contains("It declares it needs: worker."));
    assert!(write
        .hold_entry()
        .contains("It declares it needs: fs_write:out."));
    if matches!(worker.hold, Hold::Enforced(_)) {
        assert!(worker.hold_entry().contains("start worker threads"));
        assert!(write.hold_entry().contains("write in out"));
    }

    let sources = started(&dir.path().join("config"));
    let err = guarded(
        &sources,
        &project,
        "probe",
        &probe_words(&project, &[]),
        &["network"],
    )
    .unwrap_err();
    assert!(err.contains("unknown need `network`"), "{err}");
    sources.shutdown();
}
