//! The gateway program, inside its container on the agent's internal
//! network.
//!
//! It decides nothing. It listens on the egress proxy port and on every
//! port in the app's list file (re-read every second, so a component that
//! starts or stops opens or closes its port), and hands each connection to
//! the app's side over the mounted socket with a first line naming what it
//! is for (see [`crate::host`]). Whatever the app answers is final.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::host::{GATEWAY_SOCKET, PORTS_FILE};
use crate::pipe::{join, read_line};

const POLL: Duration = Duration::from_millis(100);
const REFRESH: Duration = Duration::from_secs(1);

/// What a listener's connections are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Port(u16),
    Proxy,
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
    fs::read_to_string(dir.join(PORTS_FILE))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

fn listen(addr: SocketAddr, socket: PathBuf, kind: Kind) -> io::Result<Listening> {
    let listener = TcpListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    thread::spawn(move || {
        while !flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((client, _)) => {
                    let _ = client.set_nonblocking(false);
                    let socket = socket.clone();
                    thread::spawn(move || {
                        let _ = hand_over(client, &socket, kind);
                    });
                }
                Err(_) => thread::sleep(POLL),
            }
        }
    });
    Ok(Listening { stop })
}

/// Hand one connection to the app's side.
pub fn hand_over(client: TcpStream, socket: &Path, kind: Kind) -> io::Result<()> {
    let mut app = UnixStream::connect(socket)?;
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
    }
}

/// Serve until killed.
pub fn run(dir: &Path, bind: [u8; 4], proxy_port: u16) -> io::Result<()> {
    let socket = dir.join(GATEWAY_SOCKET);
    let _proxy = listen(
        SocketAddr::from((bind, proxy_port)),
        socket.clone(),
        Kind::Proxy,
    )?;
    let mut open: BTreeMap<u16, Listening> = BTreeMap::new();
    loop {
        let want: Vec<u16> = read_ports(dir)
            .into_iter()
            .filter(|p| *p != proxy_port)
            .collect();
        open.retain(|p, _| want.contains(p));
        for p in want {
            if let std::collections::btree_map::Entry::Vacant(slot) = open.entry(p) {
                match listen(SocketAddr::from((bind, p)), socket.clone(), Kind::Port(p)) {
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
