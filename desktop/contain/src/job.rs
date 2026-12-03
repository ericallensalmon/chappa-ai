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
//! - **network**: `none`, or an internal network with no route out. The
//!   proxied `registries` policy is not offered by this runner;
//! - nothing of the app's: no engine socket, no token, no variable that
//!   would point a client at an engine ([`crate::plan::REFUSED_ENV`]).

use std::path::{Path, PathBuf};

use crate::plan::{host_path, is_engine_socket, mount_source, HostOs, Keep};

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
        Network::Internal => {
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
        args.push("-w".into());
        args.push(spec.workdir.clone());
        for (k, v) in &spec.env {
            args.push("-e".into());
            args.push(format!("{k}={v}"));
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
    cleanup.push(vec!["volume".into(), "rm".into(), "-f".into(), src.clone()]);
    cleanup.push(vec!["volume".into(), "rm".into(), "-f".into(), out.clone()]);
    if let Some(n) = &network {
        cleanup.push(vec!["network".into(), "rm".into(), "-f".into(), n.clone()]);
    }
    Ok(JobPlan {
        program: e.program().to_owned(),
        source_volume: src,
        output_volume: out,
        network,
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
            env: vec![("CI".into(), "1".into())],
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
}
