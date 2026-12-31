//! Contained agent tools: the app's half.
//!
//! A tool whose runtime is `contained` starts each agent in a new rootless
//! podman container (the plan and its guards are in the `contain` crate).
//! This module puts a launch together and keeps it alive while the row
//! runs:
//!
//! - the agent's two app endpoints: `control.sock` answers the control
//!   surface's routes and `broker.sock` only the credential broker's. Each
//!   takes exactly one token, the agent's own: the person's token and every
//!   other agent's are refused there, so an endpoint handed to the wrong
//!   place is worth nothing;
//! - the gateway's app side, whose port list follows the stack runner's
//!   list of running components (polled), and whose egress proxy reaches
//!   only the tool's model API and package registry hosts;
//! - the model servers on the person's network approved for the tool with
//!   the key ([`crate::model_endpoints`]): one relay container each,
//!   reached inside only as `<name>.chappa`, the app connecting to exactly
//!   the approved address and port;
//! - the stand-in folder for the broker's declared services, with the MCP
//!   server beside them;
//! - the networks and the gateway container, removed with the agent's
//!   container when the row ends.
//!
//! Two transports ([`Transport`]). On Linux the endpoints are Unix sockets
//! mounted into the containers. On Windows podman runs its containers in a
//! machine VM (WSL2) that host sockets cannot be mounted into: the gateway
//! container dials one per-agent TCP listener with a per-session secret,
//! and serves the agent's two sockets itself from a volume only the two
//! containers mount; the endpoints behind the link are loopback servers
//! that still take only the agent's token. macOS stays refused: the same
//! path has not been tested there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::agent_tools::{AgentTool, Runtime};
use crate::caller::Caller;
use crate::control_http::{self, ControlState};
use crate::registry::{Registry, TermId};

/// The container engine (rootless).
pub const ENGINE: &str = "podman";
/// The gateway container's base image: small, it only hosts the mounted
/// gateway program.
pub const GATEWAY_IMAGE: &str = "docker.io/library/alpine:3.20";
/// The gateway program (a static Linux build).
pub const GATEWAY_PROGRAM: &str = "chappa-gateway";
/// The broker command (a static Linux build): copied into each agent's
/// stand-in folder.
pub const BROKER_PROGRAM: &str = "broker";
/// The MCP server (a static Linux build): copied in beside the stand-ins.
pub const MCP_PROGRAM: &str = "chappa-ai-mcp";
/// How often the gateway's port list is brought up to date.
pub const PORT_POLL: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a launch over the TCP link waits for the gateway to reach the
/// app before it gives up.
pub const LINK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Cloud and engine CLI folders under the person's home that a worktree
/// never holds or sits in (their credentials stay on the host). Podman's
/// own folders hold its machine's keys.
pub const CLOUD_DIRS: &[&str] = &[
    ".azure",
    ".kube",
    ".aws",
    ".config/gcloud",
    ".docker",
    ".ssh",
    ".gnupg",
    ".config/containers",
    ".local/share/containers",
];

// ---- tool settings ----------------------------------------------------------

/// Why a contained runtime's settings cannot be saved.
pub fn validate_runtime(rt: &Runtime) -> Result<(), String> {
    let Runtime::Contained {
        image,
        egress,
        stack_host,
        tls_root,
        ..
    } = rt
    else {
        return Ok(());
    };
    if image.is_empty() {
        return Err("an image is required for a contained tool".into());
    }
    if image.starts_with('-') || image.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("\"{image}\" is not an image name"));
    }
    let host_ok = |h: &str| {
        let h = h.strip_prefix("*.").unwrap_or(h);
        !h.is_empty()
            && !h.starts_with('-')
            && h.contains('.')
            && h.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    };
    if let Some(bad) = egress.iter().find(|h| !host_ok(h)) {
        return Err(format!(
            "\"{bad}\" is not a host name (egress takes names like api.example.com or *.example.com)"
        ));
    }
    if let Some(h) = stack_host {
        if !host_ok(h) && !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(format!("\"{h}\" is not a host name"));
        }
    }
    if let Some(p) = tls_root {
        if !Path::new(p).is_absolute() {
            return Err(format!("the stack's TLS root {p} must be an absolute path"));
        }
    }
    Ok(())
}

// ---- the per-agent endpoints ------------------------------------------------

/// What one per-agent endpoint answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketScope {
    /// Every route the agent's token reaches.
    Control,
    /// The broker's routes, plus who-am-I and the identity check.
    Broker,
}

/// Whether an endpoint of `scope` takes a request for `path`.
pub fn socket_allows(scope: SocketScope, path: &str) -> bool {
    let path = path.split('?').next().unwrap_or("");
    match scope {
        SocketScope::Control => true,
        SocketScope::Broker => {
            path.starts_with("/broker/")
                || path == "/whoami"
                || path == crate::control_http::IDENTITY_PATH
        }
    }
}

/// Who a request on `owner`'s endpoint is: its agent grant when it
/// presents exactly `owner`'s token, else nobody. The person's token is
/// never taken on an agent's endpoint, nor another agent's, nor a token
/// minted without the contained boundary: whatever arrives here comes from
/// inside the container and must be answered as such (no terminal or tool
/// on the host; see [`crate::boundary`]).
pub fn socket_caller(
    registry: &Registry,
    owner: TermId,
    authorization: &[String],
) -> Option<crate::caller::AgentGrant> {
    authorization.iter().find_map(|h| {
        let presented = h.strip_prefix("Bearer ")?.trim();
        registry
            .tokens()
            .lookup(presented)
            .filter(|g| g.process_id == owner && g.boundary.is_contained())
    })
}

