//! A source's calls to a broker service: the source sends each request to
//! the app over loopback, and the app adds the service's token; the token
//! never enters the source's process.
//!
//! A source declares the services it calls (`service:<name>` under its
//! `needs`, part of its trust). At each launch the app gives it this link's
//! address and a secret of its own; each connection arrives here, on the
//! app's side, as one HTTP request:
//!
//! - **only that source**: the request carries the launch's secret as a
//!   bearer token; anything else is refused before the request is read on;
//! - **only its declared services**: `/service/<name>/<path>` for a name the
//!   source declares, and only once the person trusted the source as it is
//!   now (its declaration included). Before that, the one thing it may ask
//!   is [`SERVICES_PATH`]: the base and whether a token is set for each of
//!   its services, never a token;
//! - **the broker decides**: the rest of the path is a broker call on that
//!   service, matched by the same layers and rules as any other caller's,
//!   written to the same audit log. A gated call waits in the person's list
//!   (the connection is held until the person decides or the wait runs out);
//!   a denied one is refused;
//! - **the token stays here**: it goes only in the one header the service
//!   declares, to the service's base, over https verified against the
//!   system's certificate authorities (or plain http to this machine). Of
//!   what the source sends only the path, the body and a few plain headers
//!   are passed on (never `Authorization` or cookies). Every occurrence of
//!   the token, and of the header value carrying it, is replaced in what
//!   comes back;
//! - **no redirect is followed**: a 3xx under the service's base is passed
//!   back pointing at this link, so the source's next request comes here
//!   again; a redirect anywhere else is refused.

use std::io::{self, Read, Write};
use std::time::Duration;

use serde_json::json;

use crate::call::{Call, MAX_BODY_BYTES};
use crate::engine::{Actor, Answer, Broker, Pass, PassAnswer, Request};
use crate::feed::{header, read_head, replace_bytes};
use crate::http::REDACTED;

/// Where a source reads its declared services (the base of each and
/// whether a token is set).
pub const SERVICES_PATH: &str = "/chappa/v1/services";
/// The path every call goes under: `/service/<name>/<path under its base>`.
pub const SERVICE_PREFIX: &str = "/service/";
/// Set on every answer the link makes itself (a refusal), so a source can
/// tell it from the service's own.
pub const LINK_HEADER: &str = "X-Chappa-Broker";
/// The largest reply passed back.
pub const REPLY_CAP: usize = 16 * 1024 * 1024;
/// How long an upstream connection may take to open.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The headers of the source's request passed on, as they are.
const REQUEST_HEADERS: &[&str] = &[
    "Accept",
    "Content-Type",
    "If-None-Match",
    "If-Modified-Since",
];
/// The headers of the service's reply passed back (with the token removed).
const REPLY_HEADERS: &[&str] = &[
    "Content-Type",
    "X-Total-Count",
    "Link",
    "Retry-After",
    "ETag",
    "Last-Modified",
];

/// The source a link secret belongs to, as the app knows it now.
#[derive(Debug, Clone)]
pub struct Caller {
    /// Who the calls are made as (kind `source`, the project it belongs to).
    pub actor: Actor,
    /// The services its trusted definition declares.
    pub services: Vec<String>,
    /// The person trusts it as it runs now: calls may go out.
    pub trusted: bool,
    /// Shown with a gated call.
    pub reason: Option<String>,
}

/// Which source a link secret belongs to.
pub trait Callers {
    /// The source whose secret `bearer` is, if any.
    fn caller(&self, bearer: &str) -> Option<Caller>;
}

/// The app's side of the link.
pub struct SourceLink<'a> {
    pub broker: &'a Broker,
    /// The link's own address (`http://127.0.0.1:<port>`, no slash), which
    /// a redirect under the service's base is pointed at.
    pub public: String,
    /// How often a waiting call is asked about again.
    pub poll: Duration,
}

/// One request as the app's log reads it.
pub type Line = String;

/// Why a call was not passed back as the service answered.
enum Stop {
    /// The service pointed elsewhere: nothing more is sent.
    Elsewhere(String),
    Failed(String),
}

