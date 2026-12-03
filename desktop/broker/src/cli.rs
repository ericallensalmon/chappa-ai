//! The CLI transport: the service's program with the call's arguments, no
//! shell, in the broker's own profile folder for that service.
//!
//! - argv only: the program is resolved to a file once and started
//!   directly, never through a shell, so no argument is ever parsed as
//!   shell syntax. A batch script (Windows `.cmd`/`.bat`) runs through
//!   cmd.exe whatever anyone wants, so an argument cmd.exe would read as
//!   syntax is refused for one.
//! - The environment is cleared and rebuilt from a short list of harmless
//!   variables (PATH, the system folders, temp, locale, proxies). Every
//!   home and config-folder variable points into the service's profile
//!   folder, which holds the CLI's login: the person's own CLI config, and
//!   every token variable the person's shell may hold, never reach the
//!   program.
//! - It runs in the profile folder, with no input, for at most the
//!   service's timeout (then it is killed), and each output stream is kept
//!   up to a cap (the rest is read and dropped, so the program never blocks
//!   on a full pipe).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::policy::CliDef;

pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const MAX_TIMEOUT_SECS: u64 = 600;
pub const DEFAULT_OUTPUT_CAP: usize = 1024 * 1024;
pub const MAX_OUTPUT_CAP: usize = 16 * 1024 * 1024;

/// Variables passed through from the app's environment, by name.
const PASS: [&str; 24] = [
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "SystemRoot",
    "SYSTEMDRIVE",
    "SystemDrive",
    "WINDIR",
    "COMSPEC",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "ProgramData",
    "CommonProgramFiles",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "no_proxy",
];

/// Home and config-folder variables: each points into the profile folder.
const HOMES: [(&str, &str); 9] = [
    ("HOME", ""),
    ("USERPROFILE", ""),
    ("APPDATA", "AppData/Roaming"),
    ("LOCALAPPDATA", "AppData/Local"),
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_CACHE_HOME", ".cache"),
    ("XDG_DATA_HOME", ".local/share"),
    ("XDG_STATE_HOME", ".local/state"),
    ("TMPDIR", "tmp"),
];

/// The environment a call's program gets: [`PASS`] from `from`, the home
/// variables and the service's `profile_env` pointed into `profile`.
pub fn child_env(
    def: &CliDef,
    profile: &Path,
    from: &dyn Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = PASS
        .iter()
        .filter_map(|n| from(n).map(|v| ((*n).to_owned(), v)))
        .collect();
    for (name, sub) in HOMES {
        let dir = if sub.is_empty() {
            profile.to_path_buf()
        } else {
            profile.join(sub)
        };
        env.push((name.to_owned(), dir.display().to_string()));
    }
    for name in ["TEMP", "TMP"] {
        env.push((name.to_owned(), profile.join("tmp").display().to_string()));
    }
    for name in &def.profile_env {
        env.retain(|(n, _)| n != name);
        env.push((name.clone(), profile.display().to_string()));
    }
    env
}

/// Make the profile folder and the folders the home variables name.
pub fn prepare_profile(profile: &Path) -> Result<(), String> {
    stack_core::owner_only::create_dir(profile)
        .map_err(|e| format!("{}: {e}", profile.display()))?;
    for (_, sub) in HOMES {
        if !sub.is_empty() {
            std::fs::create_dir_all(profile.join(sub))
                .map_err(|e| format!("{}: {e}", profile.display()))?;
        }
    }
    std::fs::create_dir_all(profile.join("tmp")).map_err(|e| e.to_string())?;
    Ok(())
}

/// Whether `path` is a batch script Windows runs through cmd.exe.
pub fn is_batch(path: &Path) -> bool {
    let name = path.to_string_lossy();
    let lower = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

/// The first character of `arg` cmd.exe would read as syntax on a batch
/// script's command line.
pub fn batch_unsafe(arg: &str) -> Option<char> {
    arg.chars().find(|&c| {
        matches!(c, '"' | '&' | '|' | '<' | '>' | '^' | '%' | '!')
            || (c.is_ascii_control() && c != '\t')
    })
}

/// The program's file: a path as given when absolute, else the first match
/// on the app's PATH.
pub fn resolve(program: &str) -> Result<PathBuf, String> {
    let p = Path::new(program);
    if p.is_absolute() {
        return if p.is_file() {
            Ok(p.to_path_buf())
        } else {
            Err(format!("{program} does not exist"))
        };
    }
    if program.contains(['/', '\\']) {
        return Err(format!(
            "`{program}`: a program is a name on PATH or a full path"
        ));
    }
    stack_core::safety::secrets::gitleaks::find_on_path(
        program,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    )
    .ok_or_else(|| format!("`{program}` is not on PATH"))
}

/// What the program did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliReply {
    /// `None` when it was killed (timeout) or ended by a signal.
    pub exit: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub bytes: usize,
    pub truncated: bool,
    pub timed_out: bool,
}