const WORKERS: usize = 2;
/// How soon a stopped endpoint's workers notice.
const POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// A per-agent endpoint being served; dropping it stops it (and removes
/// its socket file).
pub struct AgentSocket {
    stop: Arc<AtomicBool>,
    path: Option<PathBuf>,
    addr: Option<std::net::SocketAddr>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl AgentSocket {
    /// The loopback address of an endpoint served over TCP.
    pub fn addr(&self) -> Option<std::net::SocketAddr> {
        self.addr
    }
}

impl Drop for AgentSocket {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn serve_on(
    server: tiny_http::Server,
    state: ControlState,
    owner: TermId,
    scope: SocketScope,
    path: Option<PathBuf>,
    addr: Option<std::net::SocketAddr>,
) -> AgentSocket {
    let server = Arc::new(server);
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for _ in 0..WORKERS {
        let (server, state, stop) = (server.clone(), state.clone(), stop.clone());
        workers.push(std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if let Ok(Some(req)) = server.recv_timeout(POLL) {
                    respond(&state, owner, scope, req);
                }
            }
        }));
    }
    AgentSocket {
        stop,
        path,
        addr,
        workers,
    }
}

/// Serve `state`'s control surface on a new Unix socket at `path` for the
/// row `owner`, answering what `scope` allows.
#[cfg(unix)]
pub fn serve_socket(
    state: ControlState,
    path: &Path,
    owner: TermId,
    scope: SocketScope,
) -> std::io::Result<AgentSocket> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(path);
    let server =
        tiny_http::Server::http_unix(path).map_err(|e| std::io::Error::other(e.to_string()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(serve_on(
        server,
        state,
        owner,
        scope,
        Some(path.to_path_buf()),
        None,
    ))
}

/// Serve the same on a new loopback port (the endpoint behind the TCP
/// link; the gateway joins the agent's socket connections to it).
pub fn serve_loopback(
    state: ControlState,
    owner: TermId,
    scope: SocketScope,
) -> std::io::Result<AgentSocket> {
    let server =
        tiny_http::Server::http("127.0.0.1:0").map_err(|e| std::io::Error::other(e.to_string()))?;
    let addr = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| std::io::Error::other("the loopback endpoint has no address"))?;
    Ok(serve_on(server, state, owner, scope, None, Some(addr)))
}

fn respond(state: &ControlState, owner: TermId, scope: SocketScope, mut req: tiny_http::Request) {
    use std::io::Read as _;
    let method = req.method().as_str().to_owned();
    let url = req.url().to_owned();
    let path = url.split('?').next().unwrap_or("").to_owned();
    let resp = if !socket_allows(scope, &path) {
        control_http::json(
            403,
            serde_json::json!({"error": "this socket answers the credential broker's routes only"}),
        )
    } else if method == "GET" && path == control_http::IDENTITY_PATH {
        control_http::dispatch_as(state, None, &method, &url, "")
    } else {
        let presented: Vec<String> = req
            .headers()
            .iter()
            .filter(|h| h.field.equiv("Authorization"))
            .map(|h| h.value.as_str().to_owned())
            .collect();
        match socket_caller(&state.registry, owner, &presented) {
            Some(grant) => {
                let mut buf = Vec::new();
                let _ = req
                    .as_reader()
                    .take(control_http::MAX_BODY_BYTES)
                    .read_to_end(&mut buf);
                let body = String::from_utf8_lossy(&buf).into_owned();
                let actor = grant.process_id.to_string();
                control_http::dispatch_caller(
                    state,
                    &Caller::Agent(grant),
                    Some(&actor),
                    &method,
                    &url,
                    &body,
                )
            }
            None => control_http::json(
                401,
                serde_json::json!({"error": "unauthorized: this socket takes only its own agent's token"}),
            ),
        }
    };
    let _ = req.respond(resp);
}

// ---- sessions ---------------------------------------------------------------

/// Everything one contained agent holds open on the host.
pub struct Session {
    sockets: Vec<AgentSocket>,
    gateway: Option<Arc<contain::host::GatewayHost>>,
    feed_stop: Arc<AtomicBool>,
    engine: Arc<dyn contain::engine::Engine>,
    plan: contain::plan::Plan,
    root: PathBuf,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.feed_stop.store(true, Ordering::SeqCst);
        self.sockets.clear();
        self.gateway = None;
        let (engine, plan, root) = (
            self.engine.clone(),
            self.plan.clone(),
            std::mem::take(&mut self.root),
        );
        // Off the exit path: the engine can take a moment to remove
        // containers and the network.
        std::thread::spawn(move || {
            contain::engine::cleanup(engine.as_ref(), &plan);
            if !root.as_os_str().is_empty() {
                let _ = std::fs::remove_dir_all(&root);
            }
        });
    }
}

/// The running sessions by row.
#[derive(Clone, Default)]
pub struct Sessions {
    inner: Arc<Mutex<HashMap<TermId, Session>>>,
}

