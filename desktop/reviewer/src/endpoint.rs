//! The model endpoint: any OpenAI-compatible `chat/completions` server, a
//! local one over plain http or a hosted one over https.
//!
//! The request carries no tools. It asks for the verdict's JSON schema
//! (`response_format` with `json_schema`) and, when a server refuses that
//! field, asks once more without it; the answer's text is then searched for
//! the JSON object. No redirect is followed: the diff goes only to the
//! address the person approved.

use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};
use url::{Host, Url};

use crate::prompt::Built;
use crate::verdict::Reply;
use crate::NotReviewedReason;

/// How long one request may take, by default (a local model on a modest
/// machine is slow).
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// The largest answer read.
pub const MAX_REPLY_BYTES: u64 = 1024 * 1024;
/// The most tokens the answer may use.
pub const MAX_ANSWER_TOKENS: u32 = 2048;
/// The longest model name accepted.
pub const MAX_MODEL_CHARS: usize = 200;

/// Where reviews are asked for.
#[derive(Debug, Clone)]
pub struct Endpoint {
    /// As [`check_base_url`] returns it.
    pub base_url: String,
    pub model: String,
    pub timeout: Duration,
}

impl Endpoint {
    pub fn new(base_url: &str, model: &str) -> Endpoint {
        Endpoint {
            base_url: base_url.to_owned(),
            model: model.to_owned(),
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        }
    }
}

type Failure = (NotReviewedReason, String);

/// The OpenAI-compatible backend: an endpoint and the API key for it.
#[derive(Debug, Clone)]
pub struct ChatEndpoint {
    pub endpoint: Endpoint,
    pub api_key: Option<String>,
}

impl crate::Transport for ChatEndpoint {
    fn ask(&self, built: &Built) -> Result<Reply, Failure> {
        ask(&self.endpoint, built, self.api_key.as_deref())
    }
}

/// Whether `host` is this computer or the person's local network, where
/// plain http is allowed.
fn local_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => ip.is_loopback() || ip.is_private() || in_cgnat(ip),
        Host::Ipv6(ip) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        Host::Domain(d) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost"
                || !d.contains('.')
                || [".localhost", ".local", ".lan", ".internal", ".home.arpa"]
                    .iter()
                    .any(|s| d.ends_with(s))
        }
    }
}

/// 100.64.0.0/10, the shared address space private overlay networks use.
fn in_cgnat(ip: &Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xc0) == 64
}

fn link_local_v6(ip: &Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xffc0) == 0xfe80
}

