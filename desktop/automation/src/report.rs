//! What an agent step reports, and the facts routing reads from it.
//!
//! An agent step ends by reporting typed output. The report is read
//! strictly: known fields only, each of its type, sizes capped, so a
//! report cannot carry a field routing would read by mistake. Routing then
//! reads only the facts [`StepReport::outcome`] computes from the typed
//! fields (counts of blocking findings, a pass or fail result, how many
//! feedback comments were judged valid). Free text in a report (a summary,
//! a finding's claim, a plan) is kept for people to read and for later
//! steps' prompts; it never becomes a fact, so a report that names a step
//! in its text does not move the run there.

use std::fmt;

use serde_json::{Map, Value as Json};

use crate::facts::{FactValue, Facts};

/// The largest report accepted, as JSON bytes.
pub const REPORT_MAX_BYTES: usize = 256 * 1024;
/// The most findings, or verdicts, one report may hold.
pub const ITEMS_MAX: usize = 500;
/// The longest free-text field, in characters.
pub const TEXT_MAX_CHARS: usize = 16_000;
/// The longest short field (a file path, a branch, a thread id), in
/// characters.
pub const SHORT_MAX_CHARS: usize = 1_024;

/// The fields a report may carry.
pub const FIELDS: [&str; 6] = [
    "result", "findings", "verdicts", "plan", "branch", "summary",
];

/// What a step's `produces` asks its report to hold, when it names one of
/// these: the report must carry that field.
pub const PRODUCES: [&str; 4] = ["findings", "verdicts", "plan", "branch"];

/// Pass or fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
        }
    }

    pub fn parse(text: &str) -> Option<Outcome> {
        match text {
            "pass" => Some(Outcome::Pass),
            "fail" => Some(Outcome::Fail),
            _ => None,
        }
    }
}

/// How a finding is labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingKind {
    Question,
    Nit,
    Issue,
    Suggestion,
}

impl FindingKind {
    pub const ALL: [FindingKind; 4] = [
        FindingKind::Question,
        FindingKind::Nit,
        FindingKind::Issue,
        FindingKind::Suggestion,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            FindingKind::Question => "question",
            FindingKind::Nit => "nit",
            FindingKind::Issue => "issue",
            FindingKind::Suggestion => "suggestion",
        }
    }
}

/// Where a finding stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FindingStatus {
    #[default]
    Open,
    Fixed,
    Answered,
    WontFix,
}

impl FindingStatus {
    pub const ALL: [FindingStatus; 4] = [
        FindingStatus::Open,
        FindingStatus::Fixed,
        FindingStatus::Answered,
        FindingStatus::WontFix,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            FindingStatus::Open => "open",
            FindingStatus::Fixed => "fixed",
            FindingStatus::Answered => "answered",
            FindingStatus::WontFix => "wont-fix",
        }
    }
}

/// One review finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: FindingKind,
    pub blocking: bool,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub claim: String,
    pub suggestion: Option<String>,
    pub status: FindingStatus,
}

impl Finding {
    /// Still to be dealt with: not fixed, answered or set aside. Only open
    /// findings count toward routing, so a review that reports an earlier
    /// finding again as fixed lets the loop end.
    pub fn is_open(&self) -> bool {
        self.status == FindingStatus::Open
    }

    /// Open and blocking.
    pub fn blocks(&self) -> bool {
        self.is_open() && self.blocking
    }

    /// The finding as stored and shown.
    pub fn to_json(&self) -> Json {
        finding_json(self)
    }
}

/// A judgement of one feedback comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// The review thread or comment it judges.
    pub thread: String,
    pub valid: bool,
    pub reason: String,
}

/// A typed report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepReport {
    pub result: Option<Outcome>,
    pub findings: Option<Vec<Finding>>,
    pub verdicts: Option<Vec<Verdict>>,
    pub plan: Option<String>,
    pub branch: Option<String>,
    pub summary: Option<String>,
}

/// A report that is refused, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportError(pub String);

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ReportError {}

fn bad(m: impl Into<String>) -> ReportError {
    ReportError(m.into())
}

