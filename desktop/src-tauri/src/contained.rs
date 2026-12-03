//! Contained agent tools: the app's half.
//!
//! A tool whose runtime is `contained` starts each agent in a new rootless
//! podman container (the plan and its guards are in the `contain` crate).
//! This module puts a launch together and keeps it alive while the row
//! runs:
//!
//! - two per-agent Unix sockets, mounted read-only into the container:
//!   `control.sock` answers the control surface's routes and `broker.sock`
//!   only the credential broker's. Each takes exactly one token, the
//!   agent's own: the person's token and every other agent's are refused
//!   there, so a socket handed to the wrong place is worth nothing;
//! - the gateway's app side, whose port list follows the stack runner's
//!   list of running components (polled), and whose egress proxy reaches
//!   only the tool's model API and package registry hosts;
//! - the stand-in folder for the broker's declared services;
//! - the network and the gateway container, removed with the agent's
//!   container when the row ends.
//!
//! Linux hosts only in this version. On Windows and macOS podman runs its
//! containers in a machine VM, and a Unix socket on the host cannot be
//! mounted across into it; launches there are refused with that reason.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::agent_tools::{AgentTool, Runtime};
use crate::registry::{Registry, TermId};

/// The container engine (rootless).
pub const ENGINE: &str = "podman";
/// The gateway container's base image: small, it only hosts the mounted
/// gateway program.
pub const GATEWAY_IMAGE: &str = "docker.io/library/alpine:3.20";
/// The gateway program, beside the app's executable (a static Linux build).
pub const GATEWAY_PROGRAM: &str = "chappa-gateway";
/// The broker command, beside the app's executable (a static Linux build):
/// copied into each agent's stand-in folder.
pub const BROKER_PROGRAM: &str = "broker";
/// How often the gateway's port list is brought up to date.
pub const PORT_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// Cloud and engine CLI folders under the person's home that a worktree
/// never holds or sits in (their credentials stay on the host).
pub const CLOUD_DIRS: &[&str] = &[
    ".azure",
    ".kube",
    ".aws",
    ".config/gcloud",
    ".docker",
    ".ssh",
    ".gnupg",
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

// ---- the per-agent sockets --------------------------------------------------

/// What one per-agent socket answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketScope {
    /// Every route the agent's token reaches.
    Control,
    /// The broker's routes, plus who-am-I and the identity check.
    Broker,
}

/// Whether a socket of `scope` takes a request for `path`.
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

/// Who a request on `owner`'s socket is: its agent grant when it presents
/// exactly `owner`'s token, else nobody. The person's token is never taken
/// on an agent's socket, nor another agent's.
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
            .filter(|g| g.process_id == owner)
    })
}

#[cfg(unix)]
pub use unix::{serve_socket, AgentSocket};

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::caller::Caller;
    use crate::control_http::{self, ControlState};
    use std::io::Read as _;

    const WORKERS: usize = 2;
    /// How soon a stopped socket's workers notice.
    const POLL: std::time::Duration = std::time::Duration::from_millis(200);

    /// A per-agent socket being served; dropping it stops it and removes
    /// the file.
    pub struct AgentSocket {
        stop: Arc<AtomicBool>,
        path: PathBuf,
        workers: Vec<std::thread::JoinHandle<()>>,
    }

    impl Drop for AgentSocket {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            for w in self.workers.drain(..) {
                let _ = w.join();
            }
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// Serve `state`'s control surface on a new socket at `path` for the
    /// row `owner`, answering what `scope` allows.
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
        Ok(AgentSocket {
            stop,
            path: path.to_path_buf(),
            workers,
        })
    }

    fn respond(
        state: &ControlState,
        owner: TermId,
        scope: SocketScope,
        mut req: tiny_http::Request,
    ) {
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
}

// ---- sessions ---------------------------------------------------------------

