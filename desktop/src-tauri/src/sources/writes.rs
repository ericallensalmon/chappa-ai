//! Declared writes to a forge: open a pull request (draft or ready), post
//! review comments, reply to a thread.
//!
//! A write is the same kind of thing as a source's mutating endpoint
//! action, with three more rules, because what it changes is outside this
//! computer and is read by other people:
//!
//! - **a closed list.** The app knows exactly [`WriteOp`]'s operations. A
//!   manifest entry for anything else (a merge, a delete, a typo) is kept
//!   out with its reason and is never callable; there is no merge
//!   operation at all.
//! - **through the broker.** Each entry names the credential broker
//!   service its call goes through, and the source must declare that
//!   service under its `needs` (part of its trust). The app refuses to call
//!   an entry that names none, or one the source does not declare. The
//!   source then sends the forge call over the app's link, where that
//!   service's rules decide it and the broker's audit log records it; the
//!   source never holds the token, and a source that reads through the
//!   person's own command-line login does not use that login to write.
//! - **a person, a preview, a confirmation.** Only the person at the app
//!   asks for a write; an agent is refused before anything is sent. The
//!   source is first asked for the preview (it changes nothing for that),
//!   and the confirmed call must carry the digest of exactly the write the
//!   preview showed, from a preview the app itself asked for just now.
//!
//! The comment kind label and the addressee are added here, by the app, at
//! post time ([`compose`]), so they are on every posted comment whatever
//! wrote the text.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::manifest::{ActionSummary, Endpoint, ManifestError};
use super::CallActor;

/// The operations a source may declare, in the order the trust prompt
/// lists them.
pub const WRITE_OPS: [WriteOp; 3] = [WriteOp::OpenPr, WriteOp::ReviewComments, WriteOp::Reply];
/// The most line comments one review posts.
pub const MAX_COMMENTS: usize = 50;
/// The longest text of one comment, reply or pull request body.
pub const MAX_TEXT: usize = 60_000;
/// The longest pull request title.
pub const MAX_TITLE: usize = 256;
/// How long a preview stays good for its confirmed call.
pub const PREVIEW_TTL: Duration = Duration::from_secs(10 * 60);
/// The most previews kept waiting for their confirmation.
const PREVIEWS_KEPT: usize = 64;

/// One write operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WriteOp {
    OpenPr,
    ReviewComments,
    Reply,
}

impl WriteOp {
    pub fn parse(op: &str) -> Option<WriteOp> {
        WRITE_OPS.into_iter().find(|o| o.as_str() == op)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            WriteOp::OpenPr => "open-pr",
            WriteOp::ReviewComments => "review-comments",
            WriteOp::Reply => "reply",
        }
    }

    /// What the trust prompt calls it.
    pub fn label(self) -> &'static str {
        match self {
            WriteOp::OpenPr => "Open a pull request (draft or ready)",
            WriteOp::ReviewComments => "Post review comments on a pull request",
            WriteOp::Reply => "Reply to a pull request thread",
        }
    }
}

/// One callable `writes` entry of a manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteEndpoint {
    pub op: WriteOp,
    pub path: Endpoint,
    /// The credential broker service the call goes through; `None` when
    /// the entry names none (then it is refused at every call).
    pub service: Option<String>,
}

/// A `writes` entry that is never callable, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefusedWrite {
    pub op: String,
    pub why: String,
}

/// A manifest's `writes`: the callable entries (sorted by op) and the
/// refused ones.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Writes {
    pub endpoints: Vec<WriteEndpoint>,
    pub refused: Vec<RefusedWrite>,
}

impl Writes {
    pub fn find(&self, op: WriteOp) -> Option<&WriteEndpoint> {
        self.endpoints.iter().find(|e| e.op == op)
    }
}

/// `writes: [{op, path, mutates: true, service}]`. A path that is not a
/// path, or an op declared twice, refuses the manifest (as a bad path
/// anywhere does). An op the app does not know, an entry not marked as
/// mutating, or a service name that cannot be one is kept out with its
/// reason: never callable, and the rest of the source still works.
pub fn parse_writes(value: Option<&Value>) -> Result<Writes, ManifestError> {
    let list = match value {
        None | Some(Value::Null) => return Ok(Writes::default()),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(ManifestError::Invalid("`writes` must be a list".into())),
    };
    let mut out = Writes::default();
    for (i, raw) in list.iter().enumerate() {
        let bad = |why: String| ManifestError::Invalid(format!("writes[{i}]: {why}"));
        let entry = raw
            .as_object()
            .ok_or_else(|| bad("must be an object with `op`, `path` and `service`".into()))?;
        let op_text = entry
            .get("op")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("`op` must be a non-empty string".into()))?;
        let shown_op: String = op_text.chars().take(40).collect();
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("`path` must be a path".into()))?;
        let path = Endpoint::declared(path, &format!("writes[{i}].path"))?;
        let Some(op) = WriteOp::parse(op_text) else {
            out.refused.push(RefusedWrite {
                op: shown_op,
                why: format!(
                    "not a write the app knows (it knows {})",
                    WRITE_OPS.map(WriteOp::as_str).join(", ")
                ),
            });
            continue;
        };
        if entry.get("mutates").and_then(Value::as_bool) != Some(true) {
            out.refused.push(RefusedWrite {
                op: shown_op,
                why: "a write changes something on the forge and must say `mutates: true`".into(),
            });
            continue;
        }
        let service = match entry.get("service") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if broker::policy::valid_service_name(s) => Some(s.clone()),
            Some(_) => {
                out.refused.push(RefusedWrite {
                    op: shown_op,
                    why: "`service` must be a credential broker service name".into(),
                });
                continue;
            }
        };
        if out.endpoints.iter().any(|e| e.op == op) || out.refused.iter().any(|r| r.op == op_text) {
            return Err(bad(format!("`{}` is declared twice", op.as_str())));
        }
        out.endpoints.push(WriteEndpoint { op, path, service });
    }
    out.endpoints.sort_by_key(|e| e.op);
    Ok(out)
}

