//! A test build's state, split off the installed app's: a copy taken once,
//! when the person asks, and never merged back.
//!
//! The copy is staged beside the test build's state folder (`<root>.incoming`)
//! and takes the folder's place the next time the test build starts, before
//! anything in it is open ([`apply_pending`]); the folder it replaces is kept
//! as `<root>.previous` until the next split. Nothing here ever writes into
//! the folders the copy is taken from.
//!
//! What is copied is the installed app's state as it is, trust decisions,
//! the security key gate's records and the control token included, so the
//! test build asks for exactly what the installed app asks for. What is not
//! copied: the control endpoint file (it names the installed app's running
//! server; the test build writes its own when it starts), logs, and links
//! (a link is never followed out of the folder it is in).

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Beside the state folder: the copy waiting to take its place.
pub const INCOMING_SUFFIX: &str = ".incoming";
/// Beside the state folder: the state the last split replaced.
pub const PREVIOUS_SUFFIX: &str = ".previous";
/// Inside the staged copy, written last: the copy is whole.
pub const COMPLETE_FILE: &str = ".split-complete";
/// Inside the staged copy (and so in the state folder after): where the
/// copy came from and when.
pub const RECORD_FILE: &str = "split.json";

/// Never copied from the config folder (paths relative to it, `/`
/// separated): the running installed app's endpoint (a test build reading
/// it before it writes its own would talk to the installed app), and the
/// sign-in browsers' own profiles the credential broker keeps (their cookies
/// are sign-ins; the test build signs in again rather than holding a second
/// copy of them, and their caches are often locked while a browser runs).
pub const NEVER_COPIED_CONFIG: &[&str] = &["control_endpoint", "broker/profiles"];
/// Never copied, at the top of a data folder: the installed app's logs.
pub const NEVER_COPIED_DATA: &[&str] = &["logs"];

/// One folder to copy: from `source` into `<staged copy>/<into>`, leaving
/// out the paths in `skip` (relative to `source`, `/` separated).
#[derive(Debug, Clone)]
pub struct Part<'a> {
    pub source: PathBuf,
    pub into: &'a str,
    pub skip: &'a [&'a str],
}

/// What a split copied.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub files: u64,
    pub bytes: u64,
    /// Links and other entries that are not plain files or folders, left
    /// out (paths relative to their part's source).
    pub skipped: Vec<String>,
}

pub fn incoming_for(root: &Path) -> PathBuf {
    sibling(root, INCOMING_SUFFIX)
}

pub fn previous_for(root: &Path) -> PathBuf {
    sibling(root, PREVIOUS_SUFFIX)
}

fn sibling(root: &Path, suffix: &str) -> PathBuf {
    let mut name = root.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    root.with_file_name(name)
}

