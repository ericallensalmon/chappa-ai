//! Review and push against real repositories: a clone with a bare remote,
//! the agent's linked worktree on its own branch, and a repository config
//! full of traps. Every trap is shown to fire under a plain git first (the
//! negative control), then shown not to fire through the review and push.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

use stack_core::push::{self, Target};

/// The person's identity, as their own global config would give it. Every
/// test in this file sets the same values before it runs any git.
fn identity() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for (k, v) in [
            ("GIT_AUTHOR_NAME", "p"),
            ("GIT_AUTHOR_EMAIL", "p@example.test"),
            ("GIT_COMMITTER_NAME", "p"),
            ("GIT_COMMITTER_EMAIL", "p@example.test"),
        ] {
            std::env::set_var(k, v);
        }
    });
}

fn git_available() -> bool {
    let ok = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("git not on PATH; skipping");
    }
    ok
}

/// A plain git for setting things up (and for the controls), outside the
/// helper on purpose.
fn try_git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .expect("git runs")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = try_git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A branch's commit in `repo`, if it has the branch.
fn tip(repo: &Path, branch: &str) -> Option<String> {
    let out = try_git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{branch}"),
        ],
    );
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    clone: PathBuf,
    wt: PathBuf,
    remote: PathBuf,
    scratch: PathBuf,
}

/// A bare remote, a clone of it with one commit on `main` (pushed, and
/// the remote's default), and a linked worktree on `feat`.
fn fx() -> Fx {
    identity();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    git(&root, &["init", "-q", "--bare", "remote.git"]);
    git(&root, &["init", "-q", "clone"]);
    let (remote, clone) = (root.join("remote.git"), root.join("clone"));
    fs::write(clone.join("a.txt"), "a\n").unwrap();
    fs::write(clone.join(".gitignore"), "ignored.log\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "init"]);
    git(&clone, &["remote", "add", "origin", &slash(&remote)]);
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["remote", "set-head", "origin", "main"]);
    let wt = root.join("wt");
    git(
        &clone,
        &["worktree", "add", "-q", "-b", "feat", &slash(&wt)],
    );
    Fx {
        scratch: root.join("scratch"),
        _tmp: tmp,
        root,
        clone,
        wt,
        remote,
    }
}

fn executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[test]
fn review_and_push_commit_exactly_the_reviewed_worktree_to_the_recorded_branch() {
    if !git_available() {
        return;
    }
    let f = fx();
    fs::write(f.wt.join("a.txt"), "changed\n").unwrap();
    fs::write(f.wt.join("new.txt"), "new\n").unwrap();
    fs::write(f.wt.join("ignored.log"), "noise\n").unwrap();
    fs::write(f.wt.join("logo.bin"), [0u8, 159, 146, 150, 0, 1]).unwrap();
    let t = push::read_target(&f.clone, &f.wt).unwrap();
    assert_eq!(t.branch, "feat");
    assert_eq!(t.remote_name, "origin");
    assert_eq!(t.default_branch.as_deref(), Some("main"));

    let r = push::review(&t, "Add things", &f.scratch).unwrap();
    let files: Vec<(&str, &str, bool)> = r
        .files
        .iter()
        .map(|c| (c.path.as_str(), c.status.as_str(), c.binary))
        .collect();
    assert_eq!(
        files,
        [
            ("a.txt", "M", false),
            ("logo.bin", "A", true),
            ("new.txt", "A", false)
        ]
    );
    assert!(r.patch.contains("+changed"), "{}", r.patch);
    assert!(r.patch.contains("Binary files"), "{}", r.patch);
    assert!(
        !r.patch.contains("noise"),
        "an ignored file is not part of it"
    );

    let pushed = push::push(&t, "Add things", &r.hash, &f.scratch).unwrap();
    assert!(pushed.notes.is_empty(), "{:?}", pushed.notes);
    assert_eq!(tip(&f.remote, "feat"), Some(pushed.commit.clone()));
    assert_eq!(git(&f.remote, &["show", "feat:a.txt"]), "changed");
    assert_eq!(
        git(&f.remote, &["log", "-1", "--format=%s%n%an", "feat"]),
        "Add things\np"
    );
    assert_eq!(
        git(&f.remote, &["rev-parse", "feat~1"]),
        r.base,
        "on the reviewed base"
    );
    // The clone's branch follows and the worktree reads as committed.
    assert_eq!(tip(&f.clone, "feat"), Some(pushed.commit));
    assert_eq!(git(&f.wt, &["status", "--porcelain"]), "");
    // Nothing of the scratch repositories is left.
    let left = fs::read_dir(&f.scratch).map(|d| d.count()).unwrap_or(0);
    assert_eq!(left, 0);
}

