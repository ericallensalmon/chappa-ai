//! A component's `jobs:`: build, run and test it in a container the app
//! starts, from a snapshot of a worktree, with nothing of the person's.
//!
//! ```yaml
//! components:
//!   api:
//!     driver: compose
//!     jobs:
//!       build:
//!         engine: podman                  # podman | docker
//!         os: linux                       # linux | windows (docker only)
//!         image: mcr.example/sdk:8.0@sha256:<64 hex>
//!         steps:
//!           - [dotnet, build, /src/Api.csproj, -o, /out/bin]
//!           - { shell: /bin/sh, run: "dotnet test --logger trx --results-directory /out/test" }
//!         source: /src                    # the snapshot, always read-only
//!         output: /out                    # a fresh volume per job
//!         caches: { nuget: /root/.nuget/packages }
//!         memoryMb: 4096
//!         cpus: 2
//!         timeout: 20m                    # per step
//!         network: none                   # none | internal | registries | stack
//!         reports: ["test/**/*.trx"]      # under the output folder
//!         artifacts: ["bin/**"]
//!       build-win:
//!         engine: docker
//!         os: windows
//!         image: mcr.example/sdk:ltsc2022
//!         restore:                        # a Linux job run first, with network
//!           image: mcr.example/sdk:8.0
//!           network: registries
//!           feeds: [corp-nuget]
//!           steps:
//!             - { shell: sh, run: "cp -r /src /tmp/w && dotnet restore /tmp/w/App.sln --packages /out" }
//!         packages: C:\packages           # its output, read-only, for the steps
//!         steps: [[dotnet, build, C:\src\App.sln, --source, C:\packages]]
//! ```
//!
//! The job runs agent-written code (build scripts, test runners), so what
//! it may touch is spelled out here and checked twice: [`validate`] refuses
//! a definition that asks for more than a job may have, with the reason,
//! and the runner checks the host side (home, app folders, other projects)
//! again where those are known. The rules:
//!
//! - **the source is read-only**: the job reads the snapshot the app made;
//!   a writable source (`readOnly: false`) is refused. Outputs go to the
//!   output volume, caches to named volumes;
//! - **steps are argv lists**: a plain string would need a shell nobody
//!   named. `{shell, run}` names the image's shell explicitly;
//! - **caps always apply**: memory, CPUs and a per-step time limit have
//!   defaults when the definition sets none, and limits it may not exceed;
//! - **extra host mounts are read-only and never private**: a mount that is
//!   writable, relative, `~`, an engine socket or a credential folder is
//!   refused here; the runner also refuses one that is not on the person's
//!   own list of folders jobs may read, or that is or holds their home;
//! - **network** defaults to `none`. `registries` reaches the hosts on the
//!   person's registry list through the app's proxy and the named `feeds`
//!   through the app (which adds their token); it runs Linux containers
//!   under podman only;
//! - **restore**: a job may name a Linux job that runs first, from the same
//!   snapshot, typically with `registries`; the files it leaves in its
//!   output folder come back as plain files (capped by `packagesMaxMb`) and
//!   are mounted read-only at `packages` in every step of the job itself,
//!   which can then run with no network. This is how a Windows container
//!   job gets packages: Docker gives Windows containers no internal
//!   network, so they never reach a registry themselves.
//! - **stack** (`stack: true`, or `network: stack` for the stack alone): a
//!   live-stack test job (an end-to-end suite against the running
//!   instance). Its containers reach the published ports of the instance's
//!   running components, and nothing else unless `network: registries` is
//!   also written, through the app's gateway: the app keeps the port list
//!   current and never forwards one of its own ports. The stack's hostname
//!   resolves to the gateway inside; `tlsRoot` names the stack's root
//!   certificate on the host (inside a folder on the person's list),
//!   trusted inside the job. Linux containers under podman only.
//!
//! Every value is part of the parsed definition and so of the stack's trust
//! hash ([`crate::trust`]): a changed job asks for trust again.

use crate::yaml::Value as YamlValue;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::definition::{
    is_valid_key, parse_interval, Diagnostic, Rule, Severity, StackDef, StacksDocument,
};

/// Memory a job gets when its definition names none.
pub const DEFAULT_MEMORY_MB: u32 = 2048;
/// The most memory a job may ask for.
pub const MAX_MEMORY_MB: u32 = 65_536;
/// CPUs a job gets when its definition names none.
pub const DEFAULT_CPUS: f64 = 2.0;
/// The most CPUs a job may ask for.
pub const MAX_CPUS: f64 = 64.0;
/// How long one step may run when the definition names no limit.
pub const DEFAULT_STEP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The longest per-step limit a definition may set.
pub const MAX_STEP_TIMEOUT: Duration = Duration::from_secs(6 * 3600);
/// Processes one job container may hold.
pub const PIDS_LIMIT: u32 = 4096;
/// The snapshot cap when the definition names none.
pub const DEFAULT_SNAPSHOT_MAX_MB: u32 = 512;
/// The artifacts cap when the definition names none.
pub const DEFAULT_ARTIFACTS_MAX_MB: u32 = 256;
/// The test-report cap when the definition names none.
pub const DEFAULT_REPORTS_MAX_MB: u32 = 32;
/// The most any of the transfer caps may be.
pub const MAX_TRANSFER_MB: u32 = 8192;
/// The restored packages' cap when the definition names none.
pub const DEFAULT_PACKAGES_MAX_MB: u32 = 2048;
/// Where restored packages are mounted when the definition does not say.
pub const DEFAULT_PACKAGES_LINUX: &str = "/packages";
pub const DEFAULT_PACKAGES_WINDOWS: &str = r"C:\packages";
/// Where the snapshot is mounted when the definition does not say.
pub const DEFAULT_SOURCE_LINUX: &str = "/src";
pub const DEFAULT_SOURCE_WINDOWS: &str = r"C:\src";
/// Where the output volume is mounted when the definition does not say.
pub const DEFAULT_OUTPUT_LINUX: &str = "/out";
pub const DEFAULT_OUTPUT_WINDOWS: &str = r"C:\out";

