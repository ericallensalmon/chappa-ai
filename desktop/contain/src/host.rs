//! The app's side of a contained agent's gateway.
//!
//! The gateway container has no network of its own beyond the agent's
//! internal one: each connection it accepts is handed to this side with a
//! first line saying what it is for:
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
//! - `MODEL <name>`: a connection to one of the model servers the person
//!   approved for this tool ([`crate::models`]), sent by that endpoint's own
//!   relay container. Joined to exactly the approved `host:port`, resolved
//!   now, and only while it resolves to the class of address it was
//!   approved for; a name not on the current list is refused (removing an
//!   endpoint cuts it at once, the relay stays but reaches nothing).
//!
//! - a port of the app's own **services** ([`HostConfig::services`]): served
//!   here, in the app, by the service's handler (a stack job's package
//!   feeds). No listener on the host's loopback stands behind it, so
//!   nothing else on the machine can reach what the handler adds.
//!
//! The decision is made here, never in the container: the gateway program
//! is only a forwarder. What went out is kept: the hosts the proxy reached
//! ([`GatewayHost::reached`]), what each service answered
//! ([`GatewayHost::served`]) and what was refused.
//!
//! Two ways the gateway reaches this side:
//!
//! - **a Unix socket** (`gateway.sock` in the gateway folder, mounted into
//!   the gateway container) on Linux hosts, where the containers run on
//!   the same kernel as the app. The port list is a file beside it;
//! - **one TCP listener per agent** ([`GatewayHost::start_tcp`]) where the
//!   containers run in a VM (podman machine on Windows) and a host socket
//!   cannot be mounted across. It is bound to the one address the VM
//!   reaches the host on, never to every interface, and every connection
//!   must open with `HELLO <secret> <channel>`: the per-session secret was
//!   given only to the gateway container. That is weaker than the socket
//!   (any process in the VM can try the port; the secret is the guard),
//!   so the socket stays the Linux path. Channels: `GW` (then the lines
//!   above), `PORTS` (the current list, one per line, then closed),
//!   `CONTROL` and `BROKER` (joined to the agent's own control surface and
//!   broker servers on the app's loopback; they still take only that
//!   agent's token).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::models::ModelEndpoint;
use crate::pipe::{join, read_line, Duplex};

/// The socket the gateway connects to, in the gateway folder.
pub const GATEWAY_SOCKET: &str = "gateway.sock";
/// The port list the gateway listens on, one port per line.
pub const PORTS_FILE: &str = "ports";
/// Connections open at once through one gateway.
pub const MAX_CONNECTIONS: usize = 256;
/// The first word of every connection over the TCP link.
pub const HELLO: &str = "HELLO";
/// The fewest characters a link secret may have.
pub const MIN_SECRET_LEN: usize = 32;
const POLL: Duration = Duration::from_millis(100);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_HEAD: usize = 8192;

/// A connection handed to one of the app's services.
pub trait Conn: Read + Write + Send {}
impl<T: Read + Write + Send> Conn for T {}

/// One of the app's services behind a gateway port: it serves the
/// connection and says, in one line, what it did.
pub type Service = Arc<dyn Fn(&mut dyn Conn) -> io::Result<String> + Send + Sync>;

/// How long a service's connection may sit idle.
pub const SERVICE_IDLE: Duration = Duration::from_secs(300);
/// Entries kept of what went out.
const KEEP_SERVED: usize = 2000;

/// What a connection over the TCP link is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// A gateway connection: `PORT n` or `PROXY` follows.
    Gw,
    /// The instance's current port list.
    Ports,
    /// The agent's control surface.
    Control,
    /// The agent's broker routes.
    Broker,
}

impl Channel {
    pub fn word(self) -> &'static str {
        match self {
            Channel::Gw => "GW",
            Channel::Ports => "PORTS",
            Channel::Control => "CONTROL",
            Channel::Broker => "BROKER",
        }
    }

    pub fn from_word(w: &str) -> Option<Channel> {
        [
            Channel::Gw,
            Channel::Ports,
            Channel::Control,
            Channel::Broker,
        ]
        .into_iter()
        .find(|c| c.word() == w)
    }
}

/// The first line of a link connection.
pub fn hello_line(secret: &str, channel: Channel) -> String {
    format!("{HELLO} {secret} {}\n", channel.word())
}

