//! Agent tools proposed by an agent, with the real security-key gate
//! (software authenticator) and the real control surface: a proposal stores
//! nothing and starts nothing, a save needs the key over exactly the page
//! that was read, and only the agent that made it learns what became of it.

use std::io::Read as _;
use std::path::PathBuf;
use std::sync::Arc;

use app_lib::agent_tools::{AgentTool, AgentToolsState, Runtime, ToolType};
use app_lib::boundary::Boundary;
use app_lib::caller::{AgentGrant, Caller};
use app_lib::control_http::{self, ControlState, ROUTES};
use app_lib::tool_proposals::{
    proposals, Proposer, Refusal, State, ToolProposals, MAX_BODY_BYTES, MAX_NOTE_BYTES,
    MAX_PER_AGENT, MAX_TOOLS, MAX_WAITING,
};
use app_lib::touch_gate::{Action, Requester, TouchGate, TOUCH_REQUIRED};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::{json, Value};
use stack_core::gate_store::GateStore;

fn gate(dir: &std::path::Path) -> Arc<TouchGate> {
    let auth: Arc<dyn Authenticator> = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let gate = Arc::new(
        TouchGate::new(
            Some(auth),
            test_roots(),
            GateStore::new(dir.join("gate")).app(),
        )
        .with_admin_policy(Box::new(|| false)),
    );
    gate.setup("test key", Attachment::Any).unwrap();
    gate
}

fn request(err: &str) -> Value {
    serde_json::from_str(
        err.strip_prefix(TOUCH_REQUIRED)
            .unwrap_or_else(|| panic!("not a key request: {err}")),
    )
    .unwrap()
}

fn touch(gate: &TouchGate, err: &str) {
    gate.approve(request(err)["id"].as_str().unwrap()).unwrap();
}

struct Fx {
    dir: tempfile::TempDir,
    tools: AgentToolsState,
    gate: Arc<TouchGate>,
    all: ToolProposals,
}

/// A registry with one saved tool (id 1), a gate, and no proposals.
fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let tools = AgentToolsState::with_path(dir.path().join("agent_tools.json"));
    let mut saved = AgentTool::template(ToolType::Custom);
    saved.name = "worker".into();
    saved.program = "agent".into();
    saved.args = vec!["--old".into()];
    tools.upsert(saved).unwrap();
    let gate = gate(dir.path());
    Fx {
        dir,
        tools,
        gate,
        all: ToolProposals::default(),
    }
}

fn agent(id: u32) -> Proposer {
    Proposer {
        process_id: Some(id),
        name: format!("agent {id}"),
    }
}

impl Fx {
    fn propose(&self, id: u32, tools: Value) -> String {
        self.all
            .propose(agent(id), tools.as_array().unwrap(), "please", &self.tools)
            .unwrap()
    }

    fn save(&self, id: &str, shown: &str) -> Result<Vec<u32>, String> {
        let approve = |a: &Action<'_>| {
            self.gate
                .require_signed(a, &Requester::Window, false)
                .map(|_| ())
        };
        self.all
            .save(id, shown, &self.tools, &approve)
            .map(|saved| saved.into_iter().map(|t| t.id).collect())
    }

    fn hash(&self, id: &str) -> String {
        self.all.review(id, &self.tools).unwrap().hash
    }
}

fn reviewer() -> Value {
    json!([{"name": "reviewer", "program": "claude", "tool_type": "claude",
            "instructions": "You review.\nNothing else.\n"}])
}

/// Without the key nothing is stored; with it, everything on the page is,
/// in one go, and the approval is used up.
#[test]
fn proposed_tools_are_saved_only_with_the_key_and_all_at_once() {
    let f = fx();
    let id = f.propose(
        7,
        json!([
            {"name": "reviewer", "program": "claude", "tool_type": "claude",
             "instructions": "You review.\nNothing else.\n"},
            {"id": 1, "args": ["--new"]},
        ]),
    );
    let before = f.tools.list();
    let shown = f.hash(&id);
    let err = f.save(&id, &shown).unwrap_err();
    let req = request(&err);
    assert_eq!(req["kind"], "agent-tool-proposal", "{req}");
    let said = req["description"].as_str().unwrap();
    assert!(said.contains("add \"reviewer\"") && said.contains("change \"worker\""));
    assert_eq!(f.tools.list(), before, "nothing is stored without the key");
    assert_eq!(f.all.state_for(&id, Some(7)), Some(State::Waiting));

    touch(&f.gate, &err);
    assert_eq!(f.save(&id, &shown).unwrap(), [2, 1]);
    let now = f.tools.list();
    assert_eq!(now.len(), 2);
    assert_eq!(now[0].args, ["--new"]);
    assert_eq!(now[1].instructions, "You review.\nNothing else.\n");
    assert!(matches!(
        f.all.state_for(&id, Some(7)),
        Some(State::Saved { tools }) if tools.len() == 2
    ));
    // Settled: gone from the list, and not to be saved twice.
    assert!(f.all.waiting().is_empty());
    assert!(f.save(&id, &shown).is_err());
}

