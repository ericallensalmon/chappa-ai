//! Running a pty child as another local account.
//!
//! The app (running as the person) keeps the terminal: it owns the output
//! stream, the input and the row. Only the child process runs as the other
//! account, so that account's limits (what it may read, which groups it is
//! in) are what the agent gets.
//!
//! - **Unix**: the caller wraps the command with [`sudo_argv`] (a sudoers
//!   rule lets the person start exactly the agent CLI as that account
//!   without a password; `-n` makes sudo fail instead of prompting). The pty
//!   is the person's as usual. [`PtySpec::run_as`](crate::pty::PtySpec) is
//!   refused there, so nothing silently runs as the person instead.
//! - **Windows**: a process for another account can be started without
//!   administrator rights only through the secondary logon service
//!   (`CreateProcessWithLogonW`), and that call takes no attribute list, so
//!   it cannot attach the child to a pseudoconsole. The app therefore starts
//!   a small relay as the account (its own executable given [`RELAY_ARG`]),
//!   wired to two anonymous pipes. The relay first lowers its own token to
//!   low integrity, then opens a pseudoconsole and starts the CLI in it:
//!   the CLI and everything it starts inherit the low label, so Windows
//!   refuses their input, messages and hooks into the person's windows
//!   (which run at medium integrity) even though both accounts share the
//!   desktop. The pipes carry [`Frame`]s in (start, input, resize) and the
//!   pseudoconsole's output stream out, unframed.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The argument that makes the app's executable act as the relay.
pub const RELAY_ARG: &str = "--pty-relay";

/// A password. Never printed, and overwritten when dropped.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(text: String) -> Self {
        Secret(text)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: zero bytes are valid UTF-8, and the string is not used
        // after this.
        for b in unsafe { self.0.as_mut_vec() }.iter_mut() {
            // SAFETY: `b` is a valid, exclusively borrowed byte; the
            // volatile write keeps the compiler from dropping it as dead.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
    }
}

/// Who the relay process runs as.
#[derive(Clone, Debug)]
pub enum Logon {
    /// A local (or `DOMAIN\name`) account, logged on with its password.
    Account { account: String, password: Secret },
    /// The current user. Exercises the relay, its pipes and the lowered
    /// integrity without a second account (tests).
    CurrentUser,
}

/// How to start a pty child as another account (Windows; see the module
/// docs).
#[derive(Clone, Debug)]
pub struct RunAs {
    pub logon: Logon,
    /// The relay program, run as the account. The account must be able to
    /// read and run it.
    pub relay: PathBuf,
    /// Its arguments ([`RELAY_ARG`] for the app's own executable).
    pub relay_args: Vec<String>,
    /// Added to the relay's own environment. Only honoured for
    /// [`Logon::CurrentUser`]; an account's relay starts from that
    /// account's own environment.
    pub relay_env: Vec<(String, String)>,
}

impl RunAs {
    /// The account the child runs as, for messages.
    pub fn account(&self) -> &str {
        match &self.logon {
            Logon::Account { account, .. } => account,
            Logon::CurrentUser => "the current user",
        }
    }
}

/// Whether `name` may be passed to sudo as an environment variable name.
fn env_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The command line that starts `program args…` as `account` through
/// sudo: never prompting (`-n`: a missing rule fails instead), with the
/// account's own home (`-H`), and keeping only the named variables of the
/// caller's environment (sudo resets the rest). `program` must be the
/// absolute path the sudoers rule names. A name that is not a plain
/// variable name is left out.
pub fn sudo_argv(
    sudo: &str,
    account: &str,
    program: &str,
    args: &[String],
    keep_env: &[String],
) -> (String, Vec<String>) {
    let mut names: Vec<&str> = keep_env
        .iter()
        .map(String::as_str)
        .filter(|n| env_name_ok(n))
        .collect();
    names.sort_unstable();
    names.dedup();
    let mut argv = vec![
        "-n".to_owned(),
        "-u".to_owned(),
        account.to_owned(),
        "-H".to_owned(),
    ];
    if !names.is_empty() {
        argv.push(format!("--preserve-env={}", names.join(",")));
    }
    argv.push("--".to_owned());
    argv.push(program.to_owned());
    argv.extend(args.iter().cloned());
    (sudo.to_owned(), argv)
}

