//! Source host tests over real sockets: the identity handshake against a
//! hand-rolled server (good proof, wrong proof, an impostor that never sees
//! the token, a chunked reply), and the whole lifecycle against the example
//! source shipped in `desktop/sources/fixture` (launch with a fresh port and
//! token, identity, manifest, the trust gate, polling, a crash that keeps
//! the data, a restart with a new port and token).
//!
//! The fixture is a Node script; the end-to-end test skips itself (and says
//! so) when `node` is not on PATH, so the rest of the suite still runs.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::sources::client::{SourceClient, SourceError};
use app_lib::sources::identity::{decode_token, new_token_hex, source_proof, ADDR_ENV, TOKEN_ENV};
use app_lib::sources::manifest::{parse_manifest, Endpoint};
use app_lib::sources::store::SourceStore;
use app_lib::sources::{ExitOutcome, OutputTail, SourceStatus, Sources, SourcesEmitter};
use serde_json::{json, Value};

// ---- a tiny source server for the handshake tests ------------------------------------

/// What the fake server saw: every request line and whether any request
/// carried an Authorization header (the one thing an impostor must never see).
#[derive(Default)]
struct Seen {
    requests: Vec<String>,
    saw_token: bool,
}

/// How the fake answers the identity route.
#[derive(Clone, Copy)]
enum Identity {
    /// The right proof for the token it was given.
    Honest,
    /// A proof computed from another token (the port was taken by a program
    /// that does not know the token).
    Impostor,
    /// Not a source at all: 404 on everything.
    NotASource,
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            return Some(String::from_utf8_lossy(&raw[..pos]).into_owned());
        }
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
    }
}

fn reply(stream: &mut TcpStream, status: u16, body: &str) {
    let _ = stream.write_all(
        format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes(),
    );
}

/// Start the fake on an ephemeral port. `chunked` answers the manifest with
/// chunked framing instead of a content length.
fn fake_source(token_hex: &str, identity: Identity, chunked: bool) -> (String, Arc<Mutex<Seen>>) {
    fake_source_on(
        TcpListener::bind("127.0.0.1:0").unwrap(),
        token_hex,
        identity,
        chunked,
    )
}

/// [`fake_source`] on a listener already bound (a launched source's own
/// address, bound late as a slow build would).
fn fake_source_on(
    listener: TcpListener,
    token_hex: &str,
    identity: Identity,
    chunked: bool,
) -> (String, Arc<Mutex<Seen>>) {
    let addr = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let token = decode_token(token_hex).unwrap();
    let other = decode_token(&"ee".repeat(32)).unwrap();
    let addr_for_proof = addr.clone();
    let seen_thread = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let token = token.clone();
            let other = other.clone();
            let addr = addr_for_proof.clone();
            let seen = seen_thread.clone();
            std::thread::spawn(move || {
                while let Some(head) = read_request(&mut stream) {
                    let line = head.lines().next().unwrap_or("").to_owned();
                    let authorized = head
                        .lines()
                        .any(|l| l.to_ascii_lowercase().starts_with("authorization:"));
                    {
                        let mut s = seen.lock().unwrap();
                        s.requests.push(line.clone());
                        s.saw_token |= authorized;
                    }
                    let path = line.split(' ').nth(1).unwrap_or("");
                    if let Some(challenge) = path.strip_prefix("/chappa/v1/identity?challenge=") {
                        match identity {
                            Identity::Honest => reply(
                                &mut stream,
                                200,
                                &json!({"proof": source_proof(&token, challenge, &addr)})
                                    .to_string(),
                            ),
                            Identity::Impostor => reply(
                                &mut stream,
                                200,
                                &json!({"proof": source_proof(&other, challenge, &addr)})
                                    .to_string(),
                            ),
                            Identity::NotASource => reply(&mut stream, 404, "{}"),
                        }
                        continue;
                    }
                    if !authorized {
                        reply(
                            &mut stream,
                            401,
                            r#"{"kind":"unauthorized","message":"A bearer token is required"}"#,
                        );
                        continue;
                    }
                    if path == "/chappa/v1/manifest" {
                        let body = json!({
                            "contract": 1,
                            "source": {"id": "fake", "label": "Fake", "version": "0"},
                            "views": {"work": {"list": "/w", "pollSeconds": 15}},
                            "linkHosts": ["example.test"]
                        })
                        .to_string();
                        if chunked {
                            let mut out =
                                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
                            for piece in body.as_bytes().chunks(13) {
                                out.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
                                out.extend_from_slice(piece);
                                out.extend_from_slice(b"\r\n");
                            }
                            out.extend_from_slice(b"0\r\n\r\n");
                            let _ = stream.write_all(&out);
                        } else {
                            reply(&mut stream, 200, &body);
                        }
                        continue;
                    }
                    if path == "/w" {
                        reply(
                            &mut stream,
                            200,
                            r#"{"freshness":{"asOf":null},"items":[{"key":"ABC-1","title":"t","status":null}]}"#,
                        );
                        continue;
                    }
                    reply(&mut stream, 404, r#"{"kind":"not-found","message":"no"}"#);
                }
            });
        }
    });
    (addr, seen)
}

