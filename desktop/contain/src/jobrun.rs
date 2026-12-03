//! Running one job's plan ([`crate::job`]): resolve the image, make the
//! volumes, load the snapshot, run the steps each under its time limit,
//! bring the reports and artifacts back, and always clean up.
//!
//! A step that runs past its limit, or a cancel, removes the step's
//! container (`rm -f`, which stops it first) and ends the engine client; the
//! steps after it do not run. A failed step ends the job too, but its
//! reports and artifacts still come back: a failed test run is what a
//! report is for.
//!
//! What comes back is read from the output volume as a tar stream and
//! written by this program, never by the engine: only plain files whose
//! names stay inside the output folder, only those a declared pattern
//! picks, and only up to each cap. Links, hard links and devices a job
//! left behind are named in the notes, never made.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::job::{Engine, JobPlan, Load};
use crate::tarball;

/// Runs engine command lines: quick ones for their output, long ones as
/// children with the given standard streams.
pub trait Runner: Send + Sync {
    fn run(&self, args: &[String]) -> Result<String, String>;
    fn spawn(
        &self,
        args: &[String],
        stdin: Stdio,
        stdout: Stdio,
        stderr: Stdio,
    ) -> io::Result<Child>;
}

impl Runner for crate::engine::Cli {
    fn run(&self, args: &[String]) -> Result<String, String> {
        crate::engine::Engine::run(self, args)
    }

    fn spawn(
        &self,
        args: &[String],
        stdin: Stdio,
        stdout: Stdio,
        stderr: Stdio,
    ) -> io::Result<Child> {
        crate::engine::command(&self.program)
            .args(args)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
    }
}

/// The image a job ran: what was asked for and what the engine had.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImageFacts {
    /// The engine's image id (every step runs exactly this).
    pub id: String,
    /// The registry digest(s) the engine knows for it.
    pub digests: Vec<String>,
}

/// The digest a pinned image name carries (`…@sha256:<hex>`).
fn pinned_digest(image: &str) -> Option<&str> {
    image.rsplit_once('@').map(|(_, d)| d)
}

fn inspect(r: &dyn Runner, engine: Engine, image: &str) -> Result<ImageFacts, String> {
    let format = match engine {
        Engine::Podman => "{{.Id}}|{{.Digest}}|{{join .RepoDigests \",\"}}",
        Engine::Docker => "{{.Id}}||{{join .RepoDigests \",\"}}",
    };
    let out = r.run(&[
        "image".into(),
        "inspect".into(),
        "--format".into(),
        format.into(),
        image.into(),
    ])?;
    let line = out.lines().next().unwrap_or("");
    let mut parts = line.splitn(3, '|');
    let id = parts.next().unwrap_or("").trim().to_owned();
    if id.is_empty() {
        return Err(format!("the engine knows no image {image}"));
    }
    let mut digests: Vec<String> = Vec::new();
    for p in parts {
        for d in p.split(',') {
            let d = d.trim();
            // A repo digest is `name@sha256:…`; keep the digest itself.
            let d = d.rsplit_once('@').map(|(_, x)| x).unwrap_or(d);
            if d.starts_with("sha256:") && !digests.iter().any(|x| x == d) {
                digests.push(d.to_owned());
            }
        }
    }
    Ok(ImageFacts { id, digests })
}

/// The image's facts, pulling it first when the engine does not have it.
/// A pinned image must come with the digest it names.
pub fn resolve_image(
    r: &dyn Runner,
    engine: Engine,
    image: &str,
    log: &mut dyn Write,
) -> Result<ImageFacts, String> {
    let facts = match inspect(r, engine, image) {
        Ok(f) => f,
        Err(_) => {
            let _ = writeln!(log, "== pulling {image}");
            r.run(&["pull".into(), image.into()])
                .map_err(|e| format!("the image {image} could not be pulled: {e}"))?;
            inspect(r, engine, image)?
        }
    };
    if let Some(want) = pinned_digest(image) {
        if !facts.digests.iter().any(|d| d == want) {
            return Err(format!(
                "the image the engine has for {image} does not carry the digest it is pinned to"
            ));
        }
    }
    Ok(facts)
}

/// How one step went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOutcome {
    pub argv: Vec<String>,
    /// The step's exit code; `None` when it was stopped or never exited.
    pub exit: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub millis: u64,
}

/// One file brought back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copied {
    /// Relative to the output folder, `/`-separated.
    pub path: String,
    pub bytes: u64,
}

