//! The snapshot a stack job builds from: a worktree's commit plus every
//! change on top of it (staged, unstaged and untracked, ignored files
//! left out), read by the app, never handed over as a path.
//!
//! The worktree is written by whoever works in it (an agent), so reading
//! it is careful:
//!
//! - git runs only through [`crate::git`] and only after
//!   [`crate::git::KnownRepos::check`] says the worktree's `.git` belongs
//!   to a clone the project knows; it lists names and reads the commit's
//!   tree, and never runs a filter, a diff driver or a hook;
//! - **no link is followed**: a path whose folder on the way is a link is
//!   skipped, a file is opened only after its own entry was seen to be a
//!   plain file and checked again once open, and a link is carried as a
//!   link only when its target stays inside the worktree (one that points
//!   out is skipped and named in the notes). A worktree link to the
//!   person's key file therefore never brings the key into a job;
//! - the whole snapshot has a size cap; over it, nothing is taken.
//!
//! What the record keeps is the commit and a **patch hash**: SHA-256 over
//! the sorted list of paths that differ from the commit (added, changed,
//! deleted) with their git blob ids, so two snapshots with the same commit
//! and the same changes hash the same, whatever the order files were read.

use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::git::{KnownRepos, Pin};

/// One entry of a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// A plain file (its bytes go to the sink).
    File {
        rel: String,
        executable: bool,
        len: u64,
    },
    /// A link whose target stays inside the worktree.
    Link { rel: String, target: String },
}

impl Entry {
    pub fn rel(&self) -> &str {
        match self {
            Entry::File { rel, .. } | Entry::Link { rel, .. } => rel,
        }
    }
}

/// What a snapshot was taken from and holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The worktree's commit, `None` in a repository with no commit yet.
    pub head: Option<String>,
    /// See the module doc; lowercase hex.
    pub patch_hash: String,
    /// Paths that differ from the commit.
    pub added: u32,
    pub changed: u32,
    pub deleted: u32,
    /// Entries taken and their content bytes.
    pub files: u32,
    pub bytes: u64,
    /// What was left out, and why (one line each).
    pub notes: Vec<String>,
}

/// Why no snapshot was taken.
pub type SnapshotError = String;

/// Where each entry goes, with its bytes (empty for a link).
pub type Sink<'a> = dyn FnMut(&Entry, &[u8]) -> Result<(), String> + 'a;