/// The trust hash's part for the writes: `,"writes":[{"op","path","service"}]`
/// in op order, or nothing when the source declares none (so every hash
/// trusted before keeps its form). Declaring a write, moving it, or sending
/// it through another service asks again.
pub fn canonical_writes(writes: &Writes) -> String {
    if writes.endpoints.is_empty() {
        return String::new();
    }
    let items: Vec<String> = writes
        .endpoints
        .iter()
        .map(|e| {
            format!(
                "{{\"op\":{},\"path\":{},\"service\":{}}}",
                Value::String(e.op.as_str().to_owned()),
                Value::String(e.path.path().to_owned()),
                e.service
                    .as_ref()
                    .map(|s| Value::String(s.clone()))
                    .unwrap_or(Value::Null)
            )
        })
        .collect();
    format!(",\"writes\":[{}]", items.join(","))
}

/// The writes as the trust prompt lists actions: each says it changes
/// things and which broker service it goes through.
pub fn summaries(writes: &Writes) -> Vec<ActionSummary> {
    writes
        .endpoints
        .iter()
        .map(|e| ActionSummary {
            id: format!("write:{}", e.op.as_str()),
            label: match &e.service {
                Some(s) => format!("{}, through the broker service `{s}`", e.op.label()),
                None => format!(
                    "{} (names no broker service, so it is refused)",
                    e.op.label()
                ),
            },
            view: "prs".into(),
            kind: "write".into(),
            mutates: true,
            confirm: Some("asks each time, showing exactly what is posted".into()),
        })
        .collect()
}

// ---- the write itself ---------------------------------------------------

/// Which side of a diff a line comment is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
}

/// Open a pull request from `head` into `base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenPr {
    pub repo: String,
    pub head: String,
    pub base: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub draft: bool,
}

/// One comment on a line of a pull request's diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineComment {
    pub path: String,
    pub line: u32,
    pub side: Side,
    pub body: String,
}

/// A review of comments: an optional summary and its line comments. It
/// approves nothing and requests no changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewComments {
    pub repo: String,
    pub number: u64,
    #[serde(default)]
    pub body: Option<String>,
    pub comments: Vec<LineComment>,
}

/// The thread a reply answers: one on a line (by its first comment's id,
/// and where it is, since forges find a line thread differently), or the
/// pull request's own conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Thread {
    #[serde(rename_all = "camelCase")]
    Line {
        #[serde(default)]
        comment_id: Option<u64>,
        path: String,
        line: u32,
        side: Side,
    },
    Conversation,
}

/// A reply in a pull request thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reply {
    pub repo: String,
    pub number: u64,
    pub thread: Thread,
    pub body: String,
}

/// One write, as the app asks a source for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum ForgeWrite {
    OpenPr(OpenPr),
    ReviewComments(ReviewComments),
    Reply(Reply),
}

impl ForgeWrite {
    pub fn op(&self) -> WriteOp {
        match self {
            ForgeWrite::OpenPr(_) => WriteOp::OpenPr,
            ForgeWrite::ReviewComments(_) => WriteOp::ReviewComments,
            ForgeWrite::Reply(_) => WriteOp::Reply,
        }
    }

    /// The write's own fields, without its op (the `write` of the request).
    pub fn fields(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(obj) = v.as_object_mut() {
            obj.remove("op");
        }
        v
    }
}

/// Who a comment is addressed to and what kind of comment it is, applied
/// by the app when it posts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Addressing {
    /// A forge login, mentioned at the start of every comment.
    #[serde(default)]
    pub addressee: Option<String>,
    /// The comment kind label (`question`, `suggestion`, ...), shown as
    /// `[question]` at the start of every comment.
    #[serde(default)]
    pub kind: Option<String>,
}

/// A forge login: letters, digits, `-`, `_` and `.`, starting with a
/// letter or digit, at most 39 characters (one segment, so a mention can
/// never become a team or a path).
pub fn valid_login(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphanumeric())
        && c.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && s.len() <= 39
}

/// A kind label: lowercase letters, digits and `-`, starting with a letter,
/// at most 24 characters.
pub fn valid_kind(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_lowercase())
        && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && s.len() <= 24
}

fn check_text(what: &str, text: &str, cap: usize) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(format!("{what} is empty"));
    }
    if text.len() > cap {
        return Err(format!("{what} is longer than {cap} bytes"));
    }
    if text.contains('\0') {
        return Err(format!("{what} holds a NUL character"));
    }
    Ok(())
}

