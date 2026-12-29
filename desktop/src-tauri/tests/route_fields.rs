//! Every control route takes exactly the fields its row in `ROUTES` lists:
//! a field it does not know is a 400 that names it and the accepted ones,
//! on either transport (query keys, JSON body keys), never a silent drop.
//! And the MCP tools that proxy to those routes offer the same fields, so
//! a field one side takes is never refused by the other.

use std::collections::BTreeSet;
use std::io::Read as _;

use app_lib::control_http::{self, ControlState, ROUTES};
use app_lib::coordination::{Coordination, DB_FILE};
use serde_json::{json, Value};

fn state() -> (tempfile::TempDir, ControlState) {
    let dir = tempfile::tempdir().unwrap();
    let coordination = Coordination::default();
    coordination
        .open(dir.path().join("cfg").join(DB_FILE))
        .unwrap();
    let state = ControlState {
        coordination,
        ..ControlState::default()
    };
    (dir, state)
}

fn call(state: &ControlState, method: &str, url: &str, body: &str) -> (u16, Value) {
    let resp = control_http::dispatch(state, method, url, body);
    let status = resp.status_code().0;
    let mut text = String::new();
    resp.into_reader().read_to_string(&mut text).unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The refusal for `field`, with what it must list as accepted.
fn assert_refused(reply: (u16, Value), field: &str, accepted: &[&str]) {
    let (status, body) = reply;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "invalid", "{body}");
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains(&format!("unknown field `{field}`")),
        "{message}"
    );
    for name in accepted {
        assert!(message.contains(name), "lists `{name}`: {message}");
    }
}

/// Whatever the route answered, it was not the unknown-field refusal.
fn assert_taken(reply: (u16, Value)) {
    let (status, body) = reply;
    let message = body["message"].as_str().unwrap_or_default();
    assert!(!message.contains("unknown field"), "{status}: {body}");
}

#[test]
fn a_query_key_a_route_does_not_take_is_refused_by_name() {
    let (_dir, state) = state();
    assert_refused(
        call(&state, "GET", "/processes/1/output?line=5", ""),
        "line",
        &["lines", "offset"],
    );
    assert_refused(
        call(&state, "GET", "/todos?project_id=1&title=x", ""),
        "title",
        &["status", "priority", "query"],
    );
    assert_refused(
        call(&state, "GET", "/scratchpads/1?heading=Plan", ""),
        "heading",
        &["section_heading"],
    );
    assert_refused(
        call(&state, "GET", "/timers?include_expired=true", ""),
        "include_expired",
        &["include_fired"],
    );
    assert_refused(
        call(&state, "GET", "/?details=full", ""),
        "details",
        &["detail"],
    );
    assert_refused(
        call(&state, "GET", "/records/r1/runs?count=3", ""),
        "count",
        &["limit"],
    );
    // A percent-encoded key is read as the caller meant it.
    assert_refused(
        call(&state, "GET", "/scratchpads?sort%5Fby=name", ""),
        "sort_by",
        &["query"],
    );
    // A route that takes nothing says so.
    let (status, body) = call(&state, "GET", "/processes?project_id=1", "");
    assert_eq!(status, 400, "{body}");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("accepts no fields"),
        "{body}"
    );
}

#[test]
fn a_body_field_a_route_does_not_take_is_refused_by_name() {
    let (_dir, state) = state();
    let post = |url: &str, body: Value| call(&state, "POST", url, &body.to_string());
    assert_refused(
        post("/processes/1/input", json!({"text": "x", "enter": true})),
        "enter",
        &["text", "submit", "wait_ms"],
    );
    assert_refused(
        post("/processes", json!({"command": "sh", "argv": ["-c"]})),
        "argv",
        &["command", "args"],
    );
    assert_refused(
        post(
            "/agents",
            json!({"agent_tool_id": 1, "resume": {"session_id": "s"}}),
        ),
        "resume",
        &["agent_tool_id", "extra_args"],
    );
    assert_refused(
        post("/records/r1/resume", json!({"session": "s"})),
        "session",
        &["session_id"],
    );
    assert_refused(
        post(
            "/processes/1/session",
            json!({"session_id": "s", "provider": "x"}),
        ),
        "provider",
        &["session_id"],
    );
    assert_refused(
        post("/timers", json!({"delay_ms": 10, "text": "wake"})),
        "text",
        &["delay_ms", "body"],
    );
    assert_refused(
        post(
            "/todos",
            json!({"project_id": 1, "title": "t", "description": "d"}),
        ),
        "description",
        &["title", "body"],
    );
    assert_refused(
        post("/timers/1/cancel", json!({"confirm": true})),
        "confirm",
        &[],
    );
    // The query of a POST is read too.
    assert_refused(
        call(
            &state,
            "POST",
            "/todos?dry_run=1",
            &json!({"project_id": 1, "title": "t"}).to_string(),
        ),
        "dry_run",
        &["title"],
    );
    // Nothing was created by any refused request.
    let (_, list) = call(&state, "GET", "/todos?project_id=1", "");
    assert_eq!(list["total"], 0, "{list}");
    let (_, timers) = call(&state, "GET", "/timers?all=true", "");
    assert_eq!(
        timers["timers"].as_array().map_or(0, Vec::len),
        0,
        "{timers}"
    );
}

