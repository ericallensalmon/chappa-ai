//! A project's `chappa.yml` or the linked workspace file that does not
//! load, described for the person.
//!
//! A file that does not load is refused whole: nothing new from it runs,
//! and its commands and stacks seem to be missing. The loaders answer one
//! line of text; [`describe`] turns it into what the app shows wherever the
//! file is listed: the message, the key at fault and the line it is on when
//! they can be found, how to fix it when the app knows, and the content
//! hash of the bytes that failed (a problem is announced once per content,
//! not again until the file changes).

use std::path::Path;

use serde::Serialize;

use crate::workspace_file::{refused_key, ALLOWED_KEYS, STACK_FILE_NAME};
use crate::yml::{ProjectYml, CHAPPA_YML_NAME, MAX_YML_BYTES};

/// Which kind of file did not load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileKind {
    /// A project's `chappa.yml`.
    Project,
    /// The shared workspace file.
    Workspace,
}

/// A file that does not load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileProblem {
    pub kind: FileKind,
    /// The file's full path.
    pub file: String,
    /// Why it does not load, as the loader says it.
    pub message: String,
    /// How to fix it, when the app knows.
    pub hint: Option<String>,
    /// The key at fault, when one is.
    pub key: Option<String>,
    /// The line (1-based) the problem is on, when known.
    pub line: Option<u32>,
    /// The content hash of the bytes that failed; `None` when the file
    /// cannot be read.
    pub content_hash: Option<String>,
}

/// Where a key that a file may not hold belongs instead, for the keys only
/// a project's `chappa.yml` has.
pub fn key_home(key: &str) -> Option<&'static str> {
    match key {
        "icon" | "icon_initials" => Some("a project's chappa.yml"),
        _ => None,
    }
}

/// Describe the file `path` of `kind` that failed to load with `message`.
/// The file is read again (best effort) for the line and the hash.
pub fn describe(kind: FileKind, path: &Path, message: &str) -> FileProblem {
    let bytes = std::fs::metadata(path)
        .ok()
        .filter(|m| m.len() as usize <= MAX_YML_BYTES)
        .and_then(|_| std::fs::read(path).ok());
    let text = bytes
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let key = match kind {
        FileKind::Workspace => workspace_key(text, &file_name),
        FileKind::Project => None,
    };
    let line = line_in_message(message).or_else(|| key.as_deref().and_then(|k| key_line(text, k)));
    let hint = hint_for(kind, key.as_deref(), &file_name, message);
    FileProblem {
        kind,
        file: path.display().to_string(),
        message: message.to_owned(),
        hint,
        key,
        line,
        content_hash: bytes.as_deref().map(crate::hash::content_hash),
    }
}

/// The key a workspace file is refused for: a key it may not hold, or
/// `stacks` in a file the stack runner does not read (one not named
/// `chappa.yml`).
fn workspace_key(text: &str, file_name: &str) -> Option<String> {
    let yml = ProjectYml::parse(text).ok()?;
    refused_key(&yml).or_else(|| {
        (crate::workspace_file::LinkedFile::defines_stacks(&yml) && file_name != CHAPPA_YML_NAME)
            .then(|| "stacks".to_owned())
    })
}

/// How to fix it, where the app knows.
fn hint_for(kind: FileKind, key: Option<&str>, file_name: &str, message: &str) -> Option<String> {
    match (kind, key) {
        (FileKind::Workspace, Some("stacks")) => Some(format!(
            "Move the `stacks:` key into {STACK_FILE_NAME} beside {file_name}: the stack runner reads a workspace file's stacks from there."
        )),
        (FileKind::Workspace, Some(key)) => Some(match key_home(key) {
            Some(home) => {
                format!("`{key}` belongs in {home}, not in a workspace file: move it there or remove it.")
            }
            None => format!(
                "A workspace file holds only {}: remove `{key}`, or move it into the file it belongs in.",
                ALLOWED_KEYS.join(", ")
            ),
        }),
        _ if message.contains("missing field `command`") => {
            Some("Every command needs a `command:` line.".to_owned())
        }
        _ => None,
    }
}

