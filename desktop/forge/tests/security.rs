//! The pull request page's boundaries: what a pull request holds never
//! runs, requests stay on the configured host, and the token never reaches
//! a reply to the window.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::{github_host, Fixed, Recorded};
use forge::cache::Cache;
use forge::client::{Client, NetTransport, Reply};
use forge::forge::forge_for;
use forge::hosts::{ForgeHost, PrRef, SignIn};
use forge::model::{EntryKind, ForgeKind};
use forge::secret::{Secret, Source};
use forge::session::{PrSession, ViewedStore};

const WITH_FILE: &[&str] = &["https", "ssh", "file"];

fn gh_ref() -> PrRef {
    PrRef {
        kind: ForgeKind::Github,
        host: "github.com".into(),
        repo: "o/r".into(),
        number: 7,
    }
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

/// Plain git for setting repositories up (and for the controls), with the
/// person config `global` (or none).
fn plain_git(dir: &Path, global: Option<&Path>, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new("git");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            global
                .map(Path::to_path_buf)
                .unwrap_or_else(|| dir.join("no-such-config")),
        )
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args);
    let out = cmd.output().expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn text_of(out: std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// A shell command that leaves `marker` behind, then passes its input on.
fn trap(marker: &Path) -> String {
    format!("echo x >> '{}'; cat", slash(marker))
}

/// A repository whose `main` is a base commit and whose
/// `refs/pull/7/head` is a pull request on it. With `hostile`, the pull
/// request carries filter and diff driver attributes, a symlink pointing
/// out of the repository, a submodule whose URL runs a command, and files
/// shaped like hooks.
fn remote(dir: &Path, hostile: bool, marker: &Path) -> String {
    fs::create_dir_all(dir).unwrap();
    plain_git(dir, None, &["init", "-q"]);
    fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    plain_git(dir, None, &["add", "a.txt"]);
    plain_git(dir, None, &["commit", "-q", "-m", "base"]);
    plain_git(dir, None, &["checkout", "-q", "-b", "pr"]);
    fs::write(dir.join("a.txt"), "one\nTWO\nthree\nfour\n").unwrap();
    plain_git(dir, None, &["add", "a.txt"]);
    if hostile {
        let m = slash(marker);
        fs::write(
            dir.join(".gitattributes"),
            "* filter=trap diff=trap merge=trap\n",
        )
        .unwrap();
        fs::create_dir_all(dir.join(".githooks")).unwrap();
        fs::create_dir_all(dir.join("hooks")).unwrap();
        for f in [
            ".githooks/post-checkout",
            "hooks/reference-transaction",
            "hooks/post-merge",
        ] {
            fs::write(dir.join(f), format!("#!/bin/sh\necho x >> '{m}'\n")).unwrap();
        }
        fs::write(
            dir.join(".gitmodules"),
            format!("[submodule \"sub\"]\n\tpath = sub\n\turl = ext::sh -c echo% x% >>% {m}\n"),
        )
        .unwrap();
        plain_git(
            dir,
            None,
            &["add", ".gitattributes", ".githooks", "hooks", ".gitmodules"],
        );
        // A symlink and a submodule, staged as objects (no checkout needed).
        let target = dir.join("target-blob");
        fs::write(&target, "../../../../outside/escaped").unwrap();
        let blob = text_of(plain_git(dir, None, &["hash-object", "-w", "target-blob"]));
        fs::remove_file(&target).unwrap();
        plain_git(
            dir,
            None,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{blob},link"),
            ],
        );
        let base = text_of(plain_git(dir, None, &["rev-parse", "main"]));
        plain_git(
            dir,
            None,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{base},sub"),
            ],
        );
    }
    plain_git(dir, None, &["commit", "-q", "-m", "the pull request"]);
    plain_git(dir, None, &["update-ref", "refs/pull/7/head", "pr"]);
    plain_git(dir, None, &["checkout", "-q", "main"]);
    url::Url::from_file_path(dir).unwrap().to_string()
}

/// Every file under `root` except under `skip`, with its bytes.
fn snapshot(root: &Path, skip: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.starts_with(skip) {
                continue;
            }
            let meta = fs::symlink_metadata(&p).unwrap();
            if meta.is_dir() {
                stack.push(p);
            } else {
                out.insert(p.clone(), fs::read(&p).unwrap_or_default());
            }
        }
    }
    out
}

