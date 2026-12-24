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

/// A settings file outside the folder is read only when the source declares
/// exactly it, and the source is not started while other users can read the
/// file, while it is a link, or when it is one of the app's own.
#[test]
fn a_node_source_reads_a_declared_settings_file_only_while_it_is_the_persons_alone() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, outside) = probe_project(dir.path());
    let config = dir.path().join("config");
    let sources = started(&config);
    let settings = dir.path().join("settings.json");
    stack_core::owner_only::write_new(&settings, b"mine").unwrap();
    let launch = |read: &Path, need: &Path| {
        let read = read.display().to_string();
        guarded(
            &sources,
            &project,
            "probe",
            &probe_words(&project, &["read", &read]),
            &[&format!("fs_read:{}", need.display())],
        )
    };
    if enforced_here(&project) {
        assert_eq!(result_of(&launch(&settings, &settings).unwrap()), "ok mine");
        // Declaring one file lets in no other.
        let r = result_of(&launch(&outside, &settings).unwrap());
        assert!(r.starts_with("denied ERR_ACCESS_DENIED"), "{r}");
    }

    let missing = dir.path().join("missing.json");
    assert!(launch(&missing, &missing)
        .unwrap_err()
        .contains("does not exist"));
    assert!(launch(&project, &project)
        .unwrap_err()
        .contains("not a plain file"));
    let own = config.join("control-token");
    std::fs::create_dir_all(&config).unwrap();
    stack_core::owner_only::write_new(&own, b"app").unwrap();
    assert!(launch(&own, &own)
        .unwrap_err()
        .contains("the app's own files"));

    // `outside` was made like any file, open to whoever its folder is; on
    // Unix that is spelled out, so the umask does not decide.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&settings, &link).unwrap();
        assert!(launch(&link, &link)
            .unwrap_err()
            .contains("not a plain file"));
    }
    let err = launch(&outside, &outside).unwrap_err();
    assert!(err.contains("other users can read"), "{err}");

    let content = LaunchContent::read(
        &project,
        &project,
        &SourceCommand::argv(&probe_words(&project, &[]), &["fs_read:~/x/s.json"]),
    )
    .unwrap();
    assert_eq!(content.hold_summary().read_files, ["~/x/s.json"]);
    if matches!(content.hold, Hold::Enforced(_)) {
        let entry = content.hold_entry();
        assert!(entry.contains("and the file ~/x/s.json"), "{entry}");
    }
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
    let listed = trust.content_text();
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
    let listed = trust.content_text();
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
        again.files[0].changes[0]
            .text
            .ends_with("notes.txt: changed (+1 −0 lines)"),
        "{:?}",
        again.files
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

/// Write `files` (path under `root`, text) into place.
fn write_all(root: &Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
}

/// A source that loads installed packages every way Node can: an ES
/// module package that loads a file inside itself by a computed path, a
/// scoped CommonJS package imported from ESM, a CommonJS package loaded
/// with `require` that requires its dependency, found nested in its own
/// `node_modules` before a different copy higher up, which requires a
/// dependency of its own. Beside them a package nothing reaches. With
/// `import <name>` or `require <name>` it also loads a module by a
/// computed name.
const PACKAGE_MAIN: &str = r#"import { esm } from "esm-pkg";
import { scoped } from "@scope/tool";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const [check, arg] = process.argv.slice(2);
try {
  const cjs = require("cjs-pkg");
  if (check === "import") {
    const m = await import(arg);
    console.log("RESULT ok " + (m.value ?? m.default));
  } else if (check === "require") {
    console.log("RESULT ok " + require(arg));
  } else {
    console.log(`RESULT ok ${esm} ${scoped} ${cjs}`);
  }
} catch (e) {
  console.log("RESULT denied " + (e.code ?? "") + " " + e.message);
}
"#;

