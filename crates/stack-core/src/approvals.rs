//! The person's approval kept with a record that opens a gate.
//!
//! An acknowledged secret-scan finding, an acknowledged data-safety
//! verdict and an acknowledged unfinished scan each let agents start where
//! they otherwise would not. The records live in app-private storage, but a
//! process running as the person can still write there; so while the
//! physical-confirmation gate is on, a record counts only when it carries
//! the person's approval: the signed grant the gate produced, the call it
//! approved, and the lines that call's fingerprint was taken over
//! ([`RecordApproval`]). A record without one, or with one that does not
//! verify against the keys registered now, opens nothing.
//!
//! The signature checks are not here (this crate stays free of the
//! authenticator code): the process installs an [`ApprovalCheck`] that
//! makes them ([`install`]). The app and the stack runner each install
//! theirs at start-up, before any record is read. With none installed
//! (tests, and tools that never gate anything) records count as written.

use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// One approval as a record keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordApproval {
    /// The signed grant, as the gate wrote it (checked by the installed
    /// [`ApprovalCheck`]).
    pub grant: Value,
    /// The call the grant approved: its content hash is that call's hash.
    pub call: Value,
    /// The lines the call's `params.fingerprint` was taken over
    /// ([`covers_fingerprint`]), so what it covers can be read back.
    pub covers: Vec<String>,
}

impl RecordApproval {
    /// Whether this approval holds for `kind` now: the installed check
    /// accepts its grant for exactly its call, and the call's fingerprint
    /// is the one of the lines it lists.
    pub fn holds(&self, kind: &str) -> bool {
        let fingerprint = self
            .call
            .pointer("/params/fingerprint")
            .and_then(Value::as_str)
            .unwrap_or("");
        if fingerprint != covers_fingerprint(&self.covers) {
            return false;
        }
        match installed() {
            Some(check) => check.approves(kind, &self.grant, &self.call),
            None => true,
        }
    }

    /// Whether it holds for `kind` and lists `line`.
    pub fn covers(&self, kind: &str, line: &str) -> bool {
        self.covers.iter().any(|c| c == line) && self.holds(kind)
    }
}

/// How the process judges approvals: the gate's verdict on a grant, and
/// whether a record without one counts at all.
pub trait ApprovalCheck: Send + Sync {
    /// Whether records without an approval count: the person turned the
    /// gate off, or an administrator did for the machine.
    fn plain_records_count(&self) -> bool;
    /// Whether `grant` is a valid approval of `kind` (an `ActionKind`
    /// name) over exactly `call`, signed by a key registered now.
    fn approves(&self, kind: &str, grant: &Value, call: &Value) -> bool;
}

static INSTALLED: OnceLock<Arc<dyn ApprovalCheck>> = OnceLock::new();

/// Set this process's check. Once.
pub fn install(check: Arc<dyn ApprovalCheck>) -> Result<(), String> {
    INSTALLED
        .set(check)
        .map_err(|_| "an approval check is already installed".to_owned())
}

/// The installed check.
pub fn installed() -> Option<Arc<dyn ApprovalCheck>> {
    INSTALLED.get().cloned()
}

/// Whether a record without an approval counts now. With no check
/// installed: yes.
pub fn plain_records_count() -> bool {
    installed().is_none_or(|c| c.plain_records_count())
}

/// Whether a record that opens a gate counts: by its approval when it has
/// one that holds and lists `line`, else only while plain records count.
pub fn record_counts(kind: &str, approval: Option<&RecordApproval>, line: &str) -> bool {
    match approval {
        Some(a) if a.covers(kind, line) => true,
        _ => plain_records_count(),
    }
}

/// The fingerprint of an acknowledgement's lines: SHA-256 over each line
/// and a line break, hex. A confirm shows this fingerprint, the person
/// approves the call carrying it, and the record keeps the lines.
pub fn covers_fingerprint(lines: &[String]) -> String {
    let mut h = Sha256::new();
    for l in lines {
        h.update(l.as_bytes());
        h.update(b"\n");
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A secret-scan finding as an acknowledgement covers it: its fingerprint
/// and the hash of its line.
pub fn finding_line(fingerprint: &str, line_hash: &str) -> String {
    format!("finding\t{fingerprint}\t{line_hash}")
}

/// An unfinished scan as an acknowledgement covers it.
pub fn error_line(key: &str) -> String {
    format!("error\t{key}")
}

/// A data-safety finding of one component as an acknowledgement covers it.
pub fn verdict_line(component: &str, key: &str) -> String {
    format!("verdict\t{component}\t{key}")
}

/// The `ActionKind` names this crate's records use.
pub const ACK_SECRET_SCAN: &str = "ack-secret-scan";
pub const ACK_DATA_SAFETY: &str = "ack-data-safety";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_approval_whose_fingerprint_does_not_match_its_lines_holds_nothing() {
        let lines = vec![finding_line("a:r:1", "h1")];
        let ok = RecordApproval {
            grant: json!({}),
            call: json!({"params": {"fingerprint": covers_fingerprint(&lines)}}),
            covers: lines.clone(),
        };
        // No check installed in this crate's tests: the grant is not judged,
        // the lines still are.
        assert!(ok.covers(ACK_SECRET_SCAN, &lines[0]));
        assert!(!ok.covers(ACK_SECRET_SCAN, &finding_line("a:r:1", "other")));
        let mut widened = ok.clone();
        widened.covers.push(finding_line("b:r:2", "h2"));
        assert!(!widened.covers(ACK_SECRET_SCAN, &finding_line("b:r:2", "h2")));
    }
}