impl Sessions {
    pub fn insert(&self, id: TermId, session: Session) {
        let old = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, session);
        drop(old);
    }

    /// End row `id`'s session (endpoints, gateway, containers, networks).
    pub fn forget(&self, id: TermId) {
        let gone = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        drop(gone);
    }

    pub fn is_running(&self, id: TermId) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&id)
    }
}

// ---- the engine and the helpers ---------------------------------------------

/// How the gateway and the agent's endpoints reach the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Unix sockets mounted from the host (Linux).
    Sockets,
    /// One TCP link per agent with a per-session secret (Windows: the
    /// containers run in podman's machine VM). Weaker than the sockets: any
    /// process in the VM can try the port, and the secret is the guard.
    Tcp,
}

/// This host's transport.
pub fn default_transport() -> Transport {
    if cfg!(windows) {
        Transport::Tcp
    } else {
        Transport::Sockets
    }
}

fn engine_cli() -> contain::engine::Cli {
    contain::engine::Cli::new(ENGINE)
}

/// Podman's state on this host: missing, and on Windows the machine's.
pub fn engine_state() -> contain::machine::EngineState {
    use contain::engine::Engine as _;
    use contain::machine::{self, EngineState};
    let cli = engine_cli();
    if let Err(e) = cli.run(&["--version".into()]) {
        return EngineState::Missing(e);
    }
    if !cfg!(windows) {
        return EngineState::Ready(None);
    }
    let list = match cli
        .run(&[
            "machine".into(),
            "list".into(),
            "--format".into(),
            "json".into(),
        ])
        .and_then(|t| machine::parse_list(&t))
    {
        Ok(l) => l,
        Err(e) => return EngineState::Error(e),
    };
    let Some(mut m) = machine::pick(&list).cloned() else {
        return if list.is_empty() {
            EngineState::NoMachine
        } else {
            EngineState::Error(
                "there are several podman machines and none is the default: pick one with \
                 `podman system connection default`"
                    .into(),
            )
        };
    };
    if m.running {
        match cli
            .run(&["machine".into(), "inspect".into(), m.name.clone()])
            .and_then(|t| machine::apply_inspect(&mut m, &t))
        {
            Ok(()) => {}
            Err(e) => return EngineState::Error(e),
        }
    }
    machine::state_of(Some(&m))
}

/// The folder name of the helpers for this host's architecture (the
/// machine VM runs the host's architecture).
pub fn helper_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "linux-aarch64"
    } else {
        "linux-x86_64"
    }
}

pub(crate) fn helper_triple() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64-unknown-linux-musl"
    } else {
        "x86_64-unknown-linux-musl"
    }
}

/// Where the static Linux helpers may be, in order: the bundle's
/// resources (beside the executable on Windows, `../lib/<app>` in a Linux
/// package, `../Resources` in a macOS app), then a development build's
/// cross-compiled target folder, then (Linux) beside the executable, where
/// static builds of the gateway and the broker may be put by hand (the MCP
/// server there is the host's own build, never mounted).
pub fn helper_dirs(exe: &Path, arch: &str, triple: &str, linux: bool) -> Vec<PathBuf> {
    let exe_dir = exe.parent().unwrap_or(exe);
    let up = exe_dir.parent().unwrap_or(exe_dir);
    let mut dirs = vec![exe_dir.join("helpers").join(arch)];
    let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    for app in ["chappa-ai", stem] {
        if !app.is_empty() {
            let d = up.join("lib").join(app).join("helpers").join(arch);
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    dirs.extend([
        up.join("Resources").join("helpers").join(arch),
        up.join(triple).join("release"),
        up.join(triple).join("debug"),
    ]);
    if linux {
        dirs.push(exe_dir.to_path_buf());
    }
    dirs
}

/// The helpers a contained launch mounts in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Helpers {
    pub gateway: PathBuf,
    pub broker: PathBuf,
    /// Shipped beside the others; an older build may lack it.
    pub mcp: Option<PathBuf>,
}

/// The first of `dirs` holding the gateway and the broker. The MCP server
/// is taken from the same folder unless it is the app's own (`exe_dir`).
pub fn find_helpers(dirs: &[PathBuf], exe_dir: &Path) -> Result<Helpers, String> {
    dirs.iter()
        .find(|d| d.join(GATEWAY_PROGRAM).is_file() && d.join(BROKER_PROGRAM).is_file())
        .map(|d| Helpers {
            gateway: d.join(GATEWAY_PROGRAM),
            broker: d.join(BROKER_PROGRAM),
            mcp: Some(d.join(MCP_PROGRAM)).filter(|p| p.is_file() && d.as_path() != exe_dir),
        })
        .ok_or_else(|| {
            let looked: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
            format!(
                "{} the static Linux helpers ({GATEWAY_PROGRAM}, {BROKER_PROGRAM}) were not found; \
                 looked in {}. A development build makes them with `cargo build --target {} -p \
                 contain --bin {GATEWAY_PROGRAM} -p chappa-ai-mcp --bin {BROKER_PROGRAM} --bin \
                 {MCP_PROGRAM}` (the target's standard library and a linker for it are needed)",
                contain::plan::REFUSAL_LEAD,
                looked.join(", "),
                helper_triple()
            )
        })
}

// ---- a launch ---------------------------------------------------------------

/// What [`launch`] needs from the spawn.
pub struct Launch<'a> {
    pub registry: &'a Registry,
    pub projects: &'a crate::projects::Projects,
    pub id: TermId,
    pub tool: &'a AgentTool,
    pub project_id: Option<u32>,
    pub worktree: &'a Path,
    pub program: &'a str,
    pub args: &'a [String],
    /// The variables the spawn sets (passed by name into the container).
    pub env_names: Vec<String>,
    /// The tool's instructions, for a CLI that reads them from a file: put
    /// in the read-only folder mounted for this agent.
    pub instructions: Option<&'a str>,
    /// Whether its arguments name the MCP config, put in the same folder.
    pub mcp_config: bool,
    /// Who started it, as its row's journal names them
    /// (`automation:<run id>` for an automation run's agent): where the
    /// instruction files swept from its worktree are listed.
    pub journal_actor: Option<&'a str>,
}