/// What one output stream gave so far: the kept bytes, the total, and
/// whether the stream ended.
type Sink = Arc<Mutex<(Vec<u8>, usize, bool)>>;

fn drain(mut r: impl Read + Send + 'static, cap: usize) -> Sink {
    let sink: Sink = Arc::new(Mutex::new((Vec::new(), 0, false)));
    let s = sink.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = match r.read(&mut buf) {
                Ok(0) | Err(_) => 0,
                Ok(n) => n,
            };
            let mut g = s.lock().unwrap_or_else(|e| e.into_inner());
            if n == 0 {
                g.2 = true;
                break;
            }
            g.1 += n;
            let room = cap.saturating_sub(g.0.len());
            g.0.extend_from_slice(&buf[..n.min(room)]);
        }
    });
    sink
}

/// How long the output may keep arriving after the program ended (a
/// process it left behind can hold the pipe open).
const TAIL: Duration = Duration::from_secs(2);

fn take(sink: &Sink, until: Instant) -> (Vec<u8>, usize, bool) {
    loop {
        {
            let g = sink.lock().unwrap_or_else(|e| e.into_inner());
            if g.2 || Instant::now() >= until {
                let truncated = g.1 > g.0.len() || !g.2;
                return (g.0.clone(), g.1, truncated);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn kill_tree(child: &mut std::process::Child) {
    // The program runs in a process group of its own: everything it
    // started goes with it.
    let pid = child.id() as i32;
    // SAFETY: plain syscall on a process group this function's caller
    // created; no memory is shared.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_tree(child: &mut std::process::Child) {
    let _ = child.kill();
}

/// Run `argv` with the service's program in `profile`.
pub fn run(def: &CliDef, argv: &[String], profile: &Path) -> Result<CliReply, String> {
    let program = resolve(&def.program)?;
    if is_batch(&program) {
        for (i, a) in argv.iter().enumerate() {
            if let Some(c) = batch_unsafe(a) {
                return Err(format!(
                    "argument {} holds {c:?}, which the batch script's command interpreter would read as syntax",
                    i + 1
                ));
            }
        }
    }
    prepare_profile(profile)?;
    let timeout = Duration::from_secs(
        def.timeout
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS),
    );
    let cap = def
        .output_cap
        .unwrap_or(DEFAULT_OUTPUT_CAP)
        .clamp(1024, MAX_OUTPUT_CAP);
    let mut cmd = Command::new(&program);
    cmd.args(argv)
        .env_clear()
        .envs(child_env(def, profile, &|n| std::env::var(n).ok()))
        .current_dir(profile)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up for a call.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{} did not start: {e}", def.program))?;
    let out = drain(child.stdout.take().ok_or("no stdout")?, cap);
    let err = drain(child.stderr.take().ok_or("no stderr")?, cap);
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() >= timeout => {
                timed_out = true;
                kill_tree(&mut child);
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let until = Instant::now() + TAIL;
    let (o, ob, ot) = take(&out, until);
    let (e, eb, et) = take(&err, until);
    Ok(CliReply {
        exit: if timed_out {
            None
        } else {
            status.and_then(|s| s.code())
        },
        stdout: String::from_utf8_lossy(&o).into_owned(),
        stderr: String::from_utf8_lossy(&e).into_owned(),
        bytes: ob + eb,
        truncated: ot || et,
        timed_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def() -> CliDef {
        CliDef {
            program: "x".into(),
            login: vec![],
            profile_env: vec!["TOOL_CONFIG_DIR".into()],
            timeout: None,
            output_cap: None,
        }
    }

    #[test]
    fn the_child_env_holds_only_harmless_names_and_points_homes_at_the_profile() {
        let profile = Path::new("/p");
        let from = |n: &str| -> Option<String> {
            match n {
                "PATH" => Some("/bin".into()),
                // Anything else the person's environment holds is not even asked for.
                _ => None,
            }
        };
        let env = child_env(&def(), profile, &from);
        let get = |n: &str| env.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        assert_eq!(get("PATH").as_deref(), Some("/bin"));
        assert_eq!(get("HOME"), Some(profile.display().to_string()));
        assert_eq!(get("TOOL_CONFIG_DIR"), Some(profile.display().to_string()));
        for name in [
            "FORGE_TOKEN",
            "DEVOPS_EXT_PAT",
            "CHAPPA_AI_CONTROL_TOKEN",
            "SSH_AUTH_SOCK",
        ] {
            assert!(get(name).is_none(), "{name}");
        }
    }

    #[test]
    fn batch_scripts_refuse_interpreter_syntax() {
        assert!(is_batch(Path::new("C:/x/az.cmd")));
        assert!(is_batch(Path::new("C:/x/run.BAT. ")));
        assert!(!is_batch(Path::new("/usr/bin/az")));
        for bad in ["a&b", "x\"y", "%PATH%", "a|b", "line\nbreak"] {
            assert!(batch_unsafe(bad).is_some(), "{bad}");
        }
        assert!(batch_unsafe("--id 12 (x) a=b").is_none());
    }
}
