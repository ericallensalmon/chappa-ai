//! `broker`: a script's way through the app's credential broker.
//!
//! ```text
//! broker services
//! broker [--project N] [--reason TEXT] <service> <args...>
//! broker [--project N] [--reason TEXT] http <service> <METHOD> <path> [--data JSON]
//! ```
//!
//! The first form lists what the caller may reach. The second runs the
//! service's CLI with `args` (each passed as one argument, never through a
//! shell); the third sends an HTTP request under the service's base. The
//! app adds the credential; the script never holds it. A call a rule gates
//! waits for the person's decision in the app (this command waits with it);
//! a refusal names the rule.
//!
//! Output: a CLI call's stdout and stderr as they came, its exit code as
//! this command's; an HTTP call's body on stdout, the status on stderr when
//! it is not 2xx (exit 1). Refused: exit 77. Not decided in time: exit 75.
//! Anything else that went wrong: exit 2.
//!
//! The app is found as the MCP server finds it (`CHAPPA_AI_CONTROL_URL`,
//! the endpoint file, the token from `CHAPPA_AI_CONTROL_TOKEN` or the token
//! file), so an agent's terminal speaks with the agent's own token.

use std::io::Write as _;

use serde_json::{json, Value};

use crate::{encode_segment, Client, ToolError};

pub const EXIT_REFUSED: i32 = 77;
pub const EXIT_EXPIRED: i32 = 75;
pub const EXIT_ERROR: i32 = 2;

const USAGE: &str = "usage: broker services\n       broker [--project N] [--reason TEXT] <service> <args...>\n       broker [--project N] [--reason TEXT] http <service> <METHOD> <path> [--data JSON]";

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    Services { project: Option<u64> },
    Call { body: Value },
}

/// Read the command line (without the program name).
pub fn parse(args: &[String]) -> Result<Ask, String> {
    let mut project: Option<u64> = None;
    let mut reason: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--project" => {
                let v = args.get(i + 1).ok_or("--project needs a number")?;
                project = Some(v.parse().map_err(|_| "--project needs a number")?);
                i += 2;
            }
            "--reason" => {
                reason = Some(args.get(i + 1).ok_or("--reason needs a text")?.clone());
                i += 2;
            }
            "-h" | "--help" => return Err(USAGE.to_owned()),
            _ => break,
        }
    }
    let rest = &args[i..];
    let mut body = serde_json::Map::new();
    match rest.first().map(String::as_str) {
        None => return Err(USAGE.to_owned()),
        Some("services") if rest.len() == 1 => return Ok(Ask::Services { project }),
        Some("http") => {
            let [_, service, method, path, more @ ..] = rest else {
                return Err(USAGE.to_owned());
            };
            body.insert("service".into(), json!(service));
            body.insert("method".into(), json!(method));
            body.insert("path".into(), json!(path));
            match more {
                [] => {}
                [flag, data] if flag == "--data" => {
                    let v: Value =
                        serde_json::from_str(data).unwrap_or_else(|_| Value::String(data.clone()));
                    body.insert("body".into(), v);
                }
                _ => return Err(USAGE.to_owned()),
            }
        }
        Some(service) => {
            body.insert("service".into(), json!(service));
            body.insert("argv".into(), json!(rest[1..].to_vec()));
        }
    }
    if let Some(r) = reason {
        body.insert("reason".into(), json!(r));
    }
    if let Some(p) = project {
        body.insert("project".into(), json!(p));
    }
    Ok(Ask::Call {
        body: Value::Object(body),
    })
}

fn refused(message: &str) -> i32 {
    eprintln!("broker: {message}");
    EXIT_REFUSED
}

/// Print a finished call and give the exit code.
fn finish(v: &Value) -> i32 {
    match v["outcome"].as_str() {
        Some("ran") => {
            let mut out = std::io::stdout();
            if v.get("exit").is_some() || v.get("stdout").is_some() {
                let _ = out.write_all(v["stdout"].as_str().unwrap_or("").as_bytes());
                let _ = std::io::stderr().write_all(v["stderr"].as_str().unwrap_or("").as_bytes());
                if v["timedOut"].as_bool() == Some(true) {
                    eprintln!("broker: the call ran out of time and was stopped");
                }
                v["exit"].as_i64().map(|c| c as i32).unwrap_or(EXIT_ERROR)
            } else {
                let _ = out.write_all(v["body"].as_str().unwrap_or("").as_bytes());
                let status = v["status"].as_u64().unwrap_or(0);
                if !(200..300).contains(&status) {
                    eprintln!("broker: HTTP {status}");
                    if let Some(l) = v["location"].as_str() {
                        eprintln!("broker: redirected to {l} (not followed)");
                    }
                    1
                } else {
                    0
                }
            }
        }
        Some("expired") => {
            eprintln!("broker: nobody decided in time");
            EXIT_EXPIRED
        }
        Some("denied") => refused(v["message"].as_str().unwrap_or("refused")),
        _ => {
            eprintln!(
                "broker: {}",
                v["message"].as_str().unwrap_or("unexpected answer")
            );
            EXIT_ERROR
        }
    }
}