fn package_project(dir: &Path) -> (PathBuf, Vec<String>) {
    let project = dir.join("project");
    write_all(
        &project,
        &[
            ("src/main.mjs", PACKAGE_MAIN),
            (
                "node_modules/esm-pkg/package.json",
                r#"{"name":"esm-pkg","version":"1.0.0","type":"module","exports":"./index.js"}"#,
            ),
            (
                "node_modules/esm-pkg/index.js",
                "const part = [\"in\", \"ner\"].join(\"\");\n\
                 export const esm = (await import(\"./parts/\" + part + \".js\")).v;\n",
            ),
            (
                "node_modules/esm-pkg/parts/inner.js",
                "export const v = \"esm\";\n",
            ),
            (
                "node_modules/@scope/tool/package.json",
                r#"{"name":"@scope/tool","version":"2.0.0","main":"main.cjs"}"#,
            ),
            (
                "node_modules/@scope/tool/main.cjs",
                "exports.scoped = \"scoped\";\n",
            ),
            (
                "node_modules/cjs-pkg/package.json",
                r#"{"name":"cjs-pkg","version":"3.1.0","dependencies":{"dep-a":"1"},"optionalDependencies":{"absent":"1"}}"#,
            ),
            (
                "node_modules/cjs-pkg/index.js",
                "const lib = \"./lib/\" + \"x\";\n\
                 module.exports = \"cjs+\" + require(lib) + \"+\" + require(\"dep-a\");\n",
            ),
            ("node_modules/cjs-pkg/lib/x.js", "module.exports = \"x\";\n"),
            (
                "node_modules/cjs-pkg/node_modules/dep-a/package.json",
                r#"{"name":"dep-a","version":"1.2.0","dependencies":{"dep-b":"1"}}"#,
            ),
            (
                "node_modules/cjs-pkg/node_modules/dep-a/index.js",
                "module.exports = \"a\" + require(\"dep-b\");\n",
            ),
            (
                "node_modules/dep-a/package.json",
                r#"{"name":"dep-a","version":"0.9.0"}"#,
            ),
            (
                "node_modules/dep-a/index.js",
                "module.exports = \"wrong copy\";\n",
            ),
            (
                "node_modules/dep-b/package.json",
                r#"{"name":"dep-b","version":"0.1.0"}"#,
            ),
            ("node_modules/dep-b/index.js", "module.exports = \"b\";\n"),
            (
                "node_modules/unreached/package.json",
                r#"{"name":"unreached","version":"1.0.0","main":"index.js"}"#,
            ),
            (
                "node_modules/unreached/index.js",
                "module.exports = \"unreached\";\n",
            ),
        ],
    );
    let words = vec![
        "node".to_owned(),
        project.join("src").join("main.mjs").display().to_string(),
    ];
    (project, words)
}

/// Run the spec to its end; everything it printed.
fn output_of(spec: &PtySpec) -> String {
    let out = command_of(spec).output().expect("run the source");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn with_args(words: &[String], more: &[&str]) -> Vec<String> {
    let mut w = words.to_vec();
    w.extend(more.iter().map(|s| s.to_string()));
    w
}

/// Whether this Node can hold the package project's source.
fn packages_enforced_here(project: &Path, words: &[String]) -> bool {
    let content = LaunchContent::read(project, project, &SourceCommand::argv(words, &[])).unwrap();
    match &content.hold {
        Hold::Enforced(_) => true,
        Hold::WholeFolder { why } => {
            eprintln!("skipping the run-time checks: {why}");
            assert!(why.contains("permission model"), "{why}");
            false
        }
        Hold::Runner => panic!("not the runner"),
    }
}

/// An enforced source that imports installed packages (ES module and
/// CommonJS, scoped and not, a package loading a computed path inside
/// itself, a dependency of a dependency) runs: every file of each package
/// it reaches is on the trusted list, by its real path. The prompt shows
/// each package as one row; what nothing reaches is not there.
#[test]
fn an_enforced_source_runs_with_the_installed_packages_it_reaches() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, words) = package_project(dir.path());
    let content =
        LaunchContent::read(&project, &project, &SourceCommand::argv(&words, &[])).unwrap();
    let listed = content.set.prompt_entries("x", None).join("\n");
    for row in [
        "package esm-pkg@1.0.0 — 3 files",
        "package @scope/tool@2.0.0 — 2 files",
        "package cjs-pkg@3.1.0 — 3 files",
        "package dep-a@1.2.0 — 2 files",
        "package dep-b@0.1.0 — 2 files",
    ] {
        assert!(listed.contains(row), "{row}: {listed}");
    }
    assert!(!listed.contains("dep-a@0.9.0"), "{listed}");
    assert!(!listed.contains("unreached"), "{listed}");
    assert!(!listed.contains("absent"), "{listed}");
    if !packages_enforced_here(&project, &words) {
        return;
    }
    let sources = started(&dir.path().join("config"));
    let spec = guarded(&sources, &project, "pkgs", &words, &[]).unwrap();
    assert_eq!(result_of(&spec), "ok esm scoped cjs+x+ab");
    sources.shutdown();
}