/// Everything one contained agent holds open on the host.
pub struct Session {
    #[cfg(unix)]
    sockets: Vec<AgentSocket>,
    #[cfg(unix)]
    gateway: Option<Arc<contain::host::GatewayHost>>,
    feed_stop: Arc<AtomicBool>,
    engine: Arc<dyn contain::engine::Engine>,
    plan: contain::plan::Plan,
    root: PathBuf,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.feed_stop.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        {
            self.sockets.clear();
            self.gateway = None;
        }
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

    /// End row `id`'s session (sockets, gateway, containers, network).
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
}

/// The folders a contained agent's worktree keeps away from: the home
/// (may hold the worktree, never be it), the app's folders, every other
/// project, the cloud and engine CLIs' folders.
pub fn keep_list(
    home: Option<&Path>,
    app_folders: &[PathBuf],
    all_projects: &[PathBuf],
    own_project: &[PathBuf],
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
    for p in all_projects {
        if !own_project
            .iter()
            .any(|o| contain::plan::lexical(o) == contain::plan::lexical(p))
        {
            keep.push(Keep::Private(p.clone()));
        }
    }
    keep
}

/// Where a contained agent's host-side folders go: the runtime folder
/// when the session has one (short paths: a Unix socket path is limited
/// to about 100 bytes), else the temp folder. Owner-only either way.
#[cfg(target_os = "linux")]
fn runtime_base() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(std::env::temp_dir)
        .join("chappa-ai")
}

