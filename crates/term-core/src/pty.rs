//! PtySession over portable-pty: the small spawn/wait/resize surface the
//! actor consumes. Kept deliberately narrow — no terminal parsing
//! lives here, and the module is platform-agnostic: portable-pty picks
//! openpty on Linux and ConPTY on Windows, so the actor never needs cfg
//! noise for spawn/kill/resize.
//!
//! Ownership rules that matter:
//! - `Drop` kills and reaps the child, so a dropped session never leaves a
//!   running process or a zombie behind (verified in tests/pty.rs).
//! - The PTY writer is shared behind a mutex so actor input and
//!   `Event::PtyWrite` loopback can interleave from any thread.
//! - The reader is handed out exactly once (`take_reader`), matching the
//!   single-reader actor design.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

pub type Result<T> = io::Result<T>;

/// Everything needed to spawn one pty child. `command` is the program
/// only; `args` are argv[1..].
#[derive(Debug, Clone, Default)]
pub struct PtySpec {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Added to the inherited environment. Applied last, so it overrides
    /// both inherited variables and the TERM/COLORTERM defaults.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    /// Bytes the child reads from a pipe it inherits, instead of from its
    /// environment or a file (see [`Handoff`]).
    pub handoff: Option<Handoff>,
    /// Run the child as another account (Windows: through a relay at low
    /// integrity, see [`crate::run_as`]). Unix callers wrap the command with
    /// [`crate::run_as::sudo_argv`] instead; a spec carrying this there is
    /// refused rather than run as the current user.
    pub run_as: Option<crate::run_as::RunAs>,
}

/// The variable a child handed a [`Handoff`] finds the pipe's number in (a
/// descriptor on Unix, a handle value on Windows). The number is not a
/// secret; what the pipe carries is.
pub const HANDOFF_ENV: &str = "CHAPPA_LAUNCH_PIPE";

/// Secrets for one child, delivered over an anonymous pipe it alone
/// inherits: written in full and closed before the child starts, so the
/// child reads them and an end of file, and nothing else ever holds the
/// pipe. Unlike an environment variable, nothing else running as the same
/// user can read them from the child later. Never printed.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Handoff(pub Vec<u8>);

impl std::fmt::Debug for Handoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Handoff({} bytes)", self.0.len())
    }
}

/// The read end of a handoff pipe, ready to be inherited, and the number
/// the child is told.
struct HandoffPipe {
    reader: io::PipeReader,
    number: u64,
}

impl HandoffPipe {
    /// A pipe holding `bytes` (written and its write end closed), whose read
    /// end the next child may inherit.
    fn new(bytes: &[u8]) -> Result<HandoffPipe> {
        // The whole payload must fit the pipe's buffer, since nothing reads
        // it before the child starts; a handoff is a few hundred bytes.
        if bytes.len() > 4096 {
            return Err(io::Error::other("a handoff is limited to 4096 bytes"));
        }
        let (reader, mut writer) = io::pipe()?;
        writer.write_all(bytes)?;
        drop(writer);
        let number = inheritable(&reader)?;
        Ok(HandoffPipe { reader, number })
    }
}

/// Make the read end inheritable by the next child (only the child listed
/// it inherits it: portable-pty names it alone) and give its number.
#[cfg(windows)]
fn inheritable(reader: &io::PipeReader) -> Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    let raw = reader.as_raw_handle();
    // SAFETY: `raw` is the live handle `reader` owns.
    if unsafe { SetHandleInformation(raw as _, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(raw as usize as u64)
}

/// On Unix the descriptor stays close-on-exec here; portable-pty clears
/// the flag in the child alone, between fork and exec.
#[cfg(unix)]
fn inheritable(reader: &io::PipeReader) -> Result<u64> {
    use std::os::fd::AsRawFd;
    Ok(reader.as_raw_fd() as u64)
}

/// Process exit information observed from the pty child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitStatus {
    /// Exit code, or `None` when terminated by a signal.
    pub code: Option<i32>,
    pub success: bool,
}

impl ExitStatus {
    fn from_portable(status: portable_pty::ExitStatus) -> Self {
        let code = match status.signal() {
            Some(_) => None,
            None => Some(status.exit_code() as i32),
        };
        Self {
            code,
            success: status.success(),
        }
    }
}

