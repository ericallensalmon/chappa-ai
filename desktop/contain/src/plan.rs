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
//! agent's token) are passed by name only (`-e NAME`), so they never appear
//! on a command line that any local user can read.

use std::path::{Component, Path, PathBuf};

/// Where the agent's worktree appears inside its container.
pub const WORK_DIR: &str = "/work";
/// The per-agent app sockets (control surface, broker), read-only.
pub const SOCKET_DIR: &str = "/run/chappa";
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

/// The control socket's variable, read by the MCP server and the broker
/// command inside the container.
pub const CONTROL_SOCKET_ENV: &str = "CHAPPA_AI_CONTROL_SOCKET";
/// The broker socket's variable, read by the broker command and stand-ins.
pub const BROKER_SOCKET_ENV: &str = "CHAPPA_AI_BROKER_SOCKET";

/// Variables an agent's container never gets from its tool or request:
/// each would point a client inside at a container engine (the engine is
/// root-equivalent over the person's files) or at the person's own token.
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
];

/// File names that are container-engine API sockets. Mounting one hands
/// the container the engine, and with it every file the person can read.
pub const ENGINE_SOCKET_NAMES: &[&str] = &["docker.sock", "podman.sock", "containerd.sock"];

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
    /// The agent CLI's image.
    pub image: String,
    /// The gateway's base image (small; the gateway program is mounted).
    pub gateway_image: String,
    /// The gateway program on the host (a static Linux build).
    pub gateway_bin: PathBuf,
    /// The agent's worktree, the one folder it may write.
    pub worktree: PathBuf,
    /// App side: the control and broker sockets.
    pub socket_dir: PathBuf,
    /// App side: the gateway's socket and its port list.
    pub gateway_dir: PathBuf,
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
}

/// The engine command lines, each without the engine program itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub network: String,
    pub gateway_name: String,
    pub agent_name: String,
    pub create_network: Vec<String>,
    pub start_gateway: Vec<String>,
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

fn overlaps(a: &Path, b: &Path) -> bool {
    within(a, b) || within(b, a)
}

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

/// Whether `path` is (or names) a container-engine socket.
pub fn is_engine_socket(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| ENGINE_SOCKET_NAMES.contains(&n))
        || path.components().any(|c| c.as_os_str() == "podman")
            && path.components().any(|c| c.as_os_str() == "run")
}

/// Why a variable name may not be passed into the container.
fn check_env_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('=') || name.chars().any(|c| c.is_control()) {
        return refuse(format!("\"{name}\" is not a variable name"));
    }
    if REFUSED_ENV.iter().any(|r| r.eq_ignore_ascii_case(name)) {
        return refuse(format!(
            "{name} is never passed into a contained agent: it would point a client inside \
             at a container engine or at the app's own files"
        ));
    }
    Ok(())
}

/// Check what may be mounted, and where.
fn check_mounts(spec: &Spec) -> Result<(), String> {
    let wt = &spec.worktree;
    if !wt.is_absolute() {
        return refuse(format!(
            "the worktree {} is not an absolute path",
            wt.display()
        ));
    }
    if lexical(wt).parent().is_none() {
        return refuse("the worktree may not be the root of the file system");
    }
    for keep in &spec.keep {
        match keep {
            Keep::Home(home) => {
                if within(home, wt) {
                    return refuse(format!(
                        "the worktree {} is or holds the home folder {}",
                        wt.display(),
                        home.display()
                    ));
                }
            }
            Keep::Private(p) => {
                if overlaps(wt, p) {
                    return refuse(format!(
                        "the worktree {} overlaps {}, which a contained agent may not see",
                        wt.display(),
                        p.display()
                    ));
                }
            }
        }
    }
    let app_side = [
        ("socket folder", &spec.socket_dir),
        ("gateway folder", &spec.gateway_dir),
        ("stand-in folder", &spec.standin_dir),
        ("gateway program", &spec.gateway_bin),
    ];
    for (what, p) in app_side {
        if !p.is_absolute() {
            return refuse(format!(
                "the {what} {} is not an absolute path",
                p.display()
            ));
        }
        if overlaps(p, wt) {
            return refuse(format!(
                "the {what} {} overlaps the worktree: the agent could change it",
                p.display()
            ));
        }
    }
    let mut sources: Vec<&Path> = vec![wt];
    sources.extend(app_side.iter().map(|(_, p)| p.as_path()));
    if let Some(root) = &spec.tls_root {
        if !root.is_absolute() {
            return refuse(format!(
                "the TLS root {} is not an absolute path",
                root.display()
            ));
        }
        sources.push(root);
    }
    if let Some(s) = sources.iter().find(|s| is_engine_socket(s)) {
        return refuse(format!(
            "{} is a container-engine socket and is never mounted",
            s.display()
        ));
    }
    Ok(())
}

