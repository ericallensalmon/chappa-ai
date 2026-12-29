//! Sources shipped with the app.
//!
//! The supported sources (Forgejo / Gitea, GitHub) are part of the app: their
//! files are built into it, so adding one is a few clicks and the definition
//! names no path on one machine (`source: {shipped: forgejo}` with
//! `command: [node]`). Before each start the app writes its copy of the
//! files into a folder of its own and runs the person's Node on it, under
//! the same hold as any other source (Node's permission model, or the whole
//! folder for one that starts programs), with the trust tied to that folder.
//!
//! A shipped source is trusted as part of the app only while what it runs is
//! exactly the files built in: [`is_shipped_content`] checks every file the
//! launch covers against them by hash. A copy changed on disk is written back
//! before the start; a launch whose content still differs is refused, so a
//! changed file never runs as the app's own.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use stack_core::content_trust::{ContentSet, FileState};

/// One shipped source: its name in `shipped:`, the label the form shows,
/// and its script under the shipped folder.
pub struct Shipped {
    pub name: &'static str,
    pub label: &'static str,
    pub script: &'static str,
}

/// The shipped sources.
pub const SHIPPED: &[Shipped] = &[
    Shipped {
        name: "forgejo",
        label: "Forgejo / Gitea",
        script: "forgejo/index.mjs",
    },
    Shipped {
        name: "github",
        label: "GitHub",
        script: "github/index.mjs",
    },
];

/// Every shipped file, by its path under the shipped folder.
pub const FILES: &[(&str, &str)] = &[
    (
        "forgejo/api.mjs",
        include_str!("../../../sources/forgejo/api.mjs"),
    ),
    (
        "forgejo/config.mjs",
        include_str!("../../../sources/forgejo/config.mjs"),
    ),
    (
        "forgejo/identity.mjs",
        include_str!("../../../sources/forgejo/identity.mjs"),
    ),
    (
        "forgejo/index.mjs",
        include_str!("../../../sources/forgejo/index.mjs"),
    ),
    (
        "forgejo/limits.mjs",
        include_str!("../../../sources/forgejo/limits.mjs"),
    ),
    (
        "forgejo/link.mjs",
        include_str!("../../../sources/forgejo/link.mjs"),
    ),
    (
        "forgejo/map.mjs",
        include_str!("../../../sources/forgejo/map.mjs"),
    ),
    (
        "forgejo/writes.mjs",
        include_str!("../../../sources/forgejo/writes.mjs"),
    ),
    (
        "github/buckets.mjs",
        include_str!("../../../sources/github/buckets.mjs"),
    ),
    (
        "github/ci.mjs",
        include_str!("../../../sources/github/ci.mjs"),
    ),
    (
        "github/index.mjs",
        include_str!("../../../sources/github/index.mjs"),
    ),
    (
        "github/issues.mjs",
        include_str!("../../../sources/github/issues.mjs"),
    ),
    (
        "github/queries.mjs",
        include_str!("../../../sources/github/queries.mjs"),
    ),
    (
        "lib/identity.mjs",
        include_str!("../../../sources/lib/identity.mjs"),
    ),
    (
        "lib/limits.mjs",
        include_str!("../../../sources/lib/limits.mjs"),
    ),
    (
        "lib/writes.mjs",
        include_str!("../../../sources/lib/writes.mjs"),
    ),
];