/// What came back from the output volume.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Collected {
    pub reports: Vec<Copied>,
    pub artifacts: Vec<Copied>,
    pub notes: Vec<String>,
}

/// Which pile a file of the output goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pile {
    Reports,
    Artifacts,
}

/// Where and how much comes back.
pub struct Collect<'a> {
    /// Picks a file's pile by its relative path (`None`: left behind).
    pub classify: &'a dyn Fn(&str) -> Option<Pile>,
    pub reports_max: u64,
    pub artifacts_max: u64,
    /// A fresh folder of the app's; `reports/` and `artifacts/` go in it.
    pub dest: PathBuf,
}

/// How the whole job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    Failed,
    TimedOut,
    Cancelled,
    /// The job could not be set up (volumes, the snapshot, the image).
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Done => "done",
            Status::Failed => "failed",
            Status::TimedOut => "timed-out",
            Status::Cancelled => "cancelled",
            Status::Error => "error",
        }
    }
}

/// How the job went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub status: Status,
    pub steps: Vec<StepOutcome>,
    pub collected: Collected,
    pub error: Option<String>,
}

/// How long loading the snapshot or saving the output may take.
pub const TRANSFER_LIMIT: Duration = Duration::from_secs(15 * 60);
const POLL: Duration = Duration::from_millis(100);

enum Ended {
    Exited(ExitStatus),
    TimedOut,
    Cancelled,
}

fn wait(child: &mut Child, limit: Duration, cancel: &AtomicBool) -> io::Result<Ended> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(st) = child.try_wait()? {
            return Ok(Ended::Exited(st));
        }
        if cancel.load(Ordering::SeqCst) {
            return Ok(Ended::Cancelled);
        }
        if Instant::now() >= deadline {
            return Ok(Ended::TimedOut);
        }
        std::thread::sleep(POLL);
    }
}

fn stop(r: &dyn Runner, plan: &JobPlan, name: &str, child: &mut Child) {
    let mut kill = plan.kill.clone();
    kill.push(name.to_owned());
    let _ = r.run(&kill);
    let _ = child.kill();
    let _ = child.wait();
}

fn log_stdio(log_path: &Path) -> io::Result<(Stdio, Stdio)> {
    let f = OpenOptions::new()
        .append(true)
        .create(true)
        .open(log_path)?;
    let g = f.try_clone()?;
    Ok((Stdio::from(f), Stdio::from(g)))
}

/// What the app does at points of a run.
#[derive(Default)]
pub struct Hooks<'a> {
    /// Once the gateway container started: whether it reached the app's
    /// side (waited for over the TCP link). `false` ends the job.
    pub gateway_ready: Option<&'a dyn Fn() -> bool>,
}

/// Run `plan`: `snapshot` is the tar the source volume is loaded from,
/// `log_path` gets the job's own lines and every container's output.
pub fn run(
    r: &dyn Runner,
    plan: &JobPlan,
    snapshot: &Path,
    log_path: &Path,
    cancel: &AtomicBool,
    collect: &Collect<'_>,
) -> Outcome {
    run_with(
        r,
        plan,
        snapshot,
        log_path,
        cancel,
        collect,
        &Hooks::default(),
    )
}

/// [`run`], with the app's hooks.
pub fn run_with(
    r: &dyn Runner,
    plan: &JobPlan,
    snapshot: &Path,
    log_path: &Path,
    cancel: &AtomicBool,
    collect: &Collect<'_>,
    hooks: &Hooks<'_>,
) -> Outcome {
    let mut log = match OpenOptions::new().append(true).create(true).open(log_path) {
        Ok(f) => f,
        Err(e) => {
            return Outcome {
                status: Status::Error,
                steps: Vec::new(),
                collected: Collected::default(),
                error: Some(format!("the job's log could not be opened: {e}")),
            }
        }
    };
    let outcome = run_inner(
        r, plan, snapshot, log_path, &mut log, cancel, collect, hooks,
    );
    let _ = writeln!(log, "== cleaning up");
    for step in &plan.cleanup {
        let _ = r.run(step);
    }
    let _ = writeln!(
        log,
        "== {}{}",
        outcome.status.as_str(),
        outcome
            .error
            .as_deref()
            .map(|e| format!(": {e}"))
            .unwrap_or_default()
    );
    outcome
}

