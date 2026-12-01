//! Internal failures behind the control surface.
//!
//! What a 5xx carries is the app's own business: a panic message, a sqlite
//! error, an OS error about one of the app's files, a path of its stores.
//! None of that is the caller's to see (an agent relays error text into its
//! conversation verbatim), and none of it helps the caller act. So the reply
//! carries only a short reference; the detail goes to the app log once,
//! under that reference, and into a small in-memory ring the person can read
//! back by reference (`GET /errors/{ref}`, the app's "Copy details"). The
//! ring keeps the newest [`RING_CAP`] entries and nothing else; it is never
//! written anywhere but the log.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use serde_json::{json, Value};

/// How many internal errors the ring remembers.
pub const RING_CAP: usize = 100;

/// The `error` word of every 5xx body.
pub const INTERNAL: &str = "internal";

/// One remembered internal error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorEntry {
    #[serde(rename = "ref")]
    pub reference: String,
    /// The status the caller was answered with.
    pub status: u16,
    /// Everything the reply would otherwise have carried.
    pub detail: String,
    /// Unix ms.
    pub at_ms: u64,
}

/// A bounded, newest-last list of entries.
#[derive(Debug)]
pub struct Ring {
    cap: usize,
    entries: VecDeque<ErrorEntry>,
}

impl Ring {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            entries: VecDeque::new(),
        }
    }

    /// Add `entry`, dropping the oldest past the cap.
    pub fn push(&mut self, entry: ErrorEntry) {
        while self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// The newest entry under `reference`.
    pub fn get(&self, reference: &str) -> Option<&ErrorEntry> {
        self.entries.iter().rev().find(|e| e.reference == reference)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn ring() -> &'static Mutex<Ring> {
    static RING: OnceLock<Mutex<Ring>> = OnceLock::new();
    RING.get_or_init(|| Mutex::new(Ring::new(RING_CAP)))
}

/// A fresh reference: 8 random hex digits. Not a secret, only a handle; if
/// the OS has no randomness to give, a counter still tells errors apart.
pub fn new_ref() -> String {
    let mut bytes = [0u8; 4];
    match getrandom::fill(&mut bytes) {
        Ok(()) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        Err(_) => {
            static NEXT: AtomicU32 = AtomicU32::new(1);
            format!("{:08x}", NEXT.fetch_add(1, Ordering::Relaxed))
        }
    }
}

/// Log `detail` once under a new reference, remember it, and return the
/// reference.
pub fn record(status: u16, detail: &str) -> String {
    let reference = new_ref();
    log::error!("[control_http] internal error {reference} (answered {status}): {detail}");
    let entry = ErrorEntry {
        reference: reference.clone(),
        status,
        detail: detail.to_owned(),
        at_ms: term_core::actor::epoch_ms(),
    };
    if let Ok(mut ring) = ring().lock() {
        ring.push(entry);
    }
    reference
}

/// The remembered entry under `reference`, if it is still in the ring.
pub fn lookup(reference: &str) -> Option<ErrorEntry> {
    ring().lock().ok()?.get(reference).cloned()
}

/// What the caller is told instead of the detail.
pub fn public_message(reference: &str) -> String {
    format!("internal error (ref {reference}); details are in the app log")
}

/// The whole 5xx body.
pub fn public_body(reference: &str) -> Value {
    json!({"error": INTERNAL, "message": public_message(reference)})
}

/// A test logger that keeps every line, for asserting what reached the log.
#[cfg(test)]
pub(crate) mod test_log {
    use std::sync::{Mutex, OnceLock};

    struct Capture;

    fn lines() -> &'static Mutex<Vec<String>> {
        static LINES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
        LINES.get_or_init(|| Mutex::new(Vec::new()))
    }

    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, record: &log::Record<'_>) {
            if let Ok(mut lines) = lines().lock() {
                lines.push(record.args().to_string());
            }
        }
        fn flush(&self) {}
    }

    /// Install the capture (once per test process).
    pub fn install() {
        static ONCE: OnceLock<()> = OnceLock::new();
        ONCE.get_or_init(|| {
            let _ = log::set_boxed_logger(Box::new(Capture));
            log::set_max_level(log::LevelFilter::Trace);
        });
    }

    /// Every captured line containing `needle`.
    pub fn containing(needle: &str) -> Vec<String> {
        lines()
            .lock()
            .map(|l| l.iter().filter(|x| x.contains(needle)).cloned().collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(reference: &str) -> ErrorEntry {
        ErrorEntry {
            reference: reference.into(),
            status: 500,
            detail: format!("detail of {reference}"),
            at_ms: 0,
        }
    }

    /// The ring keeps only the newest entries: an old reference is gone
    /// from memory (it stays in the log), a new one is found.
    #[test]
    fn the_error_ring_evicts_the_oldest_past_its_cap() {
        let mut ring = Ring::new(3);
        for r in ["a", "b", "c", "d"] {
            ring.push(entry(r));
        }
        assert_eq!(ring.len(), 3);
        assert!(ring.get("a").is_none());
        assert_eq!(ring.get("d").unwrap().detail, "detail of d");
        assert_eq!(ring.get("b").unwrap().detail, "detail of b");
    }

    #[test]
    fn a_reference_is_eight_hex_digits_and_the_message_names_it() {
        let r = new_ref();
        assert_eq!(r.len(), 8);
        assert!(r.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(
            public_body(&r),
            json!({"error": "internal", "message": format!("internal error (ref {r}); details are in the app log")})
        );
    }

    /// Recording logs the detail under its reference and the ring answers
    /// for it.
    #[test]
    fn a_recorded_error_is_logged_and_kept_under_its_reference() {
        test_log::install();
        let r = record(500, "sqlite: disk I/O error at /private/store.db");
        assert_eq!(
            lookup(&r).map(|e| e.detail),
            Some("sqlite: disk I/O error at /private/store.db".to_owned())
        );
        let logged = test_log::containing(&r);
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(logged[0].contains("/private/store.db"), "{logged:?}");
    }
}
