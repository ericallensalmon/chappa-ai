//! `chappa-stack serve | relay | run-job <id> | bind | follow <file> | follow-command`; see the library
//! docs for what each does.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use chappa_stack::hidden_output::LineHider;
use chappa_stack::identity::{Token, ADDR_ENV, TOKEN_ENV};
use chappa_stack::person::{read_launch_pipe, GateReader, PersonCheck, RunnerApprovals};
use chappa_stack::project::ProjectConfig;
use chappa_stack::server::{self, DefinitionPin, Source};
use chappa_stack::world::{
    World, GITLEAKS_CONFIG_ARG, PROJECT_GITLEAKS_CONFIG_ARG, PROJECT_GITLEAKS_CONFIG_HASH_ARG,
    STATE_DIR_ARG,
};
use stack_core::safety::secrets::config::ProjectScanConfig;

const USAGE: &str = "usage:
  chappa-stack serve [--project <dir>] [--stack <name>] [--slot <n>] [--channel <name>]
                     [--trusted-definition <hash>|none] [--gitleaks-config <file>]
                     [--project-gitleaks-config <file> --project-gitleaks-config-hash <hash>|none]
                     [--addr <loopback:port> --token-file <file>] [--state-dir <dir>]
  chappa-stack relay --engine <docker|podman>[@<context>]… --ports <ports>…
                     [--addr <loopback:port> --token-file <file>]
  chappa-stack run-job <job id> [--project <dir>] [--gitleaks-config <file>]
                     [--project-gitleaks-config <file> --project-gitleaks-config-hash <hash>|none]
                     [--state-dir <dir>]
  chappa-stack bind --slot <n> --item <key> [--project <dir>] [--stack <name>]
  chappa-stack follow <file> [--hide-generated <work dir>]
  chappa-stack follow-command --hide-generated <work dir> -- <command…>

serve: launched by the app as a `source:` command, it reads its address from
CHAPPA_SOURCE_ADDR, and its token and the key the app's proofs are signed
with from the inherited pipe CHAPPA_LAUNCH_PIPE names (never from the
environment). With --addr it runs on its own (attached mode): the token is
read from --token-file, which is created with a fresh token when it does not
exist. The project is the working folder unless --project names one.

Acknowledgements, removing data volumes, restoring over data and the workflow
moves only a person may make need the person's approval of exactly that call:
a touch of the security key the app's gate checks, verified here against the
gate's own state. A runner started by hand accepts them only while that gate
is on.

--trusted-definition is the stack definition hash the person trusted in the
app (`none` when nothing was): scripts, hooks, scans and jobs run only while
the definition still has it. Launched by the app without it, nothing runs;
attached without it, the definition as read at startup is the trusted one.

Every secret scan (worktrees, commits, build contexts, env files) uses the
built-in rules, the same the app uses: gitleaks' defaults and rules for
credentials written inline. The configs below are added to them, never in
place of them (their rules added, their allowlists applied on top).

--gitleaks-config is the gitleaks config the app's Settings name: every
scan adds it, and every job is started with it. A config file inside a
scanned folder is never read, except the one chappa.yml names:

--project-gitleaks-config is the config the chappa.yml that starts this
runner names (`secretScan.config`: the project's, or the workspace file's for
the workspace's stack), with the content hash the person trusted in the app
(`none` while it is not trusted). Before every scan the file is read and
hashed again; it is added on top, after the Settings config, only while the
hash matches and it keeps gitleaks' defaults. Otherwise the scans run
without it, and the Environment view asks to review it.

--state-dir is the folder of the app's private records: acknowledged
findings, data-safety and secret-scan verdicts, job plans, workflow state and
the active item per slot. Nothing in a project's work folder counts for any
of those. Without it, the folder under the app's config folder (or under
CHAPPA_PROFILE_DIR's profile) that the app itself uses.

relay: the relay alone, as a source (launched or attached like serve), for a
stack that no project defines. It listens on each engine's gateway address
on every port of --ports (single ports and ranges, comma separated, e.g.
14000,14010-14020; both flags repeat) and forwards to the same port on
loopback. Its Environment view is the Relay section, with the Windows
Firewall check and its actions.

bind: record that a slot of a project's stack works on a work item (one with
a workspace, started from the Work view), without bringing anything up:
builds, scripts and the safety checks use the item's worktrees from then on,
and the Environment shows the binding as made without Up, and by whom, until
an up or an activation runs. Nothing is stopped, started or rebuilt. It asks
the running app, which forwards it to the project's stack runner: with an
agent's own token (CHAPPA_AI_CONTROL_TOKEN and CHAPPA_AI_CONTROL_URL, set for
every agent the app starts) for the agent's own project only, else with the
person's token. The project is --project, else the agent's project
(CHAPPA_AI_PROJECT_ID), else the project holding the working folder. Refused:
an item without a workspace, an item with no worktree for the stack's repos,
and while a change of the instance is running.