/// Folder names under a home that hold credentials or an engine's keys.
/// A job never mounts one, nor a folder inside one.
pub const CREDENTIAL_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config/gcloud",
    ".config/containers",
    ".local/share/containers",
    ".git-credentials",
    ".netrc",
    ".npmrc",
    ".nuget",
    ".pypirc",
];

/// Variables a job never gets: each points a client inside at a container
/// engine, or at the app's own control files.
pub const REFUSED_JOB_ENV: &[&str] = &[
    "CONTAINER_HOST",
    "CONTAINER_CONNECTION",
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "PODMAN_HOST",
    "CHAPPA_AI_CONTROL_TOKEN",
    "CHAPPA_AI_CONTROL_TOKEN_FILE",
    "CHAPPA_AI_CONTROL_ENDPOINT_FILE",
    "CHAPPA_AI_CONTROL_URL",
    "CHAPPA_AI_CONTROL_SOCKET",
    "CHAPPA_AI_BROKER_SOCKET",
];

/// The container engine a job runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobEngine {
    /// Rootless podman: Linux containers.
    #[default]
    Podman,
    /// Docker: Windows containers (or Linux ones on a Linux docker).
    Docker,
}

impl JobEngine {
    pub fn program(self) -> &'static str {
        match self {
            JobEngine::Podman => "podman",
            JobEngine::Docker => "docker",
        }
    }
}

/// What the job's container runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobOs {
    #[default]
    Linux,
    Windows,
}

/// Where a job's container may connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetworkPolicy {
    /// No network at all: only the loopback inside.
    #[default]
    None,
    /// A network of its own with no route out.
    Internal,
    /// Package registries only, through the app's allowlist proxy, plus
    /// the private feeds the definition names as broker HTTP services.
    Registries,
    /// The running stack instance's published ports only, through the
    /// app's gateway (the same as `stack: true` with no registries).
    Stack,
}

impl NetworkPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            NetworkPolicy::None => "none",
            NetworkPolicy::Internal => "internal",
            NetworkPolicy::Registries => "registries",
            NetworkPolicy::Stack => "stack",
        }
    }
}

/// One step: an argv, a shell line with its shell named, or (refused) a
/// bare string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StepDef {
    Argv(Vec<String>),
    Shell {
        shell: String,
        run: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<String>,
    },
    Full {
        argv: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout: Option<String>,
    },
    /// Kept so the refusal can name it; never runs.
    Line(String),
}

/// Where the snapshot goes: a container path, or the path and a mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SourceDef {
    Path(String),
    Full {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, rename = "readOnly", skip_serializing_if = "Option::is_none")]
        read_only: Option<bool>,
    },
}

/// An extra host folder the job reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountDef {
    /// The folder on the host (absolute).
    pub host: String,
    /// Where it appears in the container.
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
}

/// One job of a component, as written.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDef {
    #[serde(default)]
    pub engine: JobEngine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<JobOs>,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub steps: Vec<StepDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub caches: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    #[serde(default)]
    pub network: NetworkPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<MountDef>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub env: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reports: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_max_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_max_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_max_mb: Option<u32>,
    /// A Linux job run first; its output folder is the packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<Box<JobDef>>,
    /// Where the restored packages are mounted, read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages_max_mb: Option<u32>,
    /// Reach the running stack instance's published ports (live-stack
    /// tests), through the app's gateway.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stack: bool,
    /// The stack's TLS root certificate on the host (a certificate, never
    /// a key), trusted inside the job. Only with `stack`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_root: Option<String>,
    /// Keys this version does not know. Refused, not ignored: a misspelt
    /// limit (`memroyMb`) would otherwise quietly run with the default.
    #[serde(default, flatten, skip_serializing_if = "IndexMap::is_empty")]
    pub unknown: IndexMap<String, YamlValue>,
}

/// One step ready to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedStep {
    pub argv: Vec<String>,
    pub timeout_secs: u64,
}

/// An extra mount ready to check on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedMount {
    pub host: String,
    pub at: String,
}

/// A job with every default filled in: what the runner runs and the record
/// keeps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedJob {
    pub engine: JobEngine,
    pub os: JobOs,
    pub image: String,
    /// The image names its digest (`…@sha256:<hex>`): it is pinned, and
    /// the runner checks the digest it got. Otherwise the digest is
    /// recorded per run.
    pub pinned: bool,
    pub steps: Vec<ResolvedStep>,
    pub source: String,
    pub workdir: String,
    pub output: String,
    pub caches: IndexMap<String, String>,
    pub memory_mb: u32,
    pub cpus: f64,
    pub network: NetworkPolicy,
    pub feeds: Vec<String>,
    pub mounts: Vec<ResolvedMount>,
    pub env: IndexMap<String, String>,
    pub reports: Vec<String>,
    pub artifacts: Vec<String>,
    pub snapshot_max_bytes: u64,
    pub artifacts_max_bytes: u64,
    pub reports_max_bytes: u64,
    /// The Linux job run first, and where its output is mounted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<Box<ResolvedJob>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages: Option<String>,
    pub packages_max_bytes: u64,
    /// Reaches the running stack instance's published ports.
    #[serde(default)]
    pub stack: bool,
    /// The stack's TLS root certificate on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_root: Option<String>,
}

