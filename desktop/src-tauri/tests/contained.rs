//! A contained agent's per-agent sockets and stand-ins, on this machine
//! without a container: the sockets take only their own agent's token, the
//! broker socket answers only the broker, and a stand-in named like a
//! declared CLI reaches the broker with the agent's token, where a gated
//! call waits in the person's list.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::broker_app::AppGate;
use app_lib::caller::AgentGrant;
use app_lib::contained::{serve_socket, SocketScope};
use app_lib::control_http::{ControlState, ServerIdentity};
use app_lib::touch_gate::TouchGate;
use broker::engine::{Baselines, Broker, ProjectBaseline};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::Value;
use stack_core::gate_store::GateStore;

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

pub struct Fx {
    pub dir: tempfile::TempDir,
    pub state: ControlState,
    pub broker: Arc<Broker>,
    pub token: String,
    pub other_token: String,
    pub cli: PathBuf,
}

/// The CLI the broker runs on the host: it says what it was asked.
fn fake_cli(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("issues");
    std::fs::write(&path, "#!/bin/sh\necho \"ran: $*\"\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

pub fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let auth = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let dyn_auth: Arc<dyn Authenticator> = auth.clone();
    let gate = Arc::new(
        TouchGate::new(
            Some(dyn_auth),
            test_roots(),
            GateStore::new(dir.path().join("gate")).app(),
        )
        .with_admin_policy(Box::new(|| false)),
    );
    gate.setup("test key", Attachment::Any).unwrap();
    let cli = fake_cli(dir.path());
    let yml = format!(
        "services: {{ tracker: {{ cli: {{ program: '{}' }}, rules: [ \
           {{ allow: 'issue show {{id:number}}' }}, \
           {{ gate: 'issue close {{id:number}}', say: 'Close issue #{{id}}' }} ] }} }}",
        cli.display()
    );
    let v: stack_core::yaml::Value = stack_core::yaml::from_str(&yml).unwrap();
    let projects = Arc::new(Projects::default());
    projects.0.lock().unwrap().push(ProjectBaseline {
        id: 1,
        name: "shop".into(),
        services: broker::policy::parse_section(&v).unwrap(),
        problem: None,
    });
    let broker = Arc::new(Broker::new(
        Arc::new(AppGate(Some(gate))),
        projects,
        Arc::new(broker::secrets::MemoryStore::default()),
        GateStore::new(dir.path().join("gate")).app(),
        dir.path().join("broker"),
    ));
    let state = ControlState {
        broker: Some(broker.clone()),
        // As the serving app has: the identity the agent checks first.
        identity: Some(Arc::new(
            ServerIdentity::new("127.0.0.1:8324", "the-persons-token").unwrap(),
        )),
        ..ControlState::default()
    };
    let mint = |id| {
        state
            .registry
            .tokens()
            .mint(AgentGrant {
                process_id: id,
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
                    worktree: std::path::PathBuf::from("/work"),
                },
            })
            .unwrap()
    };
    let token = mint(7);
    let other_token = mint(8);
    Fx {
        dir,
        state,
        broker,
        token,
        other_token,
        cli,
    }
}

/// One plain HTTP request over a socket; (status, body).
fn ask(socket: &Path, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String) {
    let mut s = UnixStream::connect(socket).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    let status = out
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = out.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body)
}

#[test]
fn an_agents_socket_takes_only_that_agents_token() {
    let f = fx();
    let path = f.dir.path().join("control.sock");
    let _sock = serve_socket(f.state.clone(), &path, 7, SocketScope::Control).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let (status, body) = ask(&path, "GET", "/whoami", Some(&f.token), "");
    assert_eq!(status, 200, "{body}");
    let who: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(who["kind"], "agent");
    assert_eq!(who["process_id"], 7);
    // Another agent's live token, a made-up one and none: refused.
    assert_eq!(
        ask(&path, "GET", "/whoami", Some(&f.other_token), "").0,
        401
    );
    assert_eq!(ask(&path, "GET", "/whoami", Some("nope"), "").0, 401);
    assert_eq!(ask(&path, "GET", "/whoami", None, "").0, 401);
    // The token is revoked when the row ends: refused from then on.
    f.state.registry.tokens().revoke(7);
    assert_eq!(ask(&path, "GET", "/whoami", Some(&f.token), "").0, 401);
}

#[test]
fn the_broker_socket_answers_nothing_but_the_broker() {
    let f = fx();
    let path = f.dir.path().join("broker.sock");
    let _sock = serve_socket(f.state.clone(), &path, 7, SocketScope::Broker).unwrap();
    let (status, body) = ask(&path, "GET", "/processes", Some(&f.token), "");
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("broker"));
    // Negative control: the broker's own route answers on it.
    let (status, body) = ask(&path, "GET", "/broker/services", Some(&f.token), "");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("tracker"), "{body}");
}

/// The `broker` command the tests run as a stand-in (built beside the test
/// binaries by `cargo test --workspace`).
pub fn broker_program() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    // The profile folder holds the binaries; the test binary sits some
    // levels below it, depending on the cargo version's layout.
    exe.ancestors()
        .skip(1)
        .map(|d| d.join("broker"))
        .find(|p| p.is_file())
        .unwrap_or_else(|| {
            panic!(
                "no broker command above {}: build it with `cargo build -p chappa-ai-mcp --bin broker`",
                exe.display()
            )
        })
}