/// How a name is resolved (tests point names at loopback servers).
pub type Resolver = Arc<dyn Fn(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + Sync>;

/// The system resolver.
pub fn system_resolver() -> Resolver {
    Arc::new(|host, port| Ok((host, port).to_socket_addrs()?.collect()))
}

/// What the gateway may reach.
#[derive(Clone)]
pub struct HostConfig {
    /// The gateway folder (created owner-only) for the socket link; unused
    /// by the TCP link.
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
    /// Ports served by the app itself (always listened on).
    pub services: BTreeMap<u16, Service>,
    /// The model servers the person approved for this tool, at the start
    /// ([`GatewayHost::set_models`] keeps them current).
    pub models: Vec<ModelEndpoint>,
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
            services: BTreeMap::new(),
            models: Vec::new(),
        }
    }
}

/// The TCP link's settings.
#[derive(Debug, Clone)]
pub struct TcpLink {
    /// The one address to listen on: where the VM reaches the host.
    pub bind: IpAddr,
    /// Given only to the gateway container; every connection opens with it.
    pub secret: String,
    /// The agent's control-surface server on the app's loopback.
    pub control: Option<SocketAddr>,
    /// The agent's broker-only server on the app's loopback.
    pub broker: Option<SocketAddr>,
}

struct Shared {
    cfg: HostConfig,
    link: Option<TcpLink>,
    ports: Mutex<BTreeSet<u16>>,
    /// The approved model servers now, by name.
    models: Mutex<BTreeMap<String, ModelEndpoint>>,
    stop: AtomicBool,
    open: AtomicUsize,
    refused: AtomicU64,
    /// The gateway has asked for its port list over the link at least once.
    ready: AtomicBool,
    /// The last refusals, newest last (for the row's facts and tests).
    log: Mutex<Vec<String>>,
    /// Hosts (`host:port`) the proxy connected to, and how often.
    reached: Mutex<BTreeMap<String, u64>>,
    /// What the app's services answered, oldest first.
    served: Mutex<Vec<String>>,
}