/// The person's config a careless fetch or checkout would act on: filter
/// and diff drivers, hooks, submodule recursion, the `ext` transport.
fn person_config(dir: &Path, marker: &Path) -> PathBuf {
    let hooks = dir.join("person-hooks");
    fs::create_dir_all(&hooks).unwrap();
    for h in ["reference-transaction", "post-checkout", "post-merge"] {
        let f = hooks.join(h);
        fs::write(
            &f,
            format!(
                "#!/bin/sh\necho x >> '{}'\ncat >/dev/null 2>&1 || true\n",
                slash(marker)
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let t = trap(marker);
    let file = dir.join("person.gitconfig");
    fs::write(
        &file,
        format!(
            "[core]\n\thooksPath = {}\n[filter \"trap\"]\n\tclean = {t}\n\tsmudge = {t}\n\trequired = true\n[diff \"trap\"]\n\ttextconv = {t}\n\tcommand = {t}\n[submodule]\n\trecurse = true\n[fetch]\n\trecurseSubmodules = true\n[protocol]\n\tallow = always\n",
            slash(&hooks)
        ),
    )
    .unwrap();
    file
}

#[test]
fn a_hostile_pull_request_runs_nothing_and_writes_nothing_outside_the_cache() {
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let marker = root.join("marker");
    let remote_dir = root.join("remote");
    let url = remote(&remote_dir, true, &marker);
    let person = person_config(root, &marker);

    // The control: with this config, plain git runs the pull request's
    // drivers and the hooks when it fetches and checks the change out.
    let control = root.join("control");
    plain_git(root, Some(&person), &["clone", "-q", &url, "control"]);
    plain_git(
        &control,
        Some(&person),
        &["fetch", "-q", "origin", "+refs/pull/7/head:refs/heads/pr"],
    );
    let _ = Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &person)
        .arg("-C")
        .arg(&control)
        .args(["checkout", "-q", "pr"])
        .output();
    assert!(
        marker.exists(),
        "the control: plain git runs what the pull request asks for"
    );
    fs::remove_dir_all(&control).unwrap();
    fs::remove_file(&marker).unwrap();

    let before = snapshot(root, &root.join("cache"));
    let cache = Cache::new(root.join("cache")).reading_person_config(&person);
    let t = Recorded::load("github.json", "tok");
    let s = PrSession::open_with(
        &github_host(),
        &gh_ref(),
        &t,
        &Fixed("ghp_x"),
        &cache,
        WITH_FILE,
        Some(url.as_str()),
    )
    .unwrap();
    assert!(s.opened("1").diff_available, "{:?}", s.notes);
    let kinds: BTreeMap<&str, EntryKind> =
        s.files.iter().map(|f| (f.path.as_str(), f.kind)).collect();
    assert_eq!(kinds.get("link"), Some(&EntryKind::Symlink));
    assert_eq!(kinds.get("sub"), Some(&EntryKind::Submodule));
    assert!(
        kinds.contains_key(".gitattributes") && kinds.contains_key("hooks/reference-transaction")
    );
    for f in &s.files {
        let page = s.file_diff(&f.path, 0).unwrap();
        match f.path.as_str() {
            "link" => {
                assert_eq!(page.kind, "symlink");
                assert!(page
                    .rows
                    .iter()
                    .any(|r| r.text == "../../../../outside/escaped"));
            }
            "sub" => {
                assert_eq!(page.kind, "submodule");
                assert!(page.rows[0].text.starts_with("Subproject commit "));
            }
            "a.txt" => {
                assert_eq!(page.kind, "text");
                let added: Vec<&str> = page
                    .rows
                    .iter()
                    .filter(|r| r.kind == "added")
                    .map(|r| r.text.as_str())
                    .collect();
                assert_eq!(
                    added,
                    ["TWO", "four"],
                    "the bytes as committed, no filter applied"
                );
            }
            _ => assert_eq!(page.kind, "text", "{}", f.path),
        }
    }

    assert!(
        !marker.exists(),
        "fetching or diffing ran something the pull request named"
    );
    assert!(!root.join("outside").exists() && !root.join("escaped").exists());
    let after = snapshot(root, &root.join("cache"));
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>(),
        "nothing written outside the cache"
    );
    assert_eq!(before, after);
    // Nothing checked out in the cache either: it holds a bare repository.
    for e in fs::read_dir(root.join("cache")).unwrap().flatten() {
        if e.path().is_dir() {
            assert!(e.path().join("HEAD").is_file());
            assert!(!e.path().join("a.txt").exists() && !e.path().join("link").exists());
        }
    }
}

#[test]
fn a_fetch_refuses_remotes_that_are_not_https_or_ssh() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = Cache::new(tmp.path().join("cache"));
    let repo = cache.repo("github|github.com|o/r").unwrap();
    let refs = [("refs/pull/1/head", "refs/pr/1/head")];
    for url in [
        "file:///srv/r.git",
        "/srv/r.git",
        "ext::sh -c touch% x",
        "fd::3",
        "http://example.com/r.git",
        "git://example.com/r.git",
        "-uhttps://example.com/r.git",
    ] {
        let err = repo
            .fetch_command(url, &refs, None, forge::cache::PROTOCOLS)
            .err()
            .unwrap_or_else(|| panic!("{url} was let through"));
        assert!(err.contains("fetch refused"), "{err}");
    }
    for url in ["https://github.com/o/r.git", "ssh://git@github.com/o/r.git"] {
        let cmd = repo
            .fetch_command(url, &refs, None, forge::cache::PROTOCOLS)
            .unwrap();
        let allowed = cmd
            .get_envs()
            .find(|(k, _)| *k == "GIT_ALLOW_PROTOCOL")
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned());
        assert_eq!(
            allowed.as_deref(),
            Some("https:ssh"),
            "git refuses other transports too"
        );
    }
    // A ref shaped like an option or a pattern is refused.
    for bad in ["--upload-pack=x", "refs/heads/*", "main"] {
        assert!(repo
            .fetch_command(
                "https://github.com/o/r.git",
                &[(bad, "refs/pr/1/head")],
                None,
                forge::cache::PROTOCOLS
            )
            .is_err());
    }
}

