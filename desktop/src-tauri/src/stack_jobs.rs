//! Stack jobs: build, run and test a component in a container, from a
//! snapshot the app takes, with results the app keeps.
//!
//! Agents never run build tools or product code on the host: they ask the
//! app. A job is one of a component's `jobs:` in the project's trusted
//! stack definition (see [`stack_core::component_jobs`]). Asked for, the
//! app:
//!
//! 1. checks the caller: the person may run any project's job; an agent
//!    only its own project's, only for its own stack instance (the slot its
//!    worktree is bound to), and never one the definition refuses;
//! 2. checks the definition is the one the person trusted (a changed job
//!    asks for trust again before it runs);
//! 3. takes the snapshot itself, from the requesting agent's own worktree
//!    (its commit plus every change, untracked files included, ignored
//!    files left out, no link followed out of it, size-capped): the agent
//!    never hands over a path ([`stack_core::snapshot`]);
//! 4. queues the job on the instance's queue: one runner per instance runs
//!    its jobs one at a time, in order; a caller sees its position;
//! 5. runs it under the container engine ([`contain::job`],
//!    [`contain::jobrun`]): the snapshot loaded into a fresh read-only
//!    volume, a fresh output volume, the job's caps, no network unless the
//!    definition says `internal` or `registries`, extra host folders only
//!    read-only and only from the person's own list. A `registries` job's
//!    gateway reaches only the hosts on the person's registry list
//!    ([`effective_registries`]) and the job's private feeds, which the app
//!    serves with the broker's token added on its side
//!    ([`broker::feed`]); the hosts it reached are kept with the record. A
//!    job's `restore` (a Linux job, typically with `registries`) runs
//!    first, and what it leaves in its output comes back as plain files
//!    mounted read-only into the job's own steps: that is how a Windows
//!    container job, which Docker gives no internal network, gets its
//!    packages. A live-stack test job (`stack: true`) is on the same kind
//!    of gateway network, where the gateway also forwards the published
//!    ports of the instance's running components, as the instance's stack
//!    runner lists them now (re-read every half second while the job runs,
//!    so a stopped component's port closes within about a second), never
//!    one of the app's own ports; the stack's hostname resolves to the
//!    gateway, and the stack's TLS root (a certificate from a folder on the
//!    person's list, never a key) is trusted inside;
//! 6. keeps a record per job (the snapshot's commit and patch hash, the
//!    image and its digest, the caps, the network, each step's timing and
//!    exit) with the log, the test reports and the artifacts, in a folder of
//!    the app's own. An agent reads back only the jobs it asked for.
//!
//! Jobs get no credentials. Host jobs are not run here: whether an agent
//! may ask for one at all is [`crate::agent_jobs`]'s setting.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use contain::job::{Engine, JobGateway, JobLink, JobSpec, Network, Os, Step};
use contain::jobrun::{self, Collect, Hooks, Pile, Runner, Status};
use contain::plan::{HostOs, Keep};
use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use stack_core::component_jobs::{
    glob_matches, JobEngine, JobOs, NetworkPolicy, ResolvedJob, PIDS_LIMIT,
};
use stack_core::definition::{StackDef, StacksDocument};
use stack_core::gate_store::{GateProject, Scope};

use crate::caller::Caller;
use crate::touch_gate::Action;

/// How every refusal starts.
pub const REFUSAL_LEAD: &str = "job refused:";
/// The folder under the app's config folder that holds the jobs.
pub const JOBS_DIR: &str = "stack-jobs";
/// Finished jobs kept (the newest), whatever their project.
pub const KEEP_JOBS: usize = 200;
/// The most of a log one read returns.
pub const LOG_CHUNK: u64 = 64 * 1024;
/// The largest report or artifact one read returns.
pub const MAX_FILE_READ: u64 = 4 * 1024 * 1024;

// ---- the person's list of folders jobs may read ------------------------------

/// The record the list is kept in (app-private gate storage).
pub const MOUNTS_RECORD: &str = "job-mounts";
/// What the list's grant is for.
pub const MOUNTS_TARGET: &str = "job-mounts";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredMounts {
    folders: Vec<String>,
}

/// The hash the person's grant for a list is over.
pub fn mounts_hash(folders: &[String]) -> String {
    crate::touch_gate::content_hash(&("job-mounts", folders))
}

/// The list as stored.
pub fn stored_mounts(store: &GateProject) -> Vec<String> {
    store
        .read::<StoredMounts>(Scope::Project, MOUNTS_RECORD)
        .ok()
        .flatten()
        .map(|s| s.folders)
        .unwrap_or_default()
}

/// The list that counts: empty unless the person's signed grant covers
/// exactly the stored list. A list written into the store by hand (or by
/// anything that can write the person's files) widens nothing.
pub fn effective_mounts(
    stored: &[String],
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
) -> Vec<PathBuf> {
    if stored.is_empty() || !granted(ActionKind::JobMounts, MOUNTS_TARGET, &mounts_hash(stored)) {
        return Vec::new();
    }
    stored.iter().map(PathBuf::from).collect()
}

/// Change the list: every folder must be one a job could ever mount, then
/// the person's key, then the record.
pub fn set_mounts(
    store: &GateProject,
    require: &dyn Fn(&Action<'_>) -> Result<(), String>,
    folders: Vec<String>,
) -> Result<(), String> {
    let mut clean: Vec<String> = Vec::new();
    for f in folders {
        let f = f.trim().to_owned();
        if f.is_empty() || clean.contains(&f) {
            continue;
        }
        if let Some(why) = stack_core::component_jobs::host_mount_refusal(&f) {
            return Err(format!("{REFUSAL_LEAD} {why}"));
        }
        clean.push(f);
    }
    require(&Action {
        kind: ActionKind::JobMounts,
        target: MOUNTS_TARGET,
        content_hash: &mounts_hash(&clean),
        description: &if clean.is_empty() {
            "Jobs may read no host folders".to_owned()
        } else {
            format!("Jobs may read these host folders: {}", clean.join(", "))
        },
    })?;
    store
        .write(
            Scope::Project,
            MOUNTS_RECORD,
            &StoredMounts { folders: clean },
        )
        .map_err(|e| e.to_string())
}

// ---- the person's list of registries jobs may reach ---------------------------

/// The record the list is kept in (app-private gate storage).
pub const REGISTRIES_RECORD: &str = "job-registries";
/// What the list's grant is for.
pub const REGISTRIES_TARGET: &str = "job-registries";

/// The hosts a `registries` job reaches when the person has set no list of
/// their own: the public package registries (npm, NuGet, PyPI, crates,
/// Maven Central). Container registries are not on it: a job's image is
/// pulled by the app, never from inside.
pub const DEFAULT_REGISTRIES: &[&str] = &[
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "api.nuget.org",
    "pypi.org",
    "files.pythonhosted.org",
    "crates.io",
    "index.crates.io",
    "static.crates.io",
    "repo1.maven.org",
    "repo.maven.apache.org",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredRegistries {
    hosts: Vec<String>,
}

/// The hash the person's grant for a list is over.
pub fn registries_hash(hosts: &[String]) -> String {
    crate::touch_gate::content_hash(&("job-registries", hosts))
}

/// The list as stored.
pub fn stored_registries(store: &GateProject) -> Vec<String> {
    store
        .read::<StoredRegistries>(Scope::Project, REGISTRIES_RECORD)
        .ok()
        .flatten()
        .map(|s| s.hosts)
        .unwrap_or_default()
}

/// The list that counts: the stored one when the person's signed grant
/// covers exactly it, else the defaults. A list written into the store by
/// hand widens nothing.
pub fn effective_registries(
    stored: &[String],
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
) -> Vec<String> {
    if stored.is_empty()
        || !granted(
            ActionKind::JobRegistries,
            REGISTRIES_TARGET,
            &registries_hash(stored),
        )
    {
        return DEFAULT_REGISTRIES.iter().map(|h| (*h).to_owned()).collect();
    }
    stored.to_vec()
}

/// Why `host` cannot be on the list: a name (`registry.example.com`) or
/// every name under a domain (`*.example.com`), never an address, a port
/// or a bare word. Names that resolve to a private address are refused
/// when a job connects, whatever the list says.
pub fn registry_host_refusal(host: &str) -> Option<String> {
    let name = host.strip_prefix("*.").unwrap_or(host);
    let shaped = !name.is_empty()
        && name.contains('.')
        && !name.starts_with(['.', '-'])
        && !name.ends_with(['.', '-'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    let address = name.parse::<std::net::IpAddr>().is_ok()
        || name
            .rsplit('.')
            .next()
            .is_some_and(|tld| tld.chars().all(|c| c.is_ascii_digit()));
    if !shaped || address {
        return Some(format!(
            "`{host}` is not a host name (write names like registry.example.com or *.example.com; no addresses or ports)"
        ));
    }
    None
}

/// Change the list: every host a name, then the person's key, then the
/// record. An empty list goes back to the defaults.
pub fn set_registries(
    store: &GateProject,
    require: &dyn Fn(&Action<'_>) -> Result<(), String>,
    hosts: Vec<String>,
) -> Result<(), String> {
    let mut clean: Vec<String> = Vec::new();
    for h in hosts {
        let h = h.trim().to_ascii_lowercase();
        if h.is_empty() || clean.contains(&h) {
            continue;
        }
        if let Some(why) = registry_host_refusal(&h) {
            return Err(format!("{REFUSAL_LEAD} {why}"));
        }
        clean.push(h);
    }
    require(&Action {
        kind: ActionKind::JobRegistries,
        target: REGISTRIES_TARGET,
        content_hash: &registries_hash(&clean),
        description: &if clean.is_empty() {
            "Jobs on the registries network reach the public package registries".to_owned()
        } else {
            format!(
                "Jobs on the registries network may reach these hosts: {}",
                clean.join(", ")
            )
        },
    })?;
    store
        .write(
            Scope::Project,
            REGISTRIES_RECORD,
            &StoredRegistries { hosts: clean },
        )
        .map_err(|e| e.to_string())
}

// ---- records ---------------------------------------------------------------

/// Who asked for a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Requester {
    Person,
    Agent {
        #[serde(rename = "processId")]
        process_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
}

/// What the snapshot was.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub patch_hash: String,
    pub added: u32,
    pub changed: u32,
    pub deleted: u32,
    pub files: u32,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// The image a job ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageFacts {
    pub name: String,
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub digests: Vec<String>,
}

/// The limits a job ran under.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Caps {
    pub memory_mb: u32,
    pub cpus: f64,
    pub pids_limit: u32,
    pub step_timeouts_secs: Vec<u64>,
    pub snapshot_max_bytes: u64,
    pub reports_max_bytes: u64,
    pub artifacts_max_bytes: u64,
}

/// One step as it ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub millis: u64,
}

/// One file brought back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    pub path: String,
    pub bytes: u64,
}

/// What a job's network let through: the hosts its proxy reached (with
/// how many connections), what its feeds answered, and what was refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkLog {
    #[serde(default)]
    pub reached: Vec<String>,
    #[serde(default)]
    pub feeds: Vec<String>,
    #[serde(default)]
    pub refused: Vec<String>,
}

/// How a job's restore ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRecord {
    pub image: ImageFacts,
    pub network: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds: Vec<String>,
    /// Where the packages were mounted in the job's steps.
    pub packages_at: String,
    pub status: String,
    #[serde(default)]
    pub steps: Vec<StepRecord>,
    /// The package files that came back, and their bytes.
    pub files: u32,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_log: Option<NetworkLog>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One job: what was asked, what it ran from and under, how it went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: String,
    pub project_id: u32,
    pub stack: String,
    pub slot: u32,
    /// `<stack>-<slot>`: the queue it waited on.
    pub instance: String,
    pub component: String,
    pub job: String,
    pub requester: Requester,
    /// The requester's own words, unverified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// queued | running | done | failed | timed-out | cancelled | error |
    /// interrupted.
    pub status: String,
    pub queued_utc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_utc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_utc: Option<String>,
    /// The stack definition's trust hash the job ran under.
    pub definition_hash: String,
    pub snapshot: SnapshotFacts,
    pub image: ImageFacts,
    pub engine: String,
    pub os: String,
    pub network: String,
    /// The job reached the running stack instance's ports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reaches_stack: bool,
    /// The private feeds the job reached through the app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds: Vec<String>,
    pub caps: Caps,
    /// The restore that ran first, when the job has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreRecord>,
    /// What the job's own network let through (`registries` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_log: Option<NetworkLog>,
    #[serde(default)]
    pub steps: Vec<StepRecord>,
    #[serde(default)]
    pub reports: Vec<FileRecord>,
    #[serde(default)]
    pub artifacts: Vec<FileRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl JobRecord {
    pub fn finished(&self) -> bool {
        !matches!(self.status.as_str(), "queued" | "running")
    }
}