#[test]
fn an_honest_source_passes_the_handshake_and_then_gets_the_token() {
    let token = new_token_hex().unwrap();
    let (addr, seen) = fake_source(&token, Identity::Honest, false);
    let mut client = SourceClient::new(&addr, &token).unwrap();
    client.verify().expect("the proof verifies");
    assert!(
        !seen.lock().unwrap().saw_token,
        "nothing token-bearing before the proof"
    );
    let manifest = client.manifest().unwrap();
    assert_eq!(manifest["source"]["id"], "fake");
    let seen = seen.lock().unwrap();
    assert!(seen.saw_token);
    assert!(
        seen.requests[0].starts_with("GET /chappa/v1/identity?challenge="),
        "{:?}",
        seen.requests
    );
    assert_eq!(seen.requests[1], "GET /chappa/v1/manifest HTTP/1.1");
    assert_eq!(
        seen.requests.len(),
        2,
        "one keep-alive connection, no reconnect"
    );
}

#[test]
fn an_impostor_on_the_port_never_sees_the_token() {
    let token = new_token_hex().unwrap();
    for identity in [Identity::Impostor, Identity::NotASource] {
        let (addr, seen) = fake_source(&token, identity, false);
        let mut client = SourceClient::new(&addr, &token).unwrap();
        let err = client.verify().unwrap_err();
        assert!(matches!(err, SourceError::Untrusted(_)), "{err}");
        // A fetch after a failed handshake tries the handshake again and
        // fails the same way; still no token.
        let err = client.manifest().unwrap_err();
        assert!(matches!(err, SourceError::Untrusted(_)), "{err}");
        let seen = seen.lock().unwrap();
        assert!(
            !seen.saw_token,
            "the token went out to an impostor: {:?}",
            seen.requests
        );
        assert!(
            seen.requests
                .iter()
                .all(|r| r.contains("/chappa/v1/identity?challenge=")),
            "{:?}",
            seen.requests
        );
    }
}

#[test]
fn a_chunked_manifest_is_decoded() {
    let token = new_token_hex().unwrap();
    let (addr, _) = fake_source(&token, Identity::Honest, true);
    let mut client = SourceClient::new(&addr, &token).unwrap();
    let value = client.manifest().unwrap();
    let manifest = parse_manifest(&value).unwrap();
    assert_eq!(manifest.id, "fake");
    assert_eq!(manifest.views["work"].list.path(), "/w");
    // And the keep-alive connection is still good for the view.
    let work = client.get(&manifest.views["work"].list).unwrap();
    assert_eq!(work["items"][0]["key"], "ABC-1");
}

#[test]
fn the_client_refuses_non_loopback_addresses_and_bad_tokens_before_connecting() {
    let token = new_token_hex().unwrap();
    assert!(SourceClient::new("10.0.0.5:5000", &token)
        .err()
        .unwrap()
        .contains("loopback"));
    assert!(SourceClient::new("localhost:5000", &token).is_err());
    assert!(SourceClient::new("127.0.0.1:5000", "nope")
        .err()
        .unwrap()
        .contains("hex"));
    // Nothing listening is Unreachable, not Untrusted: the source may still
    // be starting.
    let (_held, port) = refusing_port();
    let mut client = SourceClient::new(&format!("127.0.0.1:{port}"), &token).unwrap();
    let err = client.verify().unwrap_err();
    assert!(matches!(err, SourceError::Unreachable(_)), "{err}");
}

