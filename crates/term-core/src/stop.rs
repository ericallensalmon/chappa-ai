//! Stopping a pty child and everything it started, giving programs a chance
//! to clean up first.
//!
//! A program asked to stop gets an interrupt (Ctrl+C) first, the way a
//! person at the terminal would stop it, so a dev server can remove its lock
//! files and finish writing its caches. What is still running a second later
//! is asked to terminate, then hung up on, and at the end of the grace
//! period killed. The stop ends as soon as nothing is left.
//!
//! - **Unix**: the interrupt goes to the pty's foreground process group (the
//!   group the terminal would send Ctrl+C to); the later signals go to every
//!   process the run owns, one by one.
//! - **Windows**: the interrupt is a Ctrl+C typed into the console; the end
//!   of the grace period terminates the job object the child was placed in
//!   at spawn, which holds everything it started, detached or not.
//!
//! The processes a run owns are the root, everything descending from it,
//! everything carrying the run's marker ([`SPAWN_MARKER_ENV`]) in its
//! environment, which catches children that left the process group or the
//! session, and on Unix everything still in the session the root leads,
//! which catches a child that left the tree and dropped its environment but
//! never left the session. A process is signalled only while it still has
//! the identity it was found with (its start time), so a pid that was
//! reused by an unrelated process in the meantime is never touched.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The variable every pty child is started with, holding its run's id. A
/// process that left the root's process tree (daemonized, re-parented,
/// detached) still carries it, so the stop sweep and the stats find it.
pub const SPAWN_MARKER_ENV: &str = "CHAPPA_AI_SPAWN_UUID";

/// The variable a process started to outlive the run that started it (a
/// stack's dev server) carries instead of [`SPAWN_MARKER_ENV`], holding an
/// id of its own. A run's stop never reaches into such a tree, even where
/// it still descends from the run (on Windows a process keeps its parent's
/// id after the parent exits); only a stop looking for that id does.
pub const DETACHED_MARKER_ENV: &str = "CHAPPA_AI_DETACHED_UUID";

/// More processes than this and the graceful steps are skipped: signalling
/// a fork storm one by one would only give it time to grow.
pub const SWEEP_LIMIT: usize = 256;

/// The step after which nothing the run owned was left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopEnd {
    /// Everything exited after the interrupt.
    Interrupt,
    /// Everything exited after the terminate signal.
    Terminate,
    /// Everything exited after the hangup.
    Hangup,
    /// Killed: at the end of the grace period, on Force stop, or because the
    /// run owned too many processes to stop one by one.
    Forced,
    /// Stopped with no grace period: killed at once because the grace
    /// period was set to zero, or closed at once because the child runs as
    /// another account, which this app cannot signal.
    NoGrace,
}

impl StopEnd {
    pub fn as_str(self) -> &'static str {
        match self {
            StopEnd::Interrupt => "interrupt",
            StopEnd::Terminate => "terminate",
            StopEnd::Hangup => "hangup",
            StopEnd::Forced => "forced",
            StopEnd::NoGrace => "no_grace",
        }
    }

    /// A stop that had to kill is worth telling the person about; one that
    /// ended on a signal the program handled is not.
    pub fn is_error(self) -> bool {
        self == StopEnd::Forced
    }
}

/// A request sent during the grace period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
    Hangup,
    Kill,
}

impl Signal {
    fn end(self) -> StopEnd {
        match self {
            Signal::Interrupt => StopEnd::Interrupt,
            Signal::Terminate => StopEnd::Terminate,
            Signal::Hangup => StopEnd::Hangup,
            Signal::Kill => StopEnd::Forced,
        }
    }
}

/// The grace period a program gets when nothing else is set.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(3);

/// When each step happens, counted from the start of the stop.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The steps between the interrupt and the kill.
    pub steps: Vec<(Duration, Signal)>,
    /// The end of the grace period.
    pub kill_after: Duration,
    /// How often "is everything gone?" is asked.
    pub poll: Duration,
    /// How long, after the kill, the exits are waited for, so the caller's
    /// close finds nothing still running.
    pub settle: Duration,
}

impl Plan {
    /// The plan of this platform with the default grace period
    /// ([`Plan::graceful`] of 3 s).
    pub fn native() -> Plan {
        Plan::graceful(DEFAULT_GRACE)
    }

    /// The plan of this platform with a grace period of `grace`: interrupt,
    /// then on Unix terminate at a third of it and hang up at two thirds (on
    /// Windows the console only has Ctrl+C), and kill at its end. A zero
    /// grace period kills at once, without the interrupt.
    pub fn graceful(grace: Duration) -> Plan {
        let steps = if cfg!(unix) && !grace.is_zero() {
            vec![
                (grace / 3, Signal::Terminate),
                (grace * 2 / 3, Signal::Hangup),
            ]
        } else {
            Vec::new()
        };
        Plan {
            steps,
            kill_after: grace,
            poll: Duration::from_millis(50),
            settle: Duration::from_secs(1),
        }
    }

    /// Ctrl+C, then the kill at `grace`, with no signals in between. For a
    /// run being replaced (a restart wants the old one gone quickly, its
    /// ports free) and for a program that treats Ctrl+C as its own orderly
    /// stop, which a terminate in the middle would cut short.
    pub fn interrupt_then_kill(grace: Duration) -> Plan {
        Plan {
            steps: Vec::new(),
            kill_after: grace,
            ..Plan::native()
        }
    }
}