/// The helpers this app mounts, wherever it runs from.
fn installed_helpers(exe: &Path) -> Result<Helpers, String> {
    find_helpers(
        &helper_dirs(
            exe,
            helper_arch(),
            helper_triple(),
            cfg!(target_os = "linux"),
        ),
        exe.parent().unwrap_or(Path::new("")),
    )
}

/// Whether a contained agent finds the MCP server in its container.
pub fn has_mcp_server() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| installed_helpers(&exe).ok())
        .is_some_and(|h| h.mcp.is_some())
}

/// The folders a contained agent's worktree keeps away from: the home
/// (may hold the worktree, never be it), the app's folders, every other
/// project, the cloud and engine CLIs' folders, and `extra` (on Windows
/// the person's app-data folders, which hold every program's settings).
pub fn keep_list(
    host: contain::plan::HostOs,
    home: Option<&Path>,
    app_folders: &[PathBuf],
    all_projects: &[PathBuf],
    own_project: &[PathBuf],
    extra: &[PathBuf],
) -> Vec<contain::plan::Keep> {
    use contain::plan::Keep;
    let mut keep = Vec::new();
    if let Some(home) = home {
        keep.push(Keep::Home(home.to_path_buf()));
        for d in CLOUD_DIRS {
            keep.push(Keep::Private(home.join(d)));
        }
    }
    keep.extend(app_folders.iter().cloned().map(Keep::Private));
    keep.extend(extra.iter().cloned().map(Keep::Private));
    // Compared as the host compares paths (case-blind on Windows).
    let same = |a: &Path, b: &Path| match (
        contain::plan::host_path(host, a),
        contain::plan::host_path(host, b),
    ) {
        (Some(a), Some(b)) => a.drive == b.drive && a.key == b.key,
        _ => contain::plan::lexical(a) == contain::plan::lexical(b),
    };
    for p in all_projects {
        if !own_project.iter().any(|o| same(o, p)) {
            keep.push(Keep::Private(p.clone()));
        }
    }
    keep
}

/// Windows: the person's app-data folders a worktree never overlaps
/// (`%APPDATA%`, `%LOCALAPPDATA%`, and the home's `AppData`, where cloud
/// CLIs such as gcloud keep their credentials on Windows).
pub fn windows_extra_keep(
    home: Option<&Path>,
    appdata: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(h) = home {
        out.push(h.join("AppData"));
    }
    out.extend(appdata.map(Path::to_path_buf));
    out.extend(local_appdata.map(Path::to_path_buf));
    out
}

/// Where a contained agent's host-side folders go. Linux: the runtime
/// folder when the session has one (short paths: a Unix socket path is
/// limited to about 100 bytes), else the temp folder. Windows: the
/// person's local app-data folder. Owner-only either way.
#[cfg(any(target_os = "linux", windows))]
pub(crate) fn runtime_base() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
    } else {
        std::env::var_os("XDG_RUNTIME_DIR")
    };
    let base = base
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(std::env::temp_dir)
        .join("chappa-ai");
    if cfg!(windows) {
        base.join("contained")
    } else {
        base
    }
}