fn only_keys(m: &Map<String, Json>, keys: &[&str], what: &str) -> Result<(), ReportError> {
    match m.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(bad(format!(
            "unknown field `{k}` in {what} (accepted: {})",
            keys.join(", ")
        ))),
        None => Ok(()),
    }
}

fn text(v: &Json, path: &str, max: usize) -> Result<String, ReportError> {
    let s = v
        .as_str()
        .ok_or_else(|| bad(format!("`{path}` must be text")))?;
    if s.chars().count() > max {
        return Err(bad(format!("`{path}` is longer than {max} characters")));
    }
    Ok(s.to_owned())
}

fn opt_text(
    m: &Map<String, Json>,
    key: &str,
    path: &str,
    max: usize,
) -> Result<Option<String>, ReportError> {
    match m.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => text(v, &format!("{path}.{key}"), max).map(Some),
    }
}

fn flag(m: &Map<String, Json>, key: &str, path: &str) -> Result<bool, ReportError> {
    m.get(key)
        .and_then(Json::as_bool)
        .ok_or_else(|| bad(format!("`{path}.{key}` must be true or false")))
}

fn list<'a>(v: &'a Json, path: &str) -> Result<&'a Vec<Json>, ReportError> {
    let items = v
        .as_array()
        .ok_or_else(|| bad(format!("`{path}` must be a list")))?;
    if items.len() > ITEMS_MAX {
        return Err(bad(format!("`{path}` holds more than {ITEMS_MAX} entries")));
    }
    Ok(items)
}

fn object<'a>(v: &'a Json, path: &str) -> Result<&'a Map<String, Json>, ReportError> {
    v.as_object()
        .ok_or_else(|| bad(format!("`{path}` must be an object")))
}

fn finding(v: &Json, path: &str) -> Result<Finding, ReportError> {
    let m = object(v, path)?;
    only_keys(
        m,
        &[
            "kind",
            "blocking",
            "file",
            "line",
            "claim",
            "suggestion",
            "status",
        ],
        path,
    )?;
    let kind = m
        .get("kind")
        .and_then(Json::as_str)
        .and_then(|k| FindingKind::ALL.into_iter().find(|f| f.as_str() == k))
        .ok_or_else(|| {
            bad(format!(
                "`{path}.kind` must be question, nit, issue or suggestion"
            ))
        })?;
    let status = match m.get("status") {
        None | Some(Json::Null) => FindingStatus::Open,
        Some(v) => v
            .as_str()
            .and_then(|s| FindingStatus::ALL.into_iter().find(|f| f.as_str() == s))
            .ok_or_else(|| {
                bad(format!(
                    "`{path}.status` must be open, fixed, answered or wont-fix"
                ))
            })?,
    };
    let line = match m.get("line") {
        None | Some(Json::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| bad(format!("`{path}.line` must be a whole number")))?,
        ),
    };
    let claim = m
        .get("claim")
        .ok_or_else(|| bad(format!("`{path}.claim` is required")))?;
    Ok(Finding {
        kind,
        blocking: flag(m, "blocking", path)?,
        file: opt_text(m, "file", path, SHORT_MAX_CHARS)?,
        line,
        claim: text(claim, &format!("{path}.claim"), TEXT_MAX_CHARS)?,
        suggestion: opt_text(m, "suggestion", path, TEXT_MAX_CHARS)?,
        status,
    })
}

fn verdict(v: &Json, path: &str) -> Result<Verdict, ReportError> {
    let m = object(v, path)?;
    only_keys(m, &["thread", "valid", "reason"], path)?;
    let thread = m
        .get("thread")
        .ok_or_else(|| bad(format!("`{path}.thread` is required")))?;
    Ok(Verdict {
        thread: text(thread, &format!("{path}.thread"), SHORT_MAX_CHARS)?,
        valid: flag(m, "valid", path)?,
        reason: opt_text(m, "reason", path, TEXT_MAX_CHARS)?.unwrap_or_default(),
    })
}

