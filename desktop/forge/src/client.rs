//! Requests to a forge's REST API.
//!
//! - Every request goes to the host's API base: a URL is checked against
//!   the base's scheme, host, port and path before it is sent, the next
//!   page a forge names included.
//! - The transport follows no redirect. A redirect on the same origin (a
//!   renamed repository) is followed here, a few at most, each checked like
//!   any request; one to another host is an error, and nothing is sent
//!   there.
//! - The token goes in the `Authorization` header of those requests only,
//!   and every text that comes back (bodies, errors) has it removed.
//! - Errors read as sentences: the sign-in refused, the rate limit used up
//!   (and when it resets), the pull request not found.

use std::io::Read as _;
use std::time::Duration;

use serde_json::Value;
use url::Url;

use crate::model::ForgeKind;
use crate::secret::Secret;

/// The most bytes of one reply kept.
pub const REPLY_CAP: usize = 16 * 1024 * 1024;
/// The most pages one list is read to.
pub const MAX_PAGES: usize = 50;
/// The most same-origin redirects one request follows.
const MAX_REDIRECTS: usize = 3;
const TIMEOUT: Duration = Duration::from_secs(30);

/// What came back from one request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    pub content_type: Option<String>,
    /// `Location`, on a redirect.
    pub location: Option<String>,
    /// `Link` (GitHub's pages).
    pub link: Option<String>,
    /// `x-ms-continuationtoken` (Azure DevOps' pages).
    pub continuation: Option<String>,
    pub rate_remaining: Option<String>,
    pub rate_reset: Option<String>,
    pub retry_after: Option<String>,
}

/// Sends one GET and follows nothing. Tests pass a recorded one.
pub trait Transport: Send + Sync {
    fn get(&self, url: &Url, headers: &[(String, String)]) -> Result<Reply, String>;
}

/// The network.
pub struct NetTransport;

impl Transport for NetTransport {
    fn get(&self, url: &Url, headers: &[(String, String)]) -> Result<Reply, String> {
        let proxy = broker::http::proxy_for(url, &|n| std::env::var(n).ok())?;
        let mut builder = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(TIMEOUT)
            .user_agent("chappa-ai");
        if let Some(p) = &proxy {
            let p = ureq::Proxy::new(p)
                .map_err(|_| "the proxy in HTTPS_PROXY cannot be used".to_owned())?;
            builder = builder.proxy(p);
        }
        let mut req = builder.build().get(url.as_str());
        for (k, v) in headers {
            req = req.set(k, v);
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(ureq::Error::Transport(t)) => {
                return Err(format!(
                    "{} could not be reached: {t}",
                    url.host_str().unwrap_or("the host")
                ))
            }
        };
        let header = |n: &str| resp.header(n).map(str::to_owned);
        let mut reply = Reply {
            status: resp.status(),
            content_type: header("Content-Type"),
            location: header("Location"),
            link: header("Link"),
            continuation: header("x-ms-continuationtoken"),
            rate_remaining: header("x-ratelimit-remaining"),
            rate_reset: header("x-ratelimit-reset"),
            retry_after: header("Retry-After"),
            body: String::new(),
        };
        let mut buf = Vec::new();
        resp.into_reader()
            .take(REPLY_CAP as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("reading the reply: {e}"))?;
        if buf.len() > REPLY_CAP {
            return Err(format!(
                "{} sent more than {} MB in one reply",
                url.host_str().unwrap_or("the host"),
                REPLY_CAP / (1024 * 1024)
            ));
        }
        reply.body = String::from_utf8_lossy(&buf).into_owned();
        Ok(reply)
    }
}

/// A forge's REST API, reached with one host's token.
pub struct Client<'a> {
    kind: ForgeKind,
    base: Url,
    host: String,
    transport: &'a dyn Transport,
    secret: Option<Secret>,
}