follow and follow-command show a component's output for its `logs` terminal,
with every value generated for an instance (`{secret:<name>}`) as ••••.";

/// What the app put in this process's environment, taken out of it before
/// anything else runs, so no child of this process can inherit the token.
struct LaunchEnv {
    addr: Option<String>,
    token: Option<String>,
    pipe: Option<String>,
}

struct Args {
    rest: Vec<String>,
}

impl Args {
    fn take(&mut self, flag: &str) -> Result<Option<String>, String> {
        match self.rest.iter().position(|a| a == flag) {
            None => Ok(None),
            Some(i) if i + 1 < self.rest.len() => {
                let v = self.rest.remove(i + 1);
                self.rest.remove(i);
                Ok(Some(v))
            }
            Some(_) => Err(format!("{flag} needs a value")),
        }
    }

    fn done(&self) -> Result<(), String> {
        match self.rest.first() {
            None => Ok(()),
            Some(a) => Err(format!("unexpected argument `{a}`")),
        }
    }
}

fn main() -> ExitCode {
    // First, while this is the only thread: read the source variables and
    // remove them (and gitleaks' config overrides) from the environment
    // every child inherits.
    let launch = LaunchEnv {
        addr: stack_core::child_env::take_from_process_env(ADDR_ENV),
        token: stack_core::child_env::take_from_process_env(TOKEN_ENV),
        pipe: stack_core::child_env::take_from_process_env(stack_core::child_env::LAUNCH_PIPE_ENV),
    };
    stack_core::child_env::scrub_process_env();
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() || argv[0] == "--help" || argv[0] == "-h" {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let verb = argv.remove(0);
    let mut args = Args { rest: argv };
    let result = match verb.as_str() {
        "serve" => serve(&mut args, launch),
        "relay" => relay(&mut args, launch),
        "run-job" => run_job(&mut args),
        "bind" => bind(&mut args),
        "follow" => follow(&mut args),
        "follow-command" => follow_command(&mut args),
        chappa_stack::world::CONSOLE_BREAK_VERB => console_break(&mut args),
        other => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("chappa-stack: {e}");
            ExitCode::from(2)
        }
    }
}

/// `console-break <pid>`: not for people. A stop of a process component
/// runs it to deliver the component's graceful stop on Windows (see
/// [`chappa_stack::world::console_break`]).
fn console_break(args: &mut Args) -> Result<u8, String> {
    let pid = match args.rest.as_slice() {
        [pid] => pid
            .parse::<u32>()
            .map_err(|_| format!("`{pid}` is not a process id"))?,
        _ => return Err("console-break takes one process id".into()),
    };
    Ok(chappa_stack::world::console_break(pid))
}

fn project_dir(args: &mut Args) -> Result<PathBuf, String> {
    match args.take("--project")? {
        Some(d) => Ok(PathBuf::from(d)),
        None => std::env::current_dir().map_err(|e| format!("no working folder: {e}")),
    }
}

/// `--gitleaks-config <file>`: an empty value is no config.
fn gitleaks_config(args: &mut Args) -> Result<Option<PathBuf>, String> {
    Ok(args
        .take(GITLEAKS_CONFIG_ARG)?
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .map(PathBuf::from))
}

/// `--project-gitleaks-config <file> --project-gitleaks-config-hash
/// <hash|none>`: the project's own config and the hash it was trusted at.
fn project_scan_config(args: &mut Args) -> Result<ProjectScanConfig, String> {
    let path = args
        .take(PROJECT_GITLEAKS_CONFIG_ARG)?
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .map(PathBuf::from);
    let hash = args.take(PROJECT_GITLEAKS_CONFIG_HASH_ARG)?;
    ProjectScanConfig::from_args(path, hash.as_deref())
}

/// Set this process's gate storage: `--state-dir`, else the app's own. The
/// records that open gates are judged from then on by the gate in it.
fn install_state_dir(args: &mut Args) -> Result<std::sync::Arc<GateReader>, String> {
    let root = match args.take(STATE_DIR_ARG)? {
        Some(d) if !d.trim().is_empty() => PathBuf::from(d),
        _ => stack_core::gate_store::root_in(&chappa_ai_mcp::profile::config_dir()),
    };
    stack_core::gate_store::install(root)?;
    let gate = std::sync::Arc::new(GateReader::installed());
    stack_core::approvals::install(std::sync::Arc::new(RunnerApprovals::new(gate.clone())))?;
    Ok(gate)
}

