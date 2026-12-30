//! Committing and pushing a contained agent's worktree from the app, as the
//! person, once the person has reviewed exactly what goes out.
//!
//! A contained agent works in a linked worktree whose repository data (the
//! clone's git folder and the worktree's own folder under it) stays outside
//! its container, so the agent cannot commit or push. The app does it on
//! the host with the person's git identity and credentials, and nothing in
//! a folder the agent writes can make that run a command:
//!
//! - the worktree's `.git` file must name its own folder in the clone the
//!   app recorded ([`crate::git::check_worktree_link`]), checked again
//!   before every step;
//! - staging, committing and pushing run against a **scratch repository**
//!   made for each review. Its config is the app's own (nearly empty), so
//!   nothing from the clone's or the worktree's config is read: no
//!   `include` or `includeIf`, no filter or diff driver, no credential
//!   helper, no remote, no hooks path. Only the person's own global config
//!   applies, under the overrides every git here gets (no hooks, no
//!   fsmonitor, the person's ssh command, no machine-wide config). Its
//!   `info/attributes` turns every filter off over the worktree's
//!   `.gitattributes` ([`NO_FILTERS`]), so not even a driver the person's
//!   own config defines runs on the agent's files: the bytes in the
//!   worktree are the bytes committed. New objects go straight into the
//!   clone's object store;
//! - the remote URL and the branch are the ones recorded when the agent
//!   started ([`read_target`]), never read from config again; a URL that
//!   names a remote helper (`ext::`, `fd::`, …) is refused;
//! - the push names one refspec, the new commit onto the recorded branch,
//!   never forced: the remote's default branch is refused, and so is a
//!   remote branch holding commits the reviewed base does not build on.
//!
//! What the person approves is [`review_hash`]: the worktree, the clone, the
//! branch, the remote, the base commit, the staged tree and the message.
//! [`push`] stages the worktree again and goes ahead only when that hash is
//! the one approved, so anything changed after the review needs a new one.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::git;

/// How a refusal starts.
pub const REFUSAL_LEAD: &str = "push refused:";
/// The refusal when what would be pushed is not what was approved.
pub const CHANGED: &str = "push refused: the change is not the one you reviewed (the worktree, its branch or the message changed since); review it again";
/// The most patch text one review holds. A larger change is refused rather
/// than shown in part: the person approves what they could read.
pub const MAX_PATCH_BYTES: usize = 32 * 1024 * 1024;
/// The scratch repository's `info/attributes`, which outranks every
/// `.gitattributes` in the worktree: no filter driver runs on any path.
pub const NO_FILTERS: &str = "* -filter\n";
/// The scratch repository's own branch (never pushed, never read).
const SCRATCH_HEAD: &str = "ref: refs/heads/push-review\n";

/// Variables a git started here must not inherit from the app's own
/// environment: each would point it at another repository, object store,
/// work tree or config than the ones chosen here.
const INHERITED_GIT_ENV: [&str; 10] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

/// The app's record of one agent's worktree: where its work goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    /// The agent's worktree: a linked worktree of the clone.
    pub worktree: PathBuf,
    /// The clone's shared git folder.
    pub common: PathBuf,
    /// The branch the worktree was on when the agent started.
    pub branch: String,
    /// Where the branch is pushed: the URL the clone named then.
    pub remote_url: String,
    /// The remote's name in the clone then (shown, never used to push).
    pub remote_name: String,
    /// The remote's default branch as the clone knew it then.
    pub default_branch: Option<String>,
}

/// One changed path, as a review lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    /// git's letter: `A` added, `M` modified, `D` deleted, `T` type change.
    pub status: String,
    /// Lines added and removed; `None` for a binary file.
    pub added: Option<u64>,
    pub deleted: Option<u64>,
    pub binary: bool,
}

/// What a review shows and what its approval covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    /// The branch's commit the change builds on.
    pub base: String,
    /// The worktree's content, staged: tracked and untracked files, ignored
    /// ones left out.
    pub tree: String,
    /// [`review_hash`] of this review with its message.
    pub hash: String,
    pub files: Vec<FileChange>,
    /// The whole patch (a binary file is named, its bytes are not shown).
    pub patch: String,
}

