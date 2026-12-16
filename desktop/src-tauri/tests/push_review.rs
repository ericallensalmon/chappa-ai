//! Review and push in the app: a contained agent asks through the control
//! surface with its own token, for its own recorded worktree only; the
//! person reviews, approves exactly that change and pushes; the agent reads
//! the outcome. Real repositories (a clone, a bare remote, the agent's
//! linked worktree), no window.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, Once};

use app_lib::caller::{AgentGrant, Caller};
use app_lib::control_http::{self, ControlState};
use app_lib::push_review::{reviews, Outcome, Recorded};
use person_gate::grant::ActionKind;
use serde_json::{json, Value};
use stack_core::push;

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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

struct Fx {
    _tmp: tempfile::TempDir,
    clone: PathBuf,
    remote: PathBuf,
    /// The two agents' worktrees, each on a branch of its own.
    wts: [PathBuf; 2],
}

fn fx() -> Fx {
    identity();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    git(&root, &["init", "-q", "--bare", "remote.git"]);
    git(&root, &["init", "-q", "clone"]);
    let (remote, clone) = (root.join("remote.git"), root.join("clone"));
    std::fs::write(clone.join("a.txt"), "a\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "init"]);
    git(&clone, &["remote", "add", "origin", &slash(&remote)]);
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["remote", "set-head", "origin", "main"]);
    let wts = [root.join("wt-one"), root.join("wt-two")];
    for (wt, branch) in wts.iter().zip(["one", "two"]) {
        git(&clone, &["worktree", "add", "-q", "-b", branch, &slash(wt)]);
    }
    Fx {
        _tmp: tmp,
        clone,
        remote,
        wts,
    }
}

fn contained(process_id: u32, worktree: &Path) -> Caller {
    Caller::Agent(AgentGrant {
        process_id,
        project_id: Some(1),
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary: app_lib::boundary::Boundary::Contained {
            tool: 1,
            runtime: app_lib::agent_tools::Runtime::Contained {
                image: "img".into(),
                egress: Vec::new(),
                stack_host: None,
                tls_root: None,
                tty: true,
                worktree: Default::default(),
            },
            worktree: worktree.to_path_buf(),
        },
    })
}

/// Record both agents' worktrees as their launches do: `ids[0]` works in
/// the first, `ids[1]` in the second.
fn record(f: &Fx, ids: [u32; 2]) {
    for (id, wt) in ids.iter().zip(&f.wts) {
        reviews().record(
            *id,
            Recorded {
                project_id: Some(1),
                agent: format!("agent {id}"),
                target: push::read_target(&f.clone, wt),
            },
        );
    }
}

fn call(caller: &Caller, method: &str, url: &str, body: &Value) -> (u16, Value) {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let resp =
        control_http::dispatch_caller(&ControlState::default(), caller, None, method, url, &body);
    let status = resp.status_code().0;
    let mut text = String::new();
    resp.into_reader().read_to_string(&mut text).unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn waiting_of(id: u32) -> usize {
    reviews()
        .waiting()
        .iter()
        .filter(|a| a.process_id == id)
        .count()
}

/// An agent's token asks for its own recorded worktree only: naming another
/// agent's row is refused, and another agent's ask cannot be read with it.
#[test]
fn a_token_for_another_agents_worktree_is_refused() {
    if !git_available() {
        return;
    }
    let f = fx();
    let ids = [101, 102];
    record(&f, ids);
    let one = contained(ids[0], &f.wts[0]);
    let two = contained(ids[1], &f.wts[1]);

    let (status, v) = call(
        &one,
        "POST",
        "/push-reviews",
        &json!({"message": "m", "process_id": ids[1]}),
    );
    assert_eq!(status, 403, "{v}");
    assert_eq!(waiting_of(ids[1]), 0, "nothing waits for the other agent");

    // A token minted for one worktree, presented with another's record:
    // refused even for its own row id.
    let swapped = contained(ids[0], &f.wts[1]);
    let (status, v) = call(&swapped, "POST", "/push-reviews", &json!({"message": "m"}));
    assert_eq!(status, 403, "{v}");

    // The negative control: each agent asks for its own.
    let (status, theirs) = call(&two, "POST", "/push-reviews", &json!({"message": "m"}));
    assert_eq!(status, 202, "{theirs}");
    assert_eq!(theirs["branch"], "two");
    let (status, v) = call(
        &one,
        "POST",
        "/push-reviews",
        &json!({"message": "m", "process_id": ids[0]}),
    );
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["branch"], "one");
    // Reading the other agent's ask: as if it did not exist.
    let url = format!("/push-reviews/{}", theirs["id"].as_str().unwrap());
    assert_eq!(call(&one, "GET", &url, &Value::Null).0, 404);
    let (status, v) = call(&two, "GET", &url, &Value::Null);
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["outcome"], "waiting");
}

/// The remote and the branch are the recorded ones: an ask naming another
/// is refused and nothing waits.
#[test]
fn a_foreign_remote_or_branch_in_an_ask_is_refused() {
    if !git_available() {
        return;
    }
    let f = fx();
    let ids = [111, 112];
    record(&f, ids);
    let one = contained(ids[0], &f.wts[0]);
    for body in [
        json!({"message": "m", "remote": "https://example.com/elsewhere.git"}),
        json!({"message": "m", "remote": "upstream"}),
        json!({"message": "m", "branch": "main"}),
        json!({"message": "m", "branch": "two"}),
    ] {
        let (status, v) = call(&one, "POST", "/push-reviews", &body);
        assert_eq!(status, 403, "{body}: {v}");
    }
    assert_eq!(waiting_of(ids[0]), 0);
    // The negative control: naming the recorded ones is fine.
    let (status, v) = call(
        &one,
        "POST",
        "/push-reviews",
        &json!({"message": "m", "remote": "origin", "branch": "one"}),
    );
    assert_eq!(status, 202, "{v}");
    let (status, v) = call(
        &one,
        "POST",
        "/push-reviews",
        &json!({"message": "m", "remote": slash(&f.remote)}),
    );
    assert_eq!(status, 202, "{v}");
    assert_eq!(waiting_of(ids[0]), 1, "the newer ask replaced the older");
}

