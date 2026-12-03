//! `POST /stack/bind`: record which work item a slot of a project's stack
//! works on, without bringing anything up (the stack runner's `bind`).
//!
//! What `chappa-stack bind` and an agent's own scripts call. The binding is
//! a statement of what the caller works on, not a gate, so an agent may make
//! it, but only in its own project: an agent token whose row has no project,
//! or works in another one, is refused here before any stack runner is
//! asked. The person's token may bind in any project. The runner then
//! records the binding with the actor this module names (the person by OS
//! user, an agent by its row), and refuses an unknown item, an item without
//! the stack's repos, or a running change of the instance.
//!
//! The call goes to the stack runners the app launched for that project (a
//! runner attached by hand belongs to no project and is never asked), the
//! one serving the named slot answering; the others refuse it as another
//! slot's.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::caller::Caller;
use crate::sources::{CallActor, SourceInfo};

/// The route.
pub const PATH: &str = "/stack/bind";
/// The runner's action id.
pub const ACTION_ID: &str = "bind";
/// What a runner serving another slot of the stack refuses with.
pub const OTHER_SLOT_KIND: &str = "other-slot";
/// A stack runner's manifest id prefix (`stack:<name>`).
const STACK_SOURCE_PREFIX: &str = "stack:";

/// A refusal: status and message.
pub type Refusal = (u16, String);

/// The project the call is about: `project` when given, else the stored
/// project whose folder holds `path` (the innermost one), else the agent's
/// own project.
pub fn resolve_project(
    projects: &[(u32, PathBuf)],
    project: Option<u32>,
    path: Option<&Path>,
    caller: &Caller,
) -> Result<u32, Refusal> {
    if let Some(id) = project {
        return if projects.iter().any(|(p, _)| *p == id) {
            Ok(id)
        } else {
            Err((404, format!("no project {id}")))
        };
    }
    if let Some(path) = path {
        let wanted = canonical(path);
        return projects
            .iter()
            .filter(|(_, root)| wanted.starts_with(canonical(root)))
            .max_by_key(|(_, root)| canonical(root).components().count())
            .map(|(id, _)| *id)
            .ok_or_else(|| {
                (
                    404,
                    format!("{} is in no project of the app", path.display()),
                )
            });
    }
    match caller.grant().and_then(|g| g.project_id) {
        Some(id) => Ok(id),
        None => Err((
            400,
            "name the project: `project` (its id) or `path` (a folder in it)".to_owned(),
        )),
    }
}

/// Who the runner records for this call, or why the caller may not bind in
/// `project_id`: an agent only in its own project. `row_name` names the
/// agent's row when the registry knows it.
pub fn authorize(
    caller: &Caller,
    project_id: u32,
    row_name: Option<String>,
) -> Result<CallActor, Refusal> {
    match caller {
        Caller::Person => Ok(CallActor::human()),
        Caller::Agent(grant) => {
            if grant.project_id != Some(project_id) {
                return Err((
                    403,
                    format!(
                        "forbidden: an agent binds work items only in its own project, and project {project_id} is not this agent's"
                    ),
                ));
            }
            let pid = grant.process_id;
            Ok(CallActor::Agent(match row_name {
                Some(name) if !name.trim().is_empty() => format!("{pid} ({})", name.trim()),
                _ => pid.to_string(),
            }))
        }
    }
}

/// The stack runners launched for the project at `project_path` (of stack
/// `stack` when named), by registry id.
pub fn runners_of(infos: &[SourceInfo], project_path: &Path, stack: Option<&str>) -> Vec<String> {
    let wanted = canonical(project_path);
    infos
        .iter()
        .filter(|i| {
            i.project_path
                .as_deref()
                .is_some_and(|p| canonical(p) == wanted)
        })
        .filter(|i| match i.manifest_id.strip_prefix(STACK_SOURCE_PREFIX) {
            None => false,
            Some(name) => stack.is_none_or(|s| s == name),
        })
        .map(|i| i.id.clone())
        .collect()
}

/// The runner's actions call for binding `slot` to `item`.
pub fn action_body(slot: u32, item: &str) -> Value {
    json!({
        "id": ACTION_ID,
        "target": { "view": "work", "key": item },
        "params": { "slot": slot },
        "confirmed": true,
    })
}

/// Whether a runner's reply says it serves another slot.
pub fn is_other_slot(status: u16, body: &Value) -> bool {
    status == 409 && body["kind"].as_str() == Some(OTHER_SLOT_KIND)
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caller::AgentGrant;

    fn agent(project: Option<u32>) -> Caller {
        Caller::Agent(AgentGrant {
            process_id: 7,
            project_id: project,
            parent_process_id: None,
            tool: Some(1),
            created_ms: 0,
            boundary: Default::default(),
        })
    }

    /// An agent binds only in its own project; one without a project binds
    /// nowhere. The person binds anywhere.
    #[test]
    fn an_agent_may_bind_only_in_its_own_project() {
        assert_eq!(
            authorize(&agent(Some(2)), 3, None).unwrap_err().0,
            403,
            "another project"
        );
        assert_eq!(authorize(&agent(None), 3, None).unwrap_err().0, 403);
        assert_eq!(
            authorize(&agent(Some(3)), 3, Some("worker".into())).unwrap(),
            CallActor::Agent("7 (worker)".into())
        );
        assert!(matches!(
            authorize(&Caller::Person, 3, None).unwrap(),
            CallActor::Human(_)
        ));
    }

    #[test]
    fn the_project_is_the_id_the_innermost_folder_or_the_agents_own() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(inner.join("deep")).unwrap();
        let projects = vec![(1, outer.clone()), (2, inner.clone())];
        assert_eq!(
            resolve_project(&projects, None, Some(&inner.join("deep")), &Caller::Person),
            Ok(2)
        );
        assert_eq!(
            resolve_project(&projects, None, Some(&outer), &Caller::Person),
            Ok(1)
        );
        assert_eq!(
            resolve_project(&projects, None, Some(dir.path()), &Caller::Person)
                .unwrap_err()
                .0,
            404
        );
        assert_eq!(
            resolve_project(&projects, Some(9), None, &Caller::Person)
                .unwrap_err()
                .0,
            404
        );
        assert_eq!(
            resolve_project(&projects, None, None, &agent(Some(2))),
            Ok(2)
        );
        assert_eq!(
            resolve_project(&projects, None, None, &Caller::Person)
                .unwrap_err()
                .0,
            400
        );
    }

    #[test]
    fn only_the_projects_launched_stack_runners_are_asked() {
        let dir = tempfile::tempdir().unwrap();
        let info = |id: &str, manifest: &str, path: Option<&Path>| SourceInfo {
            id: id.into(),
            manifest_id: manifest.into(),
            label: String::new(),
            key: String::new(),
            project_id: None,
            project_path: path.map(Path::to_path_buf),
            command: None,
            term_id: None,
            link_hosts: Vec::new(),
        };
        let here = dir.path().join("p");
        let there = dir.path().join("q");
        let infos = vec![
            info("a", "stack:app", Some(&here)),
            info("b", "stack:other", Some(&here)),
            info("c", "tracker", Some(&here)),
            info("d", "stack:app", Some(&there)),
            info("e", "stack:app", None),
        ];
        assert_eq!(runners_of(&infos, &here, None), vec!["a", "b"]);
        assert_eq!(runners_of(&infos, &here, Some("app")), vec!["a"]);
        assert!(runners_of(&infos, &dir.path().join("r"), None).is_empty());
    }
}