/// Put the launch together: refuse what may not run, start the sockets,
/// the gateway and its network, and hand back the engine command line the
/// row's terminal runs (`podman run …`).
#[cfg(target_os = "linux")]
pub fn launch(l: Launch<'_>) -> Result<(String, Vec<String>), String> {
    use contain::plan::{self, REFUSAL_LEAD};
    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt;
    let Runtime::Contained {
        image,
        egress,
        stack_host,
        tls_root,
        tty,
    } = &l.tool.runtime
    else {
        return Err(format!("{REFUSAL_LEAD} not a contained tool"));
    };
    let state = crate::control_http::socket_state().ok_or_else(|| {
        format!("{REFUSAL_LEAD} the control surface is not serving, so the agent could not reach the app")
    })?;
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
        .ok_or_else(|| format!("{REFUSAL_LEAD} the app's own folder is not known"))?;
    let gateway_bin = exe_dir.join(GATEWAY_PROGRAM);
    let broker_bin = exe_dir.join(BROKER_PROGRAM);
    for (what, p) in [
        ("gateway program", &gateway_bin),
        ("broker command", &broker_bin),
    ] {
        if !p.is_file() {
            return Err(format!(
                "{REFUSAL_LEAD} the {what} {} is not beside the app (a static Linux build of it is needed)",
                p.display()
            ));
        }
    }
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
    let home = std::env::var_os("HOME").map(|h| resolved(Path::new(&h)));
    let app: Vec<PathBuf> = crate::run_as::app_folders(l.registry)
        .iter()
        .map(|p| resolved(p))
        .collect();
    let keep = keep_list(home.as_deref(), &app, &all, &own);

    let short = format!(
        "{}{}",
        l.id,
        crate::control_http::random_hex(4).map_err(|e| e.to_string())?
    );
    let root = runtime_base().join(format!("c{short}"));
    let made = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&root)?;
        if let Some(parent) = root.parent() {
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        for d in ["sock", "bin"] {
            std::fs::create_dir_all(root.join(d))?;
            std::fs::set_permissions(root.join(d), std::fs::Permissions::from_mode(0o700))?;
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
    let spec = plan::Spec {
        id: short.clone(),
        engine: ENGINE.into(),
        image: image.clone(),
        gateway_image: GATEWAY_IMAGE.into(),
        gateway_bin,
        worktree: resolved(l.worktree),
        socket_dir: root.join("sock"),
        gateway_dir: root.join("gw"),
        standin_dir: root.join("bin"),
        login_volume: plan::login_volume(l.tool.id),
        stack_host: stack_host.clone(),
        tls_root: tls_root.as_ref().map(PathBuf::from),
        env_names: l.env_names.clone(),
        program: l.program.to_owned(),
        args: l.args.to_vec(),
        tty: *tty,
        keep,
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
    contain::standins::write_dir(&spec.standin_dir, &broker_bin, &map)
        .map_err(|e| fail(format!("{REFUSAL_LEAD} the stand-ins: {e}")))?;

    let sockets = vec![
        serve_socket(
            state.clone(),
            &spec.socket_dir.join("control.sock"),
            l.id,
            SocketScope::Control,
        ),
        serve_socket(
            state.clone(),
            &spec.socket_dir.join("broker.sock"),
            l.id,
            SocketScope::Broker,
        ),
    ]
    .into_iter()
    .collect::<std::io::Result<Vec<_>>>()
    .map_err(|e| fail(format!("{REFUSAL_LEAD} the agent's sockets: {e}")))?;

    let mut reserved = BTreeSet::from([crate::control_http::bind_port()]);
    let bound = crate::control_http::BOUND_PORT.load(Ordering::Relaxed);
    if bound != 0 {
        reserved.insert(bound);
    }
    let gateway = contain::host::GatewayHost::start(contain::host::HostConfig::new(
        spec.gateway_dir.clone(),
        egress.clone(),
        reserved,
    ))
    .map_err(|e| fail(format!("{REFUSAL_LEAD} the gateway's socket: {e}")))?;
    let gateway = Arc::new(gateway);

    let engine: Arc<dyn contain::engine::Engine> = Arc::new(contain::engine::Cli {
        program: ENGINE.into(),
    });
    contain::engine::start(engine.as_ref(), &the_plan)
        .map_err(|e| fail(format!("{REFUSAL_LEAD} {e}")))?;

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

#[cfg(not(target_os = "linux"))]
pub fn launch(_l: Launch<'_>) -> Result<(String, Vec<String>), String> {
    Err(format!(
        "{} contained agents run on Linux hosts with rootless podman in this version: on \
         Windows and macOS podman runs containers in a machine VM, and the agent's sockets \
         cannot be mounted across into it yet",
        contain::plan::REFUSAL_LEAD
    ))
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
            Some(Path::new("/home/p")),
            &[PathBuf::from("/home/p/.config/chappa-ai")],
            &[
                PathBuf::from("/home/p/code/a"),
                PathBuf::from("/home/p/code/b"),
            ],
            &[PathBuf::from("/home/p/code/a")],
        );
        assert!(keep.contains(&Keep::Home("/home/p".into())));
        assert!(keep.contains(&Keep::Private("/home/p/.azure".into())));
        assert!(keep.contains(&Keep::Private("/home/p/.kube".into())));
        assert!(keep.contains(&Keep::Private("/home/p/.config/chappa-ai".into())));
        assert!(keep.contains(&Keep::Private("/home/p/code/b".into())));
        assert!(!keep.contains(&Keep::Private("/home/p/code/a".into())));
    }

    #[test]
    fn a_contained_runtime_needs_an_image_and_plain_host_names() {
        let rt = |image: &str, egress: &[&str]| Runtime::Contained {
            image: image.into(),
            egress: egress.iter().map(|s| (*s).to_owned()).collect(),
            stack_host: None,
            tls_root: None,
            tty: true,
        };
        assert!(validate_runtime(&rt("node:22", &["api.example.com", "*.registry.test"])).is_ok());
        assert!(validate_runtime(&rt("", &[])).is_err());
        assert!(validate_runtime(&rt("--privileged", &[])).is_err());
        assert!(validate_runtime(&rt("node:22", &["http://x"])).is_err());
        assert!(validate_runtime(&rt("node:22", &["*"])).is_err());
    }
}
