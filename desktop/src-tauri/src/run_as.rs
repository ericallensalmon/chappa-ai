//! Agent tools that run as another local account ("Run as" in
//! Settings ▸ Agents).
//!
//! The person keeps working in their own account and the app; a tool set to
//! run as a named account starts its CLI as that account. The app still owns
//! the terminal and the row; only the child process changes hands. With an
//! account that cannot read the person's files this is a real boundary: the
//! agent cannot reach the person's control token, the app's stores or other
//! projects, whatever it runs.
//!
//! That holds only for a suitable account, so every launch first checks it
//! ([`check`], over facts the platform probes gather) and refuses one that
//! fails: it must exist, must not be the person, must not be able to become
//! an administrator (or root), must not be in a group that controls a
//! container engine or hypervisor (that is root-equivalent on the host), and
//! must not be able to read the person's home, the app's folders or the
//! person's token.
//!
//! How the child is started:
//! - **Linux and macOS**: `sudo -n -u <account> -H --preserve-env=<names> --
//!   <cli> …` under a sudoers rule that lets the person start exactly the CLI
//!   as that account without a password ([`sudoers_rule`] is shown in
//!   Settings). `-n` means a missing rule fails with that rule in the error,
//!   never a password prompt inside the app. sudo resets the environment;
//!   only the variables the app set for the agent (its tool's env, its
//!   identity, its scoped agent token) are kept, by name, so their values
//!   never appear on a command line. The person token is never among them.
//! - **Windows**: the account's password, kept in Credential Manager under
//!   an app-specific target (entered once in the system credential prompt),
//!   starts a relay as the account through the secondary logon service; the
//!   relay lowers itself to low integrity and runs the CLI in a
//!   pseudoconsole (see `term_core::run_as`). A same-user agent that reads
//!   the stored password can only become the weaker account.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// How a refused launch's message starts.
pub const REFUSAL_LEAD: &str = "run-as refused:";

/// Group names that make an account an administrator or able to become one
/// (compared ignoring case). Windows groups are matched by their
/// well-known identity and reported under these names.
pub const ADMIN_GROUPS: &[&str] = &[
    "root",
    "sudo",
    "wheel",
    "admin",
    "administrators",
    "backup operators",
];

/// Groups that control a container engine or a hypervisor: membership is
/// as good as root on the host (mount `/` into a container, attach a disk).
pub const ENGINE_GROUPS: &[&str] = &[
    "docker",
    "docker-users",
    "podman",
    "lxd",
    "incus",
    "incus-admin",
    "libvirt",
    "hyper-v administrators",
];

/// Whether `name` can be an account name here. Refused: empty, too long, a
/// leading `-` (sudo would read it as an option), control characters, and
/// the characters account names cannot hold; on Unix also whitespace and
/// `\`; on Windows one `DOMAIN\` prefix is allowed.
pub fn validate_account(name: &str, windows: bool) -> Result<(), String> {
    let bad = |why: &str| Err(format!("\"{name}\" cannot be an account name: {why}"));
    if name.trim().is_empty() {
        return bad("it is empty");
    }
    if name.len() > 104 {
        return bad("it is too long");
    }
    if name.starts_with('-') {
        return bad("it starts with -");
    }
    if name.chars().any(|c| c.is_control()) {
        return bad("it holds a control character");
    }
    if let Some(c) = name.chars().find(|c| "\"/[]:;|=,+*?<>".contains(*c)) {
        return bad(&format!("it holds {c:?}"));
    }
    if windows {
        if name.matches('\\').count() > 1 || name.starts_with('\\') || name.ends_with('\\') {
            return bad("only one DOMAIN\\ prefix is allowed");
        }
        if name != name.trim() {
            return bad("it starts or ends with a space");
        }
    } else if let Some(c) = name
        .chars()
        .find(|c| c.is_whitespace() || *c == '\\' || *c == '@')
    {
        return bad(&format!("it holds {c:?}"));
    }
    Ok(())
}