/// A package file changed after the launch read is refused when it loads;
/// a package in `node_modules` that the source does not reach is refused
/// when loaded by a computed name, as is the other copy of a dependency.
#[test]
fn a_package_file_changed_or_not_reached_is_refused_when_it_loads() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, words) = package_project(dir.path());
    if !packages_enforced_here(&project, &words) {
        return;
    }
    let sources = started(&dir.path().join("config"));
    let spec = guarded(&sources, &project, "pkgs", &words, &[]).unwrap();
    assert_eq!(result_of(&spec), "ok esm scoped cjs+x+ab");

    // Present but not reached: refused, by either loader.
    let spec = guarded(
        &sources,
        &project,
        "pkgs",
        &with_args(&words, &["import", "unreached"]),
        &[],
    )
    .unwrap();
    let r = result_of(&spec);
    assert!(r.starts_with("denied ERR_CHAPPA_UNTRUSTED_MODULE"), "{r}");
    assert!(r.contains("not one of the files"), "{r}");
    let spec = guarded(
        &sources,
        &project,
        "pkgs",
        &with_args(&words, &["require", "../node_modules/dep-a"]),
        &[],
    )
    .unwrap();
    let r = result_of(&spec);
    assert!(r.starts_with("denied ERR_CHAPPA_UNTRUSTED_MODULE"), "{r}");

    // A file deep in a reached package, loaded by a computed path, changes
    // after the read: refused (while the source's imports load, before its
    // own code runs).
    let spec = guarded(&sources, &project, "pkgs", &words, &[]).unwrap();
    std::fs::write(
        project.join("node_modules/esm-pkg/parts/inner.js"),
        "export const v = \"swapped\";\n",
    )
    .unwrap();
    let out = output_of(&spec);
    assert!(!out.contains("RESULT ok"), "{out}");
    assert!(out.contains("ERR_CHAPPA_UNTRUSTED_MODULE"), "{out}");
    assert!(
        out.contains("inner.js was not loaded: it changed since"),
        "{out}"
    );
    sources.shutdown();
}

/// A native add-on inside a reached package is covered by its bytes but
/// never on the list an enforced source loads from: requiring it is
/// refused before anything opens it as an add-on.
#[test]
fn a_native_addon_in_a_reached_package_is_never_loaded() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, words) = package_project(dir.path());
    write_all(
        &project,
        &[(
            "node_modules/cjs-pkg/build/binding.node",
            "not really an add-on\n",
        )],
    );
    let content =
        LaunchContent::read(&project, &project, &SourceCommand::argv(&words, &[])).unwrap();
    assert!(content
        .set
        .covered_files()
        .any(|(p, _)| p.ends_with("binding.node")));
    if !packages_enforced_here(&project, &words) {
        return;
    }
    let sources = started(&dir.path().join("config"));
    let spec = guarded(
        &sources,
        &project,
        "pkgs",
        &with_args(&words, &["require", "cjs-pkg/build/binding.node"]),
        &[],
    )
    .unwrap();
    let r = result_of(&spec);
    assert!(r.starts_with("denied "), "{r}");
    assert!(!r.contains("ERR_DLOPEN_FAILED"), "opened as an add-on: {r}");
    let guard = sources.guard_dir().unwrap();
    let mut lists = 0;
    for e in std::fs::read_dir(&guard).unwrap().flatten() {
        if e.file_name().to_string_lossy().starts_with("modules-") {
            lists += 1;
            let list = std::fs::read_to_string(e.path()).unwrap();
            assert!(list.contains("inner.js"), "{list}");
            assert!(!list.contains(".node\""), "{list}");
        }
    }
    assert_eq!(lists, 1);
    sources.shutdown();
}

/// A package reached through a link whose real folder is outside the
/// project is not covered: the prompt says where it is and why, and
/// loading it is refused.
#[cfg(unix)]
#[test]
fn a_linked_package_outside_the_folder_is_not_covered_and_refused() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, words) = package_project(dir.path());
    write_all(
        dir.path(),
        &[
            (
                "store/far/package.json",
                r#"{"name":"far","version":"1.0.0","main":"index.js"}"#,
            ),
            ("store/far/index.js", "module.exports = \"far\";\n"),
        ],
    );
    std::os::unix::fs::symlink(
        dir.path().join("store/far"),
        project.join("node_modules/far"),
    )
    .unwrap();
    let main = project.join("src/main.mjs");
    let text = std::fs::read_to_string(&main).unwrap();
    std::fs::write(&main, format!("import \"far\";\n{text}")).unwrap();
    let content =
        LaunchContent::read(&project, &project, &SourceCommand::argv(&words, &[])).unwrap();
    let listed = content.set.prompt_entries("x", None).join("\n");
    assert!(
        listed.contains("package far (not covered: installed outside the folder, at "),
        "{listed}"
    );
    assert!(listed.contains("the source cannot read it"), "{listed}");
    if !packages_enforced_here(&project, &words) {
        return;
    }
    let sources = started(&dir.path().join("config"));
    let spec = guarded(&sources, &project, "pkgs", &words, &[]).unwrap();
    let out = output_of(&spec);
    assert!(!out.contains("RESULT ok"), "{out}");
    assert!(
        out.contains("ERR_ACCESS_DENIED") || out.contains("ERR_CHAPPA_UNTRUSTED_MODULE"),
        "{out}"
    );
    sources.shutdown();
}

