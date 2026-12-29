//! A service acting as a GitHub App, against a loopback stand-in for
//! GitHub's API: the key is imported only with the person's approval and
//! never shown, each call carries an installation token for the repository
//! it names (kept until shortly before it expires), and the token never
//! comes back, never reaches the audit log and never stays in the CLI's
//! profile.

use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use broker::call::Call;
use broker::engine::{Actor, Answer, Baselines, Broker, KeyGate, ProjectBaseline, Request};
use broker::policy::parse_section;
use broker::secrets::{MemoryStore, SecretStore};
use ring::signature::{RsaKeyPair, UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
use serde_json::{json, Value};
use stack_core::gate_store::GateStore;

const TOUCH: &str = "touch-required:{}";
const APP_ID: u64 = 42;

fn hex(text: &str) -> Vec<u8> {
    let h: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
        .collect()
}

fn key_a() -> Vec<u8> {
    hex(include_str!("fixtures/test-app-a.der.hex"))
}

fn key_b() -> Vec<u8> {
    hex(include_str!("fixtures/test-app-b.der.hex"))
}

/// The key as GitHub's `.pem` download holds it (the label is put together
/// here so this file never holds a key-shaped block).
fn pem(der: &[u8]) -> String {
    let label = concat!("RSA PRIVATE", " KEY");
    let b64 = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// The person's gate: every credential change and loosening answers "touch
/// required" until the person approves (`touch`), unless it is off.
#[derive(Default)]
struct Gate {
    off: bool,
    touched: Mutex<bool>,
    asked: Mutex<Vec<String>>,
}

impl Gate {
    fn touch(&self) {
        *self.touched.lock().unwrap() = true;
    }
    fn step(&self, what: &str) -> Result<(), String> {
        self.asked.lock().unwrap().push(what.to_owned());
        if self.off || std::mem::take(&mut *self.touched.lock().unwrap()) {
            Ok(())
        } else {
            Err(TOUCH.to_owned())
        }
    }
}

impl KeyGate for Gate {
    fn gate_off(&self) -> bool {
        self.off
    }
    fn approve_call(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        self.step("call")
    }
    fn approve_loosening(&self, _: &str, _: &str) -> Result<(), String> {
        self.step("loosen")
    }
    fn loosening_granted(&self, _: &str) -> bool {
        self.off
    }
    fn window_minutes(&self) -> Option<u32> {
        None
    }
    fn approve_credential(&self, _: &str, _: &str, description: &str) -> Result<(), String> {
        self.step(description)
    }
}

/// A gate that predates credential approvals: it does not override the
/// trait's default.
struct OldGate;

impl KeyGate for OldGate {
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

#[derive(Default)]
struct Projects(Mutex<Vec<ProjectBaseline>>);

impl Baselines for Projects {
    fn project(&self, id: u32) -> Option<ProjectBaseline> {
        self.0.lock().unwrap().iter().find(|b| b.id == id).cloned()
    }
    fn all(&self) -> Vec<ProjectBaseline> {
        self.0.lock().unwrap().clone()
    }
}

/// What the stand-in for GitHub saw and handed out.
#[derive(Default)]
struct Seen {
    /// Bodies of token requests, by installation.
    mints: Vec<(u64, Value)>,
    /// Installation look-ups by repository.
    lookups: Vec<String>,
    /// Every token handed out.
    tokens: Vec<String>,
    /// Every signed app request (the JWTs).
    jwts: Vec<String>,
    /// Requests refused for a bad signature.
    unsigned: usize,
}

struct Stub {
    host: String,
    seen: Arc<Mutex<Seen>>,
    /// Seconds a minted token lives.
    lifetime: Arc<Mutex<u64>>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Whether `jwt` is the app's: signed by key A, issued by [`APP_ID`], valid
/// now and for at most ten minutes.
fn app_signed(jwt: &str) -> bool {
    let Some((input, sig)) = jwt.rsplit_once('.') else {
        return false;
    };
    let Ok(sig) = URL_SAFE_NO_PAD.decode(sig) else {
        return false;
    };
    let kp = RsaKeyPair::from_der(&key_a()).unwrap();
    if UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, kp.public().as_ref())
        .verify(input.as_bytes(), &sig)
        .is_err()
    {
        return false;
    }
    let claims: Value = input
        .split('.')
        .nth(1)
        .and_then(|p| URL_SAFE_NO_PAD.decode(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let (iat, exp) = (claims["iat"].as_u64(), claims["exp"].as_u64());
    claims["iss"].as_str() == Some(APP_ID.to_string().as_str())
        && iat
            .zip(exp)
            .is_some_and(|(i, e)| i <= now() && e > now() && e - i <= 600)
}

fn respond(r: tiny_http::Request, status: u16, body: Value) {
    let _ = r.respond(
        tiny_http::Response::from_string(body.to_string())
            .with_status_code(status)
            .with_header(
                tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap(),
            ),
    );
}

/// A stand-in for GitHub's API under `/api/v3`: app `42` (key A),
/// installed on the account `octo` as installation 7.
fn stub() -> Stub {
    let s = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let host = s.server_addr().to_ip().unwrap().to_string();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let lifetime = Arc::new(Mutex::new(3600u64));
    let (seen2, lifetime2) = (seen.clone(), lifetime.clone());
    std::thread::spawn(move || {
        for mut r in s.incoming_requests() {
            let auth = r
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .map(|h| h.value.to_string())
                .unwrap_or_default();
            let mut body = String::new();
            let _ = r.as_reader().read_to_string(&mut body);
            let url = r.url().to_owned();
            let path = url.split('?').next().unwrap_or_default().to_owned();
            let method = r.method().to_string();
            let segs: Vec<&str> = path.trim_start_matches("/api/v3/").split('/').collect();
            let is_app_call = segs[0] == "app" || segs.last() == Some(&"installation");
            if is_app_call {
                let jwt = auth.strip_prefix("Bearer ").unwrap_or_default().to_owned();
                if !app_signed(&jwt) {
                    seen2.lock().unwrap().unsigned += 1;
                    respond(
                        r,
                        401,
                        json!({"message": "A JSON web token could not be decoded"}),
                    );
                    continue;
                }
                seen2.lock().unwrap().jwts.push(jwt);
            }
            match (method.as_str(), segs.as_slice()) {
                ("GET", ["app"]) => respond(
                    r,
                    200,
                    json!({"id": 42, "slug": "test-bot", "name": "Test Bot"}),
                ),
                ("GET", ["app", "installations"]) => {
                    respond(r, 200, json!([{"id": 7, "account": {"login": "octo"}}]))
                }
                ("GET", ["repos", owner, repo, "installation"]) => {
                    seen2
                        .lock()
                        .unwrap()
                        .lookups
                        .push(format!("{owner}/{repo}"));
                    if *owner == "octo" {
                        respond(r, 200, json!({"id": 7, "account": {"login": "octo"}}))
                    } else {
                        respond(r, 404, json!({"message": "Not Found"}))
                    }
                }
                ("POST", ["app", "installations", id, "access_tokens"]) => {
                    if *id != "7" {
                        respond(r, 404, json!({"message": "Not Found"}));
                        continue;
                    }
                    let mut seen = seen2.lock().unwrap();
                    let token = format!("minted-{}-abcdefghij0123456789", seen.tokens.len() + 1);
                    seen.tokens.push(token.clone());
                    seen.mints
                        .push((7, serde_json::from_str(&body).unwrap_or(Value::Null)));
                    let expires = broker::audit::rfc3339(now() + *lifetime2.lock().unwrap());
                    drop(seen);
                    respond(r, 201, json!({"token": token, "expires_at": expires}))
                }
                // Anything else is an API call made with an installation
                // token: echo how it was authenticated.
                _ => respond(r, 200, json!({"path": path, "auth": auth})),
            }
        }
    });
    Stub {
        host,
        seen,
        lifetime,
    }
}

struct Fx {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    gate: Arc<Gate>,
    secrets: Arc<MemoryStore>,
    broker: Broker,
    stub: Stub,
}

/// A project whose service `gh` acts as the app on the stand-in, with
/// `extra` added to its `githubApp:` and `transport` as its transport.
fn fx_with(gate: Gate, app_extra: &str, transport: impl Fn(&Stub) -> String) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("broker");
    let gate = Arc::new(gate);
    let secrets = Arc::new(MemoryStore::default());
    let stub = stub();
    let projects = Arc::new(Projects::default());
    let yaml = format!(
        "services: {{ gh: {{ githubApp: {{ host: '{}' {app_extra} }}, {} }} }}",
        stub.host,
        transport(&stub)
    );
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yaml).unwrap();
    projects.0.lock().unwrap().push(ProjectBaseline {
        id: 1,
        name: "one".into(),
        services: parse_section(&v).unwrap(),
        problem: None,
    });
    let broker = Broker::new(
        gate.clone(),
        projects,
        secrets.clone(),
        GateStore::new(dir.path().join("gate")).app(),
        data.clone(),
    );
    Fx {
        _dir: dir,
        data,
        gate,
        secrets,
        broker,
        stub,
    }
}

/// The API as the transport, with reads of pull requests and the user.
fn http(s: &Stub) -> String {
    format!(
        "http: {{ base: 'http://{}/api/v3' }}, rules: [ {{ allow: 'GET /repos/{{o}}/{{r}}/pulls' }}, {{ allow: 'GET /user' }} ]",
        s.host
    )
}

fn fx() -> Fx {
    fx_with(
        Gate {
            off: true,
            ..Gate::default()
        },
        "",
        http,
    )
}

impl Fx {
    fn import(&self, der: &[u8]) {
        self.broker.set_github_app("gh", APP_ID, &pem(der)).unwrap();
    }

    fn get(&self, path: &str) -> Answer {
        self.call(Call::http("GET", path, None).unwrap())
    }

    fn call(&self, call: Call) -> Answer {
        self.broker.call(Request {
            actor: Actor {
                kind: "agent",
                label: "agent 7".into(),
                process_id: Some(7),
                project: Some(1),
            },
            service: "gh".into(),
            call,
            reason: None,
        })
    }

    fn audit_text(&self) -> String {
        let mut all = String::new();
        if let Ok(rd) = std::fs::read_dir(self.data.join("audit")) {
            for e in rd.flatten() {
                all.push_str(&std::fs::read_to_string(e.path()).unwrap());
            }
        }
        all
    }

    fn tokens(&self) -> Vec<String> {
        self.stub.seen.lock().unwrap().tokens.clone()
    }

    fn mints(&self) -> Vec<(u64, Value)> {
        self.stub.seen.lock().unwrap().mints.clone()
    }
}

fn body(a: Answer) -> Value {
    match a {
        Answer::Ran(r) => serde_json::from_str(r.body.as_deref().unwrap()).unwrap(),
        other => panic!("did not run: {other:?}"),
    }
}

fn failed(a: Answer) -> String {
    match a {
        Answer::Failed { message } => message,
        other => panic!("did not fail: {other:?}"),
    }
}

#[test]
fn an_app_token_is_minted_per_repository_and_kept_until_shortly_before_it_expires() {
    let f = fx();
    f.import(&key_a());
    let b = body(f.get("/repos/octo/site/pulls"));
    // It went as GitHub's own form, and what came back holds no token.
    assert_eq!(b["auth"], "token [token removed]", "{b}");
    assert_eq!(f.tokens().len(), 1);
    assert_eq!(
        f.mints(),
        [(7, json!({"repositories": ["site"]}))],
        "limited to the repository the call names"
    );
    assert_eq!(f.stub.seen.lock().unwrap().lookups, ["octo/site"]);
    // Kept: the next call to the same repository mints nothing.
    body(f.get("/repos/octo/site/pulls"));
    assert_eq!(f.tokens().len(), 1);
    // Another repository gets its own token.
    body(f.get("/repos/octo/docs/pulls"));
    assert_eq!(f.tokens().len(), 2);
    // No repository named, installation found by repository: refused,
    // nothing minted.
    let why = failed(f.get("/user"));
    assert!(why.contains("--repo owner/repo"), "{why}");
    // A repository the app is not installed on.
    let why = failed(f.get("/repos/stranger/x/pulls"));
    assert!(why.contains("not installed on stranger/x"), "{why}");
    assert_eq!(f.tokens().len(), 2);
    // No token anywhere in the audit log, while the service did get them
    // (the negative control of the scan).
    let audit = f.audit_text();
    assert!(audit.contains("/repos/octo/site/pulls"), "{audit}");
    for t in f.tokens() {
        assert!(!audit.contains(&t), "token in the audit log");
    }
    for jwt in &f.stub.seen.lock().unwrap().jwts {
        assert!(!audit.contains(jwt.as_str()));
    }
}

#[test]
fn a_token_close_to_expiry_is_minted_again_and_a_configured_installation_needs_no_lookup() {
    let f = fx_with(
        Gate {
            off: true,
            ..Gate::default()
        },
        ", installation: 7",
        http,
    );
    f.import(&key_a());
    // A token that expires within the refresh margin is not used again.
    *f.stub.lifetime.lock().unwrap() = 200;
    body(f.get("/repos/octo/site/pulls"));
    body(f.get("/repos/octo/site/pulls"));
    assert_eq!(f.tokens().len(), 2, "minted again near its expiry");
    // A long-lived one is (the control).
    *f.stub.lifetime.lock().unwrap() = 3600;
    body(f.get("/repos/octo/site/pulls"));
    body(f.get("/repos/octo/site/pulls"));
    assert_eq!(f.tokens().len(), 3);
    // The configured installation: no look-up, and a call that names no
    // repository gets a token for the whole installation.
    assert!(f.stub.seen.lock().unwrap().lookups.is_empty());
    let b = body(f.get("/user"));
    assert_eq!(b["auth"], "token [token removed]");
    assert_eq!(f.mints().last().unwrap(), &(7, json!({})));
}

#[test]
fn a_key_github_does_not_know_or_an_app_the_file_does_not_name_is_refused_with_what_to_check() {
    let f = fx();
    // The key of another app: GitHub refuses the signed request.
    f.import(&key_b());
    let why = failed(f.get("/repos/octo/site/pulls"));
    assert!(
        why.contains("app id") && why.contains("private key"),
        "{why}"
    );
    assert!(
        !why.contains("eyJ"),
        "no signed request in the message: {why}"
    );
    assert!(f.tokens().is_empty());
    assert!(f.stub.seen.lock().unwrap().unsigned > 0);
    // The right key works (the control).
    f.import(&key_a());
    body(f.get("/repos/octo/site/pulls"));

    // A project file that pins another app refuses the import, and a key
    // imported before the pin is not used.
    let pinned = fx_with(
        Gate {
            off: true,
            ..Gate::default()
        },
        ", appId: 99",
        http,
    );
    let err = pinned
        .broker
        .set_github_app("gh", APP_ID, &pem(&key_a()))
        .unwrap_err();
    assert!(err.contains("names app 99"), "{err}");
    let why = failed(pinned.get("/repos/octo/site/pulls"));
    assert!(why.contains("no GitHub App key"), "{why}");
    // Not a key at all.
    assert!(f
        .broker
        .set_github_app("gh", APP_ID, "ghp_0123456789")
        .is_err());
    assert!(f.broker.set_github_app("gh", 0, &pem(&key_a())).is_err());
}

#[test]
fn importing_replacing_or_removing_an_app_key_needs_the_persons_key_and_it_is_never_shown() {
    let f = fx_with(Gate::default(), "", http);
    let pem_a = pem(&key_a());
    // Without the person's approval nothing is kept.
    assert_eq!(
        f.broker.set_github_app("gh", APP_ID, &pem_a),
        Err(TOUCH.to_owned())
    );
    let account = broker::secrets::app_key_account("gh", &f.stub.host);
    assert!(f.secrets.get_bytes(&account).unwrap().is_none());
    let state = serde_json::to_value(f.broker.state()).unwrap();
    assert_eq!(
        state["services"][0]["githubApp"]["keySet"], false,
        "{state}"
    );
    assert!(failed(f.get("/repos/octo/site/pulls")).contains("no GitHub App key"));
    // With it, the key is kept and used.
    f.gate.touch();
    f.broker.set_github_app("gh", APP_ID, &pem_a).unwrap();
    let asked = f.gate.asked.lock().unwrap().clone();
    assert!(asked.last().unwrap().contains("GitHub App 42"), "{asked:?}");
    body(f.get("/repos/octo/site/pulls"));
    // Settings shows the app and the key's fingerprint, never the key.
    let state = serde_json::to_value(f.broker.state()).unwrap();
    let app = &state["services"][0]["githubApp"];
    assert_eq!(app["keySet"], true, "{state}");
    assert_eq!(app["appId"], 42);
    assert_eq!(app["keyFingerprint"].as_str().unwrap().len(), 16);
    let text = state.to_string();
    let der_b64 = STANDARD.encode(key_a());
    for line in pem_a.lines().skip(1).take(3) {
        assert!(!text.contains(line), "key text in the state");
    }
    assert!(!text.contains(&der_b64[..40]));
    // Replacing needs the key again; so does removing.
    assert_eq!(
        f.broker.set_github_app("gh", APP_ID, &pem(&key_b())),
        Err(TOUCH.to_owned())
    );
    body(f.get("/repos/octo/site/pulls"));
    assert_eq!(f.broker.clear_github_app("gh"), Err(TOUCH.to_owned()));
    body(f.get("/repos/octo/site/pulls"));
    f.gate.touch();
    f.broker.clear_github_app("gh").unwrap();
    assert!(failed(f.get("/repos/octo/site/pulls")).contains("no GitHub App key"));

    // A gate that cannot approve credential changes refuses them.
    let dir = tempfile::tempdir().unwrap();
    let old = Broker::new(
        Arc::new(OldGate),
        Arc::new(Projects(Mutex::new(vec![ProjectBaseline {
            id: 1,
            name: "one".into(),
            services: parse_section(
                &stack_core::yaml::from_str(
                    "services: { gh: { githubApp: {}, cli: { program: gh } } }",
                )
                .unwrap(),
            )
            .unwrap(),
            problem: None,
        }]))),
        Arc::new(MemoryStore::default()),
        GateStore::new(dir.path().join("gate")).app(),
        dir.path().join("broker"),
    );
    assert!(old.set_github_app("gh", APP_ID, &pem_a).is_err());
}

#[test]
fn the_app_test_reports_the_app_and_where_it_is_installed_never_a_token() {
    let f = fx();
    f.import(&key_a());
    let report = f.broker.test_github_app("gh").unwrap();
    assert_eq!(report.app_name.as_deref(), Some("Test Bot"));
    assert_eq!(report.accounts, ["octo"]);
    assert_eq!(report.installation, 7);
    assert_eq!(f.tokens().len(), 1, "the test made a token");
    let shown = serde_json::to_string(&report).unwrap();
    let state = serde_json::to_value(f.broker.state()).unwrap();
    let tested = &state["services"][0]["githubApp"]["tested"];
    assert_eq!(tested["appName"], "Test Bot", "{state}");
    assert_eq!(tested["accounts"], json!(["octo"]));
    for t in f.tokens() {
        assert!(!shown.contains(&t) && !state.to_string().contains(&t));
    }
    // A wrong key fails the test and Settings keeps no success for it.
    let g = fx();
    g.import(&key_b());
    let why = g.broker.test_github_app("gh").unwrap_err();
    assert!(why.contains("app id"), "{why}");
    let state = serde_json::to_value(g.broker.state()).unwrap();
    assert!(
        state["services"][0]["githubApp"].get("tested").is_none(),
        "{state}"
    );
}

#[cfg(unix)]
mod cli {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in for `gh` that prints the token variables it was given.
    fn program(dir: &std::path::Path) -> std::path::PathBuf {
        let p = dir.join("fake-gh");
        std::fs::write(
            &p,
            "#!/bin/sh\nprintf 'GH_TOKEN=%s\\n' \"$GH_TOKEN\"\nprintf 'GH_ENTERPRISE_TOKEN=%s\\n' \"$GH_ENTERPRISE_TOKEN\"\nprintf 'GH_HOST=%s\\n' \"$GH_HOST\"\nprintf 'args=%s\\n' \"$*\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn files_hold(dir: &std::path::Path, needle: &str) -> bool {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return false;
        };
        rd.flatten().any(|e| {
            let p = e.path();
            if p.is_dir() {
                files_hold(&p, needle)
            } else {
                std::fs::read(&p)
                    .map(|b| String::from_utf8_lossy(&b).contains(needle))
                    .unwrap_or(false)
            }
        })
    }

    #[test]
    fn a_cli_call_gets_the_app_token_in_its_environment_only_and_never_back() {
        let bin = tempfile::tempdir().unwrap();
        let gh = program(bin.path());
        let f = fx_with(
            Gate {
                off: true,
                ..Gate::default()
            },
            "",
            |_| {
                format!(
                    "cli: {{ program: '{}', profile_env: [GH_CONFIG_DIR] }}, rules: [ {{ allow: 'pr view *' }}, {{ allow: 'pr list *' }} ]",
                    gh.display()
                )
            },
        );
        f.import(&key_a());
        let ran = match f.call(
            Call::cli(
                ["pr", "view", "3", "--repo", "octo/site"]
                    .map(String::from)
                    .to_vec(),
            )
            .unwrap(),
        ) {
            Answer::Ran(r) => r,
            other => panic!("did not run: {other:?}"),
        };
        let out = ran.stdout.unwrap();
        // An enterprise-style host: the token as GH_ENTERPRISE_TOKEN with the
        // host, removed from what came back.
        assert!(out.contains("GH_ENTERPRISE_TOKEN=[token removed]"), "{out}");
        assert!(out.contains(&format!("GH_HOST={}", f.stub.host)), "{out}");
        assert!(out.contains("GH_TOKEN=\n"), "{out}");
        assert_eq!(f.tokens().len(), 1);
        assert_eq!(f.mints(), [(7, json!({"repositories": ["site"]}))]);
        let token = f.tokens()[0].clone();
        assert!(!out.contains(&token));
        assert!(!f.audit_text().contains(&token));
        assert!(f.audit_text().contains("pr view 3"));
        // Nothing of it stays in the CLI's profile.
        assert!(!files_hold(&f.data.join("profiles"), &token));
        // A call naming no repository is refused before the program runs.
        let why = failed(f.call(Call::cli(["pr", "list"].map(String::from).to_vec()).unwrap()));
        assert!(why.contains("--repo owner/repo"), "{why}");
    }
}