#[test]
fn only_paths_the_manifest_named_can_be_requested() {
    // `Endpoint` has no public constructor: the manifest is the only way to
    // name a path, and a manifest naming a foreign host is refused whole.
    let value = json!({
        "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
        "views": {"work": {"list": "http://10.0.0.5/steal"}}
    });
    assert!(parse_manifest(&value).is_err());
    assert_eq!(Endpoint::manifest().path(), "/chappa/v1/manifest");
}

// ---- the real fixture, end to end ----------------------------------------------------

struct Collector(Mutex<Vec<Value>>);

impl SourcesEmitter for Collector {
    fn emit(&self, payload: Value) {
        self.0.lock().unwrap().push(payload);
    }
}

fn fixture_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../sources/fixture/index.mjs")
}

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn spawn_fixture(addr: &str, token: &str) -> Child {
    Command::new("node")
        .arg(fixture_script())
        .env(ADDR_ENV, addr)
        .env(TOKEN_ENV, token)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the fixture source")
}

/// A child that is killed when the test ends, pass or fail.
struct Reaper(Option<Child>);

impl Drop for Reaper {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A loopback port that refuses connections for as long as the returned
/// socket lives: bound, so no other program (another test's server, or a
/// client handed the port as its own end) can take it, but not listening.
/// A port merely bound and released can be reused before the test connects.
fn refusing_port() -> (socket2::Socket, u16) {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    let any: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    socket.bind(&any.into()).unwrap();
    let port = socket.local_addr().unwrap().as_socket().unwrap().port();
    (socket, port)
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

#[test]
fn the_fixture_source_is_launched_proved_trusted_polled_and_survives_a_restart() {
    if !node_available() {
        eprintln!("skipping: `node` is not on PATH, the fixture source cannot run");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let events = Arc::new(Collector(Mutex::new(Vec::new())));
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        events.clone(),
    );

    // Launch: a fresh port and token, handed to the process in its env.
    let launch = sources
        .prepare_launch(7, &project, "fixture-source", false)
        .unwrap();
    assert!(launch.addr.starts_with("127.0.0.1:"));
    assert_eq!(launch.token.len(), 64);
    let mut child = Reaper(Some(spawn_fixture(&launch.addr, &launch.token)));
    sources.launched(&project, "fixture-source", 1);

    let source_id = {
        let listing = sources.listing();
        assert_eq!(listing.sources.len(), 1);
        assert_eq!(listing.sources[0].status, SourceStatus::Starting);
        listing.sources[0].id.clone()
    };

    // Identity + manifest → the trust gate, and nothing polled meanwhile.
    let trust = wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview).then(|| s.trust.clone().unwrap())
    });
    assert_eq!(trust.id, "fixture");
    assert_eq!(trust.link_hosts, ["dev.example.test", "registry.example"]);
    assert_eq!(trust.roots, ["/srv/example"]);
    assert_eq!(trust.views, ["attention", "environment", "prs", "work"]);
    std::thread::sleep(Duration::from_millis(300));
    let s = &sources.listing().sources[0];
    assert!(
        s.views.iter().all(|v| !v.has_payload),
        "an untrusted source is polled for nothing"
    );
    assert_eq!(s.label, "Fixture");
    assert_eq!(
        s.views.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(),
        ["attention", "environment", "prs", "work", "workflows"]
    );

    // A stale hash is refused; the shown hash is accepted.
    assert!(sources
        .trust_answer(&source_id, true, "0".repeat(64).as_str())
        .is_err());
    sources
        .trust_answer(&source_id, false, &trust.hash)
        .unwrap();
    assert_eq!(
        sources.listing().sources[0].status,
        SourceStatus::NeedsReview
    );
    sources.trust_answer(&source_id, true, &trust.hash).unwrap();

    // Every view (and the workflows list) is fetched and cached raw.
    wait_for("every view polled", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::Up && s.views.iter().all(|v| v.has_payload)).then_some(())
    });
    let work = sources.view(&source_id, "work").unwrap();
    assert_eq!(work.payload.as_ref().unwrap()["items"][0]["key"], "ABC-1");
    assert!(work.freshness.as_of.is_some());
    assert!(work.freshness.errors.is_empty());
    let workflows = sources.view(&source_id, "workflows").unwrap();
    assert!(workflows.payload.unwrap().is_object());
    assert!(
        sources.view(&source_id, "panel").is_err(),
        "an endpoint the manifest did not list as a view is not cached"
    );
    assert!(events
        .0
        .lock()
        .unwrap()
        .iter()
        .any(|e| e["event"] == "view" && e["view"] == "work"));

    // Crash: the process dies; the source is down, the data stays.
    child.0.as_mut().unwrap().kill().unwrap();
    let _ = child.0.as_mut().unwrap().wait();
    sources.process_gone(&project, "fixture-source", "exited with code 1");
    let s = &sources.listing().sources[0];
    assert_eq!(s.status, SourceStatus::Down);
    assert!(s
        .last_error
        .as_deref()
        .unwrap()
        .contains("exited with code 1"));
    assert!(
        s.views.iter().all(|v| v.has_payload),
        "payloads survive the crash"
    );
    assert_eq!(
        sources.view(&source_id, "work").unwrap().payload.unwrap()["items"][0]["key"],
        "ABC-1"
    );

    // Restart: a NEW port and token, identity proved again, trust already on
    // record for the same manifest, so polling resumes without a prompt.
    let relaunch = sources
        .prepare_launch(7, &project, "fixture-source", false)
        .unwrap();
    assert_ne!(relaunch.addr, launch.addr);
    assert_ne!(relaunch.token, launch.token);
    let _child = Reaper(Some(spawn_fixture(&relaunch.addr, &relaunch.token)));
    sources.launched(&project, "fixture-source", 2);
    assert_eq!(
        sources.listing().sources[0].id,
        source_id,
        "the same source, not a second entry"
    );
    wait_for(
        "up again after the restart",
        Duration::from_secs(20),
        || {
            let s = &sources.listing().sources[0];
            (s.status == SourceStatus::Up && s.trusted).then_some(())
        },
    );
    assert_eq!(sources.listing().sources.len(), 1);

    // The trust record persisted next to the attached list.
    let store = SourceStore::new(dir.path().join("sources.json"));
    assert!(store.is_trusted(
        &SourceStore::launched_key(&project, "fixture-source"),
        &trust.hash
    ));
    sources.shutdown();
}

