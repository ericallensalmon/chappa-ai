//! A stack job's private feed on the app's side: the broker decides each
//! request as the job's requester, the token is added here and never comes
//! back, the feed's own links point at the feed again, and nothing but
//! reads of the job's own feeds goes through.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use broker::engine::{Actor, Baselines, Broker, Decision, KeyGate, ProjectBaseline};
use broker::feed::Feeds;
use broker::policy::parse_section;
use broker::secrets::{account, MemoryStore, SecretStore};
use stack_core::gate_store::GateStore;

const TOKEN: &str = "feed-token-0123456789-SECRET";

/// The gate is off: the window's confirmation is the approval.
struct Gate;

impl KeyGate for Gate {
    fn gate_off(&self) -> bool {
        true
    }
    fn approve_call(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn approve_loosening(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn loosening_granted(&self, _: &str) -> bool {
        true
    }
    fn window_minutes(&self) -> Option<u32> {
        None
    }
}

struct Projects(Vec<ProjectBaseline>);

impl Baselines for Projects {
    fn project(&self, id: u32) -> Option<ProjectBaseline> {
        self.0.iter().find(|b| b.id == id).cloned()
    }
    fn all(&self) -> Vec<ProjectBaseline> {
        self.0.clone()
    }
}

/// What the upstream saw: one line per request, with its headers.
type Seen = Arc<Mutex<Vec<String>>>;

/// A loopback feed: `/feed/index.json` names its own URLs, `/feed/pkg.nupkg`
/// is binary (and, to test the redaction, echoes the token), `/feed/moved`
/// redirects inside the feed.
fn upstream() -> (String, Seen) {
    let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}/feed", s.server_addr().to_ip().unwrap());
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let (b, log) = (base.clone(), seen.clone());
    std::thread::spawn(move || {
        for r in s.incoming_requests() {
            let mut line = format!("{} {}", r.method(), r.url());
            for h in r.headers() {
                line.push_str(&format!(" | {}: {}", h.field, h.value));
            }
            log.lock().unwrap().push(line);
            let header = |k: &str, v: &str| tiny_http::Header::from_bytes(k, v).unwrap();
            let resp = match r.url() {
                "/feed/index.json" => tiny_http::Response::from_string(format!(
                    "{{\"resources\":[{{\"@id\":\"{b}/flat/\"}}],\"echo\":\"{TOKEN}\"}}"
                ))
                .with_header(header("Content-Type", "application/json")),
                "/feed/pkg.nupkg" => {
                    let mut body = vec![0u8, 1, 2, 255];
                    body.extend_from_slice(TOKEN.as_bytes());
                    body.extend_from_slice(&[9, 9]);
                    tiny_http::Response::from_data(body)
                        .with_header(header("Content-Type", "application/octet-stream"))
                }
                "/feed/moved" => tiny_http::Response::from_string("")
                    .with_status_code(302)
                    .with_header(header("Location", &format!("{b}/pkg.nupkg"))),
                _ => tiny_http::Response::from_string("no").with_status_code(404),
            };
            let _ = r.respond(resp);
        }
    });
    (base, seen)
}

struct Fx {
    _dir: tempfile::TempDir,
    broker: Arc<Broker>,
    seen: Seen,
}

fn fx(rules: &str) -> Fx {
    let (base, seen) = upstream();
    let dir = tempfile::tempdir().unwrap();
    let yaml = format!("services: {{ corp: {{ http: {{ base: '{base}' }}, rules: {rules} }} }}");
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yaml).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets
        .set(
            &account("corp", &broker::http::origin_of(&base).unwrap()),
            TOKEN,
        )
        .unwrap();
    let broker = Arc::new(Broker::new(
        Arc::new(Gate),
        Arc::new(Projects(vec![ProjectBaseline {
            id: 1,
            name: "p".into(),
            services: parse_section(&v).unwrap(),
            problem: None,
        }])),
        secrets,
        GateStore::new(dir.path().join("gate")).app(),
        dir.path().join("broker"),
    ));
    Fx {
        _dir: dir,
        broker,
        seen,
    }
}

fn requester() -> Actor {
    Actor {
        kind: "agent",
        label: "agent 7 (builder), stack job j1".into(),
        process_id: Some(7),
        project: Some(1),
    }
}

/// Send `request` to the feeds as a job would; the whole reply and the
/// line the job's log gets.
fn ask(f: &Fx, request: &str) -> (Vec<u8>, String) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let broker = f.broker.clone();
    let server = std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let feeds = Feeds {
            broker: &broker,
            actor: requester(),
            names: vec!["corp".into()],
            public: "http://chappa-gateway:3129".into(),
            reason: Some("stack job j1".into()),
            poll: Duration::from_millis(50),
        };
        feeds.serve(&mut c).unwrap()
    });
    let mut c = TcpStream::connect(addr).unwrap();
    c.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    c.read_to_end(&mut out).unwrap();
    (out, server.join().unwrap())
}

