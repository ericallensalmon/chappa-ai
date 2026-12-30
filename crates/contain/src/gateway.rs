//! The gateway program, inside its container on the agent's internal
//! network.
//!
//! It decides nothing. It listens on the egress proxy port and on every
//! port in the app's list (re-read every second, so a component that
//! starts or stops opens or closes its port), and hands each connection to
//! the app's side with a first line naming what it is for (see
//! [`crate::host`]). Whatever the app answers is final.
//!
//! It reaches the app one of two ways ([`AppLink`]): the mounted socket on
//! a Linux host, or a TCP connection to the host address the machine VM
//! reaches, each connection opened with the session's secret. Over TCP it
//! also serves the agent's two sockets (control surface, broker) in a
//! volume shared only with the agent's container, joining each connection
//! to the app the same way: the agent container still has no route out.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::host::{hello_line, Channel, GATEWAY_SOCKET, PORTS_FILE};
use crate::pipe::{join, read_line, Duplex};

const POLL: Duration = Duration::from_millis(100);
const REFRESH: Duration = Duration::from_secs(1);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The variable the gateway reads its link secret from (passed by name).
pub const SECRET_ENV: &str = crate::plan::GATEWAY_SECRET_ENV;

/// What a listener's connections are for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Port(u16),
    Proxy,
    /// The approved model server of this name (a relay listens for one).
    Model(String),
}

/// How the gateway reaches the app.
#[derive(Debug, Clone)]
pub enum AppLink {
    /// The gateway folder mounted from the host: its socket and port list.
    Socket(PathBuf),
    /// A TCP address (`host:port`; the host may be a name in the
    /// container's hosts file) and the session's secret.
    Tcp { addr: String, secret: String },
}

/// A connection to the app, either way.
pub enum AppStream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Read for AppStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            AppStream::Unix(s) => s.read(buf),
            AppStream::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for AppStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            AppStream::Unix(s) => s.write(buf),
            AppStream::Tcp(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            AppStream::Unix(s) => s.flush(),
            AppStream::Tcp(s) => s.flush(),
        }
    }
}

impl Duplex for AppStream {
    fn split(&self) -> io::Result<Self> {
        Ok(match self {
            AppStream::Unix(s) => AppStream::Unix(s.try_clone()?),
            AppStream::Tcp(s) => AppStream::Tcp(s.try_clone()?),
        })
    }
    fn close_write(&self) {
        match self {
            AppStream::Unix(s) => s.close_write(),
            AppStream::Tcp(s) => s.close_write(),
        }
    }
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            AppStream::Unix(s) => Duplex::set_read_timeout(s, timeout),
            AppStream::Tcp(s) => Duplex::set_read_timeout(s, timeout),
        }
    }
}

/// `name` from a hosts file's text (the first address listed for it).
pub fn from_hosts(text: &str, name: &str) -> Option<IpAddr> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .find_map(|l| {
            let mut words = l.split_whitespace();
            let ip: IpAddr = words.next()?.parse().ok()?;
            words.any(|w| w.eq_ignore_ascii_case(name)).then_some(ip)
        })
}

/// The addresses of `host:port`: an address as written, a name from the
/// container's hosts file (where the engine writes the host's alias; a
/// static build's resolver may not read it), else the resolver.
fn resolve(addr: &str) -> io::Result<Vec<SocketAddr>> {
    let (host, port) = addr
        .rsplit_once(':')
        .and_then(|(h, p)| Some((h.trim_matches(['[', ']']), p.parse::<u16>().ok()?)))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the app link is host:port"))?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    if let Some(ip) = fs::read_to_string("/etc/hosts")
        .ok()
        .and_then(|t| from_hosts(&t, host))
    {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    Ok((host, port).to_socket_addrs()?.collect())
}

impl AppLink {
    /// A new connection to the app for `channel`.
    pub fn connect(&self, channel: Channel) -> io::Result<AppStream> {
        match self {
            AppLink::Socket(dir) => {
                if !matches!(channel, Channel::Gw) {
                    return Err(io::Error::other(
                        "the socket link carries gateway connections only",
                    ));
                }
                Ok(AppStream::Unix(UnixStream::connect(
                    dir.join(GATEWAY_SOCKET),
                )?))
            }
            AppLink::Tcp { addr, secret } => {
                let mut last = io::Error::other("no address");
                for a in resolve(addr)? {
                    match TcpStream::connect_timeout(&a, CONNECT_TIMEOUT) {
                        Ok(mut s) => {
                            let _ = s.set_nodelay(true);
                            s.write_all(hello_line(secret, channel).as_bytes())?;
                            return Ok(AppStream::Tcp(s));
                        }
                        Err(e) => last = e,
                    }
                }
                Err(last)
            }
        }
    }

    /// The ports to listen on now (unreadable or unreachable = none).
    pub fn ports(&self) -> Vec<u16> {
        match self {
            AppLink::Socket(dir) => read_ports(dir),
            AppLink::Tcp { .. } => {
                let mut text = String::new();
                if let Ok(mut s) = self.connect(Channel::Ports) {
                    let _ = Duplex::set_read_timeout(&s, Some(CONNECT_TIMEOUT));
                    let _ = s.read_to_string(&mut text);
                }
                parse_ports(&text)
            }
        }
    }
}

fn parse_ports(text: &str) -> Vec<u16> {
    text.lines().filter_map(|l| l.trim().parse().ok()).collect()
}

struct Listening {
    stop: Arc<AtomicBool>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The ports in the list file (unreadable or missing = none).
pub fn read_ports(dir: &Path) -> Vec<u16> {
    parse_ports(&fs::read_to_string(dir.join(PORTS_FILE)).unwrap_or_default())
}

fn listen(addr: SocketAddr, link: Arc<AppLink>, kind: Kind) -> io::Result<Listening> {
    let listener = TcpListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    thread::spawn(move || {
        while !flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((client, _)) => {
                    let _ = client.set_nonblocking(false);
                    let (link, kind) = (link.clone(), kind.clone());
                    thread::spawn(move || {
                        let _ = hand_over(client, &link, kind);
                    });
                }
                Err(_) => thread::sleep(POLL),
            }
        }
    });
    Ok(Listening { stop })
}