#[test]
fn a_launched_source_that_never_answers_is_down_with_a_reason_and_its_restart_gets_a_new_port() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p");
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );
    let launch = sources.prepare_launch(1, &project, "dead", false).unwrap();
    sources.launched(&project, "dead", 9);
    // Nothing binds the port; the process row then dies.
    sources.process_gone(&project, "dead", "exited with code 2");
    let s = &sources.listing().sources[0];
    assert_eq!(s.status, SourceStatus::Down);
    assert_eq!(
        s.label, "dead",
        "no manifest yet: the command name stands in"
    );
    assert!(s.trust.is_none());
    assert!(matches!(
        s.origin,
        app_lib::sources::OriginDto::Launched {
            project_id: Some(1),
            ..
        }
    ));
    let again = sources.prepare_launch(1, &project, "dead", false).unwrap();
    assert_ne!(again.token, launch.token);
    assert_eq!(sources.listing().sources.len(), 1);
    sources.shutdown();
}

#[test]
fn attaching_needs_a_loopback_address_and_a_real_token_file() {
    let dir = tempfile::tempdir().unwrap();
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );
    let token_file = dir.path().join("token");
    std::fs::write(&token_file, new_token_hex().unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(sources
        .attach("10.0.0.5:7000", &token_file)
        .unwrap_err()
        .contains("loopback"));
    assert!(sources
        .attach("127.0.0.1:7000", &dir.path().join("missing"))
        .is_err());
    // A loopback address nothing listens on attaches fine and reads "down"
    // with the reason; the worker keeps retrying until detached.
    let (_held, port) = refusing_port();
    sources
        .attach(&format!("127.0.0.1:{port}"), &token_file)
        .unwrap();
    let id = wait_for("down", Duration::from_secs(10), || {
        let listing = sources.listing();
        let s = listing.sources.first()?;
        (s.status == SourceStatus::Down).then(|| s.id.clone())
    });
    let s = &sources.listing().sources[0];
    let error = s.last_error.as_deref().unwrap();
    assert!(error.contains("not reachable"), "{error}");
    assert!(matches!(
        s.origin,
        app_lib::sources::OriginDto::Attached { .. }
    ));
    assert_eq!(
        SourceStore::new(dir.path().join("sources.json"))
            .attached()
            .len(),
        1,
        "persisted"
    );
    sources.detach(&id).unwrap();
    assert!(sources.listing().sources.is_empty());
    assert!(SourceStore::new(dir.path().join("sources.json"))
        .attached()
        .is_empty());
    sources.shutdown();
}

