//! Keeping the machine from idle sleep while automation has work.
//!
//! A setting, off by default. While it is on, the hold is taken only while
//! automation runs are running or queued inside their run window, and
//! released when that work is gone, when the stop switch is used, and when
//! the app exits. Whether the hold was really obtained is checked, and the
//! Automation tab says so when it was not: nothing assumes it worked.
//!
//! What it relies on:
//! - Windows: `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`.
//!   The state belongs to the thread that set it, which is why one
//!   long-lived thread owns the hold here and never a worker that ends.
//! - macOS: an IOKit power assertion that prevents idle system sleep.
//! - Linux: a logind inhibitor lock for `idle`, held as an open file
//!   descriptor over the system bus.
//!
//! What it cannot prevent: a closed lid, a sleep the person asks for, a
//! forced sleep at low battery, and (on Linux) a desktop that suspends
//! through its own power daemon without asking logind. The display may
//! still turn off.
//!
//! The platform call sits behind [`PowerHold`] (take, release, is-held), so
//! tests use a fake and the crate behind [`SystemHold`] can be replaced.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The platform's hold against idle sleep. Owned by one thread for its
/// whole life (see the module docs), so it need not be `Send`.
pub trait PowerHold {
    /// Take the hold (doing nothing when it is held). `Err` says why the
    /// platform refused.
    fn take(&mut self) -> Result<(), String>;
    /// Release it (doing nothing when it is not held).
    fn release(&mut self);
    fn is_held(&self) -> bool;
}

/// The real hold, through the `keepawake` crate: idle sleep only (not the
/// display, not an explicit sleep).
#[derive(Default)]
pub struct SystemHold {
    held: Option<keepawake::KeepAwake>,
}

impl PowerHold for SystemHold {
    fn take(&mut self) -> Result<(), String> {
        if self.held.is_some() {
            return Ok(());
        }
        let hold = keepawake::Builder::default()
            .idle(true)
            .reason("Automation runs are waiting to finish")
            .app_name("Chappa'Ai")
            .app_reverse_domain("io.github.chappa-ai")
            .create()
            .map_err(|e| e.to_string())?;
        self.held = Some(hold);
        Ok(())
    }

    fn release(&mut self) {
        // Dropping the handle releases it.
        self.held = None;
    }

    fn is_held(&self) -> bool {
        self.held.is_some()
    }
}

/// How long a refused take waits before it is tried again.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);

/// How long a caller waits for the hold's thread to act.
const ANSWER_WAIT: Duration = Duration::from_secs(2);

/// What the Automation tab shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The app wants the hold now (the setting is on and there is work).
    pub wanted: bool,
    /// The platform says the hold is held.
    pub held: bool,
    /// Why the last take failed, while it is still wanted and not held.
    pub problem: Option<String>,
}

enum Cmd {
    Want(bool, Sender<()>),
    Shutdown(Sender<()>),
}

/// The hold's owner: one thread that takes and releases it, told what is
/// wanted. Every call answers once that thread has acted (or after a short
/// wait), so the status read next is what the platform said.
pub struct KeepAwake {
    tx: Mutex<Option<Sender<Cmd>>>,
    status: Arc<Mutex<Status>>,
}

impl KeepAwake {
    /// Start the owning thread. `make` builds the hold on that thread.
    pub fn spawn<F>(make: F) -> std::io::Result<KeepAwake>
    where
        F: FnOnce() -> Box<dyn PowerHold> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<Cmd>();
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = Arc::clone(&status);
        std::thread::Builder::new()
            .name("keep-awake".into())
            .spawn(move || {
                let hold = make();
                own(hold, &rx, &shared);
            })?;
        Ok(KeepAwake {
            tx: Mutex::new(Some(tx)),
            status,
        })
    }

    /// The real hold.
    pub fn system() -> std::io::Result<KeepAwake> {
        KeepAwake::spawn(|| Box::new(SystemHold::default()) as Box<dyn PowerHold>)
    }

    fn send(&self, cmd: impl FnOnce(Sender<()>) -> Cmd) {
        let (done, wait) = mpsc::channel();
        let sent = match self.tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(tx) => tx.send(cmd(done)).is_ok(),
            None => false,
        };
        if sent {
            let _ = wait.recv_timeout(ANSWER_WAIT);
        }
    }

    /// Ask for the hold (`true`) or let it go (`false`). Cheap when nothing
    /// changes.
    pub fn want(&self, on: bool) {
        {
            let s = self.status.lock().unwrap_or_else(|e| e.into_inner());
            // Nothing to do: already as asked, or a refused take that is
            // retried on the thread's own schedule.
            if s.wanted == on && (s.held == on || s.problem.is_some()) {
                return;
            }
        }
        self.send(|done| Cmd::Want(on, done));
    }

    /// Release the hold and take it never again (the app is exiting).
    pub fn shutdown(&self) {
        self.send(Cmd::Shutdown);
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    pub fn status(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn own(mut hold: Box<dyn PowerHold>, rx: &Receiver<Cmd>, status: &Mutex<Status>) {
    let mut wanted = false;
    let mut failed_at: Option<Instant> = None;
    loop {
        // While a refused take is still wanted, wake to try it again.
        let cmd = if wanted && !hold.is_held() {
            match rx.recv_timeout(RETRY_AFTER) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };
        let mut answer = None;
        match cmd {
            Some(Cmd::Want(on, done)) => {
                wanted = on;
                answer = Some(done);
            }
            Some(Cmd::Shutdown(done)) => {
                hold.release();
                set(status, false, hold.is_held(), None);
                let _ = done.send(());
                return;
            }
            None => {}
        }
        let mut problem = None;
        if wanted {
            let retry_due = failed_at.is_none_or(|t| t.elapsed() >= RETRY_AFTER);
            if !hold.is_held() && (answer.is_some() || retry_due) {
                match hold.take() {
                    Ok(()) => failed_at = None,
                    Err(why) => {
                        failed_at = Some(Instant::now());
                        problem = Some(why);
                    }
                }
            }
            if !hold.is_held() && problem.is_none() {
                problem = Some("the system did not confirm the hold".into());
            }
        } else {
            hold.release();
            failed_at = None;
        }
        set(status, wanted, hold.is_held(), problem);
        if let Some(done) = answer {
            let _ = done.send(());
        }
    }
    hold.release();
    set(status, false, hold.is_held(), None);
}

fn set(status: &Mutex<Status>, wanted: bool, held: bool, problem: Option<String>) {
    *status.lock().unwrap_or_else(|e| e.into_inner()) = Status {
        wanted,
        held,
        problem: if held { None } else { problem },
    };
}

/// A hold that only records what it was asked, for tests of what takes and
/// releases it.
#[derive(Clone, Default)]
pub struct FakeHold {
    pub log: Arc<Mutex<Vec<&'static str>>>,
    pub held: Arc<Mutex<bool>>,
    /// The platform refuses with this.
    pub refuse: Arc<Mutex<Option<String>>>,
}

impl FakeHold {
    pub fn events(&self) -> Vec<&'static str> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_held_now(&self) -> bool {
        *self.held.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl PowerHold for FakeHold {
    fn take(&mut self) -> Result<(), String> {
        if let Some(why) = self
            .refuse
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            self.log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push("refused");
            return Err(why);
        }
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if !*held {
            *held = true;
            self.log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push("take");
        }
        Ok(())
    }

    fn release(&mut self) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if *held {
            *held = false;
            self.log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push("release");
        }
    }

    fn is_held(&self) -> bool {
        self.is_held_now()
    }
}