/// Shared between a stop in progress and whoever may cut it short.
#[derive(Debug, Default)]
pub struct StopControl {
    forced: Mutex<bool>,
    wake: Condvar,
}

impl StopControl {
    pub fn new() -> StopControl {
        StopControl::default()
    }

    /// Force stop: skip what is left of the grace period and kill now.
    pub fn force(&self) {
        let mut forced = self.forced.lock().unwrap_or_else(|e| e.into_inner());
        *forced = true;
        self.wake.notify_all();
    }

    pub fn is_forced(&self) -> bool {
        *self.forced.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sleep up to `d`, waking early on [`StopControl::force`].
    fn nap(&self, d: Duration) {
        let forced = self.forced.lock().unwrap_or_else(|e| e.into_inner());
        if !*forced {
            let _ = self.wake.wait_timeout(forced, d);
        }
    }
}

/// A process the run owns, with the identity it had when it was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Found {
    pub pid: u32,
    /// Its start time. Compared, never interpreted.
    pub start: u64,
}

/// One row of a process table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcRow {
    pub pid: u32,
    pub parent: Option<u32>,
    pub start: u64,
    /// It carries the run's marker.
    pub marked: bool,
    /// It carries a [`DETACHED_MARKER_ENV`] (whatever its value). Known
    /// only when the table was read with environments.
    pub detached: bool,
    /// The session it is in (the pid of the session's leader). Unix only;
    /// `None` where there are no sessions or it could not be read.
    pub session: Option<u32>,
}

/// The processes of `rows` a run owns: the root (while it is still the
/// process that was started), every process carrying the run's marker,
/// every process in the session the root leads (see [`session_members`]),
/// and everything descending from any of those. A child that started
/// before its parent is a reused pid wearing a dead process's number, so it
/// and its subtree are left out, and so is a detached tree the run started
/// (one carrying [`DETACHED_MARKER_ENV`] and not the run's marker). Never
/// `own_pid` (this process) and never pid 0 or 1, whatever the table says.
pub fn owned(rows: &[ProcRow], root: Option<Found>, own_pid: u32) -> Vec<Found> {
    let by_pid: HashMap<u32, &ProcRow> = rows.iter().map(|r| (r.pid, r)).collect();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for row in rows {
        if let Some(parent) = row.parent {
            children.entry(parent).or_default().push(row.pid);
        }
    }
    let foreign = |pid: u32| pid <= 1 || pid == own_pid;
    let mut seeds: Vec<&ProcRow> = Vec::new();
    if let Some(root) = root {
        if let Some(row) = by_pid.get(&root.pid) {
            if row.start == root.start {
                seeds.push(row);
            }
        }
    }
    let mut marked: Vec<&ProcRow> = rows.iter().filter(|r| r.marked).collect();
    marked.sort_by_key(|r| r.pid);
    seeds.extend(marked);
    if let Some(root) = root {
        seeds.extend(session_members(&by_pid, root));
    }

    let mut out = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut queue: VecDeque<&ProcRow> = VecDeque::new();
    for seed in seeds {
        if !foreign(seed.pid) && seen.insert(seed.pid) {
            out.push(Found {
                pid: seed.pid,
                start: seed.start,
            });
            queue.push_back(seed);
        }
    }
    while let Some(parent) = queue.pop_front() {
        let Some(kids) = children.get(&parent.pid) else {
            continue;
        };
        let mut kids = kids.clone();
        kids.sort_unstable();
        for pid in kids {
            let Some(row) = by_pid.get(&pid) else {
                continue;
            };
            // Only excluded on proof: a start time that could not be read
            // (0) says nothing either way.
            if row.start != 0 && parent.start != 0 && row.start < parent.start {
                continue;
            }
            if row.detached && !row.marked {
                continue;
            }
            if foreign(pid) || !seen.insert(pid) {
                continue;
            }
            out.push(Found {
                pid,
                start: row.start,
            });
            queue.push_back(row);
        }
    }
    out
}

/// The processes in the session `root` leads, the root aside. A pty child
/// leads a session of its own, so a process still in it is the run's even
/// once it left the tree (its parent exited) and dropped the run's marker
/// (it cleared its environment), for as long as it stays in the session.
///
/// Only while the root still runs as the process that was started: a
/// session is named by its leader's pid, and once that pid is gone or
/// held by another process the name proves nothing. (What was found while
/// the root ran stays found for the rest of the stop.) Never a process that
/// started before the root, which cannot be in a session the root created,
/// and never one inside a detached tree the run started.
fn session_members<'a>(by_pid: &HashMap<u32, &'a ProcRow>, root: Found) -> Vec<&'a ProcRow> {
    match by_pid.get(&root.pid) {
        Some(row) if row.start == root.start => {}
        _ => return Vec::new(),
    }
    let mut members: Vec<&'a ProcRow> = by_pid
        .values()
        .copied()
        .filter(|r| r.session == Some(root.pid) && r.pid != root.pid)
        .filter(|r| r.start == 0 || root.start == 0 || r.start >= root.start)
        .filter(|r| !in_detached_tree(by_pid, r))
        .collect();
    members.sort_by_key(|r| r.pid);
    members
}

