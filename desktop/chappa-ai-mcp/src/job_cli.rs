//! `chappa-job`: a script's way to the app's stack jobs.
//!
//! ```text
//! chappa-job list
//! chappa-job run [--stack S] [--reason TEXT] [--no-wait] <component> <job>
//! chappa-job status <id>
//! chappa-job log <id>
//! chappa-job get <id> <path>
//! chappa-job cancel <id>
//! ```
//!
//! `run` asks the app to run a component's job: the app snapshots the
//! caller's own worktree and runs the job in a container; this command
//! follows its log until it ends and exits with the job's outcome (0 done,
//! 1 failed or past a step's time limit, 3 cancelled). `--no-wait` prints
//! the queued job and returns. `get` prints a report or artifact the job
//! brought back. A refusal exits 77, anything else that went wrong 2.
//!
//! Inside a contained agent it speaks over the agent's control socket
//! (`CHAPPA_AI_CONTROL_SOCKET`); elsewhere it finds the app as the MCP
//! server does. Either way with the caller's own token, so an agent reaches
//! only its own jobs.

use std::io::Write as _;
use std::time::Duration;

use serde_json::{json, Value};

use crate::{encode_segment, Client, ToolError};

pub const EXIT_FAILED: i32 = 1;
pub const EXIT_ERROR: i32 = 2;
pub const EXIT_CANCELLED: i32 = 3;
pub const EXIT_REFUSED: i32 = 77;

/// The name this command is installed under.
pub const NAME: &str = "chappa-job";

const USAGE: &str = "usage: chappa-job list\n       chappa-job run [--stack S] [--reason TEXT] [--no-wait] <component> <job>\n       chappa-job status <id>\n       chappa-job log <id>\n       chappa-job get <id> <path>\n       chappa-job cancel <id>";

/// What the command line asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    List,
    Run { body: Value, wait: bool },
    Status(String),
    Log(String),
    Get(String, String),
    Cancel(String),
}

/// Read the command line (without the program name).
pub fn parse(args: &[String]) -> Result<Ask, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["list"] => Ok(Ask::List),
        ["status", id] => Ok(Ask::Status((*id).to_owned())),
        ["log", id] => Ok(Ask::Log((*id).to_owned())),
        ["get", id, path] => Ok(Ask::Get((*id).to_owned(), (*path).to_owned())),
        ["cancel", id] => Ok(Ask::Cancel((*id).to_owned())),
        ["run", rest @ ..] => {
            let mut body = serde_json::Map::new();
            let mut wait = true;
            let mut plain: Vec<&str> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--stack" => {
                        body.insert(
                            "stack".into(),
                            json!(rest.get(i + 1).ok_or("--stack needs a name")?),
                        );
                        i += 2;
                    }
                    "--reason" => {
                        body.insert(
                            "reason".into(),
                            json!(rest.get(i + 1).ok_or("--reason needs a text")?),
                        );
                        i += 2;
                    }
                    "--no-wait" => {
                        wait = false;
                        i += 1;
                    }
                    w => {
                        plain.push(w);
                        i += 1;
                    }
                }
            }
            let [component, job] = plain.as_slice() else {
                return Err(USAGE.to_owned());
            };
            body.insert("component".into(), json!(component));
            body.insert("job".into(), json!(job));
            Ok(Ask::Run {
                body: Value::Object(body),
                wait,
            })
        }
        _ => Err(USAGE.to_owned()),
    }
}

fn from_error(e: ToolError) -> i32 {
    match e {
        ToolError::Http { status, message } if status == 403 || status == 409 || status == 404 => {
            let v: Value = serde_json::from_str(&message).unwrap_or(Value::Null);
            eprintln!("chappa-job: {}", v["error"].as_str().unwrap_or(&message));
            EXIT_REFUSED
        }
        other => {
            eprintln!("chappa-job: {other}");
            EXIT_ERROR
        }
    }
}

fn job_path(id: &str) -> String {
    format!("/stack/jobs/{}", encode_segment(id))
}

/// The exit code a finished job's status gives.
pub fn exit_of(status: &str) -> i32 {
    match status {
        "done" => 0,
        "cancelled" => EXIT_CANCELLED,
        "failed" | "timed-out" => EXIT_FAILED,
        _ => EXIT_ERROR,
    }
}