fn serve(args: &mut Args, launch: LaunchEnv) -> Result<u8, String> {
    let gate = install_state_dir(args)?;
    let mut config = ProjectConfig::new(project_dir(args)?);
    config.stack = args.take("--stack")?;
    if let Some(s) = args.take("--slot")? {
        config.slot = s
            .parse()
            .map_err(|_| format!("--slot `{s}` is not a number"))?;
    }
    if let Some(c) = args.take("--channel")? {
        config.channel = c;
    }
    let addr_flag = args.take("--addr")?;
    let token_file = args.take("--token-file")?;
    let pin_flag = args
        .take("--trusted-definition")?
        .map(|t| DefinitionPin::parse(&t))
        .transpose()?;
    let gitleaks_config = gitleaks_config(args)?;
    let project_scan = project_scan_config(args)?;
    args.done()?;
    let Listen {
        addr,
        token,
        attached,
        launch_key,
    } = address_and_token(addr_flag, token_file, launch)?;
    let pin = match pin_flag {
        Some(p) => p,
        // Launched by the app, which always says what was trusted: without
        // it nothing was.
        None if !attached => DefinitionPin::Nothing,
        // Started by hand: what the person started it on.
        None => match stack_core::trust::definition_trust(&config.dir) {
            Ok(Some(t)) => DefinitionPin::Trusted(t.hash),
            _ => DefinitionPin::Nothing,
        },
    };
    sweep_scratch(&config.dir);
    let (http, bound) = server::bind(&addr)?;
    // Launched: the proof covers the address string the app chose. Attached:
    // the address actually bound (a `:0` request becomes a real port).
    let proof_addr = if attached { bound.to_string() } else { addr };
    let world = World::real()
        .with_gitleaks_config(gitleaks_config)
        .with_project_scan_config(project_scan);
    let source = Source::new(world.clone(), config, token, proof_addr.clone());
    source.set_person_check(PersonCheck::new(gate, launch_key));
    if pin == DefinitionPin::Nothing {
        eprintln!("chappa-stack: no trusted stack definition; read-only until it is trusted");
    }
    source.set_definition_pin(pin);
    let settled = source.settle_jobs();
    if !settled.is_empty() {
        eprintln!(
            "chappa-stack: {} job(s) whose runner ended before them marked interrupted",
            settled.len()
        );
    }
    let pruned = source.prune_jobs();
    if !pruned.is_empty() {
        eprintln!("chappa-stack: pruned {} old job record(s)", pruned.len());
    }
    let refresher = source.background.start(world);
    eprintln!("chappa-stack: listening on {proof_addr}");
    server::serve(http, source.clone());
    source.shutdown();
    let _ = refresher.join();
    Ok(0)
}

/// Where a source listens and how it proves itself.
struct Listen {
    addr: String,
    token: Token,
    /// Started by hand (`--addr`), not launched by the app.
    attached: bool,
    /// The key the app's person proofs are MACed with; only when launched.
    launch_key: Option<[u8; 32]>,
}

/// Where to listen, the token, whether attached, and the launch key: from
/// `--addr` and `--token-file` (attached, no launch key), else the address
/// from the environment and the token and launch key from the inherited
/// launch pipe (launched). A token in the environment is never used: any
/// process that can read this one's environment could take it from there.
fn address_and_token(
    addr_flag: Option<String>,
    token_file: Option<String>,
    launch: LaunchEnv,
) -> Result<Listen, String> {
    match addr_flag {
        Some(addr) => {
            let file = token_file.ok_or("--addr needs --token-file")?;
            Ok(Listen {
                addr,
                token: token_from_file(&PathBuf::from(file))?,
                attached: true,
                launch_key: None,
            })
        }
        None => {
            let addr = launch
                .addr
                .ok_or_else(|| format!("{ADDR_ENV} is not set (or pass --addr)"))?;
            let Some(pipe) = launch.pipe else {
                return Err(match launch.token {
                    Some(_) => format!(
                        "{TOKEN_ENV} is not accepted: the token comes over the launch pipe ({}); update the app",
                        stack_core::child_env::LAUNCH_PIPE_ENV
                    ),
                    None => format!(
                        "{} is not set (or pass --addr and --token-file)",
                        stack_core::child_env::LAUNCH_PIPE_ENV
                    ),
                });
            };
            let secrets = read_launch_pipe(&pipe)?;
            let token = Token::parse(&secrets.token)?;
            Ok(Listen {
                addr,
                token,
                attached: false,
                launch_key: secrets.proof_key_bytes(),
            })
        }
    }
}