/// Whether `caller` may see (and read the files of, and cancel) `record`:
/// the person always; an agent only a job of its own project that it, or
/// an agent it started, asked for. `in_subtree(root, id)` answers whether
/// row `id` was started by `root` (transitively).
pub fn visible_to(
    caller: &Caller,
    record: &JobRecord,
    in_subtree: &dyn Fn(u32, u32) -> bool,
) -> bool {
    let Some(grant) = caller.grant() else {
        return true;
    };
    if grant.project_id != Some(record.project_id) {
        return false;
    }
    match &record.requester {
        Requester::Person => false,
        Requester::Agent { process_id, .. } => {
            *process_id == grant.process_id || in_subtree(grant.process_id, *process_id)
        }
    }
}

// ---- the instance an agent works on ------------------------------------------

/// The slot of `stack` whose bound work item holds `worktree`; with no such
/// binding, slot 0 of a one-slot stack; else `None` (the agent's worktree
/// belongs to no instance, so it may run no job).
pub fn agent_slot(
    stack: &StackDef,
    project_dir: &Path,
    worktree: &Path,
    active: &stack_core::intent::ActiveRecord,
) -> Option<u32> {
    bound_slot(stack, project_dir, worktree, active)
        .or_else(|| (stack.slots.count.max(1) == 1).then_some(0))
}

/// The slot of `stack` whose bound work item holds `worktree`, with no
/// fallback: a job that reaches the running stack runs only for an agent
/// bound to that instance.
pub fn bound_slot(
    stack: &StackDef,
    project_dir: &Path,
    worktree: &Path,
    active: &stack_core::intent::ActiveRecord,
) -> Option<u32> {
    let work = if stack.work_dir.is_absolute() {
        stack.work_dir.clone()
    } else {
        project_dir.join(&stack.work_dir)
    };
    let canon = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let wt = canon(worktree);
    for (slot, bound) in &active.slots {
        let Ok(slot) = slot.parse::<u32>() else {
            continue;
        };
        let item = canon(&stack_core::workspace::ItemRecord::dir(&work, &bound.item));
        if wt.starts_with(&item) {
            return Some(slot);
        }
    }
    None
}

// ---- the runner --------------------------------------------------------------

/// What makes the engine client for a job: the engine, and variables the
/// client gets on top of the app's own (a gateway's link secret, passed
/// into its container by name).
pub type RunnerFor = Arc<dyn Fn(JobEngine, &[(String, String)]) -> Arc<dyn Runner> + Send + Sync>;

/// A job's restore, not yet run.
struct RestorePending {
    spec: JobSpec,
    image: String,
    pinned: bool,
    feeds: Vec<String>,
    max: u64,
    at: String,
}

/// A job not yet run: what the runner needs beyond its record.
struct Pending {
    spec: JobSpec,
    reports: Vec<String>,
    artifacts: Vec<String>,
    reports_max: u64,
    artifacts_max: u64,
    engine: JobEngine,
    feeds: Vec<String>,
    restore: Option<RestorePending>,
    /// The hosts the job's gateway reaches (the person's list as it
    /// counted when the job was asked for).
    registries: Vec<String>,
    /// The job itself reaches the registries (else only its restore does).
    main_registries: bool,
    /// The running stack, for a live-stack job.
    stack: Option<StackReach>,
    /// The app's own ports: never forwarded.
    app_ports: Vec<u16>,
}

/// The ports of one stack instance's running components, as its stack
/// runner lists them now.
pub type StackPorts = Arc<dyn Fn() -> BTreeSet<u16> + Send + Sync>;

/// How a live-stack job reaches the instance.
#[derive(Clone)]
struct StackReach {
    ports: StackPorts,
    /// The stack's hostname: an alias of the gateway inside.
    host: Option<String>,
    /// The stack's TLS root certificate on the host.
    tls_root: Option<PathBuf>,
}

/// How often a live-stack job's port list is read again.
pub const STACK_PORT_POLL: std::time::Duration = std::time::Duration::from_millis(500);
/// Where the stack's TLS files are mounted inside a job.
pub const TLS_AT: &str = "/chappa/tls";
/// The stack's root certificate inside, alone.
pub const TLS_ROOT_FILE: &str = "stack-root.pem";
/// The image's own trusted roots plus the stack's.
pub const TLS_BUNDLE_FILE: &str = "bundle.pem";
/// Where images keep their trusted roots: the first one the image has is
/// replaced (read-only) by the bundle, so clients that read the system
/// store trust the stack too.
pub const SYSTEM_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/cert.pem",
];
/// The largest root certificate (or image bundle) the app reads.
const MAX_TLS_READ: u64 = 4 * 1024 * 1024;

/// The app's side of a job's network: where the gateway program is, and
/// what the egress proxy may reach. Tests point it at a local build and
/// at loopback servers.
#[derive(Clone)]
pub struct NetConfig {
    /// The gateway program; `None`: the bundle's static Linux helper.
    pub gateway_bin: Option<PathBuf>,
    pub gateway_image: String,
    /// How the proxy resolves names; `None`: the system's.
    pub resolve: Option<contain::host::Resolver>,
    /// Lets the proxy reach loopback and private addresses. Tests only.
    pub allow_private_egress: bool,
    pub egress_ports: Vec<u16>,
    /// The broker the feeds ask; `None`: the app's.
    pub broker: Option<Arc<broker::engine::Broker>>,
    /// How often a feed call waiting for the person is asked about again.
    pub feed_poll: std::time::Duration,
}

impl Default for NetConfig {
    fn default() -> Self {
        NetConfig {
            gateway_bin: None,
            gateway_image: crate::contained::GATEWAY_IMAGE.to_owned(),
            resolve: None,
            allow_private_egress: false,
            egress_ports: vec![443],
            broker: None,
            feed_poll: std::time::Duration::from_secs(1),
        }
    }
}

#[derive(Default)]
struct State {
    records: HashMap<String, JobRecord>,
    pending: HashMap<String, Pending>,
    cancels: HashMap<String, Arc<AtomicBool>>,
    /// Waiting jobs per instance key, in order.
    queues: HashMap<String, VecDeque<String>>,
    /// The job each instance's runner is on.
    running: HashMap<String, String>,
}

struct Inner {
    root: Option<PathBuf>,
    runner: RunnerFor,
    state: Mutex<State>,
    net: Mutex<NetConfig>,
}

/// The jobs: their queues, runners and records. Cloning shares them. The
/// default holds no folder and refuses every job.
#[derive(Clone)]
pub struct StackJobs {
    inner: Arc<Inner>,
}

impl Default for StackJobs {
    fn default() -> Self {
        StackJobs::new(None, real_runner())
    }
}

/// The engine program on this machine.
pub fn real_runner() -> RunnerFor {
    Arc::new(
        |e: JobEngine, env: &[(String, String)]| -> Arc<dyn Runner> {
            Arc::new(contain::engine::Cli {
                program: e.program().to_owned(),
                env: env.to_vec(),
            })
        },
    )
}

/// One job asked for.
pub struct Submit<'a> {
    pub project_id: u32,
    /// The folder the trusted stack definition is in.
    pub definition_dir: &'a Path,
    /// Its trusted hash: the definition must still have it.
    pub definition_hash: &'a str,
    pub stack: Option<&'a str>,
    /// The slot the job is for (already checked against the caller).
    pub slot: u32,
    pub component: &'a str,
    pub job: &'a str,
    /// The folder the snapshot is taken from.
    pub worktree: &'a Path,
    pub requester: Requester,
    pub reason: Option<String>,
    /// The person's list of folders jobs may read.
    pub allowed_mounts: Vec<PathBuf>,
    /// Folders no extra mount may overlap.
    pub keep: Vec<Keep>,
    /// Podman runs in a machine VM on this host.
    pub machine: bool,
    /// The hosts a `registries` job reaches (the person's list as it
    /// counts now).
    pub registries: Vec<String>,
    /// The project's broker services a job may name as a feed (HTTP ones).
    pub feeds_available: Vec<String>,
    /// The instance's running components' ports, for a live-stack job
    /// (`None`: the instance's stack runner is not known to the app).
    pub stack_ports: Option<StackPorts>,
    /// The app's own ports (control surface, sources' listeners).
    pub app_ports: Vec<u16>,
}

/// A queued job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Queued {
    pub id: String,
    /// 0 = running now, 1 = next, …
    pub position: usize,
}

/// A refusal: status and message.
pub type Refusal = (u16, String);

fn refuse<T>(status: u16, why: impl std::fmt::Display) -> Result<T, Refusal> {
    Err((status, format!("{REFUSAL_LEAD} {why}")))
}

fn new_id() -> String {
    let hex = crate::control_http::random_hex(6).unwrap_or_else(|_| {
        format!(
            "{:012x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0)
                & 0xffff_ffff_ffff
        )
    });
    format!("j{hex}")
}

/// A key of `[a-z0-9-]` for the caches of one instance and component.
pub fn cache_key(project_id: u32, stack: &str, slot: u32, component: &str) -> String {
    let raw = format!("{stack}-{slot}-{component}");
    let mut clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    clean.truncate(28);
    let h = crate::touch_gate::content_hash(&raw);
    format!("p{project_id}-{}-{}", clean.trim_matches('-'), &h[..6])
}

/// The JobSpec a resolved job runs as (the image still by name).
fn spec_of(
    id: &str,
    cache_key: &str,
    r: &ResolvedJob,
    allowed_mounts: Vec<PathBuf>,
    keep: Vec<Keep>,
    machine: bool,
) -> JobSpec {
    JobSpec {
        id: id.to_owned(),
        cache_key: cache_key.to_owned(),
        engine: match r.engine {
            JobEngine::Podman => Engine::Podman,
            JobEngine::Docker => Engine::Docker,
        },
        os: match r.os {
            JobOs::Linux => Os::Linux,
            JobOs::Windows => Os::Windows,
        },
        host: HostOs::this(),
        // Only podman runs its containers in a machine VM; docker on
        // Windows mounts host folders as Windows spells them.
        machine: machine && r.engine == JobEngine::Podman,
        image: r.image.clone(),
        steps: r
            .steps
            .iter()
            .map(|s| Step {
                argv: s.argv.clone(),
                timeout_secs: s.timeout_secs,
            })
            .collect(),
        source_at: r.source.clone(),
        workdir: r.workdir.clone(),
        output_at: r.output.clone(),
        caches: r
            .caches
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        mounts: r
            .mounts
            .iter()
            .map(|m| (PathBuf::from(&m.host), m.at.clone()))
            .collect(),
        allowed_mounts,
        keep,
        memory_mb: r.memory_mb,
        cpus: r.cpus,
        pids_limit: PIDS_LIMIT,
        network: if r.gateway() {
            Network::Gateway
        } else {
            match r.network {
                NetworkPolicy::None => Network::None,
                NetworkPolicy::Internal => Network::Internal,
                NetworkPolicy::Registries | NetworkPolicy::Stack => Network::Gateway,
            }
        },
        // The gateway and the app's folders are added when the job runs.
        gateway: None,
        app_mounts: Vec::new(),
        env: r.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    }
}

/// Everything [`contain::job::plan`] refuses about `spec` that is known
/// before it runs (its gateway is made then).
fn precheck(spec: &JobSpec) -> Result<(), Refusal> {
    let mut pre = spec.clone();
    if pre.network == Network::Gateway {
        pre.network = Network::Internal;
    }
    contain::job::plan(&pre).map(|_| ()).map_err(|e| (409, e))
}

/// The id of a job's restore: the job's own with `r` added, so its
/// volumes, network and containers carry a name of their own.
fn restore_id(id: &str) -> String {
    format!("{id}r")
}

/// The stack `name` of `doc` (its only or first one when `None`).
fn pick_stack<'a>(
    doc: &'a StacksDocument,
    name: Option<&str>,
) -> Result<(String, &'a StackDef), Refusal> {
    match name {
        Some(n) => doc
            .stacks
            .get(n)
            .map(|s| (n.to_owned(), s))
            .ok_or_else(|| (404, format!("{REFUSAL_LEAD} no stack `{n}`"))),
        None => doc
            .stacks
            .iter()
            .next()
            .map(|(n, s)| (n.clone(), s))
            .ok_or_else(|| (404, format!("{REFUSAL_LEAD} the project defines no stack"))),
    }
}

/// Load the trusted definition in `dir`: refused when it no longer has the
/// hash the person trusted.
pub fn load_trusted(dir: &Path, trusted_hash: &str) -> Result<StacksDocument, Refusal> {
    let now = stack_core::trust::definition_trust(dir)
        .map_err(|e| {
            (
                409,
                format!("{REFUSAL_LEAD} the stack definition does not load: {e}"),
            )
        })?
        .ok_or_else(|| (404, format!("{REFUSAL_LEAD} the project defines no stack")))?;
    if now.hash != trusted_hash {
        return refuse(
            409,
            "the stack definition changed since you trusted it; trust the project again before its jobs run",
        );
    }
    let (_, doc) = StacksDocument::load_from_project(dir)
        .map_err(|e| {
            (
                409,
                format!("{REFUSAL_LEAD} the stack definition does not load: {e}"),
            )
        })?
        .ok_or_else(|| (404, format!("{REFUSAL_LEAD} the project defines no stack")))?;
    Ok(doc)
}

