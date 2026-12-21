//! The tool groups the person can switch off for agents (Settings ▸ MCP).
//!
//! One table for both sides. The app refuses the routes of a group that is
//! off, so what counts is decided there; the server only leaves the group's
//! tools out of its listing, so an agent does not see what would be
//! refused.

/// The header the MCP server sends with every request. A session outside
/// the app presents the person's token, as the person's own scripts do;
/// this is what tells the two apart, so a group that is off is off for the
/// session and the scripts keep working.
pub const CLIENT_HEADER: &str = "X-Chappa-Client";
/// [`CLIENT_HEADER`]'s value from this server.
pub const CLIENT_MCP: &str = "mcp";

/// Some of the tools, and the routes they are served by.
#[derive(Debug, PartialEq, Eq)]
pub struct Group {
    /// Its name in the settings.
    pub id: &'static str,
    pub label: &'static str,
    /// Cannot be switched off.
    pub always: bool,
    /// What the names of its tools hold (empty for the first group, which
    /// has every tool no other group has).
    tools: &'static [&'static str],
    /// How the paths of its routes start (likewise).
    paths: &'static [&'static str],
}

/// Every group, the one that is always on first.
pub const GROUPS: [Group; 6] = [
    Group {
        id: "core",
        label: "Processes and agents",
        always: true,
        tools: &[],
        paths: &[],
    },
    Group {
        id: "scratchpads",
        label: "Scratchpads",
        always: false,
        tools: &["scratchpad_"],
        paths: &["/scratchpads"],
    },
    Group {
        id: "todos",
        label: "Todos",
        always: false,
        tools: &["todo_"],
        paths: &["/todos", "/todo_comments"],
    },
    Group {
        id: "timers",
        label: "Timers",
        always: false,
        tools: &["timer_"],
        paths: &["/timers"],
    },
    Group {
        id: "broker",
        label: "Credential broker",
        always: false,
        tools: &["broker_"],
        paths: &["/broker"],
    },
    Group {
        id: "jobs",
        label: "Stack jobs",
        always: false,
        tools: &["stack_job"],
        paths: &["/stack/jobs"],
    },
];

/// The group of tool `name`.
pub fn of_tool(name: &str) -> &'static Group {
    GROUPS
        .iter()
        .find(|g| g.tools.iter().any(|t| name.contains(t)))
        .unwrap_or(&GROUPS[0])
}

/// The group of the route at `path` (a pattern or a concrete path, without
/// a query).
pub fn of_path(path: &str) -> &'static Group {
    GROUPS
        .iter()
        .find(|g| {
            g.paths.iter().any(|p| {
                path.strip_prefix(p)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
        })
        .unwrap_or(&GROUPS[0])
}

/// The groups `off` names that can be off: an unknown name and the group
/// that is always on count for nothing.
pub fn switched_off(off: &[String]) -> Vec<&'static Group> {
    GROUPS
        .iter()
        .filter(|g| !g.always && off.iter().any(|o| o == g.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_and_the_routes_that_serve_it_are_in_the_same_group() {
        for (tool, path, id) in [
            ("scratchpad_write", "/scratchpads", "scratchpads"),
            ("scratchpad_read", "/scratchpads/{rid}", "scratchpads"),
            ("todo_create", "/todos", "todos"),
            (
                "todo_comment_delete",
                "/todo_comments/{rid}/delete",
                "todos",
            ),
            ("timer_set", "/timers", "timers"),
            ("timer_cancel", "/timers/{rid}/cancel", "timers"),
            ("list_broker_services", "/broker/services", "broker"),
            ("broker_call", "/broker/call", "broker"),
            ("list_stack_jobs", "/stack/jobs", "jobs"),
            ("cancel_stack_job", "/stack/jobs/{name}/cancel", "jobs"),
            ("spawn_agent", "/agents", "core"),
            ("propose_agent_tools", "/agent_tool_proposals", "core"),
            ("whoami", "/whoami", "core"),
        ] {
            assert_eq!(of_tool(tool).id, id, "{tool}");
            assert_eq!(of_path(path).id, id, "{path}");
        }
        assert_eq!(of_path("/timersx").id, "core");
        // Every group has a tool, and only the first cannot be off.
        for g in &GROUPS {
            assert!(
                crate::tools()
                    .iter()
                    .any(|t| t["name"].as_str().is_some_and(|n| of_tool(n) == g)),
                "{}",
                g.id
            );
        }
        let all: Vec<String> = GROUPS.iter().map(|g| g.id.to_owned()).collect();
        let off: Vec<&str> = switched_off(&all).iter().map(|g| g.id).collect();
        assert_eq!(off, ["scratchpads", "todos", "timers", "broker", "jobs"]);
        assert!(switched_off(&["nonsense".to_owned()]).is_empty());
    }
}
