//! What a contained agent's containers are started with.
//!
//! [`plan`] turns a [`Spec`] into the engine command lines: the internal
//! network, the gateway container, the agent container and the cleanup.
//! Nothing is mounted that is not a field of [`Spec`], and each field is
//! checked: the worktree may not be (or hold) the person's home, the app's
//! folders or another project; the app-side folders may not sit inside the
//! worktree (the agent could rewrite its own stand-ins on the host); no
//! mount source may be a container-engine socket; variables that would
//! point a client at an engine are refused. Values that are secret (the
//! agent's token, the gateway's link secret) are passed by name only
//! (`-e NAME`), so they never appear on a command line that any local user
//! can read.
//!
//! Host paths are checked as the host spells them ([`HostOs`]): on Windows
//! a drive path compared without regard to case, separators, trailing dots
//! and spaces (all of which Windows ignores), and handed to the engine as
//! the machine VM sees it (`C:\x` is `/mnt/c/x`).

use std::path::{Component, Path, PathBuf};

/// Where the agent's worktree appears inside its container.
pub const WORK_DIR: &str = "/work";
/// The per-agent app sockets (control surface, broker), read-only.
pub const SOCKET_DIR: &str = "/run/chappa";
/// The control socket's file name.
pub const CONTROL_SOCKET_NAME: &str = "control.sock";
/// The broker socket's file name.
pub const BROKER_SOCKET_NAME: &str = "broker.sock";
/// The control surface's socket inside the agent container.
pub const CONTROL_SOCKET: &str = "/run/chappa/control.sock";
/// The broker-only socket inside the agent container.
pub const BROKER_SOCKET: &str = "/run/chappa/broker.sock";
/// The stand-ins, first on PATH, read-only.
pub const STANDIN_DIR: &str = "/opt/chappa/bin";
/// The agent's home: the tool's login volume.
pub const HOME_DIR: &str = "/home/agent";
/// The stack's TLS root certificate (never its key), read-only.
pub const TLS_ROOT: &str = "/etc/chappa/stack-root.pem";
/// The gateway's view of its app-side folder.
pub const GATEWAY_DIR: &str = "/run/chappa-gw";
/// The gateway program inside its container.
pub const GATEWAY_BIN: &str = "/opt/chappa/gateway";
/// The gateway's name on the agent's network.
pub const GATEWAY_HOST: &str = "chappa-gateway";
/// The gateway's egress proxy port.
pub const PROXY_PORT: u16 = 3128;
/// The gateway's link secret, passed to the gateway container by name.
pub const GATEWAY_SECRET_ENV: &str = "CHAPPA_GATEWAY_SECRET";

/// The control socket's variable, read by the MCP server and the broker
/// command inside the container.
pub const CONTROL_SOCKET_ENV: &str = "CHAPPA_AI_CONTROL_SOCKET";
/// The broker socket's variable, read by the broker command and stand-ins.
pub const BROKER_SOCKET_ENV: &str = "CHAPPA_AI_BROKER_SOCKET";

/// Variables an agent's container never gets from its tool or request:
/// each would point a client inside at a container engine (the engine is
/// root-equivalent over the person's files), at the person's own token, or
/// hand the agent the gateway's link secret.
pub const REFUSED_ENV: &[&str] = &[
    "CONTAINER_HOST",
    "CONTAINER_CONNECTION",
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "PODMAN_HOST",
    "CHAPPA_AI_CONTROL_TOKEN_FILE",
    "CHAPPA_AI_CONTROL_ENDPOINT_FILE",
    "CHAPPA_AI_CONTROL_URL",
    GATEWAY_SECRET_ENV,
];

/// File names that are container-engine API sockets. Mounting one hands
/// the container the engine, and with it every file the person can read.
pub const ENGINE_SOCKET_NAMES: &[&str] = &["docker.sock", "podman.sock", "containerd.sock"];

/// How the host spells its paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    /// `/`-rooted paths, compared exactly, mounted as written.
    Unix,
    /// Drive paths (`C:\…`), compared without regard to case, mounted
    /// through the machine VM's drive share (`/mnt/c/…`).
    Windows,
}

impl HostOs {
    /// The host this build runs on.
    pub fn this() -> HostOs {
        if cfg!(windows) {
            HostOs::Windows
        } else {
            HostOs::Unix
        }
    }
}

/// How the gateway reaches the app, and how the agent's sockets get into
/// its container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// Linux hosts: the app's Unix sockets, mounted from the host. The
    /// agent's sockets from `socket_dir`, the gateway's socket and port
    /// list from `gateway_dir`.
    Sockets {
        socket_dir: PathBuf,
        gateway_dir: PathBuf,
    },
    /// The containers run in a VM the host's sockets cannot be mounted
    /// into: the gateway dials the app at `app` (`address:port` as the VM
    /// reaches it) with the secret in [`GATEWAY_SECRET_ENV`], and serves the
    /// agent's two sockets from a volume only the two containers mount.
    Tcp { app: String },
}

/// A folder the worktree must keep away from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keep {
    /// The person's home: the worktree may sit inside it, but may not be
    /// it or hold it.
    Home(PathBuf),
    /// The app's folders, another project, a cloud CLI's config: the
    /// worktree may neither hold it nor sit inside it.
    Private(PathBuf),
}

/// Everything one contained spawn needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// Short, lowercase, `[a-z0-9]` only: names the containers, the
    /// network and the folders.
    pub id: String,
    /// The engine program (`podman`).
    pub engine: String,
    /// How the host spells the paths below.
    pub host: HostOs,
    /// The agent CLI's image.
    pub image: String,
    /// The gateway's base image (small; the gateway program is mounted).
    pub gateway_image: String,
    /// The gateway program on the host (a static Linux build).
    pub gateway_bin: PathBuf,
    /// The agent's worktree, the one folder it may write.
    pub worktree: PathBuf,
    /// The worktree is mounted read-only: the agent reads the code and
    /// writes nothing of the host (a reviewer).
    pub worktree_read_only: bool,
    /// How the gateway and the agent's sockets reach the app.
    pub link: Link,
    /// App side: the stand-ins.
    pub standin_dir: PathBuf,
    /// The tool's login volume (a named volume, never a host folder).
    pub login_volume: String,
    /// The stack's hostname, resolved to the gateway inside.
    pub stack_host: Option<String>,
    /// The stack's TLS root certificate on the host.
    pub tls_root: Option<PathBuf>,
    /// Variables passed by name: their values are in the engine client's
    /// own environment.
    pub env_names: Vec<String>,
    pub program: String,
    pub args: Vec<String>,
    /// A terminal (`-t`) as well as stdin.
    pub tty: bool,
    /// Folders the worktree keeps away from.
    pub keep: Vec<Keep>,
    /// The model servers the person approved for this tool: each gets a
    /// relay container answering `<name>.chappa` on its one port.
    pub models: Vec<ModelRelay>,
}

/// One approved model server, as the container sees it: a name and the
/// port its relay listens on (the real host stays on the app's side).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRelay {
    pub name: String,
    pub port: u16,
}

/// The variable that tells the agent its model servers (`alias:port`,
/// space-separated).
pub const MODEL_SERVERS_ENV: &str = "CHAPPA_MODEL_SERVERS";