/// One job of the definition, as the list shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDefDto {
    pub stack: String,
    pub component: String,
    pub job: String,
    pub engine: String,
    pub os: String,
    pub image: String,
    pub pinned: bool,
    pub network: String,
    pub memory_mb: Option<u32>,
    pub cpus: Option<f64>,
    pub steps: usize,
    /// Why it may not run, when the definition asks for too much.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
}

/// Every job the definition declares.
pub fn definitions(doc: &StacksDocument) -> Vec<JobDefDto> {
    stack_core::component_jobs::all_jobs(doc)
        .into_iter()
        .map(|(s, c, j, def)| {
            let resolved = def.resolve();
            let (memory_mb, cpus, refused) = match &resolved {
                Ok(r) => (Some(r.memory_mb), Some(r.cpus), Vec::new()),
                Err(why) => (None, None, why.clone()),
            };
            JobDefDto {
                stack: s.to_owned(),
                component: c.to_owned(),
                job: j.to_owned(),
                engine: def.engine.program().to_owned(),
                os: match def.os() {
                    JobOs::Linux => "linux".into(),
                    JobOs::Windows => "windows".into(),
                },
                image: def.image.clone(),
                pinned: stack_core::component_jobs::image_is_pinned(&def.image),
                network: if def.reaches_stack() && def.network != NetworkPolicy::Stack {
                    format!("{} + stack", def.network.as_str())
                } else {
                    def.network.as_str().to_owned()
                },
                memory_mb,
                cpus,
                steps: def.steps.len(),
                refused,
            }
        })
        .collect()
}

impl StackJobs {
    /// Jobs kept under `root` (`None`: refuse every job), run through the
    /// engine `runner` makes.
    pub fn new(root: Option<PathBuf>, runner: RunnerFor) -> Self {
        StackJobs {
            inner: Arc::new(Inner {
                root,
                runner,
                state: Mutex::new(State::default()),
                net: Mutex::new(NetConfig::default()),
            }),
        }
    }

    /// Set the app's side of the jobs' networks (tests point it at a local
    /// gateway build and loopback servers).
    pub fn set_net(&self, net: NetConfig) {
        *self.inner.net.lock().unwrap_or_else(|e| e.into_inner()) = net;
    }

    fn net(&self) -> NetConfig {
        self.inner
            .net
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The jobs folder under the app's config folder.
    pub fn installed(config_dir: &Path) -> Self {
        let root = config_dir.join(JOBS_DIR);
        if let Err(e) = project_model::atomic::ensure_private_dir(&root) {
            log::error!("[jobs] cannot secure {}: {e}", root.display());
        }
        let jobs = StackJobs::new(Some(root), real_runner());
        let me = jobs.clone();
        let _ = std::thread::Builder::new()
            .name("job-sweep".into())
            .spawn(move || me.sweep_leftovers());
        jobs
    }

    /// What jobs of an earlier run of the app left behind when it ended
    /// before their cleanup: the engines' containers, volumes and networks
    /// labelled as a job's (never a cache, never anything unlabelled), the
    /// gateways' folders, and the snapshots of jobs that never finished.
    pub fn sweep_leftovers(&self) {
        // A job of this run (or its restore) is never swept: asked each
        // time, so one that starts while the sweep runs is kept too.
        let known = |id: &str| {
            let st = self.lock();
            st.records.contains_key(id)
                || id
                    .strip_suffix('r')
                    .is_some_and(|job| st.records.contains_key(job))
        };
        for engine in [JobEngine::Podman, JobEngine::Docker] {
            let r = (self.inner.runner)(engine, &[]);
            if r.run(&["--version".into()]).is_err() {
                continue;
            }
            let e = match engine {
                JobEngine::Podman => Engine::Podman,
                JobEngine::Docker => Engine::Docker,
            };
            let removed = jobrun::sweep(r.as_ref(), e, &known);
            if !removed.is_empty() {
                log::info!(
                    "[jobs] removed what earlier jobs left in {}: {}",
                    engine.program(),
                    removed.join(", ")
                );
            }
        }
        if let Some(nets) = job_net_dir("x").parent() {
            if let Ok(entries) = fs::read_dir(nets) {
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if !known(&name) {
                        let _ = fs::remove_dir_all(e.path());
                    }
                }
            }
        }
        // A snapshot whose record is kept but not of this run: its job
        // never finished. (One without a record is being taken now.)
        if let Ok(root) = self.root() {
            if let Ok(entries) = fs::read_dir(root) {
                for e in entries.flatten() {
                    let id = e.file_name().to_string_lossy().into_owned();
                    if e.path().join("record.json").is_file() && !known(&id) {
                        let _ = fs::remove_file(e.path().join("snapshot.tar"));
                    }
                }
            }
        }
    }