/// The approval covers exactly the page that was read: an edit, a tool left
/// out, a newer proposal or a registry that changed each need it read again
/// and another touch.
#[test]
fn an_approval_covers_only_the_proposal_that_was_shown() {
    let f = fx();
    let id = f.propose(7, json!([{"id": 1, "args": ["--new"]}, reviewer()[0]]));
    let first = f.hash(&id);
    let err = f.save(&id, &first).unwrap_err();
    touch(&f.gate, &err);

    // Edited after the touch: the old page no longer saves, and the new one
    // is not what was approved.
    let page = f.all.review(&id, &f.tools).unwrap();
    let mut edited = page.items[1].tool.clone();
    edited.program = "claude-next".into();
    let page = f.all.edit(&id, 1, edited, &f.tools).unwrap();
    assert!(page.items[1].edited);
    assert_ne!(page.hash, first);
    let stale = f.save(&id, &first).unwrap_err();
    assert!(!stale.starts_with(TOUCH_REQUIRED), "{stale}");
    let err = f.save(&id, &page.hash).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    touch(&f.gate, &err);

    // So does leaving a tool out.
    let left_out = f.all.include(&id, 0, false, &f.tools).unwrap();
    assert_ne!(left_out.hash, page.hash);
    let err = f.save(&id, &left_out.hash).unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");

    // The saved tool it would change was changed meanwhile.
    let all_in = f.all.include(&id, 0, true, &f.tools).unwrap();
    assert_eq!(all_in.hash, page.hash);
    let mut other = f.tools.get(1).unwrap();
    other.args = vec!["--mine".into()];
    f.tools.upsert(other.clone()).unwrap();
    let stale = f.save(&id, &page.hash).unwrap_err();
    assert!(!stale.starts_with(TOUCH_REQUIRED), "{stale}");
    assert_eq!(f.tools.list(), [other]);

    // What is saved in the end is what the last page showed.
    f.all.include(&id, 0, false, &f.tools).unwrap();
    let last = f.hash(&id);
    let err = f.save(&id, &last).unwrap_err();
    touch(&f.gate, &err);
    f.save(&id, &last).unwrap();
    assert_eq!(f.tools.get(1).unwrap().args, ["--mine"]);
    assert_eq!(f.tools.get(2).unwrap().program, "claude-next");
    assert!(matches!(
        f.all.state_for(&id, Some(7)),
        Some(State::SavedWithEdits { tools }) if tools.len() == 1
    ));
}

/// The registry is read once more after the touch: what changed while the
/// person was at the key is not overwritten.
#[test]
fn a_registry_change_at_the_key_stops_the_save() {
    let f = fx();
    let id = f.propose(7, json!([{"id": 1, "args": ["--new"]}]));
    let shown = f.hash(&id);
    let during = |_: &Action<'_>| {
        let mut other = f.tools.get(1).unwrap();
        other.args = vec!["--mine".into()];
        f.tools.upsert(other).map(|_| ())
    };
    assert!(f.all.save(&id, &shown, &f.tools, &during).is_err());
    assert_eq!(f.tools.get(1).unwrap().args, ["--mine"]);
    assert_eq!(f.all.state_for(&id, Some(7)), Some(State::Waiting));
    // So does a newer proposal.
    let during = |_: &Action<'_>| {
        f.propose(7, json!([{"id": 1, "args": ["--other"]}]));
        Ok(())
    };
    let shown = f.hash(&id);
    assert!(f.all.save(&id, &shown, &f.tools, &during).is_err());
    assert_eq!(f.tools.get(1).unwrap().args, ["--mine"]);
}

