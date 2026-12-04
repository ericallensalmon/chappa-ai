//! The engine command lines of one stack job: a fresh source volume the
//! snapshot is loaded into, a fresh output volume, the job's named caches,
//! one container per step, and the cleanup.
//!
//! What a job's container gets is decided here, in one place:
//!
//! - **the source read-only**, the output volume and the caches writable,
//!   and extra host folders only read-only, only inside a folder on the
//!   person's own list, and never the home (or a folder holding it), the
//!   app's folders, another project, a credential folder or an engine
//!   socket ([`check_mounts`]);
//! - **caps**: memory (swap included), CPUs and a process limit on every
//!   step; no capabilities beyond the few a build's file handling needs
//!   (all namespaced under rootless podman), no privilege gain;
//! - **network**: `none`; an internal network with no route out; or the
//!   `registries` network: an internal network whose only peer is a
//!   gateway container that forwards to the app's side, where an HTTPS
//!   `CONNECT` reaches only the hosts on the person's registry list (public
//!   addresses only) and the job's private feeds are served by the app
//!   itself, which adds their token ([`crate::host`]). Linux containers
//!   only: Docker's Windows containers have no internal network, so a
//!   Windows job gets its packages from a Linux restore job instead (see
//!   the app's runner), mounted read-only;
//! - **the running stack** (live-stack test jobs): the same gateway network,
//!   where the gateway also listens on the published ports of the
//!   instance's running components (the app's list, kept current; never one
//!   of the app's own ports) and carries the stack's hostname as an alias;
//! - **folders of the app's own** for this job (its feed configuration,
//!   packages restored for it): read-only, holding only what the app wrote;
//! - nothing of the app's: no engine socket, no token, no variable that
//!   would point a client at an engine ([`crate::plan::REFUSED_ENV`]).

use std::path::{Path, PathBuf};

use crate::plan::{
    host_path, is_engine_socket, mount_source, proxy_env, HostOs, Keep, GATEWAY_BIN, GATEWAY_DIR,
    GATEWAY_HOST, GATEWAY_SECRET_ENV, PROXY_PORT,
};

/// The engine program a job runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Podman,
    Docker,
}

impl Engine {
    pub fn program(self) -> &'static str {
        match self {
            Engine::Podman => "podman",
            Engine::Docker => "docker",
        }
    }
}

/// What the job's containers run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
}

/// Where a job's containers may connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    None,
    Internal,
    /// An internal network with the job's gateway on it ([`JobGateway`]).
    Gateway,
}

/// How a `registries` job's gateway reaches the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobLink {
    /// The gateway folder on a Linux host (its socket and port list),
    /// mounted read-only.
    Socket(PathBuf),
    /// `address:port` as the machine VM reaches the host; the secret goes to
    /// the gateway container by name ([`GATEWAY_SECRET_ENV`], from the
    /// engine client's own variables).
    Tcp(String),
}

/// The gateway of a `registries` job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobGateway {
    /// A small base image; the gateway program is mounted.
    pub image: String,
    /// The gateway program on the host (a static Linux build).
    pub bin: PathBuf,
    pub link: JobLink,
    /// The job reaches the running stack instance: the gateway listens on
    /// the instance's published ports (the app keeps the list), so it may
    /// bind ports below 1024.
    pub stack: bool,
    /// The stack's hostname, resolved to the gateway inside (stack jobs).
    pub stack_host: Option<String>,
}

/// Whether `h` can be a network alias: a host name of letters, digits,
/// `-` and `.`, not starting with `-` or `.`.
pub fn plain_host(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 253
        && !h.starts_with(['-', '.'])
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

/// One step to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub argv: Vec<String>,
    pub timeout_secs: u64,
}

/// Everything one job needs, resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct JobSpec {
    /// `[a-z0-9]`, at most 24: names the volumes, network and containers.
    pub id: String,
    /// Names the caches: one set per stack instance and component
    /// (`[a-z0-9-]`, at most 48).
    pub cache_key: String,
    pub engine: Engine,
    pub os: Os,
    /// How the host spells its paths.
    pub host: HostOs,
    /// Podman runs its containers in a machine VM on this host (Windows):
    /// host folders are mounted through the VM's drive share.
    pub machine: bool,
    /// The image every step runs: its id once resolved.
    pub image: String,
    pub steps: Vec<Step>,
    pub source_at: String,
    pub workdir: String,
    pub output_at: String,
    /// (name, container path).
    pub caches: Vec<(String, String)>,
    /// (host folder, container path), read-only.
    pub mounts: Vec<(PathBuf, String)>,
    /// The person's list of host folders jobs may read.
    pub allowed_mounts: Vec<PathBuf>,
    /// Folders no mount may overlap (or, for the home, hold).
    pub keep: Vec<Keep>,
    pub memory_mb: u32,
    pub cpus: f64,
    pub pids_limit: u32,
    pub network: Network,
    /// With [`Network::Gateway`]: the gateway.
    pub gateway: Option<JobGateway>,
    /// Folders the app made for this job (host folder, container path),
    /// mounted read-only. Not on the person's list: they hold only what the
    /// app wrote (the feeds' configuration, packages restored for the job).
    pub app_mounts: Vec<(PathBuf, String)>,
    pub env: Vec<(String, String)>,
}

/// How the snapshot gets into the source volume. Each runs with the tar
/// stream on its standard input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load {
    /// One command reading the tar from stdin.
    Stdin(Vec<String>),
}

/// How the output volume comes back: commands, the last one writing the
/// tar to its standard output, and the leading folder its member names
/// carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    pub before: Vec<Vec<String>>,
    pub stream: Vec<String>,
    pub after: Vec<Vec<String>>,
    /// A first name part to drop (`out` for `docker cp …:/out -`).
    pub strip: Option<String>,
}

