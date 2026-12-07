//! Everything outside this process the runner talks to, as one bundle of
//! shareable trait objects: the engine CLI, git, HTTP probes, the gateway
//! resolver, the port probe, how a job's long steps run, how process
//! components are started and stopped, and how a headless job is spawned.
//!
//! The server answers requests on several threads and refreshes caches on
//! another, so every tool here is `Send + Sync`. Tests swap any of them for
//! a fake ([`Locked`] makes stack-core's single-threaded fakes shareable).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use term_core::stop::StopOps;

use stack_core::checks::{PortProbe, StdPortProbe};
use stack_core::cli::{CliError, CliOutput, CliRunner, EngineCli, Invocation};
use stack_core::compose::{CliGatewayResolver, Gateway, GatewayResolver};
use stack_core::definition::{ContainerOs, EngineRef};
use stack_core::intent::format_utc;
use stack_core::jobs::RunBlock;
use stack_core::probe::{ProbeHttp, ProbeResponse, StdHttp};
use stack_core::provenance::{GitCli, GitError, GitFacts};
use stack_core::safety::secrets::config::ProjectScanConfig;

pub type Shared<T> = Arc<T>;

/// The tools a server, a job and the background refresher share.
#[derive(Clone)]
pub struct World {
    /// Quick engine questions (`ps`, `inspect`, `image inspect`).
    pub cli: Shared<dyn EngineCli + Send + Sync>,
    /// Registry questions (`manifest inspect`) asked off the status path.
    pub registry: Shared<dyn EngineCli + Send + Sync>,
    pub git: Shared<dyn GitFacts + Send + Sync>,
    /// `git` for item workspaces (worktrees, fetches, `ls-remote`), argv
    /// only, each call under its own time limit.
    pub git_cli: Shared<dyn EngineCli + Send + Sync>,
    pub http: Shared<dyn ProbeHttp + Send + Sync>,
    pub gateways: Shared<dyn GatewayResolver + Send + Sync>,
    pub ports: Shared<dyn PortProbe + Send + Sync>,
    /// Hosts-file text to check instead of the machine's (tests).
    pub hosts_text: Option<String>,
    /// How a job's engine commands run.
    pub steps: Shared<dyn StepExec + Send + Sync>,
    /// How process components are started, watched and stopped.
    pub procs: Shared<dyn ProcessHost + Send + Sync>,
    /// How a job is started when the caller cannot host a pane.
    pub spawner: Shared<dyn JobSpawner + Send + Sync>,
    /// The program a pane runs for `run-job`, `follow` and `follow-command`
    /// (`chappa-stack`; see [`runner_exe`]).
    pub exe: PathBuf,
    /// How long a freshly started process component must stay alive to
    /// count as started.
    pub settle: Duration,
    /// What time it is: data-safety scan times and the `every:` schedule.
    pub clock: Shared<dyn Clock + Send + Sync>,
    /// The pause between attempts of a data-safety hook run right after
    /// up, while a database may still be starting.
    pub hook_retry: Duration,
    /// How status and plan scripts run (the background pool's runs).
    pub scripts: Shared<dyn EngineCli + Send + Sync>,
    /// The scripts [`World::scripts`] has in flight, so shutdown can end
    /// them instead of leaving them to their own time limits.
    pub running_scripts: Shared<RunningScripts>,
    /// The secret scanner: gitleaks on `PATH` for real, a fake in tests.
    pub secrets: Shared<dyn crate::secret_scan::ScannerSource + Send + Sync>,
    /// The gitleaks config the app's Settings name, when they name one. The
    /// real scanner uses it, and every job is started with it
    /// ([`World::job_argv`]) so a job's scans use the same rules.
    pub gitleaks_config: Option<PathBuf>,
    /// The gitleaks config the chappa.yml that starts this runner names
    /// (`secretScan.config`: the project's, or the workspace file's) with the
    /// hash the person trusted, as the app hands it over. Every scan
    /// re-reads and re-hashes the file and adds it only while it matches;
    /// otherwise the scans run without it, with a banner (see
    /// [`stack_core::safety::secrets::config`]). Jobs get it too.
    pub project_scan_config: ProjectScanConfig,
}

/// The argument that carries [`World::gitleaks_config`] on `serve` and
/// `run-job`.
pub const GITLEAKS_CONFIG_ARG: &str = "--gitleaks-config";
/// The arguments that carry [`World::project_scan_config`]: its path, and
/// its trusted hash (`none` while it is not trusted).
pub const PROJECT_GITLEAKS_CONFIG_ARG: &str = "--project-gitleaks-config";
pub const PROJECT_GITLEAKS_CONFIG_HASH_ARG: &str = "--project-gitleaks-config-hash";

/// The argument naming the app-private gate storage's folder on `serve`
/// and `run-job` (see [`stack_core::gate_store`]). Without it, the folder
/// under the app's config folder, found the way the app finds it.
pub const STATE_DIR_ARG: &str = "--state-dir";

/// The default for [`World::settle`].
pub const PROCESS_SETTLE: Duration = Duration::from_millis(1500);
/// The default for [`World::hook_retry`].
pub const HOOK_RETRY: Duration = Duration::from_secs(3);

/// The program's own file name.
const RUNNER_NAME: &str = "chappa-stack";
/// The `chappa-stack` program that panes and detached jobs run (`run-job`,
/// `follow`, `follow-command`): this process when it is `chappa-stack` (the
/// app launches the runner as its own process, the usual case), else a
/// `chappa-stack` program in the same folder as the running one (the runner
/// embedded in another host shipped beside it), else the bare name, found on
/// `PATH` by whatever starts it. Never another program: a command built for
/// a pane must not start a test harness or an embedding host in its place.
/// No folder above is searched, so a `chappa-stack` planted higher up the
/// tree is never what runs. (Tests set [`World::exe`] themselves.)
pub fn runner_exe(current: Option<&Path>) -> PathBuf {
    let file = format!("{RUNNER_NAME}{}", std::env::consts::EXE_SUFFIX);
    let Some(current) = current else {
        return PathBuf::from(RUNNER_NAME);
    };
    let is_runner = current
        .file_stem()
        .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(RUNNER_NAME));
    if is_runner {
        return current.to_path_buf();
    }
    current
        .parent()
        .map(|dir| dir.join(&file))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(RUNNER_NAME))
}

impl World {
    /// The real machine: engines, git and HTTP for real.
    pub fn real() -> World {
        let cli: Shared<dyn EngineCli + Send + Sync> = Arc::new(CliRunner);
        let running_scripts = Arc::new(RunningScripts::default());
        let exe = runner_exe(std::env::current_exe().ok().as_deref());
        World {
            scripts: Arc::new(ScriptCli {
                running: running_scripts.clone(),
            }),
            running_scripts,
            cli: cli.clone(),
            registry: cli.clone(),
            git: Arc::new(GitCli::default()),
            git_cli: Arc::new(CliRunner),
            http: Arc::new(StdHttp),
            gateways: Arc::new(CachedGateways::new(CliGateways(cli))),
            ports: Arc::new(StdPortProbe),
            hosts_text: None,
            steps: Arc::new(ChildSteps),
            procs: Arc::new(OsProcesses {
                breaker: Some(exe.clone()),
            }),
            spawner: Arc::new(DetachedSpawner),
            exe,
            settle: PROCESS_SETTLE,
            clock: Arc::new(SystemClock),
            hook_retry: HOOK_RETRY,
            secrets: Arc::new(crate::secret_scan::GitleaksOnPath::default()),
            gitleaks_config: None,
            project_scan_config: ProjectScanConfig::None,
        }
    }