/// A bind mount, spelled for the engine.
fn bind(src: &Path, dst: &str, mode: &str) -> String {
    format!("{}:{dst}:{mode}", src.display())
}

/// The options every container of a contained agent gets: no capabilities,
/// no privilege gain, the person's own id inside (so the worktree keeps its
/// owner and the sockets their owner-only mode).
fn hardening() -> Vec<String> {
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
/// through the gateway's allowlisted proxy; the stack goes direct to the
/// gateway's forwarded ports.
pub fn proxy_env(stack_host: Option<&str>) -> Vec<(String, String)> {
    let proxy = format!("http://{GATEWAY_HOST}:{PROXY_PORT}");
    let mut no_proxy = vec![
        GATEWAY_HOST.to_owned(),
        "localhost".into(),
        "127.0.0.1".into(),
    ];
    if let Some(h) = stack_host {
        no_proxy.push(h.to_owned());
    }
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
    check_mounts(spec)?;
    if spec.program.trim().is_empty() {
        return refuse("the tool names no program");
    }
    let network = format!("chappa-agent-{}", spec.id);
    let gateway_name = format!("chappa-gw-{}", spec.id);
    let agent_name = format!("chappa-agent-{}", spec.id);
    let label = format!("chappa-ai.agent={}", spec.id);

    let create_network = vec![
        "network".into(),
        "create".into(),
        "--internal".into(),
        "--label".into(),
        label.clone(),
        network.clone(),
    ];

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
        "--network-alias".into(),
        GATEWAY_HOST.into(),
    ];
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
        bind(&spec.gateway_dir, GATEWAY_DIR, "ro"),
        "-v".into(),
        bind(&spec.gateway_bin, GATEWAY_BIN, "ro"),
        "--entrypoint".into(),
        GATEWAY_BIN.into(),
        spec.gateway_image.clone(),
        "--dir".into(),
        GATEWAY_DIR.into(),
        "--proxy-port".into(),
        PROXY_PORT.to_string(),
    ]);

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
    run_agent.extend([
        "-v".into(),
        bind(&spec.worktree, WORK_DIR, "rw"),
        "-v".into(),
        bind(&spec.socket_dir, SOCKET_DIR, "ro"),
        "-v".into(),
        bind(&spec.standin_dir, STANDIN_DIR, "ro"),
        "-v".into(),
        // `U`: the volume belongs to the agent's id inside, so its CLI can
        // write its login there.
        format!("{}:{HOME_DIR}:U", spec.login_volume),
    ]);
    if let Some(root) = &spec.tls_root {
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
    fixed.extend(proxy_env(spec.stack_host.as_deref()));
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

    let cleanup = vec![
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
        vec!["network".into(), "rm".into(), "-f".into(), network.clone()],
    ];
    Ok(Plan {
        network,
        gateway_name,
        agent_name,
        create_network,
        start_gateway,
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

// The plans name Linux host paths: the launch is made on Linux hosts.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            id: "a1b2c3".into(),
            engine: "podman".into(),
            image: "docker.io/library/node:22".into(),
            gateway_image: "docker.io/library/alpine:3.20".into(),
            gateway_bin: "/opt/app/chappa-gateway".into(),
            worktree: "/home/p/code/shop".into(),
            socket_dir: "/run/user/1000/chappa/a1b2c3/sock".into(),
            gateway_dir: "/run/user/1000/chappa/a1b2c3/gw".into(),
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
        // The image comes after every option and the program after it.
        let image = p
            .run_agent
            .iter()
            .position(|w| w == "docker.io/library/node:22")
            .unwrap();
        assert_eq!(p.run_agent[image + 1], "claude");
        assert_eq!(p.run_agent.last().unwrap(), "x");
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
        s.socket_dir = "/run/user/1000/podman".into();
        assert!(plan(&s).is_err());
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
        s.socket_dir = "/home/p/code/shop/s".into();
        assert!(plan(&s).unwrap_err().contains("socket folder"));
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
                "/run/user/1000/chappa/a1b2c3/gw:/run/chappa-gw:ro",
                "/opt/app/chappa-gateway:/opt/chappa/gateway:ro"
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
}