/// A live pty child. Holds the master end, the child handle and a shared
/// writer; the reader is pre-cloned at spawn and surrendered once via
/// [`PtySession::take_reader`].
pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    reader: Option<Box<dyn Read + Send>>,
    /// The job the child was placed in before it ran (see
    /// [`crate::stop`]); `None` when that was refused or the child runs
    /// as another account (its relay keeps a job of its own).
    #[cfg(windows)]
    job: Option<Arc<crate::stop::job::Job>>,
    /// The child runs as another account.
    run_as: bool,
}

impl PtySession {
    /// Spawns a child into a fresh pty. Always injects TERM=xterm-256color
    /// and COLORTERM=truecolor; `spec.env` entries win over both those and
    /// the inherited environment. Fails loudly (Err carrying the OS
    /// message) rather than returning a half-open session.
    pub fn spawn(spec: &PtySpec) -> Result<Self> {
        if let Some(run_as) = &spec.run_as {
            return Self::spawn_as(spec, run_as);
        }
        // Every pty child goes through here, so this is the one place a
        // batch-file program is checked for arguments cmd.exe would parse.
        #[cfg(windows)]
        guard_batch_args(spec)?;

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: spec.rows,
                cols: spec.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(to_io_err)?;

        let mut cmd = CommandBuilder::new(&spec.command);
        cmd.args(&spec.args);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (key, value) in &spec.env {
            cmd.env(key, value);
        }
        if let Some(cwd) = &spec.cwd {
            cmd.cwd(cwd);
        }
        let handoff = match &spec.handoff {
            Some(h) => {
                let pipe = HandoffPipe::new(&h.0)?;
                cmd.inherit_handle(pipe.number);
                cmd.env(HANDOFF_ENV, pipe.number.to_string());
                Some(pipe)
            }
            None => None,
        };
        #[cfg(windows)]
        let_children_take_ctrl_c();
        #[cfg(windows)]
        let job = new_job();
        #[cfg(windows)]
        if let Some(job) = &job {
            cmd.assign_to_job(job.raw() as usize as u64);
        }

        let child = pair.slave.spawn_command(cmd).map_err(to_io_err)?;
        drop(pair.slave);
        // The child has its own copy now; this process keeps none.
        drop(handoff.map(|p| p.reader));
        #[cfg(windows)]
        let job = job.filter(|job| in_job(job, child.as_ref()));

        let reader = pair.master.try_clone_reader().map_err(to_io_err)?;
        let writer = pair.master.take_writer().map_err(to_io_err)?;

        Ok(Self {
            master: pair.master,
            child,
            writer: Arc::new(Mutex::new(writer)),
            reader: Some(reader),
            #[cfg(windows)]
            job,
            run_as: false,
        })
    }