fn from_error(e: ToolError) -> i32 {
    match e {
        ToolError::Http {
            status: 403,
            message,
        } => {
            let v: Value = serde_json::from_str(&message).unwrap_or(Value::Null);
            refused(v["message"].as_str().unwrap_or(&message))
        }
        ToolError::Http { status: 410, .. } => {
            eprintln!("broker: nobody decided in time");
            EXIT_EXPIRED
        }
        other => {
            eprintln!("broker: {other}");
            EXIT_ERROR
        }
    }
}

/// Run `args` against the app; the exit code.
pub fn run(client: &Client, args: &[String]) -> i32 {
    let ask = match parse(args) {
        Ok(a) => a,
        Err(why) => {
            eprintln!("{why}");
            return EXIT_ERROR;
        }
    };
    match ask {
        Ask::Services { project } => {
            let path = match project {
                Some(p) => format!("/broker/services?project={p}"),
                None => "/broker/services".to_owned(),
            };
            match client.request("GET", &path, None) {
                Ok(v) => {
                    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    0
                }
                Err(e) => from_error(e),
            }
        }
        Ask::Call { body } => {
            let mut v = match client.request("POST", "/broker/call", Some(&body)) {
                Ok(v) => v,
                Err(e) => return from_error(e),
            };
            let mut told = false;
            while v["outcome"] == "waiting" {
                if !told {
                    eprintln!(
                        "broker: waiting for your decision in the app: {}",
                        v["say"].as_str().unwrap_or("")
                    );
                    told = true;
                }
                let id = v["id"].as_str().unwrap_or("").to_owned();
                v = match client.request(
                    "GET",
                    &format!("/broker/calls/{}?wait_ms=5000", encode_segment(&id)),
                    None,
                ) {
                    Ok(v) => v,
                    Err(e) => return from_error(e),
                };
            }
            finish(&v)
        }
    }
}

/// The broker-only socket's variable (set inside a contained agent).
pub const BROKER_SOCKET_ENV: &str = "CHAPPA_AI_BROKER_SOCKET";
/// The stand-in map beside the program (see the `contain` crate).
pub const STANDIN_MAP: &str = "standins.json";

/// What a stand-in name turns into.
#[derive(Debug, Clone, PartialEq)]
pub enum Standin {
    /// Not a stand-in: the `broker` command itself.
    Broker,
    /// The broker command line this stand-in call means.
    Args(Vec<String>),
    /// Git's credential helper for these hosts.
    GitHelper(Vec<String>),
}

/// Read the stand-in `name` (the program name this was started under)
/// against `map` (the map file's JSON).
pub fn standin(name: &str, args: &[String], map: &Value) -> Result<Standin, String> {
    if name == "broker" || name == "chappa-ai-mcp" {
        return Ok(Standin::Broker);
    }
    let entry = &map[name];
    let service = entry["service"].as_str().map(str::to_owned);
    match (entry["kind"].as_str(), service) {
        (Some("cli"), Some(s)) => Ok(Standin::Args([vec![s], args.to_vec()].concat())),
        (Some("http"), Some(s)) => Ok(Standin::Args(
            [vec!["http".to_owned(), s], args.to_vec()].concat(),
        )),
        (Some("git"), _) => Ok(Standin::GitHelper(
            entry["hosts"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|h| h.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        )),
        _ => Err(format!(
            "broker: \"{name}\" is not a stand-in this container knows"
        )),
    }
}

/// Git's credential helper. It never prints a credential: a helper's
/// answer IS the credential, and it would then sit in the agent's hands.
/// `get` says what the broker declares and refuses; `store` and `erase`
/// have nothing to do.
pub fn git_helper(args: &[String], hosts: &[String]) -> i32 {
    if args.first().map(String::as_str) != Some("get") {
        return 0;
    }
    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let host = input
        .lines()
        .find_map(|l| l.strip_prefix("host="))
        .unwrap_or("")
        .to_owned();
    if hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
        eprintln!(
            "broker: {host} is a git host the broker declares, but fetch and push through the \
             broker are not available yet; no credential is handed out here"
        );
    } else {
        eprintln!("broker: {host} is not a git host the broker declares; no credential is handed out here");
    }
    EXIT_REFUSED
}