    fn root(&self) -> Result<&Path, Refusal> {
        self.inner
            .root
            .as_deref()
            .ok_or((500, "stack jobs are not available in this run".to_owned()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn job_dir(&self, id: &str) -> Result<PathBuf, Refusal> {
        if !id.starts_with('j') || id.len() > 24 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err((404, format!("no job {id}")));
        }
        Ok(self.root()?.join(id))
    }

    fn persist(&self, record: &JobRecord) {
        let Ok(dir) = self.job_dir(&record.id) else {
            return;
        };
        if let Ok(text) = serde_json::to_string_pretty(record) {
            if let Err(e) = stack_core::jobs::write_atomic(&dir.join("record.json"), &text) {
                log::warn!("[jobs] record {} not written: {e}", record.id);
            }
        }
    }

    /// Queue one job; the caller is already judged ([`authorize`]).
    pub fn submit(&self, s: Submit<'_>) -> Result<Queued, Refusal> {
        let root = self.root()?.to_path_buf();
        let doc = load_trusted(s.definition_dir, s.definition_hash)?;
        let (stack_name, stack) = pick_stack(&doc, s.stack)?;
        if s.slot >= stack.slots.count.max(1) {
            return refuse(404, format!("stack `{stack_name}` has no slot {}", s.slot));
        }
        let Some(comp) = stack.components.get(s.component) else {
            return refuse(
                404,
                format!("no component `{}` in stack `{stack_name}`", s.component),
            );
        };
        let Some(def) = comp.jobs.get(s.job) else {
            return refuse(
                404,
                format!("component `{}` declares no job `{}`", s.component, s.job),
            );
        };
        let resolved = def
            .resolve()
            .map_err(|why| (409, format!("{REFUSAL_LEAD} {}", why.join("; "))))?;
        let restore_def = resolved.restore.as_deref();
        let wants_gateway = resolved.gateway() || restore_def.is_some_and(|r| r.gateway());
        if wants_gateway && !cfg!(any(target_os = "linux", windows)) {
            return refuse(
                409,
                "the registries network runs on Linux and Windows hosts only",
            );
        }
        for f in resolved
            .feeds
            .iter()
            .chain(restore_def.into_iter().flat_map(|r| r.feeds.iter()))
        {
            if !s.feeds_available.contains(f) {
                return refuse(
                    409,
                    format!(
                        "feed `{f}` is not an HTTP service of this project's credential broker (declare it in the project's `broker:` section, or as a service of your own)"
                    ),
                );
            }
        }
        let stack_reach = if resolved.stack {
            let Some(ports) = s.stack_ports.clone() else {
                return refuse(
                    409,
                    "the job reaches the running stack, and this instance's stack runner is not running in the app (start the stack's runner, then run the job)",
                );
            };
            let host = stack.hostname.clone();
            if let Some(h) = &host {
                if !contain::job::plain_host(h) {
                    return refuse(
                        409,
                        format!("the stack's hostname `{h}` is not a plain host name"),
                    );
                }
            }
            Some(StackReach {
                ports,
                host,
                tls_root: resolved.tls_root.as_ref().map(PathBuf::from),
            })
        } else {
            None
        };
        let id = new_id();
        let key = cache_key(s.project_id, &stack_name, s.slot, s.component);
        let mut spec = spec_of(
            &id,
            &key,
            &resolved,
            s.allowed_mounts.clone(),
            s.keep.clone(),
            s.machine,
        );
        let restore = match restore_def {
            None => None,
            Some(r) => {
                let rspec = spec_of(
                    &restore_id(&id),
                    &key,
                    r,
                    s.allowed_mounts.clone(),
                    s.keep.clone(),
                    s.machine,
                );
                precheck(&rspec)?;
                let at = resolved.packages.clone().unwrap_or_default();
                // The packages are mounted where the job says; the plan
                // checks the place with a stand-in folder now.
                spec.app_mounts.push((std::env::temp_dir(), at.clone()));
                Some(RestorePending {
                    spec: rspec,
                    image: r.image.clone(),
                    pinned: r.pinned,
                    feeds: r.feeds.clone(),
                    max: resolved.packages_max_bytes,
                    at,
                })
            }
        };
        // Everything the plan refuses is refused now, before a snapshot.
        precheck(&spec)?;
        spec.app_mounts.clear();
        if let Some(root) = stack_reach.as_ref().and_then(|r| r.tls_root.as_ref()) {
            tls_root_allowed(&spec, root)?;
        }

        let dir = root.join(&id);
        fs::create_dir_all(&dir).map_err(|e| (500, format!("{}: {e}", dir.display())))?;
        let snap_path = dir.join("snapshot.tar");
        let snapshot = take_snapshot(
            s.definition_dir,
            stack,
            s.worktree,
            resolved.snapshot_max_bytes,
            &snap_path,
        );
        let snapshot = match snapshot {
            Ok(f) => f,
            Err(e) => {
                let _ = fs::remove_dir_all(&dir);
                return refuse(409, format!("the snapshot could not be taken: {e}"));
            }
        };
        let instance = stack_core::intent::instance_id(&stack_name, s.slot);
        let record = JobRecord {
            id: id.clone(),
            project_id: s.project_id,
            stack: stack_name.clone(),
            slot: s.slot,
            instance: instance.clone(),
            component: s.component.to_owned(),
            job: s.job.to_owned(),
            requester: s.requester,
            reason: s.reason.map(|r| r.chars().take(500).collect()),
            status: "queued".into(),
            queued_utc: stack_core::intent::utc_now(),
            started_utc: None,
            ended_utc: None,
            definition_hash: s.definition_hash.to_owned(),
            snapshot,
            image: ImageFacts {
                name: resolved.image.clone(),
                pinned: resolved.pinned,
                id: None,
                digests: Vec::new(),
            },
            engine: resolved.engine.program().to_owned(),
            os: match resolved.os {
                JobOs::Linux => "linux".into(),
                JobOs::Windows => "windows".into(),
            },
            network: resolved.network.as_str().to_owned(),
            reaches_stack: resolved.stack,
            feeds: resolved.feeds.clone(),
            restore: None,
            network_log: None,
            caps: Caps {
                memory_mb: resolved.memory_mb,
                cpus: resolved.cpus,
                pids_limit: PIDS_LIMIT,
                step_timeouts_secs: resolved.steps.iter().map(|s| s.timeout_secs).collect(),
                snapshot_max_bytes: resolved.snapshot_max_bytes,
                reports_max_bytes: resolved.reports_max_bytes,
                artifacts_max_bytes: resolved.artifacts_max_bytes,
            },
            steps: Vec::new(),
            reports: Vec::new(),
            artifacts: Vec::new(),
            notes: Vec::new(),
            error: None,
        };
        // In memory first, then on disk: a sweep of an earlier run's
        // leftovers never takes a job it can see.
        let on_disk = record.clone();
        let queue_key = format!("{}/{instance}", s.project_id);
        let position = {
            let mut st = self.lock();
            st.records.insert(id.clone(), record);
            // Under the lock, so the runner's own writes come after it.
            self.persist(&on_disk);
            st.pending.insert(
                id.clone(),
                Pending {
                    spec,
                    reports: resolved.reports.clone(),
                    artifacts: resolved.artifacts.clone(),
                    reports_max: resolved.reports_max_bytes,
                    artifacts_max: resolved.artifacts_max_bytes,
                    engine: resolved.engine,
                    feeds: resolved.feeds.clone(),
                    restore,
                    registries: s.registries,
                    main_registries: resolved.registries(),
                    stack: stack_reach,
                    app_ports: s.app_ports,
                },
            );
            st.cancels
                .insert(id.clone(), Arc::new(AtomicBool::new(false)));
            let q = st.queues.entry(queue_key.clone()).or_default();
            q.push_back(id.clone());
            let pos = q.len();
            let start = !st.running.contains_key(&queue_key);
            if start {
                st.running.insert(queue_key.clone(), String::new());
            }
            (pos, start)
        };
        if position.1 {
            let me = self.clone();
            std::thread::Builder::new()
                .name(format!("job-runner {queue_key}"))
                .spawn(move || me.drain(&queue_key))
                .map_err(|e| (500, format!("the job runner could not start: {e}")))?;
        }
        self.prune();
        Ok(Queued {
            id,
            position: position.0,
        })
    }

    /// The instance's runner: one job at a time, in order, until the queue
    /// is empty.
    fn drain(&self, queue_key: &str) {
        loop {
            let next = {
                let mut st = self.lock();
                let id = st.queues.get_mut(queue_key).and_then(VecDeque::pop_front);
                match id {
                    None => {
                        st.running.remove(queue_key);
                        return;
                    }
                    Some(id) => {
                        st.running.insert(queue_key.to_owned(), id.clone());
                        let pending = st.pending.remove(&id);
                        let cancel = st.cancels.get(&id).cloned();
                        if let Some(r) = st.records.get_mut(&id) {
                            r.status = "running".into();
                            r.started_utc = Some(stack_core::intent::utc_now());
                        }
                        let record = st.records.get(&id).cloned();
                        (id, pending, cancel, record)
                    }
                }
            };
            let (id, pending, cancel, record) = next;
            let (Some(pending), Some(cancel), Some(record)) = (pending, cancel, record) else {
                continue;
            };
            self.persist(&record);
            let record = self.run_one(record, pending, &cancel);
            self.persist(&record);
            let mut st = self.lock();
            st.records.insert(id.clone(), record);
            st.cancels.remove(&id);
            st.running.insert(queue_key.to_owned(), String::new());
        }
    }

    fn run_one(&self, mut record: JobRecord, p: Pending, cancel: &AtomicBool) -> JobRecord {
        let dir = match self.job_dir(&record.id) {
            Ok(d) => d,
            Err((_, e)) => {
                record.status = "error".into();
                record.error = Some(e);
                return record;
            }
        };
        let log_path = dir.join("job.log");
        let snap_path = dir.join("snapshot.tar");
        let finish = |mut record: JobRecord| {
            record.ended_utc = Some(stack_core::intent::utc_now());
            let _ = fs::remove_file(&snap_path);
            record
        };
        if cancel.load(Ordering::SeqCst) {
            record.status = "cancelled".into();
            return finish(record);
        }
        let mut spec = p.spec;

        // The restore first: its output is the job's packages.
        if let Some(r) = p.restore {
            let packages = dir.join("restore");
            let (rec, files) = self.run_restore(
                &record,
                r,
                &p.registries,
                &packages,
                &snap_path,
                &log_path,
                cancel,
            );
            let ok = rec.status == "done";
            let (status, error) = (rec.status.clone(), rec.error.clone());
            let at = rec.packages_at.clone();
            record.restore = Some(rec);
            if !ok {
                record.status = if status == "done" {
                    "error".into()
                } else {
                    status
                };
                record.error = Some(match error {
                    Some(e) => format!("the restore did not finish: {e}"),
                    None => "the restore did not finish; the job's steps did not run".into(),
                });
                return finish(record);
            }
            spec.app_mounts.push((files, at));
        }

        let mut net: Option<JobNet> = None;
        if spec.network == Network::Gateway {
            let egress: &[String] = if p.main_registries {
                &p.registries
            } else {
                &[]
            };
            match self.start_net(
                &record,
                &spec.id,
                egress,
                &p.feeds,
                &dir,
                p.stack.as_ref(),
                &p.app_ports,
            ) {
                Ok(n) => {
                    spec.gateway = Some(n.gateway.clone());
                    if let Some((host, at)) = &n.feeds_dir {
                        spec.app_mounts.push((host.clone(), at.clone()));
                        spec.env.extend(contain::feeds::env(&p.feeds));
                    }
                    net = Some(n);
                }
                Err(e) => {
                    record.status = "error".into();
                    record.error = Some(e);
                    return finish(record);
                }
            }
        }
        let runner_env = net
            .as_ref()
            .map(|n| n.engine_env.clone())
            .unwrap_or_default();
        let runner = (self.inner.runner)(p.engine, &runner_env);
        let mut log = match fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            Ok(f) => f,
            Err(e) => {
                record.status = "error".into();
                record.error = Some(format!("the log could not be opened: {e}"));
                return finish(record);
            }
        };
        let facts =
            jobrun::resolve_image(runner.as_ref(), spec.engine, &record.image.name, &mut log);
        drop(log);
        let facts = match facts {
            Ok(f) => f,
            Err(e) => {
                record.status = "error".into();
                record.error = Some(e);
                return finish(record);
            }
        };
        record.image.id = Some(facts.id.clone());
        record.image.digests = facts.digests.clone();
        spec.image = facts.id;
        if let Some(root) = p.stack.as_ref().and_then(|r| r.tls_root.as_ref()) {
            match stack_tls(
                runner.as_ref(),
                &spec,
                root,
                &dir.join(format!("tls-{}", spec.id)),
            ) {
                Ok((mounts, env, note)) => {
                    spec.app_mounts.extend(mounts);
                    spec.env.extend(env);
                    record.notes.push(note);
                }
                Err(e) => {
                    record.status = "error".into();
                    record.error = Some(e);
                    return finish(record);
                }
            }
        }
        let plan = match contain::job::plan(&spec) {
            Ok(plan) => plan,
            Err(e) => {
                record.status = "error".into();
                record.error = Some(e);
                return finish(record);
            }
        };
        let (reports, artifacts) = (p.reports, p.artifacts);
        let classify = move |rel: &str| {
            if reports.iter().any(|g| glob_matches(g, rel)) {
                Some(Pile::Reports)
            } else if artifacts.iter().any(|g| glob_matches(g, rel)) {
                Some(Pile::Artifacts)
            } else {
                None
            }
        };
        // Over the TCP link the gateway is waited for; the socket is there
        // before it starts.
        let ready = net
            .as_ref()
            .filter(|n| n.tcp)
            .map(|n| move || n.host.wait_ready(crate::contained::LINK_WAIT));
        let out = jobrun::run_with(
            runner.as_ref(),
            &plan,
            &snap_path,
            &log_path,
            cancel,
            &Collect {
                classify: &classify,
                reports_max: p.reports_max,
                artifacts_max: p.artifacts_max,
                dest: dir.join("out"),
            },
            &Hooks {
                gateway_ready: ready.as_ref().map(|f| f as &dyn Fn() -> bool),
            },
        );
        if let Some(n) = &net {
            let l = n.log();
            write_network_log(&log_path, "", &l);
            record.network_log = Some(l);
        }
        drop(net);
        record.status = out.status.as_str().into();
        record.error = out.error;
        record.steps = steps_of(out.steps);
        record.reports = files_of(out.collected.reports);
        record.artifacts = files_of(out.collected.artifacts);
        record.notes.extend(out.collected.notes);
        if out.status == Status::Cancelled {
            record.notes.push("cancelled while it ran".into());
        }
        finish(record)
    }

    /// Run a job's restore from the same snapshot; what it leaves in its
    /// output comes back under `packages` as plain files. The record, and
    /// the folder the job's steps mount.
    #[allow(clippy::too_many_arguments)]
    fn run_restore(
        &self,
        job: &JobRecord,
        r: RestorePending,
        registries: &[String],
        packages: &Path,
        snap_path: &Path,
        log_path: &Path,
        cancel: &AtomicBool,
    ) -> (RestoreRecord, PathBuf) {
        let files = packages.join("artifacts");
        let mut rec = RestoreRecord {
            image: ImageFacts {
                name: r.image.clone(),
                pinned: r.pinned,
                id: None,
                digests: Vec::new(),
            },
            network: match r.spec.network {
                Network::None => "none",
                Network::Internal => "internal",
                Network::Gateway => "registries",
            }
            .into(),
            feeds: r.feeds.clone(),
            packages_at: r.at.clone(),
            status: "error".into(),
            steps: Vec::new(),
            files: 0,
            bytes: 0,
            network_log: None,
            notes: Vec::new(),
            error: None,
        };
        let mut spec = r.spec;
        let mut net: Option<JobNet> = None;
        if spec.network == Network::Gateway {
            match self.start_net(job, &spec.id, registries, &r.feeds, packages, None, &[]) {
                Ok(n) => {
                    spec.gateway = Some(n.gateway.clone());
                    if let Some((host, at)) = &n.feeds_dir {
                        spec.app_mounts.push((host.clone(), at.clone()));
                        spec.env.extend(contain::feeds::env(&r.feeds));
                    }
                    net = Some(n);
                }
                Err(e) => {
                    rec.error = Some(e);
                    return (rec, files);
                }
            }
        }
        let env = net
            .as_ref()
            .map(|n| n.engine_env.clone())
            .unwrap_or_default();
        let runner = (self.inner.runner)(JobEngine::Podman, &env);
        let mut log = match fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
        {
            Ok(f) => f,
            Err(e) => {
                rec.error = Some(format!("the log could not be opened: {e}"));
                return (rec, files);
            }
        };
        let _ = std::io::Write::write_all(&mut log, b"== restore\n");
        let facts = jobrun::resolve_image(runner.as_ref(), spec.engine, &r.image, &mut log);
        drop(log);
        let facts = match facts {
            Ok(f) => f,
            Err(e) => {
                rec.error = Some(e);
                return (rec, files);
            }
        };
        rec.image.id = Some(facts.id.clone());
        rec.image.digests = facts.digests;
        spec.image = facts.id;
        let plan = match contain::job::plan(&spec) {
            Ok(p) => p,
            Err(e) => {
                rec.error = Some(e);
                return (rec, files);
            }
        };
        let everything = |_: &str| Some(Pile::Artifacts);
        // Over the TCP link the gateway is waited for; the socket is there
        // before it starts.
        let ready = net
            .as_ref()
            .filter(|n| n.tcp)
            .map(|n| move || n.host.wait_ready(crate::contained::LINK_WAIT));
        let out = jobrun::run_with(
            runner.as_ref(),
            &plan,
            snap_path,
            log_path,
            cancel,
            &Collect {
                classify: &everything,
                reports_max: 0,
                artifacts_max: r.max,
                dest: packages.to_path_buf(),
            },
            &Hooks {
                gateway_ready: ready.as_ref().map(|f| f as &dyn Fn() -> bool),
            },
        );
        if let Some(n) = &net {
            let l = n.log();
            write_network_log(log_path, "restore ", &l);
            rec.network_log = Some(l);
        }
        drop(net);
        // The job's steps mount this folder even when nothing came back.
        let _ = fs::create_dir_all(&files);
        rec.status = out.status.as_str().into();
        rec.error = out.error;
        rec.steps = steps_of(out.steps);
        rec.files = out.collected.artifacts.len() as u32;
        rec.bytes = out.collected.artifacts.iter().map(|c| c.bytes).sum();
        // Over the cap is a failed restore: a build against part of its
        // packages would fail in ways that hide why.
        let over: Vec<String> = out
            .collected
            .notes
            .iter()
            .filter(|n| n.contains("over the"))
            .cloned()
            .collect();
        rec.notes = out.collected.notes;
        if rec.status == "done" && !over.is_empty() {
            rec.status = "failed".into();
            rec.error = Some(format!(
                "the packages are larger than packagesMaxMb ({} files left out)",
                over.len()
            ));
        }
        (rec, files)
    }

    /// Start the app's side of one job's `registries` network: the
    /// gateway's socket (Linux) or TCP link (Windows, where podman's
    /// containers run in a VM), its egress list, and the job's feeds served
    /// by the app with the broker's token added here.
    #[allow(clippy::too_many_arguments)]
    fn start_net(
        &self,
        job: &JobRecord,
        id: &str,
        registries: &[String],
        feeds: &[String],
        dir: &Path,
        stack: Option<&StackReach>,
        app_ports: &[u16],
    ) -> Result<JobNet, String> {
        let cfg = self.net();
        let lead = REFUSAL_LEAD;
        let bin = match &cfg.gateway_bin {
            Some(b) => b.clone(),
            None => {
                let exe = std::env::current_exe()
                    .map_err(|e| format!("{lead} the app's own folder is not known: {e}"))?;
                let exe_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
                crate::contained::find_helpers(
                    &crate::contained::helper_dirs(
                        &exe,
                        crate::contained::helper_arch(),
                        crate::contained::helper_triple(),
                        cfg!(target_os = "linux"),
                    ),
                    &exe_dir,
                )?
                .gateway
            }
        };
        let mut reserved = std::collections::BTreeSet::from([crate::control_http::bind_port()]);
        let bound = crate::control_http::BOUND_PORT.load(Ordering::Relaxed);
        if bound != 0 {
            reserved.insert(bound);
        }
        reserved.extend(app_ports.iter().copied().filter(|p| *p != 0));
        let gw_dir = job_net_dir(id);
        let mut host_cfg =
            contain::host::HostConfig::new(gw_dir.clone(), registries.to_vec(), reserved);
        host_cfg.egress_ports = cfg.egress_ports.clone();
        host_cfg.allow_private_egress = cfg.allow_private_egress;
        if let Some(r) = &cfg.resolve {
            host_cfg.resolve = r.clone();
        }
        let mut feeds_dir = None;
        if !feeds.is_empty() {
            let broker = cfg
                .broker
                .clone()
                .or_else(crate::broker_app::installed)
                .ok_or_else(|| format!("{lead} the credential broker is not running, so the job's feeds cannot be reached"))?;
            host_cfg.services.insert(
                contain::feeds::FEED_PORT,
                feed_service(broker, job, feeds, cfg.feed_poll),
            );
            // The tools' configuration: the feeds' addresses, no secret.
            let fdir = dir.join(format!("feeds-{id}"));
            fs::create_dir_all(&fdir).map_err(|e| format!("{}: {e}", fdir.display()))?;
            let nuget_org = registries
                .iter()
                .any(|h| contain::host::host_allowed(std::slice::from_ref(h), "api.nuget.org"));
            for (name, text) in contain::feeds::files(feeds, nuget_org) {
                fs::write(fdir.join(name), text).map_err(|e| e.to_string())?;
            }
            feeds_dir = Some((fdir, contain::feeds::FEEDS_AT.to_owned()));
        }
        let (host, link, engine_env, tcp) = start_gateway_host(host_cfg)?;
        let host = Arc::new(host);
        let follow = Arc::new(AtomicBool::new(false));
        if let Some(reach) = stack {
            // The list is set before the gateway starts and follows the
            // instance while the job runs: a component that stops loses
            // its port at the next read.
            let first = (reach.ports)();
            host.set_ports(&first)
                .map_err(|e| format!("{lead} the job's gateway port list: {e}"))?;
            let (gw, ports, stop) = (Arc::downgrade(&host), reach.ports.clone(), follow.clone());
            std::thread::Builder::new()
                .name(format!("job-ports {id}"))
                .spawn(move || {
                    let mut last = first;
                    while !stop.load(Ordering::SeqCst) {
                        std::thread::sleep(STACK_PORT_POLL);
                        let now = ports();
                        if now == last {
                            continue;
                        }
                        let Some(gw) = gw.upgrade() else { break };
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        if gw.set_ports(&now).is_ok() {
                            last = now;
                        }
                    }
                })
                .map_err(|e| format!("{lead} the job's port follower: {e}"))?;
        }
        Ok(JobNet {
            host,
            follow,
            gateway: JobGateway {
                image: cfg.gateway_image,
                bin,
                link,
                stack: stack.is_some(),
                stack_host: stack.and_then(|s| s.host.clone()),
            },
            engine_env,
            tcp,
            dir: gw_dir,
            feeds_dir,
        })
    }

    /// A job's record and, while it waits or runs, its position.
    pub fn get(&self, id: &str) -> Result<(JobRecord, Option<usize>), Refusal> {
        {
            let st = self.lock();
            if let Some(r) = st.records.get(id) {
                return Ok((r.clone(), position_in(&st, r)));
            }
        }
        let dir = self.job_dir(id)?;
        let text = fs::read_to_string(dir.join("record.json"))
            .map_err(|_| (404, format!("no job {id}")))?;
        let mut r: JobRecord =
            serde_json::from_str(&text).map_err(|_| (404, format!("no job {id}")))?;
        // A job left queued or running by an earlier run of the app.
        if !r.finished() {
            r.status = "interrupted".into();
        }
        Ok((r, None))
    }

    /// Every job of `project_id` kept, newest first, with positions.
    pub fn list(&self, project_id: u32) -> Vec<(JobRecord, Option<usize>)> {
        let mut out: HashMap<String, (JobRecord, Option<usize>)> = HashMap::new();
        if let Ok(root) = self.root() {
            if let Ok(entries) = fs::read_dir(root) {
                for e in entries.flatten() {
                    let id = e.file_name().to_string_lossy().into_owned();
                    if let Ok((r, pos)) = self.get(&id) {
                        if r.project_id == project_id {
                            out.insert(id, (r, pos));
                        }
                    }
                }
            }
        }
        let st = self.lock();
        for r in st.records.values().filter(|r| r.project_id == project_id) {
            out.insert(r.id.clone(), (r.clone(), position_in(&st, r)));
        }
        let mut v: Vec<_> = out.into_values().collect();
        v.sort_by(|a, b| {
            b.0.queued_utc
                .cmp(&a.0.queued_utc)
                .then(b.0.id.cmp(&a.0.id))
        });
        v
    }

    /// Cancel a job: a waiting one leaves the queue, a running one stops
    /// at once (its container removed).
    pub fn cancel(&self, id: &str) -> Result<JobRecord, Refusal> {
        let mut st = self.lock();
        let Some(r) = st.records.get(id).cloned() else {
            return Err((409, format!("job {id} is not waiting or running")));
        };
        if r.finished() {
            return Err((409, format!("job {id} has already ended ({})", r.status)));
        }
        if r.status == "queued" {
            for q in st.queues.values_mut() {
                q.retain(|x| x != id);
            }
            st.pending.remove(id);
            st.cancels.remove(id);
            let r = st.records.get_mut(id).expect("present");
            r.status = "cancelled".into();
            r.ended_utc = Some(stack_core::intent::utc_now());
            let r = r.clone();
            drop(st);
            if let Ok(dir) = self.job_dir(id) {
                let _ = fs::remove_file(dir.join("snapshot.tar"));
            }
            self.persist(&r);
            return Ok(r);
        }
        if let Some(c) = st.cancels.get(id) {
            c.store(true, Ordering::SeqCst);
        }
        Ok(r)
    }

    /// Part of a job's log from `offset`: the text, the next offset, and
    /// whether the job has ended (nothing more will come).
    pub fn log(&self, id: &str, offset: u64) -> Result<(String, u64, bool), Refusal> {
        let (r, _) = self.get(id)?;
        let path = self.job_dir(id)?.join("job.log");
        let mut text = Vec::new();
        let mut next = offset;
        if let Ok(mut f) = fs::File::open(&path) {
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            let from = offset.min(len);
            if f.seek(SeekFrom::Start(from)).is_ok() {
                let _ = (&mut f).take(LOG_CHUNK).read_to_end(&mut text);
            }
            next = from + text.len() as u64;
        }
        let done = r.finished() && {
            let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            next >= len
        };
        Ok((String::from_utf8_lossy(&text).into_owned(), next, done))
    }

    /// One report or artifact the record lists.
    pub fn file(&self, id: &str, path: &str) -> Result<Vec<u8>, Refusal> {
        let (r, _) = self.get(id)?;
        let pile = if r.reports.iter().any(|f| f.path == path) {
            "reports"
        } else if r.artifacts.iter().any(|f| f.path == path) {
            "artifacts"
        } else {
            return Err((404, format!("job {id} brought back no file {path}")));
        };
        let parts = contain::tarball::member_path(path).ok_or((404, format!("no file {path}")))?;
        let mut full = self.job_dir(id)?.join("out").join(pile);
        for p in parts {
            full.push(p);
        }
        let meta = fs::symlink_metadata(&full).map_err(|_| (404, format!("no file {path}")))?;
        if !meta.is_file() {
            return Err((404, format!("no file {path}")));
        }
        if meta.len() > MAX_FILE_READ {
            return Err((
                413,
                format!(
                    "{path} is larger than {} MB; open it from the stack view",
                    MAX_FILE_READ / (1024 * 1024)
                ),
            ));
        }
        fs::read(&full).map_err(|e| (500, e.to_string()))
    }

    /// Keep the newest [`KEEP_JOBS`] finished jobs.
    fn prune(&self) {
        let Ok(root) = self.root() else {
            return;
        };
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        let live: Vec<String> = {
            let st = self.lock();
            st.records
                .values()
                .filter(|r| !r.finished())
                .map(|r| r.id.clone())
                .collect()
        };
        let mut done: Vec<(String, String)> = entries
            .flatten()
            .filter_map(|e| {
                let id = e.file_name().to_string_lossy().into_owned();
                if live.contains(&id) {
                    return None;
                }
                let text = fs::read_to_string(e.path().join("record.json")).ok()?;
                let r: JobRecord = serde_json::from_str(&text).ok()?;
                Some((r.queued_utc, id))
            })
            .collect();
        if done.len() <= KEEP_JOBS {
            return;
        }
        done.sort();
        let extra = done.len() - KEEP_JOBS;
        for (_, id) in done.into_iter().take(extra) {
            let _ = fs::remove_dir_all(root.join(&id));
            self.lock().records.remove(&id);
        }
    }
}

// ---- a job's network on the app's side ---------------------------------------

/// One job's `registries` network while it runs: the gateway's app side
/// (dropping it stops it), what the plan needs to start the gateway
/// container, and the folder of the feeds' configuration.
struct JobNet {
    host: Arc<contain::host::GatewayHost>,
    /// Set when the job ends: the stack's port list stops being followed.
    follow: Arc<AtomicBool>,
    gateway: JobGateway,
    /// Variables the engine client gets (the TCP link's secret).
    engine_env: Vec<(String, String)>,
    /// The gateway dials the app over TCP (and is waited for).
    tcp: bool,
    dir: PathBuf,
    /// (host folder, container path) of the feeds' configuration.
    feeds_dir: Option<(PathBuf, String)>,
}

impl JobNet {
    fn log(&self) -> NetworkLog {
        NetworkLog {
            reached: self
                .host
                .reached()
                .into_iter()
                .map(|(h, n)| format!("{h} ({n})"))
                .collect(),
            feeds: self.host.served(),
            refused: self.host.refusals(),
        }
    }
}

impl Drop for JobNet {
    fn drop(&mut self) {
        self.follow.store(true, Ordering::SeqCst);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The folder of a job's gateway socket: short (a socket path is limited
/// to about 100 bytes) and the person's own.
fn job_net_dir(id: &str) -> PathBuf {
    #[cfg(any(target_os = "linux", windows))]
    {
        crate::contained::runtime_base().join("jobs").join(id)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        std::env::temp_dir().join("chappa-ai-jobs").join(id)
    }
}

/// A started gateway's app side, how the plan names its link, the engine
/// client's variables, and whether it dials the app over TCP.
type GatewayStart = (
    contain::host::GatewayHost,
    JobLink,
    Vec<(String, String)>,
    bool,
);

/// The gateway's app side on a Linux host: a socket in an owner-only
/// folder, mounted into the gateway container.
#[cfg(unix)]
fn start_gateway_host(cfg: contain::host::HostConfig) -> Result<GatewayStart, String> {
    let dir = cfg.dir.clone();
    let host = contain::host::GatewayHost::start(cfg)
        .map_err(|e| format!("{REFUSAL_LEAD} the job's gateway socket: {e}"))?;
    Ok((host, JobLink::Socket(dir), Vec::new(), false))
}

/// The gateway's app side on Windows, where podman runs its containers in
/// a VM: one TCP listener on the address the VM reaches the host on, with
/// a secret only the gateway container gets.
#[cfg(windows)]
fn start_gateway_host(cfg: contain::host::HostConfig) -> Result<GatewayStart, String> {
    use contain::machine::EngineState;
    let machine = match crate::contained::engine_state() {
        EngineState::Ready(m) => m,
        other => return Err(format!("{REFUSAL_LEAD} {}", other.say())),
    };
    let at = crate::contained::link_address(machine.as_ref())
        .map_err(|e| format!("{REFUSAL_LEAD} {e}"))?;
    let secret = crate::control_http::random_hex(32).map_err(|e| e.to_string())?;
    let host = contain::host::GatewayHost::start_tcp(
        cfg,
        contain::host::TcpLink {
            bind: at.bind,
            secret: secret.clone(),
            control: None,
            broker: None,
        },
    )
    .map_err(|e| {
        format!(
            "{REFUSAL_LEAD} the app could not listen on {} for the job's gateway ({e})",
            at.bind
        )
    })?;
    let port = host.addr().map(|a| a.port()).unwrap_or(0);
    Ok((
        host,
        JobLink::Tcp(format!("{}:{port}", at.dial)),
        vec![(contain::plan::GATEWAY_SECRET_ENV.to_owned(), secret)],
        true,
    ))
}

/// The broker caller a job's feed calls are made as: the job's requester,
/// so a gated call waits in the person's list as theirs.
pub fn feed_actor(job: &JobRecord) -> broker::engine::Actor {
    match &job.requester {
        Requester::Person => broker::engine::Actor {
            kind: "person",
            label: format!("you (stack job {})", job.id),
            process_id: None,
            project: Some(job.project_id),
        },
        Requester::Agent { process_id, label } => broker::engine::Actor {
            kind: "agent",
            label: match label {
                Some(n) => format!("agent {process_id} ({n}), stack job {}", job.id),
                None => format!("agent {process_id}, stack job {}", job.id),
            },
            process_id: Some(*process_id),
            project: Some(job.project_id),
        },
    }
}

/// The app's service behind a job's feed port: each connection one feed
/// request, decided by the broker as the job's requester.
pub fn feed_service(
    broker: Arc<broker::engine::Broker>,
    job: &JobRecord,
    feeds: &[String],
    poll: std::time::Duration,
) -> contain::host::Service {
    let actor = feed_actor(job);
    let names = feeds.to_vec();
    let reason = Some(format!(
        "stack job {} ({} / {}){}",
        job.id,
        job.component,
        job.job,
        job.reason
            .as_deref()
            .map(|r| format!(": {r}"))
            .unwrap_or_default()
    ));
    let public = format!(
        "http://{}:{}",
        contain::plan::GATEWAY_HOST,
        contain::feeds::FEED_PORT
    );
    Arc::new(move |conn: &mut dyn contain::host::Conn| {
        broker::feed::Feeds {
            broker: &broker,
            actor: actor.clone(),
            names: names.clone(),
            public: public.clone(),
            reason: reason.clone(),
            poll,
        }
        .serve(conn)
    })
}

/// Append what a network let through to the job's log.
fn write_network_log(log_path: &Path, phase: &str, l: &NetworkLog) {
    use std::io::Write as _;
    let Ok(mut f) = fs::OpenOptions::new().append(true).open(log_path) else {
        return;
    };
    for h in &l.reached {
        let _ = writeln!(f, "== {phase}network: reached {h}");
    }
    for h in &l.feeds {
        let _ = writeln!(f, "== {phase}feed: {h}");
    }
    for h in &l.refused {
        let _ = writeln!(f, "== {phase}network: refused {h}");
    }
}

fn steps_of(steps: Vec<jobrun::StepOutcome>) -> Vec<StepRecord> {
    steps
        .into_iter()
        .map(|s| StepRecord {
            argv: s.argv,
            exit: s.exit,
            timed_out: s.timed_out,
            cancelled: s.cancelled,
            millis: s.millis,
        })
        .collect()
}

fn files_of(files: Vec<jobrun::Copied>) -> Vec<FileRecord> {
    files
        .into_iter()
        .map(|c| FileRecord {
            path: c.path,
            bytes: c.bytes,
        })
        .collect()
}

fn position_in(st: &State, r: &JobRecord) -> Option<usize> {
    let key = format!("{}/{}", r.project_id, r.instance);
    if st.running.get(&key).is_some_and(|x| *x == r.id) {
        return Some(0);
    }
    st.queues
        .get(&key)
        .and_then(|q| q.iter().position(|x| *x == r.id))
        .map(|i| i + 1)
}

/// Why the stack's TLS root may not be read for `spec`'s job: it is held
/// to the rules of an extra mount (inside a folder on the person's list,
/// never the home, a project, the app's or a credential folder, never an
/// engine socket).
fn tls_root_allowed(spec: &JobSpec, root: &Path) -> Result<(), Refusal> {
    let mut probe = spec.clone();
    probe.mounts = vec![(root.to_path_buf(), format!("{TLS_AT}/check"))];
    contain::job::check_mounts(&probe)
        .map(|_| ())
        .map_err(|e| (409, format!("{e} (the stack's TLS root)")))
}

/// Whether `text` holds only certificates: never a private key.
pub fn tls_root_text_ok(text: &str) -> Result<(), String> {
    contain::plan::check_tls_root(text).map_err(|e| format!("{REFUSAL_LEAD} {e}"))
}

/// A job's TLS mounts (host, container path), variables, and a note.
type StackTls = (Vec<(PathBuf, String)>, Vec<(String, String)>, String);

/// The stack's TLS files for one job, in `dir` (an app folder): the root
/// certificate alone, and the image's own trusted roots with it. The
/// folder's mounts, the variables that point clients at them, and a note
/// for the record. The root is read here, by the app, after the same
/// checks as an extra mount, and must be a certificate, never a key; the
/// image's roots are read by running the image's own `cat` with no
/// network, no capabilities and no mount.
fn stack_tls(
    runner: &dyn Runner,
    spec: &JobSpec,
    root: &Path,
    dir: &Path,
) -> Result<StackTls, String> {
    tls_root_allowed(spec, root).map_err(|(_, e)| e)?;
    let meta =
        fs::metadata(root).map_err(|e| format!("the stack's TLS root {}: {e}", root.display()))?;
    if !meta.is_file() || meta.len() > MAX_TLS_READ {
        return Err(format!(
            "{REFUSAL_LEAD} the stack's TLS root {} is not a certificate file",
            root.display()
        ));
    }
    let text = fs::read_to_string(root)
        .map_err(|e| format!("the stack's TLS root {}: {e}", root.display()))?;
    tls_root_text_ok(&text)?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    fs::write(dir.join(TLS_ROOT_FILE), &text).map_err(|e| e.to_string())?;
    let root_at = format!("{TLS_AT}/{TLS_ROOT_FILE}");
    let mut env = vec![
        ("NODE_EXTRA_CA_CERTS".to_owned(), root_at.clone()),
        ("CHAPPA_STACK_ROOT_CA".to_owned(), root_at),
    ];
    let mut mounts = vec![(dir.to_path_buf(), TLS_AT.to_owned())];
    let mut system = None;
    for path in SYSTEM_BUNDLES {
        let args: Vec<String> = [
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--memory=64m",
            "--pids-limit=16",
            "--label",
        ]
        .iter()
        .map(|s| s.to_string())
        .chain([
            format!("{}={}", contain::job::LABEL, spec.id),
            "--name".into(),
            format!("chappa-job-{}-ca", spec.id),
            "--entrypoint".into(),
            "cat".into(),
            spec.image.clone(),
            (*path).to_owned(),
        ])
        .collect();
        if let Ok(found) = runner.run(&args) {
            if found.contains("BEGIN CERTIFICATE")
                && !found.contains("PRIVATE KEY")
                && found.len() as u64 <= MAX_TLS_READ
            {
                system = Some((*path, found));
                break;
            }
        }
    }
    let note = match system {
        Some((path, found)) => {
            let mut bundle = found;
            if !bundle.ends_with('\n') {
                bundle.push('\n');
            }
            bundle.push_str(&text);
            let file = dir.join(TLS_BUNDLE_FILE);
            fs::write(&file, bundle).map_err(|e| e.to_string())?;
            let bundle_at = format!("{TLS_AT}/{TLS_BUNDLE_FILE}");
            for k in ["SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE"] {
                env.push((k.to_owned(), bundle_at.clone()));
            }
            mounts.push((file, path.to_owned()));
            format!("the stack's TLS root is trusted (with the image's roots at {path})")
        }
        None => "the stack's TLS root is trusted by Node (NODE_EXTRA_CA_CERTS); the image's own trusted roots were not found, so the system store is unchanged".to_owned(),
    };
    Ok((mounts, env, note))
}

/// Take the snapshot of `worktree` into the tar at `out`.
fn take_snapshot(
    project_dir: &Path,
    stack: &StackDef,
    worktree: &Path,
    max_bytes: u64,
    out: &Path,
) -> Result<SnapshotFacts, String> {
    let mut clones: Vec<PathBuf> = stack
        .repos()
        .values()
        .map(|r| stack.repo_dir(project_dir, &r.path))
        .collect();
    // A worktree of the project's own repository is one of its clones'.
    clones.push(project_dir.to_path_buf());
    let known = stack_core::git::KnownRepos::new(project_dir, &clones);
    let file = fs::File::create(out).map_err(|e| e.to_string())?;
    let mut w = contain::tarball::Writer::new(std::io::BufWriter::new(file));
    let snap = stack_core::snapshot::take(worktree, &known, max_bytes, &mut |e, bytes| {
        match e {
            stack_core::snapshot::Entry::File {
                rel, executable, ..
            } => w.file(rel, *executable, bytes),
            stack_core::snapshot::Entry::Link { rel, target } => w.link(rel, target),
        }
        .map_err(|e| e.to_string())
    })?;
    w.finish().map_err(|e| e.to_string())?;
    Ok(SnapshotFacts {
        head: snap.head,
        patch_hash: snap.patch_hash,
        added: snap.added,
        changed: snap.changed,
        deleted: snap.deleted,
        files: snap.files,
        bytes: snap.bytes,
        notes: snap.notes,
    })
}

// ---- who may ask for what ----------------------------------------------------

/// The facts about the caller the route has gathered.
pub struct Ask<'a> {
    pub caller: &'a Caller,
    /// The project the call names, if it names one.
    pub project: Option<u32>,
    /// The slot the call names, if it names one.
    pub slot: Option<u32>,
    /// The folder the call names (the person only).
    pub path: Option<&'a Path>,
}

/// What an authorized ask resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorized {
    pub project_id: u32,
    /// The folder the snapshot comes from.
    pub worktree: PathBuf,
    /// Who the record names.
    pub requester: Requester,
}

/// Judge who may ask: an agent only in its own project and only from its
/// own worktree (a path it names is refused); the person in any project,
/// from a folder they name or the project's own. `agent_worktree` is the
/// agent's folder as the app knows it (a contained agent's mounted
/// worktree, else the folder its row started in).
pub fn authorize(
    ask: &Ask<'_>,
    project_root: &dyn Fn(u32) -> Option<PathBuf>,
    agent_worktree: Option<PathBuf>,
    row_label: Option<String>,
) -> Result<Authorized, Refusal> {
    match ask.caller {
        Caller::Person => {
            let project_id = ask
                .project
                .ok_or((400, "name the project (`project`)".to_owned()))?;
            let root = project_root(project_id).ok_or((404, format!("no project {project_id}")))?;
            Ok(Authorized {
                project_id,
                worktree: ask.path.map(Path::to_path_buf).unwrap_or(root),
                requester: Requester::Person,
            })
        }
        Caller::Agent(grant) => {
            let own = grant.project_id.ok_or((
                403,
                format!("{REFUSAL_LEAD} an agent with no project runs no stack job"),
            ))?;
            if ask.project.is_some_and(|p| p != own) {
                return refuse(403, "an agent runs only its own project's jobs");
            }
            if ask.path.is_some() {
                return refuse(
                    403,
                    "an agent does not name a folder: the snapshot is always taken from its own worktree",
                );
            }
            let worktree = agent_worktree.ok_or((
                403,
                format!("{REFUSAL_LEAD} the app does not know this agent's worktree"),
            ))?;
            project_root(own).ok_or((404, format!("no project {own}")))?;
            Ok(Authorized {
                project_id: own,
                worktree,
                requester: Requester::Agent {
                    process_id: grant.process_id,
                    label: row_label,
                },
            })
        }
    }
}

/// Whether `component`'s job `job` in `stack` reaches the running stack.
pub fn reaches_stack(stack: &StackDef, component: &str, job: &str) -> bool {
    stack
        .components
        .get(component)
        .and_then(|c| c.jobs.get(job))
        .is_some_and(|j| j.reaches_stack())
}

/// The slot an ask runs for: the person's choice (default 0); for an agent
/// the slot its worktree belongs to, and a different one it names is
/// refused (that is another instance's).
pub fn resolve_slot(caller: &Caller, named: Option<u32>, own: Option<u32>) -> Result<u32, Refusal> {
    if !caller.is_agent() {
        return Ok(named.unwrap_or(0));
    }
    let own = own.ok_or((
        403,
        format!(
            "{REFUSAL_LEAD} this agent's worktree is not bound to a slot of the stack; bind its work item first"
        ),
    ))?;
    if named.is_some_and(|n| n != own) {
        return refuse(
            403,
            format!("an agent runs only its own instance's jobs (slot {own})"),
        );
    }
    Ok(own)
}

/// The folders no extra mount of a job may overlap: the home (it may not
/// be mounted or held), every project including this one (the job gets
/// its source from the snapshot), the app's folders and the cloud and
/// engine CLIs' folders.
pub fn mount_keep(
    home: Option<&Path>,
    app_folders: &[PathBuf],
    all_projects: &[PathBuf],
    extra: &[PathBuf],
) -> Vec<Keep> {
    crate::contained::keep_list(HostOs::this(), home, app_folders, all_projects, &[], extra)
}

// ---- the control routes --------------------------------------------------------

use crate::control_http::{json, ControlState, Params, Resp};
use serde_json::{json, Value};

fn refusal(r: Refusal) -> Resp {
    json(r.0, json!({"error": r.1}))
}

fn record_json(r: &JobRecord, position: Option<usize>) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
    if let Some(p) = position {
        v["position"] = json!(p);
    }
    v
}