/// Make `dir` (and the folders on the way) owner-only where the OS has
/// modes; on Windows the per-user app-data folder's access applies.
#[cfg(any(target_os = "linux", windows))]
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = dir.parent() {
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Where the gateway reaches the app over the TCP link on this host.
#[cfg(any(target_os = "linux", windows))]
pub(crate) fn link_address(
    machine: Option<&contain::machine::Machine>,
) -> Result<contain::machine::ListenAt, String> {
    use contain::engine::Engine as _;
    use contain::machine;
    match machine {
        None => machine::linux_listen_at(machine::primary_address()),
        Some(m) => {
            let reach = machine::reach_of(m);
            let gateway = if reach == machine::Reach::Nat {
                engine_cli()
                    .run(&[
                        "machine".into(),
                        "ssh".into(),
                        m.name.clone(),
                        "ip -4 route show default".into(),
                    ])
                    .ok()
                    .and_then(|t| machine::default_gateway(&t))
            } else {
                None
            };
            machine::listen_at(reach, gateway)
        }
    }
}

/// Put the launch together: refuse what may not run, start the endpoints,
/// the gateway and its networks, and hand back the engine command line the
/// row's terminal runs (`podman run …`).
#[cfg(any(target_os = "linux", windows))]
pub fn launch(l: Launch<'_>) -> Result<(String, Vec<String>), String> {
    use contain::machine::EngineState;
    use contain::plan::{self, HostOs, Link, REFUSAL_LEAD};
    use std::collections::BTreeSet;
    let Runtime::Contained {
        image,
        egress,
        stack_host,
        tls_root,
        tty,
        worktree: access,
    } = &l.tool.runtime
    else {
        return Err(format!("{REFUSAL_LEAD} not a contained tool"));
    };
    let transport = default_transport();
    // Windows: the machine must exist, run, and be rootless.
    let machine = if cfg!(windows) {
        match engine_state() {
            EngineState::Ready(m) => m,
            other => return Err(format!("{REFUSAL_LEAD} {}", other.say())),
        }
    } else {
        None
    };
    let state = control_http::socket_state().ok_or_else(|| {
        format!("{REFUSAL_LEAD} the control surface is not serving, so the agent could not reach the app")
    })?;
    let exe = std::env::current_exe()
        .ok()
        .filter(|e| e.parent().is_some())
        .ok_or_else(|| format!("{REFUSAL_LEAD} the app's own folder is not known"))?;
    let helpers = installed_helpers(&exe)?;
    if let Some(root) = tls_root {
        let text = std::fs::read_to_string(root)
            .map_err(|e| format!("{REFUSAL_LEAD} the stack's TLS root {root}: {e}"))?;
        plan::check_tls_root(&text)?;
    }
    let resolved = |p: &Path| crate::roots::resolve_best_effort(p);
    let own: Vec<PathBuf> = l
        .projects
        .cwd_roots(l.project_id, None)
        .iter()
        .map(|r| resolved(&r.path))
        .collect();
    let all: Vec<PathBuf> = l
        .projects
        .cwd_roots(None, None)
        .iter()
        .map(|r| resolved(&r.path))
        .chain(l.projects.open_roots().iter().map(|p| resolved(p)))
        .collect();
    let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(home_var).map(|h| resolved(Path::new(&h)));
    let app: Vec<PathBuf> = crate::run_as::app_folders(l.registry)
        .iter()
        .map(|p| resolved(p))
        .collect();
    let extra = if cfg!(windows) {
        let var = |n: &str| std::env::var_os(n).map(|v| resolved(Path::new(&v)));
        windows_extra_keep(
            home.as_deref(),
            var("APPDATA").as_deref(),
            var("LOCALAPPDATA").as_deref(),
        )
    } else {
        Vec::new()
    };
    let keep = keep_list(HostOs::this(), home.as_deref(), &app, &all, &own, &extra);

    let short = format!(
        "{}{}",
        l.id,
        control_http::random_hex(4).map_err(|e| e.to_string())?
    );
    let root = runtime_base().join(format!("c{short}"));
    let made = (|| -> std::io::Result<()> {
        make_private_dir(&root)?;
        make_private_dir(&root.join("bin"))?;
        if transport == Transport::Sockets {
            make_private_dir(&root.join("sock"))?;
        }
        Ok(())
    })();
    if let Err(e) = made {
        let _ = std::fs::remove_dir_all(&root);
        return Err(format!("{REFUSAL_LEAD} {}: {e}", root.display()));
    }
    let fail = |why: String| {
        let _ = std::fs::remove_dir_all(&root);
        why
    };

    let mut reserved = BTreeSet::from([control_http::bind_port()]);
    let bound = control_http::BOUND_PORT.load(Ordering::Relaxed);
    if bound != 0 {
        reserved.insert(bound);
    }
    let mut host_cfg = contain::host::HostConfig::new(root.join("gw"), egress.clone(), reserved);
    // The model servers the person approved for this tool with the key;
    // each gets a relay under its name. The list is re-read while the
    // agent runs, so a removed one is cut at once.
    let models = crate::model_endpoints::installed(l.tool.id);
    host_cfg.models = models.clone();

    // The endpoints and the gateway's app side, per transport.
    let mut engine_env: Vec<(String, String)> = Vec::new();
    let (sockets, gateway, link) = match transport {
        Transport::Sockets => {
            #[cfg(unix)]
            {
                let sock_dir = root.join("sock");
                let sockets = vec![
                    serve_socket(
                        state.clone(),
                        &sock_dir.join(plan::CONTROL_SOCKET_NAME),
                        l.id,
                        SocketScope::Control,
                    ),
                    serve_socket(
                        state.clone(),
                        &sock_dir.join(plan::BROKER_SOCKET_NAME),
                        l.id,
                        SocketScope::Broker,
                    ),
                ]
                .into_iter()
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|e| fail(format!("{REFUSAL_LEAD} the agent's sockets: {e}")))?;
                let gateway = contain::host::GatewayHost::start(host_cfg)
                    .map_err(|e| fail(format!("{REFUSAL_LEAD} the gateway's socket: {e}")))?;
                let link = Link::Sockets {
                    socket_dir: sock_dir,
                    gateway_dir: root.join("gw"),
                };
                (sockets, gateway, link)
            }
            #[cfg(not(unix))]
            {
                return Err(fail(format!(
                    "{REFUSAL_LEAD} Unix sockets cannot be mounted on this host"
                )));
            }
        }
        Transport::Tcp => {
            let sockets = vec![
                serve_loopback(state.clone(), l.id, SocketScope::Control),
                serve_loopback(state.clone(), l.id, SocketScope::Broker),
            ]
            .into_iter()
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|e| fail(format!("{REFUSAL_LEAD} the agent's endpoints: {e}")))?;
            let at =
                link_address(machine.as_ref()).map_err(|e| fail(format!("{REFUSAL_LEAD} {e}")))?;
            let secret = control_http::random_hex(32).map_err(|e| fail(e.to_string()))?;
            let gateway = contain::host::GatewayHost::start_tcp(
                host_cfg,
                contain::host::TcpLink {
                    bind: at.bind,
                    secret: secret.clone(),
                    control: sockets[0].addr(),
                    broker: sockets[1].addr(),
                },
            )
            .map_err(|e| {
                fail(format!(
                    "{REFUSAL_LEAD} the app could not listen on {} for the gateway ({e}); with \
                     WSL's mirrored networking the machine has no address of the host to reach \
                     (the default NAT networking is what this version supports)",
                    at.bind
                ))
            })?;
            let port = gateway.addr().map(|a| a.port()).unwrap_or(0);
            engine_env.push((plan::GATEWAY_SECRET_ENV.to_owned(), secret));
            (
                sockets,
                gateway,
                Link::Tcp {
                    app: format!("{}:{port}", at.dial),
                },
            )
        }
    };
    let gateway = Arc::new(gateway);

    let spec = plan::Spec {
        id: short.clone(),
        engine: ENGINE.into(),
        host: HostOs::this(),
        image: image.clone(),
        gateway_image: GATEWAY_IMAGE.into(),
        gateway_bin: helpers.gateway.clone(),
        worktree: resolved(l.worktree),
        worktree_read_only: *access == crate::agent_tools::WorktreeAccess::ReadOnly,
        link,
        standin_dir: root.join("bin"),
        login_volume: plan::login_volume(l.tool.id),
        stack_host: stack_host.clone(),
        tls_root: tls_root.as_ref().map(PathBuf::from),
        env_names: l.env_names.clone(),
        program: l.program.to_owned(),
        args: l.args.to_vec(),
        tty: *tty,
        keep,
        models: models
            .iter()
            .map(|m| plan::ModelRelay {
                name: m.name.clone(),
                port: m.port,
            })
            .collect(),
    };
    let the_plan = plan::plan(&spec).map_err(fail)?;

    // Stand-ins for the broker services this agent's project may use.
    let declared: Vec<contain::standins::Declared> = crate::broker_app::installed()
        .or_else(|| state.broker.clone())
        .map(|b| b.services_for(l.project_id))
        .unwrap_or_default()
        .iter()
        .map(|v| contain::standins::Declared {
            name: v["name"].as_str().unwrap_or("").to_owned(),
            cli_program: v["cli"].as_str().map(str::to_owned),
            http: v["http"].is_string(),
            git_host: v["git"].as_str().map(str::to_owned),
        })
        .collect();
    let (map, notes) = contain::standins::standin_map(&declared);
    for n in notes {
        log::warn!("[contained] {n}");
    }
    contain::standins::write_dir(
        &spec.standin_dir,
        &helpers.broker,
        helpers.mcp.as_deref(),
        &map,
    )
    .map_err(|e| fail(format!("{REFUSAL_LEAD} the stand-ins: {e}")))?;
    if let Some(text) = l.instructions {
        crate::tool_instructions::write_file(&spec.standin_dir.join("instructions"), text)
            .map_err(fail)?;
    }
    if l.mcp_config {
        crate::agent_mcp::write_config(
            &spec.standin_dir,
            &crate::agent_mcp::contained_server().command,
        )
        .map_err(|e| fail(format!("{REFUSAL_LEAD} the MCP config: {e}")))?;
    }

    // Instruction files that installs put in the worktree's dependency
    // folders: none there when the agent starts (a worktree that cannot be
    // swept clean is refused), and swept while it runs (below).
    let quarantine = if *access == crate::agent_tools::WorktreeAccess::ReadOnly {
        None
    } else {
        crate::dependency_quarantine::installed()
    };
    let owner = crate::dependency_quarantine::Owner::of_launch(
        l.journal_actor,
        &l.registry
            .uuid_of(l.id)
            .unwrap_or_else(|| format!("row-{}", l.id)),
    );
    if let Some(q) = &quarantine {
        let swept = q.sweep(&owner, l.project_id, &spec.worktree, None, "before-agent");
        if !swept.is_clean() {
            return Err(fail(format!(
                "{REFUSAL_LEAD} the worktree's dependency folders could not be cleared of agent \
                 instruction files: {}",
                swept.problems.join("; ")
            )));
        }
    }

    let engine: Arc<dyn contain::engine::Engine> = Arc::new(contain::engine::Cli {
        program: ENGINE.into(),
        env: engine_env,
    });
    contain::engine::start(engine.as_ref(), &the_plan)
        .map_err(|e| fail(format!("{REFUSAL_LEAD} {e}")))?;
    if transport == Transport::Tcp && !gateway.wait_ready(LINK_WAIT) {
        contain::engine::cleanup(engine.as_ref(), &the_plan);
        let at = gateway.addr().map(|a| a.to_string()).unwrap_or_default();
        return Err(fail(format!(
            "{REFUSAL_LEAD} the gateway container did not reach the app at {at}; a firewall may \
             block connections from the podman machine to the app (allow chappa-ai on the WSL \
             network), and the gateway's own log says more: `podman logs {}`",
            the_plan.gateway_name
        )));
    }

    // The gateway's list follows the stack runner's running components.
    let feed_stop = Arc::new(AtomicBool::new(false));
    if let Some(pid) = l.project_id {
        let (stop, gw, sources) = (
            feed_stop.clone(),
            Arc::downgrade(&gateway),
            state.sources.clone(),
        );
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let Some(gw) = gw.upgrade() else { break };
                let _ = gw.set_ports(&sources.gateway_ports(pid));
                drop(gw);
                std::thread::sleep(PORT_POLL);
            }
        });
    }
    // The model servers follow the person's approved list: a removed (or
    // no longer approved) one is refused from the next connection on. One
    // added later needs a new agent (it has no relay yet).
    if !models.is_empty() {
        let (stop, gw, tool) = (feed_stop.clone(), Arc::downgrade(&gateway), l.tool.id);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(PORT_POLL);
                let Some(gw) = gw.upgrade() else { break };
                gw.set_models(&crate::model_endpoints::installed(tool));
            }
        });
    }
    if let Some(q) = quarantine {
        if let Err(e) = crate::dependency_quarantine::watch(
            q,
            owner,
            l.project_id,
            spec.worktree.clone(),
            feed_stop.clone(),
            crate::dependency_quarantine::WATCH_EVERY,
        ) {
            feed_stop.store(true, Ordering::SeqCst);
            contain::engine::cleanup(engine.as_ref(), &the_plan);
            return Err(fail(format!(
                "{REFUSAL_LEAD} the watch over the worktree's dependency folders did not start: {e}"
            )));
        }
    }
    let command = ENGINE.to_owned();
    let args = the_plan.run_agent.clone();
    l.registry.contained().insert(
        l.id,
        Session {
            sockets,
            gateway: Some(gateway),
            feed_stop,
            engine,
            plan: the_plan,
            root,
        },
    );
    Ok((command, args))
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn launch(_l: Launch<'_>) -> Result<(String, Vec<String>), String> {
    Err(format!(
        "{} contained agents run on Linux hosts with rootless podman and on Windows with a \
         rootless podman machine in this version; on this system the same path has not been \
         tested yet",
        contain::plan::REFUSAL_LEAD
    ))
}