#[test]
fn hidden_views_are_remembered_and_only_real_views_qualify() {
    let dir = tempfile::tempdir().unwrap();
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );
    sources.set_view_hidden("prs", true).unwrap();
    assert!(sources.set_view_hidden("workflows", true).is_err());
    assert_eq!(sources.listing().hidden_views, ["prs"]);
    sources.set_view_hidden("prs", false).unwrap();
    assert!(sources.listing().hidden_views.is_empty());
}

/// Copy the fixture source (and the shared helpers it imports) under
/// `root`, so a test can edit its script. Answers the copied script.
fn copied_fixture(root: &Path) -> PathBuf {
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
    copy(&sources.join("fixture"), &root.join("fixture"));
    copy(&sources.join("lib"), &root.join("lib"));
    root.join("fixture").join("index.mjs")
}

/// Launch the source as the app does: fresh address and token, what it
/// runs read just before it spawns, then the spawn.
fn launch_script(sources: &Sources, project: &Path, script: &Path, term: u32) -> Reaper {
    let launch = sources
        .prepare_launch(7, project, "fixture-source", false)
        .unwrap();
    let words = vec!["node".to_owned(), script.display().to_string()];
    // What it runs is read as the app reads it; the process itself is
    // started plainly (these tests are about what the trust covers, and the
    // fixture here imports a helper from outside the project, which the
    // guarded launch would refuse; see the source_guard tests for that).
    sources.set_launch_content(
        project,
        "fixture-source",
        app_lib::sources::LaunchContent::read(
            project,
            project,
            &app_lib::sources::SourceCommand::argv(&words, &[]),
        )
        .unwrap(),
    );
    let child = Command::new("node")
        .arg(script)
        .env(ADDR_ENV, &launch.addr)
        .env(TOKEN_ENV, &launch.token)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the fixture source");
    sources.launched(project, "fixture-source", term);
    Reaper(Some(child))
}

fn stop(sources: &Sources, project: &Path, mut child: Reaper) {
    if let Some(mut c) = child.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    sources.process_gone(project, "fixture-source", "stopped by the test");
}

