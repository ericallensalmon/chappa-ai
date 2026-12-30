//! The calls a pull request page makes, the same for every forge.

use crate::ado::AdoPr;
use crate::client::Client;
use crate::github::GithubPr;
use crate::hosts::{ForgeHost, PrRef};
use crate::model::{ApiFile, Check, ForgeKind, PrDetail, Thread};

/// What to fetch into the cache for a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchPlan {
    /// The https URL of the repository on the forge's git host.
    pub url: String,
    /// The ref holding the pull request's head (GitHub) or its merge
    /// commit (Azure DevOps, whose second parent is the head).
    pub head_ref: String,
    /// The target branch.
    pub target_ref: String,
    /// Whether `head_ref` is a merge commit whose second parent is the head.
    pub head_is_merge: bool,
    /// The head commit the forge names.
    pub expected_head: String,
    /// A ref holding the head itself, fetched when `head_ref` is missing (a
    /// merge ref the forge could not make).
    pub head_fallback: Option<String>,
}

/// One pull request on one forge.
pub trait Forge {
    fn detail(&self) -> Result<PrDetail, String>;
    /// The changed files as the forge lists them.
    fn files(&self, d: &PrDetail) -> Result<Vec<ApiFile>, String>;
    /// Review threads and the conversation.
    fn threads(&self, d: &PrDetail) -> Result<Vec<Thread>, String>;
    /// Checks, statuses and policies.
    fn checks(&self, d: &PrDetail) -> Result<Vec<Check>, String>;
    /// Where the head and the target branch are fetched from.
    fn fetch_plan(&self, d: &PrDetail, git_origin: &str) -> Result<FetchPlan, String>;
}

/// The adapter for `r` on `host`, over `client`.
pub fn forge_for<'a>(
    host: &ForgeHost,
    r: &PrRef,
    client: &'a Client<'a>,
) -> Result<Box<dyn Forge + 'a>, String> {
    r.check()?;
    if r.kind != host.kind || r.host != host.host {
        return Err(format!(
            "{} is not the host this pull request is on",
            host.host
        ));
    }
    let parts = r.repo_parts();
    Ok(match r.kind {
        ForgeKind::Github => Box::new(GithubPr {
            client,
            host: r.host.clone(),
            owner: parts[0].to_owned(),
            name: parts[1].to_owned(),
            number: r.number,
        }),
        ForgeKind::Ado => Box::new(AdoPr {
            client,
            host: r.host.clone(),
            org: parts[0].to_owned(),
            project: parts[1].to_owned(),
            repo: parts[2].to_owned(),
            number: r.number,
        }),
    })
}

/// A path segment or query value percent-encoded: everything but
/// `A-Z a-z 0-9 - . _ ~`.
pub fn enc(part: &str) -> String {
    let mut out = String::new();
    for b in part.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn segments_are_encoded() {
        assert_eq!(super::enc("My Project/x?"), "My%20Project%2Fx%3F");
        assert_eq!(super::enc("a-b_c.d~"), "a-b_c.d~");
    }
}