    /// The real world scanning with `config` (the app's Settings value)
    /// added to the built-in rules.
    pub fn with_gitleaks_config(mut self, config: Option<PathBuf>) -> World {
        self.gitleaks_config = config;
        self.secrets = Arc::new(crate::secret_scan::GitleaksOnPath {
            config: self.gitleaks_config.clone(),
            project: self.project_scan_config.clone(),
        });
        self
    }

    /// The real world scanning with the project's own config first, while
    /// it is the trusted one (see [`World::project_scan_config`]).
    pub fn with_project_scan_config(mut self, project: ProjectScanConfig) -> World {
        self.project_scan_config = project;
        self.secrets = Arc::new(crate::secret_scan::GitleaksOnPath {
            config: self.gitleaks_config.clone(),
            project: self.project_scan_config.clone(),
        });
        self
    }

    /// `run-job <id>` as this executable runs it, carrying the gitleaks
    /// configs on, so a job scans with the rules the source was started with.
    pub fn job_argv(&self, job_id: &str) -> Vec<String> {
        let mut argv = vec![
            self.exe.display().to_string(),
            "run-job".to_string(),
            job_id.to_string(),
        ];
        // The job reads its plan from the gate storage this process uses.
        if let Ok(store) = stack_core::gate_store::GateStore::installed() {
            argv.push(STATE_DIR_ARG.to_string());
            argv.push(store.root().display().to_string());
        }
        if let Some(c) = &self.gitleaks_config {
            argv.push(GITLEAKS_CONFIG_ARG.to_string());
            argv.push(c.display().to_string());
        }
        if let Some((path, hash)) = self.project_scan_config.args() {
            argv.push(PROJECT_GITLEAKS_CONFIG_ARG.to_string());
            argv.push(path.display().to_string());
            argv.push(PROJECT_GITLEAKS_CONFIG_HASH_ARG.to_string());
            argv.push(hash.to_string());
        }
        argv
    }
}

/// The gateway rule through a shared CLI.
pub struct CliGateways(pub Shared<dyn EngineCli + Send + Sync>);

impl GatewayResolver for CliGateways {
    fn gateway(&self, engine: &EngineRef, os: Option<ContainerOs>) -> Result<Gateway, String> {
        CliGatewayResolver { cli: &*self.0 }.gateway(engine, os)
    }
}

/// How long a resolved gateway is reused. Asking costs an engine call
/// (`docker info`, `network inspect`, `machine ssh`) that can take seconds,
/// and a gateway only moves when an engine restarts; a job runs in its own
/// process and so always asks afresh.
pub const GATEWAY_TTL: Duration = Duration::from_secs(60);
/// A failed lookup is retried sooner.
pub const GATEWAY_FAILURE_TTL: Duration = Duration::from_secs(10);

type GatewayAnswer = (Instant, Result<Gateway, String>);

/// A [`GatewayResolver`] that remembers answers per engine for a while, so
/// a status poll does not ask every engine for its gateway each time.
pub struct CachedGateways<G> {
    inner: G,
    answers: Mutex<std::collections::HashMap<String, GatewayAnswer>>,
}

impl<G> CachedGateways<G> {
    pub fn new(inner: G) -> Self {
        Self {
            inner,
            answers: Mutex::new(std::collections::HashMap::new()),
        }
    }
}

impl<G: GatewayResolver> GatewayResolver for CachedGateways<G> {
    fn gateway(&self, engine: &EngineRef, os: Option<ContainerOs>) -> Result<Gateway, String> {
        let now = Instant::now();
        if let Some((at, answer)) = self
            .answers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&engine.name)
        {
            let ttl = if answer.is_ok() {
                GATEWAY_TTL
            } else {
                GATEWAY_FAILURE_TTL
            };
            if now.duration_since(*at) < ttl {
                return answer.clone();
            }
        }
        let answer = self.inner.gateway(engine, os);
        self.answers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(engine.name.clone(), (now, answer.clone()));
        answer
    }
}

/// A single-threaded tool behind a mutex, so stack-core's fakes (which
/// record calls in a `RefCell`) can be shared across threads.
pub struct Locked<T>(pub Mutex<T>);

impl<T> Locked<T> {
    pub fn new(inner: T) -> Arc<Self> {
        Arc::new(Locked(Mutex::new(inner)))
    }

    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

impl<T: EngineCli> EngineCli for Locked<T> {
    fn run(&self, inv: &Invocation) -> Result<CliOutput, CliError> {
        self.with(|c| c.run(inv))
    }
}

impl<T: ProbeHttp> ProbeHttp for Locked<T> {
    fn get(&self, url: &str, timeout: Duration) -> ProbeResponse {
        self.with(|h| h.get(url, timeout))
    }
}

impl<T: GatewayResolver> GatewayResolver for Locked<T> {
    fn gateway(&self, engine: &EngineRef, os: Option<ContainerOs>) -> Result<Gateway, String> {
        self.with(|g| g.gateway(engine, os))
    }
}

impl<T: PortProbe> PortProbe for Locked<T> {
    fn is_free(&self, port: u16) -> bool {
        self.with(|p| p.is_free(port))
    }
    fn release_grace(&self) -> Duration {
        self.with(|p| p.release_grace())
    }
    fn wait(&self, step: Duration) {
        self.with(|p| p.wait(step))
    }
}

impl<T: GitFacts> GitFacts for Locked<T> {
    fn head_commit(&self, repo: &Path) -> Result<String, GitError> {
        self.with(|g| g.head_commit(repo))
    }
    fn current_branch(&self, repo: &Path) -> Result<Option<String>, GitError> {
        self.with(|g| g.current_branch(repo))
    }
    fn count_between(&self, repo: &Path, from: &str, to: &str) -> Result<u32, GitError> {
        self.with(|g| g.count_between(repo, from, to))
    }
    fn dirty_hash(&self, repo: &Path) -> Result<Option<String>, GitError> {
        self.with(|g| g.dirty_hash(repo))
    }
    fn commit_exists(&self, repo: &Path, sha: &str) -> Result<bool, GitError> {
        self.with(|g| g.commit_exists(repo, sha))
    }
}

// ----------------------------------------------------------------- clock

/// The time, as UTC text (`2026-11-14T12:00:00Z`) and as epoch seconds.
pub trait Clock {
    fn now_secs(&self) -> u64;
    fn now_utc(&self) -> String {
        format_utc(self.now_secs())
    }
}

/// The machine's clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_secs(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

/// A clock that moves only when told to (tests of the schedule).
pub struct ManualClock(pub std::sync::atomic::AtomicU64);

impl ManualClock {
    pub fn at(utc: &str) -> Arc<ManualClock> {
        Arc::new(ManualClock(std::sync::atomic::AtomicU64::new(
            stack_core::compose::parse_utc(utc).unwrap_or(0),
        )))
    }