/// One step's container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRun {
    pub name: String,
    pub args: Vec<String>,
    /// The step's own words (the end of `args`).
    pub argv: Vec<String>,
    pub timeout_secs: u64,
}

/// The engine command lines, each without the program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobPlan {
    pub program: String,
    pub source_volume: String,
    pub output_volume: String,
    pub network: Option<String>,
    /// The gateway container's name (`registries` only).
    pub gateway: Option<String>,
    pub create: Vec<Vec<String>>,
    pub load: Load,
    pub steps: Vec<StepRun>,
    pub save: Save,
    /// Removes a step's container (`… <name>` appended).
    pub kill: Vec<String>,
    /// Run in order when the job ends, whatever happened.
    pub cleanup: Vec<Vec<String>>,
}

/// How a refusal starts.
pub const REFUSAL_LEAD: &str = "job refused:";

fn refuse<T>(why: impl std::fmt::Display) -> Result<T, String> {
    Err(format!("{REFUSAL_LEAD} {why}"))
}

/// The label every job container and volume carries.
pub const LABEL: &str = "chappa.job";

/// Capabilities a job keeps: file ownership and modes for package
/// managers and archive tools, and changing to an image's own user.
/// Under rootless podman each holds only inside the user namespace.
pub const KEPT_CAPS: &str = "CHOWN,DAC_OVERRIDE,FOWNER,FSETID,SETGID,SETUID";

fn check_id(what: &str, id: &str, max: usize, dash: bool) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= max
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || (dash && c == '-'));
    if !ok {
        return refuse(format!("\"{id}\" cannot name a job's {what}"));
    }
    Ok(())
}

fn plain(what: &str, word: &str) -> Result<(), String> {
    if word.is_empty()
        || word.starts_with('-')
        || word.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return refuse(format!("the {what} \"{word}\" is not a plain name"));
    }
    Ok(())
}

/// A container path as the engine's `--mount` reads it.
fn container_path(os: Os, what: &str, p: &str) -> Result<(), String> {
    let ok = !p.contains([',', '\n', '\r', '\0', '='])
        && !p.split(['/', '\\']).any(|c| c == "..")
        && match os {
            Os::Linux => p.starts_with('/') && p != "/" && !p.contains(':'),
            Os::Windows => {
                let b = p.as_bytes();
                b.len() > 3
                    && b[0].is_ascii_alphabetic()
                    && b[1] == b':'
                    && (b[2] == b'\\' || b[2] == b'/')
                    && !p[2..].contains(':')
            }
        };
    if !ok {
        return refuse(format!("the {what} `{p}` is not a container path"));
    }
    Ok(())
}

/// How the engine is told a host folder: through the machine VM's drive
/// share for podman on Windows, as written for docker on Windows, as
/// written on a Unix host.
pub fn engine_source(host: HostOs, machine: bool, p: &Path) -> Result<String, String> {
    if host == HostOs::Unix || machine {
        return mount_source(host, p)
            .map_err(|e| e.replacen("contained launch refused:", REFUSAL_LEAD, 1));
    }
    let Some(hp) = host_path(host, p) else {
        return refuse(format!("{} is not an absolute path", p.display()));
    };
    let drive = hp.drive.unwrap_or('c').to_ascii_uppercase();
    let spelled = format!("{drive}:\\{}", hp.parts.join("\\"));
    if spelled.contains([',', '=']) {
        return refuse(format!(
            "{} cannot be mounted: the engine would read its \",\" or \"=\" as a separator",
            p.display()
        ));
    }
    Ok(spelled)
}

/// Check every extra mount; the host folders as the engine is told them.
pub fn check_mounts(spec: &JobSpec) -> Result<Vec<(String, String)>, String> {
    let host = spec.host;
    let mut out = Vec::new();
    for (src, at) in &spec.mounts {
        container_path(spec.os, "mount target", at)?;
        let Some(sp) = host_path(host, src) else {
            return refuse(format!(
                "the mount {} is not an absolute path that can be checked",
                src.display()
            ));
        };
        if sp.parts.is_empty() {
            return refuse("a job never mounts the root of a drive or the file system");
        }
        if is_engine_socket(src) {
            return refuse(format!(
                "{} is a container-engine socket and is never mounted",
                src.display()
            ));
        }
        for keep in &spec.keep {
            let (Keep::Home(k) | Keep::Private(k)) = keep;
            let Some(kp) = host_path(host, k) else {
                return refuse(format!(
                    "{} cannot be compared with the mount, so the mount cannot be checked",
                    k.display()
                ));
            };
            match keep {
                Keep::Home(home) => {
                    if kp.within(&sp) {
                        return refuse(format!(
                            "the mount {} is or holds the home folder {}",
                            src.display(),
                            home.display()
                        ));
                    }
                }
                Keep::Private(p) => {
                    if sp.within(&kp) || kp.within(&sp) {
                        return refuse(format!(
                            "the mount {} overlaps {}, which a job may not see",
                            src.display(),
                            p.display()
                        ));
                    }
                }
            }
        }
        let allowed = spec
            .allowed_mounts
            .iter()
            .any(|a| host_path(host, a).is_some_and(|ap| !ap.parts.is_empty() && sp.within(&ap)));
        if !allowed {
            return refuse(format!(
                "the mount {} is not on your list of folders jobs may read (Settings > Agents)",
                src.display()
            ));
        }
        out.push((engine_source(host, spec.machine, src)?, at.clone()));
    }
    Ok(out)
}

