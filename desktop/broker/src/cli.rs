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

/// Everything a call's program started, so a timeout ends all of it.
///
/// On Unix the program leads a process group of its own. On Windows it is
/// created suspended, placed in a job object that kills what it holds when
/// its last handle closes, and only then resumed: nothing it starts can run
/// outside the job, and whatever is left when the call ends (a timeout, or
/// a helper it left behind) ends with the job. A program that cannot be
/// placed in a job is never resumed: it is killed while still suspended
/// and the call is refused, since only its own process could be stopped at
/// a timeout and whatever it started would outlive the call.
struct Tree {
    #[cfg(windows)]
    job: Option<term_core::stop::job::Job>,
}

impl Tree {
    #[cfg(unix)]
    fn contain(_child: &mut std::process::Child) -> Result<Tree, String> {
        Ok(Tree {})
    }

    #[cfg(windows)]
    fn contain(child: &mut std::process::Child) -> Result<Tree, String> {
        Self::place(term_core::stop::job::Job::kill_on_close().ok(), child)
    }

    /// Put the suspended `child` in `job` and resume it, or (no job, or
    /// the assignment fails) kill it unresumed and refuse.
    #[cfg(windows)]
    fn place(
        job: Option<term_core::stop::job::Job>,
        child: &mut std::process::Child,
    ) -> Result<Tree, String> {
        match job.filter(|job| win::assign(job, child)) {
            Some(job) => {
                win::resume(child.id());
                Ok(Tree { job: Some(job) })
            }
            None => {
                let _ = child.kill();
                let _ = child.wait();
                Err("the program could not be placed in a job that ends everything it starts,                      so it was not run"
                    .to_owned())
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn contain(_child: &mut std::process::Child) -> Result<Tree, String> {
        Ok(Tree {})
    }

    fn kill(&self, child: &mut std::process::Child) {
        #[cfg(unix)]
        {
            // SAFETY: plain syscall on the process group this module
            // created for the program; no memory is shared.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        {
            if let Some(job) = &self.job {
                job.terminate();
            }
        }
        let _ = child.kill();
    }
}

#[cfg(windows)]
mod win {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    pub use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

    pub fn assign(job: &term_core::stop::job::Job, child: &std::process::Child) -> bool {
        // SAFETY: both handles are live for the call.
        unsafe { AssignProcessToJobObject(job.raw(), child.as_raw_handle() as HANDLE) != 0 }
    }

    /// Resume the threads of `pid`, which was created suspended.
    pub fn resume(pid: u32) {
        // SAFETY: a thread snapshot of the whole system; closed below.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return;
        }
        // SAFETY: a zeroed entry is valid once its size is set.
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        // SAFETY: `entry` carries its size, as the calls require.
        let mut more = unsafe { Thread32First(snap, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                // SAFETY: a thread id from the snapshot; the handle is closed.
                unsafe {
                    let t = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !t.is_null() {
                        ResumeThread(t);
                        CloseHandle(t);
                    }
                }
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snap, &mut entry) } != 0;
        }
        // SAFETY: the snapshot handle is ours.
        unsafe { CloseHandle(snap) };
    }
}

/// Run `argv` with the service's program in `profile`.
pub fn run(def: &CliDef, argv: &[String], profile: &Path) -> Result<CliReply, String> {
    run_with(def, argv, profile, &[])
}

/// [`run`], with `extra` added to the program's environment for this call
/// only (a credential the broker minted for it, such as a GitHub App's
/// installation token). Nothing of it is kept in the profile.
pub fn run_with(
    def: &CliDef,
    argv: &[String],
    profile: &Path,
    extra: &[(String, String)],
) -> Result<CliReply, String> {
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
        .envs(extra.iter().map(|(k, v)| (k.as_str(), v.as_str())))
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
        // No console window flashing up for a call; suspended until it is
        // in its job (see `Tree`).
        cmd.creation_flags(win::CREATE_NO_WINDOW | win::CREATE_SUSPENDED);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{} did not start: {e}", def.program))?;
    let tree = Tree::contain(&mut child).map_err(|why| format!("{}: {why}", def.program))?;
    let out = drain(child.stdout.take().ok_or("no stdout")?, cap);
    let err = drain(child.stderr.take().ok_or("no stderr")?, cap);
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() >= timeout => {
                timed_out = true;
                tree.kill(&mut child);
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

    #[cfg(windows)]
    #[test]
    fn a_program_that_cannot_be_placed_in_its_job_never_runs() {
        use std::os::windows::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran.txt");
        let start = || {
            let mut cmd = std::process::Command::new("cmd");
            // Passed as written: cmd reads its own quoting, not the C runtime's.
            cmd.arg("/C")
                .raw_arg(format!("echo x> \"{}\"", marker.display()));
            cmd.creation_flags(win::CREATE_NO_WINDOW | win::CREATE_SUSPENDED);
            cmd.spawn().unwrap()
        };
        // No job to put it in: refused, killed before it ever ran.
        let mut child = start();
        assert!(Tree::place(None, &mut child).is_err());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!marker.exists(), "the program ran outside a job");
        // Negative control: placed in a job, the same program runs.
        let mut child = start();
        let tree =
            Tree::place(term_core::stop::job::Job::kill_on_close().ok(), &mut child).unwrap();
        let _ = child.wait();
        drop(tree);
        assert!(marker.exists());
    }
}
