//! A group of tools the person switched off is off in the app, not only in
//! the server's listing: every call of an agent is refused, whatever it
//! sends, and so is one of a session outside the app that comes through the
//! MCP server. The person's own scripts and the other groups go on, and
//! nothing an agent can call turns a group back on.

use app_lib::caller::AgentGrant;
use app_lib::control_http::{self, ControlState};
use app_lib::registry::Registry;
use app_lib::settings::SettingsState;
use chappa_ai_mcp::{call_tool, offered_tools, Client, TokenSource, ToolError};
use serde_json::{json, Value};

const PERSON: &str = "the-persons-token";
const OFF: &str = "switched the Timers tools off";

struct App {
    _dir: tempfile::TempDir,
    url: String,
    agent: String,
}

fn app(settings_json: &str) -> App {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("settings.json"), settings_json).unwrap();
    let settings = SettingsState::default();
    settings.init(dir.path().to_path_buf());
    let registry = Registry::default();
    let agent = registry
        .tokens()
        .mint(AgentGrant {
            process_id: 41,
            project_id: Some(1),
            parent_process_id: None,
            tool: Some(1),
            created_ms: 0,
            boundary: Default::default(),
        })
        .unwrap();
    let state = ControlState {
        registry,
        settings,
        ..ControlState::default()
    };
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr().to_ip().unwrap());
    std::thread::spawn(move || control_http::serve(server, state, PERSON.to_owned()));
    App {
        _dir: dir,
        url,
        agent,
    }
}

fn client(url: &str, token: &str) -> Client {
    Client::new(url, TokenSource::Literal(token.to_owned()))
}

/// Whether a call was refused because its group is off.
fn refused(answer: Result<Value, ToolError>) -> bool {
    matches!(answer, Err(ToolError::Http { status: 403, message }) if message.contains(OFF))
}

fn names(from: &Client) -> Vec<String> {
    offered_tools(from)
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_tool_group_that_is_off_is_refused_by_the_app_and_not_listed() {
    let app = app(r#"{"mcpGroupsOff": ["timers", "core"]}"#);
    let plain_agent = client(&app.url, &app.agent);
    let agent = plain_agent.clone().as_mcp_server();
    let plain_person = client(&app.url, PERSON);
    let person = plain_person.clone().as_mcp_server();

    let set = json!({"delay_ms": 1000, "body": "x", "delivery_process_id": 41});
    for (who, from) in [
        ("an agent through the server", &agent),
        ("an agent without it", &plain_agent),
        ("a session outside the app", &person),
    ] {
        for (tool, args) in [
            ("timer_list", json!({})),
            ("timer_set", set.clone()),
            ("timer_cancel", json!({"timer_id": 1})),
        ] {
            assert!(refused(call_tool(from, tool, &args)), "{who}: {tool}");
        }
        for tool in ["whoami", "list_processes", "todo_list"] {
            assert!(
                !refused(call_tool(from, tool, &json!({}))),
                "{who}: {tool} is in another group"
            );
        }
        let listed = names(from);
        assert!(!listed.iter().any(|n| n.starts_with("timer_")), "{who}");
        assert!(listed.iter().any(|n| n == "todo_list"), "{who}");
        assert!(listed.iter().any(|n| n == "spawn_agent"), "{who}");
    }
    // The person's own scripts are not agents.
    assert!(!refused(call_tool(&plain_person, "timer_list", &json!({}))));

    // It is the setting that does it.
    let app = self::app("{}");
    let agent = client(&app.url, &app.agent).as_mcp_server();
    assert!(!refused(call_tool(&agent, "timer_list", &json!({}))));
    assert_eq!(names(&agent).len(), chappa_ai_mcp::tools().len());
}

#[test]
fn nothing_agents_can_call_switches_a_group_or_registers_the_server() {
    let app = app(r#"{"mcpGroupsOff": ["timers"]}"#);
    let agent = client(&app.url, &app.agent).as_mcp_server();
    for path in [
        "/settings",
        "/mcp",
        "/mcp_status",
        "/mcp_outside_apply",
        "/agent_tools/1",
    ] {
        for method in ["GET", "POST"] {
            let answer = agent.request(method, path, Some(&json!({"mcpGroupsOff": []})));
            assert!(
                matches!(answer, Err(ToolError::Http { status: 404, .. })),
                "{method} {path}: {answer:?}"
            );
        }
    }
    for line in control_http::route_index() {
        let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
        assert!(
            !path.contains("settings") && !path.contains("mcp"),
            "{line}"
        );
    }
    assert!(refused(call_tool(&agent, "timer_list", &json!({}))));
}