impl<'a> Client<'a> {
    pub fn new(
        kind: ForgeKind,
        api_base: &str,
        transport: &'a dyn Transport,
        secret: Option<Secret>,
    ) -> Result<Client<'a>, String> {
        let base = broker::http::check_base(api_base)?;
        let host = crate::hosts::host_of(&base).unwrap_or_default();
        Ok(Client {
            kind,
            base,
            host,
            transport,
            secret,
        })
    }

    pub fn kind(&self) -> ForgeKind {
        self.kind
    }

    /// `text` with the token removed.
    pub fn redact(&self, text: &str) -> String {
        match &self.secret {
            Some(s) => s.redact(text),
            None => text.to_owned(),
        }
    }

    /// The API base's path, without its final `/`.
    fn prefix(&self) -> &str {
        self.base.path().trim_end_matches('/')
    }

    /// The URL of `path` (from `/`, with its query) under the API base.
    pub fn url(&self, path_and_query: &str) -> Result<Url, String> {
        let origin = broker::http::origin_of(self.base.as_str()).ok_or("the base has no origin")?;
        let url = Url::parse(&format!("{origin}{}{path_and_query}", self.prefix()))
            .map_err(|e| format!("the request address does not parse: {e}"))?;
        self.check(&url)?;
        Ok(url)
    }

    /// Whether `url` stays on the API base: same scheme, host and port,
    /// under its path, no user or password.
    pub fn check(&self, url: &Url) -> Result<(), String> {
        let same = url.scheme() == self.base.scheme()
            && url.host() == self.base.host()
            && url.port_or_known_default() == self.base.port_or_known_default()
            && url.path().starts_with(self.prefix())
            && url.username().is_empty()
            && url.password().is_none();
        if same {
            Ok(())
        } else {
            Err(format!(
                "refused a request to {} (requests go to {} only)",
                crate::hosts::host_of(url).unwrap_or_else(|| "another host".into()),
                self.base
            ))
        }
    }

    fn headers(&self) -> Vec<(String, String)> {
        let mut h = vec![("Accept".to_owned(), "application/json".to_owned())];
        if self.kind == ForgeKind::Github {
            h[0].1 = "application/vnd.github+json".to_owned();
            h.push(("X-GitHub-Api-Version".into(), "2022-11-28".into()));
        }
        if let Some(s) = &self.secret {
            h.push(("Authorization".into(), s.api_header(self.kind)));
        }
        h
    }

    /// GET `url` (on the base), following same-origin redirects; the reply
    /// of a success, or a readable error.
    pub fn get(&self, url: Url) -> Result<Reply, String> {
        let mut url = url;
        for _ in 0..=MAX_REDIRECTS {
            self.check(&url)?;
            let mut reply = self
                .transport
                .get(&url, &self.headers())
                .map_err(|e| self.redact(&e))?;
            reply.body = self.redact(&reply.body);
            if (300..400).contains(&reply.status) {
                let to = reply
                    .location
                    .as_deref()
                    .and_then(|l| url.join(l).ok())
                    .ok_or_else(|| format!("{} answered a redirect without a place", self.host))?;
                if let Err(e) = self.check(&to) {
                    return Err(format!(
                        "{} redirected the request elsewhere, which is not followed: {e}",
                        self.host
                    ));
                }
                url = to;
                continue;
            }
            if !(200..300).contains(&reply.status) {
                return Err(self.error_text(&reply));
            }
            return Ok(reply);
        }
        Err(format!("{} redirected too many times", self.host))
    }

    /// GET and parse JSON. A success that is not JSON (Azure DevOps answers
    /// an unsigned request with its sign-in page) is an error.
    pub fn get_json(&self, url: Url) -> Result<(Value, Reply), String> {
        let reply = self.get(url)?;
        match serde_json::from_str::<Value>(&reply.body) {
            Ok(v) => Ok((v, reply)),
            Err(_) => Err(format!(
                "{} answered with a page that is not data (often its sign-in page): sign in again in Settings, Credentials, Forges",
                self.host
            )),
        }
    }

    /// Every item of a list, page by page: GitHub's `Link: rel="next"`,
    /// Azure DevOps' continuation token. `items` names the array in an
    /// object reply (`None`: the reply is the array).
    pub fn get_all(&self, first: Url, items: Option<&str>) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        let mut url = Some(first.clone());
        let mut pages = 0;
        while let Some(u) = url.take() {
            pages += 1;
            if pages > MAX_PAGES {
                break;
            }
            let (v, reply) = self.get_json(u.clone())?;
            let list = match items {
                Some(k) => v.get(k).cloned().unwrap_or(Value::Null),
                None => v,
            };
            if let Value::Array(a) = list {
                out.extend(a);
            }
            if let Some(next) = reply.link.as_deref().and_then(next_link) {
                let next = Url::parse(&next).map_err(|_| "a next page that does not parse")?;
                self.check(&next)?;
                url = Some(next);
            } else if let Some(token) = reply.continuation.filter(|t| !t.is_empty()) {
                let mut next = first.clone();
                let kept: Vec<(String, String)> = first
                    .query_pairs()
                    .filter(|(k, _)| k != "continuationToken")
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                next.query_pairs_mut()
                    .clear()
                    .extend_pairs(kept)
                    .append_pair("continuationToken", &token);
                url = Some(next);
            }
        }
        Ok(out)
    }

    /// The error a failed reply reads as.
    fn error_text(&self, r: &Reply) -> String {
        let host = &self.host;
        let message = serde_json::from_str::<Value>(&r.body)
            .ok()
            .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
            .map(|m| m.chars().take(300).collect::<String>())
            .unwrap_or_default();
        let message = self.redact(&message);
        let limited = r.status == 429
            || (r.status == 403 && r.rate_remaining.as_deref() == Some("0"))
            || (r.status == 403 && message.to_ascii_lowercase().contains("rate limit"));
        if limited {
            let when = r
                .rate_reset
                .as_deref()
                .and_then(|s| s.parse::<u64>().ok())
                .map(|t| format!(" until {t} (Unix time)"))
                .or_else(|| {
                    r.retry_after
                        .as_deref()
                        .map(|s| format!(" for {s} seconds"))
                })
                .unwrap_or_default();
            return format!("{host}'s rate limit is used up{when}; try again then");
        }
        match r.status {
            401 => format!(
                "{host} refused the sign-in (401){}: sign in again in Settings, Credentials, Forges",
                if message.is_empty() { String::new() } else { format!(": {message}") }
            ),
            403 => format!(
                "{host} does not let this sign-in see it (403){}",
                if message.is_empty() { String::new() } else { format!(": {message}") }
            ),
            404 => format!(
                "{host} has no such pull request, or this sign-in cannot see it (404)"
            ),
            s => format!(
                "{host} answered {s}{}",
                if message.is_empty() { String::new() } else { format!(": {message}") }
            ),
        }
    }
}

/// The `rel="next"` URL of a `Link` header.
pub fn next_link(link: &str) -> Option<String> {
    for part in link.split(',') {
        let mut pieces = part.split(';');
        let target = pieces.next()?.trim();
        if pieces.any(|p| p.trim() == "rel=\"next\"") {
            return target
                .strip_prefix('<')
                .and_then(|t| t.strip_suffix('>'))
                .map(str::to_owned);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_link_is_read() {
        let l = r#"<https://api.github.com/x?page=2>; rel="next", <https://api.github.com/x?page=5>; rel="last""#;
        assert_eq!(
            next_link(l).as_deref(),
            Some("https://api.github.com/x?page=2")
        );
        assert_eq!(next_link(r#"<https://a/x>; rel="prev""#), None);
    }
}
