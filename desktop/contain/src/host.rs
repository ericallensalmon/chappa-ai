//! The app's side of a contained agent's gateway.
//!
//! The gateway container has no network of its own beyond the agent's
//! internal one: each connection it accepts is handed to this side over
//! one Unix socket (`gateway.sock` in the gateway folder), with a first
//! line saying what it is for:
//!
//! - `PORT <n>`: a connection to the stack instance's published port `n`.
//!   Allowed only while `n` is on the instance's current list (the app
//!   keeps it current as components start and stop) and never for one of
//!   the app's reserved ports (its control surface, its sources'
//!   listeners). Answered `OK` and then joined to `127.0.0.1:<n>`, or
//!   `NO <reason>` and closed.
//! - `PROXY`: an HTTP proxy connection. Only `CONNECT host:port` to a host
//!   on the egress allowlist (the model API, package registries) on an
//!   allowed port, and only when every address the name resolves to is a
//!   public one: a listed name that resolves to loopback or a private
//!   address would otherwise reach the person's machine or network.
//!
//! The decision is made here, never in the container: the gateway program
//! is only a forwarder, and the port list file it reads only tells it what
//! to listen on.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::pipe::{join, read_line};

/// The socket the gateway connects to, in the gateway folder.
pub const GATEWAY_SOCKET: &str = "gateway.sock";
/// The port list the gateway listens on, one port per line.
pub const PORTS_FILE: &str = "ports";
/// Connections open at once through one gateway.
pub const MAX_CONNECTIONS: usize = 256;
const POLL: Duration = Duration::from_millis(100);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_HEAD: usize = 8192;

/// How a name is resolved (tests point names at loopback servers).
pub type Resolver = Arc<dyn Fn(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + Sync>;

/// The system resolver.
pub fn system_resolver() -> Resolver {
    Arc::new(|host, port| Ok((host, port).to_socket_addrs()?.collect()))
}

/// What the gateway may reach.
#[derive(Clone)]
pub struct HostConfig {
    /// The gateway folder (created owner-only).
    pub dir: PathBuf,
    /// Hosts the proxy reaches: `name` exactly, or `*.domain` for names
    /// under `domain`.
    pub egress: Vec<String>,
    /// Ports the proxy connects to (443 by default).
    pub egress_ports: Vec<u16>,
    /// The app's own ports, never forwarded.
    pub reserved: BTreeSet<u16>,
    pub resolve: Resolver,
    /// Lets the proxy reach loopback and private addresses. Tests only.
    pub allow_private_egress: bool,
}

impl HostConfig {
    pub fn new(dir: PathBuf, egress: Vec<String>, reserved: BTreeSet<u16>) -> Self {
        HostConfig {
            dir,
            egress,
            egress_ports: vec![443],
            reserved,
            resolve: system_resolver(),
            allow_private_egress: false,
        }
    }
}

struct Shared {
    cfg: HostConfig,
    ports: Mutex<BTreeSet<u16>>,
    stop: AtomicBool,
    open: AtomicUsize,
    refused: AtomicU64,
    /// The last refusals, newest last (for the row's facts and tests).
    log: Mutex<Vec<String>>,
}

/// A running app side; dropping it stops it and removes its socket.
pub struct GatewayHost {
    shared: Arc<Shared>,
    socket: PathBuf,
    thread: Option<thread::JoinHandle<()>>,
}

/// Whether `ip` is a public address the egress proxy may connect to.
pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                // Shared address space (carrier NAT) and 0/8, 240/4.
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || o[0] == 0
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80)
        }
    }
}

/// Whether `host` is on `allow` (`name` exactly, `*.domain` for names
/// under it), ignoring case and a trailing dot.
pub fn host_allowed(allow: &[String], host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    allow.iter().any(|rule| {
        let rule = rule.trim().trim_end_matches('.').to_ascii_lowercase();
        match rule.strip_prefix("*.") {
            Some(domain) => host.ends_with(&format!(".{domain}")),
            None => !rule.is_empty() && rule == host,
        }
    })
}

impl GatewayHost {
    /// Create the gateway folder and start serving its socket.
    pub fn start(cfg: HostConfig) -> io::Result<GatewayHost> {
        fs::create_dir_all(&cfg.dir)?;
        fs::set_permissions(&cfg.dir, fs::Permissions::from_mode(0o700))?;
        let socket = cfg.dir.join(GATEWAY_SOCKET);
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let shared = Arc::new(Shared {
            cfg,
            ports: Mutex::new(BTreeSet::new()),
            stop: AtomicBool::new(false),
            open: AtomicUsize::new(0),
            refused: AtomicU64::new(0),
            log: Mutex::new(Vec::new()),
        });
        write_ports(&shared.cfg.dir, &BTreeSet::new())?;
        let s = shared.clone();
        let thread = thread::spawn(move || accept_loop(listener, s));
        Ok(GatewayHost {
            shared,
            socket,
            thread: Some(thread),
        })
    }

