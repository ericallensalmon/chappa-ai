//! The commit a build was made from, so two installed builds can be told
//! apart: the short hash, `-dirty` when the checkout had changes, and
//! `unknown` when it was built outside a git checkout or without git.
//!
//! Shared by `build.rs` (which runs git and sets `CHAPPA_BUILD_COMMIT`) and
//! the unit tests. It lives outside `src/` because the app never runs it:
//! it runs at build time on the builder's own checkout, so the checks that
//! every git and console program the app starts goes through the app's
//! helpers do not cover it. It hardens git anyway: fsmonitor off, no
//! terminal prompts, no optional locks (see [`git`]).

use std::path::{Path, PathBuf};
use std::process::Command;

/// What a build outside a git checkout is stamped with.
pub const UNKNOWN: &str = "unknown";

/// The stamp from git's answers: `rev` is `git rev-parse --short=12 HEAD`,
/// `porcelain` is `git status --porcelain` (`None` = git did not answer).
/// No usable hash means `unknown`, whatever the status said; a status git
/// could not give leaves the hash unmarked rather than guessing.
pub fn stamp(rev: Option<&str>, porcelain: Option<&str>) -> String {
    let rev = rev.map(str::trim).unwrap_or_default();
    if rev.is_empty() || !rev.chars().all(|c| c.is_ascii_hexdigit()) {
        return UNKNOWN.to_string();
    }
    match porcelain {
        Some(status) if !status.trim().is_empty() => format!("{rev}-dirty"),
        _ => rev.to_string(),
    }
}

/// The files whose change means the stamp may be stale: the checkout's
/// `HEAD`, its index, the branch ref `HEAD` names (loose, in the checkout's
/// own git folder or the shared one a linked worktree points to) and the
/// packed refs. `git_dir` and `common_dir` are what `git rev-parse
/// --git-dir` / `--git-common-dir` answered; a linked worktree's `.git` is a
/// file pointing elsewhere, so the folders come from git, never from
/// reading `.git` as a folder. Only files that exist are returned: a
/// missing one would make cargo rerun the build script on every build.
pub fn watched_files(git_dir: &Path, common_dir: &Path, head_ref: Option<&str>) -> Vec<PathBuf> {
    let mut files = vec![git_dir.join("HEAD"), git_dir.join("index")];
    if let Some(r) = head_ref.map(str::trim).filter(|r| r.starts_with("refs/")) {
        files.push(git_dir.join(r));
        files.push(common_dir.join(r));
    }
    files.push(common_dir.join("packed-refs"));
    let mut seen = Vec::new();
    for f in files {
        if f.is_file() && !seen.contains(&f) {
            seen.push(f);
        }
    }
    seen
}

/// Run git in `dir`; its trimmed output, or `None` when git is missing,
/// fails or answers with something that is not text. Only read-only
/// commands run here (none of them runs hooks); the repository's fsmonitor
/// is turned off so its config cannot make `status` run a program, optional
/// locks are off so `status` never rewrites the index (which would make
/// cargo rerun this script on every build), and git never prompts.
pub fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout)
        .ok()
        .map(|s| s.trim().to_string())
}

/// A folder git answered with, relative to `dir` when it is not absolute.
pub fn git_path(dir: &Path, answer: &str) -> PathBuf {
    let p = PathBuf::from(answer);
    if p.is_absolute() {
        p
    } else {
        dir.join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_outside_a_checkout_is_stamped_unknown() {
        assert_eq!(stamp(None, None), UNKNOWN);
        assert_eq!(stamp(None, Some(" M src/lib.rs")), UNKNOWN);
        assert_eq!(stamp(Some(""), Some("")), UNKNOWN);
        assert_eq!(stamp(Some("  \n"), None), UNKNOWN);
        // Anything but a hash (an error message on stdout) is not a stamp.
        assert_eq!(stamp(Some("fatal: not a git repository"), None), UNKNOWN);
    }

    #[test]
    fn a_checkout_is_stamped_with_its_hash_and_dirty_when_changed() {
        assert_eq!(stamp(Some("0123456789ab\n"), Some("")), "0123456789ab");
        assert_eq!(stamp(Some("0123456789ab"), Some("\n")), "0123456789ab");
        assert_eq!(stamp(Some("0123456789ab"), None), "0123456789ab");
        assert_eq!(
            stamp(Some("0123456789ab"), Some("?? new.txt\n")),
            "0123456789ab-dirty"
        );
    }

    #[test]
    fn only_existing_git_files_are_watched_including_a_linked_worktrees() {
        let root = std::env::temp_dir().join(format!("chappa-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let common = root.join("repo.git");
        let wt = common.join("worktrees").join("feature");
        std::fs::create_dir_all(common.join("refs").join("heads")).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        std::fs::write(common.join("refs/heads/feature"), "0123\n").unwrap();

        let files = watched_files(&wt, &common, Some("refs/heads/feature\n"));
        assert_eq!(
            files,
            vec![wt.join("HEAD"), common.join("refs/heads/feature")]
        );

        // Packed refs and the index count once they exist; a detached HEAD
        // names no ref.
        std::fs::write(common.join("packed-refs"), "").unwrap();
        std::fs::write(wt.join("index"), "").unwrap();
        let files = watched_files(&wt, &common, None);
        assert_eq!(
            files,
            vec![
                wt.join("HEAD"),
                wt.join("index"),
                common.join("packed-refs")
            ]
        );

        // Nothing there at all: nothing watched.
        assert!(
            watched_files(&root.join("none"), &root.join("none"), Some("refs/heads/x")).is_empty()
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