/// What agents may pass is never part of a proposal, by the agent or by an
/// edit on the page; a setting the saved tool has stays only with its
/// program.
#[test]
fn a_proposal_never_sets_what_agents_may_pass() {
    let f = fx();
    let id = f.propose(
        7,
        json!([
            {"name": "a", "program": "p", "agent_args_any": true},
            {"id": 1, "agent_args_allowed": ["--x"]},
        ]),
    );
    let page = f.all.review(&id, &f.tools).unwrap();
    for item in &page.items {
        assert!(!item.tool.agent_args_widened());
        assert_eq!(item.left_to_do.len(), 1, "{:?}", item.left_to_do);
    }
    let mut edited = page.items[0].tool.clone();
    edited.agent_args_any = true;
    let page = f.all.edit(&id, 0, edited, &f.tools).unwrap();
    assert!(!page.items[0].tool.agent_args_widened());

    let mut widened = f.tools.get(1).unwrap();
    widened.agent_args_any = true;
    f.tools.upsert(widened).unwrap();
    let id = f.propose(7, json!([{"id": 1, "args": []}]));
    let kept = f.all.review(&id, &f.tools).unwrap();
    assert!(kept.items[0].tool.agent_args_any && kept.items[0].left_to_do.is_empty());
    let id = f.propose(7, json!([{"id": 1, "program": "other"}]));
    let page = f.all.review(&id, &f.tools).unwrap();
    assert!(!page.items[0].tool.agent_args_any);

    // The registry's own last check, past the page.
    let base = f.tools.get(1).unwrap();
    let mut wider = base.clone();
    wider.program = "other".into();
    let mut new = base.clone();
    new.id = 0;
    assert!(f.tools.save_reviewed(&[(Some(base), wider)]).is_err());
    assert!(f.tools.save_reviewed(&[(None, new)]).is_err());
}

#[test]
fn proposals_are_capped_and_a_newer_one_replaces_the_waiting_one() {
    let f = fx();
    let one = |n: usize| json!({"name": format!("t{n}"), "program": "p"});
    let many: Vec<Value> = (0..=MAX_TOOLS).map(one).collect();
    let bad = |tools: &[Value], reason: &str| {
        matches!(
            f.all.propose(agent(7), tools, reason, &f.tools),
            Err(Refusal::Bad(_))
        )
    };
    assert!(bad(&many, ""));
    assert!(bad(&[], ""));
    assert!(bad(&many[..1], &"x".repeat(MAX_NOTE_BYTES + 1)));
    assert!(bad(&[json!({"id": 1}), json!({"id": 1})], ""));
    // Instructions its program would never get.
    assert!(bad(
        &[json!({"name": "a", "program": "p", "instructions": "x"})],
        ""
    ));

    let first = f.propose(7, json!(many[..MAX_TOOLS]));
    let second = f.propose(7, json!([one(0)]));
    assert_eq!(f.all.state_for(&first, Some(7)), Some(State::Replaced));
    assert_eq!(f.all.waiting().len(), 1);
    for _ in 2..MAX_PER_AGENT {
        f.propose(7, json!([one(0)]));
    }
    assert!(matches!(
        f.all.propose(agent(7), &[one(0)], "", &f.tools),
        Err(Refusal::TooMany(_))
    ));
    assert_eq!(f.all.state_for(&second, Some(7)), Some(State::Replaced));

    for id in 0..MAX_WAITING as u32 - 1 {
        f.propose(100 + id, json!([one(0)]));
    }
    assert_eq!(f.all.waiting().len(), MAX_WAITING);
    assert!(matches!(
        f.all.propose(agent(999), &[one(0)], "", &f.tools),
        Err(Refusal::TooMany(_))
    ));
}

// ---- over the control surface -------------------------------------------------

fn caller(process_id: u32, contained: bool) -> Caller {
    let boundary = if contained {
        Boundary::Contained {
            tool: 1,
            runtime: Runtime::Contained {
                image: "img".into(),
                egress: Vec::new(),
                stack_host: None,
                tls_root: None,
                tty: true,
                worktree: Default::default(),
            },
            worktree: PathBuf::from("/work"),
        }
    } else {
        Boundary::Host
    };
    Caller::Agent(AgentGrant {
        process_id,
        project_id: None,
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary,
    })
}

