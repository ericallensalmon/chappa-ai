//! The format of the app's whole state folder, kept in one small file beside
//! the stores.
//!
//! A newer build may change how its state is written; an older one must
//! never read that state as if it understood it and rewrite it with what it
//! does understand. So the folder says which format it is in: a build that
//! finds a format newer than its own refuses to start, with a message, and
//! touches nothing; a build that finds an older one (or none, from a build
//! that came before the file existed) upgrades the folder step by step and
//! records the format it left it in. Installing a newer build therefore
//! upgrades the state the first time it starts, and going back to an older
//! build means restoring the state that was saved before (see the
//! promote and rollback scripts).

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The file, inside the app-config folder.
pub const FILE: &str = "state_format.json";

/// The format this build writes. Raise it with an upgrade step in
/// [`upgrade_step`] whenever the state changes shape in a way an older build
/// would misread.
pub const CURRENT: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Marker {
    format_version: u32,
}

/// What the check did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The folder was already in this build's format.
    Current,
    /// A new, empty folder: the marker was written.
    Created,
    /// Upgraded from `from` (0: written before the marker existed).
    Upgraded { from: u32 },
}

/// Why the folder must not be used by this build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Written by a newer build.
    Newer { found: u32 },
    /// The marker is there but cannot be read: nobody can say which build
    /// wrote the folder, so it is treated like a newer one.
    Unreadable(String),
    /// An upgrade step or the marker write failed; the folder may be part
    /// upgraded, and the next start tries again from the recorded format.
    Failed(String),
}

impl Refusal {
    /// The message the person reads.
    pub fn message(&self, dir: &Path) -> String {
        match self {
            Refusal::Newer { found } => format!(
                "The app's settings in {} were written by a newer version of the app (state format {found}; this version reads up to {CURRENT}). Nothing was changed. Install the newer version again, or restore the backup that was taken before it was installed.",
                dir.display()
            ),
            Refusal::Unreadable(why) => format!(
                "The app cannot tell which version wrote its settings in {}: {} cannot be read ({why}). Nothing was changed. Restore a backup, or fix or remove the file if you know the settings are from this version.",
                dir.display(),
                dir.join(FILE).display()
            ),
            Refusal::Failed(why) => format!(
                "The app could not upgrade its settings in {}: {why}. Restore the backup that was taken before this version was installed.",
                dir.display()
            ),
        }
    }
}

/// The format recorded in `dir`: `Ok(None)` when there is no marker.
pub fn read(dir: &Path) -> Result<Option<u32>, String> {
    let path = dir.join(FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    serde_json::from_slice::<Marker>(bytes)
        .map(|m| Some(m.format_version))
        .map_err(|e| e.to_string())
}

fn write(dir: &Path, version: u32) -> Result<(), String> {
    crate::atomic::write_json_atomic(
        &dir.join(FILE),
        &Marker {
            format_version: version,
        },
    )
}

/// Whether `dir` holds anything (a missing folder holds nothing).
fn has_state(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

/// One upgrade, from `from` to `from + 1`. Format 0 (no marker) to 1 changes
/// nothing on disk: the marker itself is the change.
fn upgrade_step(_dir: &Path, from: u32) -> Result<(), String> {
    match from {
        0 => Ok(()),
        other => Err(format!("no upgrade from state format {other}")),
    }
}

/// Check `dir` before anything reads it and upgrade it when it is older.
/// A refusal leaves every file as it was.
pub fn check_and_upgrade(dir: &Path) -> Result<Outcome, Refusal> {
    check_and_upgrade_with(dir, CURRENT, &upgrade_step)
}

/// [`check_and_upgrade`] with the build's format and its steps passed in.
pub fn check_and_upgrade_with(
    dir: &Path,
    current: u32,
    step: &dyn Fn(&Path, u32) -> Result<(), String>,
) -> Result<Outcome, Refusal> {
    let found = read(dir).map_err(Refusal::Unreadable)?;
    match found {
        Some(v) if v > current => Err(Refusal::Newer { found: v }),
        Some(v) if v == current => Ok(Outcome::Current),
        None if !has_state(dir) => {
            crate::atomic::ensure_private_dir(dir).map_err(Refusal::Failed)?;
            write(dir, current).map_err(Refusal::Failed)?;
            Ok(Outcome::Created)
        }
        found => {
            let from = found.unwrap_or(0);
            for v in from..current {
                step(dir, v).map_err(Refusal::Failed)?;
                // Recorded after each step, so a failure part way resumes
                // from the last step that finished.
                write(dir, v + 1).map_err(Refusal::Failed)?;
            }
            Ok(Outcome::Upgraded { from })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_new_folder_is_marked_with_this_builds_format() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("config");
        assert_eq!(check_and_upgrade(&dir), Ok(Outcome::Created));
        assert_eq!(read(&dir), Ok(Some(CURRENT)));
        assert_eq!(check_and_upgrade(&dir), Ok(Outcome::Current));
    }

    #[test]
    fn state_from_before_the_marker_is_upgraded_and_marked() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("settings.json"), "{}").unwrap();
        assert_eq!(
            check_and_upgrade(d.path()),
            Ok(Outcome::Upgraded { from: 0 })
        );
        assert_eq!(read(d.path()), Ok(Some(CURRENT)));
        assert_eq!(
            std::fs::read_to_string(d.path().join("settings.json")).unwrap(),
            "{}"
        );
    }

    #[test]
    fn an_older_build_refuses_a_newer_format_and_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("settings.json"), r#"{"fontSize":20}"#).unwrap();
        std::fs::write(d.path().join(FILE), r#"{"formatVersion":7}"#).unwrap();
        let before = snapshot(d.path());
        let refusal = check_and_upgrade(d.path()).unwrap_err();
        assert_eq!(refusal, Refusal::Newer { found: 7 });
        let message = refusal.message(d.path());
        assert!(message.contains("newer version"), "{message}");
        assert!(message.contains("Nothing was changed"), "{message}");
        assert_eq!(snapshot(d.path()), before);
    }

    #[test]
    fn an_unreadable_marker_is_refused_and_left_as_it_is() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(FILE), "not json").unwrap();
        let before = snapshot(d.path());
        assert!(matches!(
            check_and_upgrade(d.path()),
            Err(Refusal::Unreadable(_))
        ));
        assert_eq!(snapshot(d.path()), before);
    }

    #[test]
    fn upgrades_run_step_by_step_and_a_failed_step_resumes_where_it_stopped() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(FILE), r#"{"formatVersion":1}"#).unwrap();
        let ran = std::cell::RefCell::new(Vec::new());
        let failing = |_: &Path, v: u32| {
            ran.borrow_mut().push(v);
            if v == 2 {
                Err("disk full".to_owned())
            } else {
                Ok(())
            }
        };
        assert!(matches!(
            check_and_upgrade_with(d.path(), 4, &failing),
            Err(Refusal::Failed(_))
        ));
        assert_eq!(read(d.path()), Ok(Some(2)));
        let ok = |_: &Path, v: u32| {
            ran.borrow_mut().push(v);
            Ok(())
        };
        assert_eq!(
            check_and_upgrade_with(d.path(), 4, &ok),
            Ok(Outcome::Upgraded { from: 2 })
        );
        assert_eq!(*ran.borrow(), vec![1, 2, 2, 3]);
        assert_eq!(read(d.path()), Ok(Some(4)));
    }
}