/// The app's own folders for the job, as the engine is told them: each at
/// a container path of its own, never over the source, the output, a cache
/// or an extra mount.
fn check_app_mounts(spec: &JobSpec) -> Result<Vec<(String, String)>, String> {
    let norm = |p: &str| {
        let p = p.replace('\\', "/").trim_end_matches('/').to_owned();
        if spec.os == Os::Windows {
            p.to_ascii_lowercase()
        } else {
            p
        }
    };
    let nested = |a: &str, b: &str| {
        let (a, b) = (norm(a), norm(b));
        a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
    };
    let mut taken: Vec<String> = vec![spec.source_at.clone(), spec.output_at.clone()];
    taken.extend(spec.caches.iter().map(|(_, at)| at.clone()));
    taken.extend(spec.mounts.iter().map(|(_, at)| at.clone()));
    let mut out = Vec::new();
    for (host, at) in &spec.app_mounts {
        container_path(spec.os, "app folder", at)?;
        if let Some(t) = taken.iter().find(|t| nested(t, at)) {
            return refuse(format!("the app's folder at `{at}` overlaps `{t}`"));
        }
        taken.push(at.clone());
        out.push((engine_source(spec.host, spec.machine, host)?, at.clone()));
    }
    Ok(out)
}

/// The variable names a job never gets.
fn check_env(env: &[(String, String)]) -> Result<(), String> {
    for (k, v) in env {
        let shaped = !k.is_empty()
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !k.starts_with(|c: char| c.is_ascii_digit());
        if !shaped || v.contains('\0') {
            return refuse(format!("\"{k}\" is not a variable a job can be given"));
        }
        if crate::plan::REFUSED_ENV
            .iter()
            .any(|r| r.eq_ignore_ascii_case(k))
            || k.eq_ignore_ascii_case("CHAPPA_AI_CONTROL_TOKEN")
            || k.eq_ignore_ascii_case(crate::plan::CONTROL_SOCKET_ENV)
            || k.eq_ignore_ascii_case(crate::plan::BROKER_SOCKET_ENV)
        {
            return refuse(format!(
                "{k} is never set in a job: it would point a client inside at a container engine or at the app"
            ));
        }
    }
    Ok(())
}

fn mount_volume(engine: Engine, volume: &str, at: &str, read_only: bool) -> String {
    let ro = match (read_only, engine) {
        (false, _) => "",
        (true, Engine::Podman) => ",ro=true",
        (true, Engine::Docker) => ",readonly",
    };
    format!("type=volume,source={volume},target={at}{ro}")
}

fn mount_bind(engine: Engine, src: &str, at: &str) -> String {
    let ro = match engine {
        Engine::Podman => ",ro=true",
        Engine::Docker => ",readonly",
    };
    format!("type=bind,source={src},target={at}{ro}")
}

/// The volume a cache lives in: one per stack instance, component and name.
pub fn cache_volume(cache_key: &str, name: &str) -> String {
    format!("chappa-cache-{cache_key}-{}", name.to_ascii_lowercase())
}