    pub fn advance(&self, by: Duration) {
        self.0
            .fetch_add(by.as_secs(), std::sync::atomic::Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_secs(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

// ------------------------------------------------------------- step exec

/// A job's stop request, shared between the thread that watches for it and
/// the steps that must end when it comes.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }

    pub fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// What a step that was cancelled answers (the runner tells a cancel from
/// a failure by [`Cancel::is_set`]).
pub const CANCELLED_STEP: &str = "cancelled; it was stopped with every process it started";

/// Runs one engine command of a job, sending its output, line by line, to
/// `out`, and returns its exit code. Errors are a command that could not
/// start, ran out of time, or was cancelled: once `cancel` is set the
/// command is stopped with every process it started, and the call returns
/// only after they are gone.
pub trait StepExec {
    fn run(
        &self,
        run: &RunBlock,
        limit: Duration,
        cancel: &Cancel,
        out: &mut dyn FnMut(&str),
    ) -> Result<i32, String>;

    /// [`StepExec::run`] for a command that may start children of its own
    /// (a project's script): when it runs out of time, its whole process
    /// tree is stopped, not just the first process.
    fn run_tree(
        &self,
        run: &RunBlock,
        limit: Duration,
        cancel: &Cancel,
        out: &mut dyn FnMut(&str),
    ) -> Result<i32, String> {
        self.run(run, limit, cancel, out)
    }
}

/// The real thing: a child process with both pipes streamed as they come.
pub struct ChildSteps;

impl StepExec for ChildSteps {
    fn run(
        &self,
        run: &RunBlock,
        limit: Duration,
        cancel: &Cancel,
        out: &mut dyn FnMut(&str),
    ) -> Result<i32, String> {
        run_child(run, limit, cancel, out, false)
    }

    fn run_tree(
        &self,
        run: &RunBlock,
        limit: Duration,
        cancel: &Cancel,
        out: &mut dyn FnMut(&str),
    ) -> Result<i32, String> {
        run_child(run, limit, cancel, out, true)
    }
}

/// What holds a running script's whole tree: its job object on Windows
/// (`None` when none could be made), nothing elsewhere (the script leads
/// its own process group).
#[cfg(windows)]
type ScriptTree = Option<Arc<job_object::Tree>>;
#[cfg(not(windows))]
#[derive(Clone)]
struct ScriptTree;

/// The status and plan scripts in flight, by process id.
#[derive(Default)]
pub struct RunningScripts(Mutex<HashMap<u32, ScriptTree>>);

impl std::fmt::Debug for RunningScripts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RunningScripts").field(&self.pids()).finish()
    }
}

impl RunningScripts {
    fn add(&self, pid: u32, tree: ScriptTree) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(pid, tree);
    }

    fn remove(&self, pid: u32) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&pid);
    }

    /// The scripts running now.
    pub fn pids(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .copied()
            .collect();
        v.sort_unstable();
        v
    }

    /// Stop every script in flight and everything each one started (on
    /// shutdown). The ids stopped.
    pub fn kill_all(&self) -> Vec<u32> {
        let scripts: Vec<(u32, ScriptTree)> = self
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(pid, tree)| (*pid, tree.clone()))
            .collect();
        for (pid, tree) in &scripts {
            end_script_tree(*pid, tree);
        }
        let mut pids: Vec<u32> = scripts.into_iter().map(|(pid, _)| pid).collect();
        pids.sort_unstable();
        pids
    }
}

/// End a script and everything it started: its job object on Windows (which
/// holds grandchildren whose parent already exited), `taskkill /T` when it
/// has none; its process group elsewhere (the group keeps the script's pid
/// as its id while any member is left). On Windows it is called only while
/// the script's handle is still held, so its pid cannot belong to anyone
/// else yet.
#[allow(unused_variables)]
fn end_script_tree(pid: u32, tree: &ScriptTree) {
    #[cfg(windows)]
    if let Some(job) = tree {
        job.kill_and_wait(Duration::from_secs(5));
        return;
    }
    kill_tree(pid);
}

/// Runs status and plan scripts: like stack-core's `CliRunner` (argv only,
/// captured, capped, under the invocation's time limit), but each script
/// leads its own process group on Unix and runs in a job object of its own
/// on Windows, is listed in [`RunningScripts`] while it runs, and is stopped
/// with every process it started when it runs out of time or the source
/// shuts down. When it exits, whatever it left running is ended too: a
/// status script answers and is done, and a process it left behind holding
/// its output pipes would otherwise outlive it unnoticed.
pub struct ScriptCli {
    pub running: Arc<RunningScripts>,
}

/// Most stdout and stderr kept from one script run.
const SCRIPT_STDOUT_CAP: usize = 8 * 1024 * 1024;
const SCRIPT_STDERR_CAP: usize = 1024 * 1024;
/// How long, once a script has exited and its tree is ended, its output is
/// waited for. What was read by then is the answer.
const SCRIPT_PIPE_GRACE: Duration = Duration::from_secs(2);

impl EngineCli for ScriptCli {
    fn run(&self, inv: &Invocation) -> Result<CliOutput, CliError> {
        let mut cmd = Command::new(&inv.program);
        cmd.args(&inv.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        stack_core::child_env::scrub(&mut cmd);
        for (k, v) in &inv.env {
            if !stack_core::child_env::SCRUBBED.contains(&k.as_str()) {
                cmd.env(k, v);
            }
        }
        if let Some(cwd) = &inv.cwd {
            cmd.current_dir(cwd);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        let job = job_object::Tree::new();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // Created suspended, so nothing it starts escapes the job.
            if job.is_some() {
                cmd.creation_flags(job_object::CREATE_SUSPENDED);
            }
        }
        let mut child = cmd.spawn().map_err(|e| CliError::Spawn {
            program: inv.program.clone(),
            message: e.to_string(),
        })?;
        let pid = child.id();
        // A job that cannot take it (an outer job forbids nesting) leaves
        // the `taskkill /T` stop.
        #[cfg(windows)]
        let tree: ScriptTree = job.and_then(|j| {
            let adopted = j.adopt(&child);
            job_object::resume(pid);
            adopted.then(|| Arc::new(j))
        });
        #[cfg(not(windows))]
        let tree = ScriptTree;
        self.running.add(pid, tree.clone());
        let stdout = stack_core::pipes::capture(child.stdout.take(), SCRIPT_STDOUT_CAP);
        let stderr = stack_core::pipes::capture(child.stderr.take(), SCRIPT_STDERR_CAP);
        let deadline = Instant::now() + Duration::from_secs(inv.timeout_secs);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => {
                    end_script_tree(pid, &tree);
                    let _ = child.kill();
                    let _ = child.wait();
                    self.running.remove(pid);
                    return Err(CliError::Spawn {
                        program: inv.program.clone(),
                        message: format!("waiting: {e}"),
                    });
                }
            }
            if Instant::now() >= deadline {
                end_script_tree(pid, &tree);
                let _ = child.kill();
                let _ = child.wait();
                self.running.remove(pid);
                return Err(CliError::Timeout {
                    command: inv.to_string(),
                    seconds: inv.timeout_secs,
                });
            }
            thread::sleep(Duration::from_millis(15));
        };
        // `child` (and so, on Windows, its handle) is still held here.
        end_script_tree(pid, &tree);
        self.running.remove(pid);
        let read_by = Instant::now() + SCRIPT_PIPE_GRACE;
        let stdout = stack_core::pipes::finish_by(stdout, read_by);
        let stderr = stack_core::pipes::finish_by(stderr, read_by);
        drop(child);
        Ok(CliOutput {
            status: status.code(),
            stdout: String::from_utf8_lossy(&stdout.bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
        })
    }
}