/// A running app side; dropping it stops it (and removes its socket).
pub struct GatewayHost {
    shared: Arc<Shared>,
    socket: Option<PathBuf>,
    addr: Option<SocketAddr>,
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

/// Whether two secrets are equal, in time that does not depend on where
/// they differ.
pub fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl GatewayHost {
    fn shared(cfg: HostConfig, link: Option<TcpLink>) -> Arc<Shared> {
        let services: BTreeSet<u16> = cfg.services.keys().copied().collect();
        let models = model_map(&cfg.models);
        Arc::new(Shared {
            cfg,
            link,
            ports: Mutex::new(services),
            models: Mutex::new(models),
            stop: AtomicBool::new(false),
            open: AtomicUsize::new(0),
            refused: AtomicU64::new(0),
            ready: AtomicBool::new(false),
            log: Mutex::new(Vec::new()),
            reached: Mutex::new(BTreeMap::new()),
            served: Mutex::new(Vec::new()),
        })
    }

    /// Create the gateway folder and start serving its socket.
    #[cfg(unix)]
    pub fn start(cfg: HostConfig) -> io::Result<GatewayHost> {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        fs::create_dir_all(&cfg.dir)?;
        fs::set_permissions(&cfg.dir, fs::Permissions::from_mode(0o700))?;
        let socket = cfg.dir.join(GATEWAY_SOCKET);
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let shared = Self::shared(cfg, None);
        write_ports(
            &shared.cfg.dir,
            &shared.ports.lock().unwrap_or_else(|e| e.into_inner()),
        )?;
        let s = shared.clone();
        let thread = thread::spawn(move || {
            accept_loop(
                || {
                    let (c, _) = listener.accept()?;
                    c.set_nonblocking(false)?;
                    Ok(c)
                },
                s,
                serve,
            )
        });
        Ok(GatewayHost {
            shared,
            socket: Some(socket),
            addr: None,
            thread: Some(thread),
        })
    }

    /// Start the TCP link: one listener on `link.bind` (a free port), every
    /// connection checked for the secret first. An unspecified address
    /// (every interface) is refused: the link is bound to where the VM
    /// reaches the host, nothing wider.
    pub fn start_tcp(cfg: HostConfig, link: TcpLink) -> io::Result<GatewayHost> {
        if link.bind.is_unspecified() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the gateway link is never bound to every interface",
            ));
        }
        if link.secret.len() < MIN_SECRET_LEN
            || !link.secret.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the gateway link's secret is too short or not plain",
            ));
        }
        let listener = TcpListener::bind(SocketAddr::new(link.bind, 0))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let shared = Self::shared(cfg, Some(link));
        let s = shared.clone();
        let thread =
            thread::spawn(move || accept_loop(|| listener.accept().map(|(c, _)| c), s, serve_link));
        Ok(GatewayHost {
            shared,
            socket: None,
            addr: Some(addr),
            thread: Some(thread),
        })
    }

    /// The instance's published ports now. Reserved ports are dropped (and
    /// noted); the app's own services stay; with the socket link the
    /// gateway's list file is rewritten.
    pub fn set_ports(&self, ports: &BTreeSet<u16>) -> io::Result<()> {
        let allowed: BTreeSet<u16> = ports
            .difference(&self.shared.cfg.reserved)
            .copied()
            .chain(self.shared.cfg.services.keys().copied())
            .collect();
        for p in ports.intersection(&self.shared.cfg.reserved) {
            self.shared.note(format!(
                "port {p} belongs to the app and is never forwarded"
            ));
        }
        *self.shared.ports.lock().unwrap_or_else(|e| e.into_inner()) = allowed.clone();
        if self.socket.is_some() {
            write_ports(&self.shared.cfg.dir, &allowed)?;
        }
        Ok(())
    }

    /// The approved model servers now: a name no longer on the list is
    /// refused from the next connection on.
    pub fn set_models(&self, list: &[ModelEndpoint]) {
        *self.shared.models.lock().unwrap_or_else(|e| e.into_inner()) = model_map(list);
    }

    /// The approved model servers' names now.
    pub fn models(&self) -> Vec<String> {
        self.shared
            .models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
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

    /// The hosts (`host:port`) the egress proxy connected to, with how
    /// many connections each.
    pub fn reached(&self) -> Vec<(String, u64)> {
        self.shared
            .reached
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }

    /// What the app's services answered, oldest first (the newest
    /// 2000 lines).
    pub fn served(&self) -> Vec<String> {
        self.shared
            .served
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The socket link's path (`None` for the TCP link).
    pub fn socket(&self) -> Option<&Path> {
        self.socket.as_deref()
    }

    /// The TCP link's address (`None` for the socket link).
    pub fn addr(&self) -> Option<SocketAddr> {
        self.addr
    }

    /// Wait until the gateway has reached this side over the TCP link (it
    /// asks for its port list first thing). False on a timeout: the
    /// gateway could not reach the address, or did not know the secret.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.shared.ready.load(Ordering::SeqCst) {
                return true;
            }
            thread::sleep(POLL);
        }
        self.shared.ready.load(Ordering::SeqCst)
    }
}