/// A launched source is trusted with what it runs: its program and every
/// file of its script's folder. Relaunched unchanged it comes back up
/// without asking; relaunched after one comment was appended to its script
/// it waits for review, the dialog naming the script first with the line it
/// gained, and it is no longer restarted on its watched files.
#[test]
fn a_source_whose_script_changed_since_trusted_relaunches_into_review() {
    if !node_available() {
        eprintln!("skipping: `node` is not on PATH, the fixture source cannot run");
        return;
    }
    stack_core::gate_store::install_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let script = copied_fixture(&dir.path().join("src"));
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );
    let review = |sources: &Sources| {
        wait_for("needs review", Duration::from_secs(20), || {
            let s = &sources.listing().sources[0];
            (s.status == SourceStatus::NeedsReview)
                .then(|| (s.id.clone(), s.trust.clone().unwrap()))
        })
    };
    let up = |sources: &Sources| {
        wait_for("up and trusted", Duration::from_secs(20), || {
            let s = &sources.listing().sources[0];
            (s.status == SourceStatus::Up && s.trusted).then_some(())
        })
    };

    let child = launch_script(&sources, &project, &script, 1);
    let (id, trust) = review(&sources);
    let listed = trust.content_text();
    assert!(listed.contains("covered by content"), "{listed}");
    assert!(
        listed.contains("index.mjs") && listed.contains("program "),
        "{listed}"
    );
    assert!(!listed.contains("node_modules"), "{listed}");
    // The fixture lies outside the project, and so does the helper it
    // imports: named as leading out, not covered.
    assert!(
        listed.contains("imports ../lib/identity.mjs (leads outside the folder: not covered)"),
        "{listed}"
    );
    assert!(!sources.is_content_trusted(&project, "fixture-source"));
    sources.trust_answer(&id, true, &trust.hash).unwrap();
    up(&sources);
    assert!(sources.is_content_trusted(&project, "fixture-source"));

    // Unchanged: the relaunch is the trusted source.
    stop(&sources, &project, child);
    let child = launch_script(&sources, &project, &script, 2);
    up(&sources);

    // One comment appended to its script: the relaunch asks again.
    stop(&sources, &project, child);
    let mut text = std::fs::read_to_string(&script).unwrap();
    text.push_str("// one more line\n");
    std::fs::write(&script, &text).unwrap();
    let _child = launch_script(&sources, &project, &script, 3);
    let (_, again) = review(&sources);
    assert_ne!(again.hash, trust.hash);
    assert_eq!(again.files[0].what, "The files it runs");
    assert_eq!(again.files[0].changes.len(), 1, "{:?}", again.files);
    assert!(
        again.files[0].changes[0]
            .text
            .ends_with("index.mjs: changed (+1 −0 lines)"),
        "{:?}",
        again.files
    );
    assert!(!sources.is_content_trusted(&project, "fixture-source"));
    let s = &sources.listing().sources[0];
    assert!(!s.trusted);
    assert!(s.views.iter().all(|v| v.has_payload), "old data kept");
    sources.shutdown();
}

/// The helpers a source's script imports from outside its own folder, but
/// inside the project, are part of what it runs: relaunched unchanged it
/// stays trusted; relaunched after a line was appended to the shared helper
/// (the fixture's `../lib/identity.mjs`) it waits for review, the dialog
/// naming the helper first.
#[test]
fn a_source_whose_imported_helper_changed_since_trusted_relaunches_into_review() {
    if !node_available() {
        eprintln!("skipping: `node` is not on PATH, the fixture source cannot run");
        return;
    }
    stack_core::gate_store::install_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let script = copied_fixture(&project.join("sources"));
    let helper = project.join("sources").join("lib").join("identity.mjs");
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );
    let review = |sources: &Sources| {
        wait_for("needs review", Duration::from_secs(20), || {
            let s = &sources.listing().sources[0];
            (s.status == SourceStatus::NeedsReview)
                .then(|| (s.id.clone(), s.trust.clone().unwrap()))
        })
    };
    let up = |sources: &Sources| {
        wait_for("up and trusted", Duration::from_secs(20), || {
            let s = &sources.listing().sources[0];
            (s.status == SourceStatus::Up && s.trusted).then_some(())
        })
    };

    let child = launch_script(&sources, &project, &script, 1);
    let (id, trust) = review(&sources);
    let listed = trust.content_text();
    assert!(listed.contains("identity.mjs"), "{listed}");
    assert!(!listed.contains("not covered"), "{listed}");
    sources.trust_answer(&id, true, &trust.hash).unwrap();
    up(&sources);

    // Unchanged: the relaunch is the trusted source.
    stop(&sources, &project, child);
    let child = launch_script(&sources, &project, &script, 2);
    up(&sources);

    // One comment appended to the shared helper: the relaunch asks again.
    stop(&sources, &project, child);
    let mut text = std::fs::read_to_string(&helper).unwrap();
    text.push_str("// one more line\n");
    std::fs::write(&helper, &text).unwrap();
    let _child = launch_script(&sources, &project, &script, 3);
    let (_, again) = review(&sources);
    assert_ne!(again.hash, trust.hash);
    // The changed file comes first, with the lines it gained.
    assert_eq!(
        again.files[0].what, "The files it runs",
        "{:?}",
        again.files
    );
    assert!(
        again.files[0].changes[0]
            .text
            .ends_with("identity.mjs: changed (+1 −0 lines)"),
        "{:?}",
        again.files
    );
    assert!(!sources.is_content_trusted(&project, "fixture-source"));
    sources.shutdown();
}

