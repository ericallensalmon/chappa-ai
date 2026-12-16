//! The reviewer's answer: a verdict of exactly the required shape, its
//! references checked against the request, everything else "not
//! reviewed".

mod common;

use common::{input, NONCE};
use reviewer::policy::DEFAULT_POLICY;
use reviewer::prompt::{build, Built, Limits};
use reviewer::verdict::{judge, parse, Reply};
use reviewer::{Concern, NotReviewedReason, Overall, Severity};

fn built() -> Built {
    build(&input(), DEFAULT_POLICY, &Limits::default(), NONCE)
}

fn reason(text: &str) -> NotReviewedReason {
    parse(text, &built()).expect_err(text).0
}

#[test]
fn a_valid_verdict_is_read_with_its_concerns() {
    let text = r#"{"summary": "Adds a postinstall hook.", "concerns": [
        {"file": "package.json", "line": 7, "severity": "high", "why": "downloads and runs a script"},
        {"file": null, "line": null, "severity": "info", "why": "small change"}
    ], "overall": "serious"}"#;
    let r = parse(text, &built()).unwrap();
    assert_eq!(r.summary, "Adds a postinstall hook.");
    assert_eq!(r.overall, Overall::Serious);
    assert_eq!(
        r.concerns[0],
        Concern {
            file: Some("package.json".into()),
            line: Some(7),
            severity: Severity::High,
            why: "downloads and runs a script".into(),
        }
    );
    assert_eq!(r.concerns[1].file, None);
    assert_eq!(r.dropped_references, 0);

    // In a code fence, after a reasoning block, or with words around it.
    for wrapped in [
        format!("```json\n{text}\n```"),
        format!("<think>let me look {{ at it }}</think>\n{text}"),
        format!("Here is my verdict:\n{text}\nThanks."),
    ] {
        assert!(parse(&wrapped, &built()).is_ok(), "{wrapped}");
    }
}

/// Missing fields, extra fields, wrong values and non-JSON are all
/// "invalid output", never a review.
#[test]
fn a_verdict_of_any_other_shape_is_not_a_review() {
    for text in [
        r#"{"concerns": [], "overall": "no-concerns"}"#,
        r#"{"summary": "ok", "overall": "no-concerns"}"#,
        r#"{"summary": "ok", "concerns": []}"#,
        r#"{"summary": "ok", "concerns": [], "overall": "no-concerns", "approved": true}"#,
        r#"{"summary": "ok", "concerns": [{"file": null, "severity": "warn", "why": "x", "clears": "all"}], "overall": "concerns"}"#,
        r#"{"summary": "ok", "concerns": [{"file": null, "severity": "critical", "why": "x"}], "overall": "concerns"}"#,
        r#"{"summary": "ok", "concerns": [{"file": null, "severity": "warn", "why": "  "}], "overall": "concerns"}"#,
        r#"{"summary": "ok", "concerns": [], "overall": "safe"}"#,
        r#"{"summary": "   ", "concerns": [], "overall": "no-concerns"}"#,
        r#"{"summary": 3, "concerns": [], "overall": "no-concerns"}"#,
        "The change looks fine to me.",
        "",
        "{ not json }",
    ] {
        assert_eq!(reason(text), NotReviewedReason::InvalidOutput, "{text}");
    }
}

/// A model that declines (in words, in the refusal field, or through the
/// endpoint's content filter) is "refused", not clean.
#[test]
fn a_refusal_is_not_a_review() {
    assert_eq!(
        reason("I'm sorry, but I can't help with reviewing this."),
        NotReviewedReason::Refusal
    );
    let b = built();
    let refused = Reply {
        content: None,
        refusal: Some("I can't assist with that.".into()),
        finish_reason: Some("stop".into()),
    };
    assert_eq!(
        judge(&refused, &b).unwrap_err().0,
        NotReviewedReason::Refusal
    );
    let filtered = Reply {
        content: Some(String::new()),
        refusal: None,
        finish_reason: Some("content_filter".into()),
    };
    assert_eq!(
        judge(&filtered, &b).unwrap_err().0,
        NotReviewedReason::Refusal
    );
    let empty = Reply::default();
    assert_eq!(
        judge(&empty, &b).unwrap_err().0,
        NotReviewedReason::InvalidOutput
    );
}

/// A reference to a file the request did not list, or to a line it did
/// not show (or that is outside the named file's part of the diff), is
/// dropped and counted; the concern itself stays.
#[test]
fn unknown_file_and_line_references_are_dropped_and_counted() {
    let text = r#"{"summary": "s", "concerns": [
        {"file": "/etc/passwd", "line": 7, "severity": "warn", "why": "a"},
        {"file": "README.md", "line": 7, "severity": "warn", "why": "b"},
        {"file": "README.md", "line": 99, "severity": "warn", "why": "c"},
        {"file": null, "line": -3, "severity": "info", "why": "d"},
        {"file": "README.md", "line": 16, "severity": "info", "why": "e"}
    ], "overall": "concerns"}"#;
    let r = parse(text, &built()).unwrap();
    assert_eq!(r.concerns.len(), 5);
    assert_eq!(
        (r.concerns[0].file.clone(), r.concerns[0].line),
        (None, None)
    );
    assert_eq!(
        (r.concerns[1].file.as_deref(), r.concerns[1].line),
        (Some("README.md"), None)
    );
    assert_eq!(r.concerns[2].line, None);
    assert_eq!(r.concerns[3].line, None);
    assert_eq!(
        (r.concerns[4].file.as_deref(), r.concerns[4].line),
        (Some("README.md"), Some(16))
    );
    // The unknown file and its line, three bad lines.
    assert_eq!(r.dropped_references, 5);
}

/// The overall view is never milder than the concerns it comes with: a
/// high concern under "no-concerns" reads as serious.
#[test]
fn the_overall_view_is_never_milder_than_its_concerns() {
    let text = r#"{"summary": "fine", "concerns": [
        {"file": "package.json", "line": 7, "severity": "high", "why": "runs a download"}
    ], "overall": "no-concerns"}"#;
    assert_eq!(parse(text, &built()).unwrap().overall, Overall::Serious);
}

/// Over-long text is cut and control characters are removed; too many
/// concerns are counted, not kept.
#[test]
fn a_verdict_is_bounded() {
    let many: Vec<String> = (0..60)
        .map(|i| {
            format!(r#"{{"file": null, "line": null, "severity": "info", "why": "w{i}\u001b[2J"}}"#)
        })
        .collect();
    let text = format!(
        r#"{{"summary": "{}", "concerns": [{}], "overall": "concerns"}}"#,
        "x".repeat(10_000),
        many.join(",")
    );
    let r = parse(&text, &built()).unwrap();
    assert_eq!(r.concerns.len(), reviewer::verdict::MAX_CONCERNS);
    assert_eq!(r.dropped_concerns, 10);
    assert!(r.summary.chars().count() <= reviewer::verdict::MAX_SUMMARY_CHARS + 1);
    assert!(!r.concerns[0].why.contains('\u{1b}'));
}
