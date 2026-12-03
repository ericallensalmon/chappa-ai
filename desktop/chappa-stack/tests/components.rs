//! Process components on the real machine: a component is known by its
//! identity (pid and start time), never by a pid alone; its stop reaches
//! its whole tree, children whose parent already exited included, asks
//! before it kills, and touches nothing else; and it outlives the terminal
//! run that started it (that run's stop, its job object on Windows, the
//! app's quit sweep).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use chappa_stack::world::{OsProcesses, ProcessHost, ProcessId, PROCESS_MARKER_ENV};
use stack_core::jobs::RunBlock;
use term_core::stop::{identity_of, Found, SPAWN_MARKER_ENV};

/// Whether `node` runs here. On CI it must: a missing tool there would turn
/// these tests into silent passes.
fn node_or_skip(what: &str) -> bool {
    let ok = Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        assert!(
            std::env::var_os("CI").is_none(),
            "node is not on PATH, which {what} needs"
        );
        eprintln!("skipping {what}: node is not on PATH");
    }
    ok
}

fn wait_until(what: &str, within: Duration, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + within;
    while !f() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Stops a component when the test ends, passed or failed, so nothing it
/// started is left holding the test runner's output.
struct Cleanup(ProcessId);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = OsProcesses::default().stop(&self.0, Duration::ZERO);
    }
}

fn read_pid(file: &Path) -> Option<u32> {
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
}

fn node_run(dir: &Path, script: &str, args: &[&str]) -> RunBlock {
    std::fs::write(dir.join("component.js"), script).unwrap();
    let mut argv = vec!["node".to_string(), "component.js".to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    RunBlock {
        argv,
        cwd: dir.to_path_buf(),
        env: Default::default(),
        title: None,
    }
}

/// A component that starts a child which starts a grandchild and exits at
/// once: the grandchild's parent is gone, so only the component's marker
/// ties it to the component. Writes `root`, `grandchild` pid files. The
/// grandchild is started detached: node on Windows otherwise puts the
/// children it starts in a job of its own that ends them when it exits.
const TREE: &str = r#""use strict";
const { spawn } = require("child_process");
const fs = require("fs");
const inner = `
const { spawn } = require("child_process");
const g = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore", detached: true });
g.unref();
require("fs").writeFileSync("grandchild", String(g.pid));
process.exit(0);
`;
spawn(process.execPath, ["-e", inner], { stdio: "ignore" });
fs.writeFileSync("root", String(process.pid));
setInterval(() => {}, 1000);
"#;

#[test]
fn stopping_a_component_ends_its_whole_tree_including_a_grandchild_whose_parent_exited() {
    if !node_or_skip("the component tree stop") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = OsProcesses::default();
    let id = host
        .spawn(
            &node_run(dir.path(), TREE, &[]),
            &dir.path().join("tree.log"),
        )
        .unwrap();
    let _cleanup = Cleanup(id.clone());
    assert!(id.start.is_some() && id.marker.is_some(), "{id:?}");
    let grandchild = dir.path().join("grandchild");
    wait_until("the grandchild started", Duration::from_secs(20), || {
        read_pid(&grandchild).is_some()
    });
    let grandchild = read_pid(&grandchild).unwrap();
    // Its parent is gone: walking the component's tree alone does not
    // reach it, only the marker does.
    wait_until(
        "the grandchild's parent exited",
        Duration::from_secs(20),
        || {
            let by_tree = term_core::stop::owned(
                &term_core::stop::process_table(None),
                Some(Found {
                    pid: id.pid,
                    start: id.start.unwrap(),
                }),
                std::process::id(),
            );
            !by_tree.iter().any(|p| p.pid == grandchild)
        },
    );
    assert!(host.alive(&id));
    assert!(identity_of(grandchild).is_some());
    host.stop(&id, Duration::from_secs(5)).unwrap();
    assert!(!host.alive(&id));
    wait_until("the grandchild is gone", Duration::from_secs(10), || {
        identity_of(grandchild).is_none()
    });
}

/// A program that runs until killed, owned by the test.
fn bystander() -> Child {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("ping");
        c.args(["-n", "300", "127.0.0.1"]);
        c
    } else {
        let mut c = Command::new("sleep");
        c.arg("300");
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn a_pid_now_held_by_another_process_is_neither_running_nor_stopped() {
    // The table says the component ran as this pid, started at another
    // time: the component is gone and an unrelated process was given its
    // number.
    let mut other = bystander();
    let pid = other.id();
    let start = identity_of(pid).expect("the bystander runs");
    let recorded = ProcessId {
        pid,
        start: Some(start.saturating_sub(7)),
        marker: Some("a-component-that-is-gone".into()),
    };
    let host = OsProcesses::default();
    assert!(!host.alive(&recorded), "a reused pid reads as running");
    host.stop(&recorded, Duration::from_secs(1)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        other.try_wait().unwrap().is_none(),
        "the process now holding the pid was stopped"
    );
    // An entry recorded with no identity at all names nothing either.
    let bare = ProcessId::pid_only(pid);
    assert!(!host.alive(&bare));
    host.stop(&bare, Duration::from_secs(1)).unwrap();
    assert!(other.try_wait().unwrap().is_none());
    // The control: with its true identity, the same pid is running and a
    // stop ends it.
    let real = ProcessId {
        start: Some(start),
        ..recorded
    };
    assert!(host.alive(&real));
    host.stop(&real, Duration::from_secs(1)).unwrap();
    wait_until("the process ended", Duration::from_secs(10), || {
        other.try_wait().unwrap().is_some()
    });
}

/// A component that leaves `bye` behind when asked to stop (Unix: a
/// terminate signal; Windows: Ctrl+Break on its console), and ignores
/// Ctrl+C.
const GRACEFUL: &str = r#""use strict";
const fs = require("fs");
const bye = (how) => { fs.writeFileSync("bye", how); process.exit(0); };
process.on("SIGTERM", () => bye("term"));
process.on("SIGBREAK", () => bye("break"));
process.on("SIGINT", () => {});
fs.writeFileSync("root", String(process.pid));
setInterval(() => {}, 1000);
"#;

fn breaker() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_chappa-stack"))
}

#[test]
fn a_component_is_asked_to_stop_before_it_is_killed() {
    if !node_or_skip("the graceful component stop") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = OsProcesses {
        breaker: Some(breaker()),
    };
    let id = host
        .spawn(
            &node_run(dir.path(), GRACEFUL, &[]),
            &dir.path().join("g.log"),
        )
        .unwrap();
    let _cleanup = Cleanup(id.clone());
    wait_until("the component started", Duration::from_secs(20), || {
        dir.path().join("root").exists()
    });
    let t = Instant::now();
    host.stop(&id, Duration::from_secs(20)).unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(15),
        "the stop waited for the kill: {:?}",
        t.elapsed()
    );
    let how = std::fs::read_to_string(dir.path().join("bye")).unwrap_or_default();
    let expected = if cfg!(windows) { "break" } else { "term" };
    assert_eq!(how, expected, "the component was not asked to stop");
}