    /// The instance's published ports now. Reserved ports are dropped (and
    /// noted); the gateway's list file is rewritten.
    pub fn set_ports(&self, ports: &BTreeSet<u16>) -> io::Result<()> {
        let allowed: BTreeSet<u16> = ports
            .difference(&self.shared.cfg.reserved)
            .copied()
            .collect();
        for p in ports.intersection(&self.shared.cfg.reserved) {
            self.shared.note(format!(
                "port {p} belongs to the app and is never forwarded"
            ));
        }
        *self.shared.ports.lock().unwrap_or_else(|e| e.into_inner()) = allowed.clone();
        write_ports(&self.shared.cfg.dir, &allowed)
    }

    pub fn ports(&self) -> BTreeSet<u16> {
        self.shared
            .ports
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn refused(&self) -> u64 {
        self.shared.refused.load(Ordering::Relaxed)
    }

    /// The most recent refusals, oldest first.
    pub fn refusals(&self) -> Vec<String> {
        self.shared
            .log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for GatewayHost {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = fs::remove_file(&self.socket);
    }
}

impl Shared {
    fn note(&self, text: String) {
        self.refused.fetch_add(1, Ordering::Relaxed);
        let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
        log.push(text);
        let n = log.len();
        if n > 50 {
            log.drain(..n - 50);
        }
    }
}

fn write_ports(dir: &Path, ports: &BTreeSet<u16>) -> io::Result<()> {
    let text: String = ports.iter().map(|p| format!("{p}\n")).collect();
    let tmp = dir.join(format!(".{PORTS_FILE}.tmp"));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, dir.join(PORTS_FILE))
}

fn accept_loop(listener: UnixListener, shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if shared.open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    shared.note("too many connections at once".into());
                    continue;
                }
                let _ = stream.set_nonblocking(false);
                shared.open.fetch_add(1, Ordering::SeqCst);
                let s = shared.clone();
                thread::spawn(move || {
                    let _ = serve(stream, &s);
                    s.open.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
            Err(_) => thread::sleep(POLL),
        }
    }
}

fn serve(mut stream: UnixStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    let line = read_line(&mut stream, 64)?;
    if let Some(port) = line.strip_prefix("PORT ") {
        let port: u16 = match port.trim().parse() {
            Ok(p) => p,
            Err(_) => return refuse_line(&mut stream, shared, format!("bad port {port:?}")),
        };
        return forward_port(stream, shared, port);
    }
    if line == "PROXY" {
        return proxy(stream, shared);
    }
    refuse_line(&mut stream, shared, format!("unknown request {line:?}"))
}

fn refuse_line(stream: &mut UnixStream, shared: &Shared, why: String) -> io::Result<()> {
    let _ = stream.write_all(format!("NO {why}\n").as_bytes());
    shared.note(why);
    Ok(())
}

fn forward_port(mut stream: UnixStream, shared: &Shared, port: u16) -> io::Result<()> {
    if shared.cfg.reserved.contains(&port) {
        return refuse_line(
            &mut stream,
            shared,
            format!("port {port} belongs to the app and is never forwarded"),
        );
    }
    let live = shared
        .ports
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&port);
    if !live {
        return refuse_line(
            &mut stream,
            shared,
            format!("port {port} is not a running component of this instance"),
        );
    }
    let target = SocketAddr::from(([127, 0, 0, 1], port));
    let upstream = match TcpStream::connect_timeout(&target, CONNECT_TIMEOUT) {
        Ok(s) => s,
        Err(e) => return refuse_line(&mut stream, shared, format!("port {port}: {e}")),
    };
    stream.write_all(b"OK\n")?;
    stream.set_read_timeout(None)?;
    join(stream, upstream, &[])
}

fn http_refusal(
    stream: &mut UnixStream,
    shared: &Shared,
    status: &str,
    why: String,
) -> io::Result<()> {
    let body = format!("refused by the contained agent's gateway: {why}\n");
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
    shared.note(why);
    Ok(())
}