/// `owner/repo`, each part plain: what the sources accept too.
pub fn valid_repo(repo: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 100
            && p != "."
            && p != ".."
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    matches!(repo.split_once('/'), Some((o, r)) if part(o) && part(r))
}

/// A branch name a forge takes as one: no spaces or controls, no `..`, not
/// starting with `-` or `/`.
pub fn valid_branch(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 200
        && !b.starts_with(['-', '/'])
        && !b.ends_with(['/', '.'])
        && !b.contains("..")
        && !b.contains("//")
        && b.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '=' | '@')
        })
}

fn check_file_path(p: &str) -> Result<(), String> {
    if p.is_empty() || p.len() > 1000 || p.starts_with('/') || p.chars().any(char::is_control) {
        return Err(format!(
            "`{}` is not a file path in the repository",
            p.chars().take(80).collect::<String>()
        ));
    }
    Ok(())
}

/// Everything the app checks about a write before it is sent; the source
/// checks again.
pub fn check_write(write: &ForgeWrite) -> Result<(), String> {
    let repo = match write {
        ForgeWrite::OpenPr(w) => &w.repo,
        ForgeWrite::ReviewComments(w) => &w.repo,
        ForgeWrite::Reply(w) => &w.repo,
    };
    if !valid_repo(repo) {
        return Err("the repository must be owner/repo".into());
    }
    match write {
        ForgeWrite::OpenPr(w) => {
            if !valid_branch(&w.head) || !valid_branch(&w.base) {
                return Err("the head and base must be branch names".into());
            }
            if w.head == w.base {
                return Err("the head and base are the same branch".into());
            }
            check_text("the title", &w.title, MAX_TITLE)?;
            if w.title.contains(['\n', '\r']) {
                return Err("the title is one line".into());
            }
            if w.body.len() > MAX_TEXT {
                return Err(format!("the body is longer than {MAX_TEXT} bytes"));
            }
        }
        ForgeWrite::ReviewComments(w) => {
            if w.number == 0 {
                return Err("the pull request number must be positive".into());
            }
            if w.comments.is_empty() && w.body.is_none() {
                return Err("a review needs a summary or at least one comment".into());
            }
            if w.comments.len() > MAX_COMMENTS {
                return Err(format!("at most {MAX_COMMENTS} comments go in one review"));
            }
            if let Some(body) = &w.body {
                check_text("the review summary", body, MAX_TEXT)?;
            }
            for c in &w.comments {
                check_file_path(&c.path)?;
                if c.line == 0 {
                    return Err("a line number must be positive".into());
                }
                check_text("a comment", &c.body, MAX_TEXT)?;
            }
        }
        ForgeWrite::Reply(w) => {
            if w.number == 0 {
                return Err("the pull request number must be positive".into());
            }
            if let Thread::Line { path, line, .. } = &w.thread {
                check_file_path(path)?;
                if *line == 0 {
                    return Err("a line number must be positive".into());
                }
            }
            check_text("the reply", &w.body, MAX_TEXT)?;
        }
    }
    Ok(())
}

/// `text` with the kind label and the addressee in front:
/// `[question] @alice text`. The mention is not repeated when the text
/// already starts with it.
pub fn label_text(text: &str, addressing: &Addressing) -> String {
    let mut head: Vec<String> = Vec::new();
    if let Some(kind) = &addressing.kind {
        head.push(format!("[{kind}]"));
    }
    let mut rest = text.trim_start().to_owned();
    if let Some(who) = &addressing.addressee {
        let mention = format!("@{who}");
        let stripped = rest
            .strip_prefix(&mention)
            .filter(|after| after.is_empty() || after.starts_with(char::is_whitespace))
            .map(|after| after.trim_start().to_owned());
        if let Some(after) = stripped {
            rest = after;
        }
        head.push(mention);
    }
    if head.is_empty() {
        return text.to_owned();
    }
    format!("{} {rest}", head.join(" "))
}

/// The write as it is posted: checked, with the kind label and the
/// addressee on every comment (the review summary, each line comment and a
/// reply). A pull request's own text is not a comment and is left as is.
pub fn compose(write: ForgeWrite, addressing: &Addressing) -> Result<ForgeWrite, String> {
    if let Some(who) = &addressing.addressee {
        if !valid_login(who) {
            return Err("the addressee must be one forge login".into());
        }
    }
    if let Some(kind) = &addressing.kind {
        if !valid_kind(kind) {
            return Err("the comment kind must be a short lowercase word".into());
        }
    }
    check_write(&write)?;
    let composed = match write {
        ForgeWrite::OpenPr(w) => ForgeWrite::OpenPr(w),
        ForgeWrite::ReviewComments(mut w) => {
            w.body = w.body.map(|b| label_text(&b, addressing));
            for c in &mut w.comments {
                c.body = label_text(&c.body, addressing);
            }
            ForgeWrite::ReviewComments(w)
        }
        ForgeWrite::Reply(mut w) => {
            w.body = label_text(&w.body, addressing);
            ForgeWrite::Reply(w)
        }
    };
    check_write(&composed)?;
    Ok(composed)
}