/// `relay`: the relay alone, as a source.
fn relay(args: &mut Args, launch: LaunchEnv) -> Result<u8, String> {
    use chappa_stack::relay_source::{parse_engine, parse_ports, RelayConfig, RelaySource};
    let mut engines = Vec::new();
    while let Some(e) = args.take("--engine")? {
        engines.push(parse_engine(&e)?);
    }
    let mut specs = Vec::new();
    while let Some(p) = args.take("--ports")? {
        specs.push(p);
    }
    let addr_flag = args.take("--addr")?;
    let token_file = args.take("--token-file")?;
    args.done()?;
    if engines.is_empty() {
        return Err("relay needs --engine (docker or podman)".into());
    }
    if specs.is_empty() {
        return Err("relay needs --ports".into());
    }
    let ports = parse_ports(&specs.join(","))?;
    let Listen {
        addr,
        token,
        attached,
        ..
    } = address_and_token(addr_flag, token_file, launch)?;
    let (http, bound) = server::bind(&addr)?;
    let proof_addr = if attached { bound.to_string() } else { addr };
    let cli: std::sync::Arc<dyn stack_core::cli::EngineCli + Send + Sync> =
        std::sync::Arc::new(stack_core::cli::CliRunner);
    let source = RelaySource::new(
        RelayConfig::new(engines, ports),
        token,
        proof_addr.clone(),
        std::sync::Arc::new(chappa_stack::world::CachedGateways::new(
            chappa_stack::world::CliGateways(cli.clone()),
        )),
        chappa_stack::relay_firewall::FirewallCheck::real(),
        chappa_stack::relay_probe::ContainerTest::new(cli),
    );
    let refresher = source.start();
    eprintln!("chappa-stack: relay source listening on {proof_addr}");
    server::serve(http, source.clone());
    source.shutdown();
    let _ = refresher.join();
    Ok(0)
}

/// Remove secret-scan scratch a crashed scan left behind (hard links to
/// scanned files, a scratch env file): in the scratch folder, and in the
/// work folder where older versions kept it.
fn sweep_scratch(project: &std::path::Path) {
    let work = std::path::absolute(project)
        .unwrap_or_else(|_| project.to_path_buf())
        .join(stack_core::definition::DEFAULT_WORK_DIR);
    let mut removed =
        stack_core::workdir::sweep_stale_scratch(&work, stack_core::workdir::STALE_AFTER);
    if let Ok(scratch) =
        stack_core::gate_store::GateStore::installed().and_then(|s| s.scratch_dir())
    {
        removed.extend(stack_core::workdir::sweep_stale_scratch(
            &scratch,
            stack_core::workdir::STALE_AFTER,
        ));
    }
    if !removed.is_empty() {
        eprintln!(
            "chappa-stack: removed {} stale secret-scan scratch entr{}",
            removed.len(),
            if removed.len() == 1 { "y" } else { "ies" }
        );
    }
}