/// Stop `pid` and everything it started: `taskkill /T` on Windows, the
/// process group (which the child leads) elsewhere.
fn kill_tree(pid: u32) {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("kill");
        c.args(["-KILL", &format!("-{pid}")]);
        c
    };
    let _ = stack_core::child_env::scrub(&mut cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// What a timed-out step says about work it handed elsewhere: a container
/// engine runs builds and containers in its own daemon, which stopping the
/// command does not reach.
pub const ENGINE_WORK_MAY_CONTINUE: &str =
    "work it handed to a container engine (a build, containers starting) may still be running there";

/// Run one command with both pipes streamed to `out`, under `limit`. With
/// `tree`, a timeout or a cancel stops all of its descendants (Unix: its
/// process group). On Windows every command runs in a job object of its
/// own: a timeout or a cancel ends the whole tree, children whose parent
/// already exited included, and when the runner itself dies mid-step (its
/// pane closed) the job object takes the tree with it. A command that ends
/// normally may leave processes it meant to leave (a script starting a
/// daemon): they are let go.
///
/// Every command starts out of reach of the terminal's Ctrl+C, which only
/// the runner handles (see [`crate::interrupt`]): in its own process group
/// on Unix, in a new console process group on Windows.
fn run_child(
    run: &RunBlock,
    limit: Duration,
    cancel: &Cancel,
    out: &mut dyn FnMut(&str),
    tree: bool,
) -> Result<i32, String> {
    let mut cmd = command_in(&run.argv, Some(&run.cwd))?;
    cmd.current_dir(&run.cwd)
        .envs(child_env(&run.env))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    let job = job_object::Tree::new();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let suspended = if job.is_some() {
            job_object::CREATE_SUSPENDED
        } else {
            0
        };
        // A new console process group: Ctrl+C is ignored in it and in
        // everything it starts.
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | suspended);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start `{}`: {e}", run.argv[0]))?;
    // Until this returns, a hangup ends this command's process group.
    let _group = crate::interrupt::StepGroup::started(child.id());
    // Adopted while still suspended, so nothing it starts escapes; a job
    // object that cannot take it (an outer job forbids nesting) leaves the
    // `taskkill /T` stop.
    #[cfg(windows)]
    let job = job.filter(|j| {
        let adopted = j.adopt(&child);
        job_object::resume(child.id());
        adopted
    });
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let readers: Vec<_> = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|pipe| {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut buf = Vec::new();
            while let Ok(n) = reader.read_until(b'\n', &mut buf) {
                if n == 0 {
                    break;
                }
                let line = String::from_utf8_lossy(&buf);
                let _ = tx.send(line.trim_end_matches(['\r', '\n']).to_string());
                buf.clear();
            }
        })
    })
    .collect();
    drop(tx);
    let stops_tree = tree || cfg!(windows);
    // Stop the command and everything it started that can be reached, and
    // come back once they are gone.
    let stop_all = |child: &mut Child| {
        #[cfg(windows)]
        if let Some(j) = &job {
            j.kill_and_wait(Duration::from_secs(10));
        }
        if stops_tree {
            kill_tree(child.id());
        }
        let _ = child.kill();
        let _ = child.wait();
        #[cfg(unix)]
        if tree {
            wait_group_gone(child.id(), Duration::from_secs(10));
        }
    };
    let deadline = Instant::now() + limit;
    let status = loop {
        while let Ok(line) = rx.try_recv() {
            out(&line);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => return Err(format!("cannot wait for `{}`: {e}", run.argv[0])),
        }
        if cancel.is_set() {
            stop_all(&mut child);
            while let Ok(line) = rx.try_recv() {
                out(&line);
            }
            return Err(if stops_tree {
                CANCELLED_STEP.to_string()
            } else {
                "cancelled; the command was stopped".to_string()
            });
        }
        if Instant::now() >= deadline {
            stop_all(&mut child);
            return Err(format!(
                "timed out after {}; {} was stopped, and {ENGINE_WORK_MAY_CONTINUE}",
                crate::timeouts::describe(limit),
                if stops_tree {
                    "it and every process it started"
                } else {
                    "the command"
                }
            ));
        }
        thread::sleep(Duration::from_millis(50));
    };
    #[cfg(windows)]
    if let Some(j) = job {
        j.release();
    }
    // A process the command left running may still hold its pipes:
    // read what is there, and stop waiting after a short grace.
    let grace = Instant::now() + Duration::from_secs(2);
    while readers.iter().any(|r| !r.is_finished()) && Instant::now() < grace {
        while let Ok(line) = rx.try_recv() {
            out(&line);
        }
        thread::sleep(Duration::from_millis(20));
    }
    while let Ok(line) = rx.try_recv() {
        out(&line);
    }
    Ok(status.code().unwrap_or(-1))
}

/// Wait until no process of the group `pgid` is left (Unix).
#[cfg(unix)]
fn wait_group_gone(pgid: u32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        let alive =
            quiet("kill", &["-0", "--", &format!("-{pgid}")]).is_some_and(|o| o.status.success());
        if !alive {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// A job object per step command (Windows): every process the command
/// starts stays in it, so the tree ends as one, including children whose
/// parent already exited (which `taskkill /T` cannot find).
#[cfg(windows)]
mod job_object {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    pub use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    /// One job object; while it is held, closing it (this process ending
    /// included) ends every process in it.
    pub struct Tree(HANDLE);

    // SAFETY: a job handle may be used from any thread; it is closed once,
    // on drop.
    unsafe impl Send for Tree {}
    unsafe impl Sync for Tree {}

    impl Tree {
        pub fn new() -> Option<Tree> {
            // SAFETY: both arguments may be null (default security, no name).
            let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if h.is_null() {
                return None;
            }
            let tree = Tree(h);
            tree.set_kill_on_close(true).then_some(tree)
        }

        fn set_kill_on_close(&self, on: bool) -> bool {
            // SAFETY: a zeroed limit block is valid (no limits).
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            if on {
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            // SAFETY: the handle is ours and the block is the size given.
            unsafe {
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) != 0
            }
        }

        /// Put `child` in the job.
        pub fn adopt(&self, child: &std::process::Child) -> bool {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: both handles are valid for the call.
            unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) != 0 }
        }

        fn active(&self) -> u32 {
            // SAFETY: a zeroed accounting block is valid.
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the handle is ours and the block is the size given.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                0
            } else {
                info.ActiveProcesses
            }
        }

        /// End every process in the job and wait (up to `within`) until
        /// none is left.
        pub fn kill_and_wait(&self, within: Duration) {
            // SAFETY: the handle is ours.
            unsafe { TerminateJobObject(self.0, 1) };
            let deadline = Instant::now() + within;
            while self.active() > 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// Let what is left run on after this handle closes.
        pub fn release(self) {
            self.set_kill_on_close(false);
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // SAFETY: the handle is ours and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Resume the threads of `pid`, which was created suspended.
    pub fn resume(pid: u32) {
        // SAFETY: a thread snapshot of the whole system; closed below.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return;
        }
        // SAFETY: a zeroed entry is valid once its size is set.
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        // SAFETY: `entry` carries its size, as the calls require.
        let mut more = unsafe { Thread32First(snap, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: a thread id from the snapshot; the handle is closed.
                unsafe {
                    let t = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !t.is_null() {
                        ResumeThread(t);
                        CloseHandle(t);
                    }
                }
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snap, &mut entry) } != 0;
        }
        // SAFETY: the snapshot handle is ours.
        unsafe { CloseHandle(snap) };
    }
}