/// Installed packages count against the caps: past them an enforced launch
/// starts nothing and says why, naming the largest packages.
#[test]
fn installed_packages_over_the_cap_refuse_the_launch() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, words) = package_project(dir.path());
    let big = project.join("node_modules/esm-pkg/generated");
    std::fs::create_dir_all(&big).unwrap();
    for i in 0..stack_core::content_trust::FILES_CAP {
        std::fs::write(big.join(format!("f{i}.js")), "x").unwrap();
    }
    let content =
        LaunchContent::read(&project, &project, &SourceCommand::argv(&words, &[])).unwrap();
    let why = content.set.refusal().expect("over the cap").to_owned();
    assert!(why.contains("the largest: esm-pkg@1.0.0"), "{why}");
    if !packages_enforced_here(&project, &words) {
        return;
    }
    let sources = started(&dir.path().join("config"));
    let err = guarded(&sources, &project, "pkgs", &words, &[]).unwrap_err();
    assert!(err.contains("cannot be trusted"), "{err}");
    assert!(err.contains("esm-pkg@1.0.0"), "{err}");
    sources.shutdown();
}

/// The fixture source importing an installed package (`fixture-dep`, in
/// the project's `node_modules` beside one it does not import), the
/// import placed right after its first line.
fn fixture_with_package(project: &Path) -> PathBuf {
    let script = fixture_in(project);
    write_all(
        project,
        &[
            (
                "node_modules/fixture-dep/package.json",
                r#"{"name":"fixture-dep","version":"1.0.0","main":"index.js"}"#,
            ),
            ("node_modules/fixture-dep/index.js", "module.exports = 1;\n"),
            (
                "node_modules/other-dep/package.json",
                r#"{"name":"other-dep","version":"1.0.0"}"#,
            ),
            ("node_modules/other-dep/index.js", "module.exports = 2;\n"),
        ],
    );
    let text = std::fs::read_to_string(&script).unwrap();
    let (first, rest) = text.split_once('\n').unwrap();
    std::fs::write(&script, format!("{first}\nimport \"fixture-dep\";\n{rest}")).unwrap();
    script
}

/// An enforced source with an installed package comes up trusted, stays
/// trusted when relaunched unchanged, and when a file of the package
/// changed its relaunch asks again, naming the package and the file first.
#[test]
fn a_source_whose_installed_package_changed_asks_again_naming_the_package() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    stack_core::gate_store::install_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let script = fixture_with_package(&project);
    let sources = started(&dir.path().join("config"));
    let child = launch_fixture(&sources, &project, &script, &[], 1);
    let (id, trust) = wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview).then(|| (s.id.clone(), s.trust.clone().unwrap()))
    });
    let listed = trust.content_text();
    assert!(
        listed.contains("package fixture-dep@1.0.0 — 2 files"),
        "{listed}"
    );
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
    let child = launch_fixture(&sources, &project, &script, &[], 2);
    up(&sources);

    // An install changes the package: the relaunch asks, package first.
    drop(child);
    sources.process_gone(&project, "fixture-source", "stopped by the test");
    std::fs::write(
        project.join("node_modules/fixture-dep/index.js"),
        "module.exports = 1;\nmodule.exports.more = 2;\n",
    )
    .unwrap();
    let _child = launch_fixture(&sources, &project, &script, &[], 3);
    let again = wait_for("needs review again", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview && s.trust.as_ref()?.hash != trust.hash)
            .then(|| s.trust.clone().unwrap())
    });
    let changes = &again.files[0].changes;
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].text, "package fixture-dep@1.0.0: 1 file changed");
    assert_eq!(changes[0].files, ["index.js: changed (+1 −0 lines)"]);
    sources.shutdown();
}

