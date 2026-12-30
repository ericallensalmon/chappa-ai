//! The fixed checks' findings and the reviewer's outcome, together. The
//! combination can only add: every fixed finding is kept as it was, and the
//! combined severity is never milder than the worst fixed finding, whatever
//! the reviewer says (a reviewer that calls the change safe, or that was
//! talked into it by the diff, removes and lowers nothing).
//!
//! The guarantee is in the type: an [`Assessment`] is built only by
//! [`Assessment::new`], which takes the fixed findings by value and keeps
//! them; it has no way to remove one, nothing hands out a mutable view of
//! them, the reviewer's concerns are a different type ([`Concern`]) that
//! cannot be passed as a fixed finding, and it cannot be deserialized (so
//! it cannot be built from JSON missing some of them).

use serde::Serialize;

use crate::{Concern, FixedFinding, Overall, ReviewOutcome, Severity};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Assessment {
    fixed: Vec<FixedFinding>,
    review: ReviewOutcome,
    severity: Option<Severity>,
}

/// The severity the reviewer's overall view stands for.
fn overall_severity(o: Overall) -> Option<Severity> {
    match o {
        Overall::NoConcerns => None,
        Overall::Concerns => Some(Severity::Warn),
        Overall::Serious => Some(Severity::High),
    }
}

impl Assessment {
    pub fn new(fixed: Vec<FixedFinding>, review: ReviewOutcome) -> Assessment {
        let from_fixed = fixed.iter().map(|f| f.severity).max();
        let from_review = match &review {
            ReviewOutcome::Reviewed(r) => r
                .concerns
                .iter()
                .map(|c| c.severity)
                .max()
                .max(overall_severity(r.overall)),
            ReviewOutcome::NotReviewed { .. } => None,
        };
        // The worst of both: the review can raise the severity, never lower
        // what the fixed checks found.
        let severity = from_fixed.max(from_review);
        Assessment {
            fixed,
            review,
            severity,
        }
    }

    /// Every fixed finding, as given.
    pub fn fixed(&self) -> &[FixedFinding] {
        &self.fixed
    }

    /// What the reviewer added (none when there is no review).
    pub fn added(&self) -> &[Concern] {
        match &self.review {
            ReviewOutcome::Reviewed(r) => &r.concerns,
            ReviewOutcome::NotReviewed { .. } => &[],
        }
    }

    pub fn review(&self) -> &ReviewOutcome {
        &self.review
    }

    /// The worst severity among the fixed findings and the review; `None`
    /// only when neither found anything.
    pub fn severity(&self) -> Option<Severity> {
        self.severity
    }
}
