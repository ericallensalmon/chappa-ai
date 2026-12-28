//! A launched source's declared broker services, from the launch's side:
//! the source is given the app's link and a secret of this launch's own,
//! never a service's token or address; the link knows the secret only for
//! that launch, and sends nothing for a source the person has not trusted.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use app_lib::sources::broker_link::{ADDR_ENV, SECRET_ENV};
use app_lib::sources::store::SourceStore;
use app_lib::sources::{SourceCommand, Sources, SourcesEmitter};
use broker::engine::{Baselines, Broker, KeyGate, ProjectBaseline};
use broker::policy::parse_section;
use broker::secrets::{account, MemoryStore, SecretStore};
use serde_json::Value;
use stack_core::gate_store::GateStore;
use term_core::pty::PtySpec;

const TOKEN: &str = "service-token-0123456789-SECRET";
const BASE: &str = "https://forge.example.test/git";

struct Quiet(Mutex<Vec<Value>>);

impl SourcesEmitter for Quiet {
    fn emit(&self, payload: Value) {
        self.0.lock().unwrap().push(payload);
    }
}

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

/// The app's broker for this test process: project 1 declares the service
/// `forge`, whose token is set.
fn install_broker() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    let dir = DIR.get_or_init(|| tempfile::tempdir().unwrap());
    if app_lib::broker_app::installed().is_some() {
        return;
    }
    let yaml = format!("services: {{ forge: {{ http: {{ base: '{BASE}', auth: token }}, rules: [ {{ allow: 'GET /*' }} ] }} }}");
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yaml).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets
        .set(
            &account("forge", &broker::http::origin_of(BASE).unwrap()),
            TOKEN,
        )
        .unwrap();
    let broker = Broker::new(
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
    );
    let _ = app_lib::broker_app::install(Arc::new(broker));
}

fn started(config: &Path) -> Sources {
    let sources = Sources::default();
    sources.init_with(
        SourceStore::new(config.join("sources.json")),
        Arc::new(Quiet(Mutex::new(Vec::new()))),
    );
    sources
}

/// A project with a plain source script.
fn project(dir: &Path) -> (std::path::PathBuf, Vec<String>) {
    let project = dir.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let script = project.join("src").join("index.mjs");
    std::fs::write(&script, "console.log('source');\n").unwrap();
    let words = vec!["node".to_owned(), script.to_string_lossy().into_owned()];
    (project, words)
}

/// The launch the app would make of the source `name` with `needs`.
fn launch(
    sources: &Sources,
    project: &Path,
    name: &str,
    words: &[String],
    needs: &[&str],
) -> PtySpec {
    sources.prepare_launch(1, project, name, false).unwrap();
    let mut spec = PtySpec {
        command: words[0].clone(),
        args: words[1..].to_vec(),
        cwd: Some(project.to_path_buf()),
        env: Vec::new(),
        cols: 80,
        rows: 24,
        handoff: None,
        run_as: None,
    };
    sources
        .guard_launch(
            project,
            name,
            project,
            &SourceCommand::argv(words, needs),
            &mut spec,
        )
        .unwrap();
    spec
}

fn env_of<'a>(spec: &'a PtySpec, name: &str) -> Option<&'a str> {
    spec.env
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// One request to the link at `addr`; the whole reply.
fn over_link(addr: &str, path: &str, secret: &str) -> String {
    let mut c = TcpStream::connect(addr).unwrap();
    c.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {secret}\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).unwrap();
    out
}

/// What the source's process starts with: the link's address and this
/// launch's secret, and neither the service's token nor its address (it
/// asks the link for that). The secret names this source, with the services
/// it declares, and nothing goes out for it until the person trusts it.
#[test]
fn a_source_that_declares_a_service_gets_the_link_and_a_launch_secret_never_the_token() {
    install_broker();
    let dir = tempfile::tempdir().unwrap();
    let (project, words) = project(dir.path());
    let sources = started(&dir.path().join("config"));
    let spec = launch(
        &sources,
        &project,
        "forge-source",
        &words,
        &["service:forge"],
    );
    let addr = env_of(&spec, ADDR_ENV)
        .expect("the link's address")
        .to_owned();
    let secret = env_of(&spec, SECRET_ENV).expect("a link secret").to_owned();
    assert!(addr.starts_with("127.0.0.1:"), "{addr}");
    assert_eq!(secret.len(), 64);
    let everything = format!("{:?} {:?} {:?}", spec.command, spec.args, spec.env);
    assert!(!everything.contains(TOKEN), "{everything}");
    assert!(!everything.contains("forge.example.test"), "{everything}");

    let caller = sources
        .link_caller(&secret)
        .expect("the secret names the source");
    assert_eq!(caller.services, ["forge"]);
    assert_eq!(caller.actor.kind, "source");
    assert_eq!(caller.actor.project, Some(1));
    assert!(!caller.trusted);
    assert!(sources.link_caller("not-the-secret").is_none());

    // Over the link: the services list (never the token); a call is refused
    // until the source is trusted; another secret is refused outright.
    let list = over_link(&addr, "/chappa/v1/services", &secret);
    assert!(list.starts_with("HTTP/1.1 200"), "{list}");
    assert!(list.contains(BASE), "{list}");
    assert!(list.contains("\"tokenSet\":true"), "{list}");
    assert!(!list.contains(TOKEN), "{list}");
    let call = over_link(&addr, "/service/forge/api/v1/user", &secret);
    assert!(call.starts_with("HTTP/1.1 403"), "{call}");
    assert!(call.contains("not trusted"), "{call}");
    let other = over_link(&addr, "/chappa/v1/services", "not-the-secret");
    assert!(other.starts_with("HTTP/1.1 401"), "{other}");

    // A relaunch gets a new secret; the old one names nothing.
    let again = launch(
        &sources,
        &project,
        "forge-source",
        &words,
        &["service:forge"],
    );
    let fresh = env_of(&again, SECRET_ENV).unwrap().to_owned();
    assert_ne!(fresh, secret);
    assert!(sources.link_caller(&secret).is_none());
    assert!(sources.link_caller(&fresh).is_some());
    sources.shutdown();
}

/// A source that declares no service gets no link and no secret.
#[test]
fn a_source_without_a_service_need_gets_no_link() {
    install_broker();
    let dir = tempfile::tempdir().unwrap();
    let (project, words) = project(dir.path());
    let sources = started(&dir.path().join("config"));
    let spec = launch(&sources, &project, "plain-source", &words, &[]);
    assert!(env_of(&spec, ADDR_ENV).is_none());
    assert!(env_of(&spec, SECRET_ENV).is_none());
    sources.shutdown();
}