/// Engine commands through an [`EngineCli`] (captured, not streamed): what
/// tests run jobs against, with a scripted fake.
pub struct CliSteps(pub Shared<dyn EngineCli + Send + Sync>);

impl StepExec for CliSteps {
    fn run(
        &self,
        run: &RunBlock,
        limit: Duration,
        cancel: &Cancel,
        out: &mut dyn FnMut(&str),
    ) -> Result<i32, String> {
        if cancel.is_set() {
            return Err(CANCELLED_STEP.to_string());
        }
        let mut inv = Invocation::from_argv(&run.argv)
            .cwd(&run.cwd)
            .timeout(limit);
        for (k, v) in &run.env {
            inv = inv.env(k, v);
        }
        let output = self.0.run(&inv).map_err(|e| e.to_string())?;
        for line in output.stdout.lines().chain(output.stderr.lines()) {
            out(line);
        }
        Ok(output.status.unwrap_or(-1))
    }
}

/// A run block's env without the variables no child may get (the
/// source's token and address; see [`stack_core::child_env`]).
fn child_env(env: &indexmap::IndexMap<String, String>) -> Vec<(&String, &String)> {
    env.iter()
        .filter(|(k, _)| !stack_core::child_env::SCRUBBED.contains(&k.as_str()))
        .collect()
}

/// A [`Command`] for argv. On Windows a bare program name is looked up on
/// `PATH` with the usual extensions, because `npm` or `npx` are `.cmd`
/// scripts that `CreateProcess` will not find by name; a script runs
/// through `cmd /C`, and then no argument may carry a character `cmd`
/// would interpret (the same rule a pane's batch spawn uses,
/// [`term_core::pty::batch_unsafe_char`]). A PowerShell file is refused: it
/// only runs through an interpreter the argv names. The command never
/// passes the source's token or address on.
pub fn command_for(argv: &[String]) -> Result<Command, String> {
    command_in(argv, None)
}

/// [`command_for`] for a command that runs in `cwd`: a relative program
/// path with a folder in it is taken from there.
pub fn command_in(argv: &[String], cwd: Option<&Path>) -> Result<Command, String> {
    let mut cmd = command_unscrubbed(argv, cwd)?;
    stack_core::child_env::scrub(&mut cmd);
    Ok(cmd)
}

fn command_unscrubbed(argv: &[String], cwd: Option<&Path>) -> Result<Command, String> {
    let program = argv.first().ok_or("the command is empty")?;
    if stack_core::script::needs_interpreter(argv) {
        return Err(format!(
            "`{program}` is a PowerShell script, which does not run on its own; name the interpreter first, as in [powershell, -NoProfile, -File, {program}]"
        ));
    }
    let has_folder = program.contains('/') || program.contains('\\');
    let program_path = match cwd {
        Some(dir) if has_folder && Path::new(program).is_relative() => dir.join(program),
        _ => PathBuf::from(program),
    };
    #[cfg(windows)]
    {
        let batch = program_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
        let found = find_on_path(program).or_else(|| batch.then(|| program_path.clone()));
        if let Some(found) = found {
            let ext = found
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if ext == "cmd" || ext == "bat" {
                if let Some((bad, c)) = argv[1..]
                    .iter()
                    .find_map(|a| term_core::pty::batch_unsafe_char(a).map(|c| (a, c)))
                {
                    return Err(format!(
                        "`{program}` is a batch script and argument `{}` has {c:?}, a character the command shell would interpret",
                        stack_core::credentials::mask_text(bad).escape_debug()
                    ));
                }
                let mut cmd = Command::new("cmd");
                cmd.arg("/C").arg(&found).args(&argv[1..]);
                return Ok(cmd);
            }
            let mut cmd = Command::new(found);
            cmd.args(&argv[1..]);
            return Ok(cmd);
        }
    }
    let mut cmd = Command::new(program_path);
    cmd.args(&argv[1..]);
    Ok(cmd)
}

#[cfg(windows)]
fn find_on_path(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.extension().is_some() || p.components().count() > 1 {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for ext in ["exe", "com", "cmd", "bat"] {
            let candidate = dir.join(format!("{program}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

// -------------------------------------------------------------- processes

/// The variable every process of a process component's tree carries, with
/// that component's own random id: how its stop finds every process it
/// started, children whose parent already exited included, from any
/// process and long after the job that started it is gone. It is the
/// terminal's detached marker, so the stop of the terminal run that
/// started the component never reaches into its tree.
pub const PROCESS_MARKER_ENV: &str = term_core::stop::DETACHED_MARKER_ENV;

/// Who a started process component is: its pid, and what makes that pid
/// this process and not a later one that was given the same number.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessId {
    pub pid: u32,
    /// Its start time as read right after it started (compared, never
    /// interpreted). A process holding the pid with another start time is
    /// someone else; an entry without one (recorded before identities were
    /// kept, or of a process that was gone before it could be read) names
    /// nothing that may be signalled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
    /// The value of [`PROCESS_MARKER_ENV`] its tree carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
}

impl ProcessId {
    /// A pid known by number only: never alive, never stopped.
    pub fn pid_only(pid: u32) -> ProcessId {
        ProcessId {
            pid,
            ..ProcessId::default()
        }
    }
}

/// Process components: the dev servers and `process`-driver commands a
/// job starts. They outlive the job that started them and the terminal it
/// ran in, so they run detached with their output in a log file, and the
/// stack keeps their identities in its process table.
pub trait ProcessHost {
    /// Start `run` detached, output appended to `log`.
    fn spawn(&self, run: &RunBlock, log: &Path) -> Result<ProcessId, String>;
    /// Whether the process `id` names still runs: its pid is still held by
    /// the process that was started (same start time).
    fn alive(&self, id: &ProcessId) -> bool;
    /// Ask the process and everything it started to end, then force what
    /// is left after `grace`. Only what is provably the component's is
    /// touched: its process while it keeps its identity, what carries its
    /// marker, and what descends from either.
    fn stop(&self, id: &ProcessId, grace: Duration) -> Result<(), String>;
    /// Whether any process holds `pid` (a job's runner, known by pid only;
    /// never used to decide what to signal).
    fn pid_alive(&self, pid: u32) -> bool;
}

/// The machine's processes.
#[derive(Debug, Clone, Default)]
pub struct OsProcesses {
    /// The `chappa-stack` program, which delivers a component's graceful
    /// stop on Windows (`console-break`, see [`console_break`]). Without it
    /// a Windows stop goes straight to the kill at the end of the grace.
    pub breaker: Option<PathBuf>,
}

impl ProcessHost for OsProcesses {
    fn spawn(&self, run: &RunBlock, log: &Path) -> Result<ProcessId, String> {
        if let Some(parent) = log.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|e| format!("cannot open {}: {e}", log.display()))?;
        let err = file.try_clone().map_err(|e| e.to_string())?;
        let marker = new_marker()?;
        let mut cmd = command_for(&run.argv)?;
        cmd.current_dir(&run.cwd)
            .envs(
                child_env(&run.env)
                    .into_iter()
                    .filter(|(k, _)| !is_a_run_marker(k)),
            )
            .stdin(Stdio::null())
            .stdout(file)
            .stderr(err);
        // It outlives the terminal that started it: it must not carry that
        // terminal's marker, or the terminal's stop and the app's quit
        // would find it and end it with the terminal.
        cmd.env_remove(term_core::stop::SPAWN_MARKER_ENV)
            .env(PROCESS_MARKER_ENV, &marker);
        detach(&mut cmd);
        let pid =
            spawn_detached(cmd).map_err(|e| format!("cannot start `{}`: {e}", run.argv[0]))?;
        Ok(ProcessId {
            pid,
            start: term_core::stop::identity_of(pid),
            marker: Some(marker),
        })
    }

    fn alive(&self, id: &ProcessId) -> bool {
        id.start
            .is_some_and(|start| term_core::stop::identity_of(id.pid) == Some(start))
    }

    fn stop(&self, id: &ProcessId, grace: Duration) -> Result<(), String> {
        let Some(start) = id.start else {
            // Nothing is provably this component's.
            return Ok(());
        };
        let mut ops = ComponentOps {
            root: term_core::stop::Found { pid: id.pid, start },
            marker: id.marker.clone(),
            breaker: self.breaker.clone(),
        };
        let plan = term_core::stop::Plan {
            steps: Vec::new(),
            kill_after: grace,
            poll: Duration::from_millis(100),
            settle: Duration::from_secs(5),
        };
        term_core::stop::run(&mut ops, &plan, &term_core::stop::StopControl::new());
        let left = ops.scan();
        if left.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "process {} did not end ({} of its processes are left)",
                id.pid,
                left.len()
            ))
        }
    }

    fn pid_alive(&self, pid: u32) -> bool {
        pid_alive(pid)
    }
}

