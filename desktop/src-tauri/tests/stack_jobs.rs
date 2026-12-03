//! Stack jobs end to end with a fake engine: the snapshot taken from the
//! worktree, the trusted definition, one queue per instance run in order,
//! cancel, the record's contents, and what an agent may read back.
//! The engine's long commands are real child processes (a shell), so this
//! runs where `sh` does.

#![cfg(unix)]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::caller::{AgentGrant, Caller};
use app_lib::control_http::{dispatch_caller, ControlState};
use app_lib::stack_jobs::{Requester, StackJobs, Submit};
use contain::jobrun::Runner;

const FAKE_ID: &str = "sha256:fakeimageid";
const FAKE_DIGEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

/// An engine that answers quick questions itself and runs each step's own
/// argv as a host process; the output volume comes back as `output`.
struct FakeEngine {
    output: Vec<u8>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl Runner for FakeEngine {
    fn run(&self, args: &[String]) -> Result<String, String> {
        self.calls.lock().unwrap().push(args.to_vec());
        match (
            args.first().map(String::as_str),
            args.get(1).map(String::as_str),
        ) {
            (Some("image"), Some("inspect")) => {
                Ok(format!("{FAKE_ID}|{FAKE_DIGEST}|repo@{FAKE_DIGEST}"))
            }
            _ => Ok(String::new()),
        }
    }

    fn spawn(
        &self,
        args: &[String],
        stdin: Stdio,
        stdout: Stdio,
        stderr: Stdio,
    ) -> std::io::Result<Child> {
        self.calls.lock().unwrap().push(args.to_vec());
        let mut cmd = match (
            args.first().map(String::as_str),
            args.get(1).map(String::as_str),
        ) {
            (Some("volume"), Some("import")) => {
                let mut c = Command::new("sh");
                c.args(["-c", "cat > /dev/null"]);
                c
            }
            (Some("volume"), Some("export")) => {
                let f = tempfile::NamedTempFile::new()?;
                std::fs::write(f.path(), &self.output)?;
                let (_, path) = f.keep().map_err(|e| e.error)?;
                let mut c = Command::new("cat");
                c.arg(path);
                c
            }
            (Some("run"), _) => {
                let at = args
                    .iter()
                    .position(|a| a == FAKE_ID)
                    .expect("the step runs the resolved image");
                let mut c = Command::new(&args[at + 1]);
                c.args(&args[at + 2..]);
                c
            }
            _ => Command::new("true"),
        };
        cmd.stdin(stdin).stdout(stdout).stderr(stderr).spawn()
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-global"))
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

fn project(steps: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q"]);
    std::fs::write(p.join(".gitignore"), ".work/\n").unwrap();
    std::fs::write(
        p.join("chappa.yml"),
        format!(
            "processes:\n  api:\n    command: [node, api.js]\nstacks:\n  app:\n    slots: {{ count: 2 }}\n    components:\n      api:\n        driver: process\n        command: api\n        jobs:\n          build:\n            image: registry.example/sdk:1\n            steps: {steps}\n            memoryMb: 512\n            cpus: 1\n            timeout: 30s\n            reports: [\"test/**/*.xml\"]\n            artifacts: [\"bin/**\"]\n"
        ),
    )
    .unwrap();
    std::fs::write(p.join("main.c"), "int main(){}\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-q", "-m", "one"]);
    dir
}

fn output_tar() -> Vec<u8> {
    let mut w = contain::tarball::Writer::new(Vec::new());
    w.file("./test/junit.xml", false, b"<testsuite tests=\"1\"/>")
        .unwrap();
    w.file("./bin/app", true, b"binary").unwrap();
    w.link("./bin/key", "/home/p/.ssh/id_ed25519").unwrap();
    w.finish().unwrap()
}

fn jobs(root: &Path) -> (StackJobs, Arc<FakeEngine>) {
    let engine = Arc::new(FakeEngine {
        output: output_tar(),
        calls: Mutex::new(Vec::new()),
    });
    let e = engine.clone();
    let jobs = StackJobs::new(
        Some(root.to_path_buf()),
        Arc::new(move |_| -> Arc<dyn Runner> { e.clone() }),
    );
    (jobs, engine)
}

fn trusted_hash(dir: &Path) -> String {
    stack_core::trust::definition_trust(dir)
        .unwrap()
        .unwrap()
        .hash
}

fn submit<'a>(dir: &'a Path, hash: &'a str, slot: u32, requester: Requester) -> Submit<'a> {
    Submit {
        project_id: 1,
        definition_dir: dir,
        definition_hash: hash,
        stack: None,
        slot,
        component: "api",
        job: "build",
        worktree: dir,
        requester,
        reason: Some("checking the build".into()),
        allowed_mounts: Vec::new(),
        keep: Vec::new(),
        machine: false,
    }
}

fn wait_done(jobs: &StackJobs, id: &str) -> app_lib::stack_jobs::JobRecord {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let (r, _) = jobs.get(id).unwrap();
        if r.finished() {
            return r;
        }
        assert!(Instant::now() < until, "job {id} never ended: {r:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn agent(pid: u32) -> AgentGrant {
    AgentGrant {
        process_id: pid,
        project_id: Some(1),
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary: Default::default(),
    }
}

/// The record holds what the job ran from and under: the snapshot's
/// commit and patch hash (the worktree's change and its untracked file
/// included), the image and digest the engine had, the caps, the network,
/// each step's exit, and the reports and artifacts that came back (a link
/// the job left is noted, never made).
#[test]
fn a_job_record_holds_its_snapshot_image_caps_steps_and_results() {
    let p = project(r#"[[sh, -c, "echo building"]]"#);
    let dir = p.path();
    std::fs::write(dir.join("main.c"), "int main(){return 1;}\n").unwrap();
    std::fs::write(dir.join("new.c"), "untracked\n").unwrap();
    let store = tempfile::tempdir().unwrap();
    let (jobs, engine) = jobs(store.path());
    let hash = trusted_hash(dir);
    let q = jobs
        .submit(submit(
            dir,
            &hash,
            0,
            Requester::Agent {
                process_id: 7,
                label: Some("worker".into()),
            },
        ))
        .unwrap();
    let r = wait_done(&jobs, &q.id);
    assert_eq!(r.status, "done", "{r:?}");
    assert_eq!(r.instance, "app-0");
    assert_eq!(
        (r.snapshot.added, r.snapshot.changed),
        (1, 1),
        "{:?}",
        r.snapshot
    );
    assert!(r.snapshot.head.as_deref().is_some_and(|h| h.len() == 40));
    assert_eq!(r.snapshot.patch_hash.len(), 64);
    assert_eq!(r.image.name, "registry.example/sdk:1");
    assert_eq!(r.image.id.as_deref(), Some(FAKE_ID));
    assert_eq!(r.image.digests, vec![FAKE_DIGEST.to_owned()]);
    assert!(!r.image.pinned);
    assert_eq!(
        (
            r.caps.memory_mb,
            r.caps.cpus,
            r.caps.step_timeouts_secs.clone()
        ),
        (512, 1.0, vec![30])
    );
    assert_eq!(r.network, "none");
    assert_eq!(r.definition_hash, hash);
    assert_eq!(r.steps.len(), 1);
    assert_eq!(r.steps[0].exit, Some(0));
    assert_eq!(r.steps[0].argv, ["sh", "-c", "echo building"]);
    assert_eq!(r.reports[0].path, "test/junit.xml");
    assert_eq!(
        r.artifacts
            .iter()
            .map(|a| a.path.as_str())
            .collect::<Vec<_>>(),
        ["bin/app"]
    );
    assert!(
        r.notes.iter().any(|n| n.starts_with("bin/key")),
        "{:?}",
        r.notes
    );
    assert_eq!(r.reason.as_deref(), Some("checking the build"));
    assert_eq!(jobs.file(&q.id, "bin/app").unwrap(), b"binary");
    assert!(jobs.file(&q.id, "bin/key").is_err());
    let (log, _, done) = jobs.log(&q.id, 0).unwrap();
    assert!(log.contains("building"), "{log}");
    assert!(done);
    // Each step ran in a container with the caps and no network.
    let calls = engine.calls.lock().unwrap();
    let step = calls
        .iter()
        .find(|c| c.first().map(String::as_str) == Some("run"))
        .unwrap();
    assert!(
        step.contains(&"--network=none".to_owned()) && step.contains(&"--memory=512m".to_owned())
    );
    // The snapshot file is gone once the job ended.
    assert!(!store.path().join(&q.id).join("snapshot.tar").exists());
}

/// Jobs of one instance wait in one queue and run one at a time, in the
/// order they were asked for; a caller sees its position; a waiting job
/// can be cancelled and never runs.
#[test]
fn jobs_of_one_instance_run_one_at_a_time_in_order() {
    let order = tempfile::tempdir().unwrap();
    let file = order.path().join("order");
    let steps = format!(
        r#"[[sh, -c, "echo start >> {0}; sleep 0.6; echo end >> {0}"]]"#,
        file.display()
    );
    let p = project(&steps);
    let dir = p.path();
    let store = tempfile::tempdir().unwrap();
    let (jobs, _) = jobs(store.path());
    let hash = trusted_hash(dir);
    let a = jobs
        .submit(submit(dir, &hash, 0, Requester::Person))
        .unwrap();
    let b = jobs
        .submit(submit(dir, &hash, 0, Requester::Person))
        .unwrap();
    let c = jobs
        .submit(submit(dir, &hash, 0, Requester::Person))
        .unwrap();
    assert!(b.position > a.position.saturating_sub(1), "{a:?} {b:?}");
    assert!(c.position > b.position, "{b:?} {c:?}");
    let (_, pos_c) = jobs.get(&c.id).unwrap();
    assert!(pos_c.is_some_and(|p| p >= 1), "{pos_c:?}");
    let cancelled = jobs.cancel(&c.id).unwrap();
    assert_eq!(cancelled.status, "cancelled");
    let ra = wait_done(&jobs, &a.id);
    let rb = wait_done(&jobs, &b.id);
    assert_eq!((ra.status.as_str(), rb.status.as_str()), ("done", "done"));
    // Never two at once: every start is followed by its end.
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text, "start\nend\nstart\nend\n", "{text}");
    assert!(ra.ended_utc <= rb.started_utc, "{ra:?} {rb:?}");
    assert_eq!(jobs.get(&c.id).unwrap().0.steps.len(), 0);
}

/// A job definition changed after the person trusted it runs nothing until
/// it is trusted again.
#[test]
fn a_changed_job_definition_is_refused_until_trusted_again() {
    let p = project(r#"[[sh, -c, "echo one"]]"#);
    let dir = p.path();
    let store = tempfile::tempdir().unwrap();
    let (jobs, engine) = jobs(store.path());
    let trusted = trusted_hash(dir);
    let yml = std::fs::read_to_string(dir.join("chappa.yml")).unwrap();
    std::fs::write(dir.join("chappa.yml"), yml.replace("echo one", "echo two")).unwrap();
    let err = jobs
        .submit(submit(dir, &trusted, 0, Requester::Person))
        .unwrap_err();
    assert_eq!(err.0, 409);
    assert!(err.1.contains("trust"), "{err:?}");
    assert!(
        engine.calls.lock().unwrap().is_empty(),
        "nothing reached the engine"
    );
    // Negative control: the new hash (what trusting again records) runs.
    let now = trusted_hash(dir);
    assert_ne!(now, trusted);
    let q = jobs
        .submit(submit(dir, &now, 0, Requester::Person))
        .unwrap();
    assert_eq!(wait_done(&jobs, &q.id).status, "done");
}

/// An agent reads back only its own jobs: another agent's (or the
/// person's) job, its log and its files answer as if they did not exist.
#[test]
fn an_agent_cannot_read_another_jobs_record_log_or_artifacts() {
    let p = project(r#"[[sh, -c, "echo hi"]]"#);
    let dir = p.path();
    let store = tempfile::tempdir().unwrap();
    let (jobs, _) = jobs(store.path());
    let hash = trusted_hash(dir);
    let mine = jobs
        .submit(submit(
            dir,
            &hash,
            0,
            Requester::Agent {
                process_id: 7,
                label: None,
            },
        ))
        .unwrap();
    let theirs = jobs
        .submit(submit(
            dir,
            &hash,
            1,
            Requester::Agent {
                process_id: 8,
                label: None,
            },
        ))
        .unwrap();
    wait_done(&jobs, &mine.id);
    wait_done(&jobs, &theirs.id);
    let state = ControlState {
        stack_jobs: jobs.clone(),
        ..ControlState::default()
    };
    let me = Caller::Agent(agent(7));
    let status = |caller: &Caller, url: &str| {
        dispatch_caller(&state, caller, None, "GET", url, "")
            .status_code()
            .0
    };
    for path in ["", "/log", "/file?path=bin/app"] {
        assert_eq!(
            status(&me, &format!("/stack/jobs/{}{path}", mine.id)),
            200,
            "{path}"
        );
        assert_eq!(
            status(&me, &format!("/stack/jobs/{}{path}", theirs.id)),
            404,
            "{path}"
        );
        // The person reads both.
        assert_eq!(
            status(&Caller::Person, &format!("/stack/jobs/{}{path}", theirs.id)),
            200
        );
    }
    let cancel = dispatch_caller(
        &state,
        &me,
        None,
        "POST",
        &format!("/stack/jobs/{}/cancel", theirs.id),
        "",
    );
    assert_eq!(cancel.status_code().0, 404);
    // A job of another project is refused before anything else.
    let other = dispatch_caller(
        &state,
        &me,
        None,
        "POST",
        "/stack/jobs",
        r#"{"component": "api", "job": "build", "project": 2}"#,
    );
    assert_eq!(other.status_code().0, 403);
    let path = dispatch_caller(
        &state,
        &me,
        None,
        "POST",
        "/stack/jobs",
        r#"{"component": "api", "job": "build", "path": "/home"}"#,
    );
    assert_eq!(path.status_code().0, 403);
}

/// The whole way under real rootless podman: the snapshot of a worktree
/// (with an uncommitted change) is what the job builds, the source is
/// read-only, the job has no network, and the report and artifact come
/// back to the app's folder. Linux CI runs it (`CHAPPA_TEST_PODMAN=1`).
#[cfg(target_os = "linux")]
#[test]
fn a_real_podman_job_builds_the_worktrees_snapshot_and_brings_its_results_back() {
    if std::env::var("CHAPPA_TEST_PODMAN").as_deref() != Ok("1") {
        eprintln!("skipped: CHAPPA_TEST_PODMAN is not 1");
        return;
    }
    let p = tempfile::tempdir().unwrap();
    let dir = p.path();
    git(dir, &["init", "-q"]);
    std::fs::write(
        dir.join(".gitignore"),
        ".work/
secret.env
",
    )
    .unwrap();
    std::fs::write(
        dir.join("chappa.yml"),
        "processes:
  api:
    command: [node, api.js]
stacks:
  app:
    components:
      api:
        driver: process
        command: api
        jobs:
          test:
            image: docker.io/library/alpine:3.20
            steps:
              - {shell: /bin/sh, run: 'mkdir -p /out/test /out/bin && cat /src/msg.txt > /out/bin/msg && ls /src > /out/bin/listing && ls /sys/class/net > /out/bin/net && (touch /src/w 2>/dev/null && echo yes > /out/bin/writable || true) && echo suite > /out/test/junit.xml'}
            memoryMb: 256
            cpus: 0.5
            timeout: 2m
            reports: [\"test/*.xml\"]
            artifacts: [\"bin/**\"]
",
    )
    .unwrap();
    std::fs::write(
        dir.join("msg.txt"),
        "committed
",
    )
    .unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "one"]);
    std::fs::write(
        dir.join("msg.txt"),
        "changed in the worktree
",
    )
    .unwrap();
    std::fs::write(
        dir.join("secret.env"),
        "ignored
",
    )
    .unwrap();
    let store = tempfile::tempdir().unwrap();
    let jobs = StackJobs::new(
        Some(store.path().to_path_buf()),
        app_lib::stack_jobs::real_runner(),
    );
    let hash = trusted_hash(dir);
    let mut s = submit(dir, &hash, 0, Requester::Person);
    s.job = "test";
    let q = jobs.submit(s).unwrap();
    let until = Instant::now() + Duration::from_secs(300);
    let r = loop {
        let (r, _) = jobs.get(&q.id).unwrap();
        if r.finished() {
            break r;
        }
        assert!(Instant::now() < until, "the job never ended");
        std::thread::sleep(Duration::from_millis(200));
    };
    let (log, _, _) = jobs.log(&q.id, 0).unwrap();
    assert_eq!(
        r.status, "done",
        "{r:?}
{log}"
    );
    let read = |p: &str| String::from_utf8(jobs.file(&q.id, p).unwrap()).unwrap();
    assert_eq!(
        read("bin/msg"),
        "changed in the worktree
"
    );
    assert!(!read("bin/listing").contains("secret.env"));
    assert_eq!(read("bin/net").trim(), "lo");
    assert!(
        jobs.file(&q.id, "bin/writable").is_err(),
        "the source was writable"
    );
    assert_eq!(r.reports.len(), 1);
    assert!(
        r.image.id.is_some() && !r.image.digests.is_empty(),
        "{:?}",
        r.image
    );
}
