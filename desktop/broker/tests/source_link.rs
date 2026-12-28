//! A source's calls to the services it declares, on the app's side: only
//! the source holding the launch's secret is answered, only for its
//! declared services and only once it is trusted; the broker decides each
//! call; the token is added here and never comes back; nothing leaves the
//! service's base, and a redirect elsewhere is refused.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use broker::engine::{Actor, Baselines, Broker, KeyGate, ProjectBaseline};
use broker::policy::parse_section;
use broker::secrets::{account, MemoryStore, SecretStore};
use broker::source_link::{Caller, Callers, SourceLink, LINK_HEADER, SERVICES_PATH};
use stack_core::gate_store::GateStore;

const TOKEN: &str = "service-token-0123456789-SECRET";
const SECRET: &str = "the-launchs-own-link-secret";
const PUBLIC: &str = "http://127.0.0.1:4999";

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

/// What the upstream saw: one line per request, with its headers and body.
type Seen = Arc<Mutex<Vec<String>>>;

/// A loopback service under `/git`: `/git/api/v1/user` echoes the token
/// and the request's own Authorization header back (in its body and its
/// paging header), `/git/moved` redirects under the base, `/git/away` to
/// another host, `/git/echo` answers with what was posted.
fn upstream() -> (String, Seen) {
    let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}/git", s.server_addr().to_ip().unwrap());
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let (b, log) = (base.clone(), seen.clone());
    std::thread::spawn(move || {
        for mut r in s.incoming_requests() {
            let mut line = format!("{} {}", r.method(), r.url());
            let mut auth = String::new();
            for h in r.headers() {
                line.push_str(&format!(" | {}: {}", h.field, h.value));
                if h.field.equiv("Authorization") {
                    auth = h.value.to_string();
                }
            }
            let mut body = String::new();
            let _ = r.as_reader().read_to_string(&mut body);
            line.push_str(&format!(" | body: {body}"));
            log.lock().unwrap().push(line);
            let header = |k: &str, v: &str| tiny_http::Header::from_bytes(k, v).unwrap();
            let resp = match r.url() {
                "/git/api/v1/user" => tiny_http::Response::from_string(format!(
                    "{{\"login\":\"me\",\"echo\":\"{TOKEN}\",\"auth\":\"{auth}\",\"html_url\":\"{b}/me\"}}"
                ))
                .with_header(header("Content-Type", "application/json"))
                .with_header(header("X-Total-Count", "7"))
                .with_header(header(
                    "Link",
                    &format!("<{b}/api/v1/user?page=2&t={TOKEN}>; rel=\"next\""),
                )),
                "/git/moved" => tiny_http::Response::from_string("")
                    .with_status_code(302)
                    .with_header(header("Location", &format!("{b}/api/v1/user"))),
                "/git/away" => tiny_http::Response::from_string("")
                    .with_status_code(302)
                    .with_header(header("Location", "https://elsewhere.example.test/x")),
                "/git/echo" => tiny_http::Response::from_string(body)
                    .with_header(header("Content-Type", "application/json")),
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
    base: String,
}

/// A project with the service `corp` (under `rules`, with `auth`) and the
/// service `other`, both on the upstream, each with its token set.
fn fx(rules: &str, auth: &str) -> Fx {
    let (base, seen) = upstream();
    let dir = tempfile::tempdir().unwrap();
    let yaml = format!(
        "services: {{ corp: {{ http: {{ base: '{base}', {auth} }}, rules: {rules} }}, \
         other: {{ http: {{ base: '{base}' }}, rules: [ {{ allow: 'GET /*' }} ] }} }}"
    );
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yaml).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let origin = broker::http::origin_of(&base).unwrap();
    secrets.set(&account("corp", &origin), TOKEN).unwrap();
    secrets.set(&account("other", &origin), TOKEN).unwrap();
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
        base,
    }
}

/// The one source the link knows, by its secret.
struct One {
    trusted: bool,
}

impl Callers for One {
    fn caller(&self, bearer: &str) -> Option<Caller> {
        (bearer == SECRET).then(|| Caller {
            actor: Actor {
                kind: "source",
                label: "source Forge (forge-source)".into(),
                process_id: None,
                project: Some(1),
            },
            services: vec!["corp".into()],
            trusted: self.trusted,
            reason: None,
        })
    }
}

/// Send `request` over the link as a source would; the whole reply and
/// the app's log line.
fn ask_as(f: &Fx, callers: One, request: &str) -> (String, String) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let broker = f.broker.clone();
    let server = std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let link = SourceLink {
            broker: &broker,
            public: PUBLIC.into(),
            poll: Duration::from_millis(50),
        };
        link.serve(&mut c, &callers).unwrap()
    });
    let mut c = TcpStream::connect(addr).unwrap();
    c.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    c.read_to_end(&mut out).unwrap();
    (
        String::from_utf8_lossy(&out).into_owned(),
        server.join().unwrap(),
    )
}