fn call(
    state: &ControlState,
    caller: &Caller,
    method: &str,
    url: &str,
    body: &Value,
) -> (u16, Value) {
    let resp = control_http::dispatch_caller(state, caller, None, method, url, &body.to_string());
    let status = resp.status_code().0;
    let mut text = String::new();
    resp.into_reader().read_to_string(&mut text).unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn state(f: &Fx) -> ControlState {
    stack_core::gate_store::install_for_tests();
    let state = ControlState {
        agent_tools: f.tools.clone(),
        ..ControlState::default()
    };
    state
        .registry
        .set_agent_scratch(f.dir.path().join("scratch"));
    state
}

const PROPOSALS: &str = "/agent_tool_proposals";

#[test]
fn a_contained_agent_cannot_propose_agent_tools() {
    let f = fx();
    let state = state(&f);
    let body = json!({"tools": reviewer()});
    let (status, reply) = call(&state, &caller(201, true), "POST", PROPOSALS, &body);
    assert_eq!(status, 403, "{reply}");
    assert!(proposals()
        .waiting()
        .iter()
        .all(|w| w.process_id != Some(201)));
    let (status, _) = call(&state, &caller(202, false), "POST", PROPOSALS, &body);
    assert_eq!(status, 202);
}

/// A proposed tool is nowhere a spawn can find it: not while it waits, not
/// once declined; and no control route writes the registry.
#[test]
fn a_waiting_or_declined_tool_cannot_be_started() {
    let f = fx();
    let state = state(&f);
    let one = caller(211, false);
    let (_, reply) = call(
        &state,
        &one,
        "POST",
        PROPOSALS,
        &json!({"tools": reviewer()}),
    );
    let id = reply["id"].as_str().unwrap().to_owned();
    let nothing_starts = || {
        let (_, listed) = call(&state, &one, "GET", "/agent_tools", &Value::Null);
        assert!(!listed.to_string().contains("reviewer"), "{listed}");
        for tool in 2..6 {
            for who in [&one, &Caller::Person] {
                let (status, _) = call(
                    &state,
                    who,
                    "POST",
                    "/agents",
                    &json!({"agent_tool_id": tool}),
                );
                assert!((400..500).contains(&status), "{status}");
            }
        }
        assert_eq!(f.tools.list().len(), 1);
    };
    nothing_starts();
    proposals().decline(&id, " not now ").unwrap();
    nothing_starts();
    let (status, reply) = call(
        &state,
        &one,
        "GET",
        &format!("{PROPOSALS}/{id}"),
        &Value::Null,
    );
    assert_eq!(status, 200);
    assert_eq!(reply, json!({"state": "declined", "note": "not now"}));
    assert!(proposals().review(&id, &f.tools).is_err());

    for route in ROUTES.iter().filter(|r| r.path.contains("agent_tool")) {
        let write = route.method != "GET";
        assert!(
            !write || route.path == PROPOSALS,
            "{} {} writes agent tools",
            route.method,
            route.path
        );
    }
}

/// Only the agent that made a proposal reads its state: not another agent,
/// and not a program holding the person's token.
#[test]
fn a_proposals_state_is_read_by_the_agent_that_made_it_only() {
    let f = fx();
    let state = state(&f);
    let one = caller(221, false);
    let body = json!({"tools": reviewer(), "reason": "r"});
    let (_, reply) = call(&state, &one, "POST", PROPOSALS, &body);
    let url = format!("{PROPOSALS}/{}", reply["id"].as_str().unwrap());
    let read = |who: &Caller| call(&state, who, "GET", &url, &Value::Null);
    assert_eq!(read(&one), (200, json!({"state": "waiting"})));
    assert_eq!(read(&caller(222, false)).0, 404);
    assert_eq!(read(&Caller::Person).0, 404);

    // Not a tool, an unknown field, too large.
    for (bad, want) in [
        (json!({"tools": [{"name": "x"}]}), 400),
        (json!({"tools": reviewer(), "save": true}), 400),
        (
            json!({"tools": reviewer(), "reason": "x".repeat(MAX_BODY_BYTES)}),
            413,
        ),
    ] {
        assert_eq!(call(&state, &one, "POST", PROPOSALS, &bad).0, want);
    }
}