/// What the source is sent: `{op, write, preview: true}` for the preview,
/// `{op, write, confirmed: true}` for the call itself.
pub fn request_body(write: &ForgeWrite, confirmed: bool) -> Value {
    let mut body = json!({ "op": write.op().as_str(), "write": write.fields() });
    if confirmed {
        body["confirmed"] = Value::Bool(true);
    } else {
        body["preview"] = Value::Bool(true);
    }
    body
}

/// The digest a confirmation names: over the source and exactly the write
/// (after [`compose`]).
pub fn digest(source_id: &str, write: &ForgeWrite) -> String {
    let text = json!({ "source": source_id, "write": write }).to_string();
    project_model::hash::content_hash(text.as_bytes())
}

/// What the person sees before a write goes: the source's one-line title,
/// the forge call it will make, the text that is posted, and the digest the
/// confirmation must name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WritePreview {
    pub title: String,
    pub call: String,
    pub text: String,
    pub digest: String,
}

/// A source's `{preview: {title, call, text}}`: each a string, the title
/// and call one line each.
pub fn parse_preview_reply(body: &Value, digest: String) -> Result<WritePreview, String> {
    let p = body
        .get("preview")
        .and_then(Value::as_object)
        .ok_or("the source answered no `preview`")?;
    let field = |k: &str, cap: usize, one_line: bool| -> Result<String, String> {
        let s = p
            .get(k)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("the preview has no `{k}`"))?;
        if s.len() > cap || (one_line && s.contains(['\n', '\r'])) {
            return Err(format!("the preview's `{k}` is not a short line"));
        }
        Ok(s.to_owned())
    };
    Ok(WritePreview {
        title: field("title", 300, true)?,
        call: field("call", 500, true)?,
        text: field("text", MAX_TEXT * (MAX_COMMENTS + 1), false)?,
        digest,
    })
}

// ---- the gate -------------------------------------------------------------

/// What the person confirmed: the digest their dialog showed, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmation<'a> {
    /// Asking for the preview: nothing goes to the forge.
    Preview,
    /// The call itself, with the digest the dialog confirmed (`None`: the
    /// person did not confirm).
    Call(Option<&'a str>),
    /// The call itself, confirmed by the app for an automation run under
    /// the automation's key-approved automatic posting.
    AutoPost(&'a AutoPostProof),
}

/// That an automation's automatic posting stands for one automation run,
/// right now: a kept grant signed with the security key covers exactly the
/// automation's publishing configuration, forge, repository pattern, branch
/// prefix and allowed writes as they are. Made only after that check
/// (`crate::automation_autopost`), never from anything stored or sent, and
/// good for this run's writes within those bounds only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoPostProof {
    run: String,
    automation: String,
    forge: String,
    repos: String,
    branch_prefix: String,
    ops: Vec<WriteOp>,
    push: bool,
    hash: String,
}

impl AutoPostProof {
    /// Only the check of a kept grant makes one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn checked(
        run: &str,
        automation: &str,
        forge: &str,
        repos: &str,
        branch_prefix: &str,
        ops: Vec<WriteOp>,
        push: bool,
        hash: &str,
    ) -> AutoPostProof {
        AutoPostProof {
            run: run.to_owned(),
            automation: automation.to_owned(),
            forge: forge.to_owned(),
            repos: repos.to_owned(),
            branch_prefix: branch_prefix.to_owned(),
            ops,
            push,
            hash: hash.to_owned(),
        }
    }

    /// The automation run it stands for.
    pub fn run(&self) -> &str {
        &self.run
    }

    pub fn automation(&self) -> &str {
        &self.automation
    }

    /// The source, by its manifest's id, that posts.
    pub fn forge(&self) -> &str {
        &self.forge
    }

    /// The hash of the document the grant covers.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn allows_op(&self, op: WriteOp) -> bool {
        self.ops.contains(&op)
    }

    pub fn allows_push(&self) -> bool {
        self.push
    }

    /// Whether `repo` matches the repository pattern (forges name
    /// repositories without regard to case).
    pub fn allows_repo(&self, repo: &str) -> bool {
        automation::eval::glob_match(&self.repos.to_ascii_lowercase(), &repo.to_ascii_lowercase())
    }

    /// Whether `branch` is one of the automation's own: under the prefix,
    /// and more than the prefix.
    pub fn allows_branch(&self, branch: &str) -> bool {
        !self.branch_prefix.is_empty()
            && branch.len() > self.branch_prefix.len()
            && branch.starts_with(&self.branch_prefix)
    }

    /// Why `write` is outside what the grant covers, if it is.
    pub fn refusal(&self, write: &ForgeWrite) -> Option<String> {
        if !self.allows_op(write.op()) {
            return Some(format!(
                "the automatic posting does not allow `{}`",
                write.op().as_str()
            ));
        }
        let repo = match write {
            ForgeWrite::OpenPr(w) => &w.repo,
            ForgeWrite::ReviewComments(w) => &w.repo,
            ForgeWrite::Reply(w) => &w.repo,
        };
        if !self.allows_repo(repo) {
            return Some(format!(
                "`{repo}` is not a repository the automatic posting covers (`{}`)",
                self.repos
            ));
        }
        if let ForgeWrite::OpenPr(w) = write {
            if !self.allows_branch(&w.head) {
                return Some(format!(
                    "`{}` is not under the branch prefix the automatic posting covers (`{}`)",
                    w.head, self.branch_prefix
                ));
            }
        }
        None
    }
}