// ---- settings ---------------------------------------------------------------

/// Settings ▸ Agents: podman's state for the Contained hint.
#[derive(Debug, Clone, serde::Serialize)]
pub struct EngineStateDto {
    /// `ready`, `missing`, `error`, `no-machine`, `stopped`, `starting`,
    /// `rootful`, or `unsupported` (an OS contained launches refuse).
    pub state: String,
    pub say: String,
    pub machine: Option<String>,
    /// A machine the app can start.
    pub can_start: bool,
}

fn dto(s: &contain::machine::EngineState) -> EngineStateDto {
    use contain::machine::EngineState;
    if !(cfg!(target_os = "linux") || cfg!(windows)) {
        return EngineStateDto {
            state: "unsupported".into(),
            say: "Contained agents run on Linux and Windows hosts in this version.".into(),
            machine: None,
            can_start: false,
        };
    }
    let machine = match s {
        EngineState::Stopped(m) | EngineState::Starting(m) | EngineState::Rootful(m) => {
            Some(m.clone())
        }
        EngineState::Ready(Some(m)) => Some(m.name.clone()),
        _ => None,
    };
    EngineStateDto {
        state: s.word().into(),
        say: s.say(),
        machine,
        can_start: matches!(s, EngineState::Stopped(_)),
    }
}

