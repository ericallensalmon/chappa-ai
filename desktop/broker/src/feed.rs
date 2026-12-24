//! Private package feeds for stack jobs: a job reaches a broker HTTP
//! service through the app, which adds the service's token; the token never
//! enters the job's container.
//!
//! A job names its feeds (`feeds: [corp-nuget]`, broker service names). Its
//! package tools are pointed at `http://<gateway>:<port>/<feed>/…`; each
//! connection arrives here, on the app's side, as one HTTP request:
//!
//! - **reads only**: `GET` and `HEAD`. A job never publishes through a feed;
//! - **only the job's own feeds**: any other first path segment is refused;
//! - **the broker decides**: the rest of the path is a broker call on that
//!   service, matched by the same layers and rules as any other caller's.
//!   An allowed call is sent at once; a gated one waits in the person's
//!   list as asked by the job's requester (the connection is held until the
//!   person decides or the wait runs out); a denied one is refused;
//! - **the token stays here**: it goes only in the one header the service
//!   declares, to the service's base. Nothing the job sends is passed on
//!   beyond the path and its `Accept` header (no `Authorization`, no
//!   cookies). Every occurrence of the token in what comes back is replaced;
//! - **links come back through the feed**: text replies (JSON, XML: a feed's
//!   index and listings name their own URLs) have the service's base
//!   rewritten to the feed's own address, so the tool's next request comes
//!   here too rather than going to the service without a token. Text is
//!   read whole, up to [`REWRITE_CAP`]; binary files stream through;
//! - **no redirect is followed** here: a 3xx under the base is rewritten to
//!   the feed's address, any other location is passed back as it is (the
//!   job reaches it, if at all, only through its own registry allowlist,
//!   without the token).

use std::io::{self, Read, Write};
use std::time::Duration;

use crate::call::Call;
use crate::engine::{Actor, Answer, Broker, Pass, PassAnswer, Request};
use crate::http::{redact, REDACTED};

/// The methods a job's feed passes on.
pub const READ_METHODS: &[&str] = &["GET", "HEAD"];
/// The longest request head read.
pub const MAX_HEAD: usize = 16 * 1024;
/// The largest text reply rewritten; a larger one is refused.
pub const REWRITE_CAP: usize = 64 * 1024 * 1024;
/// How long an upstream connection may take to open.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The shortest wait for each read from upstream (a large package file
/// streams for longer than a JSON call would take).
pub const MIN_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// A job's feeds, as the app serves them.
pub struct Feeds<'a> {
    pub broker: &'a Broker,
    /// Who the calls are from: the job's requester, as the person reads it.
    pub actor: Actor,
    /// The feeds the job's definition names.
    pub names: Vec<String>,
    /// The feeds' address inside the job (`http://host:port`, no slash).
    pub public: String,
    /// Shown with a gated call (the job and its requester's reason).
    pub reason: Option<String>,
    /// How often a waiting call is asked about again.
    pub poll: Duration,
}

/// One request as the job's log reads it.
pub type Line = String;

fn is_text(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let ct = ct.to_ascii_lowercase();
    ["json", "xml", "text/", "javascript"]
        .iter()
        .any(|w| ct.contains(w))
}

/// Replace every `needle` in `hay` with `with`.
pub fn replace_bytes(hay: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    if needle.is_empty() || hay.len() < needle.len() {
        return hay.to_vec();
    }
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// The service's base without a trailing slash: what a reply's own links
/// start with.
fn base_prefix(base: &str) -> &str {
    base.trim_end_matches('/')
}

/// A location the service pointed at, as the job is told it: under the
/// base it goes through the feed again; elsewhere it is left as it is.
pub fn rewrite_location(location: &str, base: &str, feed_url: &str) -> String {
    let prefix = base_prefix(base);
    match location.strip_prefix(prefix) {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '?']) => {
            format!("{feed_url}{rest}")
        }
        _ => location.to_owned(),
    }
}

/// The feed and the path under it of a request target (origin form, or the
/// absolute form a client sends to what it takes for a proxy).
pub fn split_target(target: &str) -> Option<(String, String)> {
    let path = match target.find("://") {
        Some(i) => {
            let after = &target[i + 3..];
            &after[after.find('/')?..]
        }
        None => target,
    };
    let rest = path.strip_prefix('/')?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let feed = &rest[..end];
    if feed.is_empty() {
        return None;
    }
    let under = &rest[end..];
    let under = if under.is_empty() || under.starts_with('?') {
        format!("/{under}")
    } else {
        under.to_owned()
    };
    Some((feed.to_owned(), under))
}

