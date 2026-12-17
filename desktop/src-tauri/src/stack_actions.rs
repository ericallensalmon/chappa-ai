//! `POST /stack/actions`: run a custom action of a project's stack (one the
//! stack definition declares under `actions:`), as its button on the
//! Environment runs it.
//!
//! The person's token may run any of them. An agent may ask only in its own
//! project, and only for an action whose definition says `agents: true`;
//! the stack runner refuses every other one. An agent's run then waits for
//! the person's approval like the other calls the security-key gate holds:
//! the call answers 202 with what it waits for, and goes through once the
//! person approved it and the agent asks again.
//!
//! Parameter values are the action's own choices, sent by parameter name;
//! the app checks them against the inputs the action declares, the runner
//! checks them again against the definition, and a value off the list is
//! refused. Nothing is typed into the command.

use serde_json::{json, Map, Value};

use crate::caller::Caller;
use crate::sources::CallActor;

/// The route.
pub const PATH: &str = "/stack/actions";

/// The prefix of a custom action's id.
const ID_PREFIX: &str = "action:";
/// The prefix of the input that carries a parameter's value.
const INPUT_PREFIX: &str = "param:";

/// A refusal: status and message.
pub type Refusal = (u16, String);

/// Who the runner records for this call, or why the caller may not run
/// stack actions in `project_id`: an agent only in its own project.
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
                        "forbidden: an agent asks for stack actions only in its own project, and project {project_id} is not this agent's"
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

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn offers(list: &Value, id: &str) -> bool {
    list.as_array().is_some_and(|a| {
        a.iter()
            .any(|x| x["kind"] == "endpoint" && x["id"].as_str() == Some(id))
    })
}

/// Where the Environment `payload` draws custom action `name` (of the
/// stack, or of `component`): the target key and the action id, exactly as
/// its button runs it. A component's action is on its row, or for a
/// script that reports several rows drawn once as
/// `<component>:action:<name>` with the stack's actions or on a group.
pub fn locate(
    payload: &Value,
    component: Option<&str>,
    name: &str,
) -> Option<(Option<String>, String)> {
    if !valid_name(name) || component.is_some_and(|c| !valid_name(c)) {
        return None;
    }
    let id = format!("{ID_PREFIX}{name}");
    let Some(c) = component else {
        return offers(&payload["actions"], &id).then_some((None, id));
    };
    let on_row = payload["components"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|r| r["id"].as_str() == Some(c) && offers(&r["actions"], &id))
    });
    if on_row {
        return Some((Some(c.to_owned()), id));
    }
    let once = format!("{c}:{id}");
    if offers(&payload["actions"], &once) {
        return Some((None, once));
    }
    payload["groups"].as_array().and_then(|groups| {
        groups.iter().find_map(|g| {
            let gid = g["id"].as_str()?;
            offers(&g["actions"], &once).then(|| (Some(gid.to_owned()), once.clone()))
        })
    })
}

/// The call's parameter values as the action's input values: each
/// `{parameter: choice}` under the input that carries it. Anything but
/// text values is refused here; whether each is one of its choices is
/// checked against the action's inputs next, and by the runner.
pub fn input_values(values: Option<&Value>) -> Result<Option<Value>, String> {
    let Some(values) = values.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(obj) = values.as_object() else {
        return Err("`values` must be an object of parameter names and choices".into());
    };
    let mut out = Map::new();
    for (k, v) in obj {
        if !valid_name(k) {
            return Err(format!("`{k}` is not a parameter name"));
        }
        let Some(s) = v.as_str() else {
            return Err(format!(
                "the value for `{k}` must be one of its choices, as text"
            ));
        };
        out.insert(format!("{INPUT_PREFIX}{k}"), Value::String(s.to_owned()));
    }
    Ok(Some(Value::Object(out)))
}

/// The answer for a call that waits for the person's approval: what the
/// gate shows them (its pending entry), and to ask again once approved.
pub fn waiting_answer(pending: &str) -> Value {
    let detail: Value = serde_json::from_str(pending).unwrap_or(Value::Null);
    json!({
        "status": "waiting-for-approval",
        "message": "the person must approve this run with their security key; ask again once they have",
        "pending": detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> Value {
        json!({
            "actions": [
                { "kind": "endpoint", "id": "action:pull" },
                { "kind": "endpoint", "id": "db:action:reseed" },
                { "kind": "endpoint", "id": "up" },
            ],
            "groups": [{ "id": "web", "actions": [{ "kind": "endpoint", "id": "fe:action:clear" }] }],
            "components": [
                { "id": "api", "actions": [{ "kind": "endpoint", "id": "action:reindex" }] },
            ],
        })
    }

    #[test]
    fn a_custom_action_is_found_where_its_button_is_drawn() {
        let p = payload();
        assert_eq!(locate(&p, None, "pull"), Some((None, "action:pull".into())));
        assert_eq!(
            locate(&p, Some("api"), "reindex"),
            Some((Some("api".into()), "action:reindex".into()))
        );
        assert_eq!(
            locate(&p, Some("db"), "reseed"),
            Some((None, "db:action:reseed".into()))
        );
        assert_eq!(
            locate(&p, Some("fe"), "clear"),
            Some((Some("web".into()), "fe:action:clear".into()))
        );
        // A stack verb, an unknown action, or a name that is not one: none.
        assert_eq!(locate(&p, None, "up"), None);
        assert_eq!(locate(&p, None, "nope"), None);
        assert_eq!(locate(&p, Some("api"), "pull"), None);
        assert_eq!(locate(&p, None, "pull extra"), None);
    }

    #[test]
    fn parameter_values_are_text_choices_by_parameter_name() {
        assert_eq!(
            input_values(Some(&json!({ "env": "qa" }))).unwrap(),
            Some(json!({ "param:env": "qa" }))
        );
        assert!(input_values(Some(&json!({ "env": 3 }))).is_err());
        assert!(input_values(Some(&json!({ "env": ["qa"] }))).is_err());
        assert!(input_values(Some(&json!({ "a b": "qa" }))).is_err());
        assert!(input_values(Some(&json!(["qa"]))).is_err());
        assert_eq!(input_values(None).unwrap(), None);
    }
}