/// The fields a route lists pass the check, whatever the handler then
/// makes of them (a missing terminal, an uninitialized service).
#[test]
fn the_fields_a_route_lists_are_taken() {
    let (_dir, state) = state();
    let (status, created) = call(
        &state,
        "POST",
        "/todos",
        &json!({"project_id": 1, "title": "t", "body": "b", "priority": "high", "tags": ["a"], "response_mode": "rich"})
            .to_string(),
    );
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["body"], "b", "{created}");
    assert_taken(call(
        &state,
        "GET",
        "/todos?project_id=1&status=open&limit=5",
        "",
    ));
    assert_taken(call(
        &state,
        "GET",
        "/processes/1/output?lines=5&offset=1",
        "",
    ));
    assert_taken(call(&state, "GET", "/?detail=full", ""));
    assert_taken(call(&state, "GET", "/records/r1/runs?limit=3", ""));
    assert_taken(call(
        &state,
        "POST",
        "/processes/1/input",
        &json!({"text": "x", "submit": true, "wait_ms": 0}).to_string(),
    ));
    // An empty body, and a body that is not an object, are the handler's
    // to answer.
    assert_taken(call(&state, "POST", "/timers/1/cancel", ""));
    assert_taken(call(&state, "POST", "/processes/1/bytes", "[1, 2]"));
}

/// No route refuses a field it lists. Each listed field is sent with one
/// field no route takes after it; the refusal must name that one, so the
/// listed field passed and no handler runs (nothing is spawned or written).
#[test]
fn no_route_refuses_a_field_it_lists() {
    let (_dir, state) = state();
    for route in ROUTES {
        let url = route
            .path
            .replace("{id}", "999999")
            .replace("{project}", "999999")
            .replace("{name}", "nope")
            .replace("{rid}", "999999")
            .replace("{record_id}", "no-such-record")
            .replace("{ref}", "0")
            .replace("{source}", "nope");
        for field in route.fields {
            let field = field.trim_end_matches('?');
            let reply = if route.method == "GET" {
                call(&state, "GET", &format!("{url}?{field}=1&zz_unknown=1"), "")
            } else {
                let body = json!({ field: 1, "zz_unknown": 1 }).to_string();
                call(&state, "POST", &url, &body)
            };
            let message = reply.1["message"].as_str().unwrap_or_default().to_owned();
            assert_eq!(reply.0, 400, "{} {}: {}", route.method, route.path, reply.1);
            assert!(
                message.contains("unknown field `zz_unknown`"),
                "{} {} refused its own `{field}`: {message}",
                route.method,
                route.path
            );
        }
    }
}

/// One MCP tool: its name, the routes it calls (method, path), and the
/// arguments that never travel as a field.
type ToolRoute = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static [&'static str],
);