#[test]
fn the_fetch_token_goes_in_the_environment_for_the_forge_origin_only() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = Cache::new(tmp.path().join("cache"));
    let repo = cache.repo("github|github.com|o/r").unwrap();
    let cmd = repo
        .fetch_command(
            "https://github.com/o/r.git",
            &[("refs/pull/1/head", "refs/pr/1/head")],
            Some("Basic SECRETVALUE"),
            forge::cache::PROTOCOLS,
        )
        .unwrap();
    for a in cmd.get_args() {
        assert!(!a.to_string_lossy().contains("SECRETVALUE"), "{a:?}");
    }
    let env: BTreeMap<String, String> = cmd
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().into_owned(),
                v?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    assert_eq!(env.get("GIT_CONFIG_COUNT").map(String::as_str), Some("1"));
    assert_eq!(
        env.get("GIT_CONFIG_KEY_0").map(String::as_str),
        Some("http.https://github.com/.extraHeader")
    );
    assert_eq!(
        env.get("GIT_CONFIG_VALUE_0").map(String::as_str),
        Some("Authorization: Basic SECRETVALUE")
    );
    // No global config, no redirect, no credential helper.
    assert!(env
        .get("GIT_CONFIG_GLOBAL")
        .is_some_and(|g| !Path::new(g).exists()));
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    for want in [
        "http.followRedirects=false",
        "credential.helper=",
        "submodule.recurse=false",
    ] {
        assert!(
            args.iter().any(|a| a == want),
            "{want} missing from {args:?}"
        );
    }
    assert!(args.iter().any(|a| a == "--no-recurse-submodules"));
}

fn reply(status: u16, body: &str) -> Reply {
    Reply {
        status,
        body: body.into(),
        ..Reply::default()
    }
}

#[test]
fn forge_requests_never_leave_the_configured_host() {
    let host = github_host();
    // A next page on another host.
    let mut t = Recorded::empty();
    t.put(
        "/repos/o/r/pulls/7/files?per_page=100",
        Reply {
            link: Some(
                r#"<https://evil.example.com/repos/o/r/pulls/7/files?page=2>; rel="next""#.into(),
            ),
            ..reply(200, "[]")
        },
    );
    let client = Client::new(host.kind, &host.api_base, &t, None).unwrap();
    let f = forge_for(&host, &gh_ref(), &client).unwrap();
    let d = Recorded::load("github.json", "x");
    let detail = {
        let c = Client::new(host.kind, &host.api_base, &d, None).unwrap();
        let forge = forge_for(&host, &gh_ref(), &c).unwrap();
        forge.detail().unwrap()
    };
    let err = f.files(&detail).unwrap_err();
    assert!(
        err.contains("refused a request to evil.example.com"),
        "{err}"
    );

    // A redirect to another host is not followed; one on the API's own
    // origin (a renamed repository) is.
    let mut t = Recorded::empty();
    t.put(
        "/repos/o/r/pulls/7",
        Reply {
            location: Some("https://evil.example.com/repos/o/r/pulls/7".into()),
            ..reply(301, "")
        },
    );
    let secret = Secret::new("ghp_redirect", Source::Pat).unwrap();
    let client = Client::new(host.kind, &host.api_base, &t, Some(secret)).unwrap();
    let err = forge_for(&host, &gh_ref(), &client)
        .unwrap()
        .detail()
        .unwrap_err();
    assert!(err.contains("not followed"), "{err}");
    let mut t = Recorded::load("github.json", "x");
    t.put(
        "/repos/o/r/pulls/7",
        Reply {
            location: Some("/repositories/1/pulls/7".into()),
            ..reply(301, "")
        },
    );
    let moved = Recorded::load("github.json", "x");
    let body = {
        let k = "/repos/o/r/pulls/7".to_owned();
        let c = Client::new(host.kind, &host.api_base, &moved, None).unwrap();
        c.get(c.url(&k).unwrap()).unwrap().body
    };
    t.put("/repositories/1/pulls/7", reply(200, &body));
    let client = Client::new(host.kind, &host.api_base, &t, None).unwrap();
    let d = forge_for(&host, &gh_ref(), &client)
        .unwrap()
        .detail()
        .unwrap();
    assert_eq!(d.title, "Add the widget");
    for u in t.urls() {
        assert!(u.starts_with("https://api.github.com/"), "{u}");
    }

    // A host whose API base names another host is refused before any
    // request.
    let bad = ForgeHost {
        api_base: "https://api.evil.example.com".into(),
        ..github_host()
    };
    let t = Recorded::empty();
    let cache = Cache::new(tempfile::tempdir().unwrap().path().join("c"));
    assert!(PrSession::open(&bad, &gh_ref(), &t, &Fixed("x"), &cache).is_err());
    assert!(t.urls().is_empty());
}

