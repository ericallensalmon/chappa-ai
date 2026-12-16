//! An optional change reviewer: a model on an OpenAI-compatible chat
//! endpoint reads a change (an agent's push, a trust prompt, a dependency
//! change) and adds a summary and concerns beside the app's fixed checks.
//!
//! The rules this crate keeps:
//! - The model gets no tools: text in, one JSON verdict out.
//! - Everything from the repository is passed as line-numbered data between
//!   marker lines carrying a fresh random nonce, labelled untrusted, with
//!   any marker-like text inside it escaped.
//! - The verdict is validated strictly; references to files or lines that
//!   were not in the request are dropped and counted.
//! - A failure of any kind is [`ReviewOutcome::NotReviewed`], never a
//!   clean review.
//! - Combining the review with the fixed checks can only add
//!   ([`merge::Assessment`]): nothing the reviewer says removes or lowers a
//!   fixed finding.

pub mod endpoint;
pub mod merge;
pub mod policy;
pub mod prompt;
pub mod verdict;

use serde::{Deserialize, Serialize};

/// What kind of change is reviewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeKind {
    /// An agent's work about to be committed and pushed as the person.
    Push,
    /// A project's definitions the person is asked to trust.
    Trust,
    /// A change of a project's dependencies.
    Dependency,
}

impl ChangeKind {
    pub fn word(self) -> &'static str {
        match self {
            ChangeKind::Push => "push of an agent's work",
            ChangeKind::Trust => "trust prompt for a project's definitions",
            ChangeKind::Dependency => "dependency change",
        }
    }
}

/// One file the change touches and what it is (`script`, `ci workflow`,
/// `manifest`, `source`, ...), as the app classified it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub role: String,
}

/// How serious a concern or a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warn,
    High,
}

/// A finding of the app's own fixed checks (secret scan, hook detection,
/// ...). The reviewer is shown these and can never remove one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FixedFinding {
    /// Which check raised it.
    pub check: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub severity: Severity,
    pub detail: String,
}

/// The change as the reviewer is asked about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewInput {
    pub kind: ChangeKind,
    pub files: Vec<ChangedFile>,
    /// The diff (or, for content without history, the content itself).
    pub diff: String,
    pub fixed_findings: Vec<FixedFinding>,
    /// A short description of the project (its name, what it is). Comes
    /// from the repository, so it is passed as untrusted data too.
    pub context: String,
}

/// One concern the reviewer raised, after validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Concern {
    /// One of the request's files, or none for a concern about the whole
    /// change (or one whose reference was dropped).
    pub file: Option<String>,
    /// A line number of the diff as the request numbered it.
    pub line: Option<u32>,
    pub severity: Severity,
    pub why: String,
}

/// The reviewer's overall view. Advisory: it never lowers what the fixed
/// checks found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Overall {
    NoConcerns,
    Concerns,
    Serious,
}

/// What of the change the reviewer did not see.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Truncation {
    /// Diff lines sent, of all of them.
    pub shown_lines: usize,
    pub total_lines: usize,
    /// Bytes of the diff left out.
    pub omitted_bytes: usize,
    /// Files left out of the list.
    pub omitted_files: usize,
    /// The project context was cut.
    pub context_cut: bool,
}

/// A review that came back and passed validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub summary: String,
    pub concerns: Vec<Concern>,
    pub overall: Overall,
    /// File or line references that named nothing in the request and were
    /// dropped (the concern itself is kept).
    pub dropped_references: usize,
    /// Concerns beyond the most a review may carry.
    pub dropped_concerns: usize,
    /// Set when the reviewer saw only part of the change.
    pub truncation: Option<Truncation>,
}

/// Why there is no review. Each is shown as "not reviewed", never as clean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotReviewedReason {
    /// The reviewer is turned off.
    Off,
    /// The endpoint is not approved with the person's key.
    NotApproved,
    /// The endpoint's settings cannot be used (no model, a bad address).
    NotConfigured,
    Timeout,
    /// The endpoint could not be reached.
    Unreachable,
    /// The endpoint answered with an error status.
    HttpError,
    /// The model declined to review.
    Refusal,
    /// The answer was not a verdict of the required shape.
    InvalidOutput,
}

/// The result of asking for a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ReviewOutcome {
    Reviewed(Review),
    #[serde(rename_all = "camelCase")]
    NotReviewed {
        reason: NotReviewedReason,
        detail: String,
        /// Set when the request had to cut the change, so the person knows
        /// even a failed review would not have seen all of it.
        truncation: Option<Truncation>,
    },
}

impl ReviewOutcome {
    pub fn not_reviewed(reason: NotReviewedReason, detail: impl Into<String>) -> ReviewOutcome {
        ReviewOutcome::NotReviewed {
            reason,
            detail: detail.into(),
            truncation: None,
        }
    }

    pub fn is_reviewed(&self) -> bool {
        matches!(self, ReviewOutcome::Reviewed(_))
    }
}

/// How a built request reaches a model and its answer comes back. The
/// prompt, the verdict's validation and the merge with the fixed findings
/// do not depend on it, so every backend shares them. A backend gives the
/// model no tools and returns its answer as text (or why there is none).
///
/// The one backend so far is an OpenAI-compatible chat endpoint
/// ([`endpoint::ChatEndpoint`]).
pub trait Transport {
    fn ask(&self, built: &prompt::Built) -> Result<verdict::Reply, (NotReviewedReason, String)>;
}

/// Ask `transport` for a review of `input` under `policy`. Every failure
/// is a [`ReviewOutcome::NotReviewed`].
pub fn review(input: &ReviewInput, policy: &str, transport: &dyn Transport) -> ReviewOutcome {
    let nonce = match prompt::fresh_nonce() {
        Ok(n) => n,
        Err(e) => return ReviewOutcome::not_reviewed(NotReviewedReason::NotConfigured, e),
    };
    review_with(input, policy, transport, &prompt::Limits::default(), &nonce)
}

/// [`review`] with the limits and the nonce given (tests pin them).
pub fn review_with(
    input: &ReviewInput,
    policy: &str,
    transport: &dyn Transport,
    limits: &prompt::Limits,
    nonce: &str,
) -> ReviewOutcome {
    let built = prompt::build(input, policy, limits, nonce);
    let truncation = built.truncation.clone();
    let reply = match transport.ask(&built) {
        Ok(r) => r,
        Err((reason, detail)) => {
            return ReviewOutcome::NotReviewed {
                reason,
                detail,
                truncation,
            }
        }
    };
    match verdict::judge(&reply, &built) {
        Ok(mut review) => {
            review.truncation = truncation;
            ReviewOutcome::Reviewed(review)
        }
        Err((reason, detail)) => ReviewOutcome::NotReviewed {
            reason,
            detail,
            truncation,
        },
    }
}
