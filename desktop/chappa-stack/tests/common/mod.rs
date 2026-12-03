//! Shared fakes for the integration tests: a project in a temp folder, a
//! scripted engine, git, HTTP and process host, and a [`World`] made of
//! them.
#![allow(dead_code)]

pub mod person;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chappa_stack::identity::Token;
use chappa_stack::project::ProjectConfig;
use chappa_stack::server::Source;
use chappa_stack::world::{
    CliSteps, Locked, ProcessHost, ProcessId, SystemClock, ThreadSpawner, World,
};
use serde_json::Value;
use stack_core::checks::FakePorts;
use stack_core::cli::{CliRunner, FakeCli};
use stack_core::compose::FakeGateways;
use stack_core::jobs::RunBlock;
use stack_core::probe::FakeHttp;
use stack_core::provenance::{GitError, GitFacts};

pub const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
pub const PG_DIGEST: &str =
    "sha256:1111111111111111111111111111111111111111111111111111111111111111";
pub const TOKEN: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

pub fn example_source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../stack/examples/local")
}

pub fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            if entry.file_name() == ".work" {
                continue;
            }
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// The example stack copied into a temp folder.
pub struct Project {
    pub _tmp: tempfile::TempDir,
    pub dir: PathBuf,
}

impl Project {
    pub fn example() -> Project {
        stack_core::gate_store::install_for_tests();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("local");
        copy_dir(&example_source(), &dir);
        Project { _tmp: tmp, dir }
    }

    /// A project from a `chappa.yml` text (plus compose files by name).
    pub fn with(yml: &str, files: &[(&str, &str)]) -> Project {
        stack_core::gate_store::install_for_tests();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("proj");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("chappa.yml"), yml).unwrap();
        fs::write(dir.join(".gitignore"), ".work/\n.chappa/stack-state/\n").unwrap();
        for (name, text) in files {
            let p = dir.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        Project { _tmp: tmp, dir }
    }

    pub fn work(&self) -> PathBuf {
        self.dir.join(".work")
    }
}

#[derive(Default)]
pub struct FakeGit;

impl GitFacts for FakeGit {
    fn head_commit(&self, _: &Path) -> Result<String, GitError> {
        Ok(HEAD.into())
    }
    fn current_branch(&self, _: &Path) -> Result<Option<String>, GitError> {
        Ok(Some("main".into()))
    }
    fn count_between(&self, _: &Path, _: &str, _: &str) -> Result<u32, GitError> {
        Ok(0)
    }
    fn dirty_hash(&self, _: &Path) -> Result<Option<String>, GitError> {
        Ok(None)
    }
    fn commit_exists(&self, _: &Path, _: &str) -> Result<bool, GitError> {
        Ok(true)
    }
}

/// Processes that "run" until stopped: spawn hands out pids (each with the
/// start time [`FAKE_START`]), `alive` says whether a pid is still held by
/// the process that was started (the same start time), not stopped or
/// killed by the test.
#[derive(Default)]
pub struct FakeProcs {
    next: AtomicU32,
    /// pid → the start time of the process holding it now.
    pub alive: Mutex<BTreeMap<u32, u64>>,
    pub spawned: Mutex<Vec<RunBlock>>,
    pub stopped: Mutex<Vec<u32>>,
}

/// The start time every fake process is given.
pub const FAKE_START: u64 = 1_000;

impl FakeProcs {
    pub fn kill(&self, pid: u32) {
        self.alive.lock().unwrap().remove(&pid);
    }
    /// A process started by the stack runs as `pid`.
    pub fn set_alive(&self, pid: u32) {
        self.alive.lock().unwrap().insert(pid, FAKE_START);
    }
    /// The stack's process `pid` is gone and an unrelated one, started at
    /// `start`, was given its number.
    pub fn reuse(&self, pid: u32, start: u64) {
        self.alive.lock().unwrap().insert(pid, start);
    }
    /// The identity a process the stack started as `pid` was recorded with.
    pub fn id(pid: u32) -> ProcessId {
        ProcessId {
            pid,
            start: Some(FAKE_START),
            marker: Some(format!("marker-{pid}")),
        }
    }
}

