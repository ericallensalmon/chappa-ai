//! The Linux backend: security keys over CTAP2 on the kernel's hidraw
//! devices, or the passphrase key as the documented weaker fallback.
//!
//! Linux has no system WebAuthn dialog and no built-in authenticator, so
//! the app talks to the key itself ([`crate::ctap`]): it writes reports to
//! `/dev/hidrawN` and reads them back. No system library is needed.
//! Access: the person's session needs read/write on the key's hidraw node.
//! systemd (244 and later) grants that to the logged-in user for FIDO
//! keys; elsewhere a udev rule is needed (the app says so when it finds a
//! key it cannot open).
//!
//! The touch happens on the key, which a program cannot fake. A PIN, when
//! the key has one, is typed in the app's window ([`SecretPrompt`]): a
//! same-user program that reads the app's memory could learn it, but still
//! cannot touch the key.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::authenticator::{
    AssertRequest, Assertion, Attachment, AuthError, Authenticator, RegisterRequest, Registration,
    SecretAnswer, SecretKind, SecretPrompt,
};
use crate::ctap::{self, RawHid, REPORT};
use crate::local::{is_passphrase_id, PassphraseAuthenticator};

/// One hidraw node.
struct Hidraw {
    file: File,
}

impl RawHid for Hidraw {
    fn write_report(&self, report: &[u8; REPORT]) -> Result<(), AuthError> {
        // Report id 0 first: FIDO keys use unnumbered reports.
        let mut buf = [0u8; REPORT + 1];
        buf[1..].copy_from_slice(report);
        (&self.file)
            .write_all(&buf)
            .map_err(|e| AuthError::Failed(format!("writing to the security key: {e}")))
    }

    fn read_report(&self, timeout: Duration) -> Result<Option<[u8; REPORT]>, AuthError> {
        let mut pfd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd for the duration of the call.
        let n = unsafe { libc::poll(&mut pfd, 1, ms) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                return Ok(None);
            }
            return Err(AuthError::Failed(format!(
                "waiting for the security key: {e}"
            )));
        }
        if n == 0 {
            return Ok(None);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(AuthError::Failed("the security key was removed".into()));
        }
        let mut buf = [0u8; REPORT];
        let got = (&self.file)
            .read(&mut buf)
            .map_err(|e| AuthError::Failed(format!("reading from the security key: {e}")))?;
        if got == 0 {
            return Ok(None);
        }
        Ok(Some(buf))
    }
}

/// The FIDO hidraw nodes: (path, whether it could be opened).
fn fido_nodes() -> Vec<(PathBuf, Result<Hidraw, String>)> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/hidraw") else {
        return out;
    };
    for entry in dir.flatten() {
        let desc = std::fs::read(entry.path().join("device/report_descriptor")).unwrap_or_default();
        if !ctap::is_fido_descriptor(&desc) {
            continue;
        }
        let path = PathBuf::from("/dev").join(entry.file_name());
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map(|file| Hidraw { file })
            .map_err(|e| e.to_string());
        out.push((path, opened));
    }
    out
}

/// One key's part of a request: the device, the deadline, whether to stop.
type KeyOp<'a, T> =
    dyn Fn(&dyn RawHid, Instant, &dyn Fn() -> bool) -> Result<T, AuthError> + Sync + 'a;

/// Security keys over CTAP2, plus the passphrase key.
pub struct LinuxAuthenticator {
    prompt: Arc<dyn SecretPrompt>,
    passphrase: PassphraseAuthenticator,
    stop: Arc<AtomicBool>,
    /// One PIN prompt at a time, whichever key asks.
    pin_lock: Mutex<()>,
}

impl LinuxAuthenticator {
    pub fn new(prompt: Arc<dyn SecretPrompt>) -> LinuxAuthenticator {
        LinuxAuthenticator {
            passphrase: PassphraseAuthenticator::new(prompt.clone()),
            prompt,
            stop: Arc::new(AtomicBool::new(false)),
            pin_lock: Mutex::new(()),
        }
    }

    fn ask_pin(&self) -> Result<String, AuthError> {
        let _one = self.pin_lock.lock().unwrap_or_else(|e| e.into_inner());
        match self
            .prompt
            .ask(SecretKind::Pin, "Enter your security key's PIN")?
        {
            SecretAnswer::Secret(pin) => Ok(pin),
            SecretAnswer::UseKey => Err(AuthError::Cancelled),
        }
    }