fn get(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: chappa-gateway:3129\r\nAccept: application/json\r\nAuthorization: Bearer from-the-job\r\nCookie: a=b\r\n\r\n")
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// The token goes to the feed in the service's header, added on the app's
/// side; what the job sent as credentials is dropped; the reply has the
/// token removed and the feed's own URLs pointing at the feed's address
/// inside the job.
#[test]
fn a_feed_request_gets_the_token_added_app_side_and_never_back() {
    let f = fx("[ { allow: 'GET /*' } ]");
    let (out, line) = ask(&f, &get("/corp/index.json"));
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(
        text.contains("\"@id\":\"http://chappa-gateway:3129/corp/flat/\""),
        "{text}"
    );
    assert!(!text.contains(TOKEN), "{text}");
    assert!(text.contains(broker::http::REDACTED));
    assert!(line.contains("GET corp /feed/index.json: 200"), "{line}");
    let seen = f.seen.lock().unwrap().join("\n");
    assert!(
        seen.contains(&format!("Authorization: Bearer {TOKEN}")),
        "{seen}"
    );
    assert!(!seen.contains("from-the-job"), "{seen}");
    assert!(!seen.contains("Cookie"), "{seen}");
    assert!(seen.contains("Accept: application/json"), "{seen}");
    // A binary file streams through, its token replaced too.
    let (out, _) = ask(&f, &get("/corp/pkg.nupkg"));
    assert!(contains(&out, "application/octet-stream"));
    assert!(!contains(&out, TOKEN));
    assert!(contains(&out, broker::http::REDACTED));
    assert!(out.ends_with(&[9, 9]));
    // A redirect inside the feed comes back through the feed, not followed.
    let (out, _) = ask(&f, &get("/corp/moved"));
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(text.starts_with("HTTP/1.1 302"), "{text}");
    assert!(
        text.contains("Location: http://chappa-gateway:3129/corp/pkg.nupkg"),
        "{text}"
    );
}

/// A job's feeds are read only and its own: a write, another feed or a
/// path that names none is refused before anything reaches the service.
#[test]
fn a_job_reads_only_its_own_feeds() {
    let f = fx("[ { allow: '* /*' } ]");
    for (req, status) in [
        (
            "POST /corp/api/v2/package HTTP/1.1\r\nContent-Length: 0\r\n\r\n".to_owned(),
            "405",
        ),
        (
            "PUT /corp/x HTTP/1.1\r\nContent-Length: 0\r\n\r\n".to_owned(),
            "405",
        ),
        ("DELETE /corp/x HTTP/1.1\r\n\r\n".to_owned(), "405"),
        (get("/other/index.json"), "404"),
        (get("/"), "404"),
    ] {
        let (out, _) = ask(&f, &req);
        let text = String::from_utf8_lossy(&out).into_owned();
        assert!(
            text.starts_with(&format!("HTTP/1.1 {status}")),
            "{req}: {text}"
        );
    }
    assert!(f.seen.lock().unwrap().is_empty(), "the service was reached");
    // Negative control: a read of its own feed goes through.
    let (out, _) = ask(&f, &get("/corp/index.json"));
    assert!(contains(&out, "HTTP/1.1 200"));
    assert_eq!(f.seen.lock().unwrap().len(), 1);
}

/// A gated read waits in the person's list as asked by the job's
/// requester; the connection is held, and the person's answer is the
/// reply. A denied rule refuses at once.
#[test]
fn a_gated_feed_call_waits_for_the_person_as_the_jobs_requester() {
    let f = fx("[ { gate: 'GET /*' } ]");
    let broker = f.broker.clone();
    // The person denies the first, approves the second.
    let decider = std::thread::spawn(move || {
        for decision in [Decision::Deny, Decision::Once] {
            let id = loop {
                if let Some(p) = broker.pending().first() {
                    let json = serde_json::to_string(p).unwrap();
                    assert!(json.contains("agent 7 (builder), stack job j1"), "{json}");
                    assert!(json.contains("stack job j1"), "{json}");
                    break p.id.clone();
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            broker.decide(&id, decision, None, true).unwrap();
        }
    });
    let (out, _) = ask(&f, &get("/corp/index.json"));
    assert!(
        contains(&out, "HTTP/1.1 403"),
        "{}",
        String::from_utf8_lossy(&out)
    );
    assert!(f.seen.lock().unwrap().is_empty());
    let (out, _) = ask(&f, &get("/corp/index.json"));
    assert!(
        contains(&out, "HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&out)
    );
    decider.join().unwrap();
    let denied = fx("[ { deny: 'GET /*' } ]");
    let (out, _) = ask(&denied, &get("/corp/index.json"));
    assert!(contains(&out, "HTTP/1.1 403"));
    assert!(denied.seen.lock().unwrap().is_empty());
}
