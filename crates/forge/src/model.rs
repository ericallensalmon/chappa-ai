//! What a pull request page shows, as the window receives it. Every field
//! is the forge's or the repository's own text: the window draws it as
//! text, never as markup.

use serde::{Deserialize, Serialize};

/// Which kind of forge a host is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ForgeKind {
    /// GitHub, github.com or an Enterprise Server.
    Github,
    /// Azure DevOps Services (dev.azure.com) or a server with the same API.
    Ado,
}

impl ForgeKind {
    pub fn word(self) -> &'static str {
        match self {
            ForgeKind::Github => "github",
            ForgeKind::Ado => "ado",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ForgeKind::Github => "GitHub",
            ForgeKind::Ado => "Azure DevOps",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrState {
    Open,
    Draft,
    Merged,
    Closed,
}

/// One reviewer's standing on the pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Vote {
    Approved,
    ApprovedWithSuggestions,
    ChangesRequested,
    Rejected,
    /// Waiting for the author (Azure DevOps).
    Waiting,
    Commented,
    Dismissed,
    /// Asked to review, has not yet.
    Requested,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reviewer {
    pub name: String,
    pub vote: Vote,
    pub required: bool,
    pub is_group: bool,
}

/// Whether the pull request can merge, as the forge says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mergeable {
    /// `clean`, `conflicts`, `blocked`, `behind`, `checking`, `merged`,
    /// `closed` or `unknown`.
    pub state: String,
    /// The same in words.
    pub text: String,
}

/// The pull request itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrDetail {
    pub kind: ForgeKind,
    pub host: String,
    /// `owner/name` on GitHub, `organization/project/repository` on Azure
    /// DevOps.
    pub repo: String,
    pub number: u64,
    pub title: String,
    /// Markdown, as written.
    pub description: String,
    pub state: PrState,
    pub author: String,
    pub source_branch: String,
    pub target_branch: String,
    /// The head commit the forge names.
    pub head_sha: String,
    /// The target branch's commit the forge last compared with, if it says.
    pub target_sha: Option<String>,
    pub reviewers: Vec<Reviewer>,
    pub mergeable: Mergeable,
    pub web_url: String,
    pub created: Option<String>,
    pub updated: Option<String>,
    /// Azure DevOps: the ids the policy and status calls need. Never sent.
    #[serde(skip)]
    pub ado_ids: Option<AdoIds>,
}

/// The ids Azure DevOps names a pull request's policies by.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdoIds {
    pub project_id: String,
    pub repository_id: String,
}

/// A changed file as the forge lists it (used when the diff cannot be
/// fetched).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiFile {
    pub path: String,
    pub old_path: Option<String>,
    /// `added`, `modified`, `deleted`, `renamed`, `copied`, `typeChanged`.
    pub status: String,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffSide {
    /// The old text (a removed or context line's old number).
    Left,
    /// The new text.
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: String,
    pub author: String,
    /// Markdown, as written.
    pub body: String,
    pub created: Option<String>,
}

/// A review thread: comments anchored at a line of a file, or a general
/// comment (no path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub path: Option<String>,
    pub side: DiffSide,
    /// The line in the current diff, when the anchor still holds.
    pub line: Option<u64>,
    /// The line it was written on.
    pub original_line: Option<u64>,
    /// The code it was written on has changed since.
    pub outdated: bool,
    pub resolved: bool,
    /// The forge's own status word, when it has one (`active`, `fixed` …).
    pub status: Option<String>,
    pub comments: Vec<Comment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckState {
    Success,
    Failure,
    Pending,
    Neutral,
    Skipped,
    Error,
}

/// One check, status or policy on the pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub name: String,
    pub state: CheckState,
    pub description: String,
    /// `check`, `status`, `policy` or `build`.
    pub kind: String,
    /// A policy that must pass before the merge (Azure DevOps).
    pub blocking: bool,
}

/// What a file is on one side of the change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntryKind {
    File,
    Symlink,
    Submodule,
}

/// A changed file, from the git objects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: String,
    pub old_path: Option<String>,
    /// `added`, `modified`, `deleted`, `renamed`, `copied`, `typeChanged`.
    pub status: String,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub binary: bool,
    pub kind: EntryKind,
    pub old_blob: Option<String>,
    pub new_blob: Option<String>,
    #[serde(skip)]
    pub old_mode: Option<String>,
    #[serde(skip)]
    pub new_mode: Option<String>,
}

impl ChangedFile {
    /// A file as the forge listed it (no objects to read).
    pub fn from_api(f: &ApiFile) -> Self {
        ChangedFile {
            path: f.path.clone(),
            old_path: f.old_path.clone(),
            status: f.status.clone(),
            additions: f.additions,
            deletions: f.deletions,
            binary: false,
            kind: EntryKind::File,
            old_blob: None,
            new_blob: None,
            old_mode: None,
            new_mode: None,
        }
    }

    /// What a viewed mark is kept against: the content on the new side
    /// (the old one for a deleted file). A file changed again has another
    /// id, so its mark no longer counts.
    pub fn content_id(&self) -> Option<String> {
        match (&self.new_blob, &self.old_blob) {
            (Some(n), _) => Some(n.clone()),
            (None, Some(o)) => Some(format!("deleted:{o}")),
            (None, None) => None,
        }
    }
}

/// One row of a file's diff: every line of both sides, in order. A row is
/// anchored at `(path, side, line, blob)`: a removed row on the left (its
/// `old` number in the old blob), an added or context row on the right (its
/// `new` number in the new blob), so a comment can later be placed at any
/// line of either side, at a file, or at the pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffRow {
    /// `context`, `added` or `removed`.
    pub kind: String,
    pub old: Option<u64>,
    pub new: Option<u64>,
    pub text: String,
    /// Characters of the line not sent.
    pub cut: u64,
}

/// One page of a file's diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffPage {
    pub path: String,
    /// `text`, `symlink`, `submodule`, `binary`, `large` or `unavailable`.
    pub kind: String,
    /// The blobs the rows' line numbers count in (the left and right
    /// anchors' blob ids).
    pub old_blob: Option<String>,
    pub new_blob: Option<String>,
    /// The index of this page's first row in the whole diff.
    pub first_row: usize,
    pub rows: Vec<DiffRow>,
    pub page: usize,
    pub pages: usize,
    pub total_rows: usize,
    pub notes: Vec<String>,
}