fn ask(f: &Fx, request: &str) -> (String, String) {
    ask_as(f, One { trusted: true }, request)
}

fn get(path: &str, secret: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: application/json\r\nAuthorization: Bearer {secret}\r\nCookie: a=b\r\n\r\n")
}

fn seen(f: &Fx) -> String {
    f.seen.lock().unwrap().join("\n")
}

/// The token goes to the service in its header, added on the app's side;
/// what the source sent as credentials is dropped; the reply, its headers
/// included, has the token removed, and its paging links come through the
/// link again.
#[test]
fn a_source_call_gets_the_token_added_app_side_and_never_back() {
    let f = fx("[ { allow: 'GET /api/v1/*' } ]", "auth: token");
    let (out, line) = ask(&f, &get("/service/corp/api/v1/user", SECRET));
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(!out.contains(TOKEN), "{out}");
    assert!(out.contains(broker::http::REDACTED), "{out}");
    assert!(out.contains("X-Total-Count: 7"), "{out}");
    assert!(
        out.contains(&format!("<{PUBLIC}/service/corp/api/v1/user?page=2")),
        "{out}"
    );
    // Links in the body are the service's own: they open in a browser.
    assert!(
        out.contains(&format!("\"html_url\":\"{}/me\"", f.base)),
        "{out}"
    );
    assert!(line.contains("GET corp /git/api/v1/user: 200"), "{line}");
    let seen = seen(&f);
    assert!(
        seen.contains(&format!("Authorization: token {TOKEN}")),
        "{seen}"
    );
    assert!(!seen.contains(SECRET), "{seen}");
    assert!(!seen.contains("Cookie"), "{seen}");
}

/// A basic header carries the token encoded with the user: an echo of that
/// encoded value is removed too.
#[test]
fn a_basic_credential_echoed_back_is_removed_too() {
    let f = fx("[ { allow: 'GET /api/v1/*' } ]", "auth: basic, user: me");
    let (out, _) = ask(&f, &get("/service/corp/api/v1/user", SECRET));
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    let seen = seen(&f);
    let sent = seen
        .split(" | ")
        .find_map(|h| h.strip_prefix("Authorization: Basic "))
        .expect("a basic header went to the service")
        .to_owned();
    assert!(!out.contains(&sent), "{out}");
    assert!(!out.contains(TOKEN), "{out}");
}

/// Only the launch's secret is answered: no secret, another one, or the
/// service's own token find no source, and nothing reaches the service.
#[test]
fn a_source_link_refuses_a_caller_without_its_secret() {
    let f = fx("[ { allow: 'GET /*' } ]", "auth: token");
    for request in [
        "GET /service/corp/api/v1/user HTTP/1.1\r\nHost: x\r\n\r\n".to_owned(),
        get("/service/corp/api/v1/user", "not-the-secret"),
        get("/service/corp/api/v1/user", TOKEN),
        get(SERVICES_PATH, "not-the-secret"),
    ] {
        let (out, _) = ask(&f, &request);
        assert!(out.starts_with("HTTP/1.1 401"), "{out}");
        assert!(out.contains(&format!("{LINK_HEADER}: refused")), "{out}");
    }
    assert_eq!(seen(&f), "");
}