/// Whether `row` or one of its ancestors is a detached tree's process (one
/// carrying [`DETACHED_MARKER_ENV`] and not the run's marker). The climb
/// stops at a parent younger than its child, which is a reused pid and not
/// the real parent.
fn in_detached_tree(by_pid: &HashMap<u32, &ProcRow>, row: &ProcRow) -> bool {
    let mut at = row;
    // Bounded, so a table with a parent loop cannot hang the stop.
    for _ in 0..=by_pid.len() {
        if at.detached && !at.marked {
            return true;
        }
        let Some(parent) = at.parent.and_then(|p| by_pid.get(&p).copied()) else {
            return false;
        };
        if parent.start != 0 && at.start != 0 && at.start < parent.start {
            return false;
        }
        at = parent;
    }
    false
}

/// The session `p` is in, on Unix. (Elsewhere the same call names a login
/// session, which says nothing about who started the process.)
pub fn session_of(p: &sysinfo::Process) -> Option<u32> {
    if cfg!(unix) {
        p.session_id().map(|s| s.as_u32())
    } else {
        None
    }
}

/// What a stop does to the world, so the sequence can be tested against a
/// fake one.
pub trait StopOps {
    /// Whether the root child is still running.
    fn root_alive(&mut self) -> bool;
    /// Ask the program in the foreground to stop (Ctrl+C).
    fn interrupt(&mut self);
    /// Every process the run owns now, the root included.
    fn scan(&mut self) -> Vec<Found>;
    /// The identity `pid` has now; `None` once it is gone (a zombie is gone)
    /// or while it cannot be read because it is on its way out.
    fn identity(&mut self, pid: u32) -> Option<u64>;
    /// Whether `pid` is still exiting: no longer readable, but not yet done
    /// letting go of what it held (see [`exiting`]).
    fn exiting(&mut self, _pid: u32) -> bool {
        false
    }
    /// Send `signal` to one process. Called only right after its identity
    /// was checked.
    fn signal(&mut self, pid: u32, signal: Signal);
    /// At the kill: end whatever the platform can reach as one unit (the
    /// job object on Windows).
    fn kill_rest(&mut self) {}
}

/// Run a stop to its end and say which step it ended after. Blocks for at
/// most the grace period plus [`Plan::settle`].
pub fn run(ops: &mut dyn StopOps, plan: &Plan, control: &StopControl) -> StopEnd {
    let started = Instant::now();
    let mut found = ops.scan();
    if plan.kill_after.is_zero() {
        // No grace period: no interrupt to wait on, everything goes now.
        kill(ops, &mut found, plan);
        return StopEnd::NoGrace;
    }
    if found.len() > SWEEP_LIMIT || control.is_forced() {
        return kill(ops, &mut found, plan);
    }
    ops.interrupt();
    let mut ended = StopEnd::Interrupt;
    for &(at, signal) in &plan.steps {
        if wait_gone(ops, &found, started + at, plan.poll, Some(control)) {
            return ended;
        }
        if control.is_forced() {
            return kill(ops, &mut found, plan);
        }
        merge(&mut found, ops.scan());
        if found.len() > SWEEP_LIMIT {
            return kill(ops, &mut found, plan);
        }
        for &p in &found {
            signal_checked(ops, p, signal);
        }
        ended = signal.end();
    }
    if wait_gone(
        ops,
        &found,
        started + plan.kill_after,
        plan.poll,
        Some(control),
    ) {
        return ended;
    }
    kill(ops, &mut found, plan)
}

/// The end of the grace period: kill everything still alive.
fn kill(ops: &mut dyn StopOps, found: &mut Vec<Found>, plan: &Plan) -> StopEnd {
    merge(found, ops.scan());
    for &p in found.iter() {
        signal_checked(ops, p, Signal::Kill);
    }
    ops.kill_rest();
    wait_gone(ops, found, Instant::now() + plan.settle, plan.poll, None);
    StopEnd::Forced
}

/// Signal `p` only if it is still the process that was found: a pid whose
/// start time changed now belongs to someone else.
fn signal_checked(ops: &mut dyn StopOps, p: Found, signal: Signal) {
    if ops.identity(p.pid) == Some(p.start) {
        ops.signal(p.pid, signal);
    }
}

fn merge(found: &mut Vec<Found>, more: Vec<Found>) {
    for p in more {
        if !found.contains(&p) {
            found.push(p);
        }
    }
}

/// Nothing in `found` is running or still exiting. A process killed a moment
/// ago may be unreadable while it still holds its files and sockets; the
/// stop is not over until it has let go of them, or a restart could find
/// its port still taken.
fn all_gone(ops: &mut dyn StopOps, found: &[Found]) -> bool {
    !ops.root_alive()
        && found.iter().all(|p| match ops.identity(p.pid) {
            Some(start) => start != p.start,
            None => !ops.exiting(p.pid),
        })
}

/// Wait until nothing in `found` is left (true) or the deadline passes
/// (false). With a control, Force stop also ends the wait (false).
fn wait_gone(
    ops: &mut dyn StopOps,
    found: &[Found],
    deadline: Instant,
    poll: Duration,
    control: Option<&StopControl>,
) -> bool {
    loop {
        if all_gone(ops, found) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline || control.is_some_and(StopControl::is_forced) {
            return false;
        }
        let nap = (deadline - now).min(poll);
        match control {
            Some(control) => control.nap(nap),
            None => std::thread::sleep(nap),
        }
    }
}

// ---- the real process table ----------------------------------------------

/// The current process table, with the rows carrying `marker` flagged. A
/// process whose environment cannot be read (another user's) is never
/// flagged: it can only be owned by ancestry.
pub fn process_table(marker: Option<&str>) -> Vec<ProcRow> {
    process_table_marked_by(SPAWN_MARKER_ENV, marker)
}

