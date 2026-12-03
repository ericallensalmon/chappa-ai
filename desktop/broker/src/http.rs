//! The HTTP transport: one request to the service's declared base, with its
//! token, and nothing else.
//!
//! - The base is `https://` (plain `http://` only to a loopback host, where
//!   nothing crosses a network) without credentials, query or fragment.
//! - The request URL is the base plus the matched path: built from the
//!   checked segments, then parsed again and compared with the base's
//!   scheme, host and port, so no path can carry the token elsewhere.
//! - No redirect is ever followed: a 3xx comes back to the caller as it is
//!   (its new location named), so a service cannot send the token, or the
//!   call, to another host or to a path the rule did not match. The caller
//!   may ask again for the new path, which is then matched like any call.
//! - The token is never in a reply: every occurrence of it in the response
//!   is replaced before the reply leaves here, in case a service echoes it.

use std::io::Read as _;
use std::time::Duration;

use url::Url;

use crate::call::Call;
use crate::policy::{Auth, HttpDef};

/// Default and largest time a request may take.
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
pub const MAX_TIMEOUT_SECS: u64 = 300;
/// The most response bytes kept.
pub const RESPONSE_CAP: usize = 4 * 1024 * 1024;
/// What stands in for the token wherever it would appear.
pub const REDACTED: &str = "[token removed]";

fn is_loopback_host(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    }
}

/// Check a declared base URL.
pub fn check_base(base: &str) -> Result<Url, String> {
    let url = Url::parse(base).map_err(|e| format!("`{base}` is not a URL: {e}"))?;
    let host = url.host().ok_or_else(|| format!("`{base}` has no host"))?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_host(&host) => {}
        "http" => {
            return Err(format!(
                "`{base}`: plain http is allowed only to this machine; use https"
            ))
        }
        other => return Err(format!("`{base}`: `{other}` is not http or https")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("`{base}`: no user or password in the URL"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!("`{base}`: no query or fragment in the base"));
    }
    Ok(url)
}

/// The host (and port when not the default) a base reaches: what a token
/// is kept for, and what the person reads.
pub fn origin_of(base: &str) -> Option<String> {
    let url = Url::parse(base).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(p) => format!("{}://{host}:{p}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

/// The full URL of `call` under `base`, checked to stay on the base's
/// origin and under its path.
pub fn request_url(base: &str, call: &Call) -> Result<Url, String> {
    let base_url = check_base(base)?;
    let path = call.http_path().ok_or("not an HTTP call")?;
    let prefix = base_url.path().trim_end_matches('/');
    let full = format!(
        "{}{}{}",
        origin_of(base).ok_or("the base has no origin")?,
        prefix,
        path
    );
    let url = Url::parse(&full).map_err(|e| format!("the request URL does not parse: {e}"))?;
    let same = url.scheme() == base_url.scheme()
        && url.host() == base_url.host()
        && url.port_or_known_default() == base_url.port_or_known_default()
        && url.path().starts_with(prefix)
        && url.username().is_empty()
        && url.password().is_none();
    if !same {
        return Err("the request would leave the service's base".to_owned());
    }
    Ok(url)
}

/// What came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpReply {
    pub status: u16,
    pub content_type: Option<String>,
    /// For a 3xx: where the service pointed (not followed).
    pub location: Option<String>,
    pub body: String,
    pub bytes: usize,
    pub truncated: bool,
}

/// Remove every occurrence of `secret` from `text`.
pub fn redact(text: &str, secret: &str) -> String {
    if secret.len() < 4 {
        return text.to_owned();
    }
    text.replace(secret, REDACTED)
}

fn auth_header(def: &HttpDef, token: &str) -> (String, String) {
    match def.auth {
        Auth::Bearer => ("Authorization".into(), format!("Bearer {token}")),
        Auth::Basic => {
            let user = def.user.as_deref().unwrap_or("");
            (
                "Authorization".into(),
                format!("Basic {}", b64(format!("{user}:{token}").as_bytes())),
            )
        }
        Auth::Header => (
            def.header.clone().unwrap_or_else(|| "Authorization".into()),
            token.to_owned(),
        ),
    }
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Send `call` to the service. `token` is `None` when none is set (the
/// request then goes without one: some reads are public).
pub fn send(def: &HttpDef, call: &Call, token: Option<&str>) -> Result<HttpReply, String> {
    let Call::Http { method, body, .. } = call else {
        return Err("not an HTTP call".to_owned());
    };
    let url = request_url(&def.base, call)?;
    let timeout = def
        .timeout
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(1, MAX_TIMEOUT_SECS);
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(timeout))
        .user_agent("credential-broker")
        .build();
    let mut req = agent
        .request(method, url.as_str())
        .set("Accept", "application/json");
    if let Some(t) = token {
        let (name, value) = auth_header(def, t);
        req = req.set(&name, &value);
    }
    let result = match body {
        Some(b) => req.set("Content-Type", "application/json").send_bytes(b),
        None => req.call(),
    };
    let resp = match result {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(t)) => {
            let why = t.to_string();
            return Err(match token {
                Some(tok) => redact(&why, tok),
                None => why,
            });
        }
    };
    let status = resp.status();
    let content_type = resp.header("Content-Type").map(str::to_owned);
    let location = (300..400)
        .contains(&status)
        .then(|| resp.header("Location").map(str::to_owned))
        .flatten();
    let mut buf = Vec::new();
    let mut reader = resp.into_reader().take(RESPONSE_CAP as u64 + 1);
    reader
        .read_to_end(&mut buf)
        .map_err(|e| format!("reading the reply: {e}"))?;
    let truncated = buf.len() > RESPONSE_CAP;
    buf.truncate(RESPONSE_CAP);
    let bytes = buf.len();
    let mut body = String::from_utf8_lossy(&buf).into_owned();
    let mut location = location;
    if let Some(tok) = token {
        body = redact(&body, tok);
        location = location.map(|l| redact(&l, tok));
    }
    Ok(HttpReply {
        status,
        content_type,
        location,
        body,
        bytes,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_is_https_or_loopback_http_without_credentials() {
        assert!(check_base("https://example.com/org").is_ok());
        assert!(check_base("http://127.0.0.1:9000").is_ok());
        assert!(check_base("http://localhost:9000/x").is_ok());
        assert!(check_base("http://[::1]:9000").is_ok());
        for bad in [
            "http://example.com",
            "ftp://example.com",
            "https://u:p@example.com",
            "https://example.com/?a=1",
            "https://example.com/#x",
            "not a url",
        ] {
            assert!(check_base(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_request_url_stays_on_the_base() {
        let c = Call::http("GET", "/a/b%20c?x=1", None).unwrap();
        assert_eq!(
            request_url("https://h.example.com/api/v3/", &c)
                .unwrap()
                .as_str(),
            "https://h.example.com/api/v3/a/b%20c?x=1"
        );
        // A segment that would become an authority or a parent is refused
        // before it gets here; one that only looks like a host stays a path.
        let c = Call::http("GET", "/@evil.example.com/x", None).unwrap();
        let u = request_url("https://h.example.com", &c).unwrap();
        assert_eq!(u.host_str(), Some("h.example.com"));
    }

    #[test]
    fn basic_auth_is_encoded_like_the_standard() {
        assert_eq!(b64(b":pat"), "OnBhdA==");
        assert_eq!(b64(b"user:tok"), "dXNlcjp0b2s=");
        assert_eq!(b64(b"ab"), "YWI=");
    }
}