/// The plan for `spec`, or why it may not run.
pub fn plan(spec: &JobSpec) -> Result<JobPlan, String> {
    check_id("volumes", &spec.id, 24, false)?;
    check_id("caches", &spec.cache_key, 48, true)?;
    plain("image", &spec.image)?;
    if spec.engine == Engine::Podman && spec.os == Os::Windows {
        return refuse("podman runs Linux containers only");
    }
    if spec.network == Network::Internal && spec.os == Os::Windows {
        return refuse(
            "an internal network is not offered for Windows containers; use `network: none`",
        );
    }
    if spec.network == Network::Gateway {
        if spec.os == Os::Windows {
            return refuse(
                "Windows containers reach no registry (Docker gives them no internal network); \
                 restore their packages with a Linux `restore` job",
            );
        }
        if spec.engine != Engine::Podman {
            return refuse("the registries network runs under rootless podman only");
        }
        if spec.gateway.is_none() {
            return refuse("the registries network needs the app's gateway");
        }
    }
    if spec.steps.is_empty() {
        return refuse("a job needs at least one step");
    }
    if !(64..=65_536).contains(&spec.memory_mb) {
        return refuse(format!(
            "{} MB of memory is outside what a job may have",
            spec.memory_mb
        ));
    }
    if !(spec.cpus.is_finite() && (0.1..=64.0).contains(&spec.cpus)) {
        return refuse(format!("{} CPUs is outside what a job may have", spec.cpus));
    }
    if spec.pids_limit == 0 {
        return refuse("a job always has a process limit");
    }
    container_path(spec.os, "source", &spec.source_at)?;
    container_path(spec.os, "output", &spec.output_at)?;
    container_path(spec.os, "workdir", &spec.workdir)?;
    for (name, at) in &spec.caches {
        check_id(
            "cache",
            &name.to_ascii_lowercase().replace(['.', '_'], "-"),
            40,
            true,
        )
        .map_err(|_| format!("{REFUSAL_LEAD} the cache name \"{name}\" is not plain"))?;
        container_path(spec.os, "cache", at)?;
    }
    check_env(&spec.env)?;
    let mounts = check_mounts(spec)?;
    let app_mounts = check_app_mounts(spec)?;
    for s in &spec.steps {
        if s.argv.is_empty() || s.argv[0].is_empty() {
            return refuse("a step has no program");
        }
        if s.timeout_secs == 0 {
            return refuse("every step has a time limit");
        }
    }

    let e = spec.engine;
    let id = &spec.id;
    let src = format!("chappa-job-{id}-src");
    let out = format!("chappa-job-{id}-out");
    let label = format!("{LABEL}={id}");
    let mut create = vec![
        vec![
            "volume".into(),
            "create".into(),
            "--label".into(),
            label.clone(),
            src.clone(),
        ],
        vec![
            "volume".into(),
            "create".into(),
            "--label".into(),
            label.clone(),
            out.clone(),
        ],
    ];
    for (name, _) in &spec.caches {
        // A cache outlives the job: create it when missing (an existing
        // one makes this fail, which the runner ignores).
        create.push(vec![
            "volume".into(),
            "create".into(),
            "--label".into(),
            format!("{LABEL}-cache={}", spec.cache_key),
            cache_volume(&spec.cache_key, name),
        ]);
    }
    let network = match spec.network {
        Network::None => None,
        Network::Internal | Network::Gateway => {
            let n = format!("chappa-job-{id}");
            create.push(vec![
                "network".into(),
                "create".into(),
                "--internal".into(),
                "--label".into(),
                label.clone(),
                n.clone(),
            ]);
            Some(n)
        }
    };
    let mut uplink: Option<String> = None;
    let mut gateway_name: Option<String> = None;
    if let (Network::Gateway, Some(gw), Some(net)) = (spec.network, &spec.gateway, &network) {
        let name = format!("chappa-job-{id}-gw");
        let bin = engine_source(spec.host, spec.machine, &gw.bin)?;
        let mut run: Vec<String> = vec![
            "run".into(),
            "-d".into(),
            "--name".into(),
            name.clone(),
            "--label".into(),
            label.clone(),
            "--network".into(),
            net.clone(),
        ];
        if matches!(gw.link, JobLink::Tcp(_)) {
            // Its own way to the app: a network with a route out, which the
            // job's containers are never on.
            let up = format!("chappa-job-{id}-up");
            create.push(vec![
                "network".into(),
                "create".into(),
                "--label".into(),
                label.clone(),
                up.clone(),
            ]);
            run.extend(["--network".into(), up.clone()]);
            uplink = Some(up);
        }
        run.extend(["--network-alias".into(), GATEWAY_HOST.into()]);
        if gw.stack_host.is_some() && !gw.stack {
            return refuse("the stack's hostname is given only to a job that reaches the stack");
        }
        if let Some(h) = &gw.stack_host {
            if !plain_host(h) {
                return refuse(format!("\"{h}\" is not a host name for the stack"));
            }
            run.extend(["--network-alias".into(), h.clone()]);
        }
        run.extend(crate::plan::hardening());
        if gw.stack {
            // The stack's ports may be below 1024; the gateway holds no
            // capability to bind them otherwise.
            run.push("--sysctl=net.ipv4.ip_unprivileged_port_start=0".into());
        }
        run.extend([
            "--read-only".into(),
            "--memory=256m".into(),
            "-v".into(),
            format!("{bin}:{GATEWAY_BIN}:ro"),
        ]);
        let args: Vec<String> = match &gw.link {
            JobLink::Socket(dir) => {
                let dir = engine_source(spec.host, spec.machine, dir)?;
                run.extend(["-v".into(), format!("{dir}:{GATEWAY_DIR}:ro")]);
                vec!["--dir".into(), GATEWAY_DIR.into()]
            }
            JobLink::Tcp(app) => {
                if app.is_empty() || app.starts_with('-') || app.contains(char::is_whitespace) {
                    return refuse(format!("\"{app}\" is not an address:port for the gateway"));
                }
                run.extend(["-e".into(), GATEWAY_SECRET_ENV.into()]);
                vec!["--app".into(), app.clone()]
            }
        };
        run.extend(["--entrypoint".into(), GATEWAY_BIN.into(), gw.image.clone()]);
        run.extend(args);
        run.extend(["--proxy-port".into(), PROXY_PORT.to_string()]);
        plain("gateway image", &gw.image)?;
        create.push(run);
        gateway_name = Some(name);
    }

    // The options every container of the job gets.
    let mut common: Vec<String> = vec!["--label".into(), label.clone()];
    common.push(format!("--memory={}m", spec.memory_mb));
    if spec.os == Os::Linux {
        common.push(format!("--memory-swap={}m", spec.memory_mb));
    }
    common.push(format!("--cpus={}", spec.cpus));
    match spec.os {
        Os::Linux => {
            common.push(format!("--pids-limit={}", spec.pids_limit));
            common.push("--cap-drop=ALL".into());
            common.push(format!("--cap-add={KEPT_CAPS}"));
            common.push("--security-opt=no-new-privileges".into());
        }
        Os::Windows => {
            // Each container in its own utility VM, not sharing the host's
            // kernel.
            common.push("--isolation=hyperv".into());
        }
    }
    common.push(match &network {
        None => "--network=none".into(),
        Some(n) => format!("--network={n}"),
    });

    let mut steps = Vec::new();
    for (i, s) in spec.steps.iter().enumerate() {
        let name = format!("chappa-job-{id}-{}", i + 1);
        let mut args: Vec<String> =
            vec!["run".into(), "--rm".into(), "--name".into(), name.clone()];
        args.push("--pull=never".into());
        args.extend(common.iter().cloned());
        args.push("--mount".into());
        args.push(mount_volume(e, &src, &spec.source_at, true));
        args.push("--mount".into());
        args.push(mount_volume(e, &out, &spec.output_at, false));
        for (cname, at) in &spec.caches {
            args.push("--mount".into());
            args.push(mount_volume(
                e,
                &cache_volume(&spec.cache_key, cname),
                at,
                false,
            ));
        }
        for (host, at) in &mounts {
            args.push("--mount".into());
            args.push(mount_bind(e, host, at));
        }
        for (host, at) in &app_mounts {
            args.push("--mount".into());
            args.push(mount_bind(e, host, at));
        }
        args.push("-w".into());
        args.push(spec.workdir.clone());
        for (k, v) in &spec.env {
            args.push("-e".into());
            args.push(format!("{k}={v}"));
        }
        if spec.network == Network::Gateway {
            // Every client that honours them leaves only through the
            // gateway's proxy; the feeds and the stack (on the gateway) go
            // direct.
            let stack_host = spec.gateway.as_ref().and_then(|g| g.stack_host.as_deref());
            for (k, v) in proxy_env(stack_host, &[]) {
                args.push("-e".into());
                args.push(format!("{k}={v}"));
            }
        }
        args.push(spec.image.clone());
        args.extend(s.argv.iter().cloned());
        steps.push(StepRun {
            name,
            args,
            argv: s.argv.clone(),
            timeout_secs: s.timeout_secs,
        });
    }

    let loader = format!("chappa-job-{id}-load");
    let saver = format!("chappa-job-{id}-save");
    let load = match (e, spec.os) {
        (Engine::Podman, _) => Load::Stdin(vec![
            "volume".into(),
            "import".into(),
            src.clone(),
            "-".into(),
        ]),
        // Docker has no volume import: a short container of the job's own
        // image unpacks the stream into the volume (tar.exe ships with
        // Windows images; Linux images are expected to carry tar).
        (Engine::Docker, os) => {
            let mut args: Vec<String> = vec![
                "run".into(),
                "--rm".into(),
                "-i".into(),
                "--name".into(),
                loader,
            ];
            args.push("--pull=never".into());
            args.extend(common.iter().cloned());
            args.push("--mount".into());
            args.push(mount_volume(e, &src, &spec.source_at, false));
            args.push(spec.image.clone());
            match os {
                Os::Windows => args.extend([
                    "tar.exe".into(),
                    "-xf".into(),
                    "-".into(),
                    "-C".into(),
                    spec.source_at.clone(),
                ]),
                Os::Linux => args.extend([
                    "tar".into(),
                    "-xf".into(),
                    "-".into(),
                    "-C".into(),
                    spec.source_at.clone(),
                ]),
            }
            Load::Stdin(args)
        }
    };
    let save = match e {
        Engine::Podman => Save {
            before: Vec::new(),
            stream: vec!["volume".into(), "export".into(), out.clone()],
            after: Vec::new(),
            strip: None,
        },
        Engine::Docker => {
            let base = spec
                .output_at
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("")
                .to_owned();
            Save {
                before: vec![vec![
                    "create".into(),
                    "--name".into(),
                    saver.clone(),
                    "--label".into(),
                    label.clone(),
                    "--network=none".into(),
                    "--mount".into(),
                    mount_volume(e, &out, &spec.output_at, true),
                    spec.image.clone(),
                ]],
                stream: vec![
                    "cp".into(),
                    format!("{saver}:{}", spec.output_at),
                    "-".into(),
                ],
                after: vec![vec!["rm".into(), "-f".into(), saver.clone()]],
                strip: Some(base),
            }
        }
    };
    let kill = match e {
        Engine::Podman => vec!["rm".into(), "-f".into(), "--time".into(), "0".into()],
        Engine::Docker => vec!["rm".into(), "-f".into()],
    };
    let mut cleanup: Vec<Vec<String>> = steps
        .iter()
        .map(|s| {
            let mut k = kill.clone();
            k.push(s.name.clone());
            k
        })
        .collect();
    if e == Engine::Docker {
        cleanup.push(vec![
            "rm".into(),
            "-f".into(),
            format!("chappa-job-{id}-load"),
        ]);
        cleanup.push(vec!["rm".into(), "-f".into(), saver]);
    }
    if let Some(g) = &gateway_name {
        cleanup.push(vec![
            "rm".into(),
            "-f".into(),
            "-t".into(),
            "0".into(),
            g.clone(),
        ]);
    }
    cleanup.push(vec!["volume".into(), "rm".into(), "-f".into(), src.clone()]);
    cleanup.push(vec!["volume".into(), "rm".into(), "-f".into(), out.clone()]);
    if let Some(n) = &network {
        cleanup.push(vec!["network".into(), "rm".into(), "-f".into(), n.clone()]);
    }
    if let Some(n) = uplink {
        cleanup.push(vec!["network".into(), "rm".into(), "-f".into(), n]);
    }
    Ok(JobPlan {
        program: e.program().to_owned(),
        source_volume: src,
        output_volume: out,
        network,
        gateway: gateway_name,
        create,
        load,
        steps,
        save,
        kill,
        cleanup,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn spec() -> JobSpec {
        JobSpec {
            id: "j1a2b3".into(),
            cache_key: "p1-app-0-api".into(),
            engine: Engine::Podman,
            os: Os::Linux,
            host: HostOs::Unix,
            machine: false,
            image: "sha256:abc".into(),
            steps: vec![Step {
                argv: vec!["make".into(), "all".into()],
                timeout_secs: 60,
            }],
            source_at: "/src".into(),
            workdir: "/src".into(),
            output_at: "/out".into(),
            caches: vec![("npm".into(), "/root/.npm".into())],
            mounts: Vec::new(),
            allowed_mounts: vec!["/opt/sdk".into()],
            keep: vec![
                Keep::Home("/home/p".into()),
                Keep::Private("/home/p/.ssh".into()),
                Keep::Private("/home/p/.config/chappa-ai".into()),
                Keep::Private("/home/p/other-project".into()),
            ],
            memory_mb: 1024,
            cpus: 1.5,
            pids_limit: 4096,
            network: Network::None,
            gateway: None,
            app_mounts: Vec::new(),
            env: vec![("CI".into(), "1".into())],
        }
    }

    fn gateway(link: JobLink) -> JobGateway {
        JobGateway {
            image: "docker.io/library/alpine:3.20".into(),
            bin: "/opt/app/chappa-gateway".into(),
            link,
            stack: false,
            stack_host: None,
        }
    }

    /// A `registries` job: its steps are on an internal network whose
    /// only peer is the gateway, with the proxy variables set; the gateway
    /// is hardened, mounts only its program and the app's folder
    /// read-only, and goes with the job.
    #[test]
    fn a_registries_job_reaches_out_only_through_its_gateway() {
        let mut s = spec();
        s.network = Network::Gateway;
        s.gateway = Some(gateway(JobLink::Socket(
            "/run/user/1/chappa-ai/jx/gw".into(),
        )));
        let p = plan(&s).unwrap();
        let a = &p.steps[0].args;
        assert!(has(a, "--network=chappa-job-j1a2b3"), "{a:?}");
        assert!(has(a, "HTTPS_PROXY=http://chappa-gateway:3128"));
        assert!(a.iter().any(|w| w.starts_with("NO_PROXY=chappa-gateway")));
        assert!(p
            .create
            .iter()
            .any(|c| c[..3] == ["network", "create", "--internal"]));
        // No network with a route out on a Linux host.
        assert!(!p
            .create
            .iter()
            .any(|c| c[..2] == ["network", "create"] && !c.contains(&"--internal".to_string())));
        let gw = p.create.last().unwrap();
        assert_eq!(gw[..2], ["run", "-d"]);
        assert!(has(gw, "--cap-drop=ALL") && has(gw, "--read-only"));
        assert!(has(gw, "/opt/app/chappa-gateway:/opt/chappa/gateway:ro"));
        assert!(has(gw, "/run/user/1/chappa-ai/jx/gw:/run/chappa-gw:ro"));
        assert!(!gw.iter().any(|w| w.contains("chappa-job-j1a2b3-src")));
        assert_eq!(p.gateway.as_deref(), Some("chappa-job-j1a2b3-gw"));
        assert!(p
            .cleanup
            .iter()
            .any(|c| c.ends_with(&["chappa-job-j1a2b3-gw".to_string()])));
        // Over the TCP link: an uplink only the gateway is on, the secret
        // by name.
        s.machine = false;
        s.gateway = Some(gateway(JobLink::Tcp("172.20.0.1:40001".into())));
        let p = plan(&s).unwrap();
        let gw = p.create.last().unwrap();
        assert!(has(gw, "chappa-job-j1a2b3-up") && has(gw, GATEWAY_SECRET_ENV));
        assert!(!p.steps[0].args.iter().any(|w| w.contains("-up")));
        assert!(p
            .cleanup
            .iter()
            .any(|c| c.ends_with(&["chappa-job-j1a2b3-up".to_string()])));
        // Never for Windows containers, never without the gateway, never
        // under docker.
        let mut w = s.clone();
        w.os = Os::Windows;
        w.engine = Engine::Docker;
        assert!(plan(&w).unwrap_err().contains("restore"));
        let mut d = s.clone();
        d.engine = Engine::Docker;
        assert!(plan(&d).is_err());
        let mut n = s.clone();
        n.gateway = None;
        assert!(plan(&n).is_err());
    }

    /// A live-stack job: the stack's hostname is an alias of the gateway
    /// (never of anything else), the steps reach it directly (it is in
    /// `NO_PROXY`) and still have no route out; the gateway may bind low
    /// ports only for a stack job, and a hostname that would read as an
    /// option, or one given to a job that does not reach the stack, is
    /// refused.
    #[test]
    fn a_stack_job_reaches_the_stack_by_name_only_through_its_gateway() {
        let mut s = spec();
        s.network = Network::Gateway;
        let mut g = gateway(JobLink::Socket("/run/user/1/chappa-ai/jx/gw".into()));
        g.stack = true;
        g.stack_host = Some("dev.example.test".into());
        s.gateway = Some(g.clone());
        let p = plan(&s).unwrap();
        let gw = p.create.last().unwrap();
        let alias: Vec<&str> = gw
            .windows(2)
            .filter(|w| w[0] == "--network-alias")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(alias, ["chappa-gateway", "dev.example.test"]);
        assert!(has(gw, "--sysctl=net.ipv4.ip_unprivileged_port_start=0"));
        let a = &p.steps[0].args;
        assert!(!a.iter().any(|w| w == "--network-alias"));
        assert!(has(a, "--network=chappa-job-j1a2b3"));
        assert!(a
            .iter()
            .any(|w| w.starts_with("NO_PROXY=") && w.ends_with(",dev.example.test")));
        assert!(!p
            .create
            .iter()
            .any(|c| c[..2] == ["network", "create"] && !c.contains(&"--internal".to_string())));
        // A registries-only gateway binds no low port.
        let mut r = s.clone();
        r.gateway = Some(gateway(JobLink::Socket(
            "/run/user/1/chappa-ai/jx/gw".into(),
        )));
        let p = plan(&r).unwrap();
        assert!(!p
            .create
            .last()
            .unwrap()
            .iter()
            .any(|w| w.starts_with("--sysctl")));
        for bad in ["--privileged", "a b", "", "x,y"] {
            let mut b = s.clone();
            let mut g = g.clone();
            g.stack_host = Some(bad.into());
            b.gateway = Some(g);
            assert!(plan(&b).unwrap_err().contains("not a host name"), "{bad}");
        }
        let mut b = s.clone();
        let mut g = g.clone();
        g.stack = false;
        b.gateway = Some(g);
        assert!(plan(&b).is_err());
    }

    /// The app's own folders are read-only and never over the source, the
    /// output or a cache.
    #[test]
    fn the_apps_folders_for_a_job_are_read_only_and_apart() {
        let mut s = spec();
        s.app_mounts = vec![("/cfg/jobs/j1/feeds".into(), "/chappa/feeds".into())];
        let p = plan(&s).unwrap();
        assert!(has(
            &p.steps[0].args,
            "type=bind,source=/cfg/jobs/j1/feeds,target=/chappa/feeds,ro=true"
        ));
        for at in ["/src", "/src/x", "/out", "/root/.npm/a", "/"] {
            let mut s = spec();
            s.app_mounts = vec![("/cfg/x".into(), at.into())];
            assert!(plan(&s).is_err(), "{at}");
        }
    }

    fn has(args: &[String], w: &str) -> bool {
        args.iter().any(|a| a == w)
    }

    /// Every step's container: the source read-only, the output and cache
    /// volumes, caps, no network, no capabilities beyond the kept few.
    #[test]
    fn a_job_container_gets_its_caps_a_read_only_source_and_no_network() {
        let p = plan(&spec()).unwrap();
        let a = &p.steps[0].args;
        assert!(has(a, "--network=none"), "{a:?}");
        assert!(has(a, "--memory=1024m") && has(a, "--memory-swap=1024m"));
        assert!(has(a, "--cpus=1.5") && has(a, "--pids-limit=4096"));
        assert!(has(a, "--cap-drop=ALL") && has(a, "--security-opt=no-new-privileges"));
        assert!(has(
            a,
            "type=volume,source=chappa-job-j1a2b3-src,target=/src,ro=true"
        ));
        assert!(has(
            a,
            "type=volume,source=chappa-job-j1a2b3-out,target=/out"
        ));
        assert!(has(
            a,
            "type=volume,source=chappa-cache-p1-app-0-api-npm,target=/root/.npm"
        ));
        assert!(has(a, "--pull=never"));
        assert!(!a.iter().any(|w| w.contains("type=bind")), "{a:?}");
        assert_eq!(&a[a.len() - 3..], ["sha256:abc", "make", "all"]);
        assert_eq!(
            p.load,
            Load::Stdin(vec![
                "volume".into(),
                "import".into(),
                "chappa-job-j1a2b3-src".into(),
                "-".into()
            ])
        );
        // Cleanup removes the step containers and both job volumes, never
        // a cache.
        assert!(p
            .cleanup
            .iter()
            .any(|c| c.ends_with(&["chappa-job-j1a2b3-out".to_string()])));
        assert!(!p
            .cleanup
            .iter()
            .any(|c| c.iter().any(|w| w.contains("chappa-cache"))));
    }

    #[test]
    fn an_internal_network_has_no_route_out() {
        let mut s = spec();
        s.network = Network::Internal;
        let p = plan(&s).unwrap();
        assert!(p
            .create
            .iter()
            .any(|c| c[..3] == ["network", "create", "--internal"]));
        assert!(has(&p.steps[0].args, "--network=chappa-job-j1a2b3"));
        s.os = Os::Windows;
        s.engine = Engine::Docker;
        assert!(plan(&s).is_err());
    }

    /// An extra mount is read-only, only from the person's list, and never
    /// the home, a folder holding it, a private folder or an engine socket.
    #[test]
    fn an_extra_mount_must_be_on_the_list_and_never_private() {
        let mut s = spec();
        s.mounts = vec![("/opt/sdk/dotnet".into(), "/sdk".into())];
        let p = plan(&s).unwrap();
        assert!(has(
            &p.steps[0].args,
            "type=bind,source=/opt/sdk/dotnet,target=/sdk,ro=true"
        ));
        let mut s = spec();
        s.mounts = vec![("/opt/other".into(), "/x".into())];
        assert!(plan(&s).unwrap_err().contains("not on your list"));
        for (src, word) in [
            ("/home/p", "holds the home folder"),
            ("/home", "holds the home folder"),
            ("/home/p/.ssh/keys", "which a job may not see"),
            ("/home/p/other-project/src", "which a job may not see"),
            ("/run/user/1000/podman/podman.sock", "socket"),
            ("/", "root"),
            ("relative", "absolute"),
        ] {
            let mut s = spec();
            s.allowed_mounts.push("/".into());
            s.allowed_mounts.push(src.into());
            s.mounts = vec![(src.into(), "/x".into())];
            let err = plan(&s).unwrap_err();
            assert!(err.contains(word), "{src}: {err}");
        }
        // Inside the home is fine when the person listed it.
        let mut s = spec();
        s.allowed_mounts = vec!["/home/p/sdks".into()];
        s.mounts = vec![("/home/p/sdks/node".into(), "/node".into())];
        plan(&s).unwrap();
    }

    #[test]
    fn engine_variables_are_never_set_in_a_job() {
        for name in [
            "DOCKER_HOST",
            "CONTAINER_HOST",
            "CHAPPA_AI_CONTROL_TOKEN",
            "CHAPPA_AI_CONTROL_SOCKET",
        ] {
            let mut s = spec();
            s.env.push((name.into(), "x".into()));
            assert!(plan(&s).unwrap_err().contains(name), "{name}");
        }
    }

    /// Docker with Windows containers: Hyper-V isolation, Windows paths,
    /// the host folder spelled natively, the snapshot unpacked by the
    /// image's own tar, the output copied out of a stopped container.
    #[test]
    fn a_windows_container_job_is_spelled_for_docker() {
        let mut s = spec();
        s.engine = Engine::Docker;
        s.os = Os::Windows;
        s.host = HostOs::Windows;
        s.source_at = r"C:\src".into();
        s.workdir = r"C:\src".into();
        s.output_at = r"C:\out".into();
        s.caches = vec![("nuget".into(), r"C:\nuget".into())];
        s.keep = vec![Keep::Home(r"C:\Users\p".into())];
        s.allowed_mounts = vec![r"D:\sdk".into()];
        s.mounts = vec![(r"D:\sdk\net8".into(), r"C:\sdk".into())];
        let p = plan(&s).unwrap();
        assert_eq!(p.program, "docker");
        let a = &p.steps[0].args;
        assert!(has(a, "--isolation=hyperv"), "{a:?}");
        assert!(has(a, "--network=none"));
        assert!(has(a, "--memory=1024m") && has(a, "--cpus=1.5"));
        assert!(!has(a, "--cap-drop=ALL") && !has(a, "--pids-limit=4096"));
        assert!(has(
            a,
            r"type=volume,source=chappa-job-j1a2b3-src,target=C:\src,readonly"
        ));
        assert!(has(
            a,
            r"type=bind,source=D:\sdk\net8,target=C:\sdk,readonly"
        ));
        let Load::Stdin(load) = &p.load;
        assert!(load.ends_with(&[
            "tar.exe".into(),
            "-xf".into(),
            "-".into(),
            "-C".into(),
            r"C:\src".into()
        ]));
        assert!(has(load, "-i"));
        assert_eq!(
            p.save.stream,
            vec![
                "cp".to_string(),
                r"chappa-job-j1a2b3-save:C:\out".into(),
                "-".into()
            ]
        );
        assert_eq!(p.save.strip.as_deref(), Some("out"));
        assert_eq!(p.kill, vec!["rm".to_string(), "-f".into()]);
        // Podman on Windows mounts through the machine's drive share.
        let mut s2 = spec();
        s2.host = HostOs::Windows;
        s2.machine = true;
        s2.keep = vec![Keep::Home(r"C:\Users\p".into())];
        s2.allowed_mounts = vec![r"D:\sdk".into()];
        s2.mounts = vec![(r"D:\sdk\net8".into(), "/sdk".into())];
        let p2 = plan(&s2).unwrap();
        assert!(has(
            &p2.steps[0].args,
            "type=bind,source=/mnt/d/sdk/net8,target=/sdk,ro=true"
        ));
    }

    /// On a Windows host: the restore is a Linux job under podman in its
    /// machine VM, on the registries network, its gateway dialling the app
    /// over TCP with the secret passed by name and its feed configuration
    /// mounted through the VM's drive share; the Windows build then runs
    /// under docker with Hyper-V isolation and no network, the restored
    /// packages mounted read-only from the app's folder.
    #[test]
    fn a_windows_build_reads_packages_a_linux_restore_fetched_with_no_network_of_its_own() {
        let app = r"C:\Users\p\AppData\Roaming\app\stack-jobs\j1a2b3";
        let mut restore = spec();
        restore.id = "j1a2b3r".into();
        restore.host = HostOs::Windows;
        restore.machine = true;
        restore.keep = vec![Keep::Home(r"C:\Users\p".into())];
        restore.allowed_mounts = Vec::new();
        restore.network = Network::Gateway;
        restore.gateway = Some(JobGateway {
            image: "docker.io/library/alpine:3.20".into(),
            bin: r"C:\Program Files\app\helpers\linux-x86_64\chappa-gateway".into(),
            link: JobLink::Tcp("172.24.0.1:40001".into()),
            stack: false,
            stack_host: None,
        });
        restore.app_mounts = vec![(
            format!(r"{app}\restore\feeds-j1a2b3r").into(),
            "/chappa/feeds".into(),
        )];
        let r = plan(&restore).unwrap();
        assert_eq!(r.program, "podman");
        let gw = r.create.last().unwrap();
        assert!(has(gw, "--app") && has(gw, "172.24.0.1:40001"), "{gw:?}");
        assert!(has(gw, GATEWAY_SECRET_ENV));
        assert!(!gw
            .iter()
            .any(|w| w.contains('=') && w.starts_with(GATEWAY_SECRET_ENV)));
        assert!(has(
            gw,
            "/mnt/c/Program Files/app/helpers/linux-x86_64/chappa-gateway:/opt/chappa/gateway:ro"
        ));
        assert!(has(
            &r.steps[0].args,
            "type=bind,source=/mnt/c/Users/p/AppData/Roaming/app/stack-jobs/j1a2b3/restore/feeds-j1a2b3r,target=/chappa/feeds,ro=true"
        ));
        let mut build = spec();
        build.engine = Engine::Docker;
        build.os = Os::Windows;
        build.host = HostOs::Windows;
        build.source_at = r"C:\src".into();
        build.workdir = r"C:\src".into();
        build.output_at = r"C:\out".into();
        build.caches = Vec::new();
        build.keep = vec![Keep::Home(r"C:\Users\p".into())];
        build.app_mounts = vec![(
            format!(r"{app}\restore\artifacts").into(),
            r"C:\packages".into(),
        )];
        let b = plan(&build).unwrap();
        let a = &b.steps[0].args;
        assert!(
            has(a, "--network=none") && has(a, "--isolation=hyperv"),
            "{a:?}"
        );
        assert!(has(
            a,
            &format!(r"type=bind,source={app}\restore\artifacts,target=C:\packages,readonly")
        ));
        assert!(b.gateway.is_none() && b.network.is_none());
    }
}