/// A service the source does not declare is refused, even one its project
/// declares with a token set; nothing reaches the service.
#[test]
fn a_source_link_refuses_a_service_the_source_does_not_declare() {
    let f = fx("[ { allow: 'GET /*' } ]", "auth: token");
    let (out, _) = ask(&f, &get("/service/other/api/v1/user", SECRET));
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    assert!(out.contains("not a service this source declares"), "{out}");
    let (out, _) = ask(&f, &get("/service/nope/x", SECRET));
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    assert_eq!(seen(&f), "");
}

/// Before the person trusts the source as it runs, no call goes out; the
/// list of its services (their base and whether a token is set, never a
/// token) is all it may read.
#[test]
fn a_source_link_sends_nothing_until_the_source_is_trusted() {
    let f = fx("[ { allow: 'GET /*' } ]", "auth: token");
    let (out, _) = ask_as(
        &f,
        One { trusted: false },
        &get("/service/corp/api/v1/user", SECRET),
    );
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    assert!(out.contains("not trusted"), "{out}");
    assert_eq!(seen(&f), "");
    let (out, _) = ask_as(&f, One { trusted: false }, &get(SERVICES_PATH, SECRET));
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    let body: serde_json::Value =
        serde_json::from_str(out.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"services": [{"name": "corp", "base": f.base, "tokenSet": true}]})
    );
    assert!(!out.contains(TOKEN), "{out}");
    assert_eq!(seen(&f), "");
}

/// The service's rules decide: a call they deny is refused and never sent.
#[test]
fn a_source_call_is_decided_by_the_services_rules() {
    let f = fx(
        "[ { allow: 'GET /api/v1/*' }, { deny: 'POST /*' } ]",
        "auth: token",
    );
    let post = format!(
        "POST /service/corp/echo HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {SECRET}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
    );
    let (out, _) = ask(&f, &post);
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    assert_eq!(seen(&f), "");
    // Allowed, a body goes through as sent.
    let f = fx("[ { allow: 'POST /echo' } ]", "auth: token");
    let post = format!(
        "POST /service/corp/echo HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {SECRET}\r\nContent-Type: application/json\r\nContent-Length: 10\r\n\r\n{{\"a\":true}}"
    );
    let (out, _) = ask(&f, &post);
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(out.ends_with("{\"a\":true}"), "{out}");
}

/// A redirect under the service's base comes back pointing at the link;
/// one to another host is refused, and its target is never asked.
#[test]
fn a_redirect_off_the_services_base_is_refused() {
    let f = fx("[ { allow: 'GET /*' } ]", "auth: token");
    let (out, _) = ask(&f, &get("/service/corp/moved", SECRET));
    assert!(out.starts_with("HTTP/1.1 302"), "{out}");
    assert!(
        out.contains(&format!("Location: {PUBLIC}/service/corp/api/v1/user")),
        "{out}"
    );
    let (out, _) = ask(&f, &get("/service/corp/away", SECRET));
    assert!(out.starts_with("HTTP/1.1 502"), "{out}");
    assert!(out.contains("elsewhere.example.test"), "{out}");
    assert!(out.contains("not followed"), "{out}");
    assert!(!out.contains("Location:"), "{out}");
}

/// No request reaches another host or leaves the base's path: an absolute
/// target, a `..` and an empty segment are refused before anything is sent.
#[test]
fn a_source_call_never_reaches_another_host() {
    let f = fx("[ { allow: 'GET /*' } ]", "auth: token");
    for target in [
        "http://elsewhere.example.test/service/corp/x",
        "/service/corp/../../x",
        "/service/corp/%2e%2e/x",
        "/service/corp//elsewhere.example.test/x",
    ] {
        let (out, _) = ask(&f, &get(target, SECRET));
        assert!(
            out.starts_with("HTTP/1.1 404") || out.starts_with("HTTP/1.1 400"),
            "{target}: {out}"
        );
    }
    assert_eq!(seen(&f), "");
}