/// [`process_table`] with the rows whose environment holds `name=marker`
/// flagged: for a tree that carries a marker of its own under another name
/// (a process started to outlive the terminal that started it).
pub fn process_table_marked_by(name: &str, marker: Option<&str>) -> Vec<ProcRow> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut kind = ProcessRefreshKind::nothing().without_tasks();
    if marker.is_some() {
        kind = kind.with_environ(UpdateKind::Always);
    }
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    let wanted = marker.map(|m| format!("{name}={m}"));
    sys.processes()
        .iter()
        .filter(|(_, p)| !gone(p))
        .map(|(pid, p)| ProcRow {
            pid: pid.as_u32(),
            parent: p.parent().map(|parent| parent.as_u32()),
            start: p.start_time(),
            marked: wanted
                .as_deref()
                .is_some_and(|w| p.environ().iter().any(|e| e.to_str() == Some(w))),
            detached: marker.is_some() && carries_detached_marker(p),
            session: session_of(p),
        })
        .collect()
}

/// The identity (start time) `pid` has right now; `None` when there is no
/// such process or it already exited and only waits to be reaped.
pub fn identity_of(pid: u32) -> Option<u64> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    sys.process(pid)
        .filter(|p| !gone(p))
        .map(|p| p.start_time())
}

/// Whether `pid` is a process still on its way out: one the kernel still
/// holds, not yet a zombie. On macOS a process being torn down stops
/// answering for itself (its info reads fail, so [`identity_of`] says
/// `None`) a little before its open files are closed, listening sockets
/// included; as a zombie it holds nothing. The kernel's own process entry
/// still shows it, running, until then. Elsewhere an exiting process stays
/// readable until it is a zombie, so this is never true.
#[cfg(target_os = "macos")]
pub fn exiting(pid: u32) -> bool {
    /// The head of the kernel's `kinfo_proc` (its `extern_proc`), up to
    /// the fields read here.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Head {
        _start: [i64; 2],
        _vmspace: usize,
        _sigacts: usize,
        _flag: i32,
        stat: i8,
        pid: i32,
    }
    /// `p_stat` of a process that has exited and waits to be reaped.
    const SZOMB: i8 = 5;
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 1 {
        return false;
    }
    // Larger than a `kinfo_proc` (648 bytes), 8-byte aligned.
    let mut buf = [0u64; 128];
    let mut len: libc::size_t = std::mem::size_of_val(&buf);
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    // SAFETY: a read-only sysctl into a buffer of the length given.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 || len < std::mem::size_of::<Head>() {
        // No entry: reaped, or never there.
        return false;
    }
    // SAFETY: at least a `Head`'s worth of bytes was written to an aligned
    // buffer.
    let head: Head = unsafe { std::ptr::read(buf.as_ptr().cast()) };
    head.pid == pid && head.stat != SZOMB
}

#[cfg(not(target_os = "macos"))]
pub fn exiting(_pid: u32) -> bool {
    false
}

fn carries_detached_marker(p: &sysinfo::Process) -> bool {
    let prefix = format!("{DETACHED_MARKER_ENV}=");
    p.environ()
        .iter()
        .any(|e| e.to_str().is_some_and(|e| e.starts_with(&prefix)))
}

fn gone(p: &sysinfo::Process) -> bool {
    matches!(
        p.status(),
        sysinfo::ProcessStatus::Zombie | sysinfo::ProcessStatus::Dead
    )
}

/// Send `signal` to `pid`. The caller has just checked its identity.
#[cfg(unix)]
pub fn send(pid: u32, signal: Signal) {
    let signum = match signal {
        Signal::Interrupt => libc::SIGINT,
        Signal::Terminate => libc::SIGTERM,
        Signal::Hangup => libc::SIGHUP,
        Signal::Kill => libc::SIGKILL,
    };
    let Ok(pid) = i32::try_from(pid) else { return };
    // SAFETY: a plain kill(2) on a positive pid (never a group or -1).
    if pid > 1 {
        unsafe { libc::kill(pid, signum) };
    }
}

/// Windows has no signals to send one process: everything short of the kill
/// is the console's Ctrl+C, so only [`Signal::Kill`] does anything here.
#[cfg(windows)]
pub fn send(pid: u32, signal: Signal) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    if signal != Signal::Kill || pid <= 4 {
        return;
    }
    // SAFETY: the handle is checked and closed; TerminateProcess on a handle
    // opened for exactly that.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

/// The ops of a real pty child. Built by the actor's handle, which supplies
/// the two things only it can do (see [`crate::actor::TermHandle::stop`]).
pub(crate) struct SystemOps {
    pub root: Option<Found>,
    pub marker: Option<String>,
    pub alive: Box<dyn FnMut() -> bool + Send>,
    pub interrupt: Box<dyn FnMut() + Send>,
    #[cfg(windows)]
    pub job: Option<std::sync::Arc<job::Job>>,
}

impl StopOps for SystemOps {
    fn root_alive(&mut self) -> bool {
        (self.alive)()
    }

    fn interrupt(&mut self) {
        (self.interrupt)()
    }

