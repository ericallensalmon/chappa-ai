//! The Test button of Settings ▸ Sources ▸ Add source: a few reads through
//! the credential broker service the form just made, as the person, so the
//! token never leaves the app's side. Only fixed read paths of the chosen
//! kind are asked, never one the webview names, and only what they found is
//! answered (who the token belongs to, which repositories it can read, or
//! why not): never a body.

use broker::call::Call;
use broker::engine::{Actor, Answer, Request};
use serde::Serialize;

/// What one Test found.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TestReport {
    /// Every read went and nothing failed.
    pub ok: bool,
    /// Who the server says the token belongs to, when it says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// One line per read, as the form shows it.
    pub lines: Vec<String>,
}

/// A repository as `owner/repo`, plain enough to be a path.
pub fn valid_repo(text: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s != "."
            && s != ".."
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    matches!(text.split('/').collect::<Vec<_>>().as_slice(), [o, r] if ok(o) && ok(r))
}

/// The reads a Test makes for a kind: `(what, path)`. A Forgejo / Gitea
/// server is asked who the token belongs to, then each named repository
/// (at most five).
pub fn reads(kind: &str, repos: &[String]) -> Result<Vec<(String, String)>, String> {
    match kind {
        "forgejo" => {
            let mut out = vec![(
                "who the token belongs to".to_owned(),
                "/api/v1/user".to_owned(),
            )];
            for repo in repos.iter().take(5) {
                if !valid_repo(repo) {
                    return Err(format!("`{repo}` is not owner/repo"));
                }
                out.push((repo.clone(), format!("/api/v1/repos/{repo}")));
            }
            Ok(out)
        }
        _ => Err(format!("no test for a {kind} source")),
    }
}

/// The report from each read's answer (same order as [`reads`]).
pub fn report(kind: &str, results: &[(String, Answer)]) -> TestReport {
    let mut ok = true;
    let mut user = None;
    let mut lines = Vec::new();
    let named_repos = results.len() > 1;
    for (i, (what, answer)) in results.iter().enumerate() {
        let first = i == 0 && kind == "forgejo";
        let line = match answer {
            Answer::Ran(ran) => match ran.status.unwrap_or(0) {
                200 if first => {
                    let login = ran
                        .body
                        .as_deref()
                        .and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok())
                        .and_then(|v| v.get("login").and_then(|l| l.as_str()).map(str::to_owned))
                        .filter(|l| !l.is_empty() && l.len() <= 100);
                    match login {
                        Some(l) => {
                            let line = format!("The token belongs to {l}.");
                            user = Some(l);
                            line
                        }
                        None => {
                            ok = false;
                            "The server did not say who the token belongs to.".to_owned()
                        }
                    }
                }
                200 => format!("{what}: can be read."),
                401 => {
                    ok = false;
                    "The server refused the token: make a new one and set it again.".to_owned()
                }
                403 if first => {
                    if !named_repos {
                        ok = false;
                    }
                    "The token cannot say who it belongs to (no read:user, as a token limited to \
                     some repositories cannot): name the repositories, and your user name to mark \
                     what is yours."
                        .to_owned()
                }
                404 => {
                    ok = false;
                    format!("{what}: not found, or the token cannot see it.")
                }
                status => {
                    ok = false;
                    format!("{what}: the server answered {status}.")
                }
            },
            Answer::Denied { message, .. } => {
                ok = false;
                format!("{what}: the broker refused it: {message}")
            }
            Answer::Waiting { .. } => {
                ok = false;
                format!("{what}: waiting for your decision in the broker's list.")
            }
            Answer::Expired { .. } => {
                ok = false;
                format!("{what}: not decided in time.")
            }
            Answer::Failed { message } => {
                ok = false;
                format!("{what}: {message}")
            }
        };
        lines.push(line);
    }
    TestReport { ok, user, lines }
}

/// Whether the Node on PATH can run the shipped sources: its version, or
/// why not with what to install. Asked before Add source saves anything.
#[tauri::command]
pub async fn add_source_node_check(window: tauri::Window) -> Result<String, String> {
    crate::sources::main_window_only(&window)?;
    let home = crate::start_folder::home_dir().unwrap_or_else(std::env::temp_dir);
    // Starts Node once: off the main thread.
    tauri::async_runtime::spawn_blocking(move || crate::sources::shipped_node(&home, "node"))
        .await
        .map_err(|e| e.to_string())?
}

/// Test a source's service: the fixed reads of its kind, as the person.
#[tauri::command]
pub async fn add_source_test(
    window: tauri::Window,
    kind: String,
    service: String,
    repos: Vec<String>,
) -> Result<TestReport, String> {
    crate::sources::main_window_only(&window)?;
    let b = crate::broker_app::installed()
        .ok_or_else(|| "the credential broker is not running".to_owned())?;
    let wanted = reads(&kind, &repos)?;
    // Network calls: off the main thread.
    tauri::async_runtime::spawn_blocking(move || {
        let mut results = Vec::new();
        for (what, path) in wanted {
            let answer = match Call::http("GET", &path, None) {
                Ok(call) => b.call(Request {
                    actor: Actor {
                        kind: "person",
                        label: "you (testing a new source)".to_owned(),
                        process_id: None,
                        project: None,
                    },
                    service: service.clone(),
                    call,
                    reason: None,
                }),
                Err(message) => Answer::Failed { message },
            };
            results.push((what, answer));
        }
        report(&kind, &results)
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_reads_only_fixed_paths_and_plain_repository_names() {
        let r = reads("forgejo", &["owner/app".to_owned()]).unwrap();
        assert_eq!(
            r.iter().map(|(_, p)| p.as_str()).collect::<Vec<_>>(),
            ["/api/v1/user", "/api/v1/repos/owner/app"]
        );
        for bad in [
            "../x",
            "owner/../../admin",
            "owner/app?x=1",
            "owner",
            "a/b/c",
            "owner/app#1",
        ] {
            assert!(reads("forgejo", &[bad.to_owned()]).is_err(), "{bad}");
        }
        assert!(reads("custom", &[]).is_err());
    }
}