fn git(dir: &Path, pin: &Pin, args: &[&str]) -> Result<Vec<u8>, SnapshotError> {
    let out = crate::git::command_pinned(crate::git::PROGRAM, dir, pin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("git could not run: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// A relative path from git, as safe to join under the worktree: no
/// absolute path, no `..`, nothing inside a `.git` folder.
fn safe_rel(rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.contains('\0') {
        return None;
    }
    let p = Path::new(rel);
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(n) => {
                if n.eq_ignore_ascii_case(".git") {
                    return None;
                }
                out.push(n);
            }
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Whether every folder on the way from `root` to `rel`'s parent is a
/// plain folder (not a link, not a junction).
fn plain_folders(root: &Path, rel: &Path) -> bool {
    let mut at = root.to_path_buf();
    let parts: Vec<_> = rel.components().collect();
    for c in &parts[..parts.len().saturating_sub(1)] {
        at.push(c);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() && !is_reparse(&m) => {}
            _ => return false,
        }
    }
    true
}

#[cfg(windows)]
fn is_reparse(m: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse(_m: &fs::Metadata) -> bool {
    false
}

/// Open `path` for reading without following a link at its last step.
#[cfg(unix)]
fn open_no_follow(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Windows: open the entry itself when it is a reparse point (it is then
/// refused below), never what it points at.
#[cfg(windows)]
fn open_no_follow(path: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Whether the file just opened is the entry that was looked at.
#[cfg(unix)]
fn same_file(before: &fs::Metadata, opened: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == opened.dev() && before.ino() == opened.ino() && opened.is_file()
}

#[cfg(not(unix))]
fn same_file(_before: &fs::Metadata, opened: &fs::Metadata) -> bool {
    opened.is_file() && !is_reparse(opened)
}

#[cfg(unix)]
fn executable(m: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_m: &fs::Metadata) -> bool {
    false
}

/// A link's target as the snapshot may carry it: relative, and still
/// inside the worktree once applied to the link's folder.
fn link_inside(rel: &Path, target: &Path) -> bool {
    if target.is_absolute() || target.has_root() {
        return false;
    }
    let mut depth: i64 = rel.components().count() as i64 - 1;
    for c in target.components() {
        match c {
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            Component::Normal(n) => {
                if n.eq_ignore_ascii_case(".git") {
                    return false;
                }
                depth += 1;
            }
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

fn blob_id(bytes: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(format!("blob {}\0", bytes.len()).as_bytes());
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The commit's tree: path → (mode, blob id).
fn head_tree(dir: &Path, pin: &Pin) -> Result<BTreeMap<String, (String, String)>, SnapshotError> {
    let raw = git(dir, pin, &["ls-tree", "-r", "-z", "--full-tree", "HEAD"])?;
    let mut out = BTreeMap::new();
    for rec in raw.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let text = String::from_utf8_lossy(rec);
        let Some((meta, path)) = text.split_once('\t') else {
            continue;
        };
        let mut it = meta.split(' ');
        let (Some(mode), Some(kind), Some(id)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        if kind == "blob" {
            out.insert(path.to_owned(), (mode.to_owned(), id.to_owned()));
        }
    }
    Ok(out)
}

/// Take the snapshot of `worktree`: every entry, in path order, goes to
/// `sink` with its bytes (empty for a link). `known` decides whether git
/// may run there. Over `max_bytes` of content, the snapshot is refused.
pub fn take(
    worktree: &Path,
    known: &KnownRepos,
    max_bytes: u64,
    sink: &mut Sink<'_>,
) -> Result<Snapshot, SnapshotError> {
    let root = fs::canonicalize(worktree)
        .map_err(|e| format!("{} cannot be read: {e}", worktree.display()))?;
    let pin = known.pin(&root)?;
    let head = git(
        &root,
        &pin,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )
    .ok()
    .map(|o| String::from_utf8_lossy(&o).trim().to_owned())
    .filter(|h| crate::git::is_commit_shaped(h));
    let tree = match &head {
        Some(_) => head_tree(&root, &pin)?,
        None => BTreeMap::new(),
    };
    let listed = git(
        &root,
        &pin,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let names: BTreeSet<String> = listed
        .split(|b| *b == 0)
        .filter(|r| !r.is_empty())
        .map(|r| String::from_utf8_lossy(r).into_owned())
        .collect();
    let mut snap = Snapshot {
        head,
        ..Default::default()
    };
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut patch: Vec<String> = Vec::new();
    for name in &names {
        let Some(rel) = safe_rel(name) else {
            snap.notes
                .push(format!("{name}: not a plain relative path, left out"));
            continue;
        };
        let full = root.join(&rel);
        if !plain_folders(&root, &rel) {
            snap.notes
                .push(format!("{name}: a folder on its way is a link, left out"));
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&full) else {
            // Listed but gone: deleted in the worktree.
            continue;
        };
        let head_entry = tree.get(name);
        let (entry, bytes, mode, id) = if meta.file_type().is_symlink() || is_reparse(&meta) {
            let Ok(target) = fs::read_link(&full) else {
                snap.notes
                    .push(format!("{name}: an unreadable link, left out"));
                continue;
            };
            if !link_inside(&rel, &target) {
                snap.notes.push(format!(
                    "{name}: a link that points out of the worktree, left out"
                ));
                continue;
            }
            let target = target.to_string_lossy().replace('\\', "/");
            let id = blob_id(target.as_bytes());
            (
                Entry::Link {
                    rel: name.clone(),
                    target,
                },
                Vec::new(),
                "120000".to_owned(),
                id,
            )
        } else if meta.is_file() {
            let mut file = match open_no_follow(&full) {
                Ok(f) => f,
                Err(e) => {
                    snap.notes
                        .push(format!("{name}: could not be read ({e}), left out"));
                    continue;
                }
            };
            let same = file
                .metadata()
                .is_ok_and(|opened| same_file(&meta, &opened));
            if !same {
                snap.notes.push(format!(
                    "{name}: changed into something else while it was read, left out"
                ));
                continue;
            }
            let room = max_bytes.saturating_sub(snap.bytes);
            let mut bytes = Vec::new();
            (&mut file)
                .take(room.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(|e| format!("{name} could not be read: {e}"))?;
            if bytes.len() as u64 > room {
                return Err(format!(
                    "the snapshot is over its cap of {} MB; make the worktree smaller or raise `snapshotMaxMb`",
                    max_bytes / (1024 * 1024)
                ));
            }
            let exec = match head_entry {
                Some((m, _)) if cfg!(not(unix)) => m == "100755",
                _ => executable(&meta),
            };
            let id = blob_id(&bytes);
            (
                Entry::File {
                    rel: name.clone(),
                    executable: exec,
                    len: bytes.len() as u64,
                },
                bytes,
                if exec { "100755" } else { "100644" }.to_owned(),
                id,
            )
        } else {
            snap.notes.push(format!(
                "{name}: not a file or a link (a nested repository or a device), left out"
            ));
            continue;
        };
        match head_entry {
            None => {
                snap.added += 1;
                patch.push(format!("A {mode} {id} {name}"));
            }
            Some((m, h)) if *h != id || *m != mode => {
                snap.changed += 1;
                patch.push(format!("M {mode} {id} {name}"));
            }
            Some(_) => {}
        }
        snap.bytes += bytes.len() as u64;
        snap.files += 1;
        seen.insert(name.clone());
        sink(&entry, &bytes)?;
    }
    for name in tree.keys() {
        if !seen.contains(name)
            && !snap
                .notes
                .iter()
                .any(|n| n.starts_with(&format!("{name}:")))
        {
            snap.deleted += 1;
            patch.push(format!("D {name}"));
        }
    }
    patch.sort();
    let mut h = Sha256::new();
    h.update(b"chappa snapshot patch v1\0");
    for line in &patch {
        h.update(line.as_bytes());
        h.update(b"\n");
    }
    snap.patch_hash = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn setup_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", dir.join("no-global-config"))
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "{:?}", out);
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        setup_git(r, &["init", "-q"]);
        fs::write(r.join("a.txt"), "one\n").unwrap();
        fs::write(r.join("gone.txt"), "bye\n").unwrap();
        fs::write(r.join(".gitignore"), "ignored/\n").unwrap();
        setup_git(r, &["add", "."]);
        setup_git(r, &["commit", "-q", "-m", "first"]);
        dir
    }

    fn take_all(dir: &Path) -> (Snapshot, BTreeMap<String, Vec<u8>>, Vec<Entry>) {
        let known = KnownRepos::new(dir, &[]);
        let mut files = BTreeMap::new();
        let mut entries = Vec::new();
        let snap = take(dir, &known, 1 << 20, &mut |e, b| {
            files.insert(e.rel().to_owned(), b.to_vec());
            entries.push(e.clone());
            Ok(())
        })
        .unwrap();
        (snap, files, entries)
    }

    /// The snapshot is the commit plus the worktree's changes: an edit,
    /// an untracked file and a deletion all show, ignored files do not,
    /// and the patch hash moves with the changes only.
    #[test]
    fn a_snapshot_holds_the_commit_the_diff_and_untracked_files() {
        let dir = repo();
        let r = dir.path();
        let (clean, _, _) = take_all(r);
        assert!(clean.head.is_some());
        assert_eq!((clean.added, clean.changed, clean.deleted), (0, 0, 0));
        fs::write(r.join("a.txt"), "two\n").unwrap();
        fs::write(r.join("new.txt"), "untracked\n").unwrap();
        fs::remove_file(r.join("gone.txt")).unwrap();
        fs::create_dir_all(r.join("ignored")).unwrap();
        fs::write(r.join("ignored/secret"), "x").unwrap();
        let (snap, files, _) = take_all(r);
        assert_eq!(snap.head, clean.head);
        assert_eq!(
            (snap.added, snap.changed, snap.deleted),
            (1, 1, 1),
            "{snap:?}"
        );
        assert_eq!(files["a.txt"], b"two\n");
        assert_eq!(files["new.txt"], b"untracked\n");
        assert!(!files.contains_key("gone.txt"));
        assert!(!files.keys().any(|k| k.starts_with("ignored")));
        assert_ne!(snap.patch_hash, clean.patch_hash);
        // The same changes hash the same.
        assert_eq!(take_all(r).0.patch_hash, snap.patch_hash);
        // Over the cap, nothing is taken.
        let err = take(r, &KnownRepos::new(r, &[]), 4, &mut |_, _| Ok(())).unwrap_err();
        assert!(err.contains("cap"), "{err}");
    }

    /// A link to a file outside the worktree (the person's key, say) never
    /// brings that file into the snapshot, and neither does a folder link
    /// on the way; a link that stays inside is carried as a link.
    #[cfg(unix)]
    #[test]
    fn a_snapshot_never_follows_a_link_out_of_the_worktree() {
        let dir = repo();
        let r = dir.path();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("id_key"), "PRIVATE").unwrap();
        fs::create_dir_all(outside.path().join("dir")).unwrap();
        fs::write(outside.path().join("dir/inner"), "PRIVATE2").unwrap();
        std::os::unix::fs::symlink(outside.path().join("id_key"), r.join("key")).unwrap();
        std::os::unix::fs::symlink("../../../../../etc/passwd", r.join("up")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("dir"), r.join("linked")).unwrap();
        std::os::unix::fs::symlink("a.txt", r.join("ok-link")).unwrap();
        // A tracked file replaced by a link after the commit.
        fs::remove_file(r.join("gone.txt")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("id_key"), r.join("gone.txt")).unwrap();
        let (snap, files, entries) = take_all(r);
        for bytes in files.values() {
            assert!(
                !String::from_utf8_lossy(bytes).contains("PRIVATE"),
                "{files:?}"
            );
        }
        assert!(!files.contains_key("key"));
        assert!(!files.contains_key("up"));
        assert!(!files.contains_key("gone.txt"));
        assert!(!files.keys().any(|k| k.starts_with("linked")));
        assert!(entries.contains(&Entry::Link {
            rel: "ok-link".into(),
            target: "a.txt".into()
        }));
        assert!(
            snap.notes.iter().any(|n| n.starts_with("key:")),
            "{:?}",
            snap.notes
        );
        // Negative control: the link checker itself.
        assert!(link_inside(Path::new("x/l"), Path::new("../a.txt")));
        assert!(!link_inside(Path::new("x/l"), Path::new("../../a.txt")));
        assert!(!link_inside(Path::new("l"), Path::new("/etc/passwd")));
    }

    /// git runs only in a worktree of a known clone: one whose `.git`
    /// names a git folder of its own making is refused before git runs.
    #[test]
    fn a_worktree_of_an_unknown_repository_is_not_read() {
        let project = repo();
        let stray = repo();
        let known = KnownRepos::new(project.path(), &[project.path().to_path_buf()]);
        let err = take(stray.path(), &known, 1 << 20, &mut |_, _| Ok(())).unwrap_err();
        assert!(!err.is_empty());
        take(project.path(), &known, 1 << 20, &mut |_, _| Ok(())).unwrap();
    }
}