#[allow(clippy::too_many_arguments)]
fn run_inner(
    r: &dyn Runner,
    plan: &JobPlan,
    snapshot: &Path,
    log_path: &Path,
    log: &mut File,
    cancel: &AtomicBool,
    collect: &Collect<'_>,
    hooks: &Hooks<'_>,
) -> Outcome {
    let error = |steps: Vec<StepOutcome>, e: String| Outcome {
        status: Status::Error,
        steps,
        collected: Collected::default(),
        error: Some(e),
    };
    for c in &plan.create {
        let is_cache = c
            .iter()
            .any(|w| w.starts_with(&format!("{}-cache=", crate::job::LABEL)));
        if let Err(e) = r.run(c) {
            // A cache that exists already is the point of a cache.
            if !is_cache {
                return error(Vec::new(), e);
            }
        }
    }
    if let (Some(gw), Some(ready)) = (&plan.gateway, hooks.gateway_ready) {
        let _ = writeln!(log, "== waiting for the gateway to reach the app");
        if !ready() {
            return error(
                Vec::new(),
                format!(
                    "the job's gateway did not reach the app; a firewall may block the container engine's VM from reaching it (`{} logs {gw}` says more)",
                    plan.program
                ),
            );
        }
    }
    let _ = writeln!(log, "== loading the snapshot");
    let Load::Stdin(load) = &plan.load;
    let loaded = (|| -> Result<(), String> {
        let input =
            File::open(snapshot).map_err(|e| format!("the snapshot cannot be read: {e}"))?;
        let (out, err) = log_stdio(log_path).map_err(|e| e.to_string())?;
        let mut child = r
            .spawn(load, Stdio::from(input), out, err)
            .map_err(|e| format!("{} could not start: {e}", plan.program))?;
        match wait(&mut child, TRANSFER_LIMIT, cancel).map_err(|e| e.to_string())? {
            Ended::Exited(st) if st.success() => Ok(()),
            Ended::Exited(st) => Err(format!("loading the snapshot failed ({st})")),
            Ended::TimedOut => {
                let _ = child.kill();
                let _ = child.wait();
                Err("loading the snapshot took too long".into())
            }
            Ended::Cancelled => {
                let _ = child.kill();
                let _ = child.wait();
                Err("cancelled".into())
            }
        }
    })();
    if let Err(e) = loaded {
        if cancel.load(Ordering::SeqCst) {
            return Outcome {
                status: Status::Cancelled,
                steps: Vec::new(),
                collected: Collected::default(),
                error: None,
            };
        }
        return error(Vec::new(), e);
    }
    let mut steps = Vec::new();
    let mut status = Status::Done;
    let total = plan.steps.len();
    for (i, s) in plan.steps.iter().enumerate() {
        let argv = s.argv.clone();
        let _ = writeln!(
            log,
            "== step {}/{total}: {argv:?} (limit {}s)",
            i + 1,
            s.timeout_secs
        );
        let started = Instant::now();
        let (out, err) = match log_stdio(log_path) {
            Ok(p) => p,
            Err(e) => return error(steps, e.to_string()),
        };
        let mut child = match r.spawn(&s.args, Stdio::null(), out, err) {
            Ok(c) => c,
            Err(e) => return error(steps, format!("{} could not start: {e}", plan.program)),
        };
        let ended = wait(&mut child, Duration::from_secs(s.timeout_secs), cancel);
        let mut outcome = StepOutcome {
            argv,
            exit: None,
            timed_out: false,
            cancelled: false,
            millis: 0,
        };
        match ended {
            Ok(Ended::Exited(st)) => outcome.exit = st.code(),
            Ok(Ended::TimedOut) => {
                stop(r, plan, &s.name, &mut child);
                outcome.timed_out = true;
                let _ = writeln!(log, "== step {} ran past its limit and was stopped", i + 1);
            }
            Ok(Ended::Cancelled) => {
                stop(r, plan, &s.name, &mut child);
                outcome.cancelled = true;
                let _ = writeln!(log, "== cancelled");
            }
            Err(e) => {
                stop(r, plan, &s.name, &mut child);
                return error(steps, e.to_string());
            }
        }
        outcome.millis = started.elapsed().as_millis() as u64;
        let (ok, cancelled, timed_out) = (
            outcome.exit == Some(0),
            outcome.cancelled,
            outcome.timed_out,
        );
        if !ok {
            let _ = writeln!(log, "== step {} ended with {:?}", i + 1, outcome.exit);
        }
        steps.push(outcome);
        if cancelled {
            status = Status::Cancelled;
            break;
        }
        if timed_out {
            status = Status::TimedOut;
            break;
        }
        if !ok {
            status = Status::Failed;
            break;
        }
    }
    let collected = if status == Status::Cancelled {
        Collected::default()
    } else {
        let _ = writeln!(log, "== bringing back reports and artifacts");
        match save(r, plan, log_path, collect) {
            Ok(c) => c,
            Err(e) => Collected {
                notes: vec![format!("the output could not be read back: {e}")],
                ..Default::default()
            },
        }
    };
    Outcome {
        status,
        steps,
        collected,
        error: None,
    }
}