/// A Node source trusted by its whole folder covers the installed
/// packages its script reaches too: while it runs, a change in a package
/// it does not reach asks nothing, and a change in a reached package stops
/// it being trusted at once.
#[test]
fn a_whole_folder_node_source_asks_again_only_for_the_packages_it_reaches() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    stack_core::gate_store::install_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let script = fixture_with_package(&project);
    let sources = started(&dir.path().join("config"));
    let _child = launch_fixture(&sources, &project, &script, &["child_process"], 1);
    let (id, trust) = wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview).then(|| (s.id.clone(), s.trust.clone().unwrap()))
    });
    let listed = trust.content_text();
    assert!(listed.contains("trusted by its whole folder"), "{listed}");
    assert!(
        listed.contains("package fixture-dep@1.0.0 — 2 files"),
        "{listed}"
    );
    assert!(!listed.contains("other-dep"), "{listed}");
    sources.trust_answer(&id, true, &trust.hash).unwrap();
    wait_for("up and trusted", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::Up && s.trusted).then_some(())
    });

    // A package it does not reach changes: nothing asks.
    std::fs::write(
        project.join("node_modules/other-dep/index.js"),
        "module.exports = 3;\n",
    )
    .unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let s = sources.listing().sources[0].clone();
    assert!(s.trusted && s.status == SourceStatus::Up, "{s:?}");
    assert!(sources.is_content_trusted(&project, "fixture-source"));

    // A package it reaches changes: untrusted at once.
    std::fs::write(
        project.join("node_modules/fixture-dep/index.js"),
        "module.exports = 4;\n",
    )
    .unwrap();
    wait_for("no longer trusted", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (!s.trusted && s.status == SourceStatus::NeedsReview).then_some(())
    });
    assert!(!sources.is_content_trusted(&project, "fixture-source"));
    sources.shutdown();
}

/// A project holding a source in `tools/status` (its script, a data file),
/// a notes file elsewhere in the project, and `tools/other`, a folder
/// beside it.
fn narrow_project(dir: &Path) -> PathBuf {
    let project = dir.join("project");
    write_all(
        &project,
        &[
            ("tools/status/feed.py", "print('hi')\n"),
            ("tools/status/data.txt", "one\n"),
            ("tools/other/x.txt", "x\n"),
            ("docs/notes.md", "notes\n"),
        ],
    );
    project
}

/// A declared trust folder narrows a whole-folder trust to that folder: an
/// edit outside it keeps the trust, an edit inside it asks again. Without
/// `root:` the whole project folder is the trust, as before.
#[test]
fn a_declared_trust_folder_asks_again_only_for_edits_inside_it() {
    let dir = tempfile::tempdir().unwrap();
    let project = narrow_project(dir.path());
    let command = SourceCommand::argv(&words(&["python3", "tools/status/feed.py"]), &[]);
    let narrow = command.clone().with_root("tools/status");
    let hash = |c: &SourceCommand| {
        let content = LaunchContent::read(&project, &project, c).unwrap();
        source_trust_hash("manifest", Some(&content))
    };
    let content = LaunchContent::read(&project, &project, &narrow).unwrap();
    assert!(content.hold.is_whole_folder());
    assert_eq!(content.folder.as_ref().unwrap().rel, "tools/status");
    assert!(content
        .set
        .entries()
        .all(|(k, _)| k.starts_with("program ") || k.contains("status")));
    let trusted = hash(&narrow);
    let whole = hash(&command);

    // Outside the folder: the narrowed trust stands, the whole one asks.
    std::fs::write(project.join("docs/notes.md"), "notes\nmore\n").unwrap();
    std::fs::write(project.join("tools/other/x.txt"), "y\n").unwrap();
    std::fs::write(project.join("new.txt"), "x\n").unwrap();
    assert_eq!(hash(&narrow), trusted, "an edit outside the folder");
    assert_ne!(hash(&command), whole, "without root, the whole folder");

    // Inside it: asks again.
    std::fs::write(project.join("tools/status/data.txt"), "two\n").unwrap();
    assert_ne!(hash(&narrow), trusted, "an edit inside the folder");
    std::fs::write(project.join("tools/status/data.txt"), "one\n").unwrap();
    assert_eq!(hash(&narrow), trusted);
    std::fs::write(project.join("tools/status/added.txt"), "x\n").unwrap();
    assert_ne!(hash(&narrow), trusted, "a file added inside the folder");
}