impl ResolvedJob {
    /// Package registries are reached (with or without the stack).
    pub fn registries(&self) -> bool {
        self.network == NetworkPolicy::Registries
    }

    /// The job's containers sit on a network with the app's gateway.
    pub fn gateway(&self) -> bool {
        self.registries() || self.stack
    }
}

/// Shells a `{shell, run}` step may name, and how each takes a line.
fn shell_argv(shell: &str, run: &str) -> Option<Vec<String>> {
    let base = shell
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(shell)
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    let flags: &[&str] = match base {
        "sh" | "bash" | "dash" | "ash" | "zsh" => &["-c"],
        "cmd" => &["/d", "/s", "/c"],
        "pwsh" | "powershell" => &["-NoProfile", "-NonInteractive", "-Command"],
        _ => return None,
    };
    let mut argv = vec![shell.to_owned()];
    argv.extend(flags.iter().map(|f| (*f).to_owned()));
    argv.push(run.to_owned());
    Some(argv)
}

/// Whether `image` names its digest.
pub fn image_is_pinned(image: &str) -> bool {
    image.rsplit_once("@sha256:").is_some_and(|(name, hex)| {
        !name.is_empty() && hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// Whether `word` could be read by an engine as an option or as more than
/// one word.
fn plain_word(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && !word.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Whether `p` is an absolute path inside a container of `os`, spelled so
/// an engine's mount syntax reads it as one path.
pub fn container_path_ok(os: JobOs, p: &str) -> bool {
    if p.contains([',', '\n', '\r', '\0']) || p.split(['/', '\\']).any(|c| c == "..") {
        return false;
    }
    match os {
        JobOs::Linux => p.starts_with('/') && p != "/" && !p.contains(':'),
        JobOs::Windows => {
            let b = p.as_bytes();
            b.len() > 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b[2] == b'\\' || b[2] == b'/')
                && !p[2..].contains(':')
        }
    }
}

/// Why a container path may not be used for `what`, or `None`.
fn container_path_refusal(os: JobOs, what: &str, p: &str) -> Option<String> {
    if container_path_ok(os, p) {
        return None;
    }
    Some(match os {
        JobOs::Linux => format!(
            "{what} `{p}` must be an absolute container path below `/` (no `..`, `,` or `:`)"
        ),
        JobOs::Windows => format!(
            "{what} `{p}` must be an absolute container path such as C:\\src (no `..` or `,`)"
        ),
    })
}

/// Why a host folder may never be mounted into a job, judged from its
/// spelling alone (the runner also checks it against the person's home,
/// the app's folders, other projects and its own allowlist). `None` when
/// the spelling is acceptable.
pub fn host_mount_refusal(host: &str) -> Option<String> {
    let lower = host.replace('\\', "/").to_ascii_lowercase();
    if host.starts_with('~') || lower.contains("$home") || lower.contains("%userprofile%") {
        return Some(format!(
            "`{host}` names the home folder; a job never mounts the home or anything found through it"
        ));
    }
    let windows_abs = {
        let b = host.as_bytes();
        b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/')
    };
    if !(host.starts_with('/') || windows_abs) || host.starts_with("//") || host.starts_with(r"\\")
    {
        return Some(format!(
            "`{host}` is not an absolute local folder (relative paths, shares and devices are refused)"
        ));
    }
    if host.contains(',') || host.chars().any(|c| c.is_control()) {
        return Some(format!(
            "`{host}` cannot be mounted: an engine would read its `,` as a separator"
        ));
    }
    let parts: Vec<&str> = lower.split('/').filter(|p| !p.is_empty()).collect();
    if parts.contains(&"..") {
        return Some(format!("`{host}` may not contain `..`"));
    }
    let name = parts.last().copied().unwrap_or("");
    let engine_socket = name.ends_with(".sock")
        && ["docker", "podman", "containerd"]
            .iter()
            .any(|e| name.contains(e))
        || lower.starts_with("//./pipe/")
        || (parts.contains(&"podman") && parts.contains(&"run"))
        || lower == "/var/run"
        || lower == "/run"
        || lower.starts_with("/var/run/")
        || lower.starts_with("/run/");
    if engine_socket {
        return Some(format!(
            "`{host}` is or holds a container-engine socket; mounting it hands the job the engine and every file the person can read"
        ));
    }
    for dir in CREDENTIAL_DIRS {
        let want: Vec<&str> = dir.split('/').collect();
        if parts.windows(want.len()).any(|w| w == want.as_slice()) {
            return Some(format!(
                "`{host}` is or is inside `{dir}`, which holds credentials; a job never mounts it"
            ));
        }
    }
    if parts.is_empty() || (windows_abs && parts.len() == 1) {
        return Some(format!(
            "`{host}` is the root of a drive or the file system"
        ));
    }
    None
}

/// Why an env name may not be set in a job, or `None`.
fn env_refusal(name: &str) -> Option<String> {
    if name.is_empty()
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || name.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some(format!("`{name}` is not a variable name"));
    }
    if REFUSED_JOB_ENV.iter().any(|r| r.eq_ignore_ascii_case(name)) {
        return Some(format!(
            "`{name}` is never set in a job: it would point a client inside at a container engine or at the app"
        ));
    }
    None
}

fn mb(v: Option<u32>, default: u32) -> u64 {
    u64::from(v.unwrap_or(default)) * 1024 * 1024
}

impl JobDef {
    /// The OS of the job's container: written, else Linux.
    pub fn os(&self) -> JobOs {
        self.os.unwrap_or_default()
    }

    /// The job reaches the running stack instance (`stack: true` or
    /// `network: stack`).
    pub fn reaches_stack(&self) -> bool {
        self.stack || self.network == NetworkPolicy::Stack
    }

    /// Every default filled in, or every reason this job may not run.
    pub fn resolve(&self) -> Result<ResolvedJob, Vec<String>> {
        let mut why: Vec<String> = Vec::new();
        let os = self.os();
        for key in self.unknown.keys() {
            why.push(format!(
                "`{key}` is not a job setting (a misspelt limit would otherwise run with the default)"
            ));
        }
        if self.engine == JobEngine::Podman && os == JobOs::Windows {
            why.push("podman runs Linux containers only; Windows jobs use `engine: docker`".into());
        }
        if self.image.trim().is_empty() {
            why.push("`image` is required".into());
        } else if !plain_word(&self.image) || self.image.starts_with(['/', '.', '\\']) {
            why.push(format!("`image: {}` is not a plain image name", self.image));
        }
        let default_timeout = match &self.timeout {
            None => DEFAULT_STEP_TIMEOUT,
            Some(t) => match parse_interval(t) {
                Some(d) if !d.is_zero() && d <= MAX_STEP_TIMEOUT => d,
                _ => {
                    why.push(format!(
                        "`timeout: {t}` must be a duration such as 90s, 20m or 2h, at most 6h"
                    ));
                    DEFAULT_STEP_TIMEOUT
                }
            },
        };
        let mut steps = Vec::new();
        if self.steps.is_empty() {
            why.push("a job needs at least one step".into());
        }
        for (i, s) in self.steps.iter().enumerate() {
            let (argv, timeout) = match s {
                StepDef::Line(line) => {
                    why.push(format!(
                        "steps[{i}] `{line}` is a shell string; write an argv list, or name the image's shell: {{shell: /bin/sh, run: \"…\"}}"
                    ));
                    continue;
                }
                StepDef::Argv(argv) => (argv.clone(), None),
                StepDef::Full { argv, timeout } => (argv.clone(), timeout.as_ref()),
                StepDef::Shell {
                    shell,
                    run,
                    timeout,
                } => match shell_argv(shell, run) {
                    Some(argv) => (argv, timeout.as_ref()),
                    None => {
                        why.push(format!(
                            "steps[{i}] names the shell `{shell}`; use sh, bash, dash, ash, zsh, cmd, pwsh or powershell"
                        ));
                        continue;
                    }
                },
            };
            if argv.is_empty() || argv[0].trim().is_empty() {
                why.push(format!("steps[{i}] is empty"));
                continue;
            }
            if argv.iter().any(|a| a.contains('\0')) {
                why.push(format!("steps[{i}] holds a NUL character"));
                continue;
            }
            let t = match timeout {
                None => default_timeout,
                Some(t) => match parse_interval(t) {
                    Some(d) if !d.is_zero() && d <= MAX_STEP_TIMEOUT => d,
                    _ => {
                        why.push(format!(
                            "steps[{i}].timeout `{t}` must be a duration such as 90s, 20m or 2h, at most 6h"
                        ));
                        continue;
                    }
                },
            };
            steps.push(ResolvedStep {
                argv,
                timeout_secs: t.as_secs(),
            });
        }
        let (def_src, def_out) = match os {
            JobOs::Linux => (DEFAULT_SOURCE_LINUX, DEFAULT_OUTPUT_LINUX),
            JobOs::Windows => (DEFAULT_SOURCE_WINDOWS, DEFAULT_OUTPUT_WINDOWS),
        };
        let source = match &self.source {
            None => def_src.to_owned(),
            Some(SourceDef::Path(p)) => p.clone(),
            Some(SourceDef::Full { path, read_only }) => {
                if *read_only == Some(false) {
                    why.push(
                        "`source.readOnly: false` is refused: the source is always mounted read-only; write to the output volume or a cache"
                            .into(),
                    );
                }
                path.clone().unwrap_or_else(|| def_src.to_owned())
            }
        };
        let output = self.output.clone().unwrap_or_else(|| def_out.to_owned());
        let workdir = self.workdir.clone().unwrap_or_else(|| source.clone());
        let mut targets: Vec<(String, String)> = vec![
            ("source".into(), source.clone()),
            ("output".into(), output.clone()),
        ];
        if let Some(w) = container_path_refusal(os, "workdir", &workdir) {
            why.push(w);
        }
        let restore = match &self.restore {
            None => None,
            Some(r) => {
                let mut bad = Vec::new();
                if r.restore.is_some() {
                    bad.push("a restore job has no restore of its own".to_owned());
                }
                if r.os() != JobOs::Linux || r.engine != JobEngine::Podman {
                    bad.push("a restore job is a Linux job under podman".to_owned());
                }
                if !r.reports.is_empty() || !r.artifacts.is_empty() {
                    bad.push(
                        "a restore job's whole output folder is the packages; it has no reports or artifacts"
                            .to_owned(),
                    );
                }
                if r.packages.is_some() || r.packages_max_mb.is_some() {
                    bad.push("`packages` belongs to the job the packages are for".to_owned());
                }
                if r.reaches_stack() || r.tls_root.is_some() {
                    bad.push("a restore job does not reach the running stack".to_owned());
                }
                match r.resolve() {
                    Ok(res) if bad.is_empty() => Some(Box::new(res)),
                    Ok(_) => {
                        why.extend(bad.into_iter().map(|b| format!("restore: {b}")));
                        None
                    }
                    Err(e) => {
                        why.extend(bad.into_iter().chain(e).map(|b| format!("restore: {b}")));
                        None
                    }
                }
            }
        };
        let packages = if self.restore.is_some() {
            let at = self.packages.clone().unwrap_or_else(|| match os {
                JobOs::Linux => DEFAULT_PACKAGES_LINUX.to_owned(),
                JobOs::Windows => DEFAULT_PACKAGES_WINDOWS.to_owned(),
            });
            targets.push(("packages".into(), at.clone()));
            Some(at)
        } else {
            if self.packages.is_some() || self.packages_max_mb.is_some() {
                why.push("`packages` needs a `restore` job that fills it".into());
            }
            None
        };
        if self.network == NetworkPolicy::Registries {
            if os == JobOs::Windows {
                why.push(
                    "`network: registries` is not offered for Windows containers (Docker gives them no internal network); restore their packages with a Linux `restore` job"
                        .into(),
                );
            } else if self.engine != JobEngine::Podman {
                why.push("`network: registries` runs under podman only".into());
            }
        }
        let stack = self.reaches_stack();
        if stack {
            if os == JobOs::Windows || self.engine != JobEngine::Podman {
                why.push(
                    "a job that reaches the running stack is a Linux job under podman (its gateway runs there)"
                        .into(),
                );
            }
            if self.network == NetworkPolicy::Internal {
                why.push(
                    "`stack: true` puts the job on the gateway's network; `network: internal` adds nothing to it (use none or registries)"
                        .into(),
                );
            }
        }
        if let Some(t) = &self.tls_root {
            if !stack {
                why.push(
                    "`tlsRoot` is the running stack's certificate; it needs `stack: true`".into(),
                );
            }
            if let Some(r) = host_mount_refusal(t) {
                why.push(format!("tlsRoot: {r}"));
            }
        }
        for (name, at) in &self.caches {
            if !is_valid_key(name) {
                why.push(format!("cache name `{name}` must match [A-Za-z0-9._-]"));
            }
            targets.push((format!("caches.{name}"), at.clone()));
        }
        let mut mounts = Vec::new();
        for (i, m) in self.mounts.iter().enumerate() {
            if m.read_only == Some(false) {
                why.push(format!(
                    "mounts[{i}] `{}` asks to be writable; extra mounts are read-only, outputs go to the output volume",
                    m.host
                ));
            }
            if let Some(r) = host_mount_refusal(&m.host) {
                why.push(format!("mounts[{i}]: {r}"));
            }
            targets.push((format!("mounts[{i}]"), m.at.clone()));
            mounts.push(ResolvedMount {
                host: m.host.clone(),
                at: m.at.clone(),
            });
        }
        for (what, p) in &targets {
            if let Some(r) = container_path_refusal(os, what, p) {
                why.push(r);
            }
        }
        // Two mounts at one place, or one inside the other, would hide
        // the read-only source under a writable folder (or the reverse).
        let norm = |p: &str| {
            let p = p.replace('\\', "/");
            let p = p.trim_end_matches('/').to_owned();
            if os == JobOs::Windows {
                p.to_ascii_lowercase()
            } else {
                p
            }
        };
        for (i, (wa, a)) in targets.iter().enumerate() {
            for (wb, b) in targets.iter().skip(i + 1) {
                let (na, nb) = (norm(a), norm(b));
                let nested = |x: &str, y: &str| x == y || x.starts_with(&format!("{y}/"));
                if nested(&na, &nb) || nested(&nb, &na) {
                    why.push(format!("{wa} `{a}` and {wb} `{b}` overlap"));
                }
            }
        }
        let memory_mb = self.memory_mb.unwrap_or(DEFAULT_MEMORY_MB);
        if !(64..=MAX_MEMORY_MB).contains(&memory_mb) {
            why.push(format!(
                "`memoryMb: {memory_mb}` must be from 64 to {MAX_MEMORY_MB}"
            ));
        }
        let cpus = self.cpus.unwrap_or(DEFAULT_CPUS);
        if !(cpus.is_finite() && (0.1..=MAX_CPUS).contains(&cpus)) {
            why.push(format!("`cpus: {cpus}` must be from 0.1 to {MAX_CPUS}"));
        }
        if !self.feeds.is_empty() && self.network != NetworkPolicy::Registries {
            why.push(
                "`feeds` need `network: registries` (a feed is reached through the app's proxy)"
                    .into(),
            );
        }
        for f in &self.feeds {
            if !is_valid_key(f) {
                why.push(format!("feed `{f}` is not a broker service name"));
            }
        }
        for name in self.env.keys() {
            if let Some(r) = env_refusal(name) {
                why.push(format!("env: {r}"));
            }
        }
        for (what, globs) in [("reports", &self.reports), ("artifacts", &self.artifacts)] {
            for g in globs {
                if let Some(r) = glob_refusal(g) {
                    why.push(format!("{what}: {r}"));
                }
            }
        }
        for (what, v) in [
            ("snapshotMaxMb", self.snapshot_max_mb),
            ("artifactsMaxMb", self.artifacts_max_mb),
            ("reportsMaxMb", self.reports_max_mb),
            ("packagesMaxMb", self.packages_max_mb),
        ] {
            if let Some(v) = v {
                if v == 0 || v > MAX_TRANSFER_MB {
                    why.push(format!("`{what}: {v}` must be from 1 to {MAX_TRANSFER_MB}"));
                }
            }
        }
        if !why.is_empty() {
            return Err(why);
        }
        Ok(ResolvedJob {
            engine: self.engine,
            os,
            image: self.image.clone(),
            pinned: image_is_pinned(&self.image),
            steps,
            source,
            workdir,
            output,
            caches: self.caches.clone(),
            memory_mb,
            cpus,
            network: self.network,
            feeds: self.feeds.clone(),
            mounts,
            env: self.env.clone(),
            reports: self.reports.clone(),
            artifacts: self.artifacts.clone(),
            snapshot_max_bytes: mb(self.snapshot_max_mb, DEFAULT_SNAPSHOT_MAX_MB),
            artifacts_max_bytes: mb(self.artifacts_max_mb, DEFAULT_ARTIFACTS_MAX_MB),
            reports_max_bytes: mb(self.reports_max_mb, DEFAULT_REPORTS_MAX_MB),
            restore,
            packages,
            packages_max_bytes: mb(self.packages_max_mb, DEFAULT_PACKAGES_MAX_MB),
            stack,
            tls_root: self.tls_root.clone(),
        })
    }
}

/// Why `glob` cannot pick files under the output folder, or `None`.
pub fn glob_refusal(glob: &str) -> Option<String> {
    if glob.is_empty()
        || glob.starts_with(['/', '\\'])
        || glob.contains(':')
        || glob.split(['/', '\\']).any(|p| p == "..")
    {
        return Some(format!(
            "`{glob}` must be a pattern relative to the output folder (no leading `/`, no `..`)"
        ));
    }
    None
}

/// Whether `path` (`/`-separated, relative) matches `glob`: `*` and `?`
/// within one segment, `**` across segments.
pub fn glob_matches(glob: &str, path: &str) -> bool {
    fn seg(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => seg(&p[1..], s) || (!s.is_empty() && seg(p, &s[1..])),
            (Some(b'?'), Some(_)) => seg(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => seg(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn parts(g: &[&str], p: &[&str]) -> bool {
        match g.first() {
            None => p.is_empty(),
            Some(&"**") => parts(&g[1..], p) || (!p.is_empty() && parts(g, &p[1..])),
            Some(first) => {
                !p.is_empty() && seg(first.as_bytes(), p[0].as_bytes()) && parts(&g[1..], &p[1..])
            }
        }
    }
    let g: Vec<&str> = glob.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    let p: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    parts(&g, &p)
}

/// Every job of every component of `doc`, as `(stack, component, job)`.
pub fn all_jobs(doc: &StacksDocument) -> Vec<(&str, &str, &str, &JobDef)> {
    let mut out = Vec::new();
    for (s, stack) in &doc.stacks {
        for (c, comp) in &stack.components {
            for (j, def) in &comp.jobs {
                out.push((s.as_str(), c.as_str(), j.as_str(), def));
            }
        }
    }
    out
}

/// A finding per refused job setting, and a warning per credential-shaped
/// step word or env value (the definition is committed).
pub fn validate(stack_name: &str, stack: &StackDef, out: &mut Vec<Diagnostic>) {
    use crate::credentials::{detect_argv, detect_env, ADVICE};
    for (c, comp) in &stack.components {
        for (j, def) in &comp.jobs {
            let base = format!("stacks.{stack_name}.components.{c}.jobs.{j}");
            if !is_valid_key(j) {
                out.push(Diagnostic {
                    severity: Severity::Error,
                    rule: Rule::InvalidKey,
                    path: base.clone(),
                    message: format!("job name `{j}` must match [A-Za-z0-9._-]"),
                });
            }
            if let Err(why) = def.resolve() {
                for message in why {
                    out.push(Diagnostic {
                        severity: Severity::Error,
                        rule: Rule::JobContainment,
                        path: base.clone(),
                        message,
                    });
                }
                continue;
            }
            for (i, s) in def.steps.iter().enumerate() {
                let argv = match s {
                    StepDef::Argv(a) | StepDef::Full { argv: a, .. } => a.clone(),
                    StepDef::Shell { run, .. } => {
                        run.split_whitespace().map(str::to_owned).collect()
                    }
                    StepDef::Line(_) => continue,
                };
                if let Some((_, kind)) = detect_argv(&argv).first() {
                    out.push(Diagnostic {
                        severity: Severity::Warning,
                        rule: Rule::InlineCredential,
                        path: format!("{base}.steps[{i}]"),
                        message: format!(
                            "`{base}.steps[{i}]` holds what looks like {}; {ADVICE}",
                            kind.describe()
                        ),
                    });
                }
            }
            for (k, v) in &def.env {
                if let Some(kind) = detect_env(k, v) {
                    out.push(Diagnostic {
                        severity: Severity::Warning,
                        rule: Rule::InlineCredential,
                        path: format!("{base}.env.{k}"),
                        message: format!(
                            "`{base}.env.{k}` holds what looks like {}; {ADVICE}",
                            kind.describe()
                        ),
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(yaml: &str) -> JobDef {
        crate::yaml::from_str(yaml).expect("job parses")
    }

    fn refusals(yaml: &str) -> Vec<String> {
        job(yaml).resolve().expect_err("refused")
    }

    const OK: &str =
        "image: docker.io/library/alpine:3.20\nsteps: [[sh, -c, 'echo hi > /out/x']]\n";

    #[test]
    fn a_minimal_job_gets_safe_defaults() {
        let r = job(OK).resolve().unwrap();
        assert_eq!(r.engine, JobEngine::Podman);
        assert_eq!(r.os, JobOs::Linux);
        assert_eq!(r.network, NetworkPolicy::None);
        assert_eq!(r.memory_mb, DEFAULT_MEMORY_MB);
        assert_eq!(r.cpus, DEFAULT_CPUS);
        assert_eq!(r.source, "/src");
        assert_eq!(r.workdir, "/src");
        assert_eq!(r.output, "/out");
        assert_eq!(r.steps[0].timeout_secs, DEFAULT_STEP_TIMEOUT.as_secs());
        assert!(!r.pinned);
        let pinned = format!(
            "image: docker.io/library/alpine@sha256:{}\nsteps: [[/bin/true]]\n",
            "a".repeat(64)
        );
        assert!(job(&pinned).resolve().unwrap().pinned);
    }

    #[test]
    fn a_job_that_asks_for_a_writable_source_is_refused() {
        let why = refusals(&format!("{OK}source: {{path: /src, readOnly: false}}\n"));
        assert!(why[0].contains("read-only"), "{why:?}");
        // Negative control: the same source read-only is fine.
        job(&format!("{OK}source: {{path: /src, readOnly: true}}\n"))
            .resolve()
            .unwrap();
    }

    #[test]
    fn a_job_mount_of_an_engine_socket_a_credential_folder_or_the_home_is_refused() {
        for (host, word) in [
            ("/run/user/1000/podman/podman.sock", "engine"),
            ("/var/run/docker.sock", "engine"),
            ("/var/run", "engine"),
            (r"//./pipe/docker_engine", "absolute"),
            ("/home/p/.ssh", "credentials"),
            ("/home/p/.config/gcloud/x", "credentials"),
            (r"C:\Users\p\.azure", "credentials"),
            ("/home/p/.local/share/containers", "credentials"),
            ("~/sdk", "home"),
            ("$HOME/sdk", "home"),
            ("sdk", "absolute"),
            ("/", "root"),
            (r"C:\", "root"),
            ("/opt/a,b", "separator"),
            ("/opt/../home", ".."),
        ] {
            let why = refusals(&format!("{OK}mounts: [{{host: '{host}', at: /x}}]\n"));
            assert!(why.iter().any(|w| w.contains(word)), "{host}: {why:?}");
        }
        // Negative control: an ordinary folder, read-only, passes here (the
        // runner still wants it on the person's list).
        job(&format!("{OK}mounts: [{{host: /opt/sdk, at: /sdk}}]\n"))
            .resolve()
            .unwrap();
        let why = refusals(&format!(
            "{OK}mounts: [{{host: /opt/sdk, at: /sdk, readOnly: false}}]\n"
        ));
        assert!(why[0].contains("read-only"), "{why:?}");
    }

    #[test]
    fn a_shell_string_step_is_refused_unless_the_shell_is_named() {
        let why = refusals("image: a\nsteps: ['make && make test']\n");
        assert!(why[0].contains("shell string"), "{why:?}");
        let r = job("image: a\nsteps: [{shell: /bin/sh, run: 'make && make test', timeout: 5s}]\n")
            .resolve()
            .unwrap();
        assert_eq!(r.steps[0].argv, ["/bin/sh", "-c", "make && make test"]);
        assert_eq!(r.steps[0].timeout_secs, 5);
        let r = job("image: a\nos: windows\nengine: docker\nsteps: [{shell: cmd, run: 'msbuild /t:Build'}]\n")
            .resolve()
            .unwrap();
        assert_eq!(
            r.steps[0].argv,
            ["cmd", "/d", "/s", "/c", "msbuild /t:Build"]
        );
        assert_eq!(r.source, r"C:\src");
        let why = refusals("image: a\nsteps: [{shell: python, run: 'x'}]\n");
        assert!(why[0].contains("names the shell"), "{why:?}");
    }

    #[test]
    fn limits_and_names_outside_what_a_job_may_have_are_refused() {
        for (extra, word) in [
            ("memoryMb: 999999\n", "memoryMb"),
            ("cpus: 0\n", "cpus"),
            ("timeout: 7h\n", "timeout"),
            ("timeout: soon\n", "timeout"),
            ("memroyMb: 10\n", "not a job setting"),
            ("env: {DOCKER_HOST: tcp://x}\n", "DOCKER_HOST"),
            ("feeds: [nuget]\n", "registries"),
            ("reports: ['../x']\n", "relative"),
            ("artifacts: ['/etc/*']\n", "relative"),
            ("output: /src/out\n", "overlap"),
            ("caches: {npm: /out}\n", "overlap"),
            ("output: relative\n", "absolute"),
            ("engine: podman\nos: windows\n", "Linux containers only"),
            ("snapshotMaxMb: 0\n", "snapshotMaxMb"),
        ] {
            let why = refusals(&format!("{OK}{extra}"));
            assert!(why.iter().any(|w| w.contains(word)), "{extra}: {why:?}");
        }
    }

    /// A restore job runs Linux under podman, has no restore of its own
    /// and no reports or artifacts; its packages are mounted where the job
    /// says (or the OS's default). Registries are refused for Windows
    /// containers and for docker.
    #[test]
    fn a_restore_job_is_a_linux_job_whose_output_is_the_packages() {
        let win = "image: sdk\nengine: docker\nos: windows\nsteps: [[msbuild]]\n";
        let r = job(&format!(
            "{win}restore: {{image: sdk-linux, network: registries, feeds: [corp], steps: [[dotnet, restore]]}}\n"
        ))
        .resolve()
        .unwrap();
        assert_eq!(r.packages.as_deref(), Some(r"C:\packages"));
        let restore = r.restore.unwrap();
        assert_eq!(restore.os, JobOs::Linux);
        assert_eq!(restore.network, NetworkPolicy::Registries);
        assert_eq!(restore.feeds, ["corp"]);
        assert_eq!(
            r.packages_max_bytes,
            u64::from(DEFAULT_PACKAGES_MAX_MB) << 20
        );
        let lin = job(&format!(
            "{OK}restore: {{image: a, steps: [[x]]}}\npackages: /pk\n"
        ))
        .resolve()
        .unwrap();
        assert_eq!(lin.packages.as_deref(), Some("/pk"));
        for (extra, word) in [
            (
                "restore: {image: a, os: windows, engine: docker, steps: [[x]]}\n",
                "Linux job",
            ),
            (
                "restore: {image: a, steps: [[x]], restore: {image: b, steps: [[y]]}}\n",
                "no restore",
            ),
            (
                "restore: {image: a, steps: [[x]], artifacts: ['*']}\n",
                "whole output",
            ),
            (
                "restore: {image: a, steps: ['make']}\n",
                "restore: steps[0]",
            ),
            ("packages: /pk\n", "needs a `restore`"),
            (
                "restore: {image: a, steps: [[x]]}\npackages: /src/pk\n",
                "overlap",
            ),
            ("network: registries\nengine: docker\n", "podman only"),
        ] {
            let why = refusals(&format!("{OK}{extra}"));
            assert!(why.iter().any(|w| w.contains(word)), "{extra}: {why:?}");
        }
        let why = refusals(&format!("{win}network: registries\n"));
        assert!(
            why.iter().any(|w| w.contains("Windows containers")),
            "{why:?}"
        );
    }

    /// The refusals reach the definition's findings as errors at the
    /// job's path, so the Environment shows why and the runner refuses.
    /// A live-stack job is a Linux job under podman; `network: stack` is the
    /// stack alone, `stack: true` with `registries` adds the registries and
    /// nothing else; a TLS root needs the stack and is a plain host path;
    /// a restore never reaches the stack.
    #[test]
    fn a_job_reaches_the_running_stack_only_as_a_linux_podman_job() {
        let r = job(&format!("{OK}network: stack\n")).resolve().unwrap();
        assert!(r.stack && r.gateway() && !r.registries());
        let r = job(&format!("{OK}stack: true\nnetwork: registries\n"))
            .resolve()
            .unwrap();
        assert!(r.stack && r.registries());
        let r = job(&format!("{OK}stack: true\ntlsRoot: /opt/certs/root.pem\n"))
            .resolve()
            .unwrap();
        assert_eq!(r.tls_root.as_deref(), Some("/opt/certs/root.pem"));
        assert!(!job(OK).resolve().unwrap().stack);
        for (extra, word) in [
            ("stack: true\nengine: docker\n", "Linux job under podman"),
            (
                "stack: true\nengine: docker\nos: windows\n",
                "Linux job under podman",
            ),
            ("stack: true\nnetwork: internal\n", "adds nothing"),
            ("tlsRoot: /opt/certs/root.pem\n", "needs `stack: true`"),
            ("stack: true\ntlsRoot: certs/root.pem\n", "absolute"),
            ("stack: true\ntlsRoot: ~/certs/root.pem\n", "home"),
            ("stack: true\ntlsRoot: /home/p/.ssh/id.pem\n", "credentials"),
            ("network: stack\nfeeds: [corp]\n", "registries"),
            (
                "restore: {image: a, network: stack, steps: [[x]]}\n",
                "does not reach the running stack",
            ),
        ] {
            let why = refusals(&format!("{OK}{extra}"));
            assert!(why.iter().any(|w| w.contains(word)), "{extra}: {why:?}");
        }
    }

    #[test]
    fn a_refused_job_is_a_definition_error_at_its_path() {
        let doc = crate::definition::StacksDocument::parse(
            "stacks:
  app:
    components:
      api:
        driver: process
        command: api
        jobs:
          build:
            image: a
            steps: [[make]]
            source: {readOnly: false}
          test:
            image: a
            steps: [[make, test]]
",
        )
        .unwrap();
        let found = crate::definition::validate(&doc, &Default::default());
        let jobs: Vec<_> = found
            .iter()
            .filter(|d| d.rule == Rule::JobContainment)
            .collect();
        assert_eq!(jobs.len(), 1, "{found:?}");
        assert_eq!(jobs[0].path, "stacks.app.components.api.jobs.build");
        assert_eq!(jobs[0].severity, Severity::Error);
        assert_eq!(all_jobs(&doc).len(), 2);
    }

    #[test]
    fn globs_match_by_segment_and_across_folders() {
        assert!(glob_matches("test/**/*.trx", "test/a/b/r.trx"));
        assert!(glob_matches("test/**/*.trx", "test/r.trx"));
        assert!(!glob_matches("test/*.trx", "test/a/r.trx"));
        assert!(glob_matches("bin/**", "bin/a/b.dll"));
        assert!(glob_matches("*.xml", "junit.xml"));
        assert!(!glob_matches("*.xml", "x/junit.xml"));
        assert!(glob_matches("r?.xml", "r1.xml"));
    }
}
