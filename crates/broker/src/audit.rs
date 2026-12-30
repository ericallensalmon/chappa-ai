//! The audit log: one line per call the broker answered, kept for a number
//! of days in the app's own owner-only folder.
//!
//! Each entry names who asked, the service and transport, the rule and the
//! layer that decided, the call itself (arguments, or method and path), the
//! outcome, the exit code or status, and the bytes that came back. A
//! service's token is never in an entry: entries are built from the call
//! and the reply after the token was removed from the reply, and every
//! entry is checked once more against the token before it is written.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Days an entry is kept by default.
pub const DEFAULT_RETAIN_DAYS: u64 = 30;
/// The most entries one query answers.
pub const MAX_QUERY: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// Seconds since the epoch.
    pub utc: u64,
    pub actor: String,
    pub service: String,
    pub transport: String,
    pub rule: String,
    pub layer: String,
    pub call: String,
    /// allowed | approved | denied | expired | failed
    pub outcome: String,
    /// The exit code or HTTP status, when the call ran.
    pub status: Option<i64>,
    pub bytes: u64,
}

impl Entry {
    /// The entry as the window reads it: `utc` as an RFC 3339 time.
    pub fn to_window(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["utc"] = serde_json::Value::String(rfc3339(self.utc));
        v
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `secs` since the epoch as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn rfc3339(secs: u64) -> String {
    let days = (secs / DAY) as i64;
    let rem = secs % DAY;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Seconds since the epoch of an RFC 3339 time (`Z` or a `±HH:MM` offset,
/// fractions of a second dropped).
pub fn parse_rfc3339(s: &str) -> Option<u64> {
    let s = s.trim();
    let num = |a: usize, b: usize| -> Option<i64> {
        let t = s.get(a..b)?;
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    if s.len() < 20 || !matches!(s.as_bytes()[10], b'T' | b't' | b' ') {
        return None;
    }
    let (y, mo, d, h, mi, se) = (
        num(0, 4)?,
        num(5, 7)?,
        num(8, 10)?,
        num(11, 13)?,
        num(14, 16)?,
        num(17, 19)?,
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(r) = rest.strip_prefix('.') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match rest {
        "Z" | "z" => 0,
        o if o.len() == 6 && (o.starts_with('+') || o.starts_with('-')) && &o[3..4] == ":" => {
            let oh: i64 = o[1..3].parse().ok()?;
            let om: i64 = o[4..6].parse().ok()?;
            let v = oh * 3600 + om * 60;
            if o.starts_with('-') {
                -v
            } else {
                v
            }
        }
        _ => return None,
    };
    let t = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset;
    u64::try_from(t).ok()
}

/// What a query asks for.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Query {
    pub since: Option<u64>,
    pub service: Option<String>,
    pub limit: Option<usize>,
}

pub struct AuditLog {
    dir: PathBuf,
    retain_days: u64,
    lock: Mutex<()>,
}

const DAY: u64 = 86_400;

fn file_for(dir: &Path, day: u64) -> PathBuf {
    dir.join(format!("audit-{day}.jsonl"))
}

fn day_of(name: &str) -> Option<u64> {
    name.strip_prefix("audit-")?
        .strip_suffix(".jsonl")?
        .parse()
        .ok()
}

impl AuditLog {
    pub fn new(dir: PathBuf, retain_days: u64) -> AuditLog {
        AuditLog {
            dir,
            retain_days: retain_days.max(1),
            lock: Mutex::new(()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Append `entry`. `secrets` are values that must never appear in it
    /// (the service's token): an entry holding one is written with it
    /// removed.
    pub fn write(&self, entry: &Entry, secrets: &[&str]) -> Result<(), String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        stack_core::owner_only::create_dir(&self.dir).map_err(|e| e.to_string())?;
        let mut line = serde_json::to_string(entry).map_err(|e| e.to_string())?;
        for s in secrets {
            line = crate::http::redact(&line, s);
        }
        let path = file_for(&self.dir, entry.utc / DAY);
        if !path.exists() {
            stack_core::owner_only::write_new(&path, b"").map_err(|e| e.to_string())?;
        }
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        line.push('\n');
        f.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        self.prune(entry.utc / DAY);
        Ok(())
    }

    fn prune(&self, today: u64) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(day) = day_of(&name) {
                if day + self.retain_days < today {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }

    /// Entries, newest first.
    pub fn query(&self, q: &Query) -> Vec<Entry> {
        let limit = q.limit.unwrap_or(200).clamp(1, MAX_QUERY);
        let mut days: Vec<u64> = std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| day_of(&e.file_name().to_string_lossy()))
                    .collect()
            })
            .unwrap_or_default();
        days.sort_unstable_by(|a, b| b.cmp(a));
        let mut out = Vec::new();
        for day in days {
            if q.since.is_some_and(|s| (day + 1) * DAY <= s) {
                break;
            }
            let Ok(text) = std::fs::read_to_string(file_for(&self.dir, day)) else {
                continue;
            };
            let mut entries: Vec<Entry> = text
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .filter(|e: &Entry| q.since.is_none_or(|s| e.utc >= s))
                .filter(|e: &Entry| q.service.as_ref().is_none_or(|s| &e.service == s))
                .collect();
            entries.reverse();
            out.extend(entries);
            if out.len() >= limit {
                break;
            }
        }
        out.truncate(limit);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(utc: u64, service: &str, call: &str) -> Entry {
        Entry {
            utc,
            actor: "you".into(),
            service: service.into(),
            transport: "http".into(),
            rule: "GET /x".into(),
            layer: "baseline".into(),
            call: call.into(),
            outcome: "allowed".into(),
            status: Some(200),
            bytes: 3,
        }
    }

    #[test]
    fn entries_come_back_newest_first_filtered_and_old_days_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::new(dir.path().join("audit"), 2);
        log.write(&entry(DAY * 10, "a", "GET /1"), &[]).unwrap();
        log.write(&entry(DAY * 10 + 5, "b", "GET /2"), &[]).unwrap();
        log.write(&entry(DAY * 11, "a", "GET /3"), &[]).unwrap();
        let all = log.query(&Query::default());
        let calls: Vec<&str> = all.iter().map(|e| e.call.as_str()).collect();
        assert_eq!(calls, ["GET /3", "GET /2", "GET /1"]);
        let a = log.query(&Query {
            service: Some("a".into()),
            limit: Some(1),
            ..Default::default()
        });
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].call, "GET /3");
        log.write(&entry(DAY * 14, "a", "GET /4"), &[]).unwrap();
        let calls: Vec<String> = log
            .query(&Query::default())
            .into_iter()
            .map(|e| e.call)
            .collect();
        assert_eq!(calls, ["GET /4"]);
    }

    #[test]
    fn times_go_both_ways_as_rfc3339() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_764_633_600), "2025-12-02T00:00:00Z");
        assert_eq!(parse_rfc3339("2025-12-02T00:00:00Z"), Some(1_764_633_600));
        assert_eq!(
            parse_rfc3339("2025-12-02T01:00:00.123+01:00"),
            Some(1_764_633_600)
        );
        assert_eq!(
            parse_rfc3339("2024-02-29T12:00:00Z")
                .map(rfc3339)
                .as_deref(),
            Some("2024-02-29T12:00:00Z")
        );
        assert!(parse_rfc3339("yesterday").is_none());
    }

    #[test]
    fn a_secret_never_reaches_the_audit_file() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::new(dir.path().join("audit"), 2);
        log.write(
            &entry(DAY, "a", "GET /x?q=tok-SECRET-123"),
            &["tok-SECRET-123"],
        )
        .unwrap();
        let text = std::fs::read_to_string(file_for(&dir.path().join("audit"), 1)).unwrap();
        assert!(!text.contains("tok-SECRET-123"));
        assert!(text.contains(crate::http::REDACTED));
    }
}