/// The shipped source named `name`, or why there is none.
pub fn find(name: &str) -> Result<&'static Shipped, String> {
    SHIPPED.iter().find(|s| s.name == name).ok_or_else(|| {
        format!(
            "`shipped: {name}` is not a source shipped with this app (it ships {})",
            SHIPPED
                .iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// The folder a shipped source's trust is tied to: its own folder.
pub fn folder_of(base: &Path, shipped: &Shipped) -> PathBuf {
    let dir = shipped.script.rsplit_once('/').map_or("", |(d, _)| d);
    base.join(dir)
}

/// A shipped command runs Node and nothing else: `command: [node]` (or
/// `node`), with no script or options of its own.
pub fn check_command(words: &[String]) -> Result<(), String> {
    let node = |w: &str| {
        let name = w.trim_matches(['"', '\'']);
        let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let stem = file.strip_suffix(".exe").unwrap_or(file);
        stem.eq_ignore_ascii_case("node")
    };
    match words {
        [one] if node(one) => Ok(()),
        _ => Err(
            "a shipped source's command is Node alone (`command: [node]`); the app adds the script"
                .to_owned(),
        ),
    }
}

/// The oldest Node the shipped sources run on: the one whose permission
/// model and load hooks hold a source to its files.
pub const NODE_NEEDED: &str = "22.15";

/// Why the Node found (`found`, and the version it answered the guard's
/// probe with, `guard_version`) cannot run a shipped source, in words that
/// say what to install; `None` when it can.
pub fn node_problem(found: Option<&Path>, guard_version: Option<&str>) -> Option<String> {
    let install =
        "Install the current Node.js LTS (from nodejs.org or your package manager) so that \
                   `node` is on PATH, then start the source again (restart the app if it was open \
                   while you installed it).";
    match (found, guard_version) {
        (_, Some(_)) => None,
        (None, None) => Some(format!(
            "This source needs Node.js {NODE_NEEDED} or later, and no `node` was found on PATH. \
             {install}"
        )),
        (Some(p), None) => Some(format!(
            "This source needs Node.js {NODE_NEEDED} or later; the Node at {} is older (it cannot \
             hold a source to its files). {install}",
            p.display()
        )),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Write the shipped files under `base`, each only where it is missing or
/// differs (an unchanged file is not touched, so the folder's watcher sees
/// no change), and answer the script of `shipped`.
pub fn materialize(base: &Path, shipped: &Shipped) -> Result<PathBuf, String> {
    for (rel, text) in FILES {
        let path = base.join(rel);
        if std::fs::read(&path).is_ok_and(|b| b == text.as_bytes()) {
            continue;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
        }
        // Never write through a link someone left in its place.
        if std::fs::symlink_metadata(&path).is_ok() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
        }
        std::fs::write(&path, text.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(base.join(shipped.script))
}

/// Whether `set`, the content a launch covers, is exactly shipped files
/// under `base`: nothing refused, nothing missing or outside, and every
/// covered file one of [`FILES`] at its own path with its own bytes. The
/// program (Node) is the person's and is not part of this check.
pub fn is_shipped_content(set: &ContentSet, base: &Path) -> bool {
    if set.refusal().is_some() {
        return false;
    }
    if set.entries().any(|(key, state)| {
        !key.starts_with("program ") && !matches!(state, FileState::File { .. })
    }) {
        return false;
    }
    let base_real = std::fs::canonicalize(base).ok();
    let mut any = false;
    for (path, sha) in set.covered_files() {
        any = true;
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let rel = base_real
            .as_deref()
            .and_then(|b| real.strip_prefix(b).ok())
            .or_else(|| path.strip_prefix(base).ok());
        let Some(rel) = rel else {
            return false;
        };
        let rel = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let Some((_, text)) = FILES.iter().find(|(r, _)| *r == rel) else {
            return false;
        };
        if sha256_hex(text.as_bytes()) != sha {
            return false;
        }
    }
    any
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "chappa-shipped-{}-{}",
            std::process::id(),
            crate::sources::identity::new_token_hex().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// What a launch held by the shipped folder covers: every file in it.
    fn set_of(base: &Path) -> ContentSet {
        let mut set = ContentSet::new();
        let prefix = format!("{}{}", base.display(), std::path::MAIN_SEPARATOR);
        set.add_folder(&prefix, base);
        set
    }

    #[test]
    fn a_missing_or_old_node_is_named_with_what_to_install() {
        let missing = node_problem(None, None).unwrap();
        assert!(missing.contains("no `node` was found on PATH"), "{missing}");
        assert!(
            missing.contains("22.15") && missing.contains("Install"),
            "{missing}"
        );
        let old = node_problem(Some(Path::new("/usr/bin/node")), None).unwrap();
        assert!(
            old.contains("/usr/bin/node") && old.contains("older"),
            "{old}"
        );
        assert!(node_problem(Some(Path::new("/usr/bin/node")), Some("v22.15.0")).is_none());
    }

    #[test]
    fn a_shipped_command_is_node_alone() {
        assert!(check_command(&["node".to_owned()]).is_ok());
        assert!(check_command(&["/usr/bin/node".to_owned()]).is_ok());
        assert!(check_command(&["C:\\Program Files\\nodejs\\node.exe".to_owned()]).is_ok());
        assert!(check_command(&["node".to_owned(), "other.mjs".to_owned()]).is_err());
        assert!(check_command(&["python".to_owned()]).is_err());
        assert!(check_command(&[]).is_err());
        assert!(find("forgejo").is_ok());
        assert!(find("../forgejo").is_err());
    }

    #[test]
    fn a_shipped_source_whose_files_changed_is_not_trusted_as_shipped() {
        let base = temp();
        let script = materialize(&base, find("forgejo").unwrap()).unwrap();
        assert!(script.is_file());
        // As written: the app's own files.
        assert!(is_shipped_content(&set_of(&base), &base));

        // One byte changed: not the app's own.
        let api = base.join("forgejo/api.mjs");
        let mut text = std::fs::read(&api).unwrap();
        text.push(b'\n');
        std::fs::write(&api, &text).unwrap();
        assert!(!is_shipped_content(&set_of(&base), &base));

        // Written back before the next start: the app's own again.
        materialize(&base, find("forgejo").unwrap()).unwrap();
        assert!(is_shipped_content(&set_of(&base), &base));

        // A file that is not shipped, beside them: not the app's own.
        std::fs::write(base.join("forgejo/extra.mjs"), "export {};\n").unwrap();
        assert!(!is_shipped_content(&set_of(&base), &base));
        std::fs::remove_file(base.join("forgejo/extra.mjs")).unwrap();

        // Nothing covered at all is not a shipped source either.
        let empty = temp();
        assert!(!is_shipped_content(&ContentSet::new(), &empty));
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&empty);
    }
}