/// Whether `caller` may make write `op` of a source whose manifest offers
/// `declared` and whose trusted launch declares the broker `services`;
/// for the call itself, `confirmation` must name `expected` (the digest of
/// the write being sent) and `shown` says the app asked for that preview
/// itself. Every refusal happens before anything is sent.
pub fn gate<'w>(
    writes: &'w Writes,
    op: WriteOp,
    caller: &CallActor,
    services: &[String],
    confirmation: Confirmation<'_>,
    expected: &str,
    shown: bool,
) -> Result<&'w WriteEndpoint, String> {
    match (caller, confirmation) {
        (CallActor::Agent(_), _) => {
            return Err("only a person posts to a forge; agents cannot ask for a write".into())
        }
        (CallActor::Human(_), Confirmation::AutoPost(_)) => {
            return Err(
                "a person's write is confirmed by the person, never by an automatic-posting grant"
                    .into(),
            )
        }
        (CallActor::Human(_), _) => {}
        (CallActor::Automation(run), Confirmation::AutoPost(proof)) => {
            if proof.run() != run {
                return Err(
                    "that automatic posting was checked for another automation run".into(),
                );
            }
            if !proof.allows_op(op) {
                return Err(format!(
                    "the automation's automatic posting does not allow `{}`; this waits for the person",
                    op.as_str()
                ));
            }
        }
        (CallActor::Automation(_), _) => {
            return Err(
                "an automation run posts on its own only under the automatic posting approved with the security key; this waits for the person"
                    .into(),
            )
        }
    }
    let endpoint = writes
        .find(op)
        .ok_or_else(|| format!("this source declares no `{}` write", op.as_str()))?;
    let service = endpoint.service.as_deref().ok_or_else(|| {
        format!(
            "the source's `{}` write names no credential broker service; writes go only through one",
            op.as_str()
        )
    })?;
    if !services.iter().any(|s| s == service) {
        return Err(format!(
            "the source's `{}` write goes through the broker service `{service}`, which it does not declare under its `needs`",
            op.as_str()
        ));
    }
    if let Confirmation::Call(given) = confirmation {
        let Some(given) = given else {
            return Err(format!(
                "`{}` posts to the forge and must be confirmed first",
                op.as_str()
            ));
        };
        if given != expected || !shown {
            return Err(format!(
                "`{}` was not confirmed as it would be posted; preview it again",
                op.as_str()
            ));
        }
    }
    Ok(endpoint)
}

/// The previews the app asked for and has not seen confirmed yet, by
/// digest. A confirmed call takes its preview (once), so a confirmation is
/// for one call of exactly what was shown.
#[derive(Default)]
pub struct Previews {
    shown: Mutex<HashMap<String, Instant>>,
}