pub(crate) fn read_head<C: Read + ?Sized>(conn: &mut C) -> io::Result<String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if conn.read(&mut byte)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
        }
        buf.push(byte[0]);
        if buf.len() > MAX_HEAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "head too long"));
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub(crate) fn header<'h>(head: &'h str, name: &str) -> Option<&'h str> {
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn refuse<C: Write + ?Sized>(conn: &mut C, status: &str, why: &str) -> io::Result<Line> {
    let body = format!("refused by the app's feed proxy: {why}\n");
    conn.write_all(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )?;
    Ok(format!("{status}: {why}"))
}

impl Feeds<'_> {
    /// Serve one request on `conn`; the line for the job's log.
    pub fn serve<C: Read + Write + ?Sized>(&self, conn: &mut C) -> io::Result<Line> {
        let head = match read_head(conn) {
            Ok(h) => h,
            Err(e) => return refuse(conn, "400 Bad Request", &format!("no request ({e})")),
        };
        let first = head.lines().next().unwrap_or("");
        let mut words = first.split_whitespace();
        let (method, target) = (
            words.next().unwrap_or("").to_ascii_uppercase(),
            words.next().unwrap_or(""),
        );
        if !READ_METHODS.contains(&method.as_str()) {
            return refuse(
                conn,
                "405 Method Not Allowed",
                &format!("a job's feeds are read only ({method} is not passed on)"),
            );
        }
        let Some((feed, path)) = split_target(target) else {
            return refuse(conn, "404 Not Found", "the path does not name a feed");
        };
        if !self.names.contains(&feed) {
            return refuse(
                conn,
                "404 Not Found",
                &format!("`{feed}` is not one of this job's feeds"),
            );
        }
        let call = match Call::http(&method, &path, None) {
            Ok(c) => c,
            Err(e) => return refuse(conn, "400 Bad Request", &e),
        };
        let accept = header(&head, "Accept")
            .filter(|v| v.len() < 1024 && !v.chars().any(char::is_control))
            .map(str::to_owned);
        let pass = match self.decide(&feed, call) {
            Ok(p) => p,
            Err((status, why)) => return refuse(conn, status, &why),
        };
        let feed_url = format!("{}/{feed}", self.public);
        let result = forward(&pass, accept.as_deref(), &feed_url, conn);
        let (status, bytes) = match &result {
            Ok((s, b)) => (Some(*s), *b),
            Err(_) => (None, 0),
        };
        self.broker.pass_done(&pass, status, bytes);
        let shown = pass.url.path().to_owned();
        match result {
            Ok((s, b)) => Ok(format!("{method} {feed} {shown}: {s} ({b} bytes)")),
            Err(e) => {
                let why = match &pass.token {
                    Some(t) => redact(&e, t),
                    None => e,
                };
                refuse(conn, "502 Bad Gateway", &format!("{feed}: {why}"))
            }
        }
    }

    /// The broker's answer, waiting for the person while a gated call is
    /// on their list.
    fn decide(&self, feed: &str, call: Call) -> Result<Box<Pass>, (&'static str, String)> {
        let mut answer = self.broker.pass(Request {
            actor: self.actor.clone(),
            service: feed.to_owned(),
            call,
            reason: self.reason.clone(),
        });
        loop {
            match answer {
                PassAnswer::Go(p) => return Ok(p),
                PassAnswer::Stop(Answer::Waiting { id, .. }) => {
                    std::thread::sleep(self.poll);
                    answer = self.broker.pass_poll(&id, &self.actor);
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

/// Send `pass` and stream the reply to `conn`: the status and the bytes
/// of body written.
fn forward<C: Write + ?Sized>(
    pass: &Pass,
    accept: Option<&str>,
    feed_url: &str,
    conn: &mut C,
) -> Result<(u16, u64), String> {
    let builder = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(MIN_READ_TIMEOUT.max(Duration::from_secs(pass.timeout_secs)))
        .user_agent("chappa-ai-feed");
    let mut builder = crate::http::guard_builder(builder, &pass.url);
    if let Some(p) = &pass.proxy {
        builder = builder.proxy(ureq::Proxy::new(p).map_err(|e| e.to_string())?);
    }
    let agent = builder.build();
    let mut req = agent.request(&pass.method, pass.url.as_str());
    if let Some(a) = accept {
        req = req.set("Accept", a);
    }
    if let Some((name, value)) = &pass.auth {
        req = req.set(name, value);
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(t)) => return Err(t.to_string()),
    };
    let status = resp.status();
    let reason: String = resp
        .status_text()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let content_type = resp
        .header("Content-Type")
        .filter(|v| !v.chars().any(char::is_control))
        .map(str::to_owned);
    let location = resp
        .header("Location")
        .filter(|v| !v.chars().any(char::is_control))
        .map(|l| rewrite_location(l, &pass.base, feed_url));
    let token = pass.token.as_deref().filter(|t| t.len() >= 4);
    let head_only = pass.method == "HEAD";
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    if let Some(ct) = &content_type {
        head.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    if let Some(l) = &location {
        let l = match token {
            Some(t) => redact(l, t),
            None => l.clone(),
        };
        head.push_str(&format!("Location: {l}\r\n"));
    }
    let io = |e: io::Error| e.to_string();
    if head_only {
        head.push_str("Connection: close\r\n\r\n");
        conn.write_all(head.as_bytes()).map_err(io)?;
        return Ok((status, 0));
    }
    let mut body = resp.into_reader();
    if is_text(content_type.as_deref()) {
        let mut buf = Vec::new();
        (&mut body)
            .take(REWRITE_CAP as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(io)?;
        if buf.len() > REWRITE_CAP {
            return Err(format!(
                "a text reply larger than {} MB is not passed on (its links could not be rewritten)",
                REWRITE_CAP / (1024 * 1024)
            ));
        }
        let mut buf = replace_bytes(
            &buf,
            base_prefix(&pass.base).as_bytes(),
            feed_url.as_bytes(),
        );
        if let Some(t) = token {
            buf = replace_bytes(&buf, t.as_bytes(), REDACTED.as_bytes());
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            buf.len()
        ));
        conn.write_all(head.as_bytes()).map_err(io)?;
        conn.write_all(&buf).map_err(io)?;
        return Ok((status, buf.len() as u64));
    }
    // Binary: streamed, its end marked by the connection closing (the
    // length may change where the token is removed).
    head.push_str("Connection: close\r\n\r\n");
    conn.write_all(head.as_bytes()).map_err(io)?;
    let n = copy_redacted(&mut body, conn, token.map(str::as_bytes)).map_err(io)?;
    Ok((status, n))
}

/// Copy `from` to `to`, replacing every occurrence of `secret` (also one
/// split across two reads): the bytes written.
pub fn copy_redacted<R: Read + ?Sized, W: Write + ?Sized>(
    from: &mut R,
    to: &mut W,
    secret: Option<&[u8]>,
) -> io::Result<u64> {
    let mut written = 0u64;
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = from.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let Some(secret) = secret else {
            to.write_all(&chunk[..n])?;
            written += n as u64;
            continue;
        };
        carry.extend_from_slice(&chunk[..n]);
        let replaced = replace_bytes(&carry, secret, REDACTED.as_bytes());
        // Hold back what could be the start of the secret split across
        // this read and the next.
        let keep = secret.len().saturating_sub(1).min(replaced.len());
        let (out, rest) = replaced.split_at(replaced.len() - keep);
        to.write_all(out)?;
        written += out.len() as u64;
        carry = rest.to_vec();
    }
    to.write_all(&carry)?;
    written += carry.len() as u64;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_names_its_feed_and_the_path_under_it() {
        assert_eq!(
            split_target("/corp/v3/index.json"),
            Some(("corp".into(), "/v3/index.json".into()))
        );
        assert_eq!(split_target("/corp"), Some(("corp".into(), "/".into())));
        assert_eq!(
            split_target("/corp?x=1"),
            Some(("corp".into(), "/?x=1".into()))
        );
        assert_eq!(
            split_target("http://gw:3129/corp/a"),
            Some(("corp".into(), "/a".into()))
        );
        assert_eq!(split_target("/"), None);
        assert_eq!(split_target("corp/a"), None);
    }

    #[test]
    fn a_location_under_the_base_comes_back_through_the_feed() {
        let base = "https://feeds.example.com/org/nuget/";
        let feed = "http://gw:3129/corp";
        assert_eq!(
            rewrite_location("https://feeds.example.com/org/nuget/v3/x", base, feed),
            "http://gw:3129/corp/v3/x"
        );
        assert_eq!(
            rewrite_location("https://feeds.example.com/org/nugetevil/x", base, feed),
            "https://feeds.example.com/org/nugetevil/x"
        );
        assert_eq!(
            rewrite_location("https://blobs.example.net/x?sig=1", base, feed),
            "https://blobs.example.net/x?sig=1"
        );
    }

    #[test]
    fn a_secret_split_across_reads_is_still_replaced() {
        let secret = b"SECRET-TOKEN";
        let data = b"aaaSECRET-TOKENbbbSECRET-TOKEN".to_vec();
        // A reader that hands out three bytes at a time.
        struct Slow(Vec<u8>, usize);
        impl Read for Slow {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = 3.min(self.0.len() - self.1).min(buf.len());
                buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
                self.1 += n;
                Ok(n)
            }
        }
        let mut out = Vec::new();
        let n = copy_redacted(&mut Slow(data, 0), &mut out, Some(secret)).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, format!("aaa{REDACTED}bbb{REDACTED}"));
        assert_eq!(n as usize, text.len());
        let mut plain = Vec::new();
        copy_redacted(&mut &b"abc"[..], &mut plain, None).unwrap();
        assert_eq!(plain, b"abc");
    }
}