/// Hand one connection to the app's side.
pub fn hand_over(client: TcpStream, link: &AppLink, kind: Kind) -> io::Result<()> {
    let mut app = link.connect(Channel::Gw)?;
    match kind {
        Kind::Proxy => {
            app.write_all(b"PROXY\n")?;
            join(client, app, &[])
        }
        Kind::Port(p) => {
            app.write_all(format!("PORT {p}\n").as_bytes())?;
            let answer = read_line(&mut app, 512)?;
            if answer != "OK" {
                eprintln!("gateway: port {p}: {answer}");
                return Ok(());
            }
            join(client, app, &[])
        }
        Kind::Model(name) => {
            app.write_all(format!("MODEL {name}\n").as_bytes())?;
            let answer = read_line(&mut app, 512)?;
            if answer != "OK" {
                eprintln!("gateway: model server {name}: {answer}");
                return Ok(());
            }
            join(client, app, &[])
        }
    }
}

/// `NAME:PORT` of a model relay.
pub fn parse_model(arg: &str) -> Option<(String, u16)> {
    let (name, port) = arg.rsplit_once(':')?;
    let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
    crate::models::name_refusal(name)
        .is_none()
        .then(|| (name.to_owned(), port))
}

/// A model server's relay: listen on `port` only and hand every connection
/// to the app as `MODEL <name>`, until killed. It serves nothing else (no
/// proxy, no stack ports, no sockets).
pub fn run_model(link: AppLink, name: &str, bind: [u8; 4], port: u16) -> io::Result<()> {
    let _listening = listen(
        SocketAddr::from((bind, port)),
        Arc::new(link),
        Kind::Model(name.to_owned()),
    )?;
    loop {
        thread::sleep(REFRESH);
    }
}

/// Serve one of the agent's sockets at `path`, joining every connection
/// to the app's `channel`. Owner-only: the agent's container runs as the
/// same user, nobody else in the machine may connect.
fn serve_agent_socket(path: &Path, link: Arc<AppLink>, channel: Channel) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { continue };
            let link = link.clone();
            thread::spawn(move || {
                if let Ok(app) = link.connect(channel) {
                    let _ = join(client, app, &[]);
                }
            });
        }
    });
    Ok(())
}

/// Serve until killed, over the mounted socket folder `dir`.
pub fn run(dir: &Path, bind: [u8; 4], proxy_port: u16) -> io::Result<()> {
    run_with(AppLink::Socket(dir.to_path_buf()), None, bind, proxy_port)
}

/// Serve until killed. With `sockets`, the agent's control and broker
/// sockets are served there first (TCP link only).
pub fn run_with(
    link: AppLink,
    sockets: Option<&Path>,
    bind: [u8; 4],
    proxy_port: u16,
) -> io::Result<()> {
    let link = Arc::new(link);
    if let Some(dir) = sockets {
        if matches!(*link, AppLink::Socket(_)) {
            return Err(io::Error::other(
                "the agent's sockets are served by the gateway over the TCP link only",
            ));
        }
        serve_agent_socket(&dir.join("control.sock"), link.clone(), Channel::Control)?;
        serve_agent_socket(&dir.join("broker.sock"), link.clone(), Channel::Broker)?;
    }
    let _proxy = listen(
        SocketAddr::from((bind, proxy_port)),
        link.clone(),
        Kind::Proxy,
    )?;
    let mut open: BTreeMap<u16, Listening> = BTreeMap::new();
    loop {
        let want: Vec<u16> = link
            .ports()
            .into_iter()
            .filter(|p| *p != proxy_port)
            .collect();
        open.retain(|p, _| want.contains(p));
        for p in want {
            if let std::collections::btree_map::Entry::Vacant(slot) = open.entry(p) {
                match listen(SocketAddr::from((bind, p)), link.clone(), Kind::Port(p)) {
                    Ok(l) => {
                        slot.insert(l);
                    }
                    Err(e) => eprintln!("gateway: cannot listen on {p}: {e}"),
                }
            }
        }
        thread::sleep(REFRESH);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_found_in_the_hosts_file() {
        let text = "127.0.0.1 localhost\n# 10.0.0.9 host.containers.internal\n\
                    169.254.1.2\thost.containers.internal host.docker.internal\n";
        assert_eq!(
            from_hosts(text, "host.containers.internal"),
            Some("169.254.1.2".parse().unwrap())
        );
        assert_eq!(from_hosts(text, "nothere"), None);
        assert_eq!(parse_ports("80\n x\n8080\n"), vec![80, 8080]);
    }

    #[test]
    fn a_model_relay_takes_a_plain_name_and_a_port() {
        assert_eq!(parse_model("models:4000"), Some(("models".into(), 4000)));
        for bad in [
            "models",
            "models:0",
            "lite llm:4000",
            "a.b:80",
            ":80",
            "x:99999",
        ] {
            assert_eq!(parse_model(bad), None, "{bad}");
        }
    }
}