/// Check an endpoint's base address as the person typed it, and return it
/// in the form it is kept and approved in (no trailing slash).
///
/// Refused: anything but http and https; a user name or password in the
/// address (the API key has its own field, kept in the OS keychain); a
/// query or fragment; link-local, unspecified and multicast addresses
/// (cloud metadata services live on link-local); plain http to anything
/// but this computer or the local network, so a diff and a key never cross
/// the internet unencrypted.
pub fn check_base_url(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("the endpoint address is empty".to_owned());
    }
    let url = Url::parse(t).map_err(|e| format!("not an address: {e}"))?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "an endpoint address starts with http:// or https://, not {scheme}://"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "an address with a user name or password in it is refused; the API key has its own field"
                .to_owned(),
        );
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("an endpoint address has no query or fragment".to_owned());
    }
    let host = url
        .host()
        .ok_or_else(|| "the endpoint address names no host".to_owned())?;
    let refused_ip = match &host {
        Host::Ipv4(ip) => {
            ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast()
        }
        Host::Ipv6(ip) => ip.is_unspecified() || ip.is_multicast() || link_local_v6(ip),
        Host::Domain(_) => false,
    };
    if refused_ip {
        return Err("that address is not one a model endpoint can be at".to_owned());
    }
    if scheme == "http" && !local_host(&host) {
        return Err(
            "plain http is only for this computer or your local network; use https for a hosted endpoint"
                .to_owned(),
        );
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Whether requests to `base` go unencrypted (allowed on the local network
/// only, and said so in the approval).
pub fn plain_http(base: &str) -> bool {
    base.trim_start()
        .to_ascii_lowercase()
        .starts_with("http://")
}

/// The scheme, host and port of `base`: what the API key is kept for.
pub fn origin(base: &str) -> Result<String, String> {
    let url = Url::parse(base).map_err(|e| format!("not an address: {e}"))?;
    Ok(url.origin().ascii_serialization())
}

/// The keychain account the API key for `base` is kept under. A key is
/// read only for the origin it was set for, so changing the address to
/// another server never sends it there. The space keeps it apart from the
/// credential broker's accounts in the same keychain (a service name there
/// has none).
pub fn key_account(base: &str) -> Result<String, String> {
    Ok(format!("change reviewer@{}", origin(base)?))
}

/// Check a model name as typed.
pub fn check_model(raw: &str) -> Result<String, String> {
    let m = raw.trim();
    if m.is_empty() {
        return Err("the model name is empty".to_owned());
    }
    if m.chars().count() > MAX_MODEL_CHARS {
        return Err("the model name is too long".to_owned());
    }
    if m.chars().any(|c| c.is_control()) {
        return Err("a model name is one line of text".to_owned());
    }
    Ok(m.to_owned())
}

/// The full `chat/completions` address for `base`: as given when it already
/// ends so, `<base>/chat/completions` when it has a path (`.../v1`), and
/// `<base>/v1/chat/completions` for a bare server address.
pub fn chat_url(base: &str) -> Result<Url, String> {
    let checked = check_base_url(base)?;
    let mut url = Url::parse(&checked).map_err(|e| format!("not an address: {e}"))?;
    let path = url.path().trim_end_matches('/').to_owned();
    let full = if path.ends_with("/chat/completions") {
        path
    } else if path.is_empty() {
        "/v1/chat/completions".to_owned()
    } else {
        format!("{path}/chat/completions")
    };
    url.set_path(&full);
    Ok(url)
}

/// The verdict's JSON schema, for servers that take one.
pub fn verdict_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "concerns", "overall"],
        "properties": {
            "summary": {"type": "string"},
            "concerns": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["file", "line", "severity", "why"],
                    "properties": {
                        "file": {"type": ["string", "null"]},
                        "line": {"type": ["integer", "null"]},
                        "severity": {"type": "string", "enum": ["info", "warn", "high"]},
                        "why": {"type": "string"}
                    }
                }
            },
            "overall": {"type": "string", "enum": ["no-concerns", "concerns", "serious"]}
        }
    })
}

/// The request body. Never any `tools` or `tool_choice`: the reviewer has
/// nothing to call.
pub fn request_body(built: &Built, model: &str, structured: bool) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": built.system},
            {"role": "user", "content": built.user},
        ],
        "temperature": 0,
        "max_tokens": MAX_ANSWER_TOKENS,
        "stream": false,
    });
    if structured {
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {"name": "change_review", "strict": true, "schema": verdict_schema()},
        });
    }
    body
}

/// `text` with every occurrence of the key replaced.
fn redact(text: &str, key: Option<&str>) -> String {
    match key.filter(|k| !k.is_empty()) {
        Some(k) => text.replace(k, "[api key]"),
        None => text.to_owned(),
    }
}

fn snippet(text: &str) -> String {
    let one: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(300)
        .collect();
    one.trim().to_owned()
}

fn is_timeout(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::Timeout(_) => true,
        ureq::Error::Io(io) => matches!(
            io.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ),
        other => {
            let s = other.to_string().to_ascii_lowercase();
            s.contains("timed out") || s.contains("timeout")
        }
    }
}

/// The TLS of the request: rustls on ring, TLS 1.2 and 1.3, verified
/// against the roots in the OS store (read once; a root it cannot parse is
/// left out, never replaced by another set).
fn tls_config() -> TlsConfig {
    static ROOTS: OnceLock<Arc<Vec<Certificate<'static>>>> = OnceLock::new();
    static CRYPTO: OnceLock<Arc<rustls::crypto::CryptoProvider>> = OnceLock::new();
    let roots = ROOTS.get_or_init(|| {
        Arc::new(
            rustls_native_certs::load_native_certs()
                .certs
                .iter()
                .map(|c| Certificate::from_der(c.as_ref()).to_owned())
                .collect(),
        )
    });
    // ring, the provider these requests have always used. rustls marks it
    // deprecated for lacking post-quantum key exchange, which today only
    // its aws-lc-rs provider offers; moving to that is a change of its own.
    #[allow(deprecated)]
    let crypto = CRYPTO.get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()));
    TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::Specific(roots.clone()))
        .unversioned_rustls_crypto_provider(crypto.clone())
        .build()
}