/// The sudoers line that lets `person` start exactly `cli` as `account`,
/// without a password and keeping the variables the app names (SETENV).
/// Never the reverse: the agent's account gets no rule at all.
pub fn sudoers_rule(person: &str, account: &str, cli: &str) -> String {
    // Characters sudoers reads as syntax in a command path.
    let mut path = String::new();
    for c in cli.chars() {
        if matches!(c, '\\' | ',' | ':' | '=' | ' ' | '#' | '"') {
            path.push('\\');
        }
        path.push(c);
    }
    format!("{person} ALL=({account}) NOPASSWD:SETENV: {path}")
}

// ---- facts and the check over them ------------------------------------------

/// Whether the account can open something.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "kebab-case")]
pub enum Access {
    Denied,
    Allowed,
    /// Nothing there to read (passes: there is nothing to protect).
    Missing,
    /// Not determined (fails: an unchecked account is not a boundary).
    Unknown(String),
}

/// What a read probe was about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    /// The person's home folder.
    Home,
    /// One of the app's private folders (config, data, logs).
    AppFolder,
    /// The person's control token file.
    PersonToken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadFact {
    pub target: Target,
    pub path: PathBuf,
    pub access: Access,
}

/// Whether the app can start a program as the account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "kebab-case")]
pub enum LaunchFact {
    Ready,
    NotReady(String),
}

/// Everything [`check`] decides on, gathered by the platform probes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccountFacts {
    pub account: String,
    pub exists: bool,
    /// The account is the one the app runs as.
    pub is_person: bool,
    /// uid 0 (Unix).
    pub superuser: bool,
    /// Group names (Windows: well-known groups under their English names).
    pub groups: Vec<String>,
    pub reads: Vec<ReadFact>,
    /// Windows: whether the account can open the relay program.
    pub relay: Option<Access>,
    /// Windows: whether the account can change the relay program (it must
    /// not: the relay runs as the account before it lowers itself).
    pub relay_writable: Option<Access>,
    pub launch: Option<LaunchFact>,
}

/// One line of the account check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckLine {
    pub id: &'static str,
    pub ok: bool,
    pub text: String,
}

/// The check's result, as Settings shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccountReport {
    pub account: String,
    pub passed: bool,
    /// "separate user — checked", or what failed.
    pub summary: String,
    pub checks: Vec<CheckLine>,
    /// Unix: the sudoers line that lets the person start the tool's CLI as
    /// this account.
    pub sudoers_rule: Option<String>,
    /// Windows: whether a password is stored for the account.
    pub password_stored: Option<bool>,
}

/// What a passing check is called (it counts as a boundary, like a
/// container).
pub const CHECKED: &str = "separate user — checked";

fn in_groups(groups: &[String], list: &[&str]) -> Vec<String> {
    groups
        .iter()
        .filter(|g| list.iter().any(|l| l.eq_ignore_ascii_case(g)))
        .cloned()
        .collect()
}