impl ProcessHost for FakeProcs {
    fn spawn(&self, run: &RunBlock, log: &Path) -> Result<ProcessId, String> {
        let pid = 4000 + self.next.fetch_add(1, Ordering::SeqCst);
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(log, "listening\n").unwrap();
        self.set_alive(pid);
        self.spawned.lock().unwrap().push(run.clone());
        Ok(FakeProcs::id(pid))
    }
    fn alive(&self, id: &ProcessId) -> bool {
        id.start.is_some() && self.alive.lock().unwrap().get(&id.pid) == id.start.as_ref()
    }
    /// Ends the process only while it is the one recorded; the stop is
    /// recorded either way.
    fn stop(&self, id: &ProcessId, _grace: Duration) -> Result<(), String> {
        if self.alive(id) {
            self.alive.lock().unwrap().remove(&id.pid);
        }
        self.stopped.lock().unwrap().push(id.pid);
        Ok(())
    }
    fn pid_alive(&self, pid: u32) -> bool {
        self.alive.lock().unwrap().contains_key(&pid)
    }
}

pub struct Fakes {
    pub cli: Arc<Locked<FakeCli>>,
    pub http: Arc<Locked<FakeHttp>>,
    pub procs: Arc<FakeProcs>,
    pub world: World,
}

/// A world of fakes around `cli` and `http`. The process's gate storage
/// is installed on the way (one temp folder every test shares; records are
/// keyed by project, and each test has its own).
pub fn fakes(cli: FakeCli, http: FakeHttp) -> Fakes {
    stack_core::gate_store::install_for_tests();
    let cli = Locked::new(cli);
    let http = Locked::new(http);
    let procs = Arc::new(FakeProcs::default());
    let world = World {
        cli: cli.clone(),
        registry: cli.clone(),
        git: Locked::new(FakeGit),
        git_cli: Arc::new(CliRunner),
        http: http.clone(),
        gateways: Locked::new(FakeGateways::default()),
        ports: Locked::new(FakePorts::default()),
        hosts_text: Some("127.0.0.1 localhost dev.example.test\n".into()),
        steps: Arc::new(CliSteps(cli.clone())),
        procs: procs.clone(),
        spawner: Arc::new(ThreadSpawner),
        exe: PathBuf::from("/opt/chappa/chappa-stack"),
        settle: Duration::ZERO,
        clock: Arc::new(SystemClock),
        hook_retry: Duration::ZERO,
        scripts: cli.clone(),
        running_scripts: Arc::new(chappa_stack::world::RunningScripts::default()),
        secrets: Arc::new(chappa_stack::secret_scan::NoScanner),
        gitleaks_config: None,
        project_scan_config: Default::default(),
    };
    Fakes {
        cli,
        http,
        procs,
        world,
    }
}

/// A runner over the project in `dir`, as the app launched it: it holds the
/// launch key and reads the shared test gate (see [`person`]).
pub fn source(world: World, dir: &Path) -> Arc<Source> {
    let src = Source::new(
        world,
        ProjectConfig::new(dir),
        Token::parse(TOKEN).unwrap(),
        "127.0.0.1:5000".into(),
    );
    src.set_person_check(person::launched_check());
    src
}

/// The gate records of the project (or work folder) in `dir`.
pub fn gate(dir: &Path) -> stack_core::gate_store::GateProject {
    stack_core::gate_store::install_for_tests();
    stack_core::gate_store::for_dir(dir).unwrap()
}

/// Bind `slot` of the project in `dir` to `item`, the way an activation
/// records it.
pub fn bind(dir: &Path, slot: u32, item: &str, instance: &str) {
    let g = gate(dir);
    let mut a = stack_core::intent::ActiveRecord::load(&g).unwrap();
    a.set(slot, item, instance, "2026-11-14T12:00:00Z");
    a.save(&g).unwrap();
}