/// The declared folder is part of the trust: changing or adding it is a
/// different trust, and a definition without one keeps the hash it had.
#[test]
fn changing_the_declared_trust_folder_asks_again() {
    let dir = tempfile::tempdir().unwrap();
    let project = narrow_project(dir.path());
    let command = SourceCommand::argv(&words(&["python3", "tools/status/feed.py"]), &[]);
    let hash = |c: &SourceCommand| {
        source_trust_hash(
            "manifest",
            Some(&LaunchContent::read(&project, &project, c).unwrap()),
        )
    };
    let none = hash(&command);
    let status = hash(&command.clone().with_root("tools/status"));
    let tools = hash(&command.clone().with_root("tools"));
    assert_ne!(none, status);
    assert_ne!(none, tools);
    assert_ne!(status, tools);
    // Spelt differently, the same folder: the same trust.
    assert_eq!(hash(&command.clone().with_root("./tools/status/")), status);

    // Two folders covering exactly the same files (`only` holds nothing
    // but `status`): the declared folder alone tells them apart.
    let single = dir.path().join("single");
    write_all(&single, &[("only/status/feed.py", "print('hi')\n")]);
    let command = SourceCommand::argv(&words(&["python3", "only/status/feed.py"]), &[]);
    let read = |root: &str| {
        LaunchContent::read(&single, &single, &command.clone().with_root(root)).unwrap()
    };
    let (outer, inner) = (read("only"), read("only/status"));
    // A key joins the folder and the path under it with `/` past the
    // folder, so only where that is the separator are the sets identical.
    if cfg!(unix) {
        assert_eq!(outer.set.digest(), inner.set.digest());
    }
    assert_ne!(
        source_trust_hash("manifest", Some(&outer)),
        source_trust_hash("manifest", Some(&inner))
    );
    let command = SourceCommand::argv(&words(&["python3", "tools/status/feed.py"]), &[]);

    // Without root, the hash is exactly the one earlier versions gave.
    let content = LaunchContent::read(&project, &project, &command).unwrap();
    assert!(content.folder.is_none());
    let expected = project_model::hash::content_hash(
        format!(
            "chappa source trust v3\0manifest\0{}\0{}\0",
            content.set.digest(),
            content.hold.tag(),
        )
        .as_bytes(),
    );
    assert_eq!(none, expected);
}

/// A declared trust folder that leaves the project (by `..`, an absolute
/// or drive path), does not exist, or does not hold the source's script is
/// refused with its reason, and nothing starts; the folder is never quietly
/// widened to the whole project.
#[test]
fn a_trust_folder_outside_the_project_or_without_the_script_is_refused() {
    use app_lib::sources::guard::trust_folder;
    let dir = tempfile::tempdir().unwrap();
    let project = narrow_project(dir.path());
    std::fs::create_dir_all(dir.path().join("elsewhere")).unwrap();
    let script = project.join("tools/status/feed.py");
    let refused = |root: &str| trust_folder(&project, root, Some(&script)).unwrap_err();

    assert!(refused("../elsewhere").contains("through `..`"));
    assert!(refused("tools/../../elsewhere").contains("through `..`"));
    assert!(refused("tools/status/../..").contains("through `..`"));
    assert!(refused(&dir.path().join("elsewhere").display().to_string())
        .contains("written relative to it"));
    assert!(refused("/etc").contains("written relative to it"));
    assert!(refused("C:/Windows").contains("written relative to it"));
    assert!(refused("C:status").contains("written relative to it"));
    assert!(refused("").contains("empty"));
    assert!(refused(".").contains("the project folder itself"));
    assert!(refused("tools/missing").contains("does not exist"));
    assert!(refused("tools/status/feed.py").contains("is not a folder"));
    assert!(refused("tools/other").contains("does not hold the source's script"));
    assert!(trust_folder(&project, "tools/status", None)
        .unwrap_err()
        .contains("names no script file"));
    let ok = trust_folder(&project, "tools\\status", Some(&script)).unwrap();
    assert_eq!(ok.rel, "tools/status");
    assert!(trust_folder(&project, "tools", Some(&script)).is_ok());

    // Through the launch: refused with the reason, nothing read.
    let command = SourceCommand::argv(&words(&["python3", "tools/status/feed.py"]), &[]);
    let err = LaunchContent::read(
        &project,
        &project,
        &command.clone().with_root("../elsewhere"),
    )
    .unwrap_err();
    assert!(err.contains("source root:"), "{err}");
    assert!(err.contains("nothing was started"), "{err}");
    let sources = started(&dir.path().join("config"));
    sources
        .prepare_launch(1, &project, "narrow", false)
        .unwrap();
    let mut spec = PtySpec {
        command: "python3".to_owned(),
        args: vec!["tools/status/feed.py".to_owned()],
        cwd: Some(project.clone()),
        env: Vec::new(),
        cols: 80,
        rows: 24,
        handoff: None,
        run_as: None,
    };
    let err = sources
        .guard_launch(
            &project,
            "narrow",
            &project,
            &command.with_root("tools/other"),
            &mut spec,
        )
        .unwrap_err();
    assert!(err.contains("does not hold the source's script"), "{err}");
    sources.shutdown();
}