/// A server on this machine that counts its requests, answering each
/// with `status` and `location`.
fn server(status: u16, location: Option<String>) -> (String, Arc<AtomicUsize>) {
    let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", s.server_addr().to_ip().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    std::thread::spawn(move || {
        for r in s.incoming_requests() {
            count.fetch_add(1, Ordering::SeqCst);
            let mut resp = tiny_http::Response::from_string("{}").with_status_code(status);
            if let Some(to) = &location {
                resp = resp
                    .with_header(tiny_http::Header::from_bytes("Location", to.as_bytes()).unwrap());
            }
            let _ = r.respond(resp);
        }
    });
    (base, seen)
}

#[test]
fn a_redirect_to_another_host_is_not_followed_on_the_network() {
    let (other, other_seen) = server(200, None);
    let (base, seen) = server(302, Some(format!("{other}/repos/o/r/pulls/7")));
    let host = ForgeHost {
        kind: ForgeKind::Github,
        host: base.trim_start_matches("http://").to_owned(),
        api_base: base.clone(),
        sign_in: SignIn::Token,
        organization: None,
    };
    host.check().unwrap();
    let secret = Secret::new("ghp_network_secret", Source::Pat).unwrap();
    let client = Client::new(host.kind, &host.api_base, &NetTransport, Some(secret)).unwrap();
    let r = PrRef {
        host: host.host.clone(),
        ..gh_ref()
    };
    let err = forge_for(&host, &r, &client).unwrap().detail().unwrap_err();
    assert!(err.contains("not followed"), "{err}");
    assert!(!err.contains("ghp_network_secret"));
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    assert_eq!(
        other_seen.load(Ordering::SeqCst),
        0,
        "the other host got a request"
    );
}

#[test]
fn no_reply_to_the_window_carries_the_token() {
    if !git_available() {
        return;
    }
    const TOKEN: &str = "ghp_EchoedBackByTheForge123";
    let tmp = tempfile::tempdir().unwrap();
    let url = remote(&tmp.path().join("remote"), false, &tmp.path().join("m"));
    let cache = Cache::new(tmp.path().join("cache"));
    // The forge echoes the token in the description and a comment.
    let t = Recorded::load("github.json", TOKEN);
    let tokens = Fixed(TOKEN);
    let s = PrSession::open_with(
        &github_host(),
        &gh_ref(),
        &t,
        &tokens,
        &cache,
        WITH_FILE,
        Some(url.as_str()),
    )
    .unwrap();
    let viewed = ViewedStore::new(tmp.path().join("viewed.json"));
    s.set_viewed(&viewed, "a.txt", true).unwrap();

    let opened = s.opened("id-1");
    assert!(
        opened.detail.description.contains("[token removed]"),
        "the echo was there to remove"
    );
    let mut replies = vec![
        serde_json::to_string(&opened).unwrap(),
        serde_json::to_string(&s.file_entries(&viewed)).unwrap(),
        serde_json::to_string(&s.threads(&t, &tokens).unwrap()).unwrap(),
        serde_json::to_string(&s.checks(&t, &tokens).unwrap()).unwrap(),
        serde_json::to_string(&forge::session::test_sign_in(&github_host(), &t, &tokens).unwrap())
            .unwrap(),
    ];
    for f in &s.files {
        replies.push(serde_json::to_string(&s.file_diff(&f.path, 0).unwrap()).unwrap());
    }
    let secret = Secret::new(TOKEN, Source::Pat).unwrap();
    let forms = [
        TOKEN.to_owned(),
        secret.api_header(ForgeKind::Github),
        secret.git_header(ForgeKind::Github),
    ];
    for r in &replies {
        for f in &forms {
            let core = f.split_whitespace().last().unwrap();
            assert!(!r.contains(core), "a reply carries the token: {r}");
        }
    }
    // Nor does the viewed-marks file.
    assert!(!fs::read_to_string(viewed.file()).unwrap().contains(TOKEN));
}