/// Read an HTTP request head; the head and any bytes read past it.
fn read_head(stream: &mut UnixStream) -> io::Result<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(end + 4);
            return Ok((String::from_utf8_lossy(&buf).into_owned(), rest));
        }
        if buf.len() > MAX_HEAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "head too long"));
        }
    }
}

/// `host:port` of a CONNECT target (`[v6]:port` too).
fn split_target(target: &str) -> Option<(String, u16)> {
    let (host, port) = if let Some(rest) = target.strip_prefix('[') {
        let (h, p) = rest.split_once("]:")?;
        (h, p)
    } else {
        target.rsplit_once(':')?
    };
    Some((host.to_owned(), port.parse().ok()?))
}

fn proxy(mut stream: UnixStream, shared: &Shared) -> io::Result<()> {
    let (head, rest) = match read_head(&mut stream) {
        Ok(x) => x,
        Err(e) => {
            return http_refusal(
                &mut stream,
                shared,
                "400 Bad Request",
                format!("bad request: {e}"),
            )
        }
    };
    let first = head.lines().next().unwrap_or("");
    let mut words = first.split_whitespace();
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    if method != "CONNECT" {
        return http_refusal(
            &mut stream,
            shared,
            "405 Method Not Allowed",
            format!("only CONNECT (https) goes out, not {method}"),
        );
    }
    let Some((host, port)) = split_target(target) else {
        return http_refusal(
            &mut stream,
            shared,
            "400 Bad Request",
            format!("bad target {target:?}"),
        );
    };
    if !host_allowed(&shared.cfg.egress, &host) {
        return http_refusal(
            &mut stream,
            shared,
            "403 Forbidden",
            format!("{host} is not on the egress list (model API and package registries)"),
        );
    }
    if !shared.cfg.egress_ports.contains(&port) {
        return http_refusal(
            &mut stream,
            shared,
            "403 Forbidden",
            format!("port {port} of {host} is not an allowed egress port"),
        );
    }
    let addrs = match (shared.cfg.resolve)(&host, port) {
        Ok(a) if !a.is_empty() => a,
        Ok(_) => {
            return http_refusal(
                &mut stream,
                shared,
                "502 Bad Gateway",
                format!("{host} did not resolve"),
            )
        }
        Err(e) => {
            return http_refusal(
                &mut stream,
                shared,
                "502 Bad Gateway",
                format!("{host}: {e}"),
            )
        }
    };
    if !shared.cfg.allow_private_egress {
        if let Some(a) = addrs.iter().find(|a| !is_public(a.ip())) {
            return http_refusal(
                &mut stream,
                shared,
                "403 Forbidden",
                format!(
                    "{host} resolves to {}, which is not a public address",
                    a.ip()
                ),
            );
        }
    }
    let mut last = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, CONNECT_TIMEOUT) {
            Ok(up) => {
                stream.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
                stream.set_read_timeout(None)?;
                return join(stream, up, &rest);
            }
            Err(e) => last = Some(e),
        }
    }
    http_refusal(
        &mut stream,
        shared,
        "502 Bad Gateway",
        format!(
            "{host}: {}",
            last.map(|e| e.to_string()).unwrap_or_default()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_egress_list_matches_names_exactly_or_under_a_domain() {
        let allow = vec!["api.example.com".to_owned(), "*.registry.test".to_owned()];
        assert!(host_allowed(&allow, "api.example.com"));
        assert!(host_allowed(&allow, "API.Example.com."));
        assert!(host_allowed(&allow, "a.registry.test"));
        assert!(!host_allowed(&allow, "registry.test"));
        assert!(!host_allowed(&allow, "evilregistry.test"));
        assert!(!host_allowed(&allow, "api.example.com.evil.net"));
        assert!(!host_allowed(&allow, "example.com"));
        assert!(!host_allowed(&[], "api.example.com"));
    }

    #[test]
    fn only_public_addresses_count_as_egress() {
        for bad in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.4.49",
            "172.16.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public(bad.parse().unwrap()), "{bad}");
        }
        for good in ["1.1.1.1", "8.8.8.8", "2606:4700::1111"] {
            assert!(is_public(good.parse().unwrap()), "{good}");
        }
    }

    #[test]
    fn a_connect_target_splits_into_host_and_port() {
        assert_eq!(split_target("a.b:443"), Some(("a.b".into(), 443)));
        assert_eq!(split_target("[::1]:443"), Some(("::1".into(), 443)));
        assert_eq!(split_target("a.b"), None);
        assert_eq!(split_target("a.b:x"), None);
    }
}