/// Decide over gathered facts. Every check runs (Settings lists each);
/// the account passes only when all of them pass.
pub fn check(facts: &AccountFacts) -> AccountReport {
    let mut lines = Vec::new();
    let mut line =
        |id: &'static str, ok: bool, text: String| lines.push(CheckLine { id, ok, text });
    line(
        "exists",
        facts.exists,
        if facts.exists {
            "the account exists".into()
        } else {
            "no such account on this machine".into()
        },
    );
    line(
        "not-person",
        !facts.is_person,
        if facts.is_person {
            "this is your own account: the agent would run as you".into()
        } else {
            "a different account from yours".into()
        },
    );
    let admin = in_groups(&facts.groups, ADMIN_GROUPS);
    let admin_ok = admin.is_empty() && !facts.superuser;
    line(
        "not-admin",
        admin_ok,
        if facts.superuser {
            "the account is root".into()
        } else if !admin.is_empty() {
            format!(
                "the account can act as an administrator (member of {})",
                admin.join(", ")
            )
        } else {
            "not an administrator and not in an administrators or sudo group".into()
        },
    );
    let engine = in_groups(&facts.groups, ENGINE_GROUPS);
    line(
        "not-engine",
        engine.is_empty(),
        if engine.is_empty() {
            "not in a container-engine or hypervisor group".into()
        } else {
            format!(
                "the account controls a container engine or hypervisor (member of {}), \
                 which is as good as administrator",
                engine.join(", ")
            )
        },
    );
    for target in [Target::Home, Target::AppFolder, Target::PersonToken] {
        let facts_for: Vec<&ReadFact> = facts.reads.iter().filter(|r| r.target == target).collect();
        let what = match target {
            Target::Home => "your home folder",
            Target::AppFolder => "the app's folders",
            Target::PersonToken => "your control token",
        };
        let id = match target {
            Target::Home => "no-home",
            Target::AppFolder => "no-app-folders",
            Target::PersonToken => "no-token",
        };
        let failing: Vec<String> = facts_for
            .iter()
            .filter_map(|r| match &r.access {
                Access::Denied | Access::Missing => None,
                Access::Allowed => Some(format!("it can open {}", r.path.display())),
                Access::Unknown(why) => Some(format!("{} not checked: {why}", r.path.display())),
            })
            .collect();
        let (ok, text) = if facts_for.is_empty() {
            (false, format!("cannot read {what}: not checked"))
        } else if failing.is_empty() {
            (true, format!("cannot read {what}"))
        } else {
            (false, format!("{what}: {}", failing.join("; ")))
        };
        line(id, ok, text);
    }
    if let Some(relay) = &facts.relay {
        let (ok, text) = match relay {
            Access::Allowed => match &facts.relay_writable {
                Some(Access::Denied) | Some(Access::Missing) | None => {
                    (true, "can run the app's relay program".to_owned())
                }
                Some(Access::Allowed) => (
                    false,
                    "can change the app's program file, so it could run its own code before the \
                     relay lowers it: install the app where only administrators can write"
                        .to_owned(),
                ),
                Some(Access::Unknown(why)) => (
                    false,
                    format!("whether it can change the app's program file: not checked: {why}"),
                ),
            },
            Access::Unknown(why) => (
                false,
                format!("the app's relay program: not checked: {why}"),
            ),
            _ => (
                false,
                "cannot open the app's program file, which the agent is started through: \
                 install the app for all users (a per-user install or a build folder sits in \
                 your profile, which the account must not read)"
                    .to_owned(),
            ),
        };
        line("relay", ok, text);
    }
    match &facts.launch {
        Some(LaunchFact::Ready) => {
            line("launch", true, "the app can start it as the account".into())
        }
        Some(LaunchFact::NotReady(why)) => line("launch", false, why.clone()),
        None => line(
            "launch",
            false,
            "starting it as the account: not checked".into(),
        ),
    }
    let passed = lines.iter().all(|l| l.ok);
    let summary = if passed {
        CHECKED.to_owned()
    } else {
        lines
            .iter()
            .filter(|l| !l.ok)
            .map(|l| l.text.clone())
            .collect::<Vec<_>>()
            .join("; ")
    };
    AccountReport {
        account: facts.account.clone(),
        passed,
        summary,
        checks: lines,
        sudoers_rule: None,
        password_stored: None,
    }
}

/// The refusal for a launch whose account failed the check.
pub fn refusal(report: &AccountReport) -> String {
    format!(
        "{REFUSAL_LEAD} the tool runs as \"{}\", which is not a separate limited user: {}",
        report.account, report.summary
    )
}

// ---- Unix: mode bits ---------------------------------------------------------

/// The owner, group and mode of one path component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

/// An account as the kernel's permission check sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub uid: u32,
    pub gids: Vec<u32>,
}