    /// [`PtySession::spawn`] for a child that runs as another account.
    #[cfg(windows)]
    fn spawn_as(spec: &PtySpec, run_as: &crate::run_as::RunAs) -> Result<Self> {
        if spec.handoff.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a handoff cannot reach a child that runs as another account",
            ));
        }
        guard_batch_args(spec)?;
        let (master, child) = crate::run_as::spawn_relayed(spec, run_as)?;
        let reader = master.try_clone_reader().map_err(to_io_err)?;
        let writer = master.take_writer().map_err(to_io_err)?;
        Ok(Self {
            master,
            child,
            writer: Arc::new(Mutex::new(writer)),
            reader: Some(reader),
            job: None,
            run_as: true,
        })
    }

    #[cfg(not(windows))]
    fn spawn_as(_spec: &PtySpec, run_as: &crate::run_as::RunAs) -> Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "refusing to start a child as {} here: on this platform the caller wraps \
                 the command with sudo",
                run_as.account()
            ),
        ))
    }

    /// Blocking reader for the actor thread. Returns an error on a second
    /// call — the actor is the only consumer of the output stream.
    pub fn take_reader(&mut self) -> Result<Box<dyn Read + Send>> {
        self.reader
            .take()
            .ok_or_else(|| io::Error::other("pty reader already taken"))
    }

    /// A writer usable from any thread; all returned handles share the one
    /// pty writer behind a mutex. Dropping every handle closes the writer
    /// (EOF to the child on Windows).
    pub fn writer(&self) -> Result<Box<dyn Write + Send>> {
        Ok(Box::new(SharedWriter {
            inner: self.writer.clone(),
        }))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(to_io_err)
    }

    /// OS process id of the pty child, or `None` when the platform did not
    /// hand one back. The stats poller walks the child tree from this
    /// pid; nothing else in term-core reads it (the actor drives the child
    /// through the handle, never by pid).
    pub fn process_id(&self) -> Option<u32> {
        self.child.process_id()
    }

    /// Non-blocking: `Some(status)` once the child has exited.
    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        self.child
            .try_wait()
            .map(|s| s.map(ExitStatus::from_portable))
    }

    /// Blocks until the child exits. Use from a dedicated watcher thread.
    pub fn wait(&mut self) -> Result<ExitStatus> {
        self.child.wait().map(ExitStatus::from_portable)
    }

    /// Hard-kill the child (process tree on Windows via ConPTY; on unix the
    /// child is a session leader, so portable-pty's SIGHUP-then-SIGKILL
    /// takes the session down). Follow with `wait` to reap.
    pub fn kill(&mut self) -> Result<()> {
        self.child.kill()
    }

    /// Ctrl+C for whatever runs in the foreground, the way a person at the
    /// terminal would stop it. Unix: SIGINT to the pty's foreground process
    /// group, or to the child's own group (it leads its session) when the
    /// terminal names none. Windows: a Ctrl+C typed into the console, which
    /// the console turns into CTRL_C_EVENT for every program attached.
    pub fn interrupt(&mut self) {
        #[cfg(unix)]
        {
            let group =
                self.master
                    .process_group_leader()
                    .or_else(|| match self.child.try_wait() {
                        Ok(None) => self.child.process_id().and_then(|p| i32::try_from(p).ok()),
                        _ => None,
                    });
            if let Some(group) = group.filter(|g| *g > 1) {
                // SAFETY: kill(2) on a negative pid addresses exactly that
                // group, which the kernel just named as this pty's.
                unsafe { libc::kill(-group, libc::SIGINT) };
            }
        }
        #[cfg(windows)]
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.write_all(b"\x03");
            let _ = writer.flush();
        }
    }

    /// The job object holding the child and everything it starts.
    #[cfg(windows)]
    pub fn job(&self) -> Option<Arc<crate::stop::job::Job>> {
        self.job.clone()
    }

    /// The child runs as another account (it cannot be signalled from here).
    pub fn runs_as_another_account(&self) -> bool {
        self.run_as
    }
}

/// A child inherits from this process whether Ctrl+C is ignored, and a host
/// that ignores it (some launchers start their children that way) would
/// leave every program in a terminal deaf to the stop's interrupt. Turned
/// back on once, before the first child (the app itself runs without a
/// console, so nothing it does is stopped by it).
#[cfg(windows)]
fn let_children_take_ctrl_c() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: a null handler with FALSE only clears this process's
        // ignore-Ctrl+C flag.
        unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0) };
    });
}

/// A job for the next child, or `None` (logged) when none can be made: the
/// stop then falls back to a walk of the process tree.
#[cfg(windows)]
fn new_job() -> Option<Arc<crate::stop::job::Job>> {
    match crate::stop::job::Job::new() {
        Ok(job) => Some(Arc::new(job)),
        Err(e) => {
            log::warn!(
                "no job object for a new terminal ({e}); a stop will walk its process tree instead"
            );
            None
        }
    }
}

/// Whether the child really is in `job`: a job this app runs in may refuse
/// nested ones, and then the child runs outside it.
#[cfg(windows)]
fn in_job(job: &crate::stop::job::Job, child: &(dyn Child + Send + Sync)) -> bool {
    let held = child
        .as_raw_handle()
        .is_some_and(|handle| job.holds(handle as _));
    if !held {
        log::warn!(
            "a new terminal's child is not in its job; a stop will walk its process tree instead"
        );
    }
    held
}