/// Only a contained agent asks: an agent on the host commits and pushes
/// itself, and its token is refused here.
#[test]
fn an_agent_on_the_host_cannot_ask_for_a_push_review() {
    if !git_available() {
        return;
    }
    let f = fx();
    let ids = [121, 122];
    record(&f, ids);
    let host = Caller::Agent(AgentGrant {
        process_id: ids[0],
        project_id: Some(1),
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary: Default::default(),
    });
    let (status, v) = call(&host, "POST", "/push-reviews", &json!({"message": "m"}));
    assert_eq!(status, 403, "{v}");
    // The person names the agent.
    let (status, v) = call(
        &Caller::Person,
        "POST",
        "/push-reviews",
        &json!({"message": "m", "process_id": ids[0]}),
    );
    assert_eq!(status, 202, "{v}");
}

/// The whole round: the agent asks, the person opens the review, the
/// worktree changes after the review (refused, the key never asked), a
/// new review is approved for exactly its change and message and pushed,
/// and the agent reads the pushed commit.
#[test]
fn a_change_after_the_approval_is_refused_and_the_agent_reads_the_outcome() {
    if !git_available() {
        return;
    }
    let f = fx();
    let ids = [131, 132];
    record(&f, ids);
    let one = contained(ids[0], &f.wts[0]);
    std::fs::write(f.wts[0].join("a.txt"), "changed\n").unwrap();
    let (status, v) = call(
        &one,
        "POST",
        "/push-reviews",
        &json!({"message": "Change a", "reason": "done"}),
    );
    assert_eq!(status, 202, "{v}");
    let url = format!("/push-reviews/{}", v["id"].as_str().unwrap());

    let review = reviews().open(ids[0]).unwrap();
    assert_eq!(review.message, "Change a");
    assert_eq!(review.reason.as_deref(), Some("done"));
    assert_eq!(review.files.len(), 1);
    let page = reviews().page(&review.review_id, 0).unwrap();
    assert!(page.lines.iter().any(|l| l == "+changed"), "{page:?}");

    let asked: Mutex<Vec<(ActionKind, String, String)>> = Mutex::new(Vec::new());
    let approve = |a: &app_lib::touch_gate::Action<'_>| -> Result<Option<person_gate::grant::SignedGrant>, String> {
        asked
            .lock()
            .unwrap()
            .push((a.kind, a.target.to_owned(), a.content_hash.to_owned()));
        Ok(None)
    };
    // Changed after the review: refused before the key is asked.
    std::fs::write(f.wts[0].join("a.txt"), "changed again\n").unwrap();
    let err = reviews()
        .push_reviewed(&review.review_id, "Change a", &approve)
        .unwrap_err();
    assert_eq!(err, push::CHANGED);
    assert!(asked.lock().unwrap().is_empty());
    assert_eq!(call(&one, "GET", &url, &Value::Null).0, 202);

    // A fresh review of the change as it is now.
    let review = reviews().open(ids[0]).unwrap();
    let pushed = reviews()
        .push_reviewed(&review.review_id, "Change a again", &approve)
        .unwrap();
    let seen = asked.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let (kind, target, hash) = &seen[0];
    assert_eq!(*kind, ActionKind::PushReview);
    assert_eq!(*target, format!("{} one", slash(&f.remote)));
    assert_eq!(hash.len(), 64);
    assert_eq!(
        git(&f.remote, &["rev-parse", "refs/heads/one"]),
        pushed.commit
    );
    let (status, v) = call(&one, "GET", &url, &Value::Null);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["outcome"], "pushed");
    assert_eq!(v["commit"], pushed.commit.as_str());
    assert_eq!(v["branch"], "one");
    // A closed review cannot be pushed again.
    assert!(reviews()
        .push_reviewed(&review.review_id, "Change a again", &approve)
        .is_err());
}

/// Without a push: the person refuses, or asks for changes with a note the
/// agent reads.
#[test]
fn the_agent_reads_a_refusal_or_the_persons_note() {
    if !git_available() {
        return;
    }
    let f = fx();
    let ids = [141, 142];
    record(&f, ids);
    let one = contained(ids[0], &f.wts[0]);
    let (_, v) = call(&one, "POST", "/push-reviews", &json!({"message": "m"}));
    let url = format!("/push-reviews/{}", v["id"].as_str().unwrap());
    reviews().answer(
        ids[0],
        Outcome::ChangesRequested {
            note: "split the commit".into(),
        },
    );
    let (status, v) = call(&one, "GET", &url, &Value::Null);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["outcome"], "changes-requested");
    assert_eq!(v["note"], "split the commit");
    assert_eq!(waiting_of(ids[0]), 0);

    let (_, v) = call(&one, "POST", "/push-reviews", &json!({"message": "m2"}));
    let url = format!("/push-reviews/{}", v["id"].as_str().unwrap());
    reviews().answer(
        ids[0],
        Outcome::Refused {
            reason: "not now".into(),
        },
    );
    let (status, v) = call(&one, "GET", &url, &Value::Null);
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["outcome"], "refused");
    assert_eq!(v["reason"], "not now");
}