/// Whether `name` is a variable a run marker lives in: a run block may not
/// set one (it would put the component in some terminal's or some other
/// component's stop).
fn is_a_run_marker(name: &str) -> bool {
    [term_core::stop::SPAWN_MARKER_ENV, PROCESS_MARKER_ENV]
        .iter()
        .any(|m| m.eq_ignore_ascii_case(name))
}

fn new_marker() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("cannot generate a process id: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// What a component's stop does to the machine.
struct ComponentOps {
    root: term_core::stop::Found,
    marker: Option<String>,
    #[cfg_attr(not(windows), allow(dead_code))]
    breaker: Option<PathBuf>,
}

impl term_core::stop::StopOps for ComponentOps {
    fn root_alive(&mut self) -> bool {
        term_core::stop::identity_of(self.root.pid) == Some(self.root.start)
    }

    /// The graceful step. Unix: a terminate signal to every process of the
    /// tree. Windows: a Ctrl+Break to the component's console process
    /// group (everything it started that shares its console), which a
    /// console program takes as a request to stop.
    fn interrupt(&mut self) {
        #[cfg(unix)]
        for p in self.scan() {
            if term_core::stop::identity_of(p.pid) == Some(p.start) {
                term_core::stop::send(p.pid, term_core::stop::Signal::Terminate);
            }
        }
        #[cfg(windows)]
        if self.root_alive() {
            if let Some(breaker) = &self.breaker {
                send_console_break(breaker, self.root.pid);
            }
        }
    }

    fn scan(&mut self) -> Vec<term_core::stop::Found> {
        term_core::stop::owned(
            &term_core::stop::process_table_marked_by(PROCESS_MARKER_ENV, self.marker.as_deref()),
            Some(self.root),
            std::process::id(),
        )
    }

    fn identity(&mut self, pid: u32) -> Option<u64> {
        term_core::stop::identity_of(pid)
    }

    fn exiting(&mut self, pid: u32) -> bool {
        term_core::stop::exiting(pid)
    }

    fn signal(&mut self, pid: u32, signal: term_core::stop::Signal) {
        term_core::stop::send(pid, signal)
    }
}

/// `chappa-stack console-break <pid>`, run detached and waited for (a few
/// seconds at most).
#[cfg(windows)]
fn send_console_break(breaker: &Path, pid: u32) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let mut cmd = Command::new(breaker);
    stack_core::child_env::scrub(&mut cmd)
        .args([CONSOLE_BREAK_VERB, &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // No console of its own: it attaches to the component's.
        .creation_flags(DETACHED_PROCESS);
    let Ok(mut child) = cmd.spawn() else { return };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The hidden verb of `chappa-stack` that sends a Ctrl+Break to a process
/// component's console (Windows).
pub const CONSOLE_BREAK_VERB: &str = "console-break";

/// Send a Ctrl+Break to the console process group `pid` leads (a process
/// component is started as the leader of its own group, with a console of
/// its own and no window). A process can send a console event only to a
/// console it is attached to, so this runs in a process of its own with no
/// console: it attaches to the component's, sends, and leaves. The exit
/// code: 0 sent, 1 not.
#[cfg(windows)]
pub fn console_break(pid: u32) -> u8 {
    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
        CTRL_BREAK_EVENT,
    };
    // SAFETY: plain console calls on this process's own console state.
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            return 1;
        }
        // Not this process's group, but keep it out of the way regardless.
        SetConsoleCtrlHandler(None, 1);
        let sent = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) != 0;
        FreeConsole();
        if sent {
            0
        } else {
            1
        }
    }
}

#[cfg(not(windows))]
pub fn console_break(_pid: u32) -> u8 {
    1
}

/// Start a process component or a job so that it survives this process and
/// the terminal that started it: out of the terminal's job object, in a
/// console process group of its own with a console of its own and no
/// window (so a Ctrl+Break can reach it, and nothing flashes).
#[cfg(windows)]
fn detach(cmd: &mut Command) {
    stack_core::child_env::no_window_with(cmd, DETACH_FLAGS | CREATE_BREAKAWAY_FROM_JOB);
}

#[cfg(windows)]
const DETACH_FLAGS: u32 = 0x0000_0200; // CREATE_NEW_PROCESS_GROUP
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Unix: nothing to set on the command; [`spawn_detached`] does the rest.
#[cfg(unix)]
fn detach(_cmd: &mut Command) {}

/// Spawn `cmd` (prepared by [`detach`]) and return its pid.
#[cfg(windows)]
fn spawn_detached(mut cmd: Command) -> io::Result<u32> {
    match cmd.spawn() {
        Ok(c) => Ok(c.id()),
        // A job object that forbids breaking away refuses the flag; the
        // process then stays in that job, which is the best on offer.
        Err(e) if e.raw_os_error() == Some(5) => {
            stack_core::child_env::no_window_with(&mut cmd, DETACH_FLAGS);
            cmd.spawn().map(|c| c.id())
        }
        Err(e) => Err(e),
    }
}