impl Drop for PtySession {
    fn drop(&mut self) {
        // Already exited and reaped: nothing to do.
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        // Kill the child, then wait to reap it so no zombie is left behind.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A `Write` handle that shares the pty writer across threads.
struct SharedWriter {
    inner: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.lock().unwrap().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.lock().unwrap().flush()
    }
}

// --- Batch-file argument guard -------------------------------------------
//
// CreateProcess runs a `.cmd`/`.bat` program as `cmd.exe /c <command line>`,
// so cmd.exe re-parses the whole line with its own rules. portable-pty
// quotes each argument for the C runtime (`\"` inside double quotes), which
// cmd.exe does not understand: an argument like `x"&calc&"` closes the
// quotes as far as cmd.exe is concerned and the `&` starts a second
// command. Agent programs are commonly npm `.cmd` shims and their extra
// arguments are user-configurable, so any argument cmd.exe could interpret
// is refused before the spawn rather than escaped by guesswork, the same
// stance Rust's std takes for arguments it cannot pass to a batch file.

/// Whether `path` names a batch script that Windows would run through
/// cmd.exe. Trailing dots and spaces are ignored because Windows strips
/// them when opening the file, so `run.cmd.` still runs `run.cmd`.
pub fn is_batch_file(path: &std::path::Path) -> bool {
    let name = path.to_string_lossy();
    let name = name.trim_end_matches(['.', ' ']);
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

/// The first character in `arg` that cmd.exe would treat as syntax when
/// the argument reaches it on a batch file's command line, or `None` when
/// the argument passes through literally.
///
/// Refused:
/// - `"`: portable-pty escapes it as `\"`, which cmd.exe reads as a quote
///   toggle, exposing everything after it to command parsing.
/// - `&` `|` `<` `>`: command chaining, pipes and redirection.
/// - `^`: cmd.exe's escape character; it would alter what follows.
/// - `%`: variable expansion, which happens even inside double quotes.
/// - `!`: delayed expansion, likewise active inside quotes when enabled.
/// - CR, LF and every other ASCII control character except tab: a line
///   break ends the command line early and the rest is undefined for cmd.
///
/// Allowed: everything else, including spaces (portable-pty wraps the
/// argument in double quotes, which cmd.exe honours once `"` itself is
/// excluded), `( )`, `, ; =`, `*`, `?`, `:`, `/`, `\` and non-ASCII text.
/// Bare parentheses can at worst cause a syntax error inside a script's
/// parenthesised block; starting another command still needs one of the
/// refused characters, and refusing them would block common arguments such
/// as tool-permission patterns like `Bash(git:*)`.
pub fn batch_unsafe_char(arg: &str) -> Option<char> {
    arg.chars().find(|&c| {
        matches!(c, '"' | '&' | '|' | '<' | '>' | '^' | '%' | '!')
            || (c.is_ascii_control() && c != '\t')
    })
}

/// Checks every argument of a batch-file spawn; returns an `InvalidInput`
/// error naming the first offending argument (1-based, counting after the
/// program) and character.
pub fn check_batch_args(program: &std::path::Path, args: &[String]) -> Result<()> {
    for (index, arg) in args.iter().enumerate() {
        if let Some(c) = batch_unsafe_char(arg) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to run batch file `{}`: argument {} contains {:?}, which \
                     cmd.exe would interpret instead of passing through; batch files \
                     cannot receive it safely",
                    program.display(),
                    index + 1,
                    c
                ),
            ));
        }
    }
    Ok(())
}