fn percent_decode_owned(v: &str) -> String {
    crate::control_http::percent_decode(v)
}

fn query(q: &str, key: &str) -> Option<String> {
    chappa_ai_mcp::identity::query_value(q, key).map(percent_decode_owned)
}

/// The projects' roots by id.
fn project_roots(state: &ControlState) -> Vec<(u32, PathBuf)> {
    state
        .projects
        .control_list()
        .map(|l| {
            l.into_iter()
                .map(|p| (p.id, PathBuf::from(p.path)))
                .collect()
        })
        .unwrap_or_default()
}

/// The folder an agent's snapshot is taken from: a contained agent's
/// mounted worktree, else the folder its row (or the agent row it
/// belongs to) started in.
fn agent_worktree(state: &ControlState, caller: &Caller) -> Option<PathBuf> {
    let grant = caller.grant()?;
    if let crate::boundary::Boundary::Contained { worktree, .. } = &grant.boundary {
        return Some(worktree.clone());
    }
    let cwds = state.registry.live_agent_cwds();
    let mut at = Some(grant.process_id);
    while let Some(id) = at {
        if let Some((_, _, cwd)) = cwds.iter().find(|(i, _, _)| *i == id) {
            return Some(cwd.clone());
        }
        at = state.registry.spawned_by(id);
    }
    None
}

