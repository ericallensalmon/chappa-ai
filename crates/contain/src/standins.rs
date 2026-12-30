//! The stand-ins inside a contained agent's container.
//!
//! Scripts inside keep working with the names they already use: each CLI
//! program a broker service declares gets a same-name command, each HTTP
//! service a `http-<service>` command, and git a credential helper. All of
//! them are the one `broker` program (it reads the name it was started
//! under and the map file beside it) and every call goes to the broker
//! over the broker socket with the agent's own token: the credential stays
//! with the broker, the rules and the person's approval apply.
//!
//! The git helper hands out no credential, ever: a helper's answer is the
//! credential itself, which would put it in the agent's hands. It says
//! which hosts the broker declares and that fetch and push through the
//! broker are not available yet, and git stops there.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The map from command name to what it stands in for.
pub const MAP_FILE: &str = "standins.json";
/// The broker command itself.
pub const BROKER: &str = "broker";
/// Git's credential helper.
pub const GIT_HELPER: &str = "git-credential-chappa";
/// The app's MCP server, beside the stand-ins.
pub const MCP_SERVER: &str = "chappa-ai-mcp";
/// The stack-job client (the same program, under its own name): builds
/// and tests go to the app's container jobs, never the agent's own tools.
pub const JOB_CLIENT: &str = "chappa-job";

/// Command names a service's CLI program may not take over: shadowing them
/// would route the shell, git or the agent's own runtime through the broker
/// and break the container for everything else.
pub const RESERVED_NAMES: &[&str] = &[
    BROKER, GIT_HELPER, MCP_SERVER, JOB_CLIENT, "sh", "bash", "dash", "zsh", "env", "git", "node",
    "npm", "npx", "python", "python3", "pip", "ls", "cat", "curl", "wget",
];

/// What one stand-in command is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Standin {
    /// `<program> args…` = `broker <service> args…`.
    Cli { service: String },
    /// `http-<service> METHOD PATH [--data JSON]`.
    Http { service: String },
    /// Git's credential helper for these hosts.
    Git { hosts: Vec<String> },
}

/// A service as the broker declares it (only what the stand-ins need).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Declared {
    pub name: String,
    pub cli_program: Option<String>,
    pub http: bool,
    pub git_host: Option<String>,
}

fn command_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
}

/// The command name a declared program gets: its file name, without a
/// Windows extension.
pub fn command_name(program: &str) -> String {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    for ext in [".exe", ".cmd", ".bat"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    base.to_owned()
}

/// The stand-in map for `services`, plus a note for each one left out.
pub fn standin_map(services: &[Declared]) -> (BTreeMap<String, Standin>, Vec<String>) {
    let mut map = BTreeMap::new();
    let mut notes = Vec::new();
    let mut git_hosts = Vec::new();
    for s in services {
        if let Some(program) = &s.cli_program {
            let name = command_name(program);
            if !command_name_ok(&name) || RESERVED_NAMES.contains(&name.as_str()) {
                notes.push(format!(
                    "{}: no stand-in for its program \"{name}\" (that name is kept for the container itself)",
                    s.name
                ));
            } else {
                match map.entry(name) {
                    std::collections::btree_map::Entry::Occupied(e) => notes.push(format!(
                        "{}: \"{}\" already stands in for another service",
                        s.name,
                        e.key()
                    )),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        e.insert(Standin::Cli {
                            service: s.name.clone(),
                        });
                    }
                }
            }
        }
        if s.http {
            let name = format!("http-{}", s.name);
            if command_name_ok(&name) {
                map.entry(name).or_insert_with(|| Standin::Http {
                    service: s.name.clone(),
                });
            }
        }
        if let Some(h) = &s.git_host {
            git_hosts.push(h.clone());
        }
    }
    map.insert(GIT_HELPER.to_owned(), Standin::Git { hosts: git_hosts });
    (map, notes)
}

/// Fill `dir`: the broker program (copied in, so the folder is complete on
/// its own), a link per stand-in to it, the MCP server when given (so an
/// image needs none of its own), and the map file.
///
/// On a Unix host the stand-ins are symlinks and the programs owner-only.
/// On Windows they are hard links (no privilege needed, and the machine
/// VM's drive share shows them as plain files); the folder's access is the
/// person's own app-data folder's.
pub fn write_dir(
    dir: &Path,
    broker_bin: &Path,
    mcp_bin: Option<&Path>,
    map: &BTreeMap<String, Standin>,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let copy_in = |from: &Path, name: &str| -> std::io::Result<()> {
        let to = dir.join(name);
        let _ = std::fs::remove_file(&to);
        std::fs::copy(from, &to)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o500))?;
        }
        Ok(())
    };
    copy_in(broker_bin, BROKER)?;
    if let Some(mcp) = mcp_bin {
        copy_in(mcp, MCP_SERVER)?;
    }
    for name in map.keys().map(String::as_str).chain([JOB_CLIENT]) {
        let link = dir.join(name);
        let _ = std::fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(BROKER, &link)?;
        #[cfg(not(unix))]
        std::fs::hard_link(dir.join(BROKER), &link)?;
    }
    let text = serde_json::to_string_pretty(map).map_err(std::io::Error::other)?;
    std::fs::write(dir.join(MAP_FILE), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_declared_program_and_http_service_gets_a_stand_in_and_core_names_stay_free() {
        let (map, notes) = standin_map(&[
            Declared {
                name: "devops".into(),
                cli_program: Some("C:\\tools\\az.cmd".into()),
                http: true,
                git_host: Some("git.example.test".into()),
            },
            Declared {
                name: "shell".into(),
                cli_program: Some("/bin/sh".into()),
                ..Declared::default()
            },
            Declared {
                name: "dup".into(),
                cli_program: Some("az".into()),
                ..Declared::default()
            },
        ]);
        assert_eq!(
            map["az"],
            Standin::Cli {
                service: "devops".into()
            }
        );
        assert_eq!(
            map["http-devops"],
            Standin::Http {
                service: "devops".into()
            }
        );
        assert_eq!(
            map[GIT_HELPER],
            Standin::Git {
                hosts: vec!["git.example.test".into()]
            }
        );
        assert!(!map.contains_key("sh"));
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert_eq!(map.len(), 3);
    }
}