// ---- the relay's wire format ------------------------------------------------

/// What the relay is asked to start.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
}

impl std::fmt::Debug for Start {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Values may hold the agent's token; names are enough to debug.
        f.debug_struct("Start")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &self.env.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .finish()
    }
}

/// One message from the app to the relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Start(Start),
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

const KIND_START: u8 = 1;
const KIND_INPUT: u8 = 2;
const KIND_RESIZE: u8 = 3;
/// No frame is larger; a header claiming more is a broken stream.
pub const MAX_FRAME: usize = 1 << 20;

impl Frame {
    /// The frame as bytes: kind, little-endian payload length, payload.
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let (kind, payload) = match self {
            Frame::Start(start) => (
                KIND_START,
                serde_json::to_vec(start).map_err(io::Error::other)?,
            ),
            Frame::Input(bytes) => (KIND_INPUT, bytes.clone()),
            Frame::Resize { cols, rows } => {
                let mut p = cols.to_le_bytes().to_vec();
                p.extend_from_slice(&rows.to_le_bytes());
                (KIND_RESIZE, p)
            }
        };
        if payload.len() > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a relay frame is limited to 1 MiB",
            ));
        }
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(kind);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// The next frame from `r`; `None` at a clean end of stream (between
    /// frames). A truncated or unknown frame is an error.
    pub fn read_from(r: &mut impl Read) -> io::Result<Option<Frame>> {
        let mut head = [0u8; 5];
        let mut got = 0;
        while got < head.len() {
            match r.read(&mut head[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if len > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "relay frame too large",
            ));
        }
        let mut payload = vec![0u8; len];
        r.read_exact(&mut payload)?;
        match head[0] {
            KIND_START => serde_json::from_slice(&payload)
                .map(|s| Some(Frame::Start(s)))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            KIND_INPUT => Ok(Some(Frame::Input(payload))),
            KIND_RESIZE if len == 4 => Ok(Some(Frame::Resize {
                cols: u16::from_le_bytes([payload[0], payload[1]]),
                rows: u16::from_le_bytes([payload[2], payload[3]]),
            })),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown relay frame",
            )),
        }
    }

    /// Write this frame to `w` in one call, so frames from several threads
    /// sharing a locked writer never interleave.
    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(&self.encode()?)?;
        w.flush()
    }
}

/// The relay's entry point: the app's `main` calls this when started with
/// [`RELAY_ARG`] and exits with what it returns.
pub fn relay_main() -> i32 {
    #[cfg(windows)]
    {
        win::relay_main()
    }
    #[cfg(not(windows))]
    {
        eprintln!("the pty relay runs on Windows only");
        2
    }
}