/// Unbind every slot of the project in `dir`.
pub fn unbind_all(dir: &Path) {
    gate(dir)
        .remove(
            stack_core::gate_store::Scope::Project,
            stack_core::intent::ACTIVE_RECORD,
        )
        .unwrap();
}

pub fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

/// GET through the handler with the token.
pub fn get(src: &Source, path: &str) -> (u16, Value) {
    src.handle("GET", path, Some(&bearer()), false, "")
}

/// POST through the handler with the token. A call that needs the person's
/// approval (an acknowledgement, a destructive action, a workflow move) is
/// made the way the app makes it after the person's touch: named as a
/// person and carrying the proof. [`post_unsigned`] sends it bare.
pub fn post(src: &Source, path: &str, body: &Value, runs_jobs: bool) -> (u16, Value) {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("");
    if person_gate::proof::runner_action_kind(id).is_none() {
        return post_unsigned(src, path, body, runs_jobs);
    }
    post_as(src, path, body, runs_jobs, Some(person::PERSON))
}

/// POST as `actor`, signed as the app signs a call the person approved
/// when the call needs it and `actor` is a person.
pub fn post_as(
    src: &Source,
    path: &str,
    body: &Value,
    runs_jobs: bool,
    actor: Option<&str>,
) -> (u16, Value) {
    let human = actor.is_some_and(|a| a.starts_with("human:"));
    let body = if human {
        person::signed(src, body)
    } else {
        body.clone()
    };
    src.handle_as(
        "POST",
        path,
        Some(&bearer()),
        &chappa_stack::server::Caller {
            runs_jobs,
            actor: actor.map(str::to_string),
        },
        &body.to_string(),
    )
}

/// POST exactly `body`, with no actor and no proof.
pub fn post_unsigned(src: &Source, path: &str, body: &Value, runs_jobs: bool) -> (u16, Value) {
    src.handle("POST", path, Some(&bearer()), runs_jobs, &body.to_string())
}

// ------------------------------------------------------------ containers

/// One container as `compose ps` and `inspect` show it.
#[derive(Clone)]
pub struct Ctr {
    pub service: &'static str,
    pub state: &'static str,
    pub health: &'static str,
    pub exit: i32,
    pub restarts: u32,
}

impl Ctr {
    pub fn running(service: &'static str) -> Self {
        Ctr {
            service,
            state: "running",
            health: "",
            exit: 0,
            restarts: 0,
        }
    }
    pub fn exited(service: &'static str, exit: i32) -> Self {
        Ctr {
            state: "exited",
            exit,
            ..Ctr::running(service)
        }
    }
    pub fn health(mut self, h: &'static str) -> Self {
        self.health = h;
        self
    }
    pub fn restarts(mut self, n: u32) -> Self {
        self.restarts = n;
        self
    }
    pub fn state(mut self, s: &'static str) -> Self {
        self.state = s;
        self
    }
    pub fn name(&self, project: &str) -> String {
        format!("{project}-{}-1", self.service)
    }
    pub fn ps(&self, project: &str) -> Value {
        serde_json::json!({
            "Name": self.name(project),
            "Service": self.service,
            "State": self.state,
            "Health": self.health,
            "ExitCode": self.exit,
        })
    }
    pub fn inspect(&self, project: &str) -> Value {
        let health = if self.health.is_empty() {
            Value::Null
        } else {
            serde_json::json!({ "Status": self.health })
        };
        serde_json::json!({
            "Name": format!("/{}", self.name(project)),
            "RestartCount": self.restarts,
            "Image": "sha256:feedface",
            "State": {
                "Status": self.state,
                "Running": self.state == "running",
                "Restarting": self.state == "restarting",
                "ExitCode": self.exit,
                "StartedAt": "2026-11-13T10:00:00.5Z",
                "Health": health,
            },
            "Config": { "Image": "", "Labels": {} },
            "HostConfig": { "ExtraHosts": null },
        })
    }
}