    fn scan(&mut self) -> Vec<Found> {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            // The job holds exactly what the run started: no table walk.
            return job
                .pids()
                .into_iter()
                .filter_map(|pid| identity_of(pid).map(|start| Found { pid, start }))
                .collect();
        }
        owned(
            &process_table(self.marker.as_deref()),
            self.root,
            std::process::id(),
        )
    }

    fn identity(&mut self, pid: u32) -> Option<u64> {
        identity_of(pid)
    }

    fn exiting(&mut self, pid: u32) -> bool {
        exiting(pid)
    }

    fn signal(&mut self, pid: u32, signal: Signal) {
        send(pid, signal)
    }

    fn kill_rest(&mut self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
    }
}

/// Kill, at once, everything each of `runs` owns (the root's identity and
/// the run's marker), from one read of the process table. The app-quit
/// path: no grace period, best effort.
pub fn kill_owned(runs: &[(Option<Found>, Option<String>)]) {
    if runs.is_empty() {
        return;
    }
    let any_marker = runs.iter().any(|(_, m)| m.is_some());
    let table = if any_marker {
        // Each run's marker flags its own rows; read the environments once.
        process_table_markers(runs.iter().filter_map(|(_, m)| m.as_deref()))
    } else {
        process_table(None)
            .into_iter()
            .map(|row| (row, None))
            .collect()
    };
    let own = std::process::id();
    for (root, marker) in runs {
        let rows: Vec<ProcRow> = table
            .iter()
            .map(|(row, carried)| ProcRow {
                marked: marker.is_some() && carried.as_deref() == marker.as_deref(),
                ..row.clone()
            })
            .collect();
        for p in owned(&rows, *root, own) {
            if identity_of(p.pid) == Some(p.start) {
                send(p.pid, Signal::Kill);
            }
        }
    }
}

/// The table with each row's run marker (when it carries one of `markers`).
fn process_table_markers<'a>(
    markers: impl Iterator<Item = &'a str>,
) -> Vec<(ProcRow, Option<String>)> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let markers: HashSet<&str> = markers.collect();
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_environ(UpdateKind::Always),
    );
    let prefix = format!("{SPAWN_MARKER_ENV}=");
    sys.processes()
        .iter()
        .filter(|(_, p)| !gone(p))
        .map(|(pid, p)| {
            let carried = p
                .environ()
                .iter()
                .filter_map(|e| e.to_str())
                .find_map(|e| e.strip_prefix(prefix.as_str()))
                .filter(|m| markers.contains(m))
                .map(str::to_owned);
            (
                ProcRow {
                    pid: pid.as_u32(),
                    parent: p.parent().map(|parent| parent.as_u32()),
                    start: p.start_time(),
                    marked: false,
                    detached: carries_detached_marker(p),
                    session: session_of(p),
                },
                carried,
            )
        })
        .collect()
}

/// A Windows job object. A pty child is placed in one at spawn, so the stop
/// can end it with everything it started, including processes that
/// detached from the console. For a command the job also kills what it
/// holds when its last handle closes ([`crate::actor::TermHandle::end_tree_on_close`]);
/// a shell's or an agent's does not, so closing one leaves a program it
/// launched (an editor) running, as a terminal window does.
///
/// A command's job lets a process that asks for it at creation leave the
/// job ([`Job::for_command`]): a stack's dev server, started by a command to
/// outlive it, is started that way and so survives the command's restart or
/// close; everything else the command starts stays in the job and dies
/// with it.
#[cfg(windows)]
pub mod job {
    use std::io;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, IsProcessInJob, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// The most process ids read back from a job at once; a job holding
    /// more than [`super::SWEEP_LIMIT`] is killed whole anyway.
    const MAX_IDS: usize = 1024;

    #[derive(Debug)]
    pub struct Job(HANDLE);

    // SAFETY: a job handle may be used from any thread; it is closed once,
    // on drop.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// A new, empty job with no limits: closing it ends nothing.
        pub fn new() -> io::Result<Job> {
            // SAFETY: a plain create; the handle is owned from here on.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Job(handle))
        }

        /// A new, empty job whose processes die when its last handle closes.
        pub fn kill_on_close() -> io::Result<Job> {
            let job = Job::new()?;
            job.set_kill_on_close()?;
            Ok(job)
        }

        /// A new, empty command job: what it holds dies when its last
        /// handle closes, except a process created with
        /// `CREATE_BREAKAWAY_FROM_JOB`, which leaves it.
        pub fn for_command() -> io::Result<Job> {
            let job = Job::new()?;
            job.set_command_limits()?;
            Ok(job)
        }