fn token_from_file(path: &PathBuf) -> Result<Token, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Token::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let token = Token::random()?;
            write_owner_only(path, token.hex())?;
            eprintln!("chappa-stack: wrote a new token to {}", path.display());
            Ok(token)
        }
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The attached-mode token file: the owner-only writer (owner-only on
/// Windows too, created empty and restricted before the token is written).
fn write_owner_only(path: &std::path::Path, text: &str) -> Result<(), String> {
    stack_core::owner_only::write_new(path, text.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn run_job(args: &mut Args) -> Result<u8, String> {
    if args.rest.is_empty() {
        return Err("run-job needs a job id".into());
    }
    let id = args.rest.remove(0);
    install_state_dir(args)?;
    let dir = project_dir(args)?;
    let gitleaks_config = gitleaks_config(args)?;
    let project_scan = project_scan_config(args)?;
    args.done()?;
    let world = World::real()
        .with_gitleaks_config(gitleaks_config)
        .with_project_scan_config(project_scan);
    // Ctrl+C in the job's terminal cancels the job instead of ending this
    // process.
    let interrupts = chappa_stack::interrupt::install();
    let mut stdout = std::io::stdout();
    let code = chappa_stack::runjob::run_job_with(&world, &dir, &id, &mut stdout, interrupts);
    Ok(code.clamp(0, 255) as u8)
}

/// The app's control route `bind` calls.
const BIND_ROUTE: &str = "/stack/bind";

/// `bind --slot <n> --item <key> [--project <dir>] [--stack <name>]`: ask
/// the app to bind the slot to the item. 0 bound, 1 refused, 2 unusable
/// arguments or no app to ask.
fn bind(args: &mut Args) -> Result<u8, String> {
    let slot: u32 = args
        .take("--slot")?
        .ok_or("bind needs --slot <n>")?
        .parse()
        .map_err(|_| "--slot is not a number".to_string())?;
    let item = args.take("--item")?.ok_or("bind needs --item <key>")?;
    let project = args.take("--project")?;
    let stack = args.take("--stack")?;
    args.done()?;
    let mut body = serde_json::json!({ "slot": slot, "item": item });
    if let Some(s) = stack {
        body["stack"] = s.into();
    }
    let agent_project = std::env::var("CHAPPA_AI_PROJECT_ID")
        .ok()
        .and_then(|p| p.trim().parse::<u64>().ok());
    match (project, agent_project) {
        (Some(dir), _) => body["path"] = absolute_text(&PathBuf::from(dir))?.into(),
        (None, Some(id)) => body["project"] = id.into(),
        (None, None) => {
            let cwd = std::env::current_dir().map_err(|e| format!("no working folder: {e}"))?;
            body["path"] = absolute_text(&cwd)?.into();
        }
    }
    let client = chappa_ai_mcp::Client::from_env();
    match client.request("POST", BIND_ROUTE, Some(&body)) {
        Ok(reply) => {
            println!("{}", reply["message"].as_str().unwrap_or("bound").trim());
            Ok(0)
        }
        Err(chappa_ai_mcp::ToolError::Http { status, message }) => {
            eprintln!("chappa-stack: not bound ({status}): {message}");
            Ok(1)
        }
        Err(e) => Err(e.to_string()),
    }
}

fn absolute_text(path: &std::path::Path) -> Result<String, String> {
    std::path::absolute(path)
        .map(|p| p.display().to_string())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Print a file and keep printing what is appended, like `tail -f`, for a
/// process component's `logs` action. Starts over when the file shrinks.
/// With `--hide-generated <work dir>`, the values generated for that work
/// folder's instances are shown as `••••`.
fn follow(args: &mut Args) -> Result<u8, String> {
    if args.rest.is_empty() {
        return Err("follow needs a file".into());
    }
    let path = PathBuf::from(args.rest.remove(0));
    let hide = args
        .take(chappa_stack::actions::HIDE_GENERATED_ARG)?
        .map(PathBuf::from);
    args.done()?;
    let mut hider = hide.as_deref().map(LineHider::new);
    let mut pos: u64 = 0;
    let mut out = std::io::stdout();
    loop {
        let mut read = Vec::new();
        if let Ok(mut f) = std::fs::File::open(&path) {
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            if len < pos {
                pos = 0;
            }
            if len > pos && f.seek(SeekFrom::Start(pos)).is_ok() {
                let mut buf = Vec::new();
                if f.take(len - pos).read_to_end(&mut buf).is_ok() {
                    pos += buf.len() as u64;
                    read = buf;
                }
            }
        }
        let shown = match (&mut hider, read.is_empty()) {
            (None, _) => read,
            (Some(h), false) => h.push(&read),
            (Some(h), true) => h.idle(),
        };
        if !shown.is_empty() {
            let _ = out.write_all(&shown);
            let _ = out.flush();
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// `follow-command --hide-generated <work dir> -- <argv…>`: run an engine's
/// `logs -f` with its output shown a line at a time, the values generated
/// for that work folder's instances shown as `••••`.
fn follow_command(args: &mut Args) -> Result<u8, String> {
    let work_dir = args
        .take(chappa_stack::actions::HIDE_GENERATED_ARG)?
        .map(PathBuf::from)
        .ok_or("follow-command needs --hide-generated <work dir>")?;
    match args.rest.first().map(String::as_str) {
        Some("--") => {
            args.rest.remove(0);
        }
        _ => return Err("follow-command needs `--` before the command".into()),
    }
    if args.rest.is_empty() {
        return Err("follow-command needs a command after `--`".into());
    }
    let argv = std::mem::take(&mut args.rest);
    let out: std::sync::Arc<std::sync::Mutex<dyn Write + Send>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::io::stdout()));
    let code = chappa_stack::hidden_output::follow_command(&argv, &work_dir, out);
    Ok(code.clamp(0, 255) as u8)
}
