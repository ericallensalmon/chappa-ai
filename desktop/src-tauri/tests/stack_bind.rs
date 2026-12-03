//! `POST /stack/bind` over the real control surface: who may record a
//! slot's work item. The person may in any project; an agent only in its
//! own project, whichever way the call names the project. A call that
//! passes those checks goes on to the project's stack runners (none run
//! here, so it ends at "no stack runner"); a refused one never gets there.

use std::io::Write;
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

use app_lib::caller::AgentGrant;
use app_lib::control_http::{self, ControlState};
use app_lib::projects::Projects;
use app_lib::registry::Registry;
use project_model::projects::ProjectStore;
use serde_json::{json, Value};

const PERSON: &str = "the-persons-token-for-stack-bind-tests";

struct Stage {
    _dir: tempfile::TempDir,
    addr: String,
    registry: Registry,
    mine: u32,
    other: u32,
    other_root: PathBuf,
}

fn stage() -> Stage {
    let dir = tempfile::tempdir().unwrap();
    let mine_root = dir.path().join("mine");
    let other_root = dir.path().join("other");
    std::fs::create_dir_all(mine_root.join("deep")).unwrap();
    std::fs::create_dir_all(&other_root).unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let mine = store.add(mine_root, "mine".into(), None).unwrap().id;
    let other = store
        .add(other_root.clone(), "other".into(), None)
        .unwrap()
        .id;
    let registry = Registry::default();
    let state = ControlState {
        registry: registry.clone(),
        projects: Projects::with_store(store),
        ..ControlState::default()
    };
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let addr = server.server_addr().to_string();
    std::thread::spawn(move || control_http::serve(server, state, PERSON.to_owned()));
    Stage {
        _dir: dir,
        addr,
        registry,
        mine,
        other,
        other_root,
    }
}

impl Stage {
    /// An agent token for a row of `project` (none: a row with no project).
    fn agent(&self, process_id: u32, project: Option<u32>) -> String {
        self.registry
            .tokens()
            .mint(AgentGrant {
                process_id,
                project_id: project,
                parent_process_id: None,
                tool: Some(1),
                created_ms: 0,
                boundary: Default::default(),
            })
            .unwrap()
    }

    fn bind(&self, token: &str, actor: Option<&str>, body: Value) -> (u16, Value) {
        let body = body.to_string();
        let mut stream = TcpStream::connect(&self.addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let actor = actor
            .map(|a| format!("X-Chappa-Actor: {a}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "POST /stack/bind HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n{actor}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).unwrap();
        let reply = chappa_ai_mcp::http::read_control_reply(&mut stream).expect("reply");
        (
            reply.status,
            serde_json::from_slice(&reply.body).unwrap_or(Value::Null),
        )
    }
}

/// What a call that passed every check answers here: no runner to ask.
fn reached_the_runners(reply: &(u16, Value)) -> bool {
    reply.0 == 404
        && reply.1["error"]
            .as_str()
            .is_some_and(|e| e.contains("no stack runner"))
}

#[test]
fn an_agent_token_cannot_bind_a_work_item_in_another_project() {
    let s = stage();
    let token = s.agent(41, Some(s.mine));
    // By id, by a folder in the other project, and with a header that
    // claims to be the person: refused before any runner is asked.
    for body in [
        json!({"slot": 0, "item": "ABC-1", "project": s.other}),
        json!({"slot": 0, "item": "ABC-1", "path": s.other_root.display().to_string()}),
    ] {
        let reply = s.bind(&token, Some("human:someone"), body);
        assert_eq!(reply.0, 403, "{}", reply.1);
        assert!(
            reply.1["error"].as_str().unwrap().contains("own project"),
            "{}",
            reply.1
        );
    }
    // A row with no project binds nowhere, not even where it names.
    let projectless = s.agent(42, None);
    let reply = s.bind(
        &projectless,
        None,
        json!({"slot": 0, "item": "ABC-1", "project": s.mine}),
    );
    assert_eq!(reply.0, 403, "{}", reply.1);
    // The same agent in its own project, named or not, gets past the check.
    assert!(reached_the_runners(&s.bind(
        &token,
        None,
        json!({"slot": 0, "item": "ABC-1"})
    )));
    assert!(reached_the_runners(&s.bind(
        &token,
        None,
        json!({"slot": 0, "item": "ABC-1", "project": s.mine})
    )));
    // The person binds in either project.
    for project in [s.mine, s.other] {
        let reply = s.bind(
            PERSON,
            None,
            json!({"slot": 0, "item": "ABC-1", "project": project}),
        );
        assert!(reached_the_runners(&reply), "{} {}", reply.0, reply.1);
    }
}

#[test]
fn a_stack_bind_call_names_its_project_and_item() {
    let s = stage();
    let reply = s.bind(PERSON, None, json!({"slot": 0, "item": "ABC-1"}));
    assert_eq!(reply.0, 400, "the person names the project: {}", reply.1);
    let reply = s.bind(
        PERSON,
        None,
        json!({"slot": 0, "item": "  ", "project": s.mine}),
    );
    assert_eq!(reply.0, 400, "{}", reply.1);
    let reply = s.bind(
        PERSON,
        None,
        json!({"slot": 0, "item": "ABC-1", "path": std::env::temp_dir().join("nowhere-at-all").display().to_string()}),
    );
    assert_eq!(reply.0, 404, "{}", reply.1);
}
