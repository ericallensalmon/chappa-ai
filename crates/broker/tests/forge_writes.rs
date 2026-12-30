//! A source's writes to a forge, through the app's link to a broker
//! service: the service's rules decide each one, the broker's audit log
//! records it, and the shipped write rules never let a merge through, even
//! beside a broad allow.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use broker::audit::Query;
use broker::catalog::{FORGEJO_WRITE_RULES, GITHUB_WRITE_RULES};
use broker::engine::{Actor, Baselines, Broker, KeyGate, ProjectBaseline};
use broker::policy::parse_section;
use broker::secrets::{account, MemoryStore, SecretStore};
use broker::source_link::{Caller, Callers, SourceLink};
use stack_core::gate_store::GateStore;

const TOKEN: &str = "forge-token-0123456789-SECRET";
const SECRET: &str = "the-launchs-own-link-secret";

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

/// What the forge saw: one `METHOD path` line per request.
type Seen = Arc<Mutex<Vec<String>>>;

/// A loopback forge under `/git` that answers every request `201 {}`.
fn forge() -> (String, Seen) {
    let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}/git", s.server_addr().to_ip().unwrap());
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for mut r in s.incoming_requests() {
            let mut body = String::new();
            let _ = r.as_reader().read_to_string(&mut body);
            log.lock()
                .unwrap()
                .push(format!("{} {}", r.method(), r.url()));
            let resp = tiny_http::Response::from_string("{\"number\":5}")
                .with_status_code(201)
                .with_header(
                    tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap(),
                );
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

/// A project whose service `forge` (on the loopback forge, its token set)
/// has `rules`, a YAML list in block form.
fn fx(rules: &str) -> Fx {
    let (base, seen) = forge();
    let dir = tempfile::tempdir().unwrap();
    let indented: String = rules.lines().map(|l| format!("      {l}\n")).collect();
    let yaml = format!(
        "services:\n  forge:\n    http: {{ base: '{base}', auth: token }}\n    rules:\n{indented}"
    );
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yaml).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let origin = broker::http::origin_of(&base).unwrap();
    secrets.set(&account("forge", &origin), TOKEN).unwrap();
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

/// The one trusted source the link knows, declaring the service `forge`.
struct One;

impl Callers for One {
    fn caller(&self, bearer: &str) -> Option<Caller> {
        (bearer == SECRET).then(|| Caller {
            actor: Actor {
                kind: "source",
                label: "source Forge (forge-source)".into(),
                process_id: None,
                project: Some(1),
            },
            services: vec!["forge".into()],
            trusted: true,
            reason: None,
        })
    }
}

/// Send `method path` with a JSON body over the link as the source would;
/// the reply's status line.
fn send(f: &Fx, method: &str, path: &str) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let broker = f.broker.clone();
    let server = std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let link = SourceLink {
            broker: &broker,
            public: "http://127.0.0.1:4999".into(),
            poll: Duration::from_millis(50),
        };
        link.serve(&mut c, &One).unwrap()
    });
    let body = "{\"body\":\"hello\"}";
    let request = format!(
        "{method} /service/forge{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {SECRET}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut c = TcpStream::connect(addr).unwrap();
    c.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    c.read_to_end(&mut out).unwrap();
    server.join().unwrap();
    let out = String::from_utf8_lossy(&out).into_owned();
    out.lines().next().unwrap_or("").to_owned()
}

fn seen(f: &Fx) -> Vec<String> {
    f.seen.lock().unwrap().clone()
}

fn audit(f: &Fx) -> Vec<broker::audit::Entry> {
    f.broker.audit_log(&Query::default())
}

const READS_ONLY: &str = "- allow: GET /repos/{owner}/{repo}/pulls/{id:number}";

#[test]
fn with_the_allowing_rule_removed_a_forge_write_is_refused_by_the_broker() {
    let comment = "/repos/o/r/issues/7/comments";
    let f = fx(READS_ONLY);
    let status = send(&f, "POST", comment);
    assert!(status.starts_with("HTTP/1.1 403"), "{status}");
    assert!(seen(&f).is_empty(), "nothing reached the forge");
    // Negative control: with the write rules the same call is made, and
    // the audit log holds it, as the source's.
    let f = fx(GITHUB_WRITE_RULES);
    let status = send(&f, "POST", comment);
    assert!(status.starts_with("HTTP/1.1 201"), "{status}");
    assert_eq!(seen(&f), [format!("POST /git{comment}")]);
    let entries = audit(&f);
    let entry = entries
        .iter()
        .find(|e| e.call.contains("/issues/7/comments"))
        .unwrap_or_else(|| panic!("no audit entry: {entries:?}"));
    assert_eq!(entry.service, "forge");
    assert_eq!(entry.outcome, "allowed");
    assert!(entry.actor.contains("source Forge"), "{}", entry.actor);
}

#[test]
fn a_merge_call_is_denied_by_rule_even_when_the_source_attempts_it() {
    // A broad allow beside the shipped rules: their deny still wins.
    let f = fx(&format!(
        "{GITHUB_WRITE_RULES}- allow: PUT /*\n- allow: POST /*\n"
    ));
    for (method, path) in [
        ("PUT", "/repos/o/r/pulls/5/merge"),
        ("POST", "/repos/o/r/merges"),
        ("POST", "/repos/o/r/pulls/5/reviews"),
        ("POST", "/graphql"),
    ] {
        let status = send(&f, method, path);
        assert!(
            status.starts_with("HTTP/1.1 403"),
            "{method} {path}: {status}"
        );
    }
    assert!(
        seen(&f).is_empty(),
        "nothing reached the forge: {:?}",
        seen(&f)
    );
    assert!(audit(&f).iter().all(|e| e.outcome == "denied"));
    // The same for a Forgejo service.
    let f = fx(&format!("{FORGEJO_WRITE_RULES}- allow: POST /*\n"));
    let status = send(&f, "POST", "/api/v1/repos/o/r/pulls/5/merge");
    assert!(status.starts_with("HTTP/1.1 403"), "{status}");
    assert!(seen(&f).is_empty());
    // Negative control: what the source does post goes through.
    let status = send(&f, "POST", "/api/v1/repos/o/r/pulls");
    assert!(status.starts_with("HTTP/1.1 201"), "{status}");
}

/// The rules the sources' guide tells a person to give a service are the
/// ones tested here, line for line.
#[test]
fn the_guides_write_rules_are_the_shipped_ones() {
    let guide = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../desktop/sources/README.md"),
    )
    .unwrap()
    .replace("\r\n", "\n");
    for rules in [GITHUB_WRITE_RULES, FORGEJO_WRITE_RULES] {
        for line in rules.lines().filter(|l| l.starts_with("- ")) {
            assert!(
                guide.contains(&format!("        {line}\n")),
                "the guide does not show `{line}`"
            );
        }
    }
}