impl Drop for GatewayHost {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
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

fn model_map(list: &[ModelEndpoint]) -> BTreeMap<String, ModelEndpoint> {
    list.iter().map(|m| (m.name.clone(), m.clone())).collect()
}

#[cfg(unix)]
fn write_ports(dir: &Path, ports: &BTreeSet<u16>) -> io::Result<()> {
    let text: String = ports.iter().map(|p| format!("{p}\n")).collect();
    let tmp = dir.join(format!(".{PORTS_FILE}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join(PORTS_FILE))
}

#[cfg(not(unix))]
fn write_ports(_dir: &Path, _ports: &BTreeSet<u16>) -> io::Result<()> {
    Ok(())
}

fn accept_loop<S, A, F>(mut accept: A, shared: Arc<Shared>, handle: F)
where
    S: Duplex,
    A: FnMut() -> io::Result<S>,
    F: Fn(S, &Shared) -> io::Result<()> + Send + Sync + Copy + 'static,
{
    while !shared.stop.load(Ordering::SeqCst) {
        match accept() {
            Ok(stream) => {
                if shared.open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    shared.note("too many connections at once".into());
                    continue;
                }
                shared.open.fetch_add(1, Ordering::SeqCst);
                let s = shared.clone();
                thread::spawn(move || {
                    let _ = handle(stream, &s);
                    s.open.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(_) => thread::sleep(POLL),
        }
    }
}

/// One connection over the TCP link: the secret first, then the channel.
fn serve_link(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let _ = stream.set_nodelay(true);
    Duplex::set_read_timeout(&stream, Some(CONNECT_TIMEOUT))?;
    let Some(link) = &shared.link else {
        return Ok(());
    };
    let line = match read_line(&mut stream, 256) {
        Ok(l) => l,
        Err(e) => {
            shared.note(format!("link: no greeting ({e})"));
            return Ok(());
        }
    };
    let mut words = line.split(' ');
    let (hello, secret, channel) = (words.next(), words.next(), words.next());
    if hello != Some(HELLO)
        || !secret.is_some_and(|s| same_secret(s, &link.secret))
        || words.next().is_some()
    {
        return refuse_line(
            &mut stream,
            shared,
            "link: a connection without the session's secret".into(),
        );
    }
    let Some(channel) = channel.and_then(Channel::from_word) else {
        return refuse_line(&mut stream, shared, "link: unknown channel".into());
    };
    match channel {
        Channel::Gw => serve(stream, shared),
        Channel::Ports => {
            let text: String = shared
                .ports
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|p| format!("{p}\n"))
                .collect();
            shared.ready.store(true, Ordering::SeqCst);
            stream.write_all(text.as_bytes())
        }
        Channel::Control | Channel::Broker => {
            let target = if channel == Channel::Control {
                link.control
            } else {
                link.broker
            };
            let Some(target) = target else {
                return refuse_line(
                    &mut stream,
                    shared,
                    format!("link: no {} server", channel.word()),
                );
            };
            let up = TcpStream::connect_timeout(&target, CONNECT_TIMEOUT)?;
            Duplex::set_read_timeout(&stream, None)?;
            join(stream, up, &[])
        }
    }
}

fn serve<S: Duplex>(mut stream: S, shared: &Shared) -> io::Result<()> {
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
    if let Some(name) = line.strip_prefix("MODEL ") {
        return forward_model(stream, shared, name.trim());
    }
    refuse_line(&mut stream, shared, format!("unknown request {line:?}"))
}

/// A connection to the approved model server `name`: exactly its host and
/// port, resolved now and still of the class it was approved for.
fn forward_model<S: Duplex>(mut stream: S, shared: &Shared, name: &str) -> io::Result<()> {
    let ep = shared
        .models
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .cloned();
    let Some(ep) = ep else {
        return refuse_line(
            &mut stream,
            shared,
            format!("model server {name:?} is not approved for this agent tool"),
        );
    };
    let addrs = match crate::models::addresses_for(&ep, &shared.cfg.resolve) {
        Ok(a) => a,
        Err(e) => return refuse_line(&mut stream, shared, format!("model server {name}: {e}")),
    };
    let mut last = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, CONNECT_TIMEOUT) {
            Ok(up) => {
                *shared
                    .reached
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry(format!("{} ({})", ep.alias(), ep.target()))
                    .or_default() += 1;
                stream.write_all(b"OK\n")?;
                stream.set_read_timeout(None)?;
                return join(stream, up, &[]);
            }
            Err(e) => last = Some(e),
        }
    }
    refuse_line(
        &mut stream,
        shared,
        format!(
            "model server {name} ({}): {}",
            ep.target(),
            last.map(|e| e.to_string()).unwrap_or_default()
        ),
    )
}

fn refuse_line<S: Write>(stream: &mut S, shared: &Shared, why: String) -> io::Result<()> {
    let _ = stream.write_all(format!("NO {why}\n").as_bytes());
    shared.note(why);
    Ok(())
}

fn forward_port<S: Duplex>(mut stream: S, shared: &Shared, port: u16) -> io::Result<()> {
    if let Some(service) = shared.cfg.services.get(&port) {
        stream.write_all(b"OK\n")?;
        stream.set_read_timeout(Some(SERVICE_IDLE))?;
        let line = match service(&mut stream) {
            Ok(l) => l,
            Err(e) => format!("port {port}: {e}"),
        };
        let mut served = shared.served.lock().unwrap_or_else(|e| e.into_inner());
        served.push(line);
        let n = served.len();
        if n > KEEP_SERVED {
            served.drain(..n - KEEP_SERVED);
        }
        return Ok(());
    }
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

fn http_refusal<S: Write>(
    stream: &mut S,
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
fn read_head<S: Read>(stream: &mut S) -> io::Result<(String, Vec<u8>)> {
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

fn proxy<S: Duplex>(mut stream: S, shared: &Shared) -> io::Result<()> {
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
                *shared
                    .reached
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry(format!("{host}:{port}"))
                    .or_default() += 1;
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

    #[test]
    fn secrets_compare_whole() {
        assert!(same_secret("abc", "abc"));
        assert!(!same_secret("abc", "abd"));
        assert!(!same_secret("abc", "ab"));
        assert!(!same_secret("", "a"));
    }
}