/// The engine command lines, each without the engine program itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub network: String,
    pub gateway_name: String,
    pub agent_name: String,
    pub create_network: Vec<String>,
    /// The gateway's own way to the app (TCP link only): a network of its
    /// own the agent is not on.
    pub create_uplink: Option<Vec<String>>,
    pub start_gateway: Vec<String>,
    /// One relay container per approved model server, started after the
    /// gateway.
    pub start_models: Vec<Vec<String>>,
    pub run_agent: Vec<String>,
    /// Run in order when the agent's row ends, whatever happened before.
    pub cleanup: Vec<Vec<String>>,
}

/// The names that start a refusal message.
pub const REFUSAL_LEAD: &str = "contained launch refused:";

fn refuse<T>(why: impl std::fmt::Display) -> Result<T, String> {
    Err(format!("{REFUSAL_LEAD} {why}"))
}

/// `path` with `.` dropped and `..` applied, without touching the disk
/// (callers resolve symlinks first where the path exists).
pub fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `inner` is `outer` or inside it (compared by components).
pub fn within(inner: &Path, outer: &Path) -> bool {
    lexical(inner).starts_with(lexical(outer))
}

// ---- host paths -------------------------------------------------------------

/// An absolute host path taken apart: its components as written (for the
/// mount) and as compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPath {
    /// The drive letter, lowercase (Windows only).
    pub drive: Option<char>,
    /// The components, `.` dropped and `..` applied.
    pub parts: Vec<String>,
    /// The same, as compared (lowercase on Windows).
    pub key: Vec<String>,
}

impl HostPath {
    /// Whether `self` is `outer` or inside it.
    pub fn within(&self, outer: &HostPath) -> bool {
        self.drive == outer.drive && self.key.starts_with(&outer.key)
    }

    fn overlaps(&self, other: &HostPath) -> bool {
        self.within(other) || other.within(self)
    }

    fn is_root(&self) -> bool {
        self.parts.is_empty()
    }
}

/// Whether a Windows path component is a generated short name (`PROGRA~1`):
/// another spelling of a folder that a check by name would not recognise.
fn short_name(part: &str) -> bool {
    part.char_indices().any(|(i, c)| {
        c == '~'
            && part[i + 1..]
                .chars()
                .next()
                .is_some_and(|d| d.is_ascii_digit())
    })
}

/// `p` taken apart as `host` spells it; `None` when it is not an absolute
/// path the checks can compare (relative, a network share, a device, a
/// short name, a stream name).
pub fn host_path(host: HostOs, p: &Path) -> Option<HostPath> {
    let s = p.to_str()?;
    if s.chars().any(|c| c.is_control()) {
        return None;
    }
    let (drive, rest, sep): (Option<char>, &str, &[char]) = match host {
        HostOs::Unix => (None, s.strip_prefix('/')?, &['/']),
        HostOs::Windows => {
            // `\\?\C:\…` is the long form of `C:\…`; any other `\\` path is
            // a share or a device.
            let s = s
                .strip_prefix(r"\\?\")
                .or_else(|| s.strip_prefix("//?/"))
                .unwrap_or(s);
            let mut chars = s.chars();
            let letter = chars.next()?;
            if !letter.is_ascii_alphabetic() || chars.next()? != ':' {
                return None;
            }
            let rest = &s[2..];
            let rest = rest.strip_prefix(['\\', '/'])?;
            (Some(letter.to_ascii_lowercase()), rest, &['\\', '/'])
        }
    };
    let mut parts: Vec<String> = Vec::new();
    for part in rest.split(sep) {
        let part = match host {
            // Windows drops trailing dots and spaces: `.azure.` is `.azure`.
            HostOs::Windows if part != "." && part != ".." => part.trim_end_matches(['.', ' ']),
            _ => part,
        };
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => {
                if host == HostOs::Windows
                    && (p.contains([':', '*', '?', '"', '<', '>', '|']) || short_name(p))
                {
                    return None;
                }
                parts.push(p.to_owned());
            }
        }
    }
    let key = match host {
        HostOs::Unix => parts.clone(),
        HostOs::Windows => parts.iter().map(|p| p.to_lowercase()).collect(),
    };
    Some(HostPath { drive, parts, key })
}

/// The host folders a contained agent's plan mounts that can be, or hold, a
/// folder its start folder lies in: the worktree alone. Every other mount
/// (the stand-ins, the sockets, the gateway program and folder, the TLS
/// root) is refused when it overlaps the worktree ([`plan`]), so none of
/// them is or holds a folder at or above it.
pub fn worktree_mounts(worktree: &Path) -> Vec<PathBuf> {
    vec![worktree.to_path_buf()]
}

/// Whether the container sees host folder `folder` through `mounts` (host
/// folders it mounts): `folder` is one of them or inside one. A path that
/// cannot be compared is seen (it is checked like any other).
pub fn sees(host: HostOs, folder: &Path, mounts: &[PathBuf]) -> bool {
    let Some(f) = host_path(host, folder) else {
        return true;
    };
    mounts.iter().any(|m| match host_path(host, m) {
        Some(m) => f.within(&m),
        None => true,
    })
}

/// How the engine is told to mount host path `p`: as written on a Unix
/// host, through the machine VM's drive share on Windows. Refused when the
/// spelling could be read as more than one path by the engine's `-v`
/// syntax (a `:` or `,` in it).
pub fn mount_source(host: HostOs, p: &Path) -> Result<String, String> {
    let Some(hp) = host_path(host, p) else {
        return refuse(format!(
            "{} is not an absolute path that can be checked and mounted",
            p.display()
        ));
    };
    let joined = hp.parts.join("/");
    let spelled = match hp.drive {
        Some(d) => format!("/mnt/{d}/{joined}"),
        None => format!("/{joined}"),
    };
    if spelled.contains([':', ',']) {
        return refuse(format!(
            "{} cannot be mounted: the engine would read its \":\" or \",\" as a separator",
            p.display()
        ));
    }
    Ok(spelled)
}

// ---- checks -----------------------------------------------------------------

/// Why `id` cannot name the agent's containers.
fn check_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 24
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return refuse(format!(
            "\"{id}\" cannot name a container (a-z, 0-9, at most 24)"
        ));
    }
    Ok(())
}

/// An image or volume name the engine reads as a name, never as an option
/// or as a host path.
fn check_word(what: &str, word: &str) -> Result<(), String> {
    if word.is_empty()
        || word.starts_with('-')
        || word.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return refuse(format!("the {what} \"{word}\" is not a plain name"));
    }
    Ok(())
}

fn check_volume(name: &str) -> Result<(), String> {
    check_word("login volume", name)?;
    // A name with a slash or a leading dot is a host path to the engine:
    // the login would land in (and be read from) the person's files.
    if name.contains('/') || name.contains('\\') || name.starts_with('.') || name.contains(':') {
        return refuse(format!(
            "the login volume \"{name}\" must be a named volume, not a folder"
        ));
    }
    Ok(())
}

fn check_hostname(host: &str) -> Result<(), String> {
    let ok = !host.is_empty()
        && host.len() <= 253
        && !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if !ok {
        return refuse(format!("\"{host}\" is not a hostname"));
    }
    Ok(())
}

/// `address:port` the gateway dials: an IPv4 address or a host name, and a
/// port.
fn check_app_addr(addr: &str) -> Result<(), String> {
    let ok = addr
        .rsplit_once(':')
        .is_some_and(|(h, p)| p.parse::<u16>().is_ok_and(|p| p != 0) && check_hostname(h).is_ok());
    if !ok {
        return refuse(format!("\"{addr}\" is not an address:port for the gateway"));
    }
    Ok(())
}