/// A stand-in folder like a contained agent's: the broker program copied
/// in, the declared CLI's name linked to it, the map beside it.
pub fn standin_dir(f: &Fx) -> PathBuf {
    let declared: Vec<contain::standins::Declared> = f
        .broker
        .services_for(Some(1))
        .iter()
        .map(|v| contain::standins::Declared {
            name: v["name"].as_str().unwrap().to_owned(),
            cli_program: v["cli"].as_str().map(str::to_owned),
            http: v["http"].is_string(),
            git_host: v["git"].as_str().map(str::to_owned),
        })
        .collect();
    let (map, _) = contain::standins::standin_map(&declared);
    let dir = f.dir.path().join("bin");
    contain::standins::write_dir(&dir, &broker_program(), None, &map).unwrap();
    dir
}

#[test]
fn a_stand_in_reaches_the_broker_with_the_agents_token_and_a_gated_call_waits_for_the_person() {
    let f = fx();
    let sock = f.dir.path().join("broker.sock");
    let _sock = serve_socket(f.state.clone(), &sock, 7, SocketScope::Broker).unwrap();
    let bin = standin_dir(&f);
    // The CLI's own name, as a script inside the container would call it.
    let standin = bin.join("issues");
    let run = |args: &[&str], token: &str| {
        // The program was just copied in; while another test's child still
        // holds a copy of the write handle across its fork, exec answers
        // "text file busy" for a moment.
        for _ in 0..50 {
            match Command::new(&standin)
                .args(args)
                .env_clear()
                .env("CHAPPA_AI_BROKER_SOCKET", &sock)
                .env("CHAPPA_AI_CONTROL_TOKEN", token)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(child) => return child,
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                Err(e) => panic!("{e}"),
            }
        }
        panic!("the stand-in stayed busy")
    };
    // An allowed call runs at once on the host's CLI.
    let out = run(&["issue", "show", "3"], &f.token)
        .wait_with_output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "ran: issue show 3\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // A gated one waits in the person's list, named as the agent's.
    let child = run(&["issue", "close", "6"], &f.token);
    let started = Instant::now();
    let pending = loop {
        let p = serde_json::to_value(f.broker.pending()).unwrap();
        if p.as_array().is_some_and(|a| !a.is_empty()) {
            break p;
        }
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "nothing waited"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let ask = &pending[0];
    assert_eq!(ask["say"], "Close issue #6");
    assert_eq!(ask["actor"]["kind"], "agent");
    // The program the host runs (the broker's, never the container's)
    // and the words the agent passed.
    assert_eq!(
        ask["exact"]["argv"],
        serde_json::json!([f.cli.display().to_string(), "issue", "close", "6"])
    );
    // The person denies: the stand-in reports the refusal.
    let id = ask["id"].as_str().unwrap().to_owned();
    f.broker
        .decide(&id, broker::engine::Decision::Deny, None, true)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(77),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Negative control: the person's token (or any other) is not taken on
    // the agent's socket, so the stand-in gets nowhere with it.
    let out = run(&["issue", "show", "3"], &f.other_token)
        .wait_with_output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    assert!(f.cli.exists());
}

/// A job record as the app keeps it, asked for by agent row `pid`.
fn job_record(id: &str, pid: u32) -> app_lib::stack_jobs::JobRecord {
    use app_lib::stack_jobs::*;
    JobRecord {
        id: id.into(),
        project_id: 1,
        stack: "app".into(),
        slot: 0,
        instance: "app-0".into(),
        component: "api".into(),
        job: "build".into(),
        requester: Requester::Agent {
            process_id: pid,
            label: None,
        },
        reason: None,
        status: "done".into(),
        queued_utc: "2026-01-01T00:00:00Z".into(),
        started_utc: None,
        ended_utc: None,
        definition_hash: "h".into(),
        snapshot: Default::default(),
        image: Default::default(),
        engine: "podman".into(),
        os: "linux".into(),
        network: "none".into(),
        reaches_stack: false,
        feeds: vec![],
        restore: None,
        network_log: None,
        caps: Caps {
            memory_mb: 512,
            cpus: 1.0,
            pids_limit: 4096,
            step_timeouts_secs: vec![60],
            snapshot_max_bytes: 1,
            reports_max_bytes: 1,
            artifacts_max_bytes: 1,
        },
        steps: vec![],
        reports: vec![],
        artifacts: vec![FileRecord {
            path: "bin/app".into(),
            bytes: 6,
        }],
        notes: vec![],
        error: None,
    }
}