/// Whether `who` holds permission `bit` (4 read, 2 write, 1 search) on
/// `node`: the owner class alone for the owner, the group class for a
/// member, the other class for everyone else.
pub fn permits(node: Node, who: &Who, bit: u32) -> bool {
    if who.uid == 0 {
        return true;
    }
    let shift = if node.uid == who.uid {
        6
    } else if who.gids.contains(&node.gid) {
        3
    } else {
        0
    };
    (node.mode >> shift) & bit != 0
}

/// Whether `who` can reach the last node of `chain` (every ancestor
/// searchable) and then search it (a folder: open whatever inside is
/// readable) or read it (a file). Mode bits only: an access-control list
/// granting more is not seen.
pub fn may_open(chain: &[Node], who: &Who, is_dir: bool) -> bool {
    let Some((last, ancestors)) = chain.split_last() else {
        return false;
    };
    ancestors.iter().all(|n| permits(*n, who, 1)) && permits(*last, who, if is_dir { 1 } else { 4 })
}

/// `id -G` / `id -u` output: whitespace-separated numbers.
pub fn parse_ids(text: &str) -> Option<Vec<u32>> {
    let ids: Option<Vec<u32>> = text.split_whitespace().map(|w| w.parse().ok()).collect();
    ids.filter(|v| !v.is_empty())
}

/// `sudo -n -l -u <account> <cli>` said no: the error names the rule to add.
pub fn sudo_not_ready(person: &str, account: &str, cli: &str, said: &str) -> String {
    let said = said.trim();
    format!(
        "the app cannot start {cli} as {account} without a password{}. Add this line with \
         `sudo visudo -f /etc/sudoers.d/chappa-ai-{account}`: {}",
        if said.is_empty() {
            String::new()
        } else {
            format!(" (sudo said: {said})")
        },
        sudoers_rule(person, account, cli)
    )
}

// ---- what a launch needs ----------------------------------------------------

/// How a checked tool is started.
#[derive(Debug, Clone)]
pub enum Launch {
    /// Wrap the command with `sudo_argv`.
    Sudo {
        sudo: PathBuf,
        account: String,
        program: PathBuf,
    },
    /// Start through the relay (Windows).
    Relay(term_core::run_as::RunAs),
}

/// What the probes look at, besides the account.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    /// The app's private folders (config, data, logs, or the profile).
    pub app_folders: Vec<PathBuf>,
    /// The person's control token file.
    pub token: Option<PathBuf>,
    /// The agent CLI (resolved where possible).
    pub program: String,
}

impl Probe {
    /// The probe for the app's private folders: the token file is the one
    /// in whichever of them holds it.
    pub fn for_folders(app_folders: Vec<PathBuf>, program: &str) -> Probe {
        let token = app_folders
            .iter()
            .map(|d| crate::control_http::token_path(d))
            .find(|p| p.exists());
        Probe {
            app_folders,
            token,
            program: program.to_owned(),
        }
    }
}

/// The person's home folder.
fn person_home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// `program` as an absolute path: as given when it has a folder, else the
/// first match on `PATH` (with the executable suffixes on Windows).
pub fn resolve_program(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 || p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
            .split(';')
            .map(|e| e.to_owned())
            .collect()
    } else {
        Vec::new()
    };
    for dir in std::env::split_paths(&path).filter(|d| d.is_absolute()) {
        let plain = dir.join(program);
        if plain.is_file() {
            return Some(plain);
        }
        for ext in &exts {
            let with = dir.join(format!("{program}{ext}"));
            if with.is_file() {
                return Some(with);
            }
        }
    }
    None
}

/// Check `account` for running `probe.program` and say how to start it.
/// `Err` is the refusal (the launch must not happen).
pub fn prepare(account: &str, probe: &Probe) -> Result<Launch, String> {
    validate_account(account, cfg!(windows)).map_err(|e| format!("{REFUSAL_LEAD} {e}"))?;
    let (report, launch) = platform::gather_and_check(account, probe);
    if !report.passed {
        return Err(refusal(&report));
    }
    launch.ok_or_else(|| refusal(&report))
}