/// Resolves `exe` the way portable-pty does on Windows, so the guard sees
/// the same file CreateProcess will launch: each PATH directory is tried
/// with the name as given, then with each PATHEXT extension *replacing*
/// any extension the name had. A name found nowhere is used as-is (an
/// absolute path joins to itself, so it is found in the first directory
/// when it exists). Unlike CreateProcess's own search, a bare name never
/// gains `.cmd`/`.bat` outside PATH, so as-is is the right answer.
#[cfg(windows)]
fn resolve_program(
    exe: &std::ffi::OsStr,
    path: Option<&std::ffi::OsStr>,
    pathext: Option<&std::ffi::OsStr>,
) -> PathBuf {
    if let Some(path) = path {
        let extensions = pathext.unwrap_or(std::ffi::OsStr::new(".EXE"));
        for dir in std::env::split_paths(path) {
            let candidate = dir.join(exe);
            if candidate.exists() {
                return candidate;
            }
            for ext in std::env::split_paths(extensions) {
                let Some(ext) = ext.to_str().and_then(|e| e.strip_prefix('.')) else {
                    continue;
                };
                let candidate = dir.join(exe).with_extension(ext);
                if candidate.exists() {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from(exe)
}

/// The value of `key` the child would see: the last matching `spec.env`
/// entry (Windows variable names are case-insensitive), else the
/// inherited one.
#[cfg(windows)]
fn effective_env(spec: &PtySpec, key: &str) -> Option<std::ffi::OsString> {
    spec.env
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| std::ffi::OsString::from(v))
        .or_else(|| std::env::var_os(key))
}

#[cfg(windows)]
fn guard_batch_args(spec: &PtySpec) -> Result<()> {
    let path = effective_env(spec, "PATH");
    let pathext = effective_env(spec, "PATHEXT");
    let program = resolve_program(
        std::ffi::OsStr::new(&spec.command),
        path.as_deref(),
        pathext.as_deref(),
    );
    if is_batch_file(&program) {
        check_batch_args(&program, &spec.args)?;
    }
    Ok(())
}

/// portable-pty reports errors as anyhow; carry the message (including any
/// underlying OS error text) into a plain io::Error. This stays generic so
/// the crate never has to depend on anyhow directly.
fn to_io_err<E: std::fmt::Display>(err: E) -> io::Error {
    io::Error::other(format!("{err:#}"))
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn batch_extensions_are_recognised_case_insensitively() {
        for name in [
            "claude.cmd",
            "C:\\tools\\gemini.CMD",
            "build.bat",
            "x.Bat",
            "run.cmd.",
            "run.bat . ",
        ] {
            assert!(is_batch_file(Path::new(name)), "{name}");
        }
        for name in [
            "claude",
            "claude.exe",
            "cmd.exe",
            "script.ps1",
            "a.cmdx",
            "batch",
            "x.bat.exe",
        ] {
            assert!(!is_batch_file(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn plain_arguments_pass() {
        for arg in [
            "",
            "--model",
            "hello world",
            "--flag=a:b/c\\d.e",
            "x,y;z",
            "Bash(git log:*)",
            "tab\there",
            "naïve ünïcode",
            "*.rs",
        ] {
            assert_eq!(batch_unsafe_char(arg), None, "{arg:?}");
        }
    }

    #[test]
    fn cmd_metacharacters_are_refused() {
        for (arg, bad) in [
            ("x\"&calc&\"", '"'),
            ("a&b", '&'),
            ("a|b", '|'),
            ("a<b", '<'),
            ("a>b", '>'),
            ("a^b", '^'),
            ("%PATH%", '%'),
            ("!x!", '!'),
            ("line\rbreak", '\r'),
            ("line\nbreak", '\n'),
            ("bell\x07", '\x07'),
        ] {
            assert_eq!(batch_unsafe_char(arg), Some(bad), "{arg:?}");
        }
    }

    #[test]
    fn error_names_the_argument_index() {
        let args = vec![
            "--ok".to_string(),
            "fine too".to_string(),
            "x&y".to_string(),
        ];
        let err = check_batch_args(Path::new("tool.cmd"), &args).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let msg = err.to_string();
        assert!(msg.contains("argument 3"), "{msg}");
        assert!(msg.contains("'&'"), "{msg}");
        assert!(check_batch_args(Path::new("tool.cmd"), &args[..2]).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn resolution_follows_path_and_pathext() {
        let dir = std::env::temp_dir().join(format!(
            "term-core-resolve-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("shim.cmd"), "").unwrap();
        let path = std::env::join_paths([dir.as_path()]).unwrap();
        let pathext = std::ffi::OsStr::new(".COM;.EXE;.BAT;.CMD");

        let found = resolve_program("shim".as_ref(), Some(&path), Some(pathext));
        // PATHEXT supplies the extension's case: `shim.CMD`, same file.
        assert_eq!(found, dir.join("shim.CMD"));
        assert!(found.exists());
        assert!(is_batch_file(&found));

        let missing = resolve_program("nothing-here".as_ref(), Some(&path), Some(pathext));
        assert_eq!(missing, PathBuf::from("nothing-here"));
        assert!(!is_batch_file(&missing));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
