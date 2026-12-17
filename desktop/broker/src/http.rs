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
//! - A proxy comes from the app's own environment, never the caller's:
//!   `HTTPS_PROXY` (or `https_proxy`), an `http://` proxy reached with
//!   CONNECT, so it sees the host but never the request or the token;
//!   `NO_PROXY` (or `no_proxy`) names hosts that go direct. Loopback always
//!   goes direct, so a plain-http request with its token never passes
//!   through a proxy. Without `HTTPS_PROXY` the broker connects directly.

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

fn env_either(env: &dyn Fn(&str) -> Option<String>, upper: &str, lower: &str) -> Option<String> {
    env(upper)
        .or_else(|| env(lower))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Whether `NO_PROXY` text `list` names `url`'s host: `*`, a host, a
/// domain (`example.com` and `.example.com` both cover its subdomains), each
/// optionally with `:port`. Address ranges are not read.
fn no_proxy_covers(list: &str, url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let port = url.port_or_known_default();
    list.split([',', ' ', '\t'])
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .any(|entry| {
            if entry == "*" {
                return true;
            }
            let entry = entry.to_ascii_lowercase();
            let (name, entry_port) = match entry.rsplit_once(':') {
                Some((n, p)) if !n.contains(':') || n.ends_with(']') => {
                    (n.to_owned(), p.parse::<u16>().ok())
                }
                _ => (entry.clone(), None),
            };
            if entry_port.is_some() && entry_port != port {
                return false;
            }
            let name = name.trim_start_matches('[').trim_end_matches(']');
            let name = name.trim_start_matches("*.").trim_start_matches('.');
            !name.is_empty() && (host == name || host.ends_with(&format!(".{name}")))
        })
}

/// The proxy a request to `url` goes through, read from `env` (the app's
/// own environment): `None` to connect directly. An `HTTPS_PROXY` the
/// broker cannot use is an error, not a silent direct connection.
pub fn proxy_for(
    url: &Url,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    // Loopback goes direct, always: it is the one place plain http (with
    // the token in the clear) is allowed, and a proxy is another host.
    let loopback = url.host().is_some_and(|h| is_loopback_host(&h));
    if loopback || url.scheme() != "https" {
        return Ok(None);
    }
    let Some(proxy) = env_either(env, "HTTPS_PROXY", "https_proxy") else {
        return Ok(None);
    };
    if let Some(list) = env_either(env, "NO_PROXY", "no_proxy") {
        if no_proxy_covers(&list, url) {
            return Ok(None);
        }
    }
    let with_scheme = if proxy.contains("://") {
        proxy.clone()
    } else {
        format!("http://{proxy}")
    };
    let parsed = Url::parse(&with_scheme)
        .map_err(|_| "HTTPS_PROXY is not a proxy address the broker can use".to_owned())?;
    if parsed.scheme() != "http" || parsed.host_str().is_none_or(str::is_empty) {
        return Err(
            "HTTPS_PROXY names a proxy the broker cannot use: only an http:// proxy (it tunnels https)"
                .to_owned(),
        );
    }
    Ok(Some(with_scheme))
}

/// `text` without the password of `proxy`, if it has one.
fn without_proxy_secret(text: &str, proxy: Option<&str>) -> String {
    let secret = proxy
        .and_then(|p| Url::parse(p).ok())
        .and_then(|u| u.password().map(str::to_owned));
    match secret {
        Some(s) => redact(text, &s),
        None => text.to_owned(),
    }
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

/// The header that carries `token` for `def`.
pub fn auth_header(def: &HttpDef, token: &str) -> (String, String) {
    match def.auth {
        Auth::Bearer => ("Authorization".into(), format!("Bearer {token}")),
        Auth::Token => ("Authorization".into(), format!("token {token}")),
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
    let proxy = proxy_for(&url, &|n| std::env::var(n).ok())?;
    let mut builder = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(timeout))
        .user_agent("credential-broker");
    if let Some(p) = &proxy {
        let p = ureq::Proxy::new(p).map_err(|e| {
            without_proxy_secret(&format!("the proxy in HTTPS_PROXY: {e}"), Some(p))
        })?;
        builder = builder.proxy(p);
    }
    let agent = builder.build();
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
            let why = without_proxy_secret(&t.to_string(), proxy.as_deref());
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

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |n| {
            pairs
                .iter()
                .find(|(k, _)| *k == n)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    fn url(u: &str) -> Url {
        Url::parse(u).unwrap()
    }

    /// The proxy is the app's `HTTPS_PROXY`; `NO_PROXY` hosts and loopback
    /// go direct, so a loopback request (plain http, its token in the
    /// clear) never passes through a proxy.
    #[test]
    fn a_request_uses_the_apps_https_proxy_except_for_no_proxy_hosts_and_loopback() {
        let env = env_of(&[
            ("HTTPS_PROXY", "http://proxy.corp.test:3128"),
            ("HTTP_PROXY", "http://plain.corp.test:80"),
            ("NO_PROXY", "localhost,.internal.test, git.corp.test:8443"),
        ]);
        let via = |u: &str| proxy_for(&url(u), &env).unwrap();
        // Negative control: an ordinary https host goes through the proxy.
        assert_eq!(
            via("https://tracker.example.com/rest").as_deref(),
            Some("http://proxy.corp.test:3128")
        );
        // Loopback, whatever the variables say.
        assert_eq!(via("http://127.0.0.1:9000/x"), None);
        assert_eq!(via("http://localhost:9000/x"), None);
        assert_eq!(via("http://[::1]:9000/x"), None);
        // NO_PROXY: a domain covers its subdomains; a port must match.
        assert_eq!(via("https://a.internal.test/x"), None);
        assert_eq!(via("https://git.corp.test:8443/x"), None);
        assert!(via("https://git.corp.test/x").is_some());
        assert!(via("https://notinternal.test/x").is_some());
        // The lowercase spellings count; `*` covers everything.
        let lower = env_of(&[("https_proxy", "proxy.corp.test:3128"), ("no_proxy", "*")]);
        assert_eq!(
            proxy_for(&url("https://x.example.com"), &lower).unwrap(),
            None
        );
        let lower = env_of(&[("https_proxy", "proxy.corp.test:3128")]);
        assert_eq!(
            proxy_for(&url("https://x.example.com"), &lower)
                .unwrap()
                .as_deref(),
            Some("http://proxy.corp.test:3128")
        );
        // Nothing set: direct.
        assert_eq!(
            proxy_for(&url("https://x.example.com"), &env_of(&[])).unwrap(),
            None
        );
        // A proxy the broker cannot use is refused, not skipped silently.
        let socks = env_of(&[("HTTPS_PROXY", "socks5://proxy.corp.test:1080")]);
        assert!(proxy_for(&url("https://x.example.com"), &socks).is_err());
        // A proxy's password never shows in an error.
        assert_eq!(
            without_proxy_secret(
                "connect to http://u:hunter22@p.test failed",
                Some("http://u:hunter22@p.test:3128")
            ),
            format!("connect to http://u:{REDACTED}@p.test failed")
        );
    }

    #[test]
    fn basic_auth_is_encoded_like_the_standard() {
        assert_eq!(b64(b":pat"), "OnBhdA==");
        assert_eq!(b64(b"user:tok"), "dXNlcjp0b2s=");
        assert_eq!(b64(b"ab"), "YWI=");
    }
}
