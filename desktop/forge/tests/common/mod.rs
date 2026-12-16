//! Recorded forge replies and fixed tokens for the tests.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Mutex;

use forge::client::{Reply, Transport};
use forge::hosts::ForgeHost;
use forge::secret::{Secret, Source, Tokens};
use serde_json::Value;
use url::Url;

/// One request: the full URL and its headers.
pub type Seen = (String, Vec<(String, String)>);

/// Replies by `path?query`, read from a fixture file. `{{TOKEN}}` in a
/// body becomes `token`, as if the forge echoed it.
pub struct Recorded {
    replies: HashMap<String, Reply>,
    /// Every URL asked for, in full, with its headers.
    pub seen: Mutex<Vec<Seen>>,
}

impl Recorded {
    pub fn load(name: &str, token: &str) -> Recorded {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        let all: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
        let mut replies = HashMap::new();
        for (key, v) in all {
            let body = serde_json::to_string(&v["body"])
                .unwrap()
                .replace("{{TOKEN}}", token);
            let header = |n: &str| {
                v.get("headers")
                    .and_then(|h| h.get(n))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            replies.insert(
                key,
                Reply {
                    status: v.get("status").and_then(Value::as_u64).unwrap_or(200) as u16,
                    body,
                    content_type: Some("application/json".into()),
                    location: header("Location"),
                    link: header("Link"),
                    continuation: header("x-ms-continuationtoken"),
                    ..Reply::default()
                },
            );
        }
        Recorded {
            replies,
            seen: Mutex::new(Vec::new()),
        }
    }

    pub fn empty() -> Recorded {
        Recorded {
            replies: HashMap::new(),
            seen: Mutex::new(Vec::new()),
        }
    }

    pub fn put(&mut self, key: &str, reply: Reply) {
        self.replies.insert(key.to_owned(), reply);
    }

    pub fn urls(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(u, _)| u.clone())
            .collect()
    }
}

pub fn key_of(url: &Url) -> String {
    match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    }
}

impl Transport for Recorded {
    fn get(&self, url: &Url, headers: &[(String, String)]) -> Result<Reply, String> {
        self.seen
            .lock()
            .unwrap()
            .push((url.to_string(), headers.to_vec()));
        self.replies
            .get(&key_of(url))
            .cloned()
            .ok_or_else(|| format!("no recorded reply for {}", key_of(url)))
    }
}

/// One fixed token for every host.
pub struct Fixed(pub &'static str);

impl Tokens for Fixed {
    fn token(&self, _: &ForgeHost) -> Result<Option<Secret>, String> {
        Ok(Some(Secret::new(self.0, Source::Pat)?))
    }
}

pub fn github_host() -> ForgeHost {
    forge::hosts::default_hosts()[0].clone()
}

pub fn ado_host() -> ForgeHost {
    let mut h = forge::hosts::default_hosts()[1].clone();
    h.organization = Some("org".into());
    h
}