/// Spawn `cmd` as the grandchild of this process, through a child that
/// exits at once, in a session of its own: it is no descendant of this
/// process (a stop that walks this process's tree never reaches it), has
/// no controlling terminal (a terminal hangup never reaches it), and leads
/// its own process group. Its pid comes back over a pipe from the child in
/// between.
#[cfg(unix)]
fn spawn_detached(mut cmd: Command) -> io::Result<u32> {
    use std::io::Read as _;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let (mut reader, writer) = io::pipe()?;
    let report = writer.as_raw_fd();
    // SAFETY: between fork and exec only async-signal-safe calls are made
    // (fork, setsid, write, _exit) on values prepared before the fork.
    unsafe {
        cmd.pre_exec(move || match libc::fork() {
            -1 => Err(io::Error::last_os_error()),
            0 => {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }
            pid => {
                let bytes = (pid as u32).to_ne_bytes();
                libc::write(report, bytes.as_ptr().cast(), bytes.len());
                libc::_exit(0)
            }
        });
    }
    // Returns once the grandchild has started its program (or failed to:
    // its error is reported the same way a child's is).
    let mut child = cmd.spawn()?;
    drop(writer);
    let _ = child.wait();
    let mut pid = [0u8; 4];
    reader
        .read_exact(&mut pid)
        .map_err(|e| io::Error::other(format!("the started process did not report its id: {e}")))?;
    Ok(u32::from_ne_bytes(pid))
}

#[cfg(unix)]
fn quiet(program: &str, args: &[&str]) -> Option<std::process::Output> {
    stack_core::child_env::scrub(&mut Command::new(program))
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
}

/// Whether any process holds `pid` now (a zombie does not). Read from the
/// process table, no program started.
pub fn pid_alive(pid: u32) -> bool {
    term_core::stop::identity_of(pid).is_some()
}

// --------------------------------------------------------------- spawner

/// Starts `run-job <id>` for a caller that cannot host a pane.
pub trait JobSpawner {
    fn spawn(&self, world: &World, project_dir: &Path, job_id: &str) -> Result<(), String>;
}

/// The real one: this executable, detached, output to nowhere (the job
/// writes its own log file). Like a process component, the job outlives
/// whatever started it and carries no terminal's marker.
pub struct DetachedSpawner;

impl JobSpawner for DetachedSpawner {
    fn spawn(&self, world: &World, project_dir: &Path, job_id: &str) -> Result<(), String> {
        let mut cmd = Command::new(&world.exe);
        stack_core::child_env::scrub(&mut cmd);
        cmd.args(&world.job_argv(job_id)[1..])
            .current_dir(project_dir)
            .env_remove(term_core::stop::SPAWN_MARKER_ENV)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        detach(&mut cmd);
        spawn_detached(cmd)
            .map(|_| ())
            .map_err(|e| format!("cannot start the job runner: {e}"))
    }
}

/// Runs the job on a thread of this process with the same tools: what
/// tests use for the headless path.
pub struct ThreadSpawner;

impl JobSpawner for ThreadSpawner {
    fn spawn(&self, world: &World, project_dir: &Path, job_id: &str) -> Result<(), String> {
        let (world, dir, id) = (world.clone(), project_dir.to_path_buf(), job_id.to_string());
        thread::spawn(move || {
            let mut sink = io::sink();
            crate::runjob::run_job(&world, &dir, &id, &mut sink)
        });
        Ok(())
    }
}

/// Append-only text file opener used for logs.
pub fn open_log(path: &Path, truncate: bool) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut o = OpenOptions::new();
    o.create(true);
    if truncate {
        o.write(true).truncate(true);
    } else {
        o.append(true);
    }
    o.open(path)
}