/// A link on the way to the declared folder is refused, wherever it
/// points: one out of the project, and one that stays inside it; and a
/// script linked in from outside is not in the folder.
#[cfg(unix)]
#[test]
fn a_trust_folder_reached_through_a_link_is_refused() {
    use app_lib::sources::guard::trust_folder;
    let dir = tempfile::tempdir().unwrap();
    let project = narrow_project(dir.path());
    let outside = dir.path().join("outside");
    write_all(&outside, &[("feed.py", "print('x')\n")]);
    std::os::unix::fs::symlink(&outside, project.join("out")).unwrap();
    std::os::unix::fs::symlink(project.join("tools"), project.join("alias")).unwrap();
    let err = trust_folder(&project, "out", Some(&outside.join("feed.py"))).unwrap_err();
    assert!(err.contains("goes through a link"), "{err}");
    let script = project.join("alias/status/feed.py");
    let err = trust_folder(&project, "alias/status", Some(&script)).unwrap_err();
    assert!(err.contains("goes through a link"), "{err}");
    std::os::unix::fs::symlink(
        outside.join("feed.py"),
        project.join("tools/status/linked.py"),
    )
    .unwrap();
    let err = trust_folder(
        &project,
        "tools/status",
        Some(&project.join("tools/status/linked.py")),
    )
    .unwrap_err();
    assert!(err.contains("does not hold the source's script"), "{err}");
}

/// On Windows a junction is a link too: a declared folder reached through
/// one is refused.
#[cfg(windows)]
#[test]
fn a_trust_folder_reached_through_a_junction_is_refused() {
    use app_lib::sources::guard::trust_folder;
    let dir = tempfile::tempdir().unwrap();
    let project = narrow_project(dir.path());
    let outside = dir.path().join("outside");
    write_all(&outside, &[("feed.py", "print('x')\n")]);
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(project.join("out"))
        .arg(&outside)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let err = trust_folder(&project, "out", Some(&project.join("out/feed.py"))).unwrap_err();
    assert!(err.contains("goes through a link"), "{err}");
}

/// Over the cap, the reason names the folder in use, and suggests `root:`
/// when the whole project folder is the trust; a declared folder that
/// leaves the large file out is trusted.
#[test]
fn over_the_cap_the_reason_names_the_folder_and_suggests_root() {
    let dir = tempfile::tempdir().unwrap();
    let project = narrow_project(dir.path());
    let big = std::fs::File::create(project.join("docs/big.bin")).unwrap();
    big.set_len(stack_core::content_trust::BYTES_CAP + 1)
        .unwrap();
    drop(big);
    let command = SourceCommand::argv(&words(&["python3", "tools/status/feed.py"]), &[]);

    let whole = LaunchContent::read(&project, &project, &command).unwrap();
    let why = whole.refusal().expect("over the cap");
    assert!(why.contains("over the cap"), "{why}");
    assert!(why.contains(&project.display().to_string()), "{why}");
    assert!(why.contains("declare `root:`"), "{why}");
    assert!(whole.hold_entry().contains("declare `root:`"));

    let narrow = LaunchContent::read(
        &project,
        &project,
        &command.clone().with_root("tools/status"),
    )
    .unwrap();
    assert!(narrow.refusal().is_none());

    let docs_script = SourceCommand::argv(&words(&["python3", "docs/notes.md"]), &[]);
    let in_docs = LaunchContent::read(&project, &project, &docs_script.with_root("docs")).unwrap();
    let why = in_docs.refusal().expect("over the cap in its folder");
    assert!(why.contains("in its folder docs"), "{why}");
    assert!(!why.contains("declare `root:`"), "{why}");
}

/// The prompt names the declared folder; a source that can start programs
/// is told that programs from outside the folder are not covered, and an
/// enforced one is not (it cannot start any).
#[test]
fn the_prompt_names_the_trust_folder_and_what_it_does_not_cover() {
    let dir = tempfile::tempdir().unwrap();
    let (project, _) = probe_project(dir.path());
    let read = |needs: &[&str]| {
        LaunchContent::read(
            &project,
            &project,
            &SourceCommand::argv(&probe_words(&project, &[]), needs).with_root("src"),
        )
        .unwrap()
    };
    let starts = read(&["child_process"]);
    let entry = starts.hold_entry();
    assert!(entry.contains("trusted by the folder src"), "{entry}");
    assert!(
        entry
            .contains("Programs it starts from outside this folder are not covered by this trust."),
        "{entry}"
    );
    assert_eq!(
        starts.folder_line().as_deref(),
        Some("Trusted by the folder src")
    );
    if !node_on_path() || !enforced_here(&project) {
        return;
    }
    let held = read(&[]);
    let entry = held.hold_entry();
    assert!(matches!(held.hold, Hold::Enforced(_)), "{entry}");
    assert!(entry.contains("to the folder src"), "{entry}");
    assert!(!entry.contains("Programs it starts"), "{entry}");
    assert_eq!(
        held.folder_line().as_deref(),
        Some("Held by Node to the folder src")
    );
}