/// The agent of one review: no redirect followed (a 3xx comes back as it
/// is), every status handed back as a reply, no proxy (none from the
/// environment either: the diff goes straight to the approved address),
/// and `timeout` for the whole exchange.
fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .proxy(None)
        .tls_config(tls_config())
        .user_agent("change-reviewer")
        .timeout_global(Some(timeout))
        .build()
        .new_agent()
}

/// Send the request and read the model's answer.
pub fn ask(endpoint: &Endpoint, built: &Built, api_key: Option<&str>) -> Result<Reply, Failure> {
    let url = chat_url(&endpoint.base_url).map_err(|e| (NotReviewedReason::NotConfigured, e))?;
    let model = check_model(&endpoint.model).map_err(|e| (NotReviewedReason::NotConfigured, e))?;
    let key = api_key.map(str::trim).filter(|k| !k.is_empty());
    let agent = agent(endpoint.timeout);
    let mut last = String::new();
    for structured in [true, false] {
        let body = serde_json::to_vec(&request_body(built, &model, structured))
            .map_err(|e| (NotReviewedReason::NotConfigured, e.to_string()))?;
        let mut req = agent
            .post(url.as_str())
            .header_raw("Content-Type", b"application/json")
            .header_raw("Accept", b"application/json");
        if let Some(k) = key {
            req = req.header_raw("Authorization", format!("Bearer {k}").as_bytes());
        }
        let resp = match req.send(&body[..]) {
            Ok(resp) => resp,
            Err(t) => {
                let reason = if is_timeout(&t) {
                    NotReviewedReason::Timeout
                } else {
                    NotReviewedReason::Unreachable
                };
                return Err((reason, redact(&t.to_string(), key)));
            }
        };
        let code = resp.status().as_u16();
        if code < 400 {
            return read_reply(resp, key);
        }
        // A server that does not take `response_format`: once more
        // without it.
        if structured && matches!(code, 400 | 422) {
            last = format!("the endpoint answered {code}: {}", snippet(&read_all(resp)));
            continue;
        }
        let text = snippet(&read_some(resp));
        return Err((
            NotReviewedReason::HttpError,
            redact(&format!("the endpoint answered {code}: {text}"), key),
        ));
    }
    Err((NotReviewedReason::HttpError, redact(&last, key)))
}

/// The body as text (at most 10 MB, the transport's own limit for text;
/// nothing when it cannot be read).
fn read_all(resp: ureq::http::Response<ureq::Body>) -> String {
    resp.into_body().read_to_string().unwrap_or_default()
}

fn read_some(resp: ureq::http::Response<ureq::Body>) -> String {
    let mut buf = Vec::new();
    let _ = resp
        .into_body()
        .into_reader()
        .take(4096)
        .read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn read_reply(resp: ureq::http::Response<ureq::Body>, key: Option<&str>) -> Result<Reply, Failure> {
    let mut buf = Vec::new();
    if let Err(e) = resp
        .into_body()
        .into_reader()
        .take(MAX_REPLY_BYTES + 1)
        .read_to_end(&mut buf)
    {
        let e = ureq::Error::from(e);
        let reason = if is_timeout(&e) {
            NotReviewedReason::Timeout
        } else {
            NotReviewedReason::Unreachable
        };
        return Err((reason, redact(&e.to_string(), key)));
    }
    if buf.len() as u64 > MAX_REPLY_BYTES {
        return Err((
            NotReviewedReason::InvalidOutput,
            "the answer is too large".to_owned(),
        ));
    }
    let v: Value = serde_json::from_slice(&buf).map_err(|_| {
        (
            NotReviewedReason::InvalidOutput,
            "the endpoint's answer is not JSON".to_owned(),
        )
    })?;
    reply_of(&v)
}

/// The first choice of a chat completion.
pub fn reply_of(v: &Value) -> Result<Reply, Failure> {
    let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else {
        return Err((
            NotReviewedReason::InvalidOutput,
            "the endpoint's answer has no choices".to_owned(),
        ));
    };
    let message = choice.get("message");
    let content = match message.and_then(|m| m.get("content")) {
        Some(Value::String(s)) => Some(s.clone()),
        // Some servers send the content as a list of text parts.
        Some(Value::Array(parts)) => Some(
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(""),
        ),
        _ => None,
    };
    Ok(Reply {
        content,
        refusal: message
            .and_then(|m| m.get("refusal"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        finish_reason: choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}