/// What the request gathers before [`StackJobs::submit`].
#[derive(Debug, Deserialize, Default)]
struct RunBody {
    component: String,
    job: String,
    #[serde(default)]
    stack: Option<String>,
    #[serde(default)]
    project: Option<u32>,
    #[serde(default)]
    slot: Option<u32>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// Run one job for `caller`: every check, then the queue.
#[allow(clippy::too_many_arguments)]
pub fn request(
    state: &ControlState,
    caller: &Caller,
    project: Option<u32>,
    stack: Option<&str>,
    slot: Option<u32>,
    component: &str,
    job: &str,
    path: Option<&Path>,
    reason: Option<String>,
) -> Result<Queued, Refusal> {
    let roots = project_roots(state);
    let root_of = |id: u32| roots.iter().find(|(p, _)| *p == id).map(|(_, r)| r.clone());
    let label = caller
        .grant()
        .and_then(|g| state.registry.name_of(g.process_id));
    let auth = authorize(
        &Ask {
            caller,
            project,
            slot,
            path,
        },
        &root_of,
        agent_worktree(state, caller),
        label,
    )?;
    let served = state
        .projects
        .job_definitions(auth.project_id)
        .map_err(|e| (409, format!("{REFUSAL_LEAD} {e}")))?;
    // The definition folder that declares the stack asked for.
    let mut chosen: Option<(PathBuf, String, StacksDocument)> = None;
    for (dir, hash) in served {
        let Ok(doc) = load_trusted(&dir, &hash) else {
            continue;
        };
        let has = match stack {
            Some(s) => doc.stacks.contains_key(s),
            None => !doc.stacks.is_empty(),
        };
        if has {
            chosen = Some((dir, hash, doc));
            break;
        }
    }
    let Some((dir, hash, doc)) = chosen else {
        return refuse(
            409,
            "no trusted stack definition of this project declares that stack (trust the project again if it changed)",
        );
    };
    let (stack_name, stack_def) = pick_stack(&doc, stack)?;
    let live = reaches_stack(stack_def, component, job);
    let own_slot = match caller {
        Caller::Agent(_) => {
            let active = stack_core::gate_store::for_dir(&dir)
                .ok()
                .and_then(|g| stack_core::intent::ActiveRecord::load(&g).ok())
                .unwrap_or_default();
            if live {
                bound_slot(stack_def, &dir, &auth.worktree, &active)
            } else {
                agent_slot(stack_def, &dir, &auth.worktree, &active)
            }
        }
        Caller::Person => None,
    };
    let slot = resolve_slot(caller, slot, own_slot)?;
    let stack_ports: Option<StackPorts> = live.then(|| {
        let sources = state.sources.clone();
        let (project_id, instance) = (
            auth.project_id,
            stack_core::intent::instance_id(&stack_name, slot),
        );
        Arc::new(move || sources.instance_gateway_ports(project_id, &instance)) as StackPorts
    });
    let resolved = |p: &Path| crate::roots::resolve_best_effort(p);
    let all: Vec<PathBuf> = roots.iter().map(|(_, r)| resolved(r)).collect();
    let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(home_var).map(|h| resolved(Path::new(&h)));
    let app: Vec<PathBuf> = crate::run_as::app_folders(&state.registry)
        .iter()
        .map(|p| resolved(p))
        .collect();
    let extra = if cfg!(windows) {
        let var = |n: &str| std::env::var_os(n).map(|v| resolved(Path::new(&v)));
        crate::contained::windows_extra_keep(
            home.as_deref(),
            var("APPDATA").as_deref(),
            var("LOCALAPPDATA").as_deref(),
        )
    } else {
        Vec::new()
    };
    let queued = state.stack_jobs.submit(Submit {
        project_id: auth.project_id,
        definition_dir: &dir,
        definition_hash: &hash,
        stack: Some(&stack_name),
        slot,
        component,
        job,
        worktree: &auth.worktree,
        requester: auth.requester,
        reason,
        allowed_mounts: installed_mounts(),
        keep: mount_keep(home.as_deref(), &app, &all, &extra),
        machine: cfg!(windows),
        registries: installed_registries(),
        feeds_available: feed_services(state, auth.project_id),
        stack_ports,
        app_ports: state.sources.app_ports(),
    })?;
    log::info!(
        "[jobs] {} queued {component}/{job} in project {} ({})",
        caller.kind(),
        auth.project_id,
        queued.id
    );
    Ok(queued)
}

/// The names of the project's broker services a job may use as a feed: the
/// HTTP ones.
fn feed_services(state: &ControlState, project: u32) -> Vec<String> {
    crate::broker_app::installed()
        .or_else(|| state.broker.clone())
        .map(|b| b.services_for(Some(project)))
        .unwrap_or_default()
        .iter()
        .filter(|v| v["http"].is_string())
        .filter_map(|v| v["name"].as_str().map(str::to_owned))
        .collect()
}

/// `POST /stack/jobs`.
pub fn route_run(state: &ControlState, params: &Params, _: &str, body: &str) -> Resp {
    let b: RunBody = match serde_json::from_str(body) {
        Ok(b) => b,
        Err(e) => return json(400, json!({"error": format!("bad body: {e}")})),
    };
    match request(
        state,
        &params.caller,
        b.project,
        b.stack.as_deref(),
        b.slot,
        &b.component,
        &b.job,
        b.path.as_deref().map(Path::new),
        b.reason,
    ) {
        Ok(q) => json(
            202,
            json!({"id": q.id, "position": q.position, "status": "queued"}),
        ),
        Err(r) => refusal(r),
    }
}

/// `GET /stack/jobs`: the jobs the definition declares and the caller's
/// jobs.
pub fn route_list(state: &ControlState, params: &Params, q: &str, _: &str) -> Resp {
    let caller = &params.caller;
    let project = match (
        caller.grant(),
        query(q, "project").and_then(|p| p.parse::<u32>().ok()),
    ) {
        (Some(g), Some(p)) if g.project_id != Some(p) => {
            return json(
                403,
                json!({"error": format!("{REFUSAL_LEAD} an agent lists only its own project's jobs")}),
            )
        }
        (Some(g), _) => match g.project_id {
            Some(p) => p,
            None => {
                return json(
                    403,
                    json!({"error": format!("{REFUSAL_LEAD} an agent with no project has no jobs")}),
                )
            }
        },
        (None, Some(p)) => p,
        (None, None) => return json(400, json!({"error": "name the project (`project`)"})),
    };
    let defs: Vec<JobDefDto> = match state.projects.job_definitions(project) {
        Ok(served) => served
            .iter()
            .filter_map(|(dir, hash)| load_trusted(dir, hash).ok())
            .flat_map(|doc| definitions(&doc))
            .collect(),
        Err(_) => Vec::new(),
    };
    let registry = &state.registry;
    let in_subtree = |root: u32, id: u32| registry.in_subtree(root, id);
    let jobs: Vec<Value> = state
        .stack_jobs
        .list(project)
        .iter()
        .filter(|(r, _)| visible_to(caller, r, &in_subtree))
        .map(|(r, p)| record_json(r, *p))
        .collect();
    json(
        200,
        json!({"project": project, "definitions": defs, "jobs": jobs}),
    )
}

/// The record `params.name` names, when `caller` may see it.
fn visible(state: &ControlState, params: &Params) -> Result<(JobRecord, Option<usize>), Refusal> {
    let id = params.name.clone().unwrap_or_default();
    let (r, pos) = state.stack_jobs.get(&id)?;
    let registry = &state.registry;
    let in_subtree = |root: u32, id: u32| registry.in_subtree(root, id);
    if !visible_to(&params.caller, &r, &in_subtree) {
        // As if it did not exist: an agent learns nothing of others' jobs.
        return Err((404, format!("no job {id}")));
    }
    Ok((r, pos))
}

/// `GET /stack/jobs/{name}`.
pub fn route_get(state: &ControlState, params: &Params, _: &str, _: &str) -> Resp {
    match visible(state, params) {
        Ok((r, p)) => json(200, record_json(&r, p)),
        Err(r) => refusal(r),
    }
}

/// `GET /stack/jobs/{name}/log`.
pub fn route_log(state: &ControlState, params: &Params, q: &str, _: &str) -> Resp {
    if let Err(r) = visible(state, params) {
        return refusal(r);
    }
    let offset = query(q, "offset").and_then(|o| o.parse().ok()).unwrap_or(0);
    match state
        .stack_jobs
        .log(params.name.as_deref().unwrap_or(""), offset)
    {
        Ok((text, next, done)) => json(200, json!({"text": text, "offset": next, "done": done})),
        Err(r) => refusal(r),
    }
}

/// `GET /stack/jobs/{name}/file`.
pub fn route_file(state: &ControlState, params: &Params, q: &str, _: &str) -> Resp {
    if let Err(r) = visible(state, params) {
        return refusal(r);
    }
    let Some(path) = query(q, "path") else {
        return json(400, json!({"error": "name the file (`path`)"}));
    };
    match state
        .stack_jobs
        .file(params.name.as_deref().unwrap_or(""), &path)
    {
        Ok(bytes) => {
            let size = bytes.len();
            match String::from_utf8(bytes) {
                Ok(text) => json(200, json!({"path": path, "bytes": size, "text": text})),
                Err(e) => json(
                    200,
                    json!({"path": path, "bytes": size, "base64": base64_encode(e.as_bytes())}),
                ),
            }
        }
        Err(r) => refusal(r),
    }
}

/// `POST /stack/jobs/{name}/cancel`.
pub fn route_cancel(state: &ControlState, params: &Params, _: &str, _: &str) -> Resp {
    if let Err(r) = visible(state, params) {
        return refusal(r);
    }
    match state
        .stack_jobs
        .cancel(params.name.as_deref().unwrap_or(""))
    {
        Ok(r) => json(200, record_json(&r, None)),
        Err(r) => refusal(r),
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// ---- IPC -----------------------------------------------------------------

/// Settings: the list as stored and whether it counts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MountsDto {
    pub folders: Vec<String>,
    /// The stored list is covered by the person's grant.
    pub approved: bool,
}

fn app_store() -> Result<GateProject, String> {
    stack_core::gate_store::GateStore::installed()
        .map(|s| s.app())
        .map_err(|e| e.to_string())
}

/// The person's list as it counts now.
pub fn installed_mounts() -> Vec<PathBuf> {
    app_store()
        .map(|s| effective_mounts(&stored_mounts(&s), &crate::touch_gate::granted))
        .unwrap_or_default()
}

#[tauri::command]
pub fn job_mounts() -> Result<MountsDto, String> {
    let store = app_store()?;
    let folders = stored_mounts(&store);
    let approved =
        folders.is_empty() || !effective_mounts(&folders, &crate::touch_gate::granted).is_empty();
    Ok(MountsDto { folders, approved })
}

#[tauri::command]
pub fn set_job_mounts(window: tauri::Window, folders: Vec<String>) -> Result<MountsDto, String> {
    crate::sources::main_window_only(&window)?;
    let store = app_store()?;
    set_mounts(&store, &crate::touch_gate::require, folders)?;
    job_mounts()
}

/// The control surface's state, which the person's commands share.
fn serving() -> Result<ControlState, String> {
    crate::control_http::socket_state()
        .ok_or_else(|| "the app's control surface is not serving yet".to_owned())
}

fn text(r: Refusal) -> String {
    r.1
}

/// The stack view: the jobs `project` declares and every job of it.
#[tauri::command]
pub fn stack_jobs_list(window: tauri::Window, project: u32) -> Result<Value, String> {
    crate::sources::main_window_only(&window)?;
    let state = serving()?;
    let served = state.projects.job_definitions(project);
    let defs: Vec<JobDefDto> = served
        .as_ref()
        .map(|served| {
            served
                .iter()
                .filter_map(|(dir, hash)| load_trusted(dir, hash).ok())
                .flat_map(|doc| definitions(&doc))
                .collect()
        })
        .unwrap_or_default();
    let refusal = served.err();
    let jobs: Vec<Value> = state
        .stack_jobs
        .list(project)
        .iter()
        .map(|(r, p)| record_json(r, *p))
        .collect();
    Ok(json!({"project": project, "definitions": defs, "jobs": jobs, "refusal": refusal}))
}

/// The person runs a job from the stack view (from the project's folder
/// unless they name another).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn stack_job_run(
    window: tauri::Window,
    project: u32,
    stack: Option<String>,
    slot: Option<u32>,
    component: String,
    job: String,
    path: Option<String>,
) -> Result<Queued, String> {
    crate::sources::main_window_only(&window)?;
    let state = serving()?;
    request(
        &state,
        &Caller::Person,
        Some(project),
        stack.as_deref(),
        slot,
        &component,
        &job,
        path.as_deref().map(Path::new),
        None,
    )
    .map_err(text)
}

#[tauri::command]
pub fn stack_job_get(window: tauri::Window, id: String) -> Result<Value, String> {
    crate::sources::main_window_only(&window)?;
    let state = serving()?;
    let (r, p) = state.stack_jobs.get(&id).map_err(text)?;
    Ok(record_json(&r, p))
}

#[tauri::command]
pub fn stack_job_log(window: tauri::Window, id: String, offset: u64) -> Result<Value, String> {
    crate::sources::main_window_only(&window)?;
    let state = serving()?;
    let (t, next, done) = state.stack_jobs.log(&id, offset).map_err(text)?;
    Ok(json!({"text": t, "offset": next, "done": done}))
}

#[tauri::command]
pub fn stack_job_cancel(window: tauri::Window, id: String) -> Result<Value, String> {
    crate::sources::main_window_only(&window)?;
    let state = serving()?;
    let r = state.stack_jobs.cancel(&id).map_err(text)?;
    Ok(record_json(&r, None))
}

/// The person's registry list as it counts now.
pub fn installed_registries() -> Vec<String> {
    app_store()
        .map(|s| effective_registries(&stored_registries(&s), &crate::touch_gate::granted))
        .unwrap_or_else(|_| DEFAULT_REGISTRIES.iter().map(|h| (*h).to_owned()).collect())
}

/// Settings: the registry list as stored, whether it counts, and the
/// defaults it replaces.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistriesDto {
    pub hosts: Vec<String>,
    /// The stored list is covered by the person's grant (an empty one
    /// means the defaults).
    pub approved: bool,
    pub defaults: Vec<String>,
}