/// An enforced source with a declared folder reads only inside that folder:
/// a file elsewhere in the project, readable without `root:`, is refused.
#[test]
fn an_enforced_source_with_a_trust_folder_reads_only_inside_it() {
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
    let launch = |check: &[&str], root: Option<&str>| {
        sources.prepare_launch(1, &project, "probe", false).unwrap();
        let words = probe_words(&project, check);
        let mut spec = PtySpec {
            command: words[0].clone(),
            args: words[1..].to_vec(),
            cwd: Some(project.clone()),
            env: Vec::new(),
            cols: 80,
            rows: 24,
            handoff: None,
            run_as: None,
        };
        let mut command = SourceCommand::argv(&words, &[]);
        if let Some(r) = root {
            command = command.with_root(r);
        }
        sources
            .guard_launch(&project, "probe", &project, &command, &mut spec)
            .unwrap();
        spec
    };
    let elsewhere = project.join("elsewhere/x.mjs").display().to_string();
    let inside = project.join("src/data.txt").display().to_string();
    let r = result_of(&launch(&["read", &elsewhere], None));
    assert!(r.starts_with("ok"), "without root: {r}");
    let r = result_of(&launch(&["read", &elsewhere], Some("src")));
    assert!(r.starts_with("denied ERR_ACCESS_DENIED"), "with root: {r}");
    assert_eq!(
        result_of(&launch(&["read", &inside], Some("src"))),
        "ok inside"
    );
    sources.shutdown();
}

/// Launch the fixture as [`launch_fixture`] does, with `root:` declared.
fn launch_fixture_in(
    sources: &Sources,
    project: &Path,
    script: &Path,
    needs: &[&str],
    root: &str,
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
            &SourceCommand::argv(&words, needs).with_root(root),
            &mut spec,
        )
        .unwrap();
    let mut c = command_of(&spec);
    c.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let child = c.spawn().expect("spawn the fixture source");
    sources.launched(project, "fixture-source", term);
    Reaper(child)
}

/// While it runs, a source trusted by its declared folder stays trusted
/// through an edit elsewhere in the project, and stops being trusted at
/// once when a module its script imports from outside the folder changes.
/// Settings shows the folder on its row.
#[test]
fn a_running_source_with_a_trust_folder_asks_again_only_for_what_it_covers() {
    if !node_on_path() {
        eprintln!("skipping: `node` is not on PATH");
        return;
    }
    stack_core::gate_store::install_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let script = fixture_in(&project);
    write_all(&project, &[("docs/notes.txt", "one\n")]);
    let sources = started(&dir.path().join("config"));
    let _child = launch_fixture_in(
        &sources,
        &project,
        &script,
        &["child_process"],
        "sources/fixture",
        1,
    );
    let (id, trust) = wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview).then(|| (s.id.clone(), s.trust.clone().unwrap()))
    });
    let listed = trust.content_text();
    assert!(
        listed.contains("trusted by the folder sources/fixture"),
        "{listed}"
    );
    assert!(listed.contains("identity.mjs"), "{listed}");
    assert!(!listed.contains("notes.txt"), "{listed}");
    let row = sources.listing().sources[0].clone();
    assert_eq!(
        row.trust_folder.as_deref(),
        Some("Trusted by the folder sources/fixture")
    );
    sources.trust_answer(&id, true, &trust.hash).unwrap();
    wait_for("up and trusted", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::Up && s.trusted).then_some(())
    });

    // Outside the folder, not imported: still trusted.
    std::fs::write(project.join("docs/notes.txt"), "one\ntwo\n").unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let s = sources.listing().sources[0].clone();
    assert!(s.trusted && s.status == SourceStatus::Up, "{s:?}");
    assert!(sources.is_content_trusted(&project, "fixture-source"));

    // A module it imports from outside the folder: untrusted at once.
    let lib = project.join("sources/lib/identity.mjs");
    let text = std::fs::read_to_string(&lib).unwrap();
    std::fs::write(&lib, format!("{text}\n// edited\n")).unwrap();
    wait_for("no longer trusted", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (!s.trusted && s.status == SourceStatus::NeedsReview).then_some(())
    });
    assert!(!sources.is_content_trusted(&project, "fixture-source"));
    sources.shutdown();
}