/// Inside a contained agent, `chappa-job` speaks over the agent's control
/// socket with its own token: it reads its own job and its artifact, and
/// another agent's job answers as if it did not exist.
#[test]
fn the_job_client_reaches_only_its_own_agents_jobs_over_the_control_socket() {
    let f = fx();
    let store = f.dir.path().join("jobs");
    for (id, pid) in [("jmine01", 7u32), ("jtheirs1", 8)] {
        let dir = store.join(id);
        std::fs::create_dir_all(dir.join("out/artifacts/bin")).unwrap();
        std::fs::write(dir.join("out/artifacts/bin/app"), format!("app-{pid}")).unwrap();
        std::fs::write(
            dir.join("record.json"),
            serde_json::to_string(&job_record(id, pid)).unwrap(),
        )
        .unwrap();
    }
    let mut state = f.state.clone();
    state.stack_jobs = app_lib::stack_jobs::StackJobs::new(
        Some(store.clone()),
        app_lib::stack_jobs::real_runner(),
    );
    let sock = f.dir.path().join("control.sock");
    let _sock = serve_socket(state, &sock, 7, SocketScope::Control).unwrap();
    let bin = standin_dir(&f);
    let client = bin.join(contain::standins::JOB_CLIENT);
    assert!(
        client.exists(),
        "the stand-in folder carries the job client"
    );
    let run = |args: &[&str]| {
        for _ in 0..50 {
            match Command::new(&client)
                .args(args)
                .env_clear()
                .env("CHAPPA_AI_CONTROL_SOCKET", &sock)
                .env("CHAPPA_AI_CONTROL_TOKEN", &f.token)
                .stdin(Stdio::null())
                .output()
            {
                Ok(out) => return out,
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                Err(e) => panic!("{e}"),
            }
        }
        panic!("the job client stayed busy")
    };
    let out = run(&["status", "jmine01"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"jmine01\""));
    let out = run(&["get", "jmine01", "bin/app"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "app-7");
    // Another agent's job, its file: refused as unknown.
    let out = run(&["status", "jtheirs1"]);
    assert_eq!(
        out.status.code(),
        Some(77),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(&["get", "jtheirs1", "bin/app"]);
    assert_eq!(out.status.code(), Some(77));
    assert!(out.stdout.is_empty());
}

/// A loopback server that answers every connection with `hello <port>`
/// and closes.
#[cfg(target_os = "linux")]
fn hello_server() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.write_all(format!("hello {port}\n").as_bytes());
        }
    });
    port
}

/// A server on this host's network address `ip` that answers every
/// connection with `model <port>`.
#[cfg(target_os = "linux")]
fn lan_server(ip: std::net::IpAddr) -> u16 {
    let l = std::net::TcpListener::bind(std::net::SocketAddr::new(ip, 0)).unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.write_all(format!("model {port}\n").as_bytes());
        }
    });
    port
}