fn program_name() -> String {
    std::env::args_os()
        .next()
        .map(std::path::PathBuf::from)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "broker".to_owned())
}

/// The map file beside the running program, `Null` when there is none.
fn standin_map() -> Value {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(STANDIN_MAP)))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

/// The `broker` command's entry point; under another name, a stand-in.
pub fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let name = program_name();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    // The stack-job client shares this program; it speaks over the
    // agent's control socket, not the broker's.
    if name == crate::job_cli::NAME {
        crate::job_cli::main(args);
    }
    match standin(name, &args, &standin_map()) {
        Ok(Standin::Broker) => {}
        Ok(Standin::Args(a)) => args = a,
        Ok(Standin::GitHelper(hosts)) => std::process::exit(git_helper(&args, &hosts)),
        Err(why) => {
            eprintln!("{why}");
            std::process::exit(EXIT_ERROR);
        }
    }
    let mut client = Client::from_env();
    // Inside a contained agent the broker has a socket of its own, which
    // answers the broker's routes and nothing else.
    if let Some(p) = std::env::var_os(BROKER_SOCKET_ENV) {
        client.target = crate::Target::Socket(std::path::PathBuf::from(p));
    }
    let client = client.with_timeouts(
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(660),
    );
    std::process::exit(run(&client, &args));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn the_command_line_becomes_one_call_with_every_argument_kept_whole() {
        assert_eq!(
            parse(&s(&[
                "--reason", "why", "boards", "repos", "pr", "list", "--query", "a b; c"
            ]))
            .unwrap(),
            Ask::Call {
                body: json!({"service": "boards", "argv": ["repos", "pr", "list", "--query", "a b; c"], "reason": "why"})
            }
        );
        assert_eq!(
            parse(&s(&[
                "--project",
                "3",
                "http",
                "t",
                "GET",
                "/rest/api/2/issue/A-1"
            ]))
            .unwrap(),
            Ask::Call {
                body: json!({"service": "t", "method": "GET", "path": "/rest/api/2/issue/A-1", "project": 3})
            }
        );
        assert_eq!(
            parse(&s(&["http", "t", "POST", "/x", "--data", "{\"a\":1}"])).unwrap(),
            Ask::Call {
                body: json!({"service": "t", "method": "POST", "path": "/x", "body": {"a": 1}})
            }
        );
        assert_eq!(
            parse(&s(&["services"])).unwrap(),
            Ask::Services { project: None }
        );
        assert!(parse(&s(&[])).is_err());
        assert!(parse(&s(&["http", "t", "GET"])).is_err());
    }

    #[test]
    fn a_stand_in_name_becomes_the_broker_call_it_stands_for() {
        let map = json!({
            "az": {"kind": "cli", "service": "devops"},
            "http-forge": {"kind": "http", "service": "forge"},
            "git-credential-chappa": {"kind": "git", "hosts": ["git.example.test"]}
        });
        assert_eq!(
            standin("az", &s(&["repos", "list"]), &map).unwrap(),
            Standin::Args(s(&["devops", "repos", "list"]))
        );
        assert_eq!(
            standin("http-forge", &s(&["GET", "/x"]), &map).unwrap(),
            Standin::Args(s(&["http", "forge", "GET", "/x"]))
        );
        assert_eq!(
            standin("git-credential-chappa", &s(&["get"]), &map).unwrap(),
            Standin::GitHelper(s(&["git.example.test"]))
        );
        assert_eq!(
            standin("broker", &s(&["services"]), &map).unwrap(),
            Standin::Broker
        );
        // A name the map does not hold is refused, not run as the broker.
        assert!(standin("kubectl", &s(&[]), &map).is_err());
        assert!(standin("az", &s(&[]), &Value::Null).is_err());
        // The helper never hands out a credential: store and erase do
        // nothing, get refuses.
        assert_eq!(git_helper(&s(&["store"]), &[]), 0);
    }
}