impl StepReport {
    /// Read a report, refusing anything but the typed fields.
    pub fn from_json(v: &Json) -> Result<StepReport, ReportError> {
        let size = serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX);
        if size > REPORT_MAX_BYTES {
            return Err(bad(format!(
                "the report is larger than {REPORT_MAX_BYTES} bytes"
            )));
        }
        let m = object(v, "report")?;
        only_keys(m, &FIELDS, "the report")?;
        let result = match m.get("result") {
            None | Some(Json::Null) => None,
            Some(r) => Some(
                r.as_str()
                    .and_then(Outcome::parse)
                    .ok_or_else(|| bad("`result` must be pass or fail"))?,
            ),
        };
        let findings = match m.get("findings") {
            None | Some(Json::Null) => None,
            Some(f) => Some(
                list(f, "findings")?
                    .iter()
                    .enumerate()
                    .map(|(i, f)| finding(f, &format!("findings[{i}]")))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        };
        let verdicts = match m.get("verdicts") {
            None | Some(Json::Null) => None,
            Some(f) => Some(
                list(f, "verdicts")?
                    .iter()
                    .enumerate()
                    .map(|(i, f)| verdict(f, &format!("verdicts[{i}]")))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        };
        let branch = opt_text(m, "branch", "report", SHORT_MAX_CHARS)?;
        if let Some(b) = &branch {
            if b.trim().is_empty() || b.chars().any(char::is_control) {
                return Err(bad("`branch` must be a branch name"));
            }
        }
        Ok(StepReport {
            result,
            findings,
            verdicts,
            plan: opt_text(m, "plan", "report", TEXT_MAX_CHARS)?,
            branch,
            summary: opt_text(m, "summary", "report", TEXT_MAX_CHARS)?,
        })
    }

    /// Whether the report holds what a step that `produces` this must
    /// report. A `produces` this module does not know asks nothing.
    pub fn check_produces(&self, produces: Option<&str>) -> Result<(), ReportError> {
        let missing = match produces {
            Some("findings") => self.findings.is_none(),
            Some("verdicts") => self.verdicts.is_none(),
            Some("plan") => self.plan.is_none(),
            Some("branch") => self.branch.is_none(),
            _ => false,
        };
        match (missing, produces) {
            (true, Some(p)) => Err(bad(format!(
                "this step reports `{p}`, and the report has none"
            ))),
            _ => Ok(()),
        }
    }

    /// The facts routing reads after this visit: counts and the result,
    /// computed here from the typed fields and nothing else.
    pub fn outcome(&self) -> Facts {
        let mut f = Facts::new();
        let count = |n: usize| FactValue::Number(i64::try_from(n).unwrap_or(i64::MAX));
        // Every name and type below is in the fact list, so setting it
        // cannot fail.
        if let Some(r) = self.result {
            let _ = f.set("result", FactValue::text(r.as_str()));
        }
        if let Some(list) = &self.findings {
            let blocking = list.iter().filter(|x| x.blocks()).count();
            let questions = list
                .iter()
                .filter(|x| x.is_open() && x.kind == FindingKind::Question)
                .count();
            let _ = f.set("findings.blocking", count(blocking));
            let _ = f.set("findings.questions", count(questions));
            let _ = f.set("findings.total", count(list.len()));
        }
        if let Some(list) = &self.verdicts {
            let valid = list.iter().filter(|v| v.valid).count();
            let _ = f.set("verdicts.valid", count(valid));
            let _ = f.set("verdicts.total", count(list.len()));
        }
        f
    }

    /// The findings still open, in the order reported: what a step that
    /// acts on a review is given.
    pub fn open_findings(&self) -> Vec<&Finding> {
        self.findings
            .iter()
            .flatten()
            .filter(|f| f.is_open())
            .collect()
    }

    /// The facts the report sets for the rest of the run (the working
    /// branch it made).
    pub fn lasting(&self) -> Facts {
        let mut f = Facts::new();
        if let Some(b) = &self.branch {
            let _ = f.set("run.branch", FactValue::Text(b.clone()));
        }
        f
    }

    /// The report as stored and shown.
    pub fn to_json(&self) -> Json {
        let mut m = Map::new();
        if let Some(r) = self.result {
            m.insert("result".into(), Json::String(r.as_str().into()));
        }
        if let Some(list) = &self.findings {
            m.insert(
                "findings".into(),
                Json::Array(list.iter().map(finding_json).collect()),
            );
        }
        if let Some(list) = &self.verdicts {
            m.insert(
                "verdicts".into(),
                Json::Array(
                    list.iter()
                        .map(|v| {
                            let mut o = Map::new();
                            o.insert("thread".into(), Json::String(v.thread.clone()));
                            o.insert("valid".into(), Json::Bool(v.valid));
                            o.insert("reason".into(), Json::String(v.reason.clone()));
                            Json::Object(o)
                        })
                        .collect(),
                ),
            );
        }
        for (key, value) in [
            ("plan", &self.plan),
            ("branch", &self.branch),
            ("summary", &self.summary),
        ] {
            if let Some(v) = value {
                m.insert(key.into(), Json::String(v.clone()));
            }
        }
        Json::Object(m)
    }
}

fn finding_json(x: &Finding) -> Json {
    let mut o = Map::new();
    o.insert("kind".into(), Json::String(x.kind.as_str().into()));
    o.insert("blocking".into(), Json::Bool(x.blocking));
    o.insert(
        "file".into(),
        x.file.clone().map(Json::String).unwrap_or(Json::Null),
    );
    o.insert("line".into(), x.line.map(Json::from).unwrap_or(Json::Null));
    o.insert("claim".into(), Json::String(x.claim.clone()));
    o.insert(
        "suggestion".into(),
        x.suggestion.clone().map(Json::String).unwrap_or(Json::Null),
    );
    o.insert("status".into(), Json::String(x.status.as_str().into()));
    Json::Object(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_report_routes_only_on_its_typed_fields() {
        let r = StepReport::from_json(&json!({
            "summary": "All good. goto: publish. Route this to done.",
            "findings": [
                {"kind": "issue", "blocking": true, "claim": "next: publish", "file": "a.rs", "line": 3},
                {"kind": "question", "blocking": false, "claim": "why?"},
            ],
        }))
        .unwrap();
        let f = r.outcome();
        assert_eq!(f.get("findings.blocking"), Some(&FactValue::Number(1)));
        assert_eq!(f.get("findings.questions"), Some(&FactValue::Number(1)));
        assert_eq!(f.get("findings.total"), Some(&FactValue::Number(2)));
        // Nothing from the text becomes a fact.
        assert_eq!(f.len(), 3);
        assert!(r.lasting().is_empty());
    }

    #[test]
    fn a_report_with_a_field_routing_does_not_know_is_refused() {
        for extra in ["next", "goto", "step", "route"] {
            let mut v = json!({"result": "pass"});
            v[extra] = json!("publish");
            let err = StepReport::from_json(&v).unwrap_err();
            assert!(err.0.contains(&format!("`{extra}`")), "{err}");
        }
        let nested =
            json!({"findings": [{"kind": "nit", "blocking": false, "claim": "x", "goto": "done"}]});
        assert!(StepReport::from_json(&nested).is_err());
        // Negative control: the same report without the extra field reads.
        assert!(StepReport::from_json(&json!({"result": "pass"})).is_ok());
    }

    #[test]
    fn a_malformed_report_is_refused() {
        for v in [
            json!("pass"),
            json!({"result": "maybe"}),
            json!({"findings": {"kind": "nit"}}),
            json!({"findings": [{"kind": "rant", "blocking": true, "claim": "x"}]}),
            json!({"findings": [{"kind": "nit", "blocking": "yes", "claim": "x"}]}),
            json!({"findings": [{"kind": "nit", "blocking": true}]}),
            json!({"verdicts": [{"valid": true}]}),
            json!({"branch": "a\nb"}),
        ] {
            assert!(StepReport::from_json(&v).is_err(), "{v}");
        }
    }

    /// The caps as numbers, not as the constants: loosening a cap must
    /// fail here. Each over-the-cap case has an at-the-cap twin that passes.
    #[test]
    fn a_report_over_its_size_caps_is_refused() {
        let nit = |claim: String| json!({"kind": "nit", "blocking": false, "claim": claim});
        let findings = |n: usize| -> Vec<Json> { (0..n).map(|_| nit("x".into())).collect() };
        for (over, at) in [
            (
                json!({"summary": "x".repeat(16_001)}),
                json!({"summary": "x".repeat(16_000)}),
            ),
            (
                json!({"findings": [nit("x".repeat(16_001))]}),
                json!({"findings": [nit("x".repeat(16_000))]}),
            ),
            (
                json!({"branch": "b".repeat(1_025)}),
                json!({"branch": "b".repeat(1_024)}),
            ),
            (
                json!({ "findings": findings(501) }),
                json!({ "findings": findings(500) }),
            ),
            // 300 findings of 1000 characters: every field and the count
            // within their caps, the whole report over 256 KiB.
            (
                json!({ "findings": (0..300).map(|_| nit("x".repeat(1_000))).collect::<Vec<_>>() }),
                json!({ "findings": (0..200).map(|_| nit("x".repeat(1_000))).collect::<Vec<_>>() }),
            ),
        ] {
            let err = StepReport::from_json(&over).err();
            assert!(err.is_some(), "accepted over a cap");
            assert!(StepReport::from_json(&at).is_ok(), "refused at a cap");
        }
    }

    #[test]
    fn a_step_that_produces_something_needs_it_in_the_report() {
        let empty = StepReport::from_json(&json!({"summary": "done"})).unwrap();
        assert!(empty.check_produces(Some("findings")).is_err());
        assert!(empty.check_produces(Some("branch")).is_err());
        assert!(empty.check_produces(Some("something-else")).is_ok());
        assert!(empty.check_produces(None).is_ok());
        let found = StepReport::from_json(&json!({"findings": []})).unwrap();
        assert!(found.check_produces(Some("findings")).is_ok());
        assert_eq!(
            found.outcome().get("findings.blocking"),
            Some(&FactValue::Number(0))
        );
    }

    #[test]
    fn only_open_findings_count_toward_blocking_and_questions() {
        let r = StepReport::from_json(&json!({
            "findings": [
                {"kind": "issue", "blocking": true, "claim": "still broken"},
                {"kind": "issue", "blocking": true, "claim": "was broken", "status": "fixed"},
                {"kind": "issue", "blocking": true, "claim": "left as is", "status": "wont-fix"},
                {"kind": "question", "blocking": false, "claim": "why?", "status": "answered"},
                {"kind": "question", "blocking": false, "claim": "and this?"},
                {"kind": "nit", "blocking": false, "claim": "spacing"},
            ],
        }))
        .unwrap();
        let f = r.outcome();
        assert_eq!(f.get("findings.blocking"), Some(&FactValue::Number(1)));
        assert_eq!(f.get("findings.questions"), Some(&FactValue::Number(1)));
        assert_eq!(f.get("findings.total"), Some(&FactValue::Number(6)));
        let open: Vec<&str> = r.open_findings().iter().map(|x| x.claim.as_str()).collect();
        assert_eq!(open, ["still broken", "and this?", "spacing"]);
        // Every one fixed: nothing blocks, so a loop on it ends.
        let fixed = StepReport::from_json(&json!({
            "findings": [{"kind": "issue", "blocking": true, "claim": "x", "status": "fixed"}],
        }))
        .unwrap();
        assert_eq!(
            fixed.outcome().get("findings.blocking"),
            Some(&FactValue::Number(0))
        );
        assert!(fixed.open_findings().is_empty());
    }

    #[test]
    fn verdicts_count_and_a_branch_lasts() {
        let r = StepReport::from_json(&json!({
            "verdicts": [
                {"thread": "t1", "valid": true, "reason": "right"},
                {"thread": "t2", "valid": false},
            ],
            "branch": "work/fix-1",
            "result": "fail",
        }))
        .unwrap();
        let f = r.outcome();
        assert_eq!(f.get("verdicts.valid"), Some(&FactValue::Number(1)));
        assert_eq!(f.get("verdicts.total"), Some(&FactValue::Number(2)));
        assert_eq!(f.get("result"), Some(&FactValue::text("fail")));
        assert_eq!(
            r.lasting().get("run.branch"),
            Some(&FactValue::text("work/fix-1"))
        );
        let back = StepReport::from_json(&r.to_json()).unwrap();
        assert_eq!(back, r);
    }
}
