//! The endpoints behind a contained agent's TCP link (the transport where
//! the containers run in a VM): loopback servers that, like the Unix
//! sockets on Linux, take only their own agent's token, and the broker one
//! only the broker's routes. Runs on every OS.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use app_lib::caller::AgentGrant;
use app_lib::contained::{serve_loopback, SocketScope};
use app_lib::control_http::ControlState;
use serde_json::Value;

fn ask(addr: SocketAddr, path: &str, token: Option<&str>) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    let status = out
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = out.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body)
}

#[test]
fn an_agents_loopback_endpoint_takes_only_that_agents_token() {
    let state = ControlState::default();
    let mint = |id| {
        state
            .registry
            .tokens()
            .mint(AgentGrant {
                process_id: id,
                project_id: Some(1),
                parent_process_id: None,
                tool: Some(1),
                created_ms: 0,
                boundary: app_lib::boundary::Boundary::Contained {
                    tool: 1,
                    runtime: app_lib::agent_tools::Runtime::Contained {
                        image: "img".into(),
                        egress: Vec::new(),
                        stack_host: None,
                        tls_root: None,
                        tty: true,
                        worktree: Default::default(),
                    },
                    worktree: std::path::PathBuf::from("/work"),
                },
            })
            .unwrap()
    };
    let token = mint(7);
    let other = mint(8);
    let control = serve_loopback(state.clone(), 7, SocketScope::Control).unwrap();
    let addr = control.addr().unwrap();
    assert!(addr.ip().is_loopback(), "{addr}");
    let (status, body) = ask(addr, "/whoami", Some(&token));
    assert_eq!(status, 200, "{body}");
    let who: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(who["process_id"], 7);
    // Another agent's token, a made-up one, none: refused.
    assert_eq!(ask(addr, "/whoami", Some(&other)).0, 401);
    assert_eq!(ask(addr, "/whoami", Some("nope")).0, 401);
    assert_eq!(ask(addr, "/whoami", None).0, 401);
    // The broker endpoint answers the broker's routes only.
    let broker = serve_loopback(state.clone(), 7, SocketScope::Broker).unwrap();
    let b = broker.addr().unwrap();
    assert_eq!(ask(b, "/processes", Some(&token)).0, 403);
    // Negative control: who-am-I answers there with the agent's token.
    assert_eq!(ask(b, "/whoami", Some(&token)).0, 200);
    // The row ends: its token is revoked and refused from then on.
    state.registry.tokens().revoke(7);
    assert_eq!(ask(addr, "/whoami", Some(&token)).0, 401);
}

/// A request on a contained agent's endpoint is answered as coming from
/// inside its container: a token for the same row minted without the
/// contained boundary (one that could start terminals on the host) is not
/// taken there; the contained one is, and is told it is contained.
#[test]
fn an_agents_endpoint_takes_no_token_without_the_contained_boundary() {
    let state = ControlState::default();
    let control = serve_loopback(state.clone(), 7, SocketScope::Control).unwrap();
    let addr = control.addr().unwrap();
    let host = state
        .registry
        .tokens()
        .mint(AgentGrant {
            process_id: 7,
            project_id: Some(1),
            parent_process_id: None,
            tool: Some(1),
            created_ms: 0,
            boundary: Default::default(),
        })
        .unwrap();
    assert_eq!(ask(addr, "/whoami", Some(&host)).0, 401);
    let contained = state
        .registry
        .tokens()
        .mint(AgentGrant {
            process_id: 7,
            project_id: Some(1),
            parent_process_id: None,
            tool: Some(1),
            created_ms: 0,
            boundary: app_lib::boundary::Boundary::Contained {
                tool: 1,
                runtime: app_lib::agent_tools::Runtime::Contained {
                    image: "img".into(),
                    egress: Vec::new(),
                    stack_host: None,
                    tls_root: None,
                    tty: true,
                    worktree: Default::default(),
                },
                worktree: std::path::PathBuf::from("/work"),
            },
        })
        .unwrap();
    let (status, body) = ask(addr, "/whoami", Some(&contained));
    assert_eq!(status, 200, "{body}");
    let who: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(who["boundary"]["kind"], "contained", "{who}");
}