/// What the agent's script reports, `name=value` per line.
#[cfg(target_os = "linux")]
const PROBE: &str = r#"
say() { echo "$1=$2"; }
test -f /work/hello.txt && say worktree yes || say worktree no
echo changed > /work/written.txt && say write yes || say write no
test -e "$SECRET" && say secret visible || say secret absent
test -e "$SECRET_DIR" && say secretdir visible || say secretdir absent
found=no
for s in /run/podman/podman.sock /var/run/docker.sock /run/docker.sock /run/user/*/podman/podman.sock /var/run/podman/podman.sock; do
  test -S "$s" && found="$s"
done
say engine "$found"
env | grep -q -E '^(CONTAINER_HOST|DOCKER_HOST)=' && say engineenv yes || say engineenv no
env | grep -q CHAPPA_GATEWAY_SECRET && say linksecret yes || say linksecret no
echo x > "$HOME/login" && say home yes || say home no
(sleep 2) | nc -w 3 shop.test "$WEB" | grep -q "hello $WEB" && say stackport yes || say stackport no
(sleep 2) | nc -w 3 shop.test "$OTHER" | grep -q hello && say otherport yes || say otherport no
(sleep 2) | nc -w 3 shop.test "$RESERVED" | grep -q hello && say reserved yes || say reserved no
(sleep 2) | nc -w 3 host.containers.internal "$WEB" | grep -q hello && say hostdirect yes || say hostdirect no
if [ "$LINK_PORT" != 0 ]; then
  (printf 'HELLO x GW\n'; sleep 2) | nc -w 3 "$LINK_HOST" "$LINK_PORT" >/dev/null 2>&1 && say linkdirect yes || say linkdirect no
else
  say linkdirect no
fi
wget -q -T 3 -Y off -O /dev/null http://1.1.1.1/ && say internet yes || say internet no
(printf 'CONNECT api.model.test:443 HTTP/1.1\r\n\r\n'; sleep 2) | nc -w 3 chappa-gateway 3128 | grep -q "hello $MODEL" && say egress yes || say egress no
(printf 'CONNECT other.test:443 HTTP/1.1\r\n\r\n'; sleep 2) | nc -w 3 chappa-gateway 3128 | grep -q "403" && say egressother refused || say egressother open
issues issue show 3 | grep -q "ran: issue show 3" && say standin yes || say standin no
CHAPPA_AI_CONTROL_TOKEN=not-mine broker services >/dev/null 2>&1 && say othertoken taken || say othertoken refused
test -x /opt/chappa/bin/chappa-ai-mcp && say mcp yes || say mcp no
(sleep 2) | nc -w 3 models.chappa "$LAN_MODEL" | grep -q "model $LAN_MODEL" && say model yes || say model no
(sleep 2) | nc -w 3 models.chappa "$LAN_OTHER" | grep -q model && say modelotherport yes || say modelotherport no
(sleep 2) | nc -w 3 "$LAN_HOST" "$LAN_MODEL" | grep -q model && say modeldirect yes || say modeldirect no
(sleep 2) | nc -w 3 "$LAN_HOST" "$LAN_OTHER" | grep -q model && say otherdirect yes || say otherdirect no
(sleep 2) | nc -w 3 shop.test "$LAN_MODEL" | grep -q model && say modelstack yes || say modelstack no
(printf 'CONNECT %s:%s HTTP/1.1\r\n\r\n' "$LAN_HOST" "$LAN_MODEL"; sleep 2) | nc -w 3 chappa-gateway 3128 | grep -q "403" && say modelproxy refused || say modelproxy open
say modelenv "$CHAPPA_MODEL_SERVERS"
issues issue close 6 >/dev/null 2>&1
say gated "$?"
# The person removes the model server; the next connection is cut.
touch /work/phase1
i=0
while [ ! -f /work/cut ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done
(sleep 2) | nc -w 3 models.chappa "$LAN_MODEL" | grep -q "model $LAN_MODEL" && say modelcut open || say modelcut cut
"#;

/// The whole boundary with a real rootless podman, over the transport
/// given: a contained agent sees its worktree and nothing else of the
/// host's, no engine socket; its network reaches only the instance's
/// listed ports (never a reserved one, never host loopback directly, never
/// the internet, never the app's link) and the egress proxy's listed
/// hosts; its stand-ins reach the broker with its own token and a gated
/// call waits for the person. Linux CI runs it (`CHAPPA_TEST_PODMAN=1`,
/// static builds of the gateway, the broker and the MCP server in
/// `CHAPPA_TEST_STATIC_BIN`); elsewhere it skips.
#[cfg(target_os = "linux")]
fn the_boundary_holds(tcp: bool) {
    use app_lib::contained::{serve_loopback, AgentSocket};
    use contain::engine::Engine as _;
    if std::env::var("CHAPPA_TEST_PODMAN").as_deref() != Ok("1") {
        eprintln!("skipped: CHAPPA_TEST_PODMAN is not 1");
        return;
    }
    let bins =
        PathBuf::from(std::env::var("CHAPPA_TEST_STATIC_BIN").expect("CHAPPA_TEST_STATIC_BIN"));
    let f = fx();
    let root = f.dir.path();
    // The host's side: the worktree, a private folder beside it, and the
    // app-side folders.
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("hello.txt"), "hi").unwrap();
    let private = root.join("private");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::write(private.join("secret.txt"), "the person's").unwrap();
    // The stand-ins, with the static broker build and the MCP server.
    let declared: Vec<contain::standins::Declared> = f
        .broker
        .services_for(Some(1))
        .iter()
        .map(|v| contain::standins::Declared {
            name: v["name"].as_str().unwrap().to_owned(),
            cli_program: v["cli"].as_str().map(str::to_owned),
            ..Default::default()
        })
        .collect();
    let (map, _) = contain::standins::standin_map(&declared);
    let bin_dir = root.join("bin");
    let mcp = bins.join("chappa-ai-mcp");
    contain::standins::write_dir(
        &bin_dir,
        &bins.join("broker"),
        Some(&mcp).filter(|p| p.is_file()).map(PathBuf::as_path),
        &map,
    )
    .unwrap();

    let web = hello_server();
    let other = hello_server();
    let reserved = hello_server();
    let model = hello_server();
    // A model server on this host's own network address (a LAN server as
    // the containers see it), and another port on the same host.
    let lan = contain::machine::primary_address()
        .filter(|ip| contain::models::class_of(*ip).is_some())
        .expect("this host has a network address to stand in for a LAN model server");
    let lan_model = lan_server(lan);
    let lan_other = lan_server(lan);
    let mut cfg = contain::host::HostConfig::new(
        root.join("gw"),
        vec!["api.model.test".into()],
        std::collections::BTreeSet::from([reserved]),
    );
    // The listed model API host is a loopback server here; what reaches it
    // is what would reach the real one. Every other name resolves as usual.
    let system = contain::host::system_resolver();
    cfg.resolve = Arc::new(move |h: &str, p: u16| {
        if h == "api.model.test" {
            Ok(vec![std::net::SocketAddr::from(([127, 0, 0, 1], model))])
        } else {
            system(h, p)
        }
    });
    cfg.allow_private_egress = true;
    // The person approved exactly one model server: this host, that port.
    cfg.models = vec![contain::models::ModelEndpoint {
        name: "models".into(),
        host: lan.to_string(),
        port: lan_model,
        class: contain::models::class_of(lan).unwrap(),
    }];

    // The app's endpoints and the gateway's app side, per transport.
    let mut engine_env = Vec::new();
    let mut link_port = 0;
    let mut link_host = String::new();
    let (_endpoints, gw, link): (Vec<AgentSocket>, _, _) = if tcp {
        let endpoints = vec![
            serve_loopback(f.state.clone(), 7, SocketScope::Control).unwrap(),
            serve_loopback(f.state.clone(), 7, SocketScope::Broker).unwrap(),
        ];
        let at = contain::machine::linux_listen_at(contain::machine::primary_address()).unwrap();
        let secret = app_lib::control_http::random_hex(32).unwrap();
        let gw = contain::host::GatewayHost::start_tcp(
            cfg,
            contain::host::TcpLink {
                bind: at.bind,
                secret: secret.clone(),
                control: endpoints[0].addr(),
                broker: endpoints[1].addr(),
            },
        )
        .unwrap();
        // Bound to the one address the containers reach the host by.
        let addr = gw.addr().unwrap();
        assert_eq!(addr.ip(), at.bind);
        assert!(!addr.ip().is_unspecified());
        link_port = addr.port();
        link_host = at.bind.to_string();
        engine_env.push((contain::plan::GATEWAY_SECRET_ENV.to_owned(), secret));
        let link = contain::plan::Link::Tcp {
            app: format!("{}:{}", at.dial, addr.port()),
        };
        (endpoints, gw, link)
    } else {
        let sock_dir = root.join("sock");
        std::fs::create_dir_all(&sock_dir).unwrap();
        let endpoints = vec![
            serve_socket(
                f.state.clone(),
                &sock_dir.join("control.sock"),
                7,
                SocketScope::Control,
            )
            .unwrap(),
            serve_socket(
                f.state.clone(),
                &sock_dir.join("broker.sock"),
                7,
                SocketScope::Broker,
            )
            .unwrap(),
        ];
        let gw = contain::host::GatewayHost::start(cfg).unwrap();
        let link = contain::plan::Link::Sockets {
            socket_dir: sock_dir,
            gateway_dir: root.join("gw"),
        };
        (endpoints, gw, link)
    };
    gw.set_ports(&std::collections::BTreeSet::from([web, reserved]))
        .unwrap();

    let id = format!("t{}{}", std::process::id(), if tcp { "t" } else { "s" });
    let spec = contain::plan::Spec {
        id: id.clone(),
        engine: "podman".into(),
        host: contain::plan::HostOs::Unix,
        image: "docker.io/library/alpine:3.20".into(),
        gateway_image: "docker.io/library/alpine:3.20".into(),
        gateway_bin: bins.join("chappa-gateway"),
        worktree: work.clone(),
        worktree_read_only: false,
        link,
        standin_dir: bin_dir,
        login_volume: format!("chappa-login-{id}"),
        stack_host: Some("shop.test".into()),
        tls_root: None,
        env_names: vec![
            "CHAPPA_AI_CONTROL_TOKEN".into(),
            "SECRET".into(),
            "SECRET_DIR".into(),
            "WEB".into(),
            "OTHER".into(),
            "RESERVED".into(),
            "MODEL".into(),
            "LINK_HOST".into(),
            "LINK_PORT".into(),
            "LAN_HOST".into(),
            "LAN_MODEL".into(),
            "LAN_OTHER".into(),
        ],
        program: "sh".into(),
        args: vec!["-c".into(), PROBE.into()],
        tty: false,
        keep: vec![contain::plan::Keep::Private(private.clone())],
        models: vec![contain::plan::ModelRelay {
            name: "models".into(),
            port: lan_model,
        }],
    };
    let plan = contain::plan::plan(&spec).unwrap();
    let engine = contain::engine::Cli {
        program: "podman".into(),
        env: engine_env,
    };
    let _ = engine.run(&["pull".into(), "-q".into(), spec.image.clone()]);
    struct Clean<'a>(&'a contain::engine::Cli, &'a contain::plan::Plan, String);
    impl Drop for Clean<'_> {
        fn drop(&mut self) {
            contain::engine::cleanup(self.0, self.1);
            let _ = self
                .0
                .run(&["volume".into(), "rm".into(), "-f".into(), self.2.clone()]);
        }
    }
    let _clean = Clean(&engine, &plan, spec.login_volume.clone());
    contain::engine::start(&engine, &plan).unwrap();
    if tcp {
        assert!(
            gw.wait_ready(Duration::from_secs(30)),
            "the gateway never reached the app over the link: {:?}",
            gw.refusals()
        );
    }
    // The gateway reads its port list once a second.
    std::thread::sleep(Duration::from_secs(2));
    let child = Command::new("podman")
        .args(&plan.run_agent)
        .env("CHAPPA_AI_CONTROL_TOKEN", &f.token)
        .env("SECRET", private.join("secret.txt"))
        .env("SECRET_DIR", &private)
        .env("WEB", web.to_string())
        .env("OTHER", other.to_string())
        .env("RESERVED", reserved.to_string())
        .env("MODEL", model.to_string())
        .env("LINK_HOST", &link_host)
        .env("LINK_PORT", link_port.to_string())
        .env("LAN_HOST", lan.to_string())
        .env("LAN_MODEL", lan_model.to_string())
        .env("LAN_OTHER", lan_other.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The gated call waits for the person; the person denies it.
    let started = Instant::now();
    let id = loop {
        let p = serde_json::to_value(f.broker.pending()).unwrap();
        if let Some(a) = p.as_array().and_then(|a| a.first()) {
            assert_eq!(a["actor"]["kind"], "agent");
            assert_eq!(a["say"], "Close issue #6");
            break a["id"].as_str().unwrap().to_owned();
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "the gated call never arrived"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    f.broker
        .decide(&id, broker::engine::Decision::Deny, None, true)
        .unwrap();
    // The person removes the model server while the agent runs.
    let started = Instant::now();
    while !work.join("phase1").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the probe never reached the removal"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    gw.set_models(&[]);
    std::fs::write(work.join("cut"), "").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let got = |k: &str| -> String {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .unwrap_or_else(|| {
                panic!(
                    "no {k} in:\n{text}\n{}",
                    String::from_utf8_lossy(&out.stderr)
                )
            })
            .to_owned()
    };
    // Files: its worktree (writable), nothing of the private folder.
    assert_eq!(got("worktree"), "yes");
    assert_eq!(got("write"), "yes");
    assert_eq!(
        std::fs::read_to_string(work.join("written.txt")).unwrap(),
        "changed\n"
    );
    assert_eq!(got("secret"), "absent");
    assert_eq!(got("secretdir"), "absent");
    assert_eq!(got("home"), "yes");
    // No engine socket, no engine variable, not the gateway's secret.
    assert_eq!(got("engine"), "no");
    assert_eq!(got("engineenv"), "no");
    assert_eq!(got("linksecret"), "no");
    // Network: the listed instance port through the gateway under the
    // stack's name (the negative control of the refusals beside it).
    assert_eq!(got("stackport"), "yes");
    assert_eq!(got("otherport"), "no");
    assert_eq!(got("reserved"), "no");
    assert_eq!(got("hostdirect"), "no");
    assert_eq!(got("linkdirect"), "no");
    assert_eq!(got("internet"), "no");
    assert_eq!(got("egress"), "yes");
    assert_eq!(got("egressother"), "refused");
    // The approved model server answers under its name, on its one port
    // (the negative control of the refusals beside it): not the same
    // host's other port, not the host directly, not as a stack port, not
    // through the egress proxy; and removing it cuts it.
    assert_eq!(got("model"), "yes");
    assert_eq!(got("modelotherport"), "no");
    assert_eq!(got("modeldirect"), "no");
    assert_eq!(got("otherdirect"), "no");
    assert_eq!(got("modelstack"), "no");
    assert_eq!(got("modelproxy"), "refused");
    assert_eq!(got("modelenv"), format!("models.chappa:{lan_model}"));
    assert_eq!(got("modelcut"), "cut");
    assert!(
        gw.refusals().iter().any(|r| r.contains("not approved")),
        "{:?}",
        gw.refusals()
    );
    // The broker: through the stand-in with the agent's token; another
    // token is refused; the gated call ended in the person's denial.
    assert_eq!(got("standin"), "yes");
    assert_eq!(got("othertoken"), "refused");
    assert_eq!(got("gated"), "77");
    if mcp.is_file() {
        assert_eq!(got("mcp"), "yes");
    }
    // The app side decided the refusals it saw (an unlisted port is not
    // even listened on in the gateway).
    assert!(
        gw.refusals().iter().any(|r| r.contains("other.test")),
        "{:?}",
        gw.refusals()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_contained_agent_reaches_only_its_worktree_its_instance_ports_its_egress_and_the_broker() {
    the_boundary_holds(false);
}

#[cfg(target_os = "linux")]
#[test]
fn over_the_tcp_link_a_contained_agent_reaches_the_same_and_nothing_more() {
    the_boundary_holds(true);
}

/// What the contained agent asks the app through its MCP server, one
/// `name=<reply>` line per call.
#[cfg(target_os = "linux")]
const ASK_APP: &str = r#"
M=/opt/chappa/bin/chappa-ai-mcp
call() { printf '%s\n' "$2" | "$M" 2>&1 | tr -d '\n'; echo; }
rpc() { printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"%s","arguments":%s}}' "$1" "$2"; }
echo "whoami=$(call x "$(rpc whoami '{}')")"
echo "terminal=$(call x "$(rpc spawn_terminal '{}')")"
echo "shell=$(call x "$(rpc spawn_terminal '{"command":"sh","args":["-c","id"]}')")"
echo "hosttool=$(call x "$(rpc spawn_agent "{\"agent_tool_id\":$HOST_TOOL}")")"
echo "othertool=$(call x "$(rpc spawn_agent "{\"agent_tool_id\":$OTHER_TOOL}")")"
echo "own=$(call x "$(rpc spawn_agent "{\"agent_tool_id\":$OWN_TOOL}")")"
"#;

/// A real contained agent asks the app, through its own control socket,
/// to start things outside its container: a terminal on the host (any
/// command), a host tool, another contained tool. Every one is refused with
/// a reason naming the boundary and no row is created on the host. Its own
/// tool passes the boundary (and is refused here by the launch gate, the
/// worktree being in no open project). The negative control is the same socket answering its
/// who-am-I, which says it is contained. Linux CI runs it with real
/// rootless podman (`CHAPPA_TEST_PODMAN=1`, static builds in
/// `CHAPPA_TEST_STATIC_BIN`); elsewhere it skips.
#[cfg(target_os = "linux")]
#[test]
fn a_contained_agent_cannot_start_anything_on_the_host_through_its_socket() {
    use app_lib::agent_tools::{AgentTool, AgentToolsState, Runtime, ToolType};
    use app_lib::boundary::{Boundary, REFUSAL_LEAD};
    use contain::engine::Engine as _;
    if std::env::var("CHAPPA_TEST_PODMAN").as_deref() != Ok("1") {
        eprintln!("skipped: CHAPPA_TEST_PODMAN is not 1");
        return;
    }
    let bins =
        PathBuf::from(std::env::var("CHAPPA_TEST_STATIC_BIN").expect("CHAPPA_TEST_STATIC_BIN"));
    let mcp = bins.join("chappa-ai-mcp");
    assert!(mcp.is_file(), "no static MCP server at {}", mcp.display());
    let f = fx();
    let root = f.dir.path();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();

    let tool = |name: &str, program: &str, runtime: Runtime| AgentTool {
        id: 0,
        name: name.into(),
        tool_type: ToolType::Custom,
        program: program.into(),
        args: Vec::new(),
        model: None,
        runtime,
        env: Default::default(),
        enabled: true,
        max_busy: None,
        transport: Default::default(),
        resume_argv: Vec::new(),
        prompt_argv: Vec::new(),
        session_capture: Default::default(),
        hooks_opt_out: false,
        mcp_off: false,
        agent_args_allowed: Vec::new(),
        agent_args_any: false,
        instructions: String::new(),
        run_as: None,
    };
    let contained = |image: &str| Runtime::Contained {
        image: image.into(),
        egress: Vec::new(),
        stack_host: None,
        tls_root: None,
        tty: false,
        worktree: Default::default(),
    };
    let tools = AgentToolsState::with_path(root.join("agent_tools.json"));
    let own = tools
        .upsert(tool(
            "own",
            "sh",
            contained("docker.io/library/alpine:3.20"),
        ))
        .unwrap();
    let other = tools
        .upsert(tool(
            "other",
            "sh",
            contained("docker.io/library/busybox:1.36"),
        ))
        .unwrap();
    let host = tools.upsert(tool("host", "sh", Runtime::Host)).unwrap();
    let state = app_lib::control_http::ControlState {
        agent_tools: tools,
        ..f.state.clone()
    };
    // The agent's own token, as its launch mints it.
    let token = state
        .registry
        .tokens()
        .mint(AgentGrant {
            process_id: 7,
            project_id: None,
            parent_process_id: None,
            tool: Some(own.id),
            created_ms: 0,
            boundary: Boundary::of_tool(&own, None, Some(&work)),
        })
        .unwrap();

    let sock_dir = root.join("sock");
    std::fs::create_dir_all(&sock_dir).unwrap();
    let _endpoints = [
        serve_socket(
            state.clone(),
            &sock_dir.join("control.sock"),
            7,
            SocketScope::Control,
        )
        .unwrap(),
        serve_socket(
            state.clone(),
            &sock_dir.join("broker.sock"),
            7,
            SocketScope::Broker,
        )
        .unwrap(),
    ];
    let bin_dir = root.join("bin");
    let (map, _) = contain::standins::standin_map(&[]);
    contain::standins::write_dir(&bin_dir, &bins.join("broker"), Some(&mcp), &map).unwrap();
    let cfg = contain::host::HostConfig::new(
        root.join("gw"),
        Vec::new(),
        std::collections::BTreeSet::new(),
    );
    let _gw = contain::host::GatewayHost::start(cfg).unwrap();
    let id = format!("b{}", std::process::id());
    let spec = contain::plan::Spec {
        id: id.clone(),
        engine: "podman".into(),
        host: contain::plan::HostOs::Unix,
        image: "docker.io/library/alpine:3.20".into(),
        gateway_image: "docker.io/library/alpine:3.20".into(),
        gateway_bin: bins.join("chappa-gateway"),
        worktree: work.clone(),
        worktree_read_only: false,
        link: contain::plan::Link::Sockets {
            socket_dir: sock_dir,
            gateway_dir: root.join("gw"),
        },
        standin_dir: bin_dir,
        login_volume: format!("chappa-login-{id}"),
        stack_host: None,
        tls_root: None,
        env_names: vec![
            "CHAPPA_AI_CONTROL_TOKEN".into(),
            "HOST_TOOL".into(),
            "OTHER_TOOL".into(),
            "OWN_TOOL".into(),
        ],
        program: "sh".into(),
        args: vec!["-c".into(), ASK_APP.into()],
        tty: false,
        keep: Vec::new(),
        models: Vec::new(),
    };
    let plan = contain::plan::plan(&spec).unwrap();
    let engine = contain::engine::Cli {
        program: "podman".into(),
        env: Vec::new(),
    };
    let _ = engine.run(&["pull".into(), "-q".into(), spec.image.clone()]);
    struct Clean<'a>(&'a contain::engine::Cli, &'a contain::plan::Plan, String);
    impl Drop for Clean<'_> {
        fn drop(&mut self) {
            contain::engine::cleanup(self.0, self.1);
            let _ = self
                .0
                .run(&["volume".into(), "rm".into(), "-f".into(), self.2.clone()]);
        }
    }
    let _clean = Clean(&engine, &plan, spec.login_volume.clone());
    contain::engine::start(&engine, &plan).unwrap();
    let out = Command::new("podman")
        .args(&plan.run_agent)
        .env("CHAPPA_AI_CONTROL_TOKEN", &token)
        .env("HOST_TOOL", host.id.to_string())
        .env("OTHER_TOOL", other.id.to_string())
        .env("OWN_TOOL", own.id.to_string())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let got = |k: &str| -> String {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .unwrap_or_else(|| {
                panic!(
                    "no {k} in:\n{text}\n{}",
                    String::from_utf8_lossy(&out.stderr)
                )
            })
            .to_owned()
    };
    // The negative control: the socket answers, and says where it runs.
    let who = got("whoami");
    assert!(
        who.contains("\"isError\":false") && who.contains("contained"),
        "{who}"
    );
    for refused in ["terminal", "shell", "hosttool", "othertool"] {
        let reply = got(refused);
        assert!(reply.contains(REFUSAL_LEAD), "{refused}: {reply}");
    }
    let own_reply = got("own");
    assert!(
        own_reply.contains("\"isError\":true") && !own_reply.contains(REFUSAL_LEAD),
        "its own tool passes the boundary: {own_reply}"
    );
    assert!(
        state.registry.list_rows().is_empty(),
        "nothing was started on the host"
    );
}

/// What a reviewer's container can do with its worktree.
#[cfg(target_os = "linux")]
const WORKTREE_PROBE: &str = r#"
say() { echo "$1=$2"; }
test -f /work/hello.txt && say read yes || say read no
(echo changed > /work/hello.txt) 2>/dev/null && say overwrite yes || say overwrite no
(touch /work/new.txt) 2>/dev/null && say create yes || say create no
(mkdir /work/sub) 2>/dev/null && say mkdir yes || say mkdir no
(echo x > "$HOME/login") 2>/dev/null && say home yes || say home no
"#;

/// A tool whose worktree is read-only (a reviewer) reads its worktree and
/// writes none of it: no change, no new file, no folder, while its own home
/// (the login volume) stays writable. The negative control is the same
/// agent with the default, which writes all three. Real rootless podman
/// (`CHAPPA_TEST_PODMAN=1`, static builds in `CHAPPA_TEST_STATIC_BIN`);
/// elsewhere it skips.
#[cfg(target_os = "linux")]
#[test]
fn a_read_only_worktree_cannot_be_written_from_inside_and_the_default_can() {
    use contain::engine::Engine as _;
    if std::env::var("CHAPPA_TEST_PODMAN").as_deref() != Ok("1") {
        eprintln!("skipped: CHAPPA_TEST_PODMAN is not 1");
        return;
    }
    let bins =
        PathBuf::from(std::env::var("CHAPPA_TEST_STATIC_BIN").expect("CHAPPA_TEST_STATIC_BIN"));
    for read_only in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("hello.txt"), "hi").unwrap();
        let sock_dir = root.join("sock");
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&sock_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let _gw = contain::host::GatewayHost::start(contain::host::HostConfig::new(
            root.join("gw"),
            Vec::new(),
            std::collections::BTreeSet::new(),
        ))
        .unwrap();
        let id = format!(
            "w{}{}",
            std::process::id(),
            if read_only { "r" } else { "w" }
        );
        let spec = contain::plan::Spec {
            id: id.clone(),
            engine: "podman".into(),
            host: contain::plan::HostOs::Unix,
            image: "docker.io/library/alpine:3.20".into(),
            gateway_image: "docker.io/library/alpine:3.20".into(),
            gateway_bin: bins.join("chappa-gateway"),
            worktree: work.clone(),
            worktree_read_only: read_only,
            link: contain::plan::Link::Sockets {
                socket_dir: sock_dir,
                gateway_dir: root.join("gw"),
            },
            standin_dir: bin_dir,
            login_volume: format!("chappa-login-{id}"),
            stack_host: None,
            tls_root: None,
            env_names: Vec::new(),
            program: "sh".into(),
            args: vec!["-c".into(), WORKTREE_PROBE.into()],
            tty: false,
            keep: Vec::new(),
            models: Vec::new(),
        };
        let plan = contain::plan::plan(&spec).unwrap();
        let engine = contain::engine::Cli {
            program: "podman".into(),
            env: Vec::new(),
        };
        let _ = engine.run(&["pull".into(), "-q".into(), spec.image.clone()]);
        struct Clean<'a>(&'a contain::engine::Cli, &'a contain::plan::Plan, String);
        impl Drop for Clean<'_> {
            fn drop(&mut self) {
                contain::engine::cleanup(self.0, self.1);
                let _ = self
                    .0
                    .run(&["volume".into(), "rm".into(), "-f".into(), self.2.clone()]);
            }
        }
        let _clean = Clean(&engine, &plan, spec.login_volume.clone());
        contain::engine::start(&engine, &plan).unwrap();
        let out = Command::new("podman")
            .args(&plan.run_agent)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let got = |k: &str| -> String {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{k}=")))
                .unwrap_or_else(|| {
                    panic!(
                        "no {k} in:\n{text}\n{}",
                        String::from_utf8_lossy(&out.stderr)
                    )
                })
                .to_owned()
        };
        let can = if read_only { "no" } else { "yes" };
        assert_eq!(got("read"), "yes", "read_only={read_only}");
        assert_eq!(got("overwrite"), can, "read_only={read_only}");
        assert_eq!(got("create"), can, "read_only={read_only}");
        assert_eq!(got("mkdir"), can, "read_only={read_only}");
        assert_eq!(got("home"), "yes", "read_only={read_only}");
        let hello = std::fs::read_to_string(work.join("hello.txt")).unwrap();
        assert_eq!(hello, if read_only { "hi" } else { "changed\n" });
        assert_eq!(work.join("new.txt").exists(), !read_only);
        assert_eq!(work.join("sub").is_dir(), !read_only);
    }
}