/// The line a parser message names (`… at line 3, column 5`).
fn line_in_message(message: &str) -> Option<u32> {
    let rest = &message[message.rfind("at line ")? + "at line ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// The line `key` starts on at the top level of `text` (1-based).
fn key_line(text: &str, key: &str) -> Option<u32> {
    text.lines()
        .position(|l| {
            let l = l.trim_end();
            [key.to_owned(), format!("\"{key}\""), format!("'{key}'")]
                .iter()
                .any(|k| {
                    l.strip_prefix(k.as_str())
                        .is_some_and(|r| r.trim_start().starts_with(':'))
                })
        })
        .map(|i| i as u32 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_file::LinkedFile;

    fn workspace(dir: &Path, name: &str, text: &str) -> FileProblem {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        let message = LinkedFile::locate(&path).unwrap().load().unwrap_err();
        describe(FileKind::Workspace, &path, &message)
    }

    #[test]
    fn a_project_only_key_in_a_workspace_file_names_the_key_its_line_and_where_it_belongs() {
        let tmp = tempfile::tempdir().unwrap();
        let text = "name: team\nprocesses:\n  a:\n    command: echo a\nicon: logo.png\n";
        let p = workspace(tmp.path(), "team.yml", text);
        assert_eq!(p.kind, FileKind::Workspace);
        assert_eq!(p.key.as_deref(), Some("icon"));
        assert_eq!(p.line, Some(5));
        assert!(p.message.contains("`icon` is not allowed here"), "{p:?}");
        assert_eq!(
            p.hint.as_deref(),
            Some("`icon` belongs in a project's chappa.yml, not in a workspace file: move it there or remove it.")
        );
        assert_eq!(
            p.content_hash.as_deref(),
            Some(crate::hash::content_hash(text.as_bytes()).as_str())
        );
        assert!(p.file.ends_with("team.yml"));
    }

    #[test]
    fn an_unknown_key_says_what_a_workspace_file_holds() {
        let tmp = tempfile::tempdir().unwrap();
        let p = workspace(tmp.path(), "team.yml", "processes: {}\n\"extra\": 1\n");
        assert_eq!((p.key.as_deref(), p.line), (Some("extra"), Some(2)));
        let hint = p.hint.unwrap();
        assert!(
            hint.contains("holds only name, processes, secretScan, stacks"),
            "{hint}"
        );
    }

    #[test]
    fn stacks_in_a_file_with_another_name_say_to_move_them_to_the_stack_file() {
        let tmp = tempfile::tempdir().unwrap();
        let p = workspace(
            tmp.path(),
            "team.yml",
            "processes: {}\nstacks:\n  app:\n    components: {}\n",
        );
        assert_eq!((p.key.as_deref(), p.line), (Some("stacks"), Some(2)));
        assert!(p
            .hint
            .unwrap()
            .starts_with("Move the `stacks:` key into chappa.stack.yml beside team.yml"));
    }

    #[test]
    fn a_parse_error_names_its_line_and_a_secret_scan_key_is_no_longer_a_problem() {
        let tmp = tempfile::tempdir().unwrap();
        let p = workspace(tmp.path(), "team.yml", "processes:\n  a:\n    cwd: x\n");
        assert_eq!(p.key, None);
        assert_eq!(p.line, Some(3), "{p:?}");
        assert_eq!(
            p.hint.as_deref(),
            Some("Every command needs a `command:` line.")
        );
        let path = tmp.path().join("ok.yml");
        std::fs::write(&path, "secretScan:\n  config: g.toml\n").unwrap();
        assert!(LinkedFile::locate(&path).unwrap().load().is_ok());
    }

    #[test]
    fn a_project_file_problem_has_no_key_and_an_unreadable_file_no_hash() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(CHAPPA_YML_NAME), "processes: [\n").unwrap();
        let message = ProjectYml::load_result(tmp.path()).unwrap_err();
        let p = describe(
            FileKind::Project,
            &tmp.path().join(CHAPPA_YML_NAME),
            &message,
        );
        assert_eq!((p.kind, p.key.clone()), (FileKind::Project, None));
        assert!(p.line.is_some(), "{p:?}");
        assert!(p.content_hash.is_some());
        let gone = describe(FileKind::Project, &tmp.path().join("missing.yml"), "gone");
        assert_eq!(
            (gone.content_hash, gone.line, gone.hint),
            (None, None, None)
        );
        // The wire shape the window reads.
        let json = serde_json::to_value(&p).unwrap();
        for field in [
            "kind",
            "file",
            "message",
            "hint",
            "key",
            "line",
            "contentHash",
        ] {
            assert!(json.get(field).is_some(), "{field}: {json}");
        }
        assert_eq!(json["kind"], "project");
    }

    #[test]
    fn project_only_keys_have_a_home() {
        assert_eq!(key_home("icon"), Some("a project's chappa.yml"));
        assert_eq!(key_home("icon_initials"), Some("a project's chappa.yml"));
        assert_eq!(key_home("secretScan"), None);
    }
}