/// Print the log from `offset` until the job ends; the final record.
fn follow(client: &Client, id: &str) -> Result<Value, ToolError> {
    let mut offset = 0u64;
    let mut out = std::io::stdout();
    loop {
        let v = client.request(
            "GET",
            &format!("{}/log?offset={offset}", job_path(id)),
            None,
        )?;
        let text = v["text"].as_str().unwrap_or("");
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
        offset = v["offset"].as_u64().unwrap_or(offset);
        if v["done"].as_bool() == Some(true) {
            return client.request("GET", &job_path(id), None);
        }
        if text.is_empty() {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

fn print(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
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
    let result = match ask {
        Ask::List => client.request("GET", "/stack/jobs", None).map(|v| {
            print(&v);
            0
        }),
        Ask::Status(id) => client.request("GET", &job_path(&id), None).map(|v| {
            print(&v);
            0
        }),
        Ask::Cancel(id) => client
            .request(
                "POST",
                &format!("{}/cancel", job_path(&id)),
                Some(&json!({})),
            )
            .map(|v| {
                print(&v);
                0
            }),
        Ask::Log(id) => follow(client, &id).map(|v| exit_of(v["status"].as_str().unwrap_or(""))),
        Ask::Get(id, path) => client
            .request(
                "GET",
                &format!("{}/file?path={}", job_path(&id), encode_segment(&path)),
                None,
            )
            .map(|v| {
                let mut out = std::io::stdout();
                if let Some(t) = v["text"].as_str() {
                    let _ = out.write_all(t.as_bytes());
                } else if let Some(b) = v["base64"].as_str() {
                    let _ = out.write_all(&base64_decode(b));
                }
                0
            }),
        Ask::Run { body, wait } => {
            client
                .request("POST", "/stack/jobs", Some(&body))
                .and_then(|q| {
                    let id = q["id"].as_str().unwrap_or("").to_owned();
                    if !wait {
                        print(&q);
                        return Ok(0);
                    }
                    eprintln!(
                        "chappa-job: {id} queued (position {})",
                        q["position"].as_u64().unwrap_or(0)
                    );
                    let done = follow(client, &id)?;
                    let status = done["status"].as_str().unwrap_or("");
                    eprintln!("chappa-job: {id} {status}");
                    for f in done["reports"].as_array().into_iter().flatten() {
                        eprintln!("chappa-job: report {}", f["path"].as_str().unwrap_or(""));
                    }
                    for f in done["artifacts"].as_array().into_iter().flatten() {
                        eprintln!("chappa-job: artifact {}", f["path"].as_str().unwrap_or(""));
                    }
                    Ok(exit_of(status))
                })
        }
    };
    result.unwrap_or_else(from_error)
}

fn base64_decode(text: &str) -> Vec<u8> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in text.bytes() {
        let Some(v) = val(c) else {
            continue;
        };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// The `chappa-job` entry point.
pub fn main(args: Vec<String>) -> ! {
    let client = Client::from_env().with_timeouts(Duration::from_secs(5), Duration::from_secs(120));
    std::process::exit(run(&client, &args));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn the_command_line_becomes_one_request() {
        assert_eq!(
            parse(&s(&["run", "--reason", "a b; c", "api", "build"])).unwrap(),
            Ask::Run {
                body: json!({"component": "api", "job": "build", "reason": "a b; c"}),
                wait: true
            }
        );
        assert_eq!(
            parse(&s(&["run", "--no-wait", "--stack", "app", "web", "test"])).unwrap(),
            Ask::Run {
                body: json!({"component": "web", "job": "test", "stack": "app"}),
                wait: false
            }
        );
        assert_eq!(
            parse(&s(&["get", "j1", "bin/a"])).unwrap(),
            Ask::Get("j1".into(), "bin/a".into())
        );
        assert!(parse(&s(&["run", "api"])).is_err());
        assert!(parse(&s(&[])).is_err());
        assert_eq!(exit_of("done"), 0);
        assert_eq!(exit_of("timed-out"), EXIT_FAILED);
        assert_eq!(base64_decode("aGk="), b"hi");
    }
}