fn inside(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Why `root` may not receive a copy of `parts`: it lies inside one of
/// them, holds one, or one of them is not a folder. `forbidden` are folders
/// the copy must never land in or hold (the installed app's).
pub fn refusal(parts: &[Part<'_>], root: &Path, forbidden: &[PathBuf]) -> Option<String> {
    let staged = incoming_for(root);
    for target in [root, staged.as_path()] {
        for dir in parts.iter().map(|p| &p.source).chain(forbidden) {
            if !dir.as_os_str().is_empty() && inside(target, dir) {
                return Some(format!(
                    "{} overlaps {}: a split never writes into the state it copies",
                    target.display(),
                    dir.display()
                ));
            }
        }
    }
    parts
        .iter()
        .find(|p| !p.source.is_dir())
        .map(|p| format!("{} is not a folder", p.source.display()))
}

/// Copy `parts` into the staged copy beside `root`, replacing any earlier
/// staged copy, and mark it whole. The folders copied from are only read.
pub fn stage(parts: &[Part<'_>], root: &Path, forbidden: &[PathBuf]) -> Result<Report, String> {
    if let Some(why) = refusal(parts, root, forbidden) {
        return Err(why);
    }
    let staged = incoming_for(root);
    remove_all(&staged)?;
    crate::atomic::ensure_private_dir(&staged)?;
    let mut report = Report::default();
    for part in parts {
        let into = staged.join(part.into);
        crate::atomic::ensure_private_dir(&into)?;
        copy_tree(&part.source, &into, part.skip, Path::new(""), &mut report)?;
    }
    let record = serde_json::json!({
        "from": parts.iter().map(|p| p.source.display().to_string()).collect::<Vec<_>>(),
        "atSecs": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "files": report.files,
        "skipped": report.skipped,
    });
    crate::atomic::write_json_atomic(&staged.join(RECORD_FILE), &record)?;
    crate::atomic::write_json_atomic(&staged.join(COMPLETE_FILE), &serde_json::json!({}))?;
    Ok(report)
}

fn copy_tree(
    from: &Path,
    to: &Path,
    skip: &[&str],
    rel: &Path,
    report: &mut Report,
) -> Result<(), String> {
    let entries = fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", from.display()))?;
        let name = entry.file_name();
        let rel_path = rel.join(&name);
        let rel_text = rel_path.to_string_lossy().replace('\\', "/");
        if skip.contains(&rel_text.as_str()) {
            continue;
        }
        // The entry itself, never what a link points at.
        let kind = entry
            .file_type()
            .map_err(|e| format!("{}: {e}", entry.path().display()))?;
        let dest = to.join(&name);
        if kind.is_dir() {
            crate::atomic::ensure_private_dir(&dest)?;
            copy_tree(&entry.path(), &dest, skip, &rel_path, report)?;
        } else if kind.is_file() {
            report.bytes += copy_private(&entry.path(), &dest)?;
            report.files += 1;
        } else {
            report.skipped.push(rel_path.display().to_string());
        }
    }
    Ok(())
}

/// Copy one file, owner-only on Unix whatever the source's mode.
fn copy_private(from: &Path, to: &Path) -> Result<u64, String> {
    let n = fs::copy(from, to).map_err(|e| format!("{}: {e}", from.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(to, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("{}: {e}", to.display()))?;
    }
    Ok(n)
}

fn remove_all(dir: &Path) -> Result<(), String> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", dir.display())),
    }
}

/// How a rename that may meet a file still held open is tried: given the
/// operation, it runs it once or more and answers the last result.
pub type Retry<'a> = &'a dyn Fn(&mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()>;

/// What [`apply_pending`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// No whole copy was waiting (a partial one is removed).
    Nothing,
    /// The staged copy is now the state folder.
    Replaced,
}

/// Put a whole staged copy in place of `root`, keeping the folder it
/// replaces as `<root>.previous` (one only). Call before anything opens a
/// file under `root`. `retry` is how a rename that fails (a process from
/// the last run still holding a file) is tried again.
pub fn apply_pending(root: &Path, retry: Retry<'_>) -> Result<Applied, String> {
    let staged = incoming_for(root);
    if !staged.join(COMPLETE_FILE).is_file() {
        if staged.exists() {
            remove_all(&staged)?;
        }
        return Ok(Applied::Nothing);
    }
    let previous = previous_for(root);
    remove_all(&previous)?;
    let had_root = root.exists();
    if had_root {
        retry(&mut || fs::rename(root, &previous))
            .map_err(|e| format!("{} cannot be moved aside: {e}", root.display()))?;
    }
    if let Err(e) = retry(&mut || fs::rename(&staged, root)) {
        if had_root {
            let _ = fs::rename(&previous, root);
        }
        return Err(format!("{} cannot be put in place: {e}", staged.display()));
    }
    let _ = fs::remove_file(root.join(COMPLETE_FILE));
    Ok(Applied::Replaced)
}

/// Try `op` up to `tries` times, `pause` apart.
pub fn retrying(
    tries: u32,
    pause: std::time::Duration,
) -> impl Fn(&mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    move |op: &mut dyn FnMut() -> std::io::Result<()>| {
        let mut last = None;
        for i in 0..tries.max(1) {
            match op() {
                Ok(()) => return Ok(()),
                Err(e) => last = Some(e),
            }
            if i + 1 < tries {
                std::thread::sleep(pause);
            }
        }
        Err(last.unwrap_or_else(|| std::io::Error::other("not tried")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn once() -> impl Fn(&mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
        retrying(1, std::time::Duration::ZERO)
    }

    fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).unwrap() {
                let e = e.unwrap();
                let kind = e.file_type().unwrap();
                let rel = e
                    .path()
                    .strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if kind.is_dir() {
                    stack.push(e.path());
                    out.push((rel + "/", Vec::new()));
                } else if kind.is_file() {
                    out.push((rel, fs::read(e.path()).unwrap()));
                } else {
                    out.push((rel + "@", Vec::new()));
                }
            }
        }
        out.sort();
        out
    }

    /// An installed app's config folder with a token, trust records, the
    /// gate's records and a live endpoint.
    fn installed(base: &Path) -> PathBuf {
        let config = base.join("installed").join("config");
        fs::create_dir_all(config.join("gate")).unwrap();
        fs::write(config.join("control_token"), "secret-token").unwrap();
        fs::write(
            config.join("control_endpoint"),
            r#"{"addr":"127.0.0.1:8324"}"#,
        )
        .unwrap();
        fs::write(config.join("projects.json"), r#"[{"id":1}]"#).unwrap();
        fs::write(config.join("gate").join("state.json"), "signed-state").unwrap();
        fs::write(config.join("settings.json"), "{}").unwrap();
        config
    }

    fn config_part(source: PathBuf) -> Part<'static> {
        Part {
            source,
            into: "config",
            skip: NEVER_COPIED_CONFIG,
        }
    }

    #[test]
    fn a_split_produces_a_working_test_state_and_leaves_the_source_untouched() {
        let d = tempfile::tempdir().unwrap();
        let config = installed(d.path());
        let before = tree(&config);
        let root = d.path().join("test-root");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config").join("old.json"), "old test state").unwrap();

        let report = stage(&[config_part(config.clone())], &root, &[]).unwrap();
        assert_eq!(report.files, 4);
        assert_eq!(tree(&config), before, "the source was changed");
        // Staged only: the running test state is not touched yet.
        assert!(root.join("config").join("old.json").is_file());

        assert_eq!(apply_pending(&root, &once()), Ok(Applied::Replaced));
        let got = root.join("config");
        assert!(
            !got.join("old.json").exists(),
            "the split replaces wholesale"
        );
        assert!(previous_for(&root)
            .join("config")
            .join("old.json")
            .is_file());
        assert!(!root.join(COMPLETE_FILE).exists());
        assert!(root.join(RECORD_FILE).is_file());
        assert_eq!(
            fs::read_to_string(got.join("projects.json")).unwrap(),
            r#"[{"id":1}]"#
        );
        assert!(!incoming_for(&root).exists());
        // Nothing more waits: a second start changes nothing.
        assert_eq!(apply_pending(&root, &once()), Ok(Applied::Nothing));
        assert_eq!(tree(&config), before);
    }

    #[test]
    fn a_split_leaves_out_the_sign_in_browsers_profiles() {
        let d = tempfile::tempdir().unwrap();
        let config = installed(d.path());
        let profiles = config.join("broker").join("profiles").join("github");
        fs::create_dir_all(&profiles).unwrap();
        fs::write(profiles.join("Cookies"), "sign-in").unwrap();
        fs::write(config.join("broker").join("audit.json"), "[]").unwrap();
        let root = d.path().join("test-root");
        stage(&[config_part(config)], &root, &[]).unwrap();
        apply_pending(&root, &once()).unwrap();
        assert!(root.join("config/broker/audit.json").is_file());
        assert!(!root.join("config/broker/profiles").exists());
    }

    #[test]
    fn a_split_copies_the_token_and_the_trust_records_byte_for_byte() {
        let d = tempfile::tempdir().unwrap();
        let config = installed(d.path());
        let root = d.path().join("test-root");
        stage(&[config_part(config.clone())], &root, &[]).unwrap();
        apply_pending(&root, &once()).unwrap();
        for file in ["control_token", "projects.json", "gate/state.json"] {
            assert_eq!(
                fs::read(root.join("config").join(file)).unwrap(),
                fs::read(config.join(file)).unwrap(),
                "{file}"
            );
        }
    }

    #[test]
    fn a_split_never_copies_the_installed_apps_control_endpoint() {
        let d = tempfile::tempdir().unwrap();
        let config = installed(d.path());
        let root = d.path().join("test-root");
        stage(&[config_part(config.clone())], &root, &[]).unwrap();
        apply_pending(&root, &once()).unwrap();
        assert!(config.join("control_endpoint").is_file());
        assert!(!root.join("config").join("control_endpoint").exists());
        // Only that path: a file of that name deeper down is ordinary data.
        fs::write(config.join("gate").join("control_endpoint"), "x").unwrap();
        stage(&[config_part(config.clone())], &root, &[]).unwrap();
        apply_pending(&root, &once()).unwrap();
        assert!(root.join("config/gate/control_endpoint").is_file());
        assert!(!root.join("config").join("control_endpoint").exists());
    }

    #[test]
    fn a_split_never_writes_into_or_around_the_state_it_copies() {
        let d = tempfile::tempdir().unwrap();
        let config = installed(d.path());
        let before = tree(&config);
        let installed_root = config.parent().unwrap().to_path_buf();
        for root in [
            config.clone(),
            config.join("inside"),
            installed_root.clone(),
            d.path().to_path_buf(),
        ] {
            let err = stage(&[config_part(config.clone())], &root, &[]).unwrap_err();
            assert!(err.contains("overlaps"), "{}: {err}", root.display());
        }
        // A folder named as forbidden (the installed app's other folders)
        // is refused the same way.
        let elsewhere = d.path().join("elsewhere");
        let err = stage(
            &[config_part(config.clone())],
            &elsewhere.join("root"),
            std::slice::from_ref(&elsewhere),
        )
        .unwrap_err();
        assert!(err.contains("overlaps"), "{err}");
        assert_eq!(tree(&config), before);
        assert!(!elsewhere.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_split_never_follows_a_link_out_of_the_installed_state() {
        let d = tempfile::tempdir().unwrap();
        let config = installed(d.path());
        let outside = d.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("private.txt"), "not app state").unwrap();
        std::os::unix::fs::symlink(&outside, config.join("linked-dir")).unwrap();
        std::os::unix::fs::symlink(outside.join("private.txt"), config.join("linked-file"))
            .unwrap();
        let root = d.path().join("test-root");
        let report = stage(&[config_part(config)], &root, &[]).unwrap();
        apply_pending(&root, &once()).unwrap();
        let got = root.join("config");
        assert!(fs::symlink_metadata(got.join("linked-dir")).is_err());
        assert!(fs::symlink_metadata(got.join("linked-file")).is_err());
        let mut skipped = report.skipped.clone();
        skipped.sort();
        assert_eq!(skipped, vec!["linked-dir", "linked-file"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_copied_state_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let config = installed(d.path());
        fs::set_permissions(
            config.join("control_token"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let root = d.path().join("test-root");
        stage(&[config_part(config)], &root, &[]).unwrap();
        apply_pending(&root, &once()).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root.join("config").join("control_token")), 0o600);
        assert_eq!(mode(&root.join("config")), 0o700);
        assert_eq!(mode(&root.join("config").join("gate")), 0o700);
    }

    #[test]
    fn a_partial_copy_is_dropped_and_never_put_in_place() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("test-root");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config").join("mine.json"), "kept").unwrap();
        let staged = incoming_for(&root);
        fs::create_dir_all(staged.join("config")).unwrap();
        fs::write(staged.join("config").join("half.json"), "x").unwrap();
        assert_eq!(apply_pending(&root, &once()), Ok(Applied::Nothing));
        assert!(!staged.exists());
        assert!(root.join("config").join("mine.json").is_file());
    }

    #[test]
    fn data_parts_leave_out_the_logs() {
        let d = tempfile::tempdir().unwrap();
        let config = installed(d.path());
        let data = d.path().join("installed-data");
        fs::create_dir_all(data.join("logs")).unwrap();
        fs::create_dir_all(data.join("launch")).unwrap();
        fs::write(data.join("logs").join("app.log"), "log").unwrap();
        fs::write(data.join("launch").join("deny.json"), "{}").unwrap();
        let root = d.path().join("test-root");
        let parts = [
            config_part(config),
            Part {
                source: data,
                into: "data",
                skip: NEVER_COPIED_DATA,
            },
        ];
        stage(&parts, &root, &[]).unwrap();
        apply_pending(&root, &once()).unwrap();
        assert!(root.join("data/launch/deny.json").is_file());
        assert!(!root.join("data/logs").exists());
    }
}