/// Write one line, ignoring a closed pane.
pub fn line(out: &mut dyn Write, text: &str) {
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runner_program_is_chappa_stack_never_the_host_running_it() {
        let tmp = tempfile::tempdir().unwrap();
        let file = format!("chappa-stack{}", std::env::consts::EXE_SUFFIX);
        let bin = tmp.path().join("bin");
        let deps = bin.join("deps");
        std::fs::create_dir_all(&deps).unwrap();
        let host = |dir: &Path| dir.join(format!("host-1a2b{}", std::env::consts::EXE_SUFFIX));
        // Itself, when it is the runner (whether or not the file is there).
        let own = bin.join(&file);
        assert_eq!(runner_exe(Some(&own)), own);
        // Another program with nothing beside it: the bare name, never itself.
        assert_eq!(runner_exe(Some(&host(&bin))), PathBuf::from("chappa-stack"));
        // A runner in the same folder is the one.
        std::fs::write(&own, "").unwrap();
        assert_eq!(runner_exe(Some(&host(&bin))), own);
        // One a folder above is never searched for: it could be planted.
        assert_eq!(
            runner_exe(Some(&host(&deps))),
            PathBuf::from("chappa-stack")
        );
        // A folder named like the program is not the program.
        std::fs::create_dir_all(deps.join(&file)).unwrap();
        assert_eq!(
            runner_exe(Some(&host(&deps))),
            PathBuf::from("chappa-stack")
        );
        assert_eq!(runner_exe(None), PathBuf::from("chappa-stack"));
    }
    use stack_core::driver::EngineKind;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Counting(AtomicU32);

    impl GatewayResolver for Counting {
        fn gateway(&self, _: &EngineRef, _: Option<ContainerOs>) -> Result<Gateway, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Gateway::literal("172.20.0.1"))
        }
    }

    #[test]
    fn gateways_are_asked_once_per_engine_within_the_ttl() {
        let cached = CachedGateways::new(Counting(AtomicU32::new(0)));
        let docker = EngineRef {
            name: "docker".into(),
            kind: EngineKind::Docker,
            context: None,
        };
        let podman = EngineRef {
            name: "podman".into(),
            kind: EngineKind::Podman,
            context: None,
        };
        for _ in 0..3 {
            assert_eq!(cached.gateway(&docker, None).unwrap().address, "172.20.0.1");
        }
        cached.gateway(&podman, None).unwrap();
        assert_eq!(cached.inner.0.load(Ordering::SeqCst), 2);
    }

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    fn args_of(cmd: &Command) -> Vec<String> {
        cmd.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_powershell_file_only_runs_through_the_interpreter_the_argv_names() {
        let e = command_for(&argv(&["scripts/up.ps1", "-Slot", "0"])).unwrap_err();
        assert!(
            e.contains("[powershell, -NoProfile, -File, scripts/up.ps1]"),
            "{e}"
        );
        let cmd = command_in(
            &argv(&[
                "powershell",
                "-NoProfile",
                "-File",
                "scripts/up.ps1",
                "-Slot",
                "0",
            ]),
            Some(Path::new("/srv/example")),
        )
        .unwrap();
        // The interpreter is the program (found on PATH where it exists);
        // the script is one argument, passed as written.
        let program = cmd.get_program().to_string_lossy().to_ascii_lowercase();
        assert!(
            program == "powershell" || program.ends_with("powershell.exe"),
            "{program}"
        );
        assert_eq!(
            args_of(&cmd),
            ["-NoProfile", "-File", "scripts/up.ps1", "-Slot", "0"]
        );
    }

    #[test]
    fn a_relative_program_with_a_folder_is_taken_from_the_working_directory() {
        let cmd = command_in(&argv(&["tools/up", "x"]), Some(Path::new("/srv/example"))).unwrap();
        assert_eq!(
            PathBuf::from(cmd.get_program()),
            Path::new("/srv/example").join("tools/up")
        );
        let bare = command_in(&argv(&["node", "up.js"]), Some(Path::new("/srv/example"))).unwrap();
        assert_ne!(
            PathBuf::from(bare.get_program()),
            Path::new("/srv/example").join("node")
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_batch_file_named_by_path_runs_through_the_guarded_command_shell() {
        let cmd = command_in(
            &argv(&["scripts\\stop.cmd", "app-0", "two words"]),
            Some(Path::new("C:\\code\\x")),
        )
        .unwrap();
        assert_eq!(cmd.get_program().to_string_lossy(), "cmd");
        assert_eq!(
            args_of(&cmd),
            ["/C", "C:\\code\\x\\scripts\\stop.cmd", "app-0", "two words"]
        );
        let e = command_in(
            &argv(&["scripts\\stop.bat", "a&b"]),
            Some(Path::new("C:\\code\\x")),
        )
        .unwrap_err();
        assert!(
            e.contains("character the command shell would interpret"),
            "{e}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_batch_file_refuses_delayed_expansion_and_control_characters_like_a_pane() {
        for bad in ["!VAR!", "a\u{7}b", "tab\u{1b}x", "line\nbreak", "100%"] {
            let e = command_in(
                &argv(&["scripts\\stop.cmd", bad]),
                Some(Path::new("C:\\code\\x")),
            )
            .unwrap_err();
            assert!(
                e.contains("character the command shell would interpret"),
                "{bad:?}: {e}"
            );
        }
        command_in(
            &argv(&["scripts\\stop.cmd", "with\ttab", "Bash(git:*)"]),
            Some(Path::new("C:\\code\\x")),
        )
        .unwrap();
    }

    fn plant_source_variables() {
        for name in stack_core::child_env::SCRUBBED {
            std::env::set_var(name, "planted-for-the-test");
        }
    }

    fn run_block(dir: &Path) -> RunBlock {
        let mut env = indexmap::IndexMap::new();
        env.insert("KEPT_FOR_THE_CHILD".to_string(), "1".to_string());
        env.insert(
            stack_core::child_env::SOURCE_TOKEN_ENV.to_string(),
            "named-by-a-run-block".to_string(),
        );
        RunBlock {
            argv: stack_core::child_env::env_printer(),
            cwd: dir.to_path_buf(),
            env,
            title: None,
        }
    }

    fn sees_nothing_scrubbed(text: &str) {
        assert_eq!(
            stack_core::child_env::names_a_scrubbed_variable(text),
            None,
            "{text}"
        );
        assert!(text.contains("KEPT_FOR_THE_CHILD=1"), "{text}");
    }

    #[test]
    fn job_steps_and_status_scripts_never_see_the_source_variables() {
        plant_source_variables();
        let dir = tempfile::tempdir().unwrap();
        let run = run_block(dir.path());
        for tree in [false, true] {
            let mut lines = Vec::new();
            run_child(
                &run,
                Duration::from_secs(20),
                &Cancel::new(),
                &mut |l| lines.push(l.to_string()),
                tree,
            )
            .unwrap();
            sees_nothing_scrubbed(&lines.join("\n"));
        }
        let scripts = ScriptCli {
            running: Arc::new(RunningScripts::default()),
        };
        let mut inv = Invocation::from_argv(&run.argv).cwd(dir.path());
        for (k, v) in &run.env {
            inv = inv.env(k, v);
        }
        let out = scripts.run(&inv).unwrap();
        sees_nothing_scrubbed(&out.stdout);
    }

    /// A step whose child starts a grandchild through a process that exits
    /// at once (so the grandchild's parent is gone), the grandchild writing
    /// `beat` every 200 ms, the step then waiting a minute.
    fn orphaning_step(dir: &Path) -> RunBlock {
        #[cfg(windows)]
        let argv: Vec<String> = {
            std::fs::write(
                dir.join("inner.ps1"),
                "while ($true) { Get-Date -Format o | Out-File -FilePath beat; Start-Sleep -Milliseconds 200 }\n",
            )
            .unwrap();
            std::fs::write(
                dir.join("outer.ps1"),
                "cmd /c start /b powershell -NoProfile -ExecutionPolicy Bypass -File inner.ps1\nStart-Sleep -Seconds 60\n",
            )
            .unwrap();
            [
                "powershell",
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                "outer.ps1",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect()
        };
        #[cfg(not(windows))]
        let argv: Vec<String> = [
            "sh",
            "-c",
            "(sh -c 'while :; do date > beat; sleep 0.2; done' &) ; sleep 60",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        RunBlock {
            argv,
            cwd: dir.to_path_buf(),
            env: Default::default(),
            title: None,
        }
    }

    /// Whether `beat` stops changing (the grandchild is gone).
    fn heartbeat_stops(dir: &Path) -> bool {
        let beat = dir.join("beat");
        thread::sleep(Duration::from_millis(800));
        let a = std::fs::read_to_string(&beat).unwrap_or_default();
        thread::sleep(Duration::from_millis(1200));
        let b = std::fs::read_to_string(&beat).unwrap_or_default();
        a == b
    }

    fn wait_for_heartbeat(dir: &Path) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !dir.join("beat").exists() {
            assert!(Instant::now() < deadline, "the grandchild never started");
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn a_cancel_stops_the_step_and_a_grandchild_whose_parent_already_exited() {
        let dir = tempfile::tempdir().unwrap();
        let run = orphaning_step(dir.path());
        let cancel = Cancel::new();
        let (c, d) = (cancel.clone(), dir.path().to_path_buf());
        let setter = thread::spawn(move || {
            wait_for_heartbeat(&d);
            c.set();
        });
        let t0 = Instant::now();
        let got = run_child(&run, Duration::from_secs(120), &cancel, &mut |_| {}, true);
        setter.join().unwrap();
        assert_eq!(got, Err(CANCELLED_STEP.to_string()));
        assert!(t0.elapsed() < Duration::from_secs(40), "{:?}", t0.elapsed());
        assert!(heartbeat_stops(dir.path()), "the grandchild still runs");
    }

    #[test]
    fn a_timeout_stops_the_whole_tree_and_says_engine_work_may_continue() {
        let dir = tempfile::tempdir().unwrap();
        let run = orphaning_step(dir.path());
        let got = run_child(
            &run,
            Duration::from_secs(8),
            &Cancel::new(),
            &mut |_| {},
            true,
        );
        let why = got.unwrap_err();
        assert!(
            dir.path().join("beat").exists(),
            "the grandchild never started"
        );
        assert!(why.starts_with("timed out after"), "{why}");
        assert!(why.contains(ENGINE_WORK_MAY_CONTINUE), "{why}");
        assert!(heartbeat_stops(dir.path()), "the grandchild still runs");
    }

    #[test]
    fn process_components_never_see_the_source_variables() {
        plant_source_variables();
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("logs/env.log");
        let pid = OsProcesses::default()
            .spawn(&run_block(dir.path()), &log)
            .unwrap()
            .pid;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut text = String::new();
        while Instant::now() < deadline {
            text = std::fs::read_to_string(&log).unwrap_or_default();
            if text.contains("KEPT_FOR_THE_CHILD") && !pid_alive(pid) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        sees_nothing_scrubbed(&text);
    }
}
