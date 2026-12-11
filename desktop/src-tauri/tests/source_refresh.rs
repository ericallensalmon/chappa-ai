//! Refreshing a source now, against a hand-rolled source over real sockets:
//! the manual refresh joins a poll that is running instead of starting a
//! second one, leaves a view whose poll just started alone, polls again
//! once that gap has passed, reaches only the views asked for, and refuses
//! (polling nothing) a source that is unknown, untrusted or not polling.
//! Over the control surface it is the person's: an agent token is refused
//! before anything is polled.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use app_lib::caller::AgentGrant;
use app_lib::control_http::{self, ControlState};
use app_lib::registry::Registry;
use app_lib::sources::identity::{decode_token, source_proof};
use app_lib::sources::store::SourceStore;
use app_lib::sources::{
    RefreshOutcome, RefreshReport, SourceStatus, Sources, SourcesEmitter, MANUAL_REFRESH_GAP,
};
use serde_json::{json, Value};

const COMMAND: &str = "refresh-source";
const PERSON: &str = "the-persons-token-for-source-refresh-tests";

struct Quiet;
impl SourcesEmitter for Quiet {
    fn emit(&self, _: Value) {}
}

/// What the fake saw (fetches per path) and whether it holds its Work
/// answers back (a poll that is still running).
#[derive(Default)]
struct Fake {
    hits: Mutex<BTreeMap<String, u32>>,
    hold: Mutex<bool>,
    released: Condvar,
}

impl Fake {
    fn hits(&self, path: &str) -> u32 {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    fn hold(&self, on: bool) {
        *self.hold.lock().unwrap() = on;
        self.released.notify_all();
    }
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

fn reply(stream: &mut TcpStream, body: &str) {
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
}

/// A source on `addr` that proves itself with `token`, serves Work (`/w`)
/// and PRs (`/p`) on a long poll interval, and counts every fetch.
fn serve_fake(addr: &str, token_hex: &str) -> Arc<Fake> {
    let listener = TcpListener::bind(addr).expect("bind the launch address");
    let token = decode_token(token_hex).unwrap();
    let fake = Arc::new(Fake::default());
    let addr = addr.to_owned();
    let shared = fake.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (token, addr, fake) = (token.clone(), addr.clone(), shared.clone());
            std::thread::spawn(move || {
                while let Some(head) = read_request(&mut stream) {
                    let line = head.lines().next().unwrap_or("").to_owned();
                    let path = line.split(' ').nth(1).unwrap_or("").to_owned();
                    if let Some(challenge) = path.strip_prefix("/chappa/v1/identity?challenge=") {
                        reply(
                            &mut stream,
                            &json!({"proof": source_proof(&token, challenge, &addr)}).to_string(),
                        );
                        continue;
                    }
                    if path == "/chappa/v1/manifest" {
                        reply(
                            &mut stream,
                            &json!({
                                "contract": 1,
                                "source": {"id": "refresh", "label": "Refresh", "version": "0"},
                                "views": {
                                    "work": {"list": "/w", "pollSeconds": 600},
                                    "prs": {"list": "/p", "pollSeconds": 600}
                                }
                            })
                            .to_string(),
                        );
                        continue;
                    }
                    *fake.hits.lock().unwrap().entry(path.clone()).or_default() += 1;
                    if path == "/w" {
                        let mut held = fake.hold.lock().unwrap();
                        while *held {
                            held = fake.released.wait(held).unwrap();
                        }
                    }
                    reply(&mut stream, r#"{"freshness":{"asOf":null},"items":[]}"#);
                }
            });
        }
    });
    fake
}

fn wait_for<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

struct Stage {
    _dir: tempfile::TempDir,
    project: PathBuf,
    sources: Sources,
    fake: Arc<Fake>,
    id: String,
    trust_hash: String,
}

/// A launched source that has proved itself and waits for its review.
fn stage() -> Stage {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(dir.path().join("sources.json")),
        Arc::new(Quiet),
    );
    let launch = sources.prepare_launch(3, &project, COMMAND, false).unwrap();
    let fake = serve_fake(&launch.addr, &launch.token);
    sources.launched(&project, COMMAND, 1);
    let (id, trust_hash) = wait_for("needs review", Duration::from_secs(20), || {
        let s = &sources.listing().sources[0];
        (s.status == SourceStatus::NeedsReview)
            .then(|| (s.id.clone(), s.trust.clone().unwrap().hash))
    });
    Stage {
        _dir: dir,
        project,
        sources,
        fake,
        id,
        trust_hash,
    }
}

impl Stage {
    fn view_refreshing(&self, view: &str) -> bool {
        self.sources.listing().sources[0]
            .views
            .iter()
            .any(|v| v.name == view && v.refreshing)
    }

    fn view_done(&self, view: &str) -> bool {
        self.sources.listing().sources[0]
            .views
            .iter()
            .any(|v| v.name == view && v.has_payload && !v.refreshing)
    }
}

fn outcomes(report: &RefreshReport) -> Vec<(String, RefreshOutcome)> {
    report
        .views
        .iter()
        .map(|v| (v.view.clone(), v.outcome))
        .collect()
}

fn only(view: &str) -> Vec<String> {
    vec![view.to_owned()]
}