/// `docker compose -p <project> ps` / `docker inspect` answering with
/// `ctrs`, added to `cli`.
pub fn with_docker_project(cli: FakeCli, project: &str, ctrs: &[Ctr]) -> FakeCli {
    let ps: Vec<String> = ctrs.iter().map(|c| c.ps(project).to_string()).collect();
    let inspect: Vec<Value> = ctrs.iter().map(|c| c.inspect(project)).collect();
    cli.on(&["docker", "compose", "-p", project, "ps"], &ps.join("\n"))
        .on(
            &["docker", "inspect", "--type", "container"],
            &Value::from(inspect).to_string(),
        )
}

/// A docker engine that answers `version` and `info`.
pub fn docker_facts(cli: FakeCli) -> FakeCli {
    cli.on(
        &["docker", "version", "--format", "json"],
        r#"{"Client":{"Version":"29.0.0"},"Server":{"Version":"29.0.0"}}"#,
    )
    .on(
        &["docker", "info", "--format", "json"],
        r#"{"OSType":"linux","ServerVersion":"29.0.0","MemTotal":17179869184,"ServerErrors":[]}"#,
    )
}

/// Replace the project folder (and backslashes) in every string, so a
/// payload compares the same on every machine.
pub fn scrub(v: &mut Value, dir: &Path) {
    let d = dir.display().to_string();
    let d_fwd = d.replace('\\', "/");
    match v {
        Value::String(s) => {
            let t = s.replace(&d, "<project>").replace('\\', "/");
            *s = t.replace(&d_fwd, "<project>");
        }
        Value::Array(a) => a.iter_mut().for_each(|x| scrub(x, dir)),
        Value::Object(o) => o.values_mut().for_each(|x| scrub(x, dir)),
        _ => {}
    }
}

/// Wait (up to 10 s) until `f` holds.
/// Whether `node` runs here. On CI it must: a missing tool there would turn
/// the tests that need it into silent passes.
pub fn node_or_skip(what: &str) -> bool {
    let ok = std::process::Command::new("node")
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

pub fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

// ------------------------------------------------------------------- git

/// git for setting test repos up, isolated from the machine's settings and
/// with fixed dates, so commits come out the same on every run.
pub fn test_git(dir: &Path, args: &[&str]) -> String {
    let empty = std::env::temp_dir().join("chappa-stack-test-empty-gitconfig");
    let _ = fs::write(&empty, "");
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &empty)
        .env("GIT_AUTHOR_DATE", "2026-11-14T12:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-11-14T12:00:00Z")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Whether git is on PATH (tests that need it skip with a line otherwise).
pub fn has_git() -> bool {
    let ok = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipped: git is not on PATH");
    }
    ok
}

/// Write `file` and commit it.
pub fn commit_file(dir: &Path, file: &str, text: &str, message: &str) {
    fs::write(dir.join(file), text).unwrap();
    test_git(dir, &["add", file]);
    test_git(dir, &["commit", "-q", "-m", message]);
}

/// A bare `origins/<repo>.git` and its shared clone `clones/<repo>` beside
/// `beside` (the stack project), with one commit on `main` pushed.
pub fn origin_and_clone(beside: &Path, repo: &str) -> (PathBuf, PathBuf) {
    let root = beside.parent().unwrap();
    let origins = root.join("origins");
    let clones = root.join("clones");
    fs::create_dir_all(&origins).unwrap();
    fs::create_dir_all(&clones).unwrap();
    let bare = origins.join(format!("{repo}.git"));
    test_git(&origins, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    let clone = clones.join(repo);
    test_git(
        &clones,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    commit_file(&clone, "README", &format!("{repo}\n"), "start");
    test_git(&clone, &["push", "-q", "origin", "main"]);
    (bare, clone)
}