/// The control: on Windows, without the program that delivers Ctrl+Break,
/// nothing asks the component to stop and the kill ends it at the end of
/// the grace period.
#[cfg(windows)]
#[test]
fn without_its_console_break_a_windows_component_is_only_killed() {
    if !node_or_skip("the graceful component stop control") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let host = OsProcesses { breaker: None };
    let id = host
        .spawn(
            &node_run(dir.path(), GRACEFUL, &[]),
            &dir.path().join("g.log"),
        )
        .unwrap();
    let _cleanup = Cleanup(id.clone());
    wait_until("the component started", Duration::from_secs(20), || {
        dir.path().join("root").exists()
    });
    host.stop(&id, Duration::from_secs(2)).unwrap();
    assert!(!host.alive(&id));
    assert!(!dir.path().join("bye").exists());
}

// ---- outliving the terminal run that started it ----------------------------

/// Turns the helper test below into a stand-in for a job runner: it starts
/// one component and writes its identity to the file this names.
const STARTER_OUT: &str = "CHAPPA_TEST_COMPONENT_STARTER_OUT";
/// The helper starts the component only once this file exists, so the test
/// can put it in a job object first.
const STARTER_GO: &str = "CHAPPA_TEST_COMPONENT_STARTER_GO";

/// Not a test of its own: with [`STARTER_OUT`] set, it starts a component
/// the way a job runner does, reports its identity, and waits to be ended.
#[test]
fn a_component_starter_when_asked_to_be_one() {
    let Some(out) = std::env::var_os(STARTER_OUT) else {
        return;
    };
    let go = PathBuf::from(std::env::var_os(STARTER_GO).unwrap());
    wait_until("told to go", Duration::from_secs(60), || go.exists());
    let dir = PathBuf::from(&out).parent().unwrap().to_path_buf();
    let run = RunBlock {
        argv: vec![
            "node".into(),
            "-e".into(),
            "setInterval(() => {}, 1000)".into(),
        ],
        cwd: dir.clone(),
        env: Default::default(),
        title: None,
    };
    let id = OsProcesses::default()
        .spawn(&run, &dir.join("component.log"))
        .unwrap();
    let tmp = PathBuf::from(&out).with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string(&id).unwrap()).unwrap();
    std::fs::rename(&tmp, &out).unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

struct Starter {
    child: Child,
    out: PathBuf,
    go: PathBuf,
    run_marker: String,
}

/// Start the helper as a terminal run would be: carrying a run marker.
fn starter(dir: &Path) -> Starter {
    let out = dir.join("component.json");
    let go = dir.join("go");
    let run_marker = format!("terminal-run-{}", std::process::id());
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_component_starter_when_asked_to_be_one",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(STARTER_OUT, &out)
        .env(STARTER_GO, &go)
        .env(SPAWN_MARKER_ENV, &run_marker)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Starter {
        child,
        out,
        go,
        run_marker,
    }
}