    /// Run `op` on every FIDO key present (waiting for one to be plugged
    /// in), in parallel; the first answer wins and the others are told to
    /// cancel.
    fn on_keys<T: Send>(&self, timeout_ms: u32, op: &KeyOp<'_, T>) -> Result<T, AuthError> {
        self.stop.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let devices = loop {
            if self.stop.load(Ordering::SeqCst) {
                return Err(AuthError::Cancelled);
            }
            let nodes = fido_nodes();
            let denied: Vec<String> = nodes
                .iter()
                .filter_map(|(p, r)| r.as_ref().err().map(|e| format!("{}: {e}", p.display())))
                .collect();
            let open: Vec<Hidraw> = nodes.into_iter().filter_map(|(_, r)| r.ok()).collect();
            if !open.is_empty() {
                break open;
            }
            if !denied.is_empty() {
                return Err(AuthError::NotAvailable(format!(
                    "a security key is plugged in but this session may not use it ({}); a udev rule giving the logged-in user access to FIDO keys is needed",
                    denied.join(", ")
                )));
            }
            if Instant::now() >= deadline {
                return Err(AuthError::Failed("no security key was plugged in".into()));
            }
            std::thread::sleep(Duration::from_millis(500));
        };
        let won = AtomicBool::new(false);
        let stop = || self.stop.load(Ordering::SeqCst) || won.load(Ordering::SeqCst);
        let results: Vec<Result<T, AuthError>> = std::thread::scope(|s| {
            let handles: Vec<_> = devices
                .iter()
                .map(|d| {
                    let stop = &stop;
                    let won = &won;
                    s.spawn(move || {
                        let r = op(d, deadline, stop);
                        if r.is_ok() {
                            won.store(true, Ordering::SeqCst);
                        }
                        r
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(AuthError::Failed("a security key thread failed".into()))
                    })
                })
                .collect()
        });
        let mut last = Err(AuthError::Failed("no security key answered".into()));
        for r in results {
            match r {
                Ok(v) => return Ok(v),
                Err(AuthError::Cancelled) if self.stop.load(Ordering::SeqCst) => {
                    last = Err(AuthError::Cancelled)
                }
                Err(AuthError::Cancelled) => {}
                Err(e) => last = Err(e),
            }
        }
        last
    }

    fn assert_key(&self, req: &AssertRequest, allow: Vec<Vec<u8>>) -> Result<Assertion, AuthError> {
        let (credential_id, authenticator_data, signature) =
            self.on_keys(req.timeout_ms, &|dev, deadline, stop| {
                ctap::assert_on(
                    dev,
                    &req.client_data_json,
                    &allow,
                    req.uv,
                    deadline,
                    stop,
                    &|| self.ask_pin(),
                )
            })?;
        Ok(Assertion {
            credential_id,
            authenticator_data,
            client_data_json: req.client_data_json.clone(),
            signature,
        })
    }
}

impl Authenticator for LinuxAuthenticator {
    fn name(&self) -> &str {
        "a security key, or a passphrase"
    }

    fn register(&self, req: &RegisterRequest) -> Result<Registration, AuthError> {
        if req.attachment == Attachment::Passphrase {
            return self.passphrase.register(req);
        }
        if req.attachment == Attachment::Platform {
            return Err(AuthError::NotAvailable(
                "Linux has no built-in authenticator: use a security key".into(),
            ));
        }
        let exclude: Vec<Vec<u8>> = req
            .exclude
            .iter()
            .filter(|id| !is_passphrase_id(id))
            .cloned()
            .collect();
        let attestation_object = self.on_keys(req.timeout_ms, &|dev, deadline, stop| {
            ctap::register_on(
                dev,
                &req.client_data_json,
                &req.user_id,
                &req.user_name,
                &exclude,
                deadline,
                stop,
                &|| self.ask_pin(),
            )
        })?;
        Ok(Registration {
            attestation_object,
            client_data_json: req.client_data_json.clone(),
        })
    }

    fn assert(&self, req: &AssertRequest) -> Result<Assertion, AuthError> {
        let keys: Vec<Vec<u8>> = req
            .allow
            .iter()
            .filter(|id| !is_passphrase_id(id))
            .cloned()
            .collect();
        let has_passphrase = req.allow.iter().any(|id| is_passphrase_id(id));
        match (has_passphrase, keys.is_empty()) {
            (true, true) => self.passphrase.assert(req),
            (false, _) => self.assert_key(req, keys),
            (true, false) => match self.prompt.ask(
                SecretKind::PassphraseOrKey,
                "Enter your passphrase, or use your security key",
            )? {
                SecretAnswer::Secret(pass) => self.passphrase.assert_with(req, &pass),
                SecretAnswer::UseKey => self.assert_key(req, keys),
            },
        }
    }

    fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.prompt.cancel();
    }
}