#[test]
fn a_manual_refresh_joins_a_running_poll_and_skips_one_that_just_started() {
    let s = stage();
    // Untrusted: refused, nothing fetched.
    let err = s.sources.refresh(Some(&s.id), None).unwrap_err();
    assert!(err.contains("not trusted"), "{err}");
    let err = s
        .sources
        .refresh(Some("0123456789abcdef"), None)
        .unwrap_err();
    assert!(err.starts_with("no source "), "{err}");
    let err = s.sources.refresh(None, None).unwrap_err();
    assert!(err.contains("nothing to refresh"), "{err}");
    assert_eq!(s.fake.hits("/w") + s.fake.hits("/p"), 0);

    // The first poll after trust is held at the source: Work is refreshing.
    s.fake.hold(true);
    s.sources.trust_answer(&s.id, true, &s.trust_hash).unwrap();
    wait_for("work polling", Duration::from_secs(20), || {
        (s.fake.hits("/w") == 1 && s.view_refreshing("work")).then_some(())
    });
    // Asked twice while it runs: joined both times, never queued again.
    for _ in 0..2 {
        let report = s.sources.refresh(Some(&s.id), Some(&only("work"))).unwrap();
        assert_eq!(
            outcomes(&report),
            [("work".to_owned(), RefreshOutcome::Refreshing)]
        );
    }
    let err = s
        .sources
        .refresh(Some(&s.id), Some(&only("environment")))
        .unwrap_err();
    assert!(err.contains("serves no `environment` view"), "{err}");
    s.fake.hold(false);
    wait_for("work answered", Duration::from_secs(20), || {
        (s.view_done("work") && s.view_done("prs")).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        s.fake.hits("/w"),
        1,
        "the joined refreshes fetched nothing more"
    );

    // Its poll started under the gap ago: left alone, nothing fetched.
    let report = s.sources.refresh(Some(&s.id), None).unwrap();
    let mut got = outcomes(&report);
    got.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        got,
        [
            ("prs".to_owned(), RefreshOutcome::JustRefreshed),
            ("work".to_owned(), RefreshOutcome::JustRefreshed)
        ]
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!((s.fake.hits("/w"), s.fake.hits("/p")), (1, 1));

    // Past the gap, the page-level refresh of PRs polls PRs alone, now.
    std::thread::sleep(MANUAL_REFRESH_GAP);
    let report = s.sources.refresh(None, Some(&only("prs"))).unwrap();
    assert_eq!(
        outcomes(&report),
        [("prs".to_owned(), RefreshOutcome::Queued)]
    );
    assert_eq!(report.views[0].source_id, s.id);
    wait_for("prs polled again", Duration::from_secs(10), || {
        (s.fake.hits("/p") == 2 && s.view_done("prs")).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.fake.hits("/w"), 1, "work was not asked for");
}

#[test]
fn a_source_that_is_not_polling_is_refused_and_never_polled() {
    let s = stage();
    s.sources.trust_answer(&s.id, true, &s.trust_hash).unwrap();
    wait_for("first poll", Duration::from_secs(20), || {
        (s.view_done("work") && s.view_done("prs")).then_some(())
    });
    std::thread::sleep(MANUAL_REFRESH_GAP);
    // Its process is gone: no worker polls it, so a refresh is refused.
    s.sources.process_gone(&s.project, COMMAND, "was stopped");
    let before = (s.fake.hits("/w"), s.fake.hits("/p"));
    let err = s.sources.refresh(Some(&s.id), None).unwrap_err();
    assert!(err.contains("not polling now"), "{err}");
    let err = s.sources.refresh(None, None).unwrap_err();
    assert!(err.contains("nothing to refresh"), "{err}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!((s.fake.hits("/w"), s.fake.hits("/p")), before);
}

/// `POST /sources/{source}/refresh` over the real control surface.
fn post_refresh(addr: &str, token: &str, source: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let req = format!(
        "POST /sources/{source}/refresh HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let reply = chappa_ai_mcp::http::read_control_reply(&mut stream).expect("reply");
    (
        reply.status,
        serde_json::from_slice(&reply.body).unwrap_or(Value::Null),
    )
}

#[test]
fn an_agent_token_cannot_refresh_a_source() {
    let s = stage();
    s.sources.trust_answer(&s.id, true, &s.trust_hash).unwrap();
    wait_for("first poll", Duration::from_secs(20), || {
        (s.view_done("work") && s.view_done("prs")).then_some(())
    });
    std::thread::sleep(MANUAL_REFRESH_GAP);
    let registry = Registry::default();
    let state = ControlState {
        registry: registry.clone(),
        sources: s.sources.clone(),
        ..ControlState::default()
    };
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let addr = server.server_addr().to_string();
    std::thread::spawn(move || control_http::serve(server, state, PERSON.to_owned()));
    let agent = registry
        .tokens()
        .mint(AgentGrant {
            process_id: 41,
            project_id: Some(3),
            parent_process_id: None,
            tool: Some(1),
            created_ms: 0,
            boundary: Default::default(),
        })
        .unwrap();

    // The agent is refused, by the route's rule, and nothing is fetched.
    let before = (s.fake.hits("/w"), s.fake.hits("/p"));
    for body in ["", r#"{"view":"work"}"#] {
        let (status, reply) = post_refresh(&addr, &agent, &s.id, body);
        assert_eq!(status, 403, "{reply}");
        assert!(
            reply["error"]
                .as_str()
                .unwrap_or_default()
                .contains("person"),
            "{reply}"
        );
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!((s.fake.hits("/w"), s.fake.hits("/p")), before);

    // The person's token refreshes it; an unknown source is a 404.
    let (status, reply) = post_refresh(&addr, PERSON, &s.id, r#"{"view":"work"}"#);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["views"][0]["outcome"], "queued", "{reply}");
    assert_eq!(reply["views"][0]["sourceId"], s.id.as_str(), "{reply}");
    wait_for(
        "work polled for the person",
        Duration::from_secs(10),
        || (s.fake.hits("/w") == before.0 + 1).then_some(()),
    );
    let (status, reply) = post_refresh(&addr, PERSON, "0123456789abcdef", "");
    assert_eq!(status, 404, "{reply}");
}