/// The model relays: plain names, each once, a real port, and never a name
/// the gateway or the stack already answers to.
fn check_models(spec: &Spec) -> Result<(), String> {
    use crate::models::{alias, name_refusal, MAX_ENDPOINTS};
    if spec.models.len() > MAX_ENDPOINTS {
        return refuse(format!("at most {MAX_ENDPOINTS} model servers per agent"));
    }
    for (i, m) in spec.models.iter().enumerate() {
        if let Some(why) = name_refusal(&m.name) {
            return refuse(why);
        }
        if m.port == 0 {
            return refuse(format!("model server {} has no port", m.name));
        }
        if spec.models[..i].iter().any(|o| o.name == m.name) {
            return refuse(format!("model server {} is listed twice", m.name));
        }
        let a = alias(&m.name);
        if a == GATEWAY_HOST
            || spec
                .stack_host
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&a))
        {
            return refuse(format!("{a} is already the gateway's or the stack's name"));
        }
    }
    Ok(())
}

/// The relay container's name for model server `name`.
pub fn model_container(id: &str, name: &str) -> String {
    format!("chappa-mdl-{id}-{name}")
}

/// Whether `path` is (or names) a container-engine socket.
pub fn is_engine_socket(path: &Path) -> bool {
    let text = path.to_string_lossy().to_lowercase();
    let parts: Vec<&str> = text.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let name = parts.last().copied().unwrap_or("");
    ENGINE_SOCKET_NAMES.contains(&name)
        || (name.ends_with(".sock")
            && ["docker", "podman", "containerd"]
                .iter()
                .any(|e| name.contains(e)))
        || parts.contains(&"podman") && parts.contains(&"run")
        // Windows: the engines' named pipes.
        || text.starts_with(r"\\.\pipe\") || text.starts_with("//./pipe/")
}

/// Why a variable name may not be passed into the container.
fn check_env_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('=') || name.chars().any(|c| c.is_control()) {
        return refuse(format!("\"{name}\" is not a variable name"));
    }
    if REFUSED_ENV.iter().any(|r| r.eq_ignore_ascii_case(name)) {
        return refuse(format!(
            "{name} is never passed into a contained agent: it would point a client inside \
             at a container engine, at the app's own files, or at the gateway's secret"
        ));
    }
    Ok(())
}

/// The mount sources of `spec`, as the engine is to be told them.
struct Sources {
    worktree: String,
    standin_dir: String,
    gateway_bin: String,
    tls_root: Option<String>,
    /// Socket link only: the agent's sockets, the gateway's folder.
    socket_dir: Option<String>,
    gateway_dir: Option<String>,
}

/// Check what may be mounted, and where; the spelled mount sources.
fn check_mounts(spec: &Spec) -> Result<Sources, String> {
    let host = spec.host;
    let wt = &spec.worktree;
    let Some(wt_p) = host_path(host, wt) else {
        return refuse(format!(
            "the worktree {} is not an absolute path that can be checked",
            wt.display()
        ));
    };
    if wt_p.is_root() {
        return refuse("the worktree may not be the root of a drive or the file system");
    }
    for keep in &spec.keep {
        let (Keep::Home(p) | Keep::Private(p)) = keep;
        // A folder that cannot be compared is not assumed to be elsewhere.
        let Some(kp) = host_path(host, p) else {
            return refuse(format!(
                "{} cannot be compared with the worktree, so the worktree cannot be checked",
                p.display()
            ));
        };
        match keep {
            Keep::Home(home) => {
                if kp.within(&wt_p) {
                    return refuse(format!(
                        "the worktree {} is or holds the home folder {}",
                        wt.display(),
                        home.display()
                    ));
                }
            }
            Keep::Private(p) => {
                if wt_p.overlaps(&kp) {
                    return refuse(format!(
                        "the worktree {} overlaps {}, which a contained agent may not see",
                        wt.display(),
                        p.display()
                    ));
                }
            }
        }
    }
    let mut app_side: Vec<(&str, &PathBuf)> = vec![
        ("stand-in folder", &spec.standin_dir),
        ("gateway program", &spec.gateway_bin),
    ];
    if let Link::Sockets {
        socket_dir,
        gateway_dir,
    } = &spec.link
    {
        app_side.push(("socket folder", socket_dir));
        app_side.push(("gateway folder", gateway_dir));
    }
    for (what, p) in &app_side {
        let Some(pp) = host_path(host, p) else {
            return refuse(format!(
                "the {what} {} is not an absolute path",
                p.display()
            ));
        };
        if pp.overlaps(&wt_p) {
            return refuse(format!(
                "the {what} {} overlaps the worktree: the agent could change it",
                p.display()
            ));
        }
    }
    let mut all: Vec<&Path> = vec![wt];
    all.extend(app_side.iter().map(|(_, p)| p.as_path()));
    if let Some(root) = &spec.tls_root {
        if host_path(host, root).is_none() {
            return refuse(format!(
                "the TLS root {} is not an absolute path",
                root.display()
            ));
        }
        all.push(root);
    }
    if let Some(s) = all.iter().find(|s| is_engine_socket(s)) {
        return refuse(format!(
            "{} is a container-engine socket and is never mounted",
            s.display()
        ));
    }
    let (socket_dir, gateway_dir) = match &spec.link {
        Link::Sockets {
            socket_dir,
            gateway_dir,
        } => (
            Some(mount_source(host, socket_dir)?),
            Some(mount_source(host, gateway_dir)?),
        ),
        Link::Tcp { .. } => (None, None),
    };
    Ok(Sources {
        worktree: mount_source(host, wt)?,
        standin_dir: mount_source(host, &spec.standin_dir)?,
        gateway_bin: mount_source(host, &spec.gateway_bin)?,
        tls_root: spec
            .tls_root
            .as_ref()
            .map(|r| mount_source(host, r))
            .transpose()?,
        socket_dir,
        gateway_dir,
    })
}

/// A bind mount, spelled for the engine.
fn bind(src: &str, dst: &str, mode: &str) -> String {
    format!("{src}:{dst}:{mode}")
}