#[tauri::command]
pub async fn contained_engine_state() -> Result<EngineStateDto, String> {
    tauri::async_runtime::spawn_blocking(|| dto(&engine_state()))
        .await
        .map_err(|e| e.to_string())
}

/// Start the stopped podman machine (Windows). Only the one the state
/// names: nothing the page sends picks another.
#[tauri::command]
pub async fn start_podman_machine(window: tauri::Window) -> Result<EngineStateDto, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(|| {
        use contain::engine::Engine as _;
        use contain::machine::EngineState;
        let EngineState::Stopped(name) = engine_state() else {
            return Ok(dto(&engine_state()));
        };
        engine_cli().run(&["machine".into(), "start".into(), name])?;
        Ok(dto(&engine_state()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_broker_socket_answers_the_brokers_routes_only() {
        for ok in [
            "/broker/call",
            "/broker/calls/x?wait_ms=5",
            "/broker/services",
            "/whoami",
        ] {
            assert!(socket_allows(SocketScope::Broker, ok), "{ok}");
        }
        for no in ["/processes", "/agents", "/broker", "/projects/1", "/timers"] {
            assert!(!socket_allows(SocketScope::Broker, no), "{no}");
            // Negative control: the control socket takes them.
            assert!(socket_allows(SocketScope::Control, no), "{no}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_keep_list_holds_every_other_project_and_the_cloud_folders() {
        use contain::plan::Keep;
        let keep = keep_list(
            contain::plan::HostOs::Unix,
            Some(Path::new("/home/p")),
            &[PathBuf::from("/home/p/.config/chappa-ai")],
            &[
                PathBuf::from("/home/p/code/a"),
                PathBuf::from("/home/p/code/b"),
            ],
            &[PathBuf::from("/home/p/code/a")],
            &[],
        );
        assert!(keep.contains(&Keep::Home("/home/p".into())));
        assert!(keep.contains(&Keep::Private("/home/p/.azure".into())));
        assert!(keep.contains(&Keep::Private("/home/p/.kube".into())));
        assert!(keep.contains(&Keep::Private("/home/p/.local/share/containers".into())));
        assert!(keep.contains(&Keep::Private("/home/p/.config/chappa-ai".into())));
        assert!(keep.contains(&Keep::Private("/home/p/code/b".into())));
        assert!(!keep.contains(&Keep::Private("/home/p/code/a".into())));
    }

    /// The Windows keep list, checked by the plan's Windows path rules (run
    /// on every OS: both are string functions).
    #[test]
    fn on_windows_the_app_data_folders_and_cloud_clis_are_kept_from_the_worktree() {
        use contain::plan::{host_path, HostOs, Keep};
        let home = Path::new(r"C:\Users\p");
        let extra = windows_extra_keep(
            Some(home),
            Some(Path::new(r"C:\Users\p\AppData\Roaming")),
            Some(Path::new(r"C:\Users\p\AppData\Local")),
        );
        let keep = keep_list(
            HostOs::Windows,
            Some(home),
            &[PathBuf::from(
                r"C:\Users\p\AppData\Roaming\com.chappa-ai.desktop",
            )],
            &[PathBuf::from(r"C:\code\a"), PathBuf::from(r"C:\code\b")],
            &[PathBuf::from(r"c:\CODE\a")],
            &extra,
        );
        let covers = |wt: &str| {
            let w = host_path(HostOs::Windows, Path::new(wt)).unwrap();
            keep.iter().any(|k| {
                let (Keep::Home(p) | Keep::Private(p)) = k;
                let kp = host_path(HostOs::Windows, p).unwrap();
                matches!(k, Keep::Private(_)) && (w.within(&kp) || kp.within(&w))
                    || matches!(k, Keep::Home(_)) && kp.within(&w)
            })
        };
        for wt in [
            r"C:\Users\p\.azure",
            r"C:\Users\p\.kube\x",
            r"C:\Users\p\.aws",
            r"C:\Users\p\.config\gcloud",
            r"C:\Users\p\AppData\Roaming\gcloud",
            r"C:\Users\p\.local\share\containers\podman",
            r"C:\Users\p",
            r"C:\Users",
            r"C:\code\b",
        ] {
            assert!(covers(wt), "{wt} is not kept");
        }
        // Negative control: the agent's own project (named another way)
        // and an unrelated folder in the home are not.
        assert!(!covers(r"C:\code\a"));
        assert!(!covers(r"C:\Users\p\code\shop"));
    }

    #[test]
    fn the_helpers_are_found_in_the_bundle_or_a_development_build() {
        let dir = tempfile::tempdir().unwrap();
        let exe_dir = dir.path().join("debug");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("chappa-ai-desktop");
        let dirs = helper_dirs(&exe, "linux-x86_64", "x86_64-unknown-linux-musl", true);
        let err = find_helpers(&dirs, &exe_dir).unwrap_err();
        assert!(err.contains("cargo build --target"), "{err}");
        // Static builds put beside the app by hand: the gateway and the
        // broker, never the app's own MCP server.
        for p in [GATEWAY_PROGRAM, BROKER_PROGRAM, MCP_PROGRAM] {
            std::fs::write(exe_dir.join(p), "x").unwrap();
        }
        let h = find_helpers(&dirs, &exe_dir).unwrap();
        assert_eq!(h.gateway, exe_dir.join(GATEWAY_PROGRAM));
        assert_eq!(h.mcp, None);
        // A development build's cross-compiled folder comes before that.
        let dev = dir.path().join("x86_64-unknown-linux-musl").join("debug");
        std::fs::create_dir_all(&dev).unwrap();
        for p in [GATEWAY_PROGRAM, BROKER_PROGRAM, MCP_PROGRAM] {
            std::fs::write(dev.join(p), "x").unwrap();
        }
        let h = find_helpers(&dirs, &exe_dir).unwrap();
        assert_eq!(h.gateway, dev.join(GATEWAY_PROGRAM));
        assert_eq!(h.mcp, Some(dev.join(MCP_PROGRAM)));
        // The bundle's resources come first (a package's lib folder too).
        let pkg = dir
            .path()
            .join("lib")
            .join("chappa-ai-desktop")
            .join("helpers")
            .join("linux-x86_64");
        assert!(dirs.contains(&pkg));
        let res = exe_dir.join("helpers").join("linux-x86_64");
        std::fs::create_dir_all(&res).unwrap();
        for p in [GATEWAY_PROGRAM, BROKER_PROGRAM, MCP_PROGRAM] {
            std::fs::write(res.join(p), "x").unwrap();
        }
        let h = find_helpers(&dirs, &exe_dir).unwrap();
        assert_eq!(h.broker, res.join(BROKER_PROGRAM));
        assert_eq!(h.mcp, Some(res.join(MCP_PROGRAM)));
    }

    #[test]
    fn a_contained_runtime_needs_an_image_and_plain_host_names() {
        let rt = |image: &str, egress: &[&str]| Runtime::Contained {
            image: image.into(),
            egress: egress.iter().map(|s| (*s).to_owned()).collect(),
            stack_host: None,
            tls_root: None,
            tty: true,
            worktree: Default::default(),
        };
        assert!(validate_runtime(&rt("node:22", &["api.example.com", "*.registry.test"])).is_ok());
        assert!(validate_runtime(&rt("", &[])).is_err());
        assert!(validate_runtime(&rt("--privileged", &[])).is_err());
        assert!(validate_runtime(&rt("node:22", &["http://x"])).is_err());
        assert!(validate_runtime(&rt("node:22", &["*"])).is_err());
    }
}