impl Drop for Starter {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Starter {
    fn go(&self) -> ProcessId {
        std::fs::write(&self.go, "").unwrap();
        wait_until("the component started", Duration::from_secs(60), || {
            self.out.exists()
        });
        serde_json::from_str(&std::fs::read_to_string(&self.out).unwrap()).unwrap()
    }
}

#[test]
fn a_component_outlives_the_stop_of_the_terminal_run_that_started_it() {
    if !node_or_skip("the component outliving its terminal") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut s = starter(dir.path());
    let starter_id = Found {
        pid: s.child.id(),
        start: identity_of(s.child.id()).unwrap(),
    };
    let id = s.go();
    let _cleanup = Cleanup(id.clone());
    let host = OsProcesses::default();
    assert!(host.alive(&id));
    // It carries its own marker, never the run's.
    let carrying_the_run_marker = term_core::stop::process_table(Some(&s.run_marker));
    assert!(
        !carrying_the_run_marker
            .iter()
            .any(|r| r.pid == id.pid && r.marked),
        "the component carries the terminal run's marker"
    );
    assert!(
        term_core::stop::process_table_marked_by(PROCESS_MARKER_ENV, id.marker.as_deref())
            .iter()
            .any(|r| r.pid == id.pid && r.marked)
    );
    // What the run's stop and the app's quit reach: the run's process, what
    // descends from it, and what carries its marker. Not the component.
    let reached = term_core::stop::owned(
        &term_core::stop::process_table(Some(&s.run_marker)),
        Some(starter_id),
        std::process::id(),
    );
    assert!(reached.iter().any(|p| p.pid == starter_id.pid));
    assert!(
        !reached.iter().any(|p| p.pid == id.pid),
        "the terminal run's stop would end the component: {reached:?}"
    );
    term_core::stop::kill_owned(&[(Some(starter_id), Some(s.run_marker.clone()))]);
    wait_until("the terminal run ended", Duration::from_secs(10), || {
        s.child.try_wait().unwrap().is_some()
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(host.alive(&id), "the component ended with the terminal run");
    host.stop(&id, Duration::from_secs(2)).unwrap();
    assert!(!host.alive(&id));
}

/// Whether a process in this one's job (if any) may be created out of it.
#[cfg(windows)]
fn breakaway_possible() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("cmd")
        .args(["/C", "exit", "0"])
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW)
        .status()
        .is_ok()
}

#[cfg(windows)]
fn put_in_job(job: &term_core::stop::job::Job, child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    // SAFETY: both handles are live for the call.
    let ok = unsafe { AssignProcessToJobObject(job.raw(), child.as_raw_handle() as _) };
    assert_ne!(ok, 0, "cannot put the terminal run in its job");
}

/// Whether process `pid` is in `job`.
#[cfg(windows)]
fn in_job(job: &term_core::stop::job::Job, pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: the handle is checked and closed; `result` is a local.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        assert!(!process.is_null(), "cannot open process {pid}");
        let mut result = 0;
        let ok = IsProcessInJob(process, job.raw(), &mut result);
        CloseHandle(process);
        ok != 0 && result != 0
    }
}

#[cfg(windows)]
#[test]
fn a_component_survives_closing_the_job_of_the_command_that_started_it() {
    if !node_or_skip("the component outliving its command's job") {
        return;
    }
    // A job around this test that forbids leaving it (a CI runner's) does
    // not decide this: the component only has to leave the command's job.
    eprintln!(
        "breakaway from this test's own job: {}",
        breakaway_possible()
    );
    let dir = tempfile::tempdir().unwrap();
    let mut s = starter(dir.path());
    let job = term_core::stop::job::Job::for_command().unwrap();
    put_in_job(&job, &s.child);
    let id = s.go();
    let _cleanup = Cleanup(id.clone());
    let host = OsProcesses::default();
    assert!(host.alive(&id));
    assert!(in_job(&job, s.child.id()), "the command is in its job");
    assert!(
        !in_job(&job, id.pid),
        "the component did not leave the command's job"
    );
    // The command's terminal closes: its job's last handle goes, and
    // everything still in the job dies.
    drop(job);
    wait_until(
        "the command ended with its job",
        Duration::from_secs(10),
        || s.child.try_wait().unwrap().is_some(),
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(host.alive(&id), "the component died with the command's job");
    host.stop(&id, Duration::from_secs(2)).unwrap();
}

/// The control: a job that forbids leaving it keeps the component in it
/// (the start falls back to that), and closing the job ends it.
#[cfg(windows)]
#[test]
fn a_component_cannot_leave_a_job_that_forbids_it() {
    if !node_or_skip("the component in a closed job") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut s = starter(dir.path());
    let job = term_core::stop::job::Job::kill_on_close().unwrap();
    put_in_job(&job, &s.child);
    let id = s.go();
    let _cleanup = Cleanup(id.clone());
    let host = OsProcesses::default();
    assert!(host.alive(&id));
    assert!(
        in_job(&job, id.pid),
        "the component left a job that forbids it"
    );
    drop(job);
    wait_until(
        "the command ended with its job",
        Duration::from_secs(10),
        || s.child.try_wait().unwrap().is_some(),
    );
    wait_until(
        "the component ended with the job",
        Duration::from_secs(10),
        || !host.alive(&id),
    );
}