/// What a push did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pushed {
    pub commit: String,
    pub branch: String,
    pub remote_url: String,
    /// What did not follow on the host after the push (the clone's branch,
    /// the worktree's index), one line each.
    pub notes: Vec<String>,
}

fn bad(why: impl std::fmt::Display) -> String {
    format!("{REFUSAL_LEAD} {why}")
}

/// `p` as git takes it on Windows: without the `\\?\` prefix
/// `canonicalize` adds there.
fn for_git(p: &Path) -> PathBuf {
    let text = p.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    p.to_path_buf()
}

fn clear_env(cmd: &mut Command) -> &mut Command {
    for name in INHERITED_GIT_ENV {
        cmd.env_remove(name);
    }
    cmd
}

/// git in the clone's own git folder: reading its refs and config when the
/// agent starts, and moving the branch after a push.
fn in_clone(common: &Path) -> Command {
    let mut cmd = git::command(git::PROGRAM, common);
    let mut flag = OsString::from("--git-dir=");
    flag.push(common);
    cmd.arg(flag);
    clear_env(&mut cmd);
    cmd
}

fn output(cmd: &mut Command) -> Result<Output, String> {
    cmd.stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git could not run: {e}"))
}

fn bytes(cmd: &mut Command, what: &str) -> Result<Vec<u8>, String> {
    let out = output(cmd)?;
    if !out.status.success() {
        return Err(format!(
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn text(cmd: &mut Command, what: &str) -> Result<String, String> {
    bytes(cmd, what).map(|b| String::from_utf8_lossy(&b).trim().to_owned())
}

/// One config value of the clone (its own file and the person's), with no
/// include followed. `None` when unset.
fn config_get(common: &Path, key: &str) -> Option<String> {
    text(
        in_clone(common).args(["config", "--no-includes", "--get", key]),
        "reading the config",
    )
    .ok()
    .filter(|v| !v.is_empty())
}

/// Whether `name` is a plain remote name (not `.`, not an option).
fn is_remote_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '.'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Why `url` may not be pushed to: empty, shaped like an option, holding a
/// control character, or naming a remote helper (`<transport>::<address>`),
/// which runs a program of its own.
pub fn url_refusal(url: &str) -> Option<String> {
    if url.trim().is_empty() {
        return Some(bad("the remote has no URL"));
    }
    if url.starts_with('-') || url.chars().any(char::is_control) {
        return Some(bad(format!("`{url}` is not a remote URL")));
    }
    if let Some((scheme, _)) = url.split_once("::") {
        if !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return Some(bad(format!(
                "`{url}` names a remote helper (`{scheme}::`), which runs a program; push to a plain URL"
            )));
        }
    }
    None
}

/// The worktree's own git folder in the clone, once its `.git` file is
/// checked to name it.
fn linked_admin(worktree: &Path, common: &Path) -> Result<PathBuf, String> {
    git::check_worktree_link(worktree, &[common.to_path_buf()]).map_err(|e| {
        bad(format!(
            "{e} (review and push works in a linked worktree of the project's clone, whose \
             repository data stays out of the agent's reach)"
        ))
    })?;
    git::linked_git_dir(worktree).ok_or_else(|| bad("the worktree's git folder is missing"))
}

/// The branch a worktree is on, from its own `HEAD` in the clone.
fn branch_of(admin: &Path) -> Result<String, String> {
    let head = fs::read_to_string(admin.join("HEAD"))
        .map_err(|e| bad(format!("the worktree's HEAD: {e}")))?;
    let branch = head
        .trim()
        .strip_prefix("ref: refs/heads/")
        .ok_or_else(|| bad("the worktree is not on a branch"))?;
    if !crate::workspace::is_valid_branch(branch) {
        return Err(bad(format!(
            "`{branch}` is not a branch name pushed from here"
        )));
    }
    Ok(branch.to_owned())
}

/// Record where `worktree`'s work goes: the clone of `project_root` it
/// must be a linked worktree of, its branch, the remote that branch pushes
/// to (`branch.<name>.remote`, else `origin`) with its push URL, and the
/// remote's default branch. Read from the clone's git folder, which the
/// agent cannot reach, when the agent starts; [`push`] uses this record and
/// never reads the config again.
pub fn read_target(project_root: &Path, worktree: &Path) -> Result<Target, String> {
    let common = git::common_dir(project_root)
        .filter(|c| c.is_dir())
        .map(|c| for_git(&c))
        .ok_or_else(|| bad(format!("{} has no git repository", project_root.display())))?;
    let worktree = for_git(worktree);
    let admin = linked_admin(&worktree, &common)?;
    let branch = branch_of(&admin)?;
    let remote_name = config_get(&common, &format!("branch.{branch}.remote"))
        .unwrap_or_else(|| "origin".to_owned());
    if !is_remote_name(&remote_name) {
        return Err(bad(format!(
            "the branch's remote `{remote_name}` is not a remote this pushes to"
        )));
    }
    let remote_url = config_get(&common, &format!("remote.{remote_name}.pushurl"))
        .or_else(|| config_get(&common, &format!("remote.{remote_name}.url")))
        .ok_or_else(|| {
            bad(format!(
                "the clone has no URL for the remote `{remote_name}`"
            ))
        })?;
    if let Some(why) = url_refusal(&remote_url) {
        return Err(why);
    }
    let prefix = format!("refs/remotes/{remote_name}/");
    let head_ref = format!("{prefix}HEAD");
    let default_branch = text(
        in_clone(&common).args(["symbolic-ref", "-q", head_ref.as_str()]),
        "reading the remote's default branch",
    )
    .ok()
    .and_then(|r| r.strip_prefix(&prefix).map(str::to_owned));
    Ok(Target {
        worktree,
        common,
        branch,
        remote_url,
        remote_name,
        default_branch,
    })
}

/// The approval's content hash: SHA-256 over every field, each with its
/// length, lowercase hex.
pub fn review_hash(t: &Target, base: &str, tree: &str, message: &str) -> String {
    let worktree = t.worktree.to_string_lossy();
    let common = t.common.to_string_lossy();
    let mut h = Sha256::new();
    for part in [
        "chappa push review v1",
        worktree.as_ref(),
        common.as_ref(),
        t.branch.as_str(),
        t.remote_url.as_str(),
        base,
        tree,
        message,
    ] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A scratch repository: removed when dropped.
struct Scratch {
    dir: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn scratch_config(format: &str) -> &'static str {
    if format == "sha256" {
        "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\tlogallrefupdates = false\n[extensions]\n\tobjectformat = sha256\n"
    } else {
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tlogallrefupdates = false\n"
    }
}

impl Scratch {
    /// A new scratch repository under `root` for `t`'s clone: the clone's
    /// object format, its `info/exclude` (the person's own ignore list), and
    /// [`NO_FILTERS`].
    fn new(root: &Path, t: &Target) -> Result<Scratch, String> {
        let format = text(
            in_clone(&t.common).args(["rev-parse", "--show-object-format"]),
            "reading the clone's object format",
        )?;
        if format != "sha1" && format != "sha256" {
            return Err(bad(format!(
                "the clone's object format `{format}` is unknown"
            )));
        }
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).map_err(|e| bad(format!("no random name: {e}")))?;
        let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let s = Scratch {
            dir: root.join(format!("push-review-{name}")),
        };
        let made = (|| -> std::io::Result<()> {
            for d in ["objects", "refs/heads", "refs/tags", "info"] {
                fs::create_dir_all(s.dir.join(d))?;
            }
            fs::write(s.dir.join("HEAD"), SCRATCH_HEAD)?;
            fs::write(s.dir.join("config"), scratch_config(&format))?;
            fs::write(s.dir.join("info").join("attributes"), NO_FILTERS)?;
            if let Ok(exclude) = fs::read(t.common.join("info").join("exclude")) {
                fs::write(s.dir.join("info").join("exclude"), exclude)?;
            }
            Ok(())
        })();
        made.map_err(|e| bad(format!("{}: {e}", s.dir.display())))?;
        Ok(s)
    }

    /// git in this scratch repository over `t`'s worktree, writing objects
    /// into the clone's store.
    fn git(&self, t: &Target) -> Command {
        let mut cmd = git::command(git::PROGRAM, &self.dir);
        clear_env(&mut cmd);
        cmd.env("GIT_DIR", &self.dir)
            .env("GIT_WORK_TREE", &t.worktree)
            .env("GIT_INDEX_FILE", self.dir.join("index"))
            .env("GIT_OBJECT_DIRECTORY", t.common.join("objects"));
        cmd
    }
}

/// The worktree staged: its branch's commit and the tree of everything in
/// it now (tracked and untracked files, ignored ones left out).
struct Staged {
    base: String,
    tree: String,
}

fn stage(t: &Target, s: &Scratch) -> Result<Staged, String> {
    let admin = linked_admin(&t.worktree, &t.common)?;
    let now = branch_of(&admin)?;
    if now != t.branch {
        return Err(bad(format!(
            "the worktree is on `{now}` now, not on `{}` as when the agent started",
            t.branch
        )));
    }
    let base = text(
        in_clone(&t.common)
            .args(["rev-parse", "--verify", "-q"])
            .arg(format!("refs/heads/{}^{{commit}}", t.branch)),
        "reading the branch",
    )?;
    if !git::is_commit_shaped(&base) {
        return Err(bad(format!("the branch `{}` has no commit", t.branch)));
    }
    text(
        s.git(t).args(["read-tree", base.as_str()]),
        "reading the branch's tree",
    )?;
    text(s.git(t).args(["add", "--all"]), "staging the worktree")?;
    let tree = text(s.git(t).arg("write-tree"), "writing the tree")?;
    if !git::is_commit_shaped(&tree) {
        return Err(bad("the staged tree has no id"));
    }
    Ok(Staged { base, tree })
}

/// The changed paths from `diff-tree -z --numstat` and `--name-status`
/// output: in git's order, each with its line counts (none for a binary
/// file, which numstat marks `-`).
pub fn parse_files(numstat: &[u8], name_status: &[u8]) -> Vec<FileChange> {
    let mut counts: HashMap<String, (Option<u64>, Option<u64>)> = HashMap::new();
    for record in numstat.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let record = String::from_utf8_lossy(record);
        let mut parts = record.splitn(3, '\t');
        if let (Some(a), Some(d), Some(path)) = (parts.next(), parts.next(), parts.next()) {
            counts.insert(path.to_owned(), (a.parse().ok(), d.parse().ok()));
        }
    }
    let mut out = Vec::new();
    let mut fields = name_status.split(|b| *b == 0);
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        if status.is_empty() {
            break;
        }
        let path = String::from_utf8_lossy(path).into_owned();
        let found = counts.get(&path).copied();
        let (added, deleted) = found.unwrap_or((None, None));
        out.push(FileChange {
            status: String::from_utf8_lossy(status).into_owned(),
            binary: matches!(found, Some((None, None))),
            added,
            deleted,
            path,
        });
    }
    out
}

/// Stage `t`'s worktree in a scratch repository under `scratch_root` and
/// show the change against its branch: the paths, the whole patch, and the
/// hash an approval of it with `message` covers.
pub fn review(t: &Target, message: &str, scratch_root: &Path) -> Result<Review, String> {
    let s = Scratch::new(scratch_root, t)?;
    let Staged { base, tree } = stage(t, &s)?;
    let range = [base.as_str(), tree.as_str()];
    let numstat = bytes(
        s.git(t)
            .args(["diff-tree", "-r", "-z", "--no-renames", "--numstat"])
            .args(range),
        "listing the change",
    )?;
    let names = bytes(
        s.git(t)
            .args(["diff-tree", "-r", "-z", "--no-renames", "--name-status"])
            .args(range),
        "listing the change",
    )?;
    let patch = bytes(
        s.git(t)
            .args(["diff-tree", "-r", "-p", "--no-renames", "--no-color"])
            .args(git::NO_DIFF_HELPERS)
            .args(range),
        "showing the change",
    )?;
    if patch.len() > MAX_PATCH_BYTES {
        return Err(bad(format!(
            "the change is {} MB of patch, more than this shows ({} MB); split it",
            patch.len() / (1024 * 1024),
            MAX_PATCH_BYTES / (1024 * 1024)
        )));
    }
    Ok(Review {
        hash: review_hash(t, &base, &tree, message),
        files: parse_files(&numstat, &names),
        patch: String::from_utf8_lossy(&patch).into_owned(),
        base,
        tree,
    })
}

/// The most bytes [`write_tree_files`] writes out.
pub const TREE_FILES_BYTES_CAP: u64 = 64 * 1024 * 1024;

/// Whether `path` (relative, `/` separators) is a plain path inside a
/// folder: no `..`, no root, no empty or `.` part.
fn plain_rel(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !path.contains(':')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Write the files of `tree` (a tree of `t`'s clone) at `paths` (relative
/// to the tree's top, `/` separators) under `dest`, as plain files, and
/// name those written. What the tree does not hold at a path as a regular
/// file (nothing, a link, a submodule) is not written. Read through a
/// scratch repository, like [`review`]: no config of the clone's or the
/// worktree's is read. The files are exactly the tree's bytes, so what is
/// read from `dest` is what the tree holds.
pub fn write_tree_files(
    t: &Target,
    tree: &str,
    paths: &[String],
    scratch_root: &Path,
    dest: &Path,
) -> Result<Vec<String>, String> {
    if !git::is_commit_shaped(tree) {
        return Err(bad("the tree has no id"));
    }
    let wanted: std::collections::BTreeSet<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|p| plain_rel(p))
        .collect();
    let s = Scratch::new(scratch_root, t)?;
    let mut written = Vec::new();
    let mut total = 0u64;
    let list: Vec<&str> = wanted.iter().copied().collect();
    for chunk in list.chunks(200) {
        let listed = bytes(
            s.git(t)
                .env("GIT_LITERAL_PATHSPECS", "1")
                .args(["ls-tree", "-r", "-z", "--full-tree", tree, "--"])
                .args(chunk),
            "listing the tree",
        )?;
        for record in listed.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let record = String::from_utf8_lossy(record);
            let Some((meta, path)) = record.split_once('\t') else {
                continue;
            };
            let mut fields = meta.split(' ');
            let (Some(mode), Some(kind), Some(id)) = (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if kind != "blob"
                || !(mode == "100644" || mode == "100755")
                || !wanted.contains(path)
                || !git::is_commit_shaped(id)
            {
                continue;
            }
            let data = bytes(s.git(t).args(["cat-file", "blob", id]), "reading a file")?;
            total += data.len() as u64;
            if total > TREE_FILES_BYTES_CAP {
                return Err(bad(format!(
                    "the files to read from the tree hold more than {} MiB",
                    TREE_FILES_BYTES_CAP / (1024 * 1024)
                )));
            }
            let out = dest.join(path);
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| bad(format!("{}: {e}", parent.display())))?;
            }
            fs::write(&out, &data).map_err(|e| bad(format!("{}: {e}", out.display())))?;
            written.push(path.to_owned());
        }
    }
    Ok(written)
}