/// What it runs is trusted as it was read at launch: when its files move
/// on before the answer, nothing is trusted.
#[test]
fn a_source_whose_files_changed_after_launch_cannot_be_trusted_until_relaunched() {
    if !node_available() {
        eprintln!("skipping: `node` is not on PATH, the fixture source cannot run");
        return;
    }
    stack_core::gate_store::install_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let script = copied_fixture(&dir.path().join("src"));
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );
    let _child = launch_script(&sources, &project, &script, 1);
    let (id, trust) = wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview).then(|| (s.id.clone(), s.trust.clone().unwrap()))
    });
    std::fs::write(script.with_file_name("extra.mjs"), "export {}\n").unwrap();
    let err = sources.trust_answer(&id, true, &trust.hash).unwrap_err();
    assert!(err.contains("changed after it was launched"), "{err}");
    assert!(!sources.listing().sources[0].trusted);
    sources.shutdown();
}

fn started_sources(dir: &Path) -> Sources {
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );
    sources
}

/// A build-and-run source (a `cargo run` still compiling) does not listen
/// for a while: as long as its process runs it stays starting, with how
/// long it has been waiting, and is proved as soon as it answers.
#[test]
fn a_launched_source_that_answers_late_keeps_starting_until_it_does() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p");
    let sources = started_sources(dir.path());
    sources.set_ready_timeout(Duration::from_secs(120));
    let launch = sources.prepare_launch(1, &project, "slow", false).unwrap();
    sources.launched(&project, "slow", 3);
    // Still compiling: nothing listens yet.
    std::thread::sleep(Duration::from_secs(3));
    let s = &sources.listing().sources[0];
    assert_eq!(s.status, SourceStatus::Starting);
    assert!(s.last_error.is_none(), "{:?}", s.last_error);
    let since = s.waiting_since_ms.expect("how long it has been starting");
    assert!(since <= term_core::actor::epoch_ms() - 2_500);
    // The build finishes and the source listens on its own address.
    let listener = TcpListener::bind(&launch.addr).unwrap();
    let _fake = fake_source_on(listener, &launch.token, Identity::Honest, false);
    wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview).then_some(())
    });
    assert!(sources.listing().sources[0].waiting_since_ms.is_none());
    sources.shutdown();
}

/// The negative control of the long wait: a process that keeps running
/// without ever answering is reported down once the bound passes, with a
/// reason that says so.
#[test]
fn a_running_source_that_never_answers_is_down_once_the_bound_passes() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p");
    let sources = started_sources(dir.path());
    sources.set_ready_timeout(Duration::from_secs(1));
    sources
        .prepare_launch(1, &project, "silent", false)
        .unwrap();
    sources.launched(&project, "silent", 4);
    let error = wait_for("down", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::Down).then(|| s.last_error.clone().unwrap_or_default())
    });
    assert!(
        error.contains("kept running but did not answer the identity check"),
        "{error}"
    );
    assert!(error.contains("within 1 s"), "{error}");
    assert!(sources.listing().sources[0].waiting_since_ms.is_none());
    sources.shutdown();
}

/// A source whose process exits while it is starting is down at once, long
/// bound or not, and the wait does not bring it back.
#[test]
fn a_source_whose_process_exits_while_starting_is_down_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p");
    let sources = started_sources(dir.path());
    sources
        .prepare_launch(1, &project, "crashes", false)
        .unwrap();
    sources.launched(&project, "crashes", 5);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(sources.listing().sources[0].status, SourceStatus::Starting);
    let before = Instant::now();
    sources.process_gone(&project, "crashes", "exited with code 101");
    let s = &sources.listing().sources[0];
    assert_eq!(s.status, SourceStatus::Down);
    assert!(before.elapsed() < Duration::from_secs(1));
    assert!(s
        .last_error
        .as_deref()
        .unwrap()
        .contains("exited with code 101"));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(sources.listing().sources[0].status, SourceStatus::Down);
    sources.shutdown();
}

