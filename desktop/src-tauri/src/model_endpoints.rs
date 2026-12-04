//! Model servers on the person's network that a contained agent tool may
//! reach (the rules are in `contain::models`).
//!
//! The list is per tool, kept in the app's private gate storage, and counts
//! only while the person's signed grant covers exactly that tool's stored
//! list: a list written into the store by hand, or left behind for another
//! tool, opens nothing. Every change (adding, changing, removing) asks for
//! the person's key, because each entry is a hole into the person's own
//! network, limited to one address and port.

use contain::models::{self, ModelEndpoint};
use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use stack_core::gate_store::{GateProject, Scope};

use crate::touch_gate::Action;

/// The record one tool's list is kept in.
pub fn record(tool_id: u32) -> String {
    format!("model-endpoints-{tool_id}")
}

/// What one tool's grant is for.
pub fn target(tool_id: u32) -> String {
    format!("agent-tool-{tool_id}")
}

/// The hash the person's grant for a tool's list is over.
pub fn list_hash(tool_id: u32, list: &[ModelEndpoint]) -> String {
    crate::touch_gate::content_hash(&("model-endpoints", tool_id, list))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stored {
    endpoints: Vec<ModelEndpoint>,
}

/// The tool's list as stored (unreadable = none).
pub fn stored(store: &GateProject, tool_id: u32) -> Vec<ModelEndpoint> {
    store
        .read::<Stored>(Scope::Project, &record(tool_id))
        .ok()
        .flatten()
        .map(|s| s.endpoints)
        .unwrap_or_default()
}

/// The list that counts for `tool_id`: the stored one when it is a usable
/// list and the person's grant covers exactly it, else none.
pub fn effective(
    tool_id: u32,
    stored: &[ModelEndpoint],
    granted: &dyn Fn(ActionKind, &str, &str) -> bool,
) -> Vec<ModelEndpoint> {
    if stored.is_empty()
        || models::list_refusal(stored).is_some()
        || !granted(
            ActionKind::ModelEndpoints,
            &target(tool_id),
            &list_hash(tool_id, stored),
        )
    {
        return Vec::new();
    }
    stored.to_vec()
}

/// One model server as the person asks for it.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Asked {
    pub name: String,
    pub host: String,
    pub port: u16,
}

/// What the person's key is asked to approve, in words: the tool by its
/// name (never its number), each endpoint's name inside, its exact address
/// and port, and what it opens.
pub fn describe(tool_name: &str, list: &[ModelEndpoint]) -> String {
    let tool = format!(
        "The agent tool \"{}\"",
        crate::touch_gate::prompt_part(tool_name)
    );
    if list.is_empty() {
        return format!("{tool} reaches no model server on your network");
    }
    let each: Vec<String> = list
        .iter()
        .map(|m| {
            format!(
                "{} \u{2192} {} ({} address)",
                m.alias(),
                m.target(),
                m.class.word()
            )
        })
        .collect();
    format!(
        "{tool} may reach {}. Each is a way into your network from inside its containers, \
         limited to that one address and port.",
        each.join(", ")
    )
}

/// Change a tool's list: each entry checked (a name resolved now, its class
/// decided), then the person's key over exactly the result, then the record.
/// An empty list removes every endpoint (with the key too).
pub fn set(
    store: &GateProject,
    require: &dyn Fn(&Action<'_>) -> Result<(), String>,
    resolve: &models::Resolver,
    tool_id: u32,
    tool_name: &str,
    asked: Vec<Asked>,
) -> Result<Vec<ModelEndpoint>, String> {
    let mut list: Vec<ModelEndpoint> = Vec::new();
    for a in asked {
        let name = a.name.trim().to_ascii_lowercase();
        let host = a.host.trim().to_owned();
        if name.is_empty() && host.is_empty() {
            continue;
        }
        list.push(models::approve(&name, &host, a.port, resolve)?);
    }
    if let Some(why) = models::list_refusal(&list) {
        return Err(why);
    }
    require(&Action {
        kind: ActionKind::ModelEndpoints,
        target: &target(tool_id),
        content_hash: &list_hash(tool_id, &list),
        description: &describe(tool_name, &list),
    })?;
    store
        .write(
            Scope::Project,
            &record(tool_id),
            &Stored {
                endpoints: list.clone(),
            },
        )
        .map_err(|e| e.to_string())?;
    Ok(list)
}

// ---- IPC -------------------------------------------------------------------

/// Settings: a tool's list as stored and whether it counts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointsDto {
    pub endpoints: Vec<ModelEndpoint>,
    /// The stored list is covered by the person's grant.
    pub approved: bool,
}