/// The options every container of a contained agent gets: no capabilities,
/// no privilege gain, the person's own id inside (so the worktree keeps its
/// owner and the sockets their owner-only mode).
pub(crate) fn hardening() -> Vec<String> {
    [
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--userns=keep-id",
        "--pids-limit=4096",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// The proxy variables: every client that honours them leaves only
/// through the gateway's allowlisted proxy; the stack and the model
/// servers' names go direct (to the gateway's forwarded ports and to the
/// relays).
pub fn proxy_env(stack_host: Option<&str>, models: &[String]) -> Vec<(String, String)> {
    let proxy = format!("http://{GATEWAY_HOST}:{PROXY_PORT}");
    let mut no_proxy = vec![
        GATEWAY_HOST.to_owned(),
        "localhost".into(),
        "127.0.0.1".into(),
    ];
    if let Some(h) = stack_host {
        no_proxy.push(h.to_owned());
    }
    no_proxy.extend(models.iter().cloned());
    let no_proxy = no_proxy.join(",");
    vec![
        ("HTTPS_PROXY".into(), proxy.clone()),
        ("https_proxy".into(), proxy.clone()),
        ("HTTP_PROXY".into(), proxy.clone()),
        ("http_proxy".into(), proxy),
        ("NO_PROXY".into(), no_proxy.clone()),
        ("no_proxy".into(), no_proxy),
    ]
}

/// The volume the gateway serves the agent's sockets in (TCP link).
pub fn socket_volume(id: &str) -> String {
    format!("chappa-sock-{id}")
}

/// The plan for `spec`, or why it may not run.
pub fn plan(spec: &Spec) -> Result<Plan, String> {
    check_id(&spec.id)?;
    check_word("image", &spec.image)?;
    check_word("gateway image", &spec.gateway_image)?;
    check_volume(&spec.login_volume)?;
    if let Some(h) = &spec.stack_host {
        check_hostname(h)?;
    }
    for name in &spec.env_names {
        check_env_name(name)?;
    }
    if let Link::Tcp { app } = &spec.link {
        check_app_addr(app)?;
    }
    check_models(spec)?;
    let src = check_mounts(spec)?;
    if spec.program.trim().is_empty() {
        return refuse("the tool names no program");
    }
    let network = format!("chappa-agent-{}", spec.id);
    let uplink = format!("chappa-up-{}", spec.id);
    let gateway_name = format!("chappa-gw-{}", spec.id);
    let agent_name = format!("chappa-agent-{}", spec.id);
    let sock_volume = socket_volume(&spec.id);
    let label = format!("chappa-ai.agent={}", spec.id);

    let create_network = vec![
        "network".into(),
        "create".into(),
        "--internal".into(),
        "--label".into(),
        label.clone(),
        network.clone(),
    ];
    let create_uplink = matches!(spec.link, Link::Tcp { .. }).then(|| {
        vec![
            "network".into(),
            "create".into(),
            "--label".into(),
            label.clone(),
            uplink.clone(),
        ]
    });

    let mut start_gateway: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--rm".into(),
        "--name".into(),
        gateway_name.clone(),
        "--label".into(),
        label.clone(),
        "--network".into(),
        network.clone(),
    ];
    if create_uplink.is_some() {
        start_gateway.extend(["--network".into(), uplink.clone()]);
    }
    start_gateway.extend(["--network-alias".into(), GATEWAY_HOST.into()]);
    if let Some(h) = &spec.stack_host {
        start_gateway.push("--network-alias".into());
        start_gateway.push(h.clone());
    }
    start_gateway.extend(hardening());
    start_gateway.extend([
        "--read-only".into(),
        // The stack's ports may be below 1024; the gateway holds no
        // capability to bind them otherwise.
        "--sysctl=net.ipv4.ip_unprivileged_port_start=0".into(),
        "-v".into(),
        bind(&src.gateway_bin, GATEWAY_BIN, "ro"),
    ]);
    let gateway_args: Vec<String> = match &spec.link {
        Link::Sockets { .. } => {
            start_gateway.extend([
                "-v".into(),
                bind(src.gateway_dir.as_deref().unwrap_or(""), GATEWAY_DIR, "ro"),
            ]);
            vec![
                "--dir".into(),
                GATEWAY_DIR.into(),
                "--proxy-port".into(),
                PROXY_PORT.to_string(),
            ]
        }
        Link::Tcp { app } => {
            start_gateway.extend([
                "-v".into(),
                // `U`: the volume belongs to the gateway's user (the
                // agent's too), so it can make the sockets owner-only.
                format!("{sock_volume}:{SOCKET_DIR}:U"),
                "-e".into(),
                GATEWAY_SECRET_ENV.into(),
            ]);
            vec![
                "--app".into(),
                app.clone(),
                "--sockets".into(),
                SOCKET_DIR.into(),
                "--proxy-port".into(),
                PROXY_PORT.to_string(),
            ]
        }
    };
    start_gateway.extend([
        "--entrypoint".into(),
        GATEWAY_BIN.into(),
        spec.gateway_image.clone(),
    ]);
    start_gateway.extend(gateway_args);

    // A relay per model server: the gateway program again, listening on
    // that one port under `<name>.chappa` only, its way to the app the
    // gateway's (the same socket folder, or the link and its secret). The
    // agent reaches nothing of the network it relays to.
    let start_models: Vec<Vec<String>> = spec
        .models
        .iter()
        .map(|m| {
            let mut r: Vec<String> = vec![
                "run".into(),
                "-d".into(),
                "--rm".into(),
                "--name".into(),
                model_container(&spec.id, &m.name),
                "--label".into(),
                label.clone(),
                "--network".into(),
                network.clone(),
            ];
            if create_uplink.is_some() {
                r.extend(["--network".into(), uplink.clone()]);
            }
            r.extend(["--network-alias".into(), crate::models::alias(&m.name)]);
            r.extend(hardening());
            r.extend([
                "--read-only".into(),
                "--sysctl=net.ipv4.ip_unprivileged_port_start=0".into(),
                "-v".into(),
                bind(&src.gateway_bin, GATEWAY_BIN, "ro"),
            ]);
            let link_args: Vec<String> = match &spec.link {
                Link::Sockets { .. } => {
                    r.extend([
                        "-v".into(),
                        bind(src.gateway_dir.as_deref().unwrap_or(""), GATEWAY_DIR, "ro"),
                    ]);
                    vec!["--dir".into(), GATEWAY_DIR.into()]
                }
                Link::Tcp { app } => {
                    r.extend(["-e".into(), GATEWAY_SECRET_ENV.into()]);
                    vec!["--app".into(), app.clone()]
                }
            };
            r.extend([
                "--entrypoint".into(),
                GATEWAY_BIN.into(),
                spec.gateway_image.clone(),
            ]);
            r.extend(link_args);
            r.extend(["--model".into(), format!("{}:{}", m.name, m.port)]);
            r
        })
        .collect();
    let model_aliases: Vec<String> = spec
        .models
        .iter()
        .map(|m| crate::models::alias(&m.name))
        .collect();

    let mut run_agent: Vec<String> = vec![
        "run".into(),
        "--rm".into(),
        if spec.tty { "-it" } else { "-i" }.into(),
        "--name".into(),
        agent_name.clone(),
        "--label".into(),
        label,
        "--network".into(),
        network.clone(),
    ];
    run_agent.extend(hardening());
    let sockets = match &src.socket_dir {
        Some(dir) => bind(dir, SOCKET_DIR, "ro"),
        None => format!("{sock_volume}:{SOCKET_DIR}:ro"),
    };
    run_agent.extend([
        "-v".into(),
        bind(
            &src.worktree,
            WORK_DIR,
            if spec.worktree_read_only { "ro" } else { "rw" },
        ),
        "-v".into(),
        sockets,
        "-v".into(),
        bind(&src.standin_dir, STANDIN_DIR, "ro"),
        "-v".into(),
        // `U`: the volume belongs to the agent's id inside, so its CLI can
        // write its login there.
        format!("{}:{HOME_DIR}:U", spec.login_volume),
    ]);
    if let Some(root) = &src.tls_root {
        run_agent.push("-v".into());
        run_agent.push(bind(root, TLS_ROOT, "ro"));
    }
    run_agent.extend(["-w".into(), WORK_DIR.into()]);
    let mut fixed: Vec<(String, String)> = vec![
        ("HOME".into(), HOME_DIR.into()),
        (
            "PATH".into(),
            format!("{STANDIN_DIR}:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"),
        ),
        (CONTROL_SOCKET_ENV.into(), CONTROL_SOCKET.into()),
        (BROKER_SOCKET_ENV.into(), BROKER_SOCKET.into()),
        // Git asks the broker's helper for any credential (the helper
        // never hands one out; see the stand-ins).
        ("GIT_CONFIG_COUNT".into(), "1".into()),
        ("GIT_CONFIG_KEY_0".into(), "credential.helper".into()),
        (
            "GIT_CONFIG_VALUE_0".into(),
            format!("{STANDIN_DIR}/{}", crate::standins::GIT_HELPER),
        ),
    ];
    fixed.extend(proxy_env(spec.stack_host.as_deref(), &model_aliases));
    if !spec.models.is_empty() {
        let servers: Vec<String> = spec
            .models
            .iter()
            .map(|m| format!("{}:{}", crate::models::alias(&m.name), m.port))
            .collect();
        fixed.push((MODEL_SERVERS_ENV.into(), servers.join(" ")));
    }
    if spec.tls_root.is_some() {
        fixed.push(("NODE_EXTRA_CA_CERTS".into(), TLS_ROOT.into()));
        fixed.push(("CHAPPA_STACK_ROOT_CA".into(), TLS_ROOT.into()));
    }
    for (k, v) in &fixed {
        run_agent.push("-e".into());
        run_agent.push(format!("{k}={v}"));
    }
    for name in &spec.env_names {
        if fixed.iter().any(|(k, _)| k == name) {
            continue;
        }
        run_agent.push("-e".into());
        run_agent.push(name.clone());
    }
    run_agent.push(spec.image.clone());
    run_agent.push(spec.program.clone());
    run_agent.extend(spec.args.iter().cloned());

    let mut cleanup = vec![
        vec![
            "rm".into(),
            "-f".into(),
            "-t".into(),
            "0".into(),
            agent_name.clone(),
        ],
        vec![
            "rm".into(),
            "-f".into(),
            "-t".into(),
            "0".into(),
            gateway_name.clone(),
        ],
    ];
    for m in &spec.models {
        cleanup.push(vec![
            "rm".into(),
            "-f".into(),
            "-t".into(),
            "0".into(),
            model_container(&spec.id, &m.name),
        ]);
    }
    cleanup.push(vec![
        "network".into(),
        "rm".into(),
        "-f".into(),
        network.clone(),
    ]);
    if create_uplink.is_some() {
        cleanup.push(vec!["network".into(), "rm".into(), "-f".into(), uplink]);
        cleanup.push(vec!["volume".into(), "rm".into(), "-f".into(), sock_volume]);
    }
    Ok(Plan {
        network,
        gateway_name,
        agent_name,
        create_network,
        create_uplink,
        start_gateway,
        start_models,
        run_agent,
        cleanup,
    })
}

/// Why a file may not be mounted as the stack's TLS root: it must be a
/// certificate, never a private key.
pub fn check_tls_root(text: &str) -> Result<(), String> {
    if text.contains("PRIVATE KEY") {
        return refuse("the stack's TLS root holds a private key; only the certificate is mounted");
    }
    if !text.contains("BEGIN CERTIFICATE") {
        return refuse("the stack's TLS root is not a PEM certificate");
    }
    Ok(())
}

/// The login volume of a contained tool: one per tool, never shared with
/// the person's own CLI config.
pub fn login_volume(tool_id: u32) -> String {
    format!("chappa-login-{tool_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            id: "a1b2c3".into(),
            engine: "podman".into(),
            host: HostOs::Unix,
            image: "docker.io/library/node:22".into(),
            gateway_image: "docker.io/library/alpine:3.20".into(),
            gateway_bin: "/opt/app/chappa-gateway".into(),
            worktree: "/home/p/code/shop".into(),
            worktree_read_only: false,
            link: Link::Sockets {
                socket_dir: "/run/user/1000/chappa/a1b2c3/sock".into(),
                gateway_dir: "/run/user/1000/chappa/a1b2c3/gw".into(),
            },
            standin_dir: "/run/user/1000/chappa/a1b2c3/bin".into(),
            login_volume: "chappa-login-4".into(),
            stack_host: Some("shop.local".into()),
            tls_root: None,
            env_names: vec!["CHAPPA_AI_CONTROL_TOKEN".into()],
            program: "claude".into(),
            args: vec!["--model".into(), "x".into()],
            tty: true,
            keep: vec![
                Keep::Home("/home/p".into()),
                Keep::Private("/home/p/.config/chappa-ai".into()),
                Keep::Private("/home/p/code/other".into()),
                Keep::Private("/home/p/.azure".into()),
            ],
            models: Vec::new(),
        }
    }

    /// The same agent on a Windows host, over the TCP link.
    fn win_spec() -> Spec {
        Spec {
            host: HostOs::Windows,
            gateway_bin: r"C:\Program Files\chappa-ai\helpers\linux-x86_64\chappa-gateway".into(),
            worktree: r"C:\Users\p\code\shop".into(),
            link: Link::Tcp {
                app: "172.20.80.1:50123".into(),
            },
            standin_dir: r"C:\Users\p\AppData\Local\chappa-ai\contained\ca1b2c3\bin".into(),
            keep: vec![
                Keep::Home(r"C:\Users\p".into()),
                Keep::Private(r"C:\Users\p\AppData".into()),
                Keep::Private(r"C:\Users\p\AppData\Roaming".into()),
                Keep::Private(r"C:\Users\p\AppData\Local".into()),
                Keep::Private(r"C:\Users\p\code\other".into()),
                Keep::Private(r"C:\Users\p\.azure".into()),
                Keep::Private(r"C:\Users\p\.config\gcloud".into()),
                Keep::Private(r"C:\Users\p\.local\share\containers".into()),
            ],
            ..spec()
        }
    }

    fn mounts(argv: &[String]) -> Vec<String> {
        argv.windows(2)
            .filter(|w| w[0] == "-v")
            .map(|w| w[1].clone())
            .collect()
    }

    #[test]
    fn a_contained_agent_mounts_only_its_worktree_writable_and_the_app_side_read_only() {
        let p = plan(&spec()).unwrap();
        let m = mounts(&p.run_agent);
        assert_eq!(
            m,
            vec![
                "/home/p/code/shop:/work:rw",
                "/run/user/1000/chappa/a1b2c3/sock:/run/chappa:ro",
                "/run/user/1000/chappa/a1b2c3/bin:/opt/chappa/bin:ro",
                "chappa-login-4:/home/agent:U",
            ]
        );
        // Negative control: the only writable host folder is the worktree.
        let writable: Vec<&String> = m.iter().filter(|v| v.ends_with(":rw")).collect();
        assert_eq!(writable, vec!["/home/p/code/shop:/work:rw"]);
        assert!(!m
            .iter()
            .any(|v| v.starts_with("/home/p:") || v.contains(".config")));
        assert!(p.run_agent.contains(&"--cap-drop=ALL".to_owned()));
        assert!(p
            .run_agent
            .contains(&"--security-opt=no-new-privileges".to_owned()));
        let net = p.run_agent.iter().position(|w| w == "--network").unwrap();
        assert_eq!(p.run_agent[net + 1], p.network);
        assert_eq!(
            p.create_network[..3],
            ["network".to_owned(), "create".into(), "--internal".into()]
        );
        assert_eq!(p.create_uplink, None);
        // The image comes after every option and the program after it.
        let image = p
            .run_agent
            .iter()
            .position(|w| w == "docker.io/library/node:22")
            .unwrap();
        assert_eq!(p.run_agent[image + 1], "claude");
        assert_eq!(p.run_agent.last().unwrap(), "x");
    }

    /// The folders above the worktree are never inside a mount: of every
    /// host folder the plan mounts, only the worktree is at or above the
    /// worktree, and an app-side folder that holds it is refused. So the
    /// worktree's own mount decides what a contained agent sees above it.
    #[test]
    fn no_mount_of_a_contained_plan_reaches_a_folder_above_the_worktree() {
        let unix_above = ["/home/p/code", "/home/p", "/home", "/"];
        let win_above = [r"C:\Users\p\code", r"C:\Users\p", r"C:\Users", r"C:\"];
        for (s, above) in [(spec(), unix_above), (win_spec(), win_above)] {
            let p = plan(&s).unwrap();
            let above: Vec<PathBuf> = above.iter().map(PathBuf::from).collect();
            for v in mounts(&p.run_agent) {
                let src = v.split(':').next().unwrap();
                if !src.starts_with('/') {
                    continue;
                }
                let spelled_wt = mount_source(s.host, &s.worktree).unwrap();
                if src == spelled_wt {
                    continue;
                }
                // Every other source sits apart from the worktree.
                assert!(
                    !spelled_wt.starts_with(&format!("{src}/")),
                    "{v} holds the worktree"
                );
            }
            let m = worktree_mounts(&s.worktree);
            assert!(sees(s.host, &s.worktree, &m));
            let sep = if s.host == HostOs::Unix { "/" } else { "\\" };
            let sub = PathBuf::from(format!("{}{sep}sub", s.worktree.display()));
            assert!(sees(s.host, &sub, &m));
            for a in &above {
                assert!(!sees(s.host, a, &m), "{}", a.display());
                // Negative control: a mount of the folder above sees it.
                assert!(sees(s.host, a, std::slice::from_ref(a)));
            }
            // An app-side folder that holds the worktree is refused.
            let wide = Spec {
                standin_dir: above[0].clone(),
                ..s.clone()
            };
            assert!(plan(&wide).is_err());
        }
    }

    /// A folder or a mount that cannot be compared counts as seen, so the
    /// agent-files check reads it rather than skipping it.
    #[test]
    fn a_path_that_cannot_be_compared_counts_as_seen_by_the_container() {
        let mounts = vec![PathBuf::from("/home/p/code/shop")];
        assert!(sees(HostOs::Unix, Path::new("relative/folder"), &mounts));
        assert!(sees(
            HostOs::Windows,
            Path::new(r"\\server\share\x"),
            &mounts
        ));
        assert!(sees(
            HostOs::Unix,
            Path::new("/home/p"),
            &[PathBuf::from("not/absolute")]
        ));
        // Negative control: a comparable folder outside every mount is not.
        assert!(!sees(HostOs::Unix, Path::new("/home/p"), &mounts));
    }

    /// A read-only worktree leaves the agent no writable host folder at all;
    /// everything else of the plan stays as it is (the negative control: the
    /// same spec writable mounts it `rw`).
    #[test]
    fn a_read_only_worktree_is_mounted_read_only_and_nothing_else_changes() {
        let writable = plan(&spec()).unwrap();
        let ro = plan(&Spec {
            worktree_read_only: true,
            ..spec()
        })
        .unwrap();
        let m = mounts(&ro.run_agent);
        assert_eq!(m[0], "/home/p/code/shop:/work:ro");
        assert!(!m.iter().any(|v| v.ends_with(":rw")), "{m:?}");
        assert_eq!(mounts(&writable.run_agent)[0], "/home/p/code/shop:/work:rw");
        let same: Vec<String> = ro
            .run_agent
            .iter()
            .map(|w| w.replace("/work:ro", "/work:rw"))
            .collect();
        assert_eq!(same, writable.run_agent);
        // On a Windows host too.
        let win = plan(&Spec {
            worktree_read_only: true,
            ..win_spec()
        })
        .unwrap();
        assert_eq!(
            mounts(&win.run_agent)[0],
            "/mnt/c/Users/p/code/shop:/work:ro"
        );
    }

    #[test]
    fn the_token_is_passed_by_name_and_engine_variables_are_refused() {
        let p = plan(&spec()).unwrap();
        assert!(p.run_agent.contains(&"CHAPPA_AI_CONTROL_TOKEN".to_owned()));
        assert!(!p
            .run_agent
            .iter()
            .any(|w| w.starts_with("CHAPPA_AI_CONTROL_TOKEN=")));
        for name in [
            "DOCKER_HOST",
            "CONTAINER_HOST",
            "chappa_ai_control_token_file",
            "CHAPPA_GATEWAY_SECRET",
        ] {
            let mut s = spec();
            s.env_names.push(name.into());
            let err = plan(&s).unwrap_err();
            assert!(err.starts_with(REFUSAL_LEAD), "{name}: {err}");
        }
    }

    #[test]
    fn a_worktree_that_is_or_holds_a_private_folder_is_refused() {
        // The home itself, its parent, the root.
        for wt in ["/home/p", "/home", "/", "/home/p/code/../"] {
            let mut s = spec();
            s.worktree = wt.into();
            assert!(plan(&s).is_err(), "{wt} was accepted");
            // The home rule on its own, with nothing private under it.
            s.keep = vec![Keep::Home("/home/p".into())];
            assert!(plan(&s).is_err(), "{wt} was accepted beside the home alone");
        }
        // Negative control: inside the home is fine.
        let mut s = spec();
        s.keep = vec![Keep::Home("/home/p".into())];
        s.worktree = "/home/p/code/shop".into();
        assert!(plan(&s).is_ok());
        // Holding or inside the app's folders, another project, a cloud
        // CLI's config.
        for wt in [
            "/home/p/.config",
            "/home/p/.config/chappa-ai/x",
            "/home/p/code/other",
            "/home/p/code/other/sub",
            "/home/p/code",
            "/home/p/.azure",
        ] {
            let mut s = spec();
            s.worktree = wt.into();
            let err = plan(&s).unwrap_err();
            assert!(err.contains("overlaps"), "{wt}: {err}");
        }
        // Negative control: a sibling folder of another project is fine.
        let mut s = spec();
        s.worktree = "/home/p/code/other-wt".into();
        assert!(plan(&s).is_ok());
    }

    #[test]
    fn an_engine_socket_is_never_mounted() {
        let mut s = spec();
        s.tls_root = Some("/run/user/1000/podman/podman.sock".into());
        assert!(plan(&s).unwrap_err().contains("container-engine socket"));
        let mut s = spec();
        s.tls_root = Some("/var/run/docker.sock".into());
        assert!(plan(&s).unwrap_err().contains("container-engine socket"));
        let mut s = spec();
        s.link = Link::Sockets {
            socket_dir: "/run/user/1000/podman".into(),
            gateway_dir: "/run/user/1000/chappa/a1b2c3/gw".into(),
        };
        assert!(plan(&s).is_err());
        // Windows: the machine's API socket and the engines' pipes.
        let mut s = win_spec();
        s.tls_root = Some(
            r"C:\Users\p\.local\share\containers\podman\machine\podman-machine-default-api.sock"
                .into(),
        );
        assert!(plan(&s).unwrap_err().contains("container-engine socket"));
        assert!(is_engine_socket(Path::new(r"\\.\pipe\docker_engine")));
        // Negative control: a certificate file mounts.
        let mut s = spec();
        s.tls_root = Some("/home/p/certs/root.pem".into());
        let p = plan(&s).unwrap();
        assert!(mounts(&p.run_agent)
            .contains(&"/home/p/certs/root.pem:/etc/chappa/stack-root.pem:ro".to_owned()));
        // Nothing in any plan names an engine socket.
        for argv in [&p.run_agent, &p.start_gateway] {
            assert!(!argv
                .iter()
                .any(|w| w.contains(".sock:") && !w.contains("/run/chappa")));
        }
    }

    #[test]
    fn app_side_folders_inside_the_worktree_are_refused() {
        let mut s = spec();
        s.standin_dir = "/home/p/code/shop/.bin".into();
        assert!(plan(&s).unwrap_err().contains("stand-in folder"));
        let mut s = spec();
        s.link = Link::Sockets {
            socket_dir: "/home/p/code/shop/s".into(),
            gateway_dir: "/run/user/1000/chappa/a1b2c3/gw".into(),
        };
        assert!(plan(&s).unwrap_err().contains("socket folder"));
        // The same on Windows, spelled another way.
        let mut s = win_spec();
        s.standin_dir = r"c:/users/P/Code/Shop/.bin".into();
        assert!(plan(&s).unwrap_err().contains("stand-in folder"));
    }

    #[test]
    fn names_that_the_engine_would_read_as_options_or_paths_are_refused() {
        let mut s = spec();
        s.image = "--privileged".into();
        assert!(plan(&s).is_err());
        let mut s = spec();
        s.login_volume = "/home/p/.claude".into();
        assert!(plan(&s).unwrap_err().contains("named volume"));
        let mut s = spec();
        s.login_volume = "./x".into();
        assert!(plan(&s).is_err());
        let mut s = spec();
        s.id = "Bad-Id".into();
        assert!(plan(&s).is_err());
        let mut s = spec();
        s.stack_host = Some("-x".into());
        assert!(plan(&s).is_err());
        // A worktree whose name the engine would split into another mount.
        let mut s = spec();
        s.worktree = "/home/p/code/a:/home/p/.ssh".into();
        assert!(plan(&s).is_err());
        let mut s = win_spec();
        s.link = Link::Tcp {
            app: "--privileged:1".into(),
        };
        assert!(plan(&s).is_err());
    }

    #[test]
    fn the_gateway_is_on_the_internal_network_only_and_answers_for_the_stack_host() {
        let p = plan(&spec()).unwrap();
        let g = &p.start_gateway;
        assert_eq!(g.iter().filter(|w| *w == "--network").count(), 1);
        let i = g.iter().position(|w| w == "--network").unwrap();
        assert_eq!(g[i + 1], p.network);
        let aliases: Vec<&String> = g
            .windows(2)
            .filter(|w| w[0] == "--network-alias")
            .map(|w| &w[1])
            .collect();
        assert_eq!(aliases, vec![GATEWAY_HOST, "shop.local"]);
        assert_eq!(
            mounts(g),
            vec![
                "/opt/app/chappa-gateway:/opt/chappa/gateway:ro",
                "/run/user/1000/chappa/a1b2c3/gw:/run/chappa-gw:ro",
            ]
        );
        assert!(g.contains(&"--read-only".to_owned()));
        // The agent's proxy is the gateway; the stack host goes direct.
        let env: Vec<&String> = p
            .run_agent
            .windows(2)
            .filter(|w| w[0] == "-e")
            .map(|w| &w[1])
            .collect();
        assert!(env.contains(&&"HTTPS_PROXY=http://chappa-gateway:3128".to_owned()));
        assert!(env
            .iter()
            .any(|e| e.starts_with("NO_PROXY=") && e.contains("shop.local")));
        assert_eq!(p.cleanup.len(), 3);
    }

    /// A model server is a relay container of its own, answering only its
    /// `<name>.chappa` alias on its one port, on the agent's internal
    /// network (and, over the TCP link, the uplink the gateway has); the
    /// agent's network and mounts are unchanged by it, and the relay holds
    /// no host address: the app decides where `MODEL <name>` goes.
    #[test]
    fn a_model_server_is_reached_only_through_its_own_relay_under_its_name() {
        let relay = |name: &str, port| ModelRelay {
            name: name.into(),
            port,
        };
        let mut s = spec();
        let before = plan(&s).unwrap();
        s.models = vec![relay("models", 4000), relay("gpu", 8888)];
        let p = plan(&s).unwrap();
        assert_eq!(p.start_models.len(), 2);
        let r = &p.start_models[0];
        let aliases: Vec<&String> = r
            .windows(2)
            .filter(|w| w[0] == "--network-alias")
            .map(|w| &w[1])
            .collect();
        assert_eq!(aliases, vec!["models.chappa"]);
        let nets: Vec<&String> = r
            .windows(2)
            .filter(|w| w[0] == "--network")
            .map(|w| &w[1])
            .collect();
        assert_eq!(nets, vec![&p.network]);
        assert!(r.ends_with(&["--model".to_owned(), "models:4000".to_owned()]));
        assert!(r.contains(&"--cap-drop=ALL".to_owned()) && r.contains(&"--read-only".to_owned()));
        assert_eq!(
            mounts(r),
            vec![
                "/opt/app/chappa-gateway:/opt/chappa/gateway:ro",
                "/run/user/1000/chappa/a1b2c3/gw:/run/chappa-gw:ro",
            ]
        );
        // No address of the network appears anywhere in what is started.
        for argv in p
            .start_models
            .iter()
            .chain([&p.run_agent, &p.start_gateway])
        {
            assert!(!argv.iter().any(|w| w.contains("192.168.")), "{argv:?}");
        }
        // The agent: the same network, the same mounts; the names go
        // around the proxy and are told to it.
        assert_eq!(mounts(&p.run_agent), mounts(&before.run_agent));
        let env: Vec<&String> = p
            .run_agent
            .windows(2)
            .filter(|w| w[0] == "-e")
            .map(|w| &w[1])
            .collect();
        assert!(env.iter().any(|e| e.starts_with("NO_PROXY=")
            && e.contains("models.chappa")
            && e.contains("gpu.chappa")));
        assert!(
            env.contains(&&"CHAPPA_MODEL_SERVERS=models.chappa:4000 gpu.chappa:8888".to_owned())
        );
        // Cleanup removes both relays.
        assert_eq!(p.cleanup.len(), before.cleanup.len() + 2);
        assert!(p
            .cleanup
            .iter()
            .any(|c| c.last() == Some(&model_container(&s.id, "gpu"))));
        // Over the TCP link: the relay dials the app with the secret by name.
        let mut w = win_spec();
        w.models = vec![relay("models", 4000)];
        let p = plan(&w).unwrap();
        let r = &p.start_models[0];
        assert!(r
            .windows(2)
            .any(|x| x[0] == "-e" && x[1] == GATEWAY_SECRET_ENV));
        assert!(!r
            .iter()
            .any(|x| x.starts_with(&format!("{GATEWAY_SECRET_ENV}="))));
        assert!(r
            .windows(2)
            .any(|x| x[0] == "--app" && x[1] == "172.20.80.1:50123"));
        assert_eq!(r.iter().filter(|x| *x == "--network").count(), 2);
        // Refused: a bad name, a name twice, port 0, the stack's own name.
        for bad in [
            vec![relay("Lite", 4000)],
            vec![relay("a.b", 4000)],
            vec![relay("m", 4000), relay("m", 4001)],
            vec![relay("m", 0)],
        ] {
            let mut s = spec();
            s.models = bad;
            assert!(plan(&s).unwrap_err().starts_with(REFUSAL_LEAD));
        }
        let mut s = spec();
        s.stack_host = Some("shop.chappa".into());
        s.models = vec![relay("shop", 80)];
        assert!(plan(&s).is_err());
    }

    #[test]
    fn a_tls_root_is_a_certificate_never_a_key() {
        assert!(
            check_tls_root("-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----\n").is_ok()
        );
        // Key headers built at run time, so no secret scanner reads the
        // fixture as a key.
        let key = |kind: &str| format!("-----BEGIN {kind}{}-----\n", " KEY");
        let cert = "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----\n";
        assert!(check_tls_root(&format!("{cert}{}", key("PRIVATE"))).is_err());
        assert!(check_tls_root(&key("EC PRIVATE")).is_err());
        assert!(check_tls_root("hello").is_err());
    }

    #[test]
    fn over_the_tcp_link_the_gateway_alone_holds_the_secret_and_serves_the_sockets_from_a_volume() {
        let p = plan(&win_spec()).unwrap();
        let g = &p.start_gateway;
        // The gateway: the internal network and an uplink of its own.
        let nets: Vec<&String> = g
            .windows(2)
            .filter(|w| w[0] == "--network")
            .map(|w| &w[1])
            .collect();
        assert_eq!(nets, vec!["chappa-agent-a1b2c3", "chappa-up-a1b2c3"]);
        assert_eq!(
            p.create_uplink.as_deref().unwrap()[..2],
            ["network".to_owned(), "create".into()]
        );
        // The secret by name only, to the gateway only.
        assert!(g
            .windows(2)
            .any(|w| w[0] == "-e" && w[1] == GATEWAY_SECRET_ENV));
        assert!(!g.iter().any(|w| w.starts_with("CHAPPA_GATEWAY_SECRET=")));
        assert!(!p.run_agent.iter().any(|w| w.contains(GATEWAY_SECRET_ENV)));
        assert!(g.ends_with(&[
            "--app".to_owned(),
            "172.20.80.1:50123".into(),
            "--sockets".into(),
            "/run/chappa".into(),
            "--proxy-port".into(),
            "3128".into(),
        ]));
        assert_eq!(
            mounts(g),
            vec![
                "/mnt/c/Program Files/chappa-ai/helpers/linux-x86_64/chappa-gateway:/opt/chappa/gateway:ro",
                "chappa-sock-a1b2c3:/run/chappa:U",
            ]
        );
        // The agent: the internal network only; the socket volume
        // read-only; Windows paths through the machine's drive share.
        assert_eq!(p.run_agent.iter().filter(|w| *w == "--network").count(), 1);
        assert_eq!(
            mounts(&p.run_agent),
            vec![
                "/mnt/c/Users/p/code/shop:/work:rw",
                "chappa-sock-a1b2c3:/run/chappa:ro",
                "/mnt/c/Users/p/AppData/Local/chappa-ai/contained/ca1b2c3/bin:/opt/chappa/bin:ro",
                "chappa-login-4:/home/agent:U",
            ]
        );
        // Everything is removed after: the uplink and the socket volume too.
        assert!(p.cleanup.contains(&vec![
            "network".to_owned(),
            "rm".into(),
            "-f".into(),
            "chappa-up-a1b2c3".into()
        ]));
        assert!(p.cleanup.contains(&vec![
            "volume".to_owned(),
            "rm".into(),
            "-f".into(),
            "chappa-sock-a1b2c3".into()
        ]));
    }

    #[test]
    fn windows_paths_are_compared_as_windows_reads_them() {
        let hp = |s: &str| host_path(HostOs::Windows, Path::new(s));
        let a = hp(r"C:\Users\P\.Azure").unwrap();
        for same in [
            r"c:\users\p\.azure",
            r"C:/Users/p/.azure",
            r"\\?\C:\Users\p\.azure",
            r"C:\Users\p\.azure.",
            r"C:\Users\p\.azure  ",
            r"C:\Users\p\code\..\.azure\.",
        ] {
            assert_eq!(hp(same).unwrap().key, a.key, "{same}");
        }
        // Another drive is elsewhere.
        assert!(!hp(r"D:\Users\p\.azure").unwrap().within(&a));
        // Not comparable: relative, drive-relative, a share, a device, a
        // stream, a short name.
        for no in [
            r"Users\p",
            r"C:Users\p",
            r"\\server\share\p",
            r"\\?\UNC\server\share",
            r"\\.\pipe\x",
            r"C:\Users\p\file.txt:secret",
            r"C:\Users\PERSON~1\code",
        ] {
            assert_eq!(hp(no), None, "{no}");
        }
        assert_eq!(
            mount_source(HostOs::Windows, Path::new(r"\\?\D:\Work\Shop")).unwrap(),
            "/mnt/d/Work/Shop"
        );
    }

    #[test]
    fn the_mount_guards_hold_on_windows_paths() {
        // The home, its parent, a drive root: refused.
        for wt in [r"C:\Users\p", r"c:\users", r"C:\", r"D:\"] {
            let mut s = win_spec();
            s.worktree = wt.into();
            assert!(plan(&s).is_err(), "{wt} was accepted");
        }
        // Inside or holding the app's data folders, a cloud CLI's config,
        // podman's own machine keys, another project, however spelled.
        for wt in [
            r"C:\Users\p\AppData\Roaming\chappa-ai",
            r"C:\Users\p\appdata\local\Temp\x",
            r"C:\Users\P\.AZURE",
            r"C:\Users\p\.azure.\sub",
            r"C:\Users\p\.config",
            r"C:/Users/p/.config/gcloud/configurations",
            r"C:\Users\p\.local\share",
            r"C:\Users\p\code\other\sub",
            r"\\?\C:\Users\p\code",
        ] {
            let mut s = win_spec();
            s.worktree = wt.into();
            let err = plan(&s).unwrap_err();
            assert!(err.contains("overlaps"), "{wt}: {err}");
        }
        // A worktree the checks cannot compare is refused, not let through.
        for wt in [r"C:\Users\PERSON~1\code\shop", r"\\server\share\shop"] {
            let mut s = win_spec();
            s.worktree = wt.into();
            assert!(plan(&s).is_err(), "{wt} was accepted");
        }
        // So is a keep folder the checks cannot compare.
        let mut s = win_spec();
        s.keep
            .push(Keep::Private(r"C:\Users\PERSON~1\.kube".into()));
        assert!(plan(&s).unwrap_err().contains("cannot be compared"));
        // Negative controls: the worktree inside the home, a sibling of
        // another project, another drive.
        for wt in [
            r"C:\Users\p\code\shop",
            r"C:\Users\p\code\other-wt",
            r"D:\work\shop",
        ] {
            let mut s = win_spec();
            s.worktree = wt.into();
            assert!(plan(&s).is_ok(), "{wt} was refused: {:?}", plan(&s));
        }
    }
}