/// What the remote says about the push: its default branch and the
/// branch's commit there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteFacts {
    pub default_branch: Option<String>,
    pub tip: Option<String>,
}

/// `ls-remote --symref <url> HEAD refs/heads/<branch>` output, read.
pub fn parse_ls_remote(text: &str, branch: &str) -> RemoteFacts {
    let wanted = format!("refs/heads/{branch}");
    let mut facts = RemoteFacts::default();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("ref: ") {
            if let Some((target, "HEAD")) = rest.split_once('\t') {
                facts.default_branch = target.strip_prefix("refs/heads/").map(str::to_owned);
            }
        } else if let Some((id, name)) = line.split_once('\t') {
            if name == wanted {
                facts.tip = Some(id.to_owned());
            }
        }
    }
    facts
}

fn default_branch_refusal(t: &Target) -> String {
    bad(format!(
        "`{}` is the remote's default branch; push the agent's work to a branch of its own and \
         open a pull request",
        t.branch
    ))
}

/// Commit `t`'s worktree with `message` and push it to the recorded remote
/// and branch, as the person, when the change staged now is exactly the
/// one `approved` (its [`review_hash`]). Refused for the remote's default
/// branch and for a remote branch the base does not build on (that push
/// would be a forced one). After the push the clone's branch moves to the
/// new commit and the worktree's index follows, so the worktree reads as
/// committed.
pub fn push(
    t: &Target,
    message: &str,
    approved: &str,
    scratch_root: &Path,
) -> Result<Pushed, String> {
    if message.trim().is_empty() {
        return Err(bad("the commit message is empty"));
    }
    if let Some(why) = url_refusal(&t.remote_url) {
        return Err(why);
    }
    if !crate::workspace::is_valid_branch(&t.branch) {
        return Err(bad(format!("`{}` is not a branch name", t.branch)));
    }
    if t.default_branch.as_deref() == Some(t.branch.as_str()) {
        return Err(default_branch_refusal(t));
    }
    let s = Scratch::new(scratch_root, t)?;
    let Staged { base, tree } = stage(t, &s)?;
    if review_hash(t, &base, &tree, message) != approved {
        return Err(CHANGED.to_owned());
    }
    let listed = text(
        s.git(t)
            .args(["ls-remote", "--symref", "--"])
            .arg(&t.remote_url)
            .arg("HEAD")
            .arg(format!("refs/heads/{}", t.branch)),
        "reading the remote",
    )?;
    let remote = parse_ls_remote(&listed, &t.branch);
    // A remote that names no default (an empty repository, or a HEAD that
    // points at a branch not created yet) could take this very push as its
    // default branch: refused rather than guessed.
    match remote.default_branch.as_deref() {
        None => {
            return Err(bad(
                "the remote does not say which branch is its default (it is empty, or its \
                 default branch does not exist yet), so this push could become it; push that \
                 first another way",
            ))
        }
        Some(d) if d == t.branch => return Err(default_branch_refusal(t)),
        Some(_) => {}
    }
    if let Some(tip) = remote.tip.as_deref().filter(|tip| *tip != base) {
        let builds_on = git::is_commit_shaped(tip)
            && output(
                s.git(t)
                    .args(["merge-base", "--is-ancestor", tip, base.as_str()]),
            )?
            .status
            .success();
        if !builds_on {
            return Err(bad(format!(
                "`{}` on the remote has commits the worktree does not build on; pushing would \
                 overwrite them, which this never does",
                t.branch
            )));
        }
    }
    // A worktree that holds nothing beyond its branch's commits (the work
    // was committed there already) pushes that commit as it is: an empty
    // commit on top would say nothing.
    let base_tree = text(
        in_clone(&t.common)
            .args(["rev-parse", "--verify", "-q"])
            .arg(format!("{base}^{{tree}}")),
        "reading the branch's tree",
    )?;
    let commit = if base_tree == tree {
        base.clone()
    } else {
        let message_file = s.dir.join("MESSAGE");
        fs::write(&message_file, message).map_err(|e| bad(format!("the message: {e}")))?;
        text(
            s.git(t)
                .args(["commit-tree", tree.as_str(), "-p", base.as_str(), "-F"])
                .arg(message_file),
            "making the commit",
        )?
    };
    if !git::is_commit_shaped(&commit) {
        return Err(bad("the commit has no id"));
    }
    let branch_ref = format!("refs/heads/{}", t.branch);
    text(
        s.git(t)
            .args([
                "push",
                "--porcelain",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "--",
            ])
            .arg(&t.remote_url)
            .arg(format!("{commit}:{branch_ref}")),
        "the push",
    )?;
    let mut notes = Vec::new();
    if commit == base {
        return Ok(Pushed {
            commit,
            branch: t.branch.clone(),
            remote_url: t.remote_url.clone(),
            notes,
        });
    }
    let moved = text(
        in_clone(&t.common).args([
            "update-ref",
            "-m",
            "pushed after review",
            branch_ref.as_str(),
            commit.as_str(),
            base.as_str(),
        ]),
        "moving the clone's branch",
    );
    match moved {
        Ok(_) => {
            let indexed = linked_admin(&t.worktree, &t.common).and_then(|_| {
                let mut cmd = git::command(git::PROGRAM, &t.worktree);
                clear_env(&mut cmd);
                text(
                    cmd.args(["read-tree", commit.as_str()]),
                    "updating the worktree's index",
                )
            });
            if let Err(e) = indexed {
                notes.push(e);
            }
        }
        Err(e) => notes.push(e),
    }
    Ok(Pushed {
        commit,
        branch: t.branch.clone(),
        remote_url: t.remote_url.clone(),
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_helper_url_is_refused() {
        for url in [
            "ext::sh -c touch% /tmp/x",
            "fd::3",
            "EXT::x",
            "",
            "-uhttps://x",
            "https://x\n",
        ] {
            assert!(url_refusal(url).is_some(), "{url:?}");
        }
        for url in [
            "https://example.com/o/r.git",
            "git@example.com:o/r.git",
            "ssh://git@example.com/o/r.git",
            "/srv/git/r.git",
            r"C:\code\remote.git",
        ] {
            assert_eq!(url_refusal(url), None, "{url}");
        }
    }

    #[test]
    fn ls_remote_names_the_default_branch_and_the_tip() {
        let text = "ref: refs/heads/main\tHEAD\n1111111111111111111111111111111111111111\tHEAD\n2222222222222222222222222222222222222222\trefs/heads/feat\n";
        assert_eq!(
            parse_ls_remote(text, "feat"),
            RemoteFacts {
                default_branch: Some("main".into()),
                tip: Some("2".repeat(40)),
            }
        );
        assert_eq!(parse_ls_remote(text, "other").tip, None);
    }

    #[test]
    fn the_file_list_marks_binary_files() {
        let numstat = b"1\t0\ta.txt\x00-\t-\tlogo.png\x00";
        let names = b"M\x00a.txt\x00A\x00logo.png\x00D\x00gone.txt\x00";
        let files = parse_files(numstat, names);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].added, Some(1));
        assert!(!files[0].binary);
        assert!(files[1].binary);
        assert_eq!(files[1].status, "A");
        assert!(!files[2].binary, "a path numstat did not list");
    }

    #[test]
    fn the_hash_moves_with_every_field() {
        let t = Target {
            worktree: "/w".into(),
            common: "/c/.git".into(),
            branch: "feat".into(),
            remote_url: "https://example.com/r.git".into(),
            remote_name: "origin".into(),
            default_branch: Some("main".into()),
        };
        let h = review_hash(&t, "b", "t", "m");
        assert_eq!(h.len(), 64);
        assert_ne!(h, review_hash(&t, "b", "t", "m2"));
        assert_ne!(h, review_hash(&t, "b", "t2", "m"));
        assert_ne!(h, review_hash(&t, "b2", "t", "m"));
        let other = Target {
            remote_url: "https://example.com/other.git".into(),
            ..t.clone()
        };
        assert_ne!(h, review_hash(&other, "b", "t", "m"));
        let other = Target {
            branch: "feat2".into(),
            ..t.clone()
        };
        assert_ne!(h, review_hash(&other, "b", "t", "m"));
        // The display name is not part of where the push goes.
        let renamed = Target {
            remote_name: "upstream".into(),
            ..t.clone()
        };
        assert_eq!(h, review_hash(&renamed, "b", "t", "m"));
    }
}
