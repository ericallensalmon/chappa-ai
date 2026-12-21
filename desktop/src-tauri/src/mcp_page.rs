//! Settings ▸ MCP: what the app can say about its own MCP server, and the
//! Test button, which starts it the way a session outside the app would and
//! asks it for its tools.
//!
//! Everything here is for the app's main window. Agents have no route to
//! any of it: the control surface serves no settings at all.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chappa_ai_mcp::groups;
use serde::Serialize;
use serde_json::{json, Value};

use crate::control_http::{self, ControlState};

/// How long the server gets to answer the Test button.
const TEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Most output of the server read by a test.
const TEST_OUTPUT_CAP: usize = 4 * 1024 * 1024;

/// One tool as the page lists it.
#[derive(Debug, Clone, Serialize)]
pub struct ToolDto {
    pub name: String,
    /// The first sentence of its description.
    pub say: String,
}

/// One group of tools.
#[derive(Debug, Clone, Serialize)]
pub struct GroupDto {
    pub id: &'static str,
    pub label: &'static str,
    /// It cannot be switched off.
    pub always: bool,
    pub tools: Vec<ToolDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusDto {
    /// The server's program; `None`: found neither beside the app nor on
    /// `PATH`.
    pub server: Option<String>,
    /// The address the control surface listens on; `None`: it is down.
    pub surface: Option<String>,
    pub groups: Vec<GroupDto>,
}

/// Every group with its tools, as the server ships them.
pub fn group_rows() -> Vec<GroupDto> {
    let tools: Vec<(String, String)> = chappa_ai_mcp::tools()
        .iter()
        .map(|t| {
            (
                t["name"].as_str().unwrap_or_default().to_owned(),
                control_http::route_summary(t["description"].as_str().unwrap_or_default()),
            )
        })
        .collect();
    groups::GROUPS
        .iter()
        .map(|g| GroupDto {
            id: g.id,
            label: g.label,
            always: g.always,
            tools: tools
                .iter()
                .filter(|(name, _)| groups::of_tool(name) == g)
                .map(|(name, say)| ToolDto {
                    name: name.clone(),
                    say: say.clone(),
                })
                .collect(),
        })
        .collect()
}

/// The address the control surface of this app is bound to.
fn surface(state: Option<&ControlState>) -> Option<String> {
    state?.identity.as_deref().map(|i| i.addr.clone())
}

/// What a test found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestDto {
    /// It started, listed its tools and reached this app.
    pub ok: bool,
    pub say: String,
    pub tools: Vec<String>,
}

/// Start the server at `program` as a session outside the app would, but
/// pointed at the app whose folder is `config_dir`, and ask for its tools
/// and who it is. `Err`: it did not start or did not answer.
pub fn test_server(program: &Path, config_dir: &Path) -> Result<TestDto, String> {
    let mut cmd = Command::new(program);
    // Nothing of an agent's, should the app itself run under one.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("CHAPPA_AI_") {
            cmd.env_remove(name);
        }
    }
    cmd.env(
        "CHAPPA_AI_CONTROL_TOKEN_FILE",
        control_http::token_path(config_dir),
    )
    .env(
        "CHAPPA_AI_CONTROL_ENDPOINT_FILE",
        control_http::endpoint_path(config_dir),
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    let mut child = stack_core::child_env::no_window(&mut cmd)
        .spawn()
        .map_err(|e| format!("it does not start: {e}"))?;
    let stdout = stack_core::pipes::capture(child.stdout.take(), TEST_OUTPUT_CAP);
    let mut ask = String::new();
    for msg in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-03-26", "capabilities": {},
            "clientInfo": {"name": "chappa-ai settings", "version": env!("CARGO_PKG_VERSION")}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
               "params": {"name": "whoami", "arguments": {}}}),
    ] {
        ask.push_str(&msg.to_string());
        ask.push('\n');
    }
    // A few hundred bytes: a pipe holds them whether or not they are read.
    // Closing it is how the server knows to end.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(ask.as_bytes());
    }
    let deadline = Instant::now() + TEST_TIMEOUT;
    let out = stack_core::pipes::finish_by(stdout, deadline);
    let _ = child.kill();
    let _ = child.wait();
    read_answers(&String::from_utf8_lossy(&out.bytes))
}

/// What the server's answers say.
fn read_answers(out: &str) -> Result<TestDto, String> {
    let answer = |id: u64| {
        out.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v["id"] == id)
    };
    let list = answer(2).ok_or("it started, but did not list its tools")?;
    let tools: Vec<String> = list["result"]["tools"]
        .as_array()
        .ok_or("it started, but did not list its tools")?
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    let n = tools.len();
    let me = answer(3).unwrap_or_default();
    if me["result"]["isError"] == false {
        return Ok(TestDto {
            ok: true,
            say: format!("It starts, reaches the app and offers {n} tools."),
            tools,
        });
    }
    let why = me["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("no answer")
        .to_owned();
    Ok(TestDto {
        ok: false,
        say: format!("It starts and lists {n} tools, but does not reach the app: {why}"),
        tools,
    })
}

// ---- IPC -------------------------------------------------------------------

#[tauri::command]
pub fn mcp_status(
    window: tauri::Window,
    tools: tauri::State<'_, crate::agent_tools::AgentToolsState>,
) -> Result<StatusDto, String> {
    crate::sources::main_window_only(&window)?;
    Ok(StatusDto {
        server: tools.mcp_server().map(|p| p.display().to_string()),
        surface: surface(control_http::socket_state().as_ref()),
        groups: group_rows(),
    })
}

#[tauri::command]
pub async fn mcp_test(
    window: tauri::Window,
    tools: tauri::State<'_, crate::agent_tools::AgentToolsState>,
) -> Result<TestDto, String> {
    crate::sources::main_window_only(&window)?;
    let program = tools
        .mcp_server()
        .ok_or("chappa-ai-mcp was found neither beside the app nor on PATH")?;
    let state = control_http::socket_state().ok_or("the control surface is not running")?;
    tauri::async_runtime::spawn_blocking(move || test_server(&program, &state.config_dir))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_in_one_group_with_a_short_line_about_it() {
        let rows = group_rows();
        let shown: usize = rows.iter().map(|g| g.tools.len()).sum();
        assert_eq!(shown, chappa_ai_mcp::tools().len());
        for g in &rows {
            assert!(!g.tools.is_empty(), "{}", g.id);
            for t in &g.tools {
                assert!(!t.say.is_empty(), "{}", t.name);
            }
        }
        assert!(rows[0].always && rows[1..].iter().all(|g| !g.always));
    }

    #[test]
    fn a_test_tells_a_server_that_reaches_the_app_from_one_that_does_not() {
        let list = r#"{"id":2,"result":{"tools":[{"name":"a"},{"name":"b"}]}}"#;
        let ok = read_answers(&format!(
            "{list}\n{}",
            r#"{"id":3,"result":{"isError":false}}"#
        ))
        .unwrap();
        assert!(ok.ok);
        assert_eq!(ok.tools, ["a", "b"]);
        let away = read_answers(&format!(
            "{list}\n{}",
            r#"{"id":3,"result":{"isError":true,"content":[{"text":"app away"}]}}"#
        ))
        .unwrap();
        assert!(!away.ok && away.say.contains("app away"), "{}", away.say);
        assert!(read_answers("hello\n").is_err());
        let missing = std::env::temp_dir().join("no-such-mcp-server");
        assert!(test_server(&missing, Path::new("x"))
            .unwrap_err()
            .contains("does not start"));
    }
}