#[cfg(windows)]
pub use win::{current_integrity_rid, spawn_relayed, LOW_INTEGRITY_RID};

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::OsStr;
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::sync::{Arc, Mutex};

    use portable_pty::{Child, ChildKiller, ExitStatus, MasterPty, PtySize};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, GetLengthSid, GetSidSubAuthority, GetSidSubAuthorityCount,
        GetTokenInformation, SetTokenInformation, TokenIntegrityLevel, WinLowLabelSid,
        SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, CreateProcessWithLogonW, GetCurrentProcess, GetExitCodeProcess,
        OpenProcessToken, TerminateProcess, WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT,
        LOGON_WITH_PROFILE, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES,
        STARTUPINFOW,
    };

    use crate::pty::{PtySession, PtySpec};

    /// The relative id of the low mandatory level (`S-1-16-4096`).
    pub const LOW_INTEGRITY_RID: u32 = 0x1000;
    const SE_GROUP_INTEGRITY: u32 = 0x20;
    const STILL_ACTIVE: u32 = 259;
    const SW_HIDE: u16 = 0;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn last_error(what: &str) -> io::Error {
        let err = io::Error::last_os_error();
        io::Error::new(err.kind(), format!("{what}: {err}"))
    }

    /// The integrity level (its relative id) of this process's token.
    pub fn current_integrity_rid() -> io::Result<u32> {
        // SAFETY: plain token queries into buffers sized by the first call.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(last_error("OpenProcessToken"));
            }
            let token = OwnedHandle::from_raw_handle(token as RawHandle);
            let mut len = 0u32;
            GetTokenInformation(
                token.as_raw_handle() as HANDLE,
                TokenIntegrityLevel,
                std::ptr::null_mut(),
                0,
                &mut len,
            );
            let mut buf = vec![0u8; len as usize];
            if GetTokenInformation(
                token.as_raw_handle() as HANDLE,
                TokenIntegrityLevel,
                buf.as_mut_ptr().cast(),
                len,
                &mut len,
            ) == 0
            {
                return Err(last_error("GetTokenInformation"));
            }
            let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let count = *GetSidSubAuthorityCount(label.Label.Sid);
            Ok(*GetSidSubAuthority(label.Label.Sid, (count - 1) as u32))
        }
    }

    /// Lower this process's own token to low integrity. Everything it
    /// starts afterwards inherits the label and cannot raise it.
    fn lower_own_integrity() -> io::Result<()> {
        // SAFETY: the SID buffer is sized by SECURITY_MAX_SID_SIZE and
        // outlives the SetTokenInformation call that reads it.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_DEFAULT | TOKEN_QUERY,
                &mut token,
            ) == 0
            {
                return Err(last_error("OpenProcessToken"));
            }
            let token = OwnedHandle::from_raw_handle(token as RawHandle);
            let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
            let mut size = sid.len() as u32;
            if CreateWellKnownSid(
                WinLowLabelSid,
                std::ptr::null_mut(),
                sid.as_mut_ptr().cast(),
                &mut size,
            ) == 0
            {
                return Err(last_error("CreateWellKnownSid"));
            }
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: sid.as_mut_ptr().cast(),
                    Attributes: SE_GROUP_INTEGRITY,
                },
            };
            let len = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32
                + GetLengthSid(sid.as_mut_ptr().cast());
            if SetTokenInformation(
                token.as_raw_handle() as HANDLE,
                TokenIntegrityLevel,
                (&label as *const TOKEN_MANDATORY_LABEL).cast(),
                len,
            ) == 0
            {
                return Err(last_error("SetTokenInformation(integrity)"));
            }
        }
        match current_integrity_rid()? {
            rid if rid <= LOW_INTEGRITY_RID => Ok(()),
            rid => Err(io::Error::other(format!(
                "the relay's integrity level is still {rid:#x} after lowering it"
            ))),
        }
    }

    /// Put this process (and so everything it starts later) in a job that
    /// is killed when its last handle closes: when the relay ends, however
    /// it ends, nothing it started outlives it.
    fn join_kill_on_close_job() -> io::Result<()> {
        // SAFETY: the job handle is deliberately leaked: it must stay open
        // for this process's lifetime.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(last_error("CreateJobObjectW"));
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                return Err(last_error("SetInformationJobObject"));
            }
            if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
                return Err(last_error("AssignProcessToJobObject"));
            }
        }
        Ok(())
    }

    fn std_file(which: u32) -> io::Result<File> {
        // SAFETY: the std handle is this process's own; the File takes it
        // over (the relay never uses the std handle any other way).
        unsafe {
            let h = GetStdHandle(which);
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                return Err(io::Error::other("the relay was started without its pipes"));
            }
            Ok(File::from_raw_handle(h as RawHandle))
        }
    }

    /// The relay: lower integrity, join the job, read the start frame,
    /// run the program in a pseudoconsole, pump both ways, exit with its
    /// code.
    pub fn relay_main() -> i32 {
        let mut out = match std_file(STD_OUTPUT_HANDLE) {
            Ok(f) => f,
            Err(_) => return 3,
        };
        let fail = |out: &mut File, why: String| {
            let _ = write!(
                out,
                "\r\nthe agent could not start as its account: {why}\r\n"
            );
            let _ = out.flush();
            3
        };
        // Lowered before anything else runs, so no code the relay starts
        // ever holds the account's medium-integrity token.
        if let Err(e) = lower_own_integrity() {
            return fail(&mut out, e.to_string());
        }
        if let Err(e) = join_kill_on_close_job() {
            return fail(&mut out, e.to_string());
        }
        let mut input = match std_file(STD_INPUT_HANDLE) {
            Ok(f) => f,
            Err(e) => return fail(&mut out, e.to_string()),
        };
        let start = match Frame::read_from(&mut input) {
            Ok(Some(Frame::Start(s))) => s,
            Ok(_) => return fail(&mut out, "no start message".into()),
            Err(e) => return fail(&mut out, e.to_string()),
        };
        let spec = PtySpec {
            command: start.program,
            args: start.args,
            cwd: start.cwd,
            env: start.env,
            cols: start.cols.max(1),
            rows: start.rows.max(1),
            handoff: None,
            run_as: None,
        };
        let mut session = match PtySession::spawn(&spec) {
            Ok(s) => s,
            Err(e) => return fail(&mut out, e.to_string()),
        };
        let reader = session.take_reader();
        let pump_out = std::thread::spawn(move || {
            let Ok(mut reader) = reader else { return };
            let mut buf = [0u8; 16 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = out.flush();
        });
        let mut writer = match session.writer() {
            Ok(w) => w,
            Err(_) => return 3,
        };
        let session = Arc::new(Mutex::new(Some(session)));
        let for_input = session.clone();
        std::thread::spawn(move || {
            loop {
                match Frame::read_from(&mut input) {
                    Ok(Some(Frame::Input(bytes))) => {
                        if writer
                            .write_all(&bytes)
                            .and_then(|_| writer.flush())
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(Some(Frame::Resize { cols, rows })) => {
                        if let Some(s) = for_input.lock().ok().as_deref().and_then(Option::as_ref) {
                            let _ = s.resize(cols.max(1), rows.max(1));
                        }
                    }
                    Ok(Some(Frame::Start(_))) => {}
                    // The app closed its end or sent garbage: the run is
                    // over, take the program down with it.
                    Ok(None) | Err(_) => {
                        if let Some(s) = for_input
                            .lock()
                            .ok()
                            .as_deref_mut()
                            .and_then(Option::as_mut)
                        {
                            let _ = s.kill();
                        }
                        break;
                    }
                }
            }
        });
        let code = loop {
            let done = session
                .lock()
                .ok()
                .and_then(|mut s| s.as_mut().and_then(|s| s.try_wait().ok().flatten()));
            if let Some(status) = done {
                break status.code.unwrap_or(1);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // Closing the pseudoconsole flushes its last output and ends the
        // output stream. The input thread shares the session, so it is
        // taken out rather than left to the last reference.
        let taken = session.lock().ok().and_then(|mut s| s.take());
        drop(taken);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = pump_out.join();
            let _ = done_tx.send(());
        });
        let _ = done_rx.recv_timeout(std::time::Duration::from_secs(5));
        code
    }

    // ---- the app's side --------------------------------------------------------

    /// One end of an anonymous pipe pair.
    fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
        let mut read: HANDLE = std::ptr::null_mut();
        let mut write: HANDLE = std::ptr::null_mut();
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 0,
        };
        // SAFETY: out-pointers to locals; both handles are owned below.
        unsafe {
            if CreatePipe(&mut read, &mut write, &attrs, 0) == 0 {
                return Err(last_error("CreatePipe"));
            }
            Ok((
                OwnedHandle::from_raw_handle(read as RawHandle),
                OwnedHandle::from_raw_handle(write as RawHandle),
            ))
        }
    }

    fn set_inherit(h: &OwnedHandle) -> io::Result<()> {
        // SAFETY: `h` is a live handle this process owns.
        if unsafe {
            SetHandleInformation(
                h.as_raw_handle() as HANDLE,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        } == 0
        {
            return Err(last_error("SetHandleInformation"));
        }
        Ok(())
    }

    /// `program args…` as one command line, quoted for the C runtime.
    fn command_line(program: &OsStr, args: &[String]) -> Vec<u16> {
        fn quote(arg: &str, out: &mut String) {
            if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
                out.push_str(arg);
                return;
            }
            out.push('"');
            let mut backslashes = 0;
            for c in arg.chars() {
                match c {
                    '\\' => backslashes += 1,
                    '"' => {
                        out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                        out.push('"');
                        backslashes = 0;
                    }
                    other => {
                        out.extend(std::iter::repeat_n('\\', backslashes));
                        out.push(other);
                        backslashes = 0;
                    }
                }
            }
            out.extend(std::iter::repeat_n('\\', backslashes * 2));
            out.push('"');
        }
        let mut line = String::new();
        quote(&program.to_string_lossy(), &mut line);
        for a in args {
            line.push(' ');
            quote(a, &mut line);
        }
        wide(OsStr::new(&line))
    }

    /// A Unicode environment block: the current environment plus `extra`.
    fn environment_block(extra: &[(String, String)]) -> Vec<u16> {
        let mut vars: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| !extra.iter().any(|(e, _)| e.eq_ignore_ascii_case(k)))
            .collect();
        vars.extend(extra.iter().cloned());
        let mut block = Vec::new();
        for (k, v) in vars {
            block.extend(OsStr::new(&format!("{k}={v}")).encode_wide());
            block.push(0);
        }
        block.push(0);
        block
    }

    /// Start `spec` as `run_as` through the relay. The pieces a
    /// [`PtySession`] holds: the relay's pipes as the pty master, the relay
    /// process as the child.
    pub fn spawn_relayed(
        spec: &PtySpec,
        run_as: &RunAs,
    ) -> io::Result<(Box<dyn MasterPty + Send>, Box<dyn Child + Send + Sync>)> {
        let (in_read, in_write) = pipe()?;
        let (out_read, out_write) = pipe()?;
        // Only the relay's ends are inheritable; the secondary logon
        // service duplicates the standard handles into the new process.
        set_inherit(&in_read)?;
        set_inherit(&out_write)?;

        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
        si.wShowWindow = SW_HIDE;
        si.hStdInput = in_read.as_raw_handle() as HANDLE;
        si.hStdOutput = out_write.as_raw_handle() as HANDLE;
        si.hStdError = out_write.as_raw_handle() as HANDLE;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let app = wide(run_as.relay.as_os_str());
        let mut cmdline = command_line(run_as.relay.as_os_str(), &run_as.relay_args);
        // The relay starts in the system folder, which every account can
        // open; it changes to the program's folder itself.
        let sysdir = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32"));
        let cwd = wide(sysdir.as_os_str());

        // SAFETY: every pointer is to a NUL-terminated local buffer that
        // outlives the call; the handles in `si` are live.
        let ok = unsafe {
            match &run_as.logon {
                Logon::Account { account, password } => {
                    let (user, domain) = split_account(account);
                    let user = wide(OsStr::new(&user));
                    let domain = domain.map(|d| wide(OsStr::new(&d)));
                    let mut pass = wide(OsStr::new(password.expose()));
                    let ok = CreateProcessWithLogonW(
                        user.as_ptr(),
                        domain.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
                        pass.as_ptr(),
                        LOGON_WITH_PROFILE,
                        app.as_ptr(),
                        cmdline.as_mut_ptr(),
                        CREATE_UNICODE_ENVIRONMENT,
                        // The account's own environment, from its profile.
                        std::ptr::null(),
                        cwd.as_ptr(),
                        &si,
                        &mut pi,
                    );
                    for c in pass.iter_mut() {
                        std::ptr::write_volatile(c, 0);
                    }
                    ok
                }
                Logon::CurrentUser => {
                    let env = environment_block(&run_as.relay_env);
                    CreateProcessW(
                        app.as_ptr(),
                        cmdline.as_mut_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1,
                        CREATE_UNICODE_ENVIRONMENT,
                        env.as_ptr().cast(),
                        cwd.as_ptr(),
                        &si,
                        &mut pi,
                    )
                }
            }
        };
        if ok == 0 {
            return Err(last_error(&format!(
                "starting the relay as {}",
                run_as.account()
            )));
        }
        // SAFETY: both handles were just returned to this process.
        let (proc, pid) = unsafe {
            CloseHandle(pi.hThread);
            (
                OwnedHandle::from_raw_handle(pi.hProcess as RawHandle),
                pi.dwProcessId,
            )
        };
        drop(in_read);
        drop(out_write);
        let child = RelayChild {
            proc: Arc::new(proc),
            pid,
        };
        let writer = Arc::new(Mutex::new(File::from(in_write)));
        let mut env = vec![
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("COLORTERM".to_owned(), "truecolor".to_owned()),
        ];
        env.extend(spec.env.iter().cloned());
        let start = Frame::Start(Start {
            program: spec.command.clone(),
            args: spec.args.clone(),
            cwd: spec.cwd.clone(),
            env,
            cols: spec.cols,
            rows: spec.rows,
        });
        if let Err(e) = start.write_to(&mut *writer.lock().unwrap()) {
            let _ = child.terminate();
            return Err(io::Error::new(
                e.kind(),
                format!(
                    "the relay for {} did not take its start: {e}",
                    run_as.account()
                ),
            ));
        }
        let master = RelayMaster {
            writer,
            reader: File::from(out_read),
            size: Mutex::new(PtySize {
                rows: spec.rows,
                cols: spec.cols,
                pixel_width: 0,
                pixel_height: 0,
            }),
            taken: Mutex::new(false),
        };
        Ok((Box::new(master), Box::new(child)))
    }

    /// `DOMAIN\name` → (`name`, `DOMAIN`); `name@domain` → as is with no
    /// domain (a UPN); a bare name is a local account (`.`).
    pub(crate) fn split_account(account: &str) -> (String, Option<String>) {
        if let Some((domain, user)) = account.split_once('\\') {
            (user.to_owned(), Some(domain.to_owned()))
        } else if account.contains('@') {
            (account.to_owned(), None)
        } else {
            (account.to_owned(), Some(".".to_owned()))
        }
    }

    /// The relay's pipes, seen as a pty master.
    struct RelayMaster {
        writer: Arc<Mutex<File>>,
        reader: File,
        size: Mutex<PtySize>,
        taken: Mutex<bool>,
    }

    impl MasterPty for RelayMaster {
        fn resize(&self, size: PtySize) -> anyhow::Result<()> {
            *self.size.lock().unwrap() = size;
            Frame::Resize {
                cols: size.cols,
                rows: size.rows,
            }
            .write_to(&mut *self.writer.lock().unwrap())
            .map_err(Into::into)
        }

        fn get_size(&self) -> anyhow::Result<PtySize> {
            Ok(*self.size.lock().unwrap())
        }

        fn try_clone_reader(&self) -> anyhow::Result<Box<dyn Read + Send>> {
            Ok(Box::new(self.reader.try_clone()?))
        }

        fn take_writer(&self) -> anyhow::Result<Box<dyn Write + Send>> {
            let mut taken = self.taken.lock().unwrap();
            if *taken {
                return Err(io::Error::other("the relay writer was already taken").into());
            }
            *taken = true;
            Ok(Box::new(RelayWriter {
                inner: self.writer.clone(),
            }))
        }
    }

    /// Input for the program: every write becomes one input frame.
    struct RelayWriter {
        inner: Arc<Mutex<File>>,
    }

    impl Write for RelayWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = buf.len().min(64 * 1024);
            Frame::Input(buf[..n].to_vec()).write_to(&mut *self.inner.lock().unwrap())?;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The relay process: its exit code is the program's.
    #[derive(Debug, Clone)]
    struct RelayChild {
        proc: Arc<OwnedHandle>,
        pid: u32,
    }

    impl RelayChild {
        fn handle(&self) -> HANDLE {
            self.proc.as_raw_handle() as HANDLE
        }

        fn exit_code(&self) -> Option<u32> {
            let mut code = 0u32;
            // SAFETY: a live process handle and an out-pointer to a local.
            if unsafe { GetExitCodeProcess(self.handle(), &mut code) } == 0 || code == STILL_ACTIVE
            {
                None
            } else {
                Some(code)
            }
        }

        /// Ending the relay ends the program: its job is killed with it.
        fn terminate(&self) -> io::Result<()> {
            // SAFETY: a live process handle.
            if unsafe { TerminateProcess(self.handle(), 1) } == 0 {
                // Already gone is fine.
                if self.exit_code().is_some() {
                    return Ok(());
                }
                return Err(last_error("TerminateProcess"));
            }
            Ok(())
        }
    }

    impl ChildKiller for RelayChild {
        fn kill(&mut self) -> io::Result<()> {
            self.terminate()
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(self.clone())
        }
    }

    impl Child for RelayChild {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            Ok(self.exit_code().map(ExitStatus::with_exit_code))
        }

        fn wait(&mut self) -> io::Result<ExitStatus> {
            // SAFETY: a live process handle.
            if unsafe { WaitForSingleObject(self.handle(), u32::MAX) } != WAIT_OBJECT_0 {
                // SAFETY: reads this thread's last error.
                let code = unsafe { GetLastError() };
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            Ok(ExitStatus::with_exit_code(self.exit_code().unwrap_or(1)))
        }

        fn process_id(&self) -> Option<u32> {
            Some(self.pid)
        }

        fn as_raw_handle(&self) -> Option<RawHandle> {
            Some(self.proc.as_raw_handle())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_a_broken_stream_is_an_error() {
        let start = Frame::Start(Start {
            program: "claude".into(),
            args: vec!["--x".into(), "two words".into()],
            cwd: Some(PathBuf::from("/w")),
            env: vec![("A".into(), "1".into())],
            cols: 120,
            rows: 40,
        });
        let frames = vec![
            start,
            Frame::Input(b"hi\r".to_vec()),
            Frame::Resize { cols: 80, rows: 24 },
            Frame::Input(Vec::new()),
        ];
        let mut bytes = Vec::new();
        for f in &frames {
            bytes.extend(f.encode().unwrap());
        }
        let mut r = &bytes[..];
        for f in &frames {
            assert_eq!(Frame::read_from(&mut r).unwrap().as_ref(), Some(f));
        }
        assert_eq!(Frame::read_from(&mut r).unwrap(), None);
        // Cut mid-frame, an unknown kind, an oversized length.
        assert!(Frame::read_from(&mut &bytes[..3]).is_err());
        assert!(Frame::read_from(&mut &[9u8, 0, 0, 0, 0][..]).is_err());
        assert!(Frame::read_from(&mut &[2u8, 255, 255, 255, 255][..]).is_err());
    }

    #[test]
    fn a_start_message_never_prints_environment_values() {
        let s = Start {
            program: "p".into(),
            args: vec![],
            cwd: None,
            env: vec![("CHAPPA_AI_CONTROL_TOKEN".into(), "tok-secret-1".into())],
            cols: 1,
            rows: 1,
        };
        let shown = format!("{s:?}");
        assert!(shown.contains("CHAPPA_AI_CONTROL_TOKEN") && !shown.contains("tok-secret-1"));
        let secret = Secret::new("hunter2".into());
        assert!(!format!("{secret:?}").contains("hunter2"));
    }

    #[test]
    fn sudo_keeps_only_named_variables_never_their_values_and_never_prompts() {
        let (cmd, argv) = sudo_argv(
            "/usr/bin/sudo",
            "agent1",
            "/usr/bin/claude",
            &["--model".into(), "x y".into()],
            &[
                "CHAPPA_AI_CONTROL_TOKEN".into(),
                "TERM".into(),
                "TERM".into(),
                "BAD NAME".into(),
                "X=1".into(),
            ],
        );
        assert_eq!(cmd, "/usr/bin/sudo");
        assert_eq!(
            argv,
            [
                "-n",
                "-u",
                "agent1",
                "-H",
                "--preserve-env=CHAPPA_AI_CONTROL_TOKEN,TERM",
                "--",
                "/usr/bin/claude",
                "--model",
                "x y",
            ]
        );
        // Nothing to keep: no preserve option at all (sudo's reset
        // environment), and the program still follows `--`.
        let (_, bare) = sudo_argv("sudo", "agent1", "/bin/p", &[], &[]);
        assert_eq!(bare, ["-n", "-u", "agent1", "-H", "--", "/bin/p"]);
    }
}