/// Which route(s) each MCP tool calls, and which of its arguments never
/// travel as a field: the parts of the route's path, and what the tool
/// handles itself (`all_projects` drops the project scope, `process_id`
/// picks the target row).
const TOOL_ROUTES: &[ToolRoute] = &[
    ("whoami", &[("GET", "/whoami")], &[]),
    ("list_processes", &[("GET", "/processes")], &[]),
    ("get_process_status", &[("GET", "/processes/{id}")], &["id"]),
    (
        "get_process_output",
        &[("GET", "/processes/{id}/output")],
        &["id"],
    ),
    (
        "get_input_journal",
        &[("GET", "/processes/{id}/input_journal")],
        &["id"],
    ),
    ("list_projects", &[("GET", "/projects")], &[]),
    ("get_project", &[("GET", "/projects/{project}")], &["id"]),
    ("list_agent_tools", &[("GET", "/agent_tools")], &[]),
    ("spawn_agent", &[("POST", "/agents")], &[]),
    (
        "propose_agent_tools",
        &[("POST", "/agent_tool_proposals")],
        &[],
    ),
    (
        "get_agent_tool_proposal",
        &[("GET", "/agent_tool_proposals/{name}")],
        &["id"],
    ),
    (
        "automation_validate",
        &[("POST", "/automations/validate")],
        &[],
    ),
    (
        "automation_dry_run",
        &[("POST", "/automations/dry_run")],
        &[],
    ),
    (
        "automation_propose",
        &[("POST", "/automation_proposals")],
        &[],
    ),
    (
        "get_automation_proposal",
        &[("GET", "/automation_proposals/{name}")],
        &["id"],
    ),
    (
        "get_agent_events",
        &[("GET", "/processes/{id}/agent_events")],
        &["id"],
    ),
    ("spawn_terminal", &[("POST", "/processes")], &[]),
    ("send_input", &[("POST", "/processes/{id}/input")], &["id"]),
    ("send_bytes", &[("POST", "/processes/{id}/bytes")], &["id"]),
    (
        "start_process",
        &[("POST", "/projects/{project}/processes/{name}/start")],
        &["project_id", "name"],
    ),
    (
        "stop_process",
        &[("POST", "/projects/{project}/processes/{name}/stop")],
        &["project_id", "name"],
    ),
    (
        "restart_process",
        &[("POST", "/projects/{project}/processes/{name}/restart")],
        &["project_id", "name"],
    ),
    (
        "close_terminal",
        &[("POST", "/processes/{id}/close")],
        &["id"],
    ),
    (
        "get_record_runs",
        &[("GET", "/records/{record_id}/runs")],
        &["record_id"],
    ),
    (
        "start_record",
        &[("POST", "/records/{record_id}/start")],
        &["record_id"],
    ),
    (
        "resume_agent",
        &[("POST", "/records/{record_id}/resume")],
        &["record_id"],
    ),
    (
        "set_session",
        &[("POST", "/processes/{id}/session")],
        &["process_id"],
    ),
    (
        "set_summary",
        &[("POST", "/processes/{id}/summary")],
        &["process_id"],
    ),
    (
        "remove_record",
        &[("POST", "/records/{record_id}/remove")],
        &["record_id"],
    ),
    ("reap_orphans", &[("POST", "/agents/reap")], &[]),
    ("timer_set", &[("POST", "/timers")], &[]),
    (
        "timer_fire_when_idle_any",
        &[("POST", "/timers/idle_any")],
        &[],
    ),
    (
        "timer_fire_when_idle_all",
        &[("POST", "/timers/idle_all")],
        &[],
    ),
    ("timer_list", &[("GET", "/timers")], &[]),
    (
        "timer_cancel",
        &[("POST", "/timers/{rid}/cancel")],
        &["timer_id"],
    ),
    (
        "timer_pause",
        &[("POST", "/timers/{rid}/pause")],
        &["timer_id"],
    ),
    (
        "timer_resume",
        &[("POST", "/timers/{rid}/resume")],
        &["timer_id"],
    ),
    (
        "scratchpad_write",
        &[("POST", "/scratchpads"), ("POST", "/scratchpads/{rid}")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_read",
        &[("GET", "/scratchpads/{rid}")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_list",
        &[("GET", "/scratchpads")],
        &["all_projects"],
    ),
    (
        "scratchpad_find",
        &[("GET", "/scratchpads/{rid}/find")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_tail",
        &[("GET", "/scratchpads/{rid}/tail")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_append",
        &[("POST", "/scratchpads/{rid}/append")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_append_section",
        &[("POST", "/scratchpads/{rid}/append_section")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_edit",
        &[("POST", "/scratchpads/{rid}/edit")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_rename",
        &[("POST", "/scratchpads/{rid}/rename")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_add_tags",
        &[("POST", "/scratchpads/{rid}/tags/add")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_remove_tags",
        &[("POST", "/scratchpads/{rid}/tags/remove")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_tags_list",
        &[("GET", "/scratchpads/tags")],
        &["all_projects"],
    ),
    (
        "scratchpad_clear",
        &[("POST", "/scratchpads/{rid}/clear")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_delete",
        &[("POST", "/scratchpads/{rid}/delete")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_archive",
        &[("POST", "/scratchpads/{rid}/archive")],
        &["scratchpad_id"],
    ),
    (
        "scratchpad_transfer",
        &[("POST", "/scratchpads/{rid}/transfer")],
        &["scratchpad_id"],
    ),
    ("todo_create", &[("POST", "/todos")], &[]),
    ("todo_list", &[("GET", "/todos")], &[]),
    ("todo_get", &[("GET", "/todos/{rid}")], &["todo_id"]),
    ("todo_update", &[("POST", "/todos/{rid}")], &["todo_id"]),
    (
        "todo_add_tag",
        &[("POST", "/todos/{rid}/tags/add")],
        &["todo_id"],
    ),
    (
        "todo_remove_tag",
        &[("POST", "/todos/{rid}/tags/remove")],
        &["todo_id"],
    ),
    (
        "todo_set_blockers",
        &[("POST", "/todos/{rid}/blockers/set")],
        &["todo_id"],
    ),
    (
        "todo_add_blocker",
        &[("POST", "/todos/{rid}/blockers/add")],
        &["todo_id"],
    ),
    (
        "todo_remove_blocker",
        &[("POST", "/todos/{rid}/blockers/remove")],
        &["todo_id"],
    ),
    (
        "todo_complete",
        &[("POST", "/todos/{rid}/complete")],
        &["todo_id"],
    ),
    ("todo_lock", &[("POST", "/todos/{rid}/lock")], &["todo_id"]),
    (
        "todo_unlock",
        &[("POST", "/todos/{rid}/unlock")],
        &["todo_id"],
    ),
    (
        "todo_comment_create",
        &[("POST", "/todos/{rid}/comments")],
        &["todo_id"],
    ),
    (
        "todo_comment_update",
        &[("POST", "/todo_comments/{rid}")],
        &["comment_id"],
    ),
    (
        "todo_comment_delete",
        &[("POST", "/todo_comments/{rid}/delete")],
        &["comment_id"],
    ),
    (
        "todo_comment_list",
        &[("GET", "/todos/{rid}/comments")],
        &["todo_id"],
    ),
    (
        "todo_transfer",
        &[("POST", "/todos/{rid}/transfer")],
        &["todo_id"],
    ),
    ("todo_tags_list", &[("GET", "/todos/tags")], &[]),
    (
        "todo_delete",
        &[("POST", "/todos/{rid}/delete")],
        &["todo_id"],
    ),
    ("list_broker_services", &[("GET", "/broker/services")], &[]),
    ("broker_call", &[("POST", "/broker/call")], &[]),
    (
        "broker_call_result",
        &[("GET", "/broker/calls/{name}")],
        &["id"],
    ),
    ("list_stack_jobs", &[("GET", "/stack/jobs")], &[]),
    ("run_stack_job", &[("POST", "/stack/jobs")], &[]),
    ("get_stack_job", &[("GET", "/stack/jobs/{name}")], &["id"]),
    (
        "get_stack_job_log",
        &[("GET", "/stack/jobs/{name}/log")],
        &["id"],
    ),
    (
        "get_stack_job_file",
        &[("GET", "/stack/jobs/{name}/file")],
        &["id"],
    ),
    (
        "cancel_stack_job",
        &[("POST", "/stack/jobs/{name}/cancel")],
        &["id"],
    ),
    ("step_report", &[("POST", "/automation/step_report")], &[]),
];

/// Route fields a tool leaves out on purpose because the route refuses
/// them from an agent token: offering them would only produce a 403.
const PERSON_ONLY_FIELDS: &[(&str, &[&str])] = &[
    // A job runs from the asking agent's own worktree; naming another
    // folder is the person's only.
    ("run_stack_job", &["path"]),
];

/// Each MCP tool's schema lists exactly the fields of the route(s) it
/// calls, plus its path parts and the arguments it handles itself. A tool
/// that offered a field its route refuses would fail every call that used
/// it; a route field no tool offers is out of an agent's reach. A new tool
/// must be added to the table above.
#[test]
fn every_mcp_tool_offers_exactly_the_fields_of_its_route() {
    let tools = chappa_ai_mcp::tools();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        let Some((_, routes, local)) = TOOL_ROUTES.iter().find(|(t, _, _)| *t == name) else {
            panic!("tool `{name}` is not in TOOL_ROUTES: name the route(s) it calls");
        };
        let offered: BTreeSet<&str> = tool["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .filter(|k| !local.contains(k))
            .collect();
        let mut takes = BTreeSet::new();
        for (method, path) in *routes {
            let route = ROUTES
                .iter()
                .find(|r| r.method == *method && r.path == *path)
                .unwrap_or_else(|| {
                    panic!("`{name}` maps to {method} {path}, which is not a route")
                });
            takes.extend(route.fields.iter().map(|f| f.trim_end_matches('?')));
        }
        if let Some((_, left_out)) = PERSON_ONLY_FIELDS.iter().find(|(t, _)| *t == name) {
            for field in *left_out {
                assert!(
                    takes.remove(field),
                    "`{name}` leaves out `{field}`, which its route does not take"
                );
            }
        }
        assert_eq!(
            offered, takes,
            "`{name}`: schema (left) vs route fields (right)"
        );
        for arg in *local {
            assert!(
                tool["inputSchema"]["properties"].get(*arg).is_some(),
                "`{name}` handles `{arg}` itself but its schema does not list it"
            );
        }
    }
    for (name, _, _) in TOOL_ROUTES {
        assert!(
            tools.iter().any(|t| t["name"] == *name),
            "TOOL_ROUTES names `{name}`, which is no longer a tool"
        );
    }
}