#[test]
fn a_pushed_review_runs_no_hook_the_repository_sets() {
    if !git_available() {
        return;
    }
    let f = fx();
    let marker = f.root.join("hook-ran");
    let hooks = f.root.join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    let common_hooks = f.clone.join(".git").join("hooks");
    fs::create_dir_all(&common_hooks).unwrap();
    for name in [
        "pre-commit",
        "commit-msg",
        "post-commit",
        "pre-push",
        "reference-transaction",
        "post-index-change",
        "post-checkout",
    ] {
        let body = format!("#!/bin/sh\necho {name} >> '{}'\n", slash(&marker));
        for dir in [&hooks, &common_hooks] {
            fs::write(dir.join(name), &body).unwrap();
            executable(&dir.join(name));
        }
    }
    git(&f.clone, &["config", "core.hooksPath", &slash(&hooks)]);

    // The control: plain git runs the repository's hooks.
    fs::write(f.clone.join("c.txt"), "c\n").unwrap();
    git(&f.clone, &["add", "c.txt"]);
    git(&f.clone, &["commit", "-q", "-m", "c"]);
    assert!(marker.exists(), "plain git runs the repository's hooks");
    fs::remove_file(&marker).unwrap();

    fs::write(f.wt.join("a.txt"), "changed\n").unwrap();
    let t = push::read_target(&f.clone, &f.wt).unwrap();
    let r = push::review(&t, "m", &f.scratch).unwrap();
    let pushed = push::push(&t, "m", &r.hash, &f.scratch).unwrap();
    assert!(
        !marker.exists(),
        "a hook ran: {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
    assert_eq!(tip(&f.remote, "feat"), Some(pushed.commit));
}

#[test]
fn config_the_clone_or_the_worktree_sets_runs_no_command_in_a_review_or_push() {
    if !git_available() {
        return;
    }
    let f = fx();
    let marker = f.root.join("config-ran");
    let m = slash(&marker);
    let filter = format!("echo x >> '{m}'; cat");
    let fail = format!("echo x >> '{m}'; false");
    let helper = format!("!echo x >> '{m}'; true");
    for (key, value) in [
        ("filter.trap.clean", filter.as_str()),
        ("filter.trap.smudge", filter.as_str()),
        ("filter.trap.required", "true"),
        ("diff.trap.textconv", filter.as_str()),
        ("core.fsmonitor", fail.as_str()),
        ("core.sshCommand", fail.as_str()),
        ("credential.helper", helper.as_str()),
    ] {
        git(&f.clone, &["config", key, value]);
    }
    // An include the clone's config names, and a conditional one.
    let included = f.root.join("included.cfg");
    fs::write(
        &included,
        format!("[core]\n\tfsmonitor = {fail}\n[filter \"trap\"]\n\tclean = {filter}\n"),
    )
    .unwrap();
    git(&f.clone, &["config", "include.path", &slash(&included)]);
    git(
        &f.clone,
        &[
            "config",
            &format!("includeIf.gitdir:{}/**.path", slash(&f.root)),
            &slash(&included),
        ],
    );
    // The worktree's own config file, and its attributes naming the driver.
    git(&f.clone, &["config", "core.repositoryformatversion", "1"]);
    git(&f.clone, &["config", "extensions.worktreeConfig", "true"]);
    git(
        &f.wt,
        &["config", "--worktree", "filter.trap.clean", &filter],
    );
    fs::write(f.wt.join(".gitattributes"), "* filter=trap diff=trap\n").unwrap();
    fs::write(f.wt.join("a.txt"), "changed\n").unwrap();

    // The control: plain git in the worktree runs what the config says.
    let _ = try_git(&f.wt, &["status", "--porcelain"]);
    let _ = try_git(&f.wt, &["hash-object", "--path", "a.txt", "a.txt"]);
    assert!(marker.exists(), "plain git runs the configured commands");
    fs::remove_file(&marker).unwrap();

    let t = push::read_target(&f.clone, &f.wt).unwrap();
    let r = push::review(&t, "m", &f.scratch).unwrap();
    let pushed = push::push(&t, "m", &r.hash, &f.scratch).unwrap();
    assert!(
        !marker.exists(),
        "a configured command ran: {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
    assert_eq!(tip(&f.remote, "feat"), Some(pushed.commit));
    // What was committed is the worktree's bytes, no filter in between.
    assert_eq!(git(&f.remote, &["show", "feat:a.txt"]), "changed");
}

#[test]
fn a_push_goes_only_to_the_remote_recorded_when_the_agent_started() {
    if !git_available() {
        return;
    }
    let f = fx();
    let t = push::read_target(&f.clone, &f.wt).unwrap();
    // The clone's config names another remote afterwards.
    git(&f.root, &["init", "-q", "--bare", "other.git"]);
    let other = f.root.join("other.git");
    git(&f.clone, &["remote", "set-url", "origin", &slash(&other)]);
    git(
        &f.clone,
        &["config", "remote.origin.pushurl", &slash(&other)],
    );
    git(&f.clone, &["config", "branch.feat.remote", "origin"]);
    // The control: a plain push from the clone now goes there.
    git(&f.clone, &["push", "-q", "origin", "main:refs/heads/probe"]);
    assert!(tip(&other, "probe").is_some());

    fs::write(f.wt.join("a.txt"), "changed\n").unwrap();
    let r = push::review(&t, "m", &f.scratch).unwrap();
    let pushed = push::push(&t, "m", &r.hash, &f.scratch).unwrap();
    assert_eq!(tip(&f.remote, "feat"), Some(pushed.commit));
    assert_eq!(
        tip(&other, "feat"),
        None,
        "the push went where it was recorded"
    );

    // A URL naming a remote helper (which runs a program) is refused
    // before anything reaches it.
    let ran = f.root.join("helper-ran");
    let helper = Target {
        remote_url: format!("ext::sh -c touch% {}", slash(&ran)),
        ..t.clone()
    };
    fs::write(f.wt.join("a.txt"), "again\n").unwrap();
    let r = push::review(&helper, "m", &f.scratch).unwrap();
    let err = push::push(&helper, "m", &r.hash, &f.scratch).unwrap_err();
    assert!(err.starts_with(push::REFUSAL_LEAD), "{err}");
    assert!(!ran.exists());

    // The project's own folder holds its repository data: not a worktree
    // this pushes from.
    let err = push::read_target(&f.clone, &f.clone).unwrap_err();
    assert!(err.starts_with(push::REFUSAL_LEAD), "{err}");
}

#[test]
fn a_change_after_the_review_needs_a_new_review() {
    if !git_available() {
        return;
    }
    let f = fx();
    fs::write(f.wt.join("a.txt"), "reviewed\n").unwrap();
    let t = push::read_target(&f.clone, &f.wt).unwrap();
    let r = push::review(&t, "m", &f.scratch).unwrap();

    // A tracked file changed after the review.
    fs::write(f.wt.join("a.txt"), "changed after the review\n").unwrap();
    let err = push::push(&t, "m", &r.hash, &f.scratch).unwrap_err();
    assert_eq!(err, push::CHANGED);
    fs::write(f.wt.join("a.txt"), "reviewed\n").unwrap();
    // A file added after the review.
    fs::write(f.wt.join("later.txt"), "later\n").unwrap();
    let err = push::push(&t, "m", &r.hash, &f.scratch).unwrap_err();
    assert_eq!(err, push::CHANGED);
    fs::remove_file(f.wt.join("later.txt")).unwrap();
    // Another message than the one approved.
    let err = push::push(&t, "another message", &r.hash, &f.scratch).unwrap_err();
    assert_eq!(err, push::CHANGED);
    // Another remote or branch than the ones approved.
    let elsewhere = Target {
        remote_url: slash(&f.root.join("other.git")),
        ..t.clone()
    };
    let err = push::push(&elsewhere, "m", &r.hash, &f.scratch).unwrap_err();
    assert_eq!(err, push::CHANGED);
    assert_eq!(tip(&f.remote, "feat"), None, "nothing was pushed");

    // The change as it was reviewed goes.
    let pushed = push::push(&t, "m", &r.hash, &f.scratch).unwrap();
    assert_eq!(tip(&f.remote, "feat"), Some(pushed.commit));
    assert_eq!(git(&f.remote, &["show", "feat:a.txt"]), "reviewed");
}

#[test]
fn the_default_branch_and_a_forced_push_are_refused() {
    if !git_available() {
        return;
    }
    let f = fx();
    fs::write(f.wt.join("a.txt"), "changed\n").unwrap();
    let t = push::read_target(&f.clone, &f.wt).unwrap();
    let r = push::review(&t, "m", &f.scratch).unwrap();

    // Recorded as the remote's default branch.
    let as_default = Target {
        default_branch: Some("feat".into()),
        ..t.clone()
    };
    let hash = push::review(&as_default, "m", &f.scratch).unwrap().hash;
    let err = push::push(&as_default, "m", &hash, &f.scratch).unwrap_err();
    assert!(err.contains("default branch"), "{err}");
    // The remote's own HEAD names the branch now.
    git(&f.remote, &["symbolic-ref", "HEAD", "refs/heads/feat"]);
    let err = push::push(&t, "m", &r.hash, &f.scratch).unwrap_err();
    assert!(err.contains("default branch"), "{err}");
    assert_eq!(tip(&f.remote, "feat"), None);
    git(&f.remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);

    // Someone else pushed the branch with a commit the worktree lacks.
    git(&f.root, &["clone", "-q", &slash(&f.remote), "elsewhere"]);
    let elsewhere = f.root.join("elsewhere");
    git(&elsewhere, &["checkout", "-q", "-b", "feat"]);
    fs::write(elsewhere.join("theirs.txt"), "theirs\n").unwrap();
    git(&elsewhere, &["add", "theirs.txt"]);
    git(&elsewhere, &["commit", "-q", "-m", "theirs"]);
    git(&elsewhere, &["push", "-q", "origin", "feat"]);
    let theirs = tip(&f.remote, "feat").unwrap();
    let err = push::push(&t, "m", &r.hash, &f.scratch).unwrap_err();
    assert!(err.contains("overwrite"), "{err}");
    assert_eq!(
        tip(&f.remote, "feat"),
        Some(theirs),
        "the remote kept its commit"
    );
}

#[test]
fn a_worktree_whose_work_is_committed_pushes_its_branch_without_an_empty_commit() {
    if !git_available() {
        return;
    }
    let f = fx();
    fs::write(f.wt.join("a.txt"), "committed\n").unwrap();
    git(&f.wt, &["commit", "-q", "-am", "the work"]);
    let committed = tip(&f.clone, "feat").unwrap();
    let t = push::read_target(&f.clone, &f.wt).unwrap();
    let r = push::review(&t, "m", &f.scratch).unwrap();
    assert!(
        r.files.is_empty(),
        "nothing beyond the branch: {:?}",
        r.files
    );
    let pushed = push::push(&t, "m", &r.hash, &f.scratch).unwrap();
    assert_eq!(pushed.commit, committed, "the branch's own commit");
    assert_eq!(tip(&f.remote, "feat"), Some(committed));
    assert_eq!(git(&f.remote, &["show", "feat:a.txt"]), "committed");
}