fn refuse<C: Write + ?Sized>(conn: &mut C, status: &str, why: &str) -> io::Result<Line> {
    let body = json!({"kind": "refused", "message": why}).to_string();
    conn.write_all(
        format!(
            "HTTP/1.1 {status}\r\n{LINK_HEADER}: refused\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )?;
    Ok(format!("{status}: {why}"))
}

fn answer_json<C: Write + ?Sized>(conn: &mut C, body: &serde_json::Value) -> io::Result<()> {
    let body = body.to_string();
    conn.write_all(
        format!(
            "HTTP/1.1 200 OK\r\n{LINK_HEADER}: answer\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
}

/// The service and the path under it of a request target: only the origin
/// form under [`SERVICE_PREFIX`].
pub fn split_target(target: &str) -> Option<(String, String)> {
    let rest = target.strip_prefix(SERVICE_PREFIX)?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty() {
        return None;
    }
    let under = &rest[end..];
    let under = if under.is_empty() || under.starts_with('?') {
        format!("/{under}")
    } else {
        under.to_owned()
    };
    Some((name.to_owned(), under))
}

/// A location the service pointed at, as the source is told it: under the
/// base it comes through the link again; anywhere else is `None`.
pub fn link_location(location: &str, base: &str, link_url: &str) -> Option<String> {
    let prefix = base.trim_end_matches('/');
    match location.strip_prefix(prefix) {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '?']) => {
            Some(format!("{link_url}{rest}"))
        }
        // A path on the same host ("/api/v1/x?page=2"), resolved against
        // the base's origin, the way a client would.
        _ if location.starts_with('/') && !location.starts_with("//") => {
            let origin = crate::http::origin_of(base)?;
            link_location(&format!("{origin}{location}"), base, link_url)
        }
        _ => None,
    }
}

/// The secrets of `pass` that must never come back: its token and the
/// credential in the header that carries it (a basic header's encoded
/// pair is not the token as written).
fn secrets_of(pass: &Pass) -> Vec<String> {
    let mut out: Vec<String> = pass.token.iter().cloned().collect();
    if let Some((_, value)) = &pass.auth {
        if let Some(last) = value.split_whitespace().last() {
            out.push(last.to_owned());
        }
        out.push(value.clone());
    }
    out.retain(|s| s.len() >= 4);
    // Longest first, so a value holding another is replaced whole.
    out.sort_by_key(|s| std::cmp::Reverse(s.len()));
    out.dedup();
    out
}

fn scrub(bytes: &[u8], secrets: &[String]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    for s in secrets {
        out = replace_bytes(&out, s.as_bytes(), REDACTED.as_bytes());
    }
    out
}

fn scrub_text(text: &str, secrets: &[String]) -> String {
    String::from_utf8_lossy(&scrub(text.as_bytes(), secrets)).into_owned()
}

impl SourceLink<'_> {
    /// Serve one request on `conn` for the source `callers` finds by its
    /// secret; the line for the app's log.
    pub fn serve<C: Read + Write + ?Sized>(
        &self,
        conn: &mut C,
        callers: &dyn Callers,
    ) -> io::Result<Line> {
        let head = match read_head(conn) {
            Ok(h) => h,
            Err(e) => return refuse(conn, "400 Bad Request", &format!("no request ({e})")),
        };
        let first = head.lines().next().unwrap_or("");
        let mut words = first.split_whitespace();
        let (method, target) = (
            words.next().unwrap_or("").to_ascii_uppercase(),
            words.next().unwrap_or("").to_owned(),
        );
        // Who it is, before anything else is looked at.
        let bearer = header(&head, "Authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .unwrap_or("");
        let caller = if bearer.is_empty() {
            None
        } else {
            callers.caller(bearer)
        };
        let Some(caller) = caller else {
            return refuse(
                conn,
                "401 Unauthorized",
                "this link answers only the source the app started with its secret",
            );
        };
        if target == SERVICES_PATH {
            if method != "GET" {
                return refuse(
                    conn,
                    "405 Method Not Allowed",
                    "the services are read with GET",
                );
            }
            let list: Vec<serde_json::Value> = caller
                .services
                .iter()
                .map(|name| match self.broker.service_info(caller.actor.project, name) {
                    Some(info) => {
                        let mut entry =
                            json!({"name": name, "base": info.base, "tokenSet": info.token_set});
                        if let Some(host) = &info.network_host {
                            entry["networkHost"] = json!(host);
                            entry["networkAllowed"] = json!(info.network_allowed);
                        }
                        entry
                    }
                    None => json!({"name": name, "problem": format!(
                        "no service `{name}` is declared for this source (in its project's trusted file, or in your own services)"
                    )}),
                })
                .collect();
            answer_json(conn, &json!({"services": list}))?;
            return Ok(format!("GET {SERVICES_PATH}: 200"));
        }
        let Some((name, path)) = split_target(&target) else {
            return refuse(
                conn,
                "404 Not Found",
                "a call goes to /service/<name>/<path under its base>",
            );
        };
        if !caller.services.contains(&name) {
            return refuse(
                conn,
                "403 Forbidden",
                &format!("`{name}` is not a service this source declares in its needs"),
            );
        }
        if !caller.trusted {
            return refuse(
                conn,
                "403 Forbidden",
                "the source is not trusted as it runs now: review it in the app first",
            );
        }
        if header(&head, "Transfer-Encoding").is_some() {
            return refuse(
                conn,
                "411 Length Required",
                "a request body goes with Content-Length",
            );
        }
        let length = match header(&head, "Content-Length").map(str::parse::<usize>) {
            None => 0,
            Some(Ok(n)) if n <= MAX_BODY_BYTES => n,
            Some(_) => {
                return refuse(
                    conn,
                    "413 Payload Too Large",
                    &format!("a request body is at most {MAX_BODY_BYTES} bytes"),
                )
            }
        };
        let body = if length > 0 {
            let mut b = vec![0u8; length];
            if let Err(e) = conn.read_exact(&mut b) {
                return refuse(
                    conn,
                    "400 Bad Request",
                    &format!("the body was cut short ({e})"),
                );
            }
            Some(b)
        } else {
            None
        };
        let call = match Call::http(&method, &path, body.clone()) {
            Ok(c) => c,
            Err(e) => return refuse(conn, "400 Bad Request", &e),
        };
        let passed: Vec<(&str, String)> = REQUEST_HEADERS
            .iter()
            .filter_map(|n| {
                header(&head, n)
                    .filter(|v| v.len() < 1024 && !v.chars().any(char::is_control))
                    .map(|v| (*n, v.to_owned()))
            })
            .collect();
        let pass = match self.decide(&caller, &name, call) {
            Ok(p) => p,
            Err((status, why)) => return refuse(conn, status, &why),
        };
        let link_url = format!("{}{SERVICE_PREFIX}{name}", self.public);
        let result = forward(&pass, &passed, body.as_deref(), &link_url, conn);
        let (status, bytes) = match &result {
            Ok((s, b)) => (Some(*s), *b),
            Err(_) => (None, 0),
        };
        self.broker.pass_done(&pass, status, bytes);
        let shown = pass.url.path().to_owned();
        let secrets = secrets_of(&pass);
        match result {
            Ok((s, b)) => Ok(format!("{method} {name} {shown}: {s} ({b} bytes)")),
            Err(Stop::Elsewhere(host)) => refuse(
                conn,
                "502 Bad Gateway",
                &format!(
                    "{name}: the service redirects to another address ({}); not followed",
                    scrub_text(&host, &secrets)
                ),
            ),
            Err(Stop::Failed(e)) => refuse(
                conn,
                "502 Bad Gateway",
                &format!("{name}: {}", scrub_text(&e, &secrets)),
            ),
        }
    }

    /// The broker's answer, waiting for the person while a gated call is
    /// on their list.
    fn decide(
        &self,
        caller: &Caller,
        service: &str,
        call: Call,
    ) -> Result<Box<Pass>, (&'static str, String)> {
        let mut answer = self.broker.pass(Request {
            actor: caller.actor.clone(),
            service: service.to_owned(),
            call,
            reason: caller.reason.clone(),
        });
        loop {
            match answer {
                PassAnswer::Go(p) => return Ok(p),
                PassAnswer::Stop(Answer::Waiting { id, .. }) => {
                    std::thread::sleep(self.poll);
                    answer = self.broker.pass_poll(&id, &caller.actor);
                }
                PassAnswer::Stop(Answer::Denied { message, .. }) => {
                    return Err(("403 Forbidden", message))
                }
                PassAnswer::Stop(Answer::Expired { .. }) => {
                    return Err((
                        "403 Forbidden",
                        "the call waited for you and was not approved in time".into(),
                    ))
                }
                PassAnswer::Stop(Answer::Failed { message }) => {
                    return Err(("502 Bad Gateway", message))
                }
                PassAnswer::Stop(Answer::Ran(_)) => {
                    return Err(("502 Bad Gateway", "the call ran in the broker".into()))
                }
            }
        }
    }
}

/// Send `pass` and write the reply to `conn`: the status and the bytes of
/// body written.
fn forward<C: Write + ?Sized>(
    pass: &Pass,
    passed: &[(&str, String)],
    body: Option<&[u8]>,
    link_url: &str,
    conn: &mut C,
) -> Result<(u16, u64), Stop> {
    let secrets = secrets_of(pass);
    let builder = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout(Duration::from_secs(pass.timeout_secs))
        .user_agent("chappa-ai-source-link");
    let mut builder = crate::http::guard_builder(builder, &pass.url);
    if let Some(p) = &pass.proxy {
        builder = builder.proxy(ureq::Proxy::new(p).map_err(|e| Stop::Failed(e.to_string()))?);
    }
    let agent = builder.build();
    let mut req = agent.request(&pass.method, pass.url.as_str());
    for (name, value) in passed {
        req = req.set(name, value);
    }
    // Last, so nothing the source sent stands in for it.
    if let Some((name, value)) = &pass.auth {
        req = req.set(name, value);
    }
    let result = match body {
        Some(b) => req.send_bytes(b),
        None => req.call(),
    };
    let resp = match result {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(t)) => return Err(Stop::Failed(t.to_string())),
    };
    let status = resp.status();
    let clean = |v: &str| -> Option<String> {
        (!v.chars().any(char::is_control)).then(|| scrub_text(v, &secrets))
    };
    let reason = clean(resp.status_text()).unwrap_or_default();
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    if let Some(location) = resp.header("Location") {
        match link_location(location, &pass.base, link_url) {
            Some(l) => {
                if let Some(l) = clean(l.as_str()) {
                    head.push_str(&format!("Location: {l}\r\n"));
                }
            }
            // Outside a redirect a location is only information: left out.
            None if !(300..400).contains(&status) => {}
            None => {
                let host = url::Url::parse(location)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_else(|| "an address that does not parse".to_owned());
                return Err(Stop::Elsewhere(host));
            }
        }
    }
    let prefix = pass.base.trim_end_matches('/');
    for name in REPLY_HEADERS {
        if let Some(v) = resp.header(name).and_then(clean) {
            // Paging links name the service's own URLs: they come here too.
            let v = if *name == "Link" {
                v.replace(prefix, link_url)
            } else {
                v
            };
            head.push_str(&format!("{name}: {v}\r\n"));
        }
    }
    let io = |e: io::Error| Stop::Failed(e.to_string());
    if pass.method == "HEAD" {
        head.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
        conn.write_all(head.as_bytes()).map_err(io)?;
        return Ok((status, 0));
    }
    let mut buf = Vec::new();
    resp.into_reader()
        .take(REPLY_CAP as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(io)?;
    if buf.len() > REPLY_CAP {
        return Err(Stop::Failed(format!(
            "a reply larger than {} MB is not passed on",
            REPLY_CAP / (1024 * 1024)
        )));
    }
    let buf = scrub(&buf, &secrets);
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        buf.len()
    ));
    conn.write_all(head.as_bytes()).map_err(io)?;
    conn.write_all(&buf).map_err(io)?;
    Ok((status, buf.len() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_names_its_service_and_the_path_under_it() {
        assert_eq!(
            split_target("/service/forge/api/v1/user"),
            Some(("forge".into(), "/api/v1/user".into()))
        );
        assert_eq!(
            split_target("/service/forge"),
            Some(("forge".into(), "/".into()))
        );
        assert_eq!(
            split_target("/service/forge?x=1"),
            Some(("forge".into(), "/?x=1".into()))
        );
        assert_eq!(split_target("/service/"), None);
        assert_eq!(split_target("/forge/api"), None);
        assert_eq!(split_target("http://127.0.0.1:1/service/forge/a"), None);
    }

    #[test]
    fn a_location_under_the_base_comes_back_through_the_link_and_no_other() {
        let base = "https://forge.example.test/git";
        let link = "http://127.0.0.1:9/service/forge";
        assert_eq!(
            link_location("https://forge.example.test/git/api/v1/x?page=2", base, link),
            Some("http://127.0.0.1:9/service/forge/api/v1/x?page=2".into())
        );
        assert_eq!(
            link_location("/git/api/v1/x", base, link),
            Some("http://127.0.0.1:9/service/forge/api/v1/x".into())
        );
        assert_eq!(link_location("/other/x", base, link), None);
        assert_eq!(link_location("//elsewhere.test/git/x", base, link), None);
        assert_eq!(
            link_location("https://forge.example.test/gitevil/x", base, link),
            None
        );
        assert_eq!(
            link_location("https://elsewhere.test/git/x", base, link),
            None
        );
    }
}