fn save(
    r: &dyn Runner,
    plan: &JobPlan,
    log_path: &Path,
    collect: &Collect<'_>,
) -> Result<Collected, String> {
    for c in &plan.save.before {
        r.run(c)?;
    }
    let result = (|| -> Result<Collected, String> {
        let (_, err) = log_stdio(log_path).map_err(|e| e.to_string())?;
        let mut child = r
            .spawn(&plan.save.stream, Stdio::null(), Stdio::piped(), err)
            .map_err(|e| format!("{} could not start: {e}", plan.program))?;
        let mut stdout = child.stdout.take().ok_or("no output stream")?;
        let read = bring_back(&mut stdout, plan.save.strip.as_deref(), collect);
        // Read to the end whatever the reader left, so the engine is not
        // stuck writing to a closed pipe.
        let _ = io::copy(&mut stdout, &mut io::sink());
        drop(stdout);
        let _ = child.wait();
        read
    })();
    for c in &plan.save.after {
        let _ = r.run(c);
    }
    result
}

/// Write the picked plain files of the tar stream in `input` under
/// `collect.dest`, within the caps.
pub fn bring_back(
    input: &mut dyn Read,
    strip: Option<&str>,
    collect: &Collect<'_>,
) -> Result<Collected, String> {
    let mut got = Collected::default();
    let (mut reports_bytes, mut artifacts_bytes) = (0u64, 0u64);
    fs::create_dir_all(&collect.dest).map_err(|e| e.to_string())?;
    tarball::read(input, &mut |m, content| {
        let Some(mut parts) = tarball::member_path(&m.name) else {
            if !m.name.trim_matches(['.', '/']).is_empty() {
                got.notes.push(format!(
                    "{}: a name outside the output folder, left out",
                    m.name
                ));
            }
            return Ok(());
        };
        if let Some(s) = strip {
            if parts.first().map(String::as_str) == Some(s) {
                parts.remove(0);
            }
        }
        if parts.is_empty() {
            return Ok(());
        }
        let rel = parts.join("/");
        let Some(pile) = (collect.classify)(&rel) else {
            return Ok(());
        };
        match m.kind {
            tarball::Kind::File => {}
            tarball::Kind::Dir => return Ok(()),
            _ => {
                got.notes
                    .push(format!("{rel}: a link or a special file, not copied"));
                return Ok(());
            }
        }
        let (used, max, sub) = match pile {
            Pile::Reports => (&mut reports_bytes, collect.reports_max, "reports"),
            Pile::Artifacts => (&mut artifacts_bytes, collect.artifacts_max, "artifacts"),
        };
        if used.saturating_add(m.size) > max {
            got.notes
                .push(format!("{rel}: over the {sub} cap, not copied"));
            return Ok(());
        }
        let mut target = collect.dest.join(sub);
        for p in &parts {
            target.push(p);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        // A fresh folder the app made, and nothing here makes links: a
        // second member of the same name is refused, not written through.
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let n = io::copy(&mut content.take(m.size), &mut f)?;
        *used += n;
        let copied = Copied {
            path: rel,
            bytes: n,
        };
        match pile {
            Pile::Reports => got.reports.push(copied),
            Pile::Artifacts => got.artifacts.push(copied),
        }
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    Ok(got)
}

/// The job id in a job object's name (`chappa-job-<id>` or
/// `chappa-job-<id>-…`).
pub fn job_id_of(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("chappa-job-")?;
    let id = rest.split('-').next()?;
    (!id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
    .then_some(id)
}

/// Remove what jobs of an earlier run of the app left behind (it ended
/// before its cleanup ran): containers, volumes and networks that carry a
/// job's label and a job's name, except those of the jobs `keep` names. A
/// cache (labelled apart) stays, and nothing without the label is touched,
/// whatever its name. The names removed.
pub fn sweep(r: &dyn Runner, engine: Engine, keep: &dyn Fn(&str) -> bool) -> Vec<String> {
    let filter = format!("label={}", crate::job::LABEL);
    let list = |args: &[&str]| -> Vec<String> {
        let mut a: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        a.push("--filter".into());
        a.push(filter.clone());
        r.run(&a)
            .map(|out| {
                out.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let stale = |name: &String| job_id_of(name).is_some_and(|id| !keep(id));
    let mut removed = Vec::new();
    let kill: &[&str] = match engine {
        Engine::Podman => &["rm", "-f", "--time", "0"],
        Engine::Docker => &["rm", "-f"],
    };
    let kinds: [(&[&str], &[&str]); 3] = [
        (&["ps", "-a", "--format", "{{.Names}}"], kill),
        (&["volume", "ls", "-q"], &["volume", "rm", "-f"]),
        (
            &["network", "ls", "--format", "{{.Name}}"],
            &["network", "rm", "-f"],
        ),
    ];
    for (ls, rm) in kinds {
        for name in list(ls).into_iter().filter(stale) {
            let mut a: Vec<String> = rm.iter().map(|s| (*s).to_owned()).collect();
            a.push(name.clone());
            if r.run(&a).is_ok() {
                removed.push(name);
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_objects_name_carries_its_id() {
        assert_eq!(job_id_of("chappa-job-j1a2-src"), Some("j1a2"));
        assert_eq!(job_id_of("chappa-job-j1a2"), Some("j1a2"));
        assert_eq!(job_id_of("chappa-job-j1a2-gw"), Some("j1a2"));
        assert_eq!(job_id_of("chappa-cache-p1-x"), None);
        assert_eq!(job_id_of("chappa-job-"), None);
        assert_eq!(job_id_of("chappa-job-J1"), None);
        assert_eq!(job_id_of("other"), None);
    }

    fn collect(dest: &Path) -> Collect<'_> {
        Collect {
            classify: &|p: &str| {
                if p.ends_with(".trx") {
                    Some(Pile::Reports)
                } else if p.starts_with("bin/") {
                    Some(Pile::Artifacts)
                } else {
                    None
                }
            },
            reports_max: 100,
            artifacts_max: 10,
            dest: dest.to_path_buf(),
        }
    }

    /// What comes back is only the picked plain files, inside the app's
    /// folder, within the caps; links and names that leave the folder are
    /// noted and never written.
    #[test]
    fn results_come_back_as_plain_files_inside_the_apps_folder_within_the_caps() {
        let mut w = tarball::Writer::new(Vec::new());
        w.file("./test/r.trx", false, b"<TestRun/>").unwrap();
        w.file("./bin/app", true, b"12345").unwrap();
        w.file("./bin/big", false, b"123456789").unwrap();
        w.link("./bin/evil", "/etc/passwd").unwrap();
        w.file("../escape.trx", false, b"x").unwrap();
        w.file("./other.txt", false, b"left").unwrap();
        let bytes = w.finish().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let got = bring_back(&mut bytes.as_slice(), None, &collect(dir.path())).unwrap();
        assert_eq!(
            got.reports,
            vec![Copied {
                path: "test/r.trx".into(),
                bytes: 10
            }]
        );
        assert_eq!(
            got.artifacts,
            vec![Copied {
                path: "bin/app".into(),
                bytes: 5
            }]
        );
        assert!(
            got.notes.iter().any(|n| n.starts_with("bin/big: over")),
            "{:?}",
            got.notes
        );
        assert!(got.notes.iter().any(|n| n.starts_with("bin/evil: a link")));
        assert!(got.notes.iter().any(|n| n.contains("escape")));
        assert_eq!(
            fs::read(dir.path().join("reports/test/r.trx")).unwrap(),
            b"<TestRun/>"
        );
        assert!(!dir.path().join("artifacts/bin/evil").exists());
        assert!(!dir.path().join("artifacts/bin/big").exists());
        assert!(!dir.path().parent().unwrap().join("escape.trx").exists());
    }

    #[test]
    fn a_docker_copy_drops_its_leading_folder() {
        let mut w = tarball::Writer::new(Vec::new());
        w.file("out/bin/app", false, b"1").unwrap();
        let bytes = w.finish().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let got = bring_back(&mut bytes.as_slice(), Some("out"), &collect(dir.path())).unwrap();
        assert_eq!(got.artifacts[0].path, "bin/app");
    }
}