// ---- a source that exits before it answers ----------------------------------------

/// Run a helper that writes to its error output and exits with code 3 at
/// once, as a source that cannot start does; its exit code and the tail of
/// what it wrote (its error output, else its normal output).
fn run_failing_helper() -> (Option<i32>, OutputTail) {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "echo listen EADDRINUSE 1>&2 & exit 3"]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", "echo 'listen EADDRINUSE' >&2; exit 3"]);
        c
    };
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run the helper");
    let mut tail = OutputTail::new();
    tail.push_bytes(if out.stderr.is_empty() {
        &out.stdout
    } else {
        &out.stderr
    });
    (out.status.code(), tail)
}

#[test]
fn a_source_that_exits_before_answering_says_so_at_once_and_is_retried_once() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p");
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );

    // First start: the helper exits at once; the identity wait ends now,
    // not after its window, and the caller is told to start it once more.
    let started = Instant::now();
    sources.prepare_launch(1, &project, "early", false).unwrap();
    sources.launched(&project, "early", 1);
    let (code, tail) = run_failing_helper();
    assert_eq!(code, Some(3));
    let outcome = sources.process_exited(&project, "early", code, &tail, true);
    assert_eq!(outcome, ExitOutcome::Retry);
    let s = &sources.listing().sources[0];
    assert_eq!(s.status, SourceStatus::Starting, "starting once more");
    let text = s.last_error.clone().unwrap();
    assert!(
        text.contains("exited with code 3 before answering the identity check"),
        "{text}"
    );
    assert!(text.contains("starting it once more"), "{text}");
    assert!(text.contains("listen EADDRINUSE"), "{text}");
    assert!(started.elapsed() < Duration::from_secs(20));

    // The one more start keeps the error up while it runs...
    sources.prepare_launch(1, &project, "early", false).unwrap();
    assert_eq!(
        sources.listing().sources[0].last_error.as_deref(),
        Some(text.as_str())
    );
    sources.launched(&project, "early", 2);
    // ...and a second failed start is final, and says it was retried.
    let (code, tail) = run_failing_helper();
    let outcome = sources.process_exited(&project, "early", code, &tail, true);
    assert_eq!(outcome, ExitOutcome::Down);
    let s = &sources.listing().sources[0];
    assert_eq!(s.status, SourceStatus::Down);
    let text = s.last_error.clone().unwrap();
    assert!(text.contains("retried once"), "{text}");
    assert!(text.contains("listen EADDRINUSE"), "{text}");

    // The worker of that launch ended: nothing replaces the error with the
    // identity-wait one meanwhile.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        sources.listing().sources[0].last_error.as_deref(),
        Some(text.as_str())
    );

    // A start the person asks for is a fresh one: it is retried again.
    sources.prepare_launch(1, &project, "early", false).unwrap();
    assert!(sources.listing().sources[0].last_error.is_none());
    sources.launched(&project, "early", 3);
    let (code, tail) = run_failing_helper();
    assert_eq!(
        sources.process_exited(&project, "early", code, &tail, true),
        ExitOutcome::Retry
    );
    // Unless the caller cannot retry (the command restarts itself).
    sources.prepare_launch(1, &project, "early", false).unwrap();
    sources.process_gone(&project, "early", "was stopped");
    sources.prepare_launch(1, &project, "early", false).unwrap();
    sources.launched(&project, "early", 4);
    let (code, tail) = run_failing_helper();
    assert_eq!(
        sources.process_exited(&project, "early", code, &tail, false),
        ExitOutcome::Down
    );
    sources.shutdown();
}

#[test]
fn sources_prepared_back_to_back_get_different_ports() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("p");
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Collector(Mutex::new(Vec::new()))),
    );
    let mut addrs: Vec<String> = (0..24)
        .map(|i| {
            sources
                .prepare_launch(1, &project, &format!("s{i}"), false)
                .unwrap()
                .addr
        })
        .collect();
    addrs.sort();
    addrs.dedup();
    assert_eq!(addrs.len(), 24, "no port handed out twice");
    sources.shutdown();
}
