//! The sessions an agent tool keeps for a folder, for the choice of which
//! one to continue when an agent's record has no session id of its own or
//! one its tool does not know for that folder.
//!
//! Only what can be read from this machine as the person is listed: a
//! claude tool on the host keeps one file per conversation under its config
//! folder. Every listed id has passed the same plain-word check a captured
//! id passes, and the choice is a pick from this list, never typed text, so
//! nothing that reaches the agent's command line can be anything but an id.

use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::Value;
use term_core::session::is_valid_session_id;

/// The newest this many sessions are listed.
pub const MAX_SESSIONS: usize = 20;
/// A preview is the first prompt's first line, at most this many characters.
const PREVIEW_CHARS: usize = 80;
/// How much of a conversation file is read looking for its first prompt.
const PREVIEW_SCAN_BYTES: u64 = 256 * 1024;

/// One session a tool knows for a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KnownSession {
    pub session_id: String,
    pub modified_ms: u64,
    /// The conversation's first prompt, shortened; empty when none was found.
    pub preview: String,
}

/// What the session list answers for one agent record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentSessionsDto {
    /// False when this tool's sessions cannot be read from here (another
    /// tool type, or an agent that runs in a container or as another
    /// account, whose files are not the person's).
    pub listable: bool,
    /// Newest first, at most [`MAX_SESSIONS`].
    pub sessions: Vec<KnownSession>,
    /// The id the record's last run saved, if any.
    pub saved: Option<String>,
}

/// The folder name claude keeps a working folder's sessions under: the
/// folder's path with every character but an ASCII letter or digit turned
/// into `-`.
pub fn claude_folder_key(folder: &Path) -> String {
    folder
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Claude's config folder: `CLAUDE_CONFIG_DIR` as the tool's own
/// environment sets it, else as the app's does, else `~/.claude`.
pub fn claude_config_dir(
    tool_env: Option<&str>,
    app_env: Option<PathBuf>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    tool_env
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or(app_env)
        .or_else(|| home.map(|h| h.join(".claude")))
}

/// The sessions claude keeps for `folder`, newest first. A file whose name
/// is not a plain id is skipped, never shown.
pub fn claude_sessions(config_dir: &Path, folder: &Path) -> Vec<KnownSession> {
    let dir = config_dir.join("projects").join(claude_folder_key(folder));
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<KnownSession> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_owned();
            if !is_valid_session_id(&id) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64);
            Some(KnownSession {
                preview: first_prompt(&path),
                session_id: id,
                modified_ms,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    out.truncate(MAX_SESSIONS);
    out
}

/// The first line of the first prompt the person typed in a conversation
/// file (one JSON object per line), or empty.
fn first_prompt(path: &Path) -> String {
    let Ok(file) = std::fs::File::open(path) else {
        return String::new();
    };
    for line in BufReader::new(file.take(PREVIEW_SCAN_BYTES)).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value["type"] != "user" {
            continue;
        }
        let content = &value["message"]["content"];
        let text = match content {
            Value::String(s) => Some(s.as_str()),
            Value::Array(parts) => parts
                .iter()
                .find(|p| p["type"] == "text")
                .and_then(|p| p["text"].as_str()),
            _ => None,
        };
        let Some(first) = text.and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty()))
        else {
            continue;
        };
        return first.chars().take(PREVIEW_CHARS).collect();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn the_folder_key_replaces_every_separator() {
        assert_eq!(
            claude_folder_key(Path::new("/home/me/work/my.app")),
            "-home-me-work-my-app"
        );
        assert_eq!(
            claude_folder_key(Path::new("C:\\Users\\me\\proj")),
            "C--Users-me-proj"
        );
    }

    #[test]
    fn the_config_folder_prefers_the_tool_then_the_app_then_home() {
        let home = Path::new("/h");
        assert_eq!(
            claude_config_dir(Some("/t"), Some("/a".into()), Some(home)),
            Some(PathBuf::from("/t"))
        );
        assert_eq!(
            claude_config_dir(Some(" "), Some("/a".into()), Some(home)),
            Some(PathBuf::from("/a"))
        );
        assert_eq!(
            claude_config_dir(None, None, Some(home)),
            Some(home.join(".claude"))
        );
        assert_eq!(claude_config_dir(None, None, None), None);
    }

    /// Only plain ids are listed, newest first, each with its first prompt;
    /// a name that would read as an option on a command line is skipped.
    #[test]
    fn sessions_are_listed_newest_first_and_only_plain_ids() {
        let config = tempfile::tempdir().unwrap();
        let folder = Path::new("/work/proj");
        let dir = config
            .path()
            .join("projects")
            .join(claude_folder_key(folder));
        std::fs::create_dir_all(&dir).unwrap();
        write(
            &dir,
            "older-0001.jsonl",
            "{\"type\":\"summary\"}\n{\"type\":\"user\",\"message\":{\"content\":\"\\n  fix the parser\\nplease\"}}\n",
        );
        write(
            &dir,
            "newer-0002.jsonl",
            "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"write the docs\"}]}}\n",
        );
        write(&dir, "-rf.jsonl", "{}\n");
        write(&dir, "notes.txt", "not a session\n");
        let older = std::fs::File::options()
            .write(true)
            .open(dir.join("older-0001.jsonl"))
            .unwrap();
        older
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_000))
            .unwrap();
        let newer = std::fs::File::options()
            .write(true)
            .open(dir.join("newer-0002.jsonl"))
            .unwrap();
        newer
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(2_000))
            .unwrap();

        let listed = claude_sessions(config.path(), folder);
        assert_eq!(
            listed,
            vec![
                KnownSession {
                    session_id: "newer-0002".into(),
                    modified_ms: 2_000_000,
                    preview: "write the docs".into(),
                },
                KnownSession {
                    session_id: "older-0001".into(),
                    modified_ms: 1_000_000,
                    preview: "fix the parser".into(),
                },
            ]
        );
        // Another folder has none.
        assert!(claude_sessions(config.path(), Path::new("/elsewhere")).is_empty());
    }
}