        /// From now on, what the job holds dies when its last handle
        /// closes, however the holder lets go of it. Nothing may leave it.
        pub fn set_kill_on_close(&self) -> io::Result<()> {
            self.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)
        }

        /// A command's limits: [`Job::set_kill_on_close`], but a process
        /// created to break away from the job may (see [`Job::for_command`]).
        pub fn set_command_limits(&self) -> io::Result<()> {
            self.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)
        }

        fn set_limits(&self, flags: u32) -> io::Result<()> {
            // SAFETY: a live job handle and a limit structure of the size
            // given.
            unsafe {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = flags;
                if SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        }

        pub fn raw(&self) -> HANDLE {
            self.0
        }

        /// Whether the process behind `process` (a live handle) is in it.
        pub(crate) fn holds(&self, process: HANDLE) -> bool {
            let mut result = 0;
            // SAFETY: both handles are live; `result` is a local.
            unsafe { IsProcessInJob(process, self.0, &mut result) != 0 && result != 0 }
        }

        /// The processes in the job now.
        pub fn pids(&self) -> Vec<u32> {
            #[repr(C)]
            struct IdList {
                assigned: u32,
                listed: u32,
                ids: [usize; MAX_IDS],
            }
            let mut list = IdList {
                assigned: 0,
                listed: 0,
                ids: [0; MAX_IDS],
            };
            // SAFETY: the buffer is the documented layout and its true size.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicProcessIdList,
                    (&mut list as *mut IdList).cast(),
                    std::mem::size_of::<IdList>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Vec::new();
            }
            let listed = (list.listed as usize).min(MAX_IDS);
            list.ids[..listed].iter().map(|&id| id as u32).collect()
        }

        /// Kill everything in the job.
        pub fn terminate(&self) {
            // SAFETY: a live job handle.
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is owned and closed exactly once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, parent: Option<u32>, start: u64) -> ProcRow {
        ProcRow {
            pid,
            parent,
            start,
            marked: false,
            detached: false,
            session: None,
        }
    }

    fn found(pid: u32, start: u64) -> Found {
        Found { pid, start }
    }

    /// A scripted world: processes with identities, each with the signals
    /// it gives up on. `alive` holds what is still running.
    #[derive(Default)]
    struct Fake {
        alive: HashMap<u32, u64>,
        /// pid → the signals that end it.
        dies_on: HashMap<u32, Vec<Signal>>,
        root: u32,
        interrupts: usize,
        sent: Vec<(u32, Signal)>,
        /// At the n-th scan, this pid's process is gone and an unrelated one
        /// (this start time, never part of the run) has its number.
        reuse_at_scan: Option<(usize, u32, u64)>,
        scans: usize,
        foreign: HashSet<u32>,
        extra_scan: Vec<Found>,
        rest_killed: bool,
        /// pid → how many more times it reads as still exiting once killed
        /// (unreadable, but not yet done letting go of what it held).
        linger: HashMap<u32, usize>,
        exiting: HashMap<u32, usize>,
    }

    impl Fake {
        fn with(procs: &[(u32, u64, &[Signal])]) -> Fake {
            let mut fake = Fake {
                root: procs[0].0,
                ..Fake::default()
            };
            for (pid, start, dies_on) in procs {
                fake.alive.insert(*pid, *start);
                fake.dies_on.insert(*pid, dies_on.to_vec());
            }
            fake
        }

        fn hit(&mut self, pid: u32, signal: Signal) {
            if signal == Signal::Kill || self.dies_on.get(&pid).is_some_and(|d| d.contains(&signal))
            {
                self.alive.remove(&pid);
                if let Some(n) = self.linger.remove(&pid) {
                    self.exiting.insert(pid, n);
                }
            }
        }
    }

    impl StopOps for Fake {
        fn root_alive(&mut self) -> bool {
            self.alive.contains_key(&self.root)
        }

        fn interrupt(&mut self) {
            self.interrupts += 1;
            // The foreground group is the root here.
            let root = self.root;
            self.hit(root, Signal::Interrupt);
        }

        fn scan(&mut self) -> Vec<Found> {
            self.scans += 1;
            if let Some((at, pid, start)) = self.reuse_at_scan {
                if self.scans == at {
                    self.alive.insert(pid, start);
                    self.foreign.insert(pid);
                }
            }
            let mut out: Vec<Found> = self
                .alive
                .iter()
                .filter(|(pid, _)| !self.foreign.contains(pid))
                .map(|(pid, start)| found(*pid, *start))
                .collect();
            out.sort_by_key(|p| p.pid);
            out.extend(self.extra_scan.iter().copied());
            out
        }

        fn identity(&mut self, pid: u32) -> Option<u64> {
            self.alive.get(&pid).copied()
        }

        fn exiting(&mut self, pid: u32) -> bool {
            match self.exiting.get_mut(&pid) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            }
        }

        fn signal(&mut self, pid: u32, signal: Signal) {
            self.sent.push((pid, signal));
            self.hit(pid, signal);
        }

        fn kill_rest(&mut self) {
            self.rest_killed = true;
        }
    }

    fn quick() -> Plan {
        Plan {
            steps: vec![
                (Duration::from_millis(40), Signal::Terminate),
                (Duration::from_millis(80), Signal::Hangup),
            ],
            kill_after: Duration::from_millis(120),
            poll: Duration::from_millis(5),
            settle: Duration::from_millis(20),
        }
    }

    #[test]
    fn a_program_that_handles_the_interrupt_ends_the_stop_there() {
        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt])]);
        let end = run(&mut fake, &quick(), &StopControl::new());
        assert_eq!(end, StopEnd::Interrupt);
        assert_eq!(fake.interrupts, 1);
        assert!(fake.sent.is_empty(), "nothing after the interrupt");
    }

    #[test]
    fn each_step_reaches_what_the_previous_one_left() {
        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt]), (11, 2, &[Signal::Terminate])]);
        assert_eq!(
            run(&mut fake, &quick(), &StopControl::new()),
            StopEnd::Terminate
        );

        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt]), (11, 2, &[Signal::Hangup])]);
        assert_eq!(
            run(&mut fake, &quick(), &StopControl::new()),
            StopEnd::Hangup
        );

        let mut fake = Fake::with(&[(10, 1, &[]), (11, 2, &[])]);
        let started = Instant::now();
        assert_eq!(
            run(&mut fake, &quick(), &StopControl::new()),
            StopEnd::Forced
        );
        assert!(started.elapsed() >= Duration::from_millis(120));
        assert!(fake.alive.is_empty());
        assert!(fake.rest_killed);
    }

    #[test]
    fn interrupt_then_kill_sends_nothing_between_the_interrupt_and_the_kill() {
        let plan = Plan {
            poll: Duration::from_millis(5),
            settle: Duration::from_millis(20),
            ..Plan::interrupt_then_kill(Duration::from_millis(120))
        };
        // One that leaves on a terminate still waits for the kill: none is
        // sent.
        let mut fake = Fake::with(&[(10, 1, &[Signal::Terminate]), (11, 2, &[])]);
        let started = Instant::now();
        assert_eq!(run(&mut fake, &plan, &StopControl::new()), StopEnd::Forced);
        assert!(started.elapsed() >= Duration::from_millis(120));
        assert!(
            fake.sent.iter().all(|(_, s)| *s == Signal::Kill),
            "only the kill after the interrupt: {:?}",
            fake.sent
        );
        assert!(fake.alive.is_empty());

        // One that handles the interrupt ends the stop there.
        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt])]);
        assert_eq!(
            run(&mut fake, &plan, &StopControl::new()),
            StopEnd::Interrupt
        );
        assert!(fake.sent.is_empty());
    }

    #[test]
    fn a_killed_process_still_exiting_is_waited_for_before_the_stop_ends() {
        // Killed, it can no longer be read but is still letting go of its
        // files and sockets for a few more looks: the stop is not over
        // until it is done, so a restart never finds its port taken.
        let plan = Plan {
            poll: Duration::from_millis(5),
            settle: Duration::from_secs(2),
            ..Plan::interrupt_then_kill(Duration::from_millis(40))
        };
        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt]), (11, 2, &[])]);
        fake.linger.insert(11, 6);
        let started = Instant::now();
        assert_eq!(run(&mut fake, &plan, &StopControl::new()), StopEnd::Forced);
        assert_eq!(
            fake.exiting.get(&11),
            Some(&0),
            "the stop ended while a killed process was still exiting"
        );
        // It ends as soon as the process is done, not at the settle's end.
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_zero_grace_period_kills_at_once_without_the_interrupt() {
        let plan = Plan {
            poll: Duration::from_millis(5),
            settle: Duration::from_millis(20),
            ..Plan::graceful(Duration::ZERO)
        };
        // Even a program that would leave on the interrupt is not asked.
        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt]), (11, 2, &[])]);
        assert_eq!(run(&mut fake, &plan, &StopControl::new()), StopEnd::NoGrace);
        assert_eq!(fake.interrupts, 0, "no Ctrl+C with no time to act on it");
        assert!(fake.alive.is_empty());
        assert!(fake.rest_killed);

        let restart = Plan {
            poll: Duration::from_millis(5),
            settle: Duration::from_millis(20),
            ..Plan::interrupt_then_kill(Duration::ZERO)
        };
        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt])]);
        assert_eq!(
            run(&mut fake, &restart, &StopControl::new()),
            StopEnd::NoGrace
        );
        assert_eq!(fake.interrupts, 0);
    }

    #[test]
    fn the_steps_scale_with_the_grace_period() {
        let plan = Plan::graceful(Duration::from_secs(9));
        assert_eq!(plan.kill_after, Duration::from_secs(9));
        if cfg!(unix) {
            assert_eq!(
                plan.steps,
                vec![
                    (Duration::from_secs(3), Signal::Terminate),
                    (Duration::from_secs(6), Signal::Hangup),
                ]
            );
        } else {
            assert!(plan.steps.is_empty());
        }
        let native = Plan::native();
        assert_eq!(native.kill_after, DEFAULT_GRACE);
        if cfg!(unix) {
            assert_eq!(
                native.steps,
                vec![
                    (Duration::from_secs(1), Signal::Terminate),
                    (Duration::from_secs(2), Signal::Hangup),
                ]
            );
        }
        assert!(Plan::graceful(Duration::ZERO).steps.is_empty());
    }

    #[test]
    fn force_skips_the_rest_of_the_grace_period() {
        let plan = Plan {
            kill_after: Duration::from_secs(30),
            steps: vec![(Duration::from_secs(10), Signal::Terminate)],
            ..quick()
        };
        let control = std::sync::Arc::new(StopControl::new());
        let forcer = control.clone();
        let mut fake = Fake::with(&[(10, 1, &[])]);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            forcer.force();
        });
        let started = Instant::now();
        assert_eq!(run(&mut fake, &plan, &control), StopEnd::Forced);
        assert!(started.elapsed() < Duration::from_secs(5));
        t.join().unwrap();
    }

    #[test]
    fn a_reused_pid_is_never_signalled() {
        // 11 is found and outlives the interrupt; just before the terminate
        // step reaches it, it exits and an unrelated process (another start
        // time) is given its pid.
        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt]), (11, 5, &[])]);
        fake.reuse_at_scan = Some((2, 11, 999));
        let end = run(&mut fake, &quick(), &StopControl::new());
        assert!(
            !fake.sent.iter().any(|(pid, _)| *pid == 11),
            "the new owner of pid 11 was signalled: {:?}",
            fake.sent
        );
        assert_eq!(fake.alive.get(&11), Some(&999), "and it is still running");
        // The run's own process is gone, so nothing of the run is left.
        assert_eq!(end, StopEnd::Terminate);
    }

    #[test]
    fn too_many_processes_skip_straight_to_the_kill() {
        let mut fake = Fake::with(&[(10, 1, &[Signal::Interrupt])]);
        fake.extra_scan = (0..SWEEP_LIMIT as u32)
            .map(|i| found(1000 + i, 7))
            .collect();
        for p in &fake.extra_scan {
            fake.alive.insert(p.pid, p.start);
        }
        let end = run(&mut fake, &quick(), &StopControl::new());
        assert_eq!(end, StopEnd::Forced);
        assert_eq!(fake.interrupts, 0, "no graceful step at all");
        assert!(fake.sent.iter().all(|(_, s)| *s == Signal::Kill));
    }

    #[test]
    fn ownership_follows_the_tree_and_the_marker_and_rejects_reused_pids() {
        let mut rows = vec![
            row(1, None, 1),
            row(100, Some(1), 10),
            row(200, Some(100), 20),
            // Started before its claimed parent: a reused pid.
            row(300, Some(100), 5),
            row(301, Some(300), 30),
            // Escaped: re-parented to init, but carries the marker.
            ProcRow {
                marked: true,
                ..row(400, Some(1), 40)
            },
            row(401, Some(400), 41),
            // Unrelated.
            row(500, Some(1), 50),
            // This process, even if it looked like ours.
            ProcRow {
                marked: true,
                ..row(77, Some(1), 3)
            },
        ];
        let got = owned(&rows, Some(found(100, 10)), 77);
        let pids: Vec<u32> = got.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![100, 400, 200, 401]);

        // A root whose identity changed is not ours, nor what hangs off it.
        let got = owned(&rows, Some(found(100, 11)), 77);
        let pids: Vec<u32> = got.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![400, 401]);

        // Without the marker, the escaped process is out of reach.
        rows[5].marked = false;
        let got = owned(&rows, Some(found(100, 10)), 77);
        assert!(!got.iter().any(|p| p.pid == 400));
    }

    #[test]
    fn a_detached_tree_the_run_started_is_not_the_runs() {
        let rows = vec![
            row(100, Some(1), 10),
            // Started by the run to outlive it: its own tree.
            ProcRow {
                detached: true,
                ..row(200, Some(100), 20)
            },
            ProcRow {
                detached: true,
                ..row(201, Some(200), 21)
            },
            row(300, Some(100), 30),
        ];
        let got = owned(&rows, Some(found(100, 10)), 77);
        let pids: Vec<u32> = got.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![100, 300]);

        // A stop looking for that tree's own marker reaches all of it.
        let theirs: Vec<ProcRow> = rows
            .iter()
            .map(|r| ProcRow {
                marked: r.detached,
                ..r.clone()
            })
            .collect();
        let got = owned(&theirs, Some(found(200, 20)), 77);
        let pids: Vec<u32> = got.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![200, 201]);
    }

    fn in_session(session: u32, r: ProcRow) -> ProcRow {
        ProcRow {
            session: Some(session),
            ..r
        }
    }

    #[test]
    fn a_process_still_in_the_roots_session_is_owned_after_it_left_the_tree() {
        let rows = vec![
            in_session(100, row(100, Some(1), 10)),
            // Its parent exited and it cleared its environment, but it never
            // left the session: re-parented to init, no marker.
            in_session(100, row(200, Some(1), 20)),
            in_session(100, row(201, Some(200), 21)),
            // Another session altogether.
            in_session(500, row(500, Some(1), 50)),
            in_session(500, row(501, Some(1), 51)),
        ];
        let got = owned(&rows, Some(found(100, 10)), 77);
        let pids: Vec<u32> = got.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![100, 200, 201]);
    }

    #[test]
    fn a_session_is_followed_only_while_its_leader_is_the_runs_root() {
        let rows = |root_start: u64| {
            vec![
                in_session(100, row(100, Some(1), root_start)),
                in_session(100, row(200, Some(1), 20)),
            ]
        };
        // The root's pid now runs another program: its session is not the
        // run's.
        let got = owned(&rows(11), Some(found(100, 10)), 77);
        assert!(got.is_empty(), "{got:?}");

        // The root is gone: the session's name proves nothing any more.
        let gone = vec![in_session(100, row(200, Some(1), 20))];
        assert!(owned(&gone, Some(found(100, 10)), 77).is_empty());

        // A process older than the root cannot be in a session it created.
        let older = vec![
            in_session(100, row(100, Some(1), 10)),
            in_session(100, row(50, Some(1), 5)),
        ];
        let pids: Vec<u32> = owned(&older, Some(found(100, 10)), 77)
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, vec![100]);

        // Never this app or pid 1, whatever session they claim.
        let foreign = vec![
            in_session(100, row(100, Some(1), 10)),
            in_session(100, row(77, Some(1), 30)),
            in_session(100, row(1, None, 30)),
        ];
        let pids: Vec<u32> = owned(&foreign, Some(found(100, 10)), 77)
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, vec![100]);
    }

    #[test]
    fn a_detached_tree_in_the_roots_session_is_not_the_runs() {
        let rows = vec![
            in_session(100, row(100, Some(1), 10)),
            in_session(
                100,
                ProcRow {
                    detached: true,
                    ..row(200, Some(1), 20)
                },
            ),
            // Its child dropped the detached marker; it is still that tree's.
            in_session(100, row(201, Some(200), 21)),
        ];
        let pids: Vec<u32> = owned(&rows, Some(found(100, 10)), 77)
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, vec![100]);
    }

    #[test]
    fn pid_one_is_never_owned() {
        let rows = vec![ProcRow {
            marked: true,
            ..row(1, None, 1)
        }];
        assert!(owned(&rows, Some(found(1, 1)), 99).is_empty());
    }
}