/// The report Settings shows for `account` running `program`.
pub fn report(account: &str, probe: &Probe) -> AccountReport {
    if let Err(e) = validate_account(account, cfg!(windows)) {
        return AccountReport {
            account: account.to_owned(),
            passed: false,
            summary: e.clone(),
            checks: vec![CheckLine {
                id: "name",
                ok: false,
                text: e,
            }],
            sudoers_rule: None,
            password_stored: None,
        };
    }
    platform::gather_and_check(account, probe).0
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// Runs `cmd`, giving up after `limit`; (exit ok, stdout, stderr).
    fn run(cmd: &mut Command, limit: Duration) -> Option<(bool, String, String)> {
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok()?;
        let deadline = Instant::now() + limit;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        let out = child.wait_with_output().ok()?;
        Some((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }

    fn id(args: &[&str]) -> Option<String> {
        let (ok, out, _) = run(Command::new("id").args(args), Duration::from_secs(5))?;
        ok.then(|| out.trim().to_owned())
    }

    /// The ownership chain from `/` down to `path`.
    fn chain(path: &Path) -> std::io::Result<(Vec<Node>, bool)> {
        let mut nodes = Vec::new();
        let mut cur = PathBuf::new();
        let mut is_dir = true;
        for part in path.components() {
            cur.push(part);
            let meta = std::fs::metadata(&cur)?;
            is_dir = meta.is_dir();
            nodes.push(Node {
                uid: meta.uid(),
                gid: meta.gid(),
                mode: meta.mode(),
            });
        }
        Ok((nodes, is_dir))
    }

    fn access(path: &Path, who: &Who) -> Access {
        match chain(path) {
            Ok((nodes, is_dir)) => {
                if may_open(&nodes, who, is_dir) {
                    Access::Allowed
                } else {
                    Access::Denied
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Access::Missing,
            Err(e) => Access::Unknown(e.to_string()),
        }
    }

    fn sudo_path() -> Option<PathBuf> {
        let usual = PathBuf::from("/usr/bin/sudo");
        if usual.is_file() {
            return Some(usual);
        }
        resolve_program("sudo")
    }

    pub fn gather_and_check(account: &str, probe: &Probe) -> (AccountReport, Option<Launch>) {
        let person = id(&["-un"]).unwrap_or_default();
        // SAFETY: getuid cannot fail.
        let my_uid = unsafe { libc::getuid() };
        let uid = id(&["-u", "--", account])
            .and_then(|s| parse_ids(&s))
            .and_then(|v| v.first().copied());
        let gids = id(&["-G", "--", account])
            .and_then(|s| parse_ids(&s))
            .unwrap_or_default();
        let groups: Vec<String> = id(&["-Gn", "--", account])
            .map(|s| s.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default();
        let mut facts = AccountFacts {
            account: account.to_owned(),
            exists: uid.is_some(),
            is_person: uid == Some(my_uid) || account == person,
            superuser: uid == Some(0),
            groups,
            ..AccountFacts::default()
        };
        let program = resolve_program(&probe.program);
        let cli = program
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| probe.program.clone());
        if let Some(uid) = uid {
            let who = Who { uid, gids };
            let read = |target, path: &Path| ReadFact {
                target,
                path: path.to_path_buf(),
                access: access(path, &who),
            };
            let none = |target, access| ReadFact {
                target,
                path: PathBuf::new(),
                access,
            };
            facts.reads.push(match person_home() {
                Some(home) => read(Target::Home, &home),
                None => none(
                    Target::Home,
                    Access::Unknown("the home folder is not known".into()),
                ),
            });
            for dir in &probe.app_folders {
                facts.reads.push(read(Target::AppFolder, dir));
            }
            if probe.app_folders.is_empty() {
                facts.reads.push(none(Target::AppFolder, Access::Missing));
            }
            facts.reads.push(match &probe.token {
                Some(token) => read(Target::PersonToken, token),
                None => none(Target::PersonToken, Access::Missing),
            });
        }
        let sudo = sudo_path();
        facts.launch = Some(match (&sudo, &program) {
            (None, _) => LaunchFact::NotReady("sudo is not installed".into()),
            (_, None) => LaunchFact::NotReady(format!("{} was not found on PATH", probe.program)),
            (Some(sudo), Some(program)) => {
                // Lists whether the person may run exactly this program as
                // the account; `-n` answers instead of asking for a
                // password.
                match run(
                    Command::new(sudo)
                        .args(["-n", "-l", "-u", account, "--"])
                        .arg(program),
                    Duration::from_secs(5),
                ) {
                    Some((true, _, _)) => LaunchFact::Ready,
                    Some((false, _, err)) => {
                        LaunchFact::NotReady(sudo_not_ready(&person, account, &cli, &err))
                    }
                    None => {
                        LaunchFact::NotReady(sudo_not_ready(&person, account, &cli, "no answer"))
                    }
                }
            }
        });
        let mut report = check(&facts);
        report.sudoers_rule = Some(sudoers_rule(
            if person.is_empty() { "<you>" } else { &person },
            account,
            &cli,
        ));
        let launch = match (report.passed, sudo, program) {
            (true, Some(sudo), Some(program)) => Some(Launch::Sudo {
                sudo,
                account: account.to_owned(),
                program,
            }),
            _ => None,
        };
        (report, launch)
    }
}

#[cfg(windows)]
pub mod platform {
    pub use super::win::{forget_password, prompt_and_store_password};
    use super::*;

    pub fn gather_and_check(account: &str, probe: &Probe) -> (AccountReport, Option<Launch>) {
        super::win::gather_and_check(account, probe)
    }
}

#[cfg(windows)]
mod win;

/// The app's private folders, as the registry's launch configuration knows
/// them (empty before setup).
pub fn app_folders(registry: &crate::registry::Registry) -> Vec<PathBuf> {
    registry
        .launch_files()
        .config()
        .map(|c| c.private)
        .unwrap_or_default()
}

/// Settings ▸ Agents: check `account` for running `program`.
#[tauri::command]
pub async fn check_run_as_account(
    registry: tauri::State<'_, crate::registry::Registry>,
    account: String,
    program: String,
) -> Result<AccountReport, String> {
    let probe = Probe::for_folders(app_folders(&registry), &program);
    tauri::async_runtime::spawn_blocking(move || report(account.trim(), &probe))
        .await
        .map_err(|e| e.to_string())
}

/// Windows: ask for `account`'s password in the system credential prompt
/// and keep it in Credential Manager. Elsewhere nothing is stored (sudo
/// starts the account).
#[tauri::command]
pub async fn store_run_as_password(
    window: tauri::WebviewWindow,
    account: String,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let parent = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
        tauri::async_runtime::spawn_blocking(move || {
            platform::prompt_and_store_password(account.trim(), parent)
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = (window, account);
        Err("no password is kept on this platform: a sudoers rule starts the account".into())
    }
}

/// Windows: forget the stored password for `account`.
#[tauri::command]
pub fn forget_run_as_password(account: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        platform::forget_password(account.trim())
    }
    #[cfg(not(windows))]
    {
        let _ = account;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passing() -> AccountFacts {
        AccountFacts {
            account: "agent1".into(),
            exists: true,
            groups: vec!["agent1".into(), "users".into()],
            reads: vec![
                ReadFact {
                    target: Target::Home,
                    path: "/people/me".into(),
                    access: Access::Denied,
                },
                ReadFact {
                    target: Target::AppFolder,
                    path: "/people/me/.config/app".into(),
                    access: Access::Denied,
                },
                ReadFact {
                    target: Target::PersonToken,
                    path: "/people/me/.config/app/control_token".into(),
                    access: Access::Denied,
                },
            ],
            launch: Some(LaunchFact::Ready),
            ..AccountFacts::default()
        }
    }

    fn failed(report: &AccountReport) -> Vec<&'static str> {
        report
            .checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| c.id)
            .collect()
    }

    #[test]
    fn a_separate_limited_account_passes_as_checked() {
        let report = check(&passing());
        assert!(report.passed, "{report:?}");
        assert_eq!(report.summary, CHECKED);
    }

    #[test]
    fn running_as_the_person_an_admin_or_an_engine_group_member_is_refused() {
        let mut me = passing();
        me.is_person = true;
        assert_eq!(failed(&check(&me)), vec!["not-person"]);

        for group in [
            "sudo",
            "wheel",
            "admin",
            "Administrators",
            "Backup Operators",
        ] {
            let mut admin = passing();
            admin.groups.push(group.into());
            let report = check(&admin);
            assert_eq!(failed(&report), vec!["not-admin"], "{group}");
            assert!(refusal(&report).starts_with(REFUSAL_LEAD));
            assert!(refusal(&report).contains(group));
        }
        let mut root = passing();
        root.superuser = true;
        assert_eq!(failed(&check(&root)), vec!["not-admin"]);

        for group in [
            "docker",
            "docker-users",
            "lxd",
            "Hyper-V Administrators",
            "libvirt",
        ] {
            let mut engine = passing();
            engine.groups.push(group.into());
            assert_eq!(failed(&check(&engine)), vec!["not-engine"], "{group}");
        }
        let mut missing = passing();
        missing.exists = false;
        assert!(failed(&check(&missing)).contains(&"exists"));
    }

    #[test]
    fn an_account_that_can_read_the_persons_files_or_was_not_checked_is_refused() {
        for (i, id) in ["no-home", "no-app-folders", "no-token"].iter().enumerate() {
            let mut open = passing();
            open.reads[i].access = Access::Allowed;
            assert_eq!(failed(&check(&open)), vec![*id]);
            let mut unknown = passing();
            unknown.reads[i].access = Access::Unknown("no password stored".into());
            assert_eq!(failed(&check(&unknown)), vec![*id]);
        }
        // Nothing probed at all is not a pass.
        let mut none = passing();
        none.reads.clear();
        assert_eq!(
            failed(&check(&none)),
            vec!["no-home", "no-app-folders", "no-token"]
        );
        // A token that does not exist protects nothing and needs nothing.
        let mut absent = passing();
        absent.reads[2].access = Access::Missing;
        assert!(check(&absent).passed);
        // No launch path, or one not checked.
        let mut cannot = passing();
        cannot.launch = Some(LaunchFact::NotReady("no rule".into()));
        assert_eq!(failed(&check(&cannot)), vec!["launch"]);
        cannot.launch = None;
        assert_eq!(failed(&check(&cannot)), vec!["launch"]);
        // Windows: the relay must be reachable, and anything else fails.
        let mut relay = passing();
        relay.relay = Some(Access::Denied);
        assert_eq!(failed(&check(&relay)), vec!["relay"]);
        relay.relay = Some(Access::Allowed);
        assert!(check(&relay).passed);
        relay.relay_writable = Some(Access::Denied);
        assert!(check(&relay).passed);
        // An account that can change the relay could run its own code
        // before the relay lowers itself.
        relay.relay_writable = Some(Access::Allowed);
        assert_eq!(failed(&check(&relay)), vec!["relay"]);
        relay.relay_writable = Some(Access::Unknown("no logon".into()));
        assert_eq!(failed(&check(&relay)), vec!["relay"]);
    }

    #[test]
    fn mode_bits_decide_reach_by_owner_then_group_then_other() {
        let agent = Who {
            uid: 1001,
            gids: vec![1001, 100],
        };
        let root_dir = Node {
            uid: 0,
            gid: 0,
            mode: 0o755,
        };
        let home_750 = Node {
            uid: 1000,
            gid: 1000,
            mode: 0o750,
        };
        let home_755 = Node {
            uid: 1000,
            gid: 1000,
            mode: 0o755,
        };
        let token_600 = Node {
            uid: 1000,
            gid: 1000,
            mode: 0o600,
        };
        let token_644 = Node {
            uid: 1000,
            gid: 1000,
            mode: 0o644,
        };
        // A private home stops everything under it.
        assert!(!may_open(&[root_dir, home_750], &agent, true));
        assert!(!may_open(&[root_dir, home_750, token_644], &agent, false));
        // An open home lets a world-readable file through, not a private one.
        assert!(may_open(&[root_dir, home_755], &agent, true));
        assert!(may_open(&[root_dir, home_755, token_644], &agent, false));
        assert!(!may_open(&[root_dir, home_755, token_600], &agent, false));
        // A shared group opens a group-readable folder.
        let shared = Node {
            uid: 1000,
            gid: 100,
            mode: 0o750,
        };
        assert!(may_open(&[root_dir, shared], &agent, true));
        // The owner class alone applies to the owner, even when "other"
        // would allow more.
        let owner_locked = Node {
            uid: 1001,
            gid: 1000,
            mode: 0o077,
        };
        assert!(!permits(owner_locked, &agent, 4));
        // root reads everything; an empty chain reaches nothing.
        assert!(may_open(
            &[home_750, token_600],
            &Who {
                uid: 0,
                gids: vec![]
            },
            false
        ));
        assert!(!may_open(&[], &agent, true));
        assert_eq!(parse_ids("1001 27 100\n"), Some(vec![1001, 27, 100]));
        assert_eq!(parse_ids(""), None);
        assert_eq!(parse_ids("x"), None);
    }

    #[test]
    fn account_names_that_could_become_options_or_syntax_are_refused() {
        for bad in [
            "",
            " ",
            "-u",
            "--preserve-env",
            "a b",
            "a\nb",
            "a:b",
            "a,b",
            "a=b",
            "x\\y",
            "a@b",
        ] {
            assert!(validate_account(bad, false).is_err(), "{bad:?}");
        }
        for good in ["agent", "agent-1", "agent_1", "a.b", "_svc"] {
            assert!(validate_account(good, false).is_ok(), "{good:?}");
        }
        for bad in ["", "-x", "a\\b\\c", "\\x", "x\\", " a", "a/b", "a*"] {
            assert!(validate_account(bad, true).is_err(), "windows {bad:?}");
        }
        for good in ["agent", "Agent One", "HOST\\agent", "agent@example.test"] {
            assert!(validate_account(good, true).is_ok(), "windows {good:?}");
        }
    }

    #[test]
    fn the_sudoers_rule_lets_the_person_start_only_the_cli_as_the_account() {
        assert_eq!(
            sudoers_rule("me", "agent1", "/usr/local/bin/claude"),
            "me ALL=(agent1) NOPASSWD:SETENV: /usr/local/bin/claude"
        );
        // Syntax characters in the path are escaped, so the rule names one
        // command and nothing else.
        assert_eq!(
            sudoers_rule("me", "agent1", "/opt/my tools/a,b:c"),
            "me ALL=(agent1) NOPASSWD:SETENV: /opt/my\\ tools/a\\,b\\:c"
        );
        let msg = sudo_not_ready(
            "me",
            "agent1",
            "/usr/bin/x",
            "sudo: a password is required\n",
        );
        assert!(
            msg.contains("me ALL=(agent1) NOPASSWD:SETENV: /usr/bin/x"),
            "{msg}"
        );
        assert!(msg.contains("a password is required"), "{msg}");
    }
}