fn app_store() -> Result<GateProject, String> {
    stack_core::gate_store::GateStore::installed()
        .map(|s| s.app())
        .map_err(|e| e.to_string())
}

/// The list that counts for `tool_id` now (none when nothing can be read).
pub fn installed(tool_id: u32) -> Vec<ModelEndpoint> {
    app_store()
        .map(|s| effective(tool_id, &stored(&s, tool_id), &crate::touch_gate::granted))
        .unwrap_or_default()
}

fn dto(tool_id: u32) -> Result<EndpointsDto, String> {
    let store = app_store()?;
    let endpoints = stored(&store, tool_id);
    let approved = endpoints.is_empty()
        || !effective(tool_id, &endpoints, &crate::touch_gate::granted).is_empty();
    Ok(EndpointsDto {
        endpoints,
        approved,
    })
}

#[tauri::command]
pub fn model_endpoints(tool_id: u32) -> Result<EndpointsDto, String> {
    dto(tool_id)
}

#[tauri::command]
pub async fn set_model_endpoints(
    window: tauri::Window,
    tools: tauri::State<'_, crate::agent_tools::AgentToolsState>,
    tool_id: u32,
    endpoints: Vec<Asked>,
) -> Result<EndpointsDto, String> {
    crate::sources::main_window_only(&window)?;
    let tool_name = tools
        .get(tool_id)
        .ok_or_else(|| format!("there is no agent tool {tool_id}"))?
        .name;
    // A name is resolved here: off the window's thread.
    tauri::async_runtime::spawn_blocking(move || {
        let store = app_store()?;
        set(
            &store,
            &crate::touch_gate::require,
            &contain::host::system_resolver(),
            tool_id,
            &tool_name,
            endpoints,
        )?;
        dto(tool_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use contain::models::AddrClass;

    fn ep(name: &str) -> ModelEndpoint {
        ModelEndpoint {
            name: name.into(),
            host: "10.20.0.5".into(),
            port: 4000,
            class: AddrClass::Private,
        }
    }

    /// A tool's list counts only with the person's grant over exactly that
    /// list for exactly that tool: none, another list's, another tool's
    /// grant opens nothing, and neither does a list that would be refused.
    #[test]
    fn a_stored_model_server_list_counts_only_with_the_persons_grant_for_that_tool() {
        let list = vec![ep("models")];
        let none = |_: ActionKind, _: &str, _: &str| false;
        assert!(effective(4, &list, &none).is_empty());
        let for_tool = |tool: u32, l: Vec<ModelEndpoint>| {
            move |k: ActionKind, t: &str, h: &str| {
                k == ActionKind::ModelEndpoints && t == target(tool) && h == list_hash(tool, &l)
            }
        };
        assert!(effective(4, &list, &for_tool(4, vec![ep("other")])).is_empty());
        assert!(effective(4, &list, &for_tool(5, list.clone())).is_empty());
        // Both the grant's target and its hash name the tool: a grant for
        // the same list of another tool matches on neither.
        assert_ne!(target(4), target(5));
        assert_ne!(list_hash(4, &list), list_hash(5, &list));
        let mut wider = ep("models");
        wider.port = 4001;
        assert!(effective(4, &[wider], &for_tool(4, list.clone())).is_empty());
        // Negative control: the right grant.
        assert_eq!(effective(4, &list, &for_tool(4, list.clone())), list);
        // A refused list never counts, even with a grant over it.
        let mut bad = ep("models");
        bad.host = "localhost".into();
        assert!(effective(4, &[bad.clone()], &for_tool(4, vec![bad])).is_empty());
        // The prompt names the alias, the exact address and port, and what
        // it opens.
        let d = describe("Local models", &list);
        assert!(
            d.contains("models.chappa") && d.contains("10.20.0.5:4000"),
            "{d}"
        );
        assert!(d.contains("way into your network"), "{d}");
        // The tool by its name, never its number.
        assert!(
            d.starts_with("The agent tool \"Local models\" may reach"),
            "{d}"
        );
    }
}
