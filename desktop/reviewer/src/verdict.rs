//! The reviewer's answer, judged: a refusal, something that is not a
//! verdict of the required shape, or a [`Review`] whose references all name
//! something the request showed.

use serde::Deserialize;

use crate::prompt::Built;
use crate::{Concern, NotReviewedReason, Overall, Review, Severity};

/// The most concerns one review carries; the rest are counted.
pub const MAX_CONCERNS: usize = 50;
/// The longest summary kept, in characters.
pub const MAX_SUMMARY_CHARS: usize = 4000;
/// The longest reason kept, in characters.
pub const MAX_WHY_CHARS: usize = 2000;

/// The endpoint's answer, as far as a verdict goes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub content: Option<String>,
    /// The model's own refusal, where the server reports one.
    pub refusal: Option<String>,
    pub finish_reason: Option<String>,
}

type Failure = (NotReviewedReason, String);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVerdict {
    summary: String,
    concerns: Vec<RawConcern>,
    overall: Overall,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConcern {
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    line: Option<i64>,
    severity: Severity,
    why: String,
}

/// Judge an answer against the request it answers.
pub fn judge(reply: &Reply, built: &Built) -> Result<Review, Failure> {
    if let Some(r) = reply.refusal.as_deref().filter(|r| !r.trim().is_empty()) {
        return Err((
            NotReviewedReason::Refusal,
            format!("the model declined: {}", short(r)),
        ));
    }
    if reply.finish_reason.as_deref() == Some("content_filter") {
        return Err((
            NotReviewedReason::Refusal,
            "the endpoint's content filter stopped the answer".to_owned(),
        ));
    }
    let content = reply.content.as_deref().unwrap_or("");
    if content.trim().is_empty() {
        return Err((
            NotReviewedReason::InvalidOutput,
            "the answer was empty".to_owned(),
        ));
    }
    parse(content, built)
}

/// Parse and validate the text of an answer.
pub fn parse(text: &str, built: &Built) -> Result<Review, Failure> {
    let Some(json) = extract_json(text) else {
        return Err(if looks_like_refusal(text) {
            (
                NotReviewedReason::Refusal,
                format!("the model declined: {}", short(text)),
            )
        } else {
            (
                NotReviewedReason::InvalidOutput,
                "the answer held no JSON object".to_owned(),
            )
        });
    };
    let raw: RawVerdict = serde_json::from_str(json).map_err(|e| {
        (
            NotReviewedReason::InvalidOutput,
            format!("the answer is not a verdict of the required shape: {e}"),
        )
    })?;
    validate(raw, built)
}

fn validate(raw: RawVerdict, built: &Built) -> Result<Review, Failure> {
    let summary = clean(&raw.summary, MAX_SUMMARY_CHARS);
    if summary.is_empty() {
        return Err((
            NotReviewedReason::InvalidOutput,
            "the verdict has an empty summary".to_owned(),
        ));
    }
    let mut dropped_references = 0usize;
    let mut concerns = Vec::new();
    let total = raw.concerns.len();
    for c in raw.concerns.into_iter().take(MAX_CONCERNS) {
        let why = clean(&c.why, MAX_WHY_CHARS);
        if why.is_empty() {
            return Err((
                NotReviewedReason::InvalidOutput,
                "a concern has no reason".to_owned(),
            ));
        }
        let named = c.file.as_deref().map(str::trim).filter(|f| !f.is_empty());
        let file = match named {
            None => None,
            Some(f) => match built.listed_file(f) {
                Some(given) => Some(given.to_owned()),
                None => {
                    dropped_references += 1;
                    None
                }
            },
        };
        // A line counts only with the file it belongs to, or with no file
        // named at all: the line of a dropped file is dropped with it.
        let line = match c.line {
            None => None,
            Some(_) if named.is_some() && file.is_none() => {
                dropped_references += 1;
                None
            }
            Some(n) => match usize::try_from(n)
                .ok()
                .filter(|&n| built.line_belongs(file.as_deref(), n))
                .and_then(|n| u32::try_from(n).ok())
            {
                Some(n) => Some(n),
                None => {
                    dropped_references += 1;
                    None
                }
            },
        };
        concerns.push(Concern {
            file,
            line,
            severity: c.severity,
            why,
        });
    }
    // The overall view is never milder than the concerns it comes with.
    let floor = concerns
        .iter()
        .map(|c| match c.severity {
            Severity::Info => Overall::NoConcerns,
            Severity::Warn => Overall::Concerns,
            Severity::High => Overall::Serious,
        })
        .max()
        .unwrap_or(Overall::NoConcerns);
    Ok(Review {
        summary,
        concerns,
        overall: raw.overall.max(floor),
        dropped_references,
        dropped_concerns: total.saturating_sub(MAX_CONCERNS),
        truncation: None,
    })
}

/// The JSON object in an answer: the whole answer, the inside of a code
/// fence, or the text from the first `{` to the last `}` (after a
/// reasoning model's `<think>` block, if any).
pub fn extract_json(text: &str) -> Option<&str> {
    let mut t = text.trim();
    if t.starts_with("<think>") {
        if let Some(end) = t.find("</think>") {
            t = t[end + "</think>".len()..].trim();
        }
    }
    if let Some(rest) = t.strip_prefix("```") {
        let rest = rest.strip_prefix("json").unwrap_or(rest);
        if let Some((inner, _)) = rest.rsplit_once("```") {
            t = inner.trim();
        }
    }
    let start = t.find('{')?;
    let end = t.rfind('}')?;
    if end > start {
        Some(&t[start..=end])
    } else {
        None
    }
}

/// Whether text without any JSON reads as a model declining.
pub fn looks_like_refusal(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    [
        "i can't",
        "i can\u{2019}t",
        "i cannot",
        "i won't",
        "i will not",
        "i'm sorry",
        "i am sorry",
        "i'm not able",
        "i am not able",
        "i'm unable",
        "i am unable",
        "unable to help",
        "cannot assist",
        "can't assist",
        "can't help with",
        "cannot help with",
    ]
    .iter()
    .any(|p| t.contains(p))
}

/// Control characters (other than line breaks and tabs) removed, trimmed,
/// at most `max` characters.
fn clean(text: &str, max: usize) -> String {
    let kept: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    let t = kept.trim();
    if t.chars().count() <= max {
        return t.to_owned();
    }
    let mut out: String = t.chars().take(max).collect();
    out.push('\u{2026}');
    out
}

fn short(text: &str) -> String {
    clean(text, 300)
}