impl Previews {
    pub fn keep(&self, digest: &str, now: Instant) {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        shown.retain(|_, at| now.saturating_duration_since(*at) < PREVIEW_TTL);
        if shown.len() >= PREVIEWS_KEPT {
            if let Some(oldest) = shown
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(k, _)| k.clone())
            {
                shown.remove(&oldest);
            }
        }
        shown.insert(digest.to_owned(), now);
    }

    /// Whether `digest` was previewed within [`PREVIEW_TTL`]; it is gone
    /// afterwards either way.
    pub fn take(&self, digest: &str, now: Instant) -> bool {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        shown
            .remove(digest)
            .is_some_and(|at| now.saturating_duration_since(at) < PREVIEW_TTL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writes(v: Value) -> Writes {
        parse_writes(Some(&v)).unwrap()
    }

    fn shipped_like(service: Option<&str>) -> Writes {
        writes(json!([
            {"op": "open-pr", "path": "/api/writes/open-pr", "mutates": true, "service": service},
            {"op": "review-comments", "path": "/api/writes/review-comments", "mutates": true, "service": service},
            {"op": "reply", "path": "/api/writes/reply", "mutates": true, "service": service},
        ]))
    }

    fn human() -> CallActor {
        CallActor::Human("me".into())
    }

    fn reply() -> ForgeWrite {
        ForgeWrite::Reply(Reply {
            repo: "o/r".into(),
            number: 7,
            thread: Thread::Conversation,
            body: "Fixed in the last push.".into(),
        })
    }

    fn services() -> Vec<String> {
        vec!["forge".into()]
    }

    #[test]
    fn a_forge_write_without_confirmation_is_refused_and_with_it_goes() {
        let w = shipped_like(Some("forge"));
        let d = digest("s", &reply());
        let refused = gate(
            &w,
            WriteOp::Reply,
            &human(),
            &services(),
            Confirmation::Call(None),
            &d,
            true,
        );
        assert!(refused.unwrap_err().contains("must be confirmed"));
        // Negative control: the same call, confirmed over what was shown.
        let ok = gate(
            &w,
            WriteOp::Reply,
            &human(),
            &services(),
            Confirmation::Call(Some(&d)),
            &d,
            true,
        );
        assert_eq!(ok.unwrap().path.path(), "/api/writes/reply");
        // A confirmation of something else, or of a preview the app did not
        // ask for, is not one.
        for (given, shown) in [("other", true), (d.as_str(), false)] {
            let e = gate(
                &w,
                WriteOp::Reply,
                &human(),
                &services(),
                Confirmation::Call(Some(given)),
                &d,
                shown,
            );
            assert!(e
                .unwrap_err()
                .contains("not confirmed as it would be posted"));
        }
    }

    #[test]
    fn an_agent_actor_is_refused_a_forge_write() {
        let w = shipped_like(Some("forge"));
        let d = digest("s", &reply());
        let agent = CallActor::Agent("agent-1".into());
        for c in [Confirmation::Preview, Confirmation::Call(Some(&d))] {
            let e = gate(&w, WriteOp::Reply, &agent, &services(), c, &d, true).unwrap_err();
            assert!(e.contains("only a person"), "{e}");
        }
        assert!(gate(
            &w,
            WriteOp::Reply,
            &human(),
            &services(),
            Confirmation::Preview,
            &d,
            false
        )
        .is_ok());
    }

    #[test]
    fn a_manifest_declaring_an_unknown_mutating_endpoint_is_not_callable() {
        let w = writes(json!([
            {"op": "merge", "path": "/api/writes/merge", "mutates": true, "service": "forge"},
            {"op": "delete-branch", "path": "/api/writes/x", "mutates": true, "service": "forge"},
            {"op": "reply", "path": "/api/writes/reply", "mutates": false, "service": "forge"},
        ]));
        assert!(w.endpoints.is_empty());
        assert_eq!(
            w.refused.iter().map(|r| r.op.as_str()).collect::<Vec<_>>(),
            ["merge", "delete-branch", "reply"]
        );
        assert!(w.refused[0].why.contains("not a write the app knows"));
        assert!(w.refused[2].why.contains("mutates: true"));
        assert_eq!(WriteOp::parse("merge"), None);
        let d = digest("s", &reply());
        let e = gate(
            &w,
            WriteOp::Reply,
            &human(),
            &services(),
            Confirmation::Call(Some(&d)),
            &d,
            true,
        );
        assert!(e.unwrap_err().contains("declares no `reply` write"));
        // Negative control: declared as the app knows it, it is callable.
        let w = shipped_like(Some("forge"));
        assert!(gate(
            &w,
            WriteOp::Reply,
            &human(),
            &services(),
            Confirmation::Call(Some(&d)),
            &d,
            true
        )
        .is_ok());
    }

    #[test]
    fn a_mutating_endpoint_that_names_no_broker_service_is_refused() {
        let d = digest("s", &reply());
        let w = shipped_like(None);
        let e = gate(
            &w,
            WriteOp::Reply,
            &human(),
            &services(),
            Confirmation::Call(Some(&d)),
            &d,
            true,
        );
        assert!(e
            .unwrap_err()
            .contains("names no credential broker service"));
        // Naming one the source does not declare under its needs is no better.
        let w = shipped_like(Some("elsewhere"));
        let e = gate(
            &w,
            WriteOp::Reply,
            &human(),
            &services(),
            Confirmation::Call(Some(&d)),
            &d,
            true,
        );
        assert!(e.unwrap_err().contains("does not declare"));
        // Negative control: the declared service.
        let w = shipped_like(Some("forge"));
        assert!(gate(
            &w,
            WriteOp::Reply,
            &human(),
            &services(),
            Confirmation::Call(Some(&d)),
            &d,
            true
        )
        .is_ok());
    }

    #[test]
    fn the_addressee_and_kind_label_are_on_every_posted_comment_when_configured() {
        let addressing = Addressing {
            addressee: Some("alice".into()),
            kind: Some("question".into()),
        };
        let review = ForgeWrite::ReviewComments(ReviewComments {
            repo: "o/r".into(),
            number: 3,
            body: Some("A few notes.".into()),
            comments: vec![
                LineComment {
                    path: "src/a.rs".into(),
                    line: 4,
                    side: Side::Right,
                    body: "Why here?".into(),
                },
                LineComment {
                    path: "src/b.rs".into(),
                    line: 9,
                    side: Side::Left,
                    body: "@alice was this removed on purpose?".into(),
                },
            ],
        });
        let ForgeWrite::ReviewComments(r) = compose(review.clone(), &addressing).unwrap() else {
            unreachable!()
        };
        assert_eq!(r.body.as_deref(), Some("[question] @alice A few notes."));
        assert_eq!(r.comments[0].body, "[question] @alice Why here?");
        assert_eq!(
            r.comments[1].body,
            "[question] @alice was this removed on purpose?"
        );
        let ForgeWrite::Reply(rep) = compose(reply(), &addressing).unwrap() else {
            unreachable!()
        };
        assert_eq!(rep.body, "[question] @alice Fixed in the last push.");
        // Negative control: without addressing nothing is added.
        let ForgeWrite::ReviewComments(r) = compose(review, &Addressing::default()).unwrap() else {
            unreachable!()
        };
        assert_eq!(r.comments[0].body, "Why here?");
        // A mention that could be a team or a path, or a label that is not a
        // word, is refused.
        for bad in ["org/team", "a b", "", "-x"] {
            let a = Addressing {
                addressee: Some(bad.into()),
                kind: None,
            };
            assert!(compose(reply(), &a).is_err(), "{bad}");
        }
        let a = Addressing {
            addressee: None,
            kind: Some("[x]".into()),
        };
        assert!(compose(reply(), &a).is_err());
    }

    #[test]
    fn writes_are_part_of_the_trust_hash_and_listed_as_changing_things() {
        assert_eq!(canonical_writes(&Writes::default()), "");
        let w = shipped_like(Some("forge"));
        let c = canonical_writes(&w);
        assert!(c.starts_with(",\"writes\":[{\"op\":\"open-pr\",\"path\":\"/api/writes/open-pr\",\"service\":\"forge\"}"), "{c}");
        assert_ne!(c, canonical_writes(&shipped_like(Some("other"))));
        let s = summaries(&w);
        assert_eq!(s.len(), 3);
        assert!(s.iter().all(|a| a.mutates && a.kind == "write"));
        assert!(s[0].label.contains("broker service `forge`"));
    }

    #[test]
    fn a_manifests_writes_move_its_trust_hash_and_show_in_its_prompt() {
        use crate::sources::manifest::{parse_manifest, trust_hash, trust_summary};
        let base = json!({
            "contract": 1,
            "source": {"id": "forge", "label": "Forge", "version": "1"},
            "views": {"prs": {"list": "/api/prs"}},
            "linkHosts": [],
        });
        let mut with = base.clone();
        with["writes"] = json!([
            {"op": "reply", "path": "/api/writes/reply", "mutates": true, "service": "forge"},
            {"op": "merge", "path": "/api/writes/merge", "mutates": true, "service": "forge"}
        ]);
        let plain = parse_manifest(&base).unwrap();
        let m = parse_manifest(&with).unwrap();
        assert!(plain.writes.endpoints.is_empty());
        assert_eq!(m.writes.endpoints.len(), 1);
        assert_eq!(m.writes.refused[0].op, "merge");
        assert_ne!(trust_hash(&plain), trust_hash(&m));
        let mut other = with.clone();
        other["writes"][0]["service"] = json!("elsewhere");
        assert_ne!(trust_hash(&m), trust_hash(&parse_manifest(&other).unwrap()));
        let shown = trust_summary(&m);
        assert!(shown
            .actions
            .iter()
            .any(|a| a.id == "write:reply" && a.mutates && a.label.contains("`forge`")));
    }

    #[test]
    fn a_bad_write_path_or_a_twice_declared_op_refuses_the_manifest() {
        let bad = |v: Value| parse_writes(Some(&v)).unwrap_err().to_string();
        assert!(bad(json!({})).contains("must be a list"));
        assert!(
            bad(json!([{"op": "reply", "path": "http://x/y", "mutates": true}]))
                .contains("writes[0].path")
        );
        assert!(bad(json!([
            {"op": "reply", "path": "/a", "mutates": true, "service": "s"},
            {"op": "reply", "path": "/b", "mutates": true, "service": "s"}
        ]))
        .contains("declared twice"));
    }

    #[test]
    fn a_write_is_checked_before_it_is_sent() {
        let pr = |head: &str, title: &str| {
            ForgeWrite::OpenPr(OpenPr {
                repo: "o/r".into(),
                head: head.into(),
                base: "main".into(),
                title: title.into(),
                body: String::new(),
                draft: true,
            })
        };
        assert!(check_write(&pr("task/x", "Add x")).is_ok());
        assert!(check_write(&pr("main", "Add x")).is_err());
        assert!(check_write(&pr("a..b", "Add x")).is_err());
        assert!(check_write(&pr("-x", "Add x")).is_err());
        assert!(check_write(&pr("x", "two\nlines")).is_err());
        assert!(check_write(&pr("x", " ")).is_err());
        let mut w = reply();
        if let ForgeWrite::Reply(r) = &mut w {
            r.repo = "o/r/x".into();
        }
        assert!(check_write(&w).is_err());
        let w: ForgeWrite = serde_json::from_value(json!({
            "op": "reply", "repo": "o/r", "number": 2,
            "thread": {"kind": "line", "commentId": 11, "path": "a.rs", "line": 3, "side": "right"},
            "body": "ok"
        }))
        .unwrap();
        assert!(check_write(&w).is_ok());
        assert_eq!(request_body(&w, true)["write"]["thread"]["commentId"], 11);
        assert_eq!(request_body(&w, true)["confirmed"], true);
        assert_eq!(request_body(&w, false)["preview"], true);
        assert!(request_body(&w, false).get("confirmed").is_none());
        // Unknown fields are refused, so nothing the app did not check is sent.
        assert!(serde_json::from_value::<ForgeWrite>(json!({
            "op": "reply", "repo": "o/r", "number": 2, "thread": {"kind": "conversation"},
            "body": "ok", "merge": true
        }))
        .is_err());
    }

    #[test]
    fn a_preview_is_good_for_one_confirmed_call_and_not_after_it_expires() {
        let p = Previews::default();
        let t0 = Instant::now();
        p.keep("d", t0);
        assert!(p.take("d", t0 + Duration::from_secs(1)));
        assert!(!p.take("d", t0 + Duration::from_secs(2)), "taken once");
        p.keep("e", t0);
        assert!(!p.take("e", t0 + PREVIEW_TTL + Duration::from_secs(1)));
        assert!(!p.take("never", t0));
    }

    #[test]
    fn a_source_preview_reply_is_read_strictly() {
        let ok = json!({"preview": {"title": "Reply on #7 in o/r", "call": "POST /repos/o/r/issues/7/comments", "text": "hi"}});
        assert_eq!(
            parse_preview_reply(&ok, "d".into()).unwrap().call,
            "POST /repos/o/r/issues/7/comments"
        );
        let two_lines = json!({"preview": {"title": "a\nb", "call": "c", "text": "t"}});
        assert!(parse_preview_reply(&two_lines, "d".into()).is_err());
        assert!(parse_preview_reply(&json!({}), "d".into()).is_err());
    }

    fn proof(run: &str, ops: Vec<WriteOp>) -> AutoPostProof {
        AutoPostProof::checked(
            run,
            "ship",
            "github",
            "acme/*",
            "automation/",
            ops,
            true,
            "h",
        )
    }

    /// An automation run's write goes only under the automation's
    /// key-approved automatic posting: without the proof of it (a preview,
    /// a digest like a person's) it is refused before anything is sent.
    #[test]
    fn an_automation_run_is_refused_a_forge_write_without_its_auto_post_proof() {
        let w = shipped_like(Some("forge"));
        let d = digest("s", &reply());
        let run = CallActor::Automation("run-1".into());
        for c in [Confirmation::Preview, Confirmation::Call(Some(&d))] {
            let e = gate(&w, WriteOp::Reply, &run, &services(), c, &d, true).unwrap_err();
            assert!(e.contains("waits for the person"), "{e}");
        }
        // Negative control: the same call under its proof goes.
        let p = proof("run-1", vec![WriteOp::Reply]);
        let ok = gate(
            &w,
            WriteOp::Reply,
            &run,
            &services(),
            Confirmation::AutoPost(&p),
            "",
            false,
        );
        assert_eq!(ok.unwrap().path.path(), "/api/writes/reply");
    }

    /// A proof stands for one run and the writes its grant allows; a person
    /// never posts under one, and an agent is refused whatever it holds.
    #[test]
    fn an_auto_post_proof_covers_only_its_own_run_and_writes() {
        let w = shipped_like(Some("forge"));
        let p = proof("run-1", vec![WriteOp::Reply]);
        let asked = |caller: &CallActor, op: WriteOp| {
            gate(
                &w,
                op,
                caller,
                &services(),
                Confirmation::AutoPost(&p),
                "",
                false,
            )
        };
        let other = CallActor::Automation("run-2".into());
        assert!(asked(&other, WriteOp::Reply)
            .unwrap_err()
            .contains("another automation run"));
        let mine = CallActor::Automation("run-1".into());
        assert!(asked(&mine, WriteOp::OpenPr)
            .unwrap_err()
            .contains("does not allow `open-pr`"));
        assert!(asked(&human(), WriteOp::Reply)
            .unwrap_err()
            .contains("never by an automatic-posting grant"));
        assert!(asked(&CallActor::Agent("7".into()), WriteOp::Reply)
            .unwrap_err()
            .contains("only a person"));
        assert!(asked(&mine, WriteOp::Reply).is_ok());
        // The broker service rule still holds under a proof.
        let unbrokered = shipped_like(None);
        assert!(gate(
            &unbrokered,
            WriteOp::Reply,
            &mine,
            &services(),
            Confirmation::AutoPost(&p),
            "",
            false
        )
        .unwrap_err()
        .contains("names no credential broker service"));
    }

    /// What a proof covers: its repositories (any case) and, for a pull
    /// request, a head branch under its prefix and longer than it.
    #[test]
    fn an_auto_post_proof_covers_only_its_repositories_and_branch_prefix() {
        let p = proof("run-1", vec![WriteOp::OpenPr, WriteOp::Reply]);
        let pr = |repo: &str, head: &str| {
            ForgeWrite::OpenPr(OpenPr {
                repo: repo.into(),
                head: head.into(),
                base: "main".into(),
                title: "t".into(),
                body: String::new(),
                draft: true,
            })
        };
        assert_eq!(p.refusal(&pr("acme/app", "automation/w-1")), None);
        assert_eq!(p.refusal(&pr("Acme/App", "automation/w-1")), None);
        assert!(p
            .refusal(&pr("other/app", "automation/w-1"))
            .unwrap()
            .contains("not a repository"));
        for head in ["feature/w-1", "automation/", "automationx/w-1", "main"] {
            assert!(
                p.refusal(&pr("acme/app", head))
                    .unwrap()
                    .contains("branch prefix"),
                "{head}"
            );
        }
        let review = ForgeWrite::ReviewComments(ReviewComments {
            repo: "acme/app".into(),
            number: 3,
            body: Some("x".into()),
            comments: vec![],
        });
        assert!(p.refusal(&review).unwrap().contains("does not allow"));
    }
}