#[tauri::command]
pub fn job_registries() -> Result<RegistriesDto, String> {
    let store = app_store()?;
    let hosts = stored_registries(&store);
    let approved = hosts.is_empty()
        || crate::touch_gate::granted(
            ActionKind::JobRegistries,
            REGISTRIES_TARGET,
            &registries_hash(&hosts),
        );
    Ok(RegistriesDto {
        hosts,
        approved,
        defaults: DEFAULT_REGISTRIES.iter().map(|h| (*h).to_owned()).collect(),
    })
}

#[tauri::command]
pub fn set_job_registries(
    window: tauri::Window,
    hosts: Vec<String>,
) -> Result<RegistriesDto, String> {
    crate::sources::main_window_only(&window)?;
    let store = app_store()?;
    set_registries(&store, &crate::touch_gate::require, hosts)?;
    job_registries()
}

/// Open the folder a job's reports and artifacts were brought back to in
/// the file manager.
#[tauri::command]
pub fn stack_job_open_folder(window: tauri::Window, id: String) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    let state = serving()?;
    state.stack_jobs.get(&id).map_err(text)?;
    let dir = state.stack_jobs.job_dir(&id).map_err(text)?.join("out");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    crate::open_path::open_folder(&dir)
}

/// The folder a job's reports and artifacts were brought back to, for the
/// person to open.
#[tauri::command]
pub fn stack_job_folder(window: tauri::Window, id: String) -> Result<String, String> {
    crate::sources::main_window_only(&window)?;
    let state = serving()?;
    state.stack_jobs.get(&id).map_err(text)?;
    let dir = state.stack_jobs.job_dir(&id).map_err(text)?.join("out");
    Ok(dir.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caller::AgentGrant;

    fn agent(pid: u32, project: Option<u32>) -> Caller {
        Caller::Agent(AgentGrant {
            process_id: pid,
            project_id: project,
            parent_process_id: None,
            tool: Some(1),
            created_ms: 0,
            boundary: Default::default(),
        })
    }

    fn record(project: u32, requester: Requester) -> JobRecord {
        JobRecord {
            id: "j1".into(),
            project_id: project,
            stack: "app".into(),
            slot: 0,
            instance: "app-0".into(),
            component: "api".into(),
            job: "build".into(),
            requester,
            reason: None,
            status: "done".into(),
            queued_utc: "t".into(),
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
                memory_mb: 1,
                cpus: 1.0,
                pids_limit: 1,
                step_timeouts_secs: vec![],
                snapshot_max_bytes: 1,
                reports_max_bytes: 1,
                artifacts_max_bytes: 1,
            },
            steps: vec![],
            reports: vec![],
            artifacts: vec![],
            notes: vec![],
            error: None,
        }
    }

    /// An agent sees only the jobs it (or an agent it started) asked for in
    /// its own project; not the person's, not another agent's, not another
    /// project's.
    #[test]
    fn an_agent_sees_only_the_jobs_it_asked_for() {
        let none = |_: u32, _: u32| false;
        let mine = record(
            1,
            Requester::Agent {
                process_id: 7,
                label: None,
            },
        );
        let other = record(
            1,
            Requester::Agent {
                process_id: 8,
                label: None,
            },
        );
        let persons = record(1, Requester::Person);
        let elsewhere = record(
            2,
            Requester::Agent {
                process_id: 7,
                label: None,
            },
        );
        assert!(visible_to(&agent(7, Some(1)), &mine, &none));
        assert!(!visible_to(&agent(7, Some(1)), &other, &none));
        assert!(!visible_to(&agent(7, Some(1)), &persons, &none));
        assert!(!visible_to(&agent(7, Some(1)), &elsewhere, &none));
        // One its own sub-agent asked for counts as its own.
        let child = |root: u32, id: u32| root == 7 && id == 8;
        assert!(visible_to(&agent(7, Some(1)), &other, &child));
        // The person sees everything.
        assert!(visible_to(&Caller::Person, &other, &none));
    }

    /// An agent runs jobs only for its own project and from its own
    /// worktree; it cannot name another folder or another instance.
    #[test]
    fn an_agent_runs_only_its_own_instances_jobs_from_its_own_worktree() {
        let roots = |p: u32| (p <= 2).then(|| PathBuf::from(format!("/p{p}")));
        let ask = |caller: &Caller, project: Option<u32>, path: Option<&Path>| {
            authorize(
                &Ask {
                    caller,
                    project,
                    slot: None,
                    path,
                },
                &roots,
                Some(PathBuf::from("/p1/.work/item")),
                None,
            )
        };
        let a = agent(7, Some(1));
        let ok = ask(&a, None, None).unwrap();
        assert_eq!(ok.project_id, 1);
        assert_eq!(ok.worktree, PathBuf::from("/p1/.work/item"));
        assert_eq!(ask(&a, Some(2), None).unwrap_err().0, 403);
        assert_eq!(ask(&a, None, Some(Path::new("/p2"))).unwrap_err().0, 403);
        assert_eq!(ask(&agent(7, None), None, None).unwrap_err().0, 403);
        // Its own slot only.
        assert_eq!(resolve_slot(&a, None, Some(2)).unwrap(), 2);
        assert_eq!(resolve_slot(&a, Some(2), Some(2)).unwrap(), 2);
        assert_eq!(resolve_slot(&a, Some(1), Some(2)).unwrap_err().0, 403);
        assert_eq!(resolve_slot(&a, None, None).unwrap_err().0, 403);
        // The person names any project, folder and slot.
        let p = ask(&Caller::Person, Some(2), Some(Path::new("/elsewhere"))).unwrap();
        assert_eq!(p.worktree, PathBuf::from("/elsewhere"));
        assert_eq!(resolve_slot(&Caller::Person, Some(3), None).unwrap(), 3);
    }

    #[test]
    fn a_stored_mount_list_counts_only_with_the_persons_grant() {
        let list = vec!["/opt/sdk".to_owned()];
        let none = |_: ActionKind, _: &str, _: &str| false;
        assert!(effective_mounts(&list, &none).is_empty());
        let other = |k: ActionKind, t: &str, h: &str| {
            k == ActionKind::JobMounts
                && t == MOUNTS_TARGET
                && h == mounts_hash(&["/opt".to_owned()])
        };
        assert!(effective_mounts(&list, &other).is_empty());
        let right = |k: ActionKind, t: &str, h: &str| {
            k == ActionKind::JobMounts
                && t == MOUNTS_TARGET
                && h == mounts_hash(&["/opt/sdk".to_owned()])
        };
        assert_eq!(
            effective_mounts(&list, &right),
            vec![PathBuf::from("/opt/sdk")]
        );
    }

    /// An agent's instance is the slot its worktree's work item is bound
    /// to; with no binding only a one-slot stack has one.
    #[test]
    fn an_agents_instance_is_the_slot_its_worktree_is_bound_to() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();
        let item = project.join(".work").join("ITEM-1");
        std::fs::create_dir_all(item.join("api")).unwrap();
        let mut stack = StackDef::default();
        stack.slots.count = 3;
        let mut active = stack_core::intent::ActiveRecord::default();
        active.set(2, "ITEM-1", "app-2", "t");
        assert_eq!(
            agent_slot(&stack, project, &item.join("api"), &active),
            Some(2)
        );
        // A worktree outside every bound item has no instance of a
        // three-slot stack…
        let elsewhere = project.join("other");
        std::fs::create_dir_all(&elsewhere).unwrap();
        assert_eq!(agent_slot(&stack, project, &elsewhere, &active), None);
        // …and slot 0 of a one-slot stack.
        stack.slots.count = 1;
        assert_eq!(agent_slot(&stack, project, &elsewhere, &active), Some(0));
    }

    /// A job that reaches the running stack runs only for an agent bound
    /// to that instance: no one-slot fallback, and the ports it gets are
    /// only those the instance's own runner names (another instance's
    /// answer, or one naming none, gives nothing).
    #[test]
    fn a_live_stack_job_runs_only_for_an_agent_bound_to_that_instance() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path();
        let mut stack = StackDef::default();
        stack.slots.count = 1;
        let elsewhere = project.join("other");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let mut active = stack_core::intent::ActiveRecord::default();
        assert_eq!(agent_slot(&stack, project, &elsewhere, &active), Some(0));
        assert_eq!(bound_slot(&stack, project, &elsewhere, &active), None);
        let item = project.join(".work").join("ITEM-1");
        std::fs::create_dir_all(item.join("api")).unwrap();
        active.set(0, "ITEM-1", "app-0", "t");
        assert_eq!(
            bound_slot(&stack, project, &item.join("api"), &active),
            Some(0)
        );
        assert!(resolve_slot(&agent(7, Some(1)), None, None).is_err());

        let answer = serde_json::json!({"instance": "app-0", "ports": [15000, 15001]});
        assert_eq!(
            crate::sources::instance_ports(&answer, "app-0"),
            [15000, 15001]
        );
        assert!(crate::sources::instance_ports(&answer, "app-1").is_empty());
        let unnamed = serde_json::json!({"ports": [15000]});
        assert!(crate::sources::instance_ports(&unnamed, "app-0").is_empty());
    }

    /// The registry list a job reaches is the person's only with their
    /// grant over exactly that list; otherwise (a hand-written list, or
    /// none) it is the public registries, and never a container registry.
    #[test]
    fn a_stored_registry_list_counts_only_with_the_persons_grant() {
        let list = vec!["nuget.corp.example".to_owned()];
        let defaults: Vec<String> = DEFAULT_REGISTRIES.iter().map(|h| (*h).to_owned()).collect();
        let none = |_: ActionKind, _: &str, _: &str| false;
        assert_eq!(effective_registries(&list, &none), defaults);
        let other = |k: ActionKind, t: &str, h: &str| {
            k == ActionKind::JobRegistries
                && t == REGISTRIES_TARGET
                && h == registries_hash(&["*.example".to_owned()])
        };
        assert_eq!(effective_registries(&list, &other), defaults);
        let right = |k: ActionKind, t: &str, h: &str| {
            k == ActionKind::JobRegistries
                && t == REGISTRIES_TARGET
                && h == registries_hash(&["nuget.corp.example".to_owned()])
        };
        assert_eq!(effective_registries(&list, &right), list);
        // The defaults reach package registries, not image registries.
        for h in &defaults {
            assert!(!h.contains("docker") && !h.contains("ghcr") && !h.contains("quay"));
        }
        // Names only: no addresses, ports or bare words.
        for bad in [
            "10.0.0.5",
            "localhost",
            "a.b:443",
            "http://a.b",
            "*.",
            "a b.c",
            "1.2.3.4",
        ] {
            assert!(registry_host_refusal(bad).is_some(), "{bad}");
        }
        for good in ["registry.npmjs.org", "*.pkg.example.com"] {
            assert!(registry_host_refusal(good).is_none(), "{good}");
        }
    }

    /// A feed call from a job is made as the job's requester (an agent's
    /// own process, or the person), so a gated one waits in the person's
    /// list under that name, in the job's project.
    #[test]
    fn a_feed_call_is_made_as_the_jobs_requester() {
        let mut r = record(
            3,
            Requester::Agent {
                process_id: 7,
                label: Some("builder".into()),
            },
        );
        let a = feed_actor(&r);
        assert_eq!(a.kind, "agent");
        assert_eq!(a.process_id, Some(7));
        assert_eq!(a.project, Some(3));
        assert!(a.label.contains("agent 7 (builder)") && a.label.contains("stack job j1"));
        r.requester = Requester::Person;
        let p = feed_actor(&r);
        assert_eq!((p.kind, p.process_id, p.project), ("person", None, Some(3)));
    }

    #[test]
    fn cache_keys_are_plain_and_distinct() {
        let a = cache_key(1, "App", 0, "api.web");
        assert!(
            a.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{a}"
        );
        assert!(a.len() <= 48, "{a}");
        assert_ne!(a, cache_key(1, "App", 1, "api.web"));
        assert_ne!(a, cache_key(2, "App", 0, "api.web"));
    }
}
