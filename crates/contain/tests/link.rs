//! The TCP link between a contained agent's gateway and the app, on this
//! machine without a container: every connection must open with the
//! session's secret, the listener is never on every interface, and (on
//! Linux) the forwarder serves the agent's sockets and ports over it.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use contain::host::{hello_line, Channel, GatewayHost, HostConfig, TcpLink};

const SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

/// A loopback server that answers every connection with `<name> <port>`
/// and closes.
fn server(name: &'static str) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.write_all(format!("{name} {}\n", addr.port()).as_bytes());
        }
    });
    addr
}

fn link_host(control: Option<SocketAddr>) -> GatewayHost {
    let dir = std::env::temp_dir().join("chappa-link-test-unused");
    GatewayHost::start_tcp(
        HostConfig::new(dir, vec![], BTreeSet::new()),
        TcpLink {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            secret: SECRET.into(),
            control,
            broker: None,
        },
    )
    .unwrap()
}

/// Send `first` (and, when given, `then`) over a new link connection;
/// everything the app side answers.
fn talk(h: &GatewayHost, first: &str, then: &str) -> String {
    let mut s = TcpStream::connect(h.addr().unwrap()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(first.as_bytes()).unwrap();
    s.write_all(then.as_bytes()).unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

#[test]
fn the_link_refuses_a_connection_without_the_sessions_secret() {
    let control = server("control");
    let web = server("web");
    let h = link_host(Some(control));
    h.set_ports(&BTreeSet::from([web.port()])).unwrap();
    let wrong = "f".repeat(SECRET.len());
    // A wrong secret, a missing one, a secret one character short, the
    // right one after a stray word: nothing reached, the app side says no.
    for first in [
        hello_line(&wrong, Channel::Control),
        "HELLO CONTROL\n".to_owned(),
        hello_line(&SECRET[1..], Channel::Control),
        format!("HELLO {SECRET} CONTROL extra\n"),
        "GET / HTTP/1.1\n".to_owned(),
    ] {
        let out = talk(&h, &first, "");
        assert!(out.starts_with("NO "), "{first:?} got {out:?}");
        assert!(!out.contains("control"), "{first:?} reached the server");
    }
    let out = talk(
        &h,
        &hello_line(&wrong, Channel::Gw),
        &format!("PORT {}\n", web.port()),
    );
    assert!(out.starts_with("NO ") && !out.contains("web"), "{out}");
    let out = talk(&h, &hello_line(&wrong, Channel::Ports), "");
    assert!(!out.contains(&web.port().to_string()), "{out}");
    assert!(!h.wait_ready(Duration::from_millis(10)));
    assert!(h
        .refusals()
        .iter()
        .all(|r| r.contains("secret") || r.contains("greeting")));
    // Negative control: with the secret every channel answers.
    assert_eq!(
        talk(&h, &hello_line(SECRET, Channel::Control), ""),
        format!("control {}\n", control.port())
    );
    assert_eq!(
        talk(
            &h,
            &hello_line(SECRET, Channel::Gw),
            &format!("PORT {}\n", web.port())
        ),
        format!("OK\nweb {}\n", web.port())
    );
    assert_eq!(
        talk(&h, &hello_line(SECRET, Channel::Ports), ""),
        format!("{}\n", web.port())
    );
    assert!(h.wait_ready(Duration::from_millis(10)));
    // The link's port rules are the socket's: an unlisted port is refused.
    let other = server("other");
    assert!(talk(
        &h,
        &hello_line(SECRET, Channel::Gw),
        &format!("PORT {}\n", other.port())
    )
    .contains("not a running component"));
}

#[test]
fn the_link_listens_on_the_one_address_it_is_given_never_every_interface() {
    let cfg = || HostConfig::new(std::env::temp_dir(), vec![], BTreeSet::new());
    let link = |bind: IpAddr, secret: &str| TcpLink {
        bind,
        secret: secret.into(),
        control: None,
        broker: None,
    };
    for any in [
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        "::".parse::<IpAddr>().unwrap(),
    ] {
        let err = GatewayHost::start_tcp(cfg(), link(any, SECRET))
            .err()
            .expect("bound to every interface");
        assert!(err.to_string().contains("every interface"), "{err}");
    }
    // A short or unusual secret is refused too.
    assert!(GatewayHost::start_tcp(cfg(), link(IpAddr::V4(Ipv4Addr::LOCALHOST), "short")).is_err());
    assert!(GatewayHost::start_tcp(
        cfg(),
        link(IpAddr::V4(Ipv4Addr::LOCALHOST), &format!("{SECRET} x"))
    )
    .is_err());
    // Negative control: the narrow address is the one listened on.
    let h = GatewayHost::start_tcp(cfg(), link(IpAddr::V4(Ipv4Addr::LOCALHOST), SECRET)).unwrap();
    let addr = h.addr().unwrap();
    assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(addr.port(), 0);
    assert!(h.socket().is_none());
}

/// The forwarder over the link, as in a VM: it asks for its ports, listens
/// on them, hands connections over with the secret, and serves the agent's
/// control and broker sockets by joining them to the app's servers.
#[cfg(target_os = "linux")]
#[test]
fn the_forwarder_reaches_the_app_over_the_link_and_serves_the_agents_sockets() {
    use contain::gateway::{run_with, AppLink};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir().unwrap();
    let control = server("control");
    let broker = server("broker");
    let web = server("web");
    let h = GatewayHost::start_tcp(
        HostConfig::new(dir.path().join("unused"), vec![], BTreeSet::new()),
        TcpLink {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            secret: SECRET.into(),
            control: Some(control),
            broker: Some(broker),
        },
    )
    .unwrap();
    h.set_ports(&BTreeSet::from([web.port()])).unwrap();
    let sockets = dir.path().join("sock");
    std::fs::create_dir_all(&sockets).unwrap();
    let proxy_port = {
        let l = TcpListener::bind("127.0.0.3:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let app = AppLink::Tcp {
        addr: h.addr().unwrap().to_string(),
        secret: SECRET.into(),
    };
    let s = sockets.clone();
    thread::spawn(move || run_with(app, Some(&s), [127, 0, 0, 3], proxy_port));
    assert!(
        h.wait_ready(Duration::from_secs(10)),
        "the gateway never asked"
    );
    let read_unix = |name: &str| -> String {
        let p = sockets.join(name);
        for _ in 0..50 {
            if let Ok(mut s) = UnixStream::connect(&p) {
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out);
                return out;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("no {name}");
    };
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(sockets.join("control.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        read_unix("control.sock"),
        format!("control {}\n", control.port())
    );
    assert_eq!(
        read_unix("broker.sock"),
        format!("broker {}\n", broker.port())
    );
    // The listed port, through the forwarder's own address.
    let at = SocketAddr::from(([127, 0, 0, 3], web.port()));
    let mut got = None;
    for _ in 0..50 {
        if let Ok(mut s) = TcpStream::connect_timeout(&at, Duration::from_millis(200)) {
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            got = Some(out);
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        got.as_deref(),
        Some(format!("web {}\n", web.port()).as_str())
    );
    // Negative control: the same forwarder with a wrong secret reaches
    // nothing and never opens a port.
    let bad_sockets = dir.path().join("bad");
    std::fs::create_dir_all(&bad_sockets).unwrap();
    let bad = AppLink::Tcp {
        addr: h.addr().unwrap().to_string(),
        secret: "f".repeat(SECRET.len()),
    };
    let b = bad_sockets.clone();
    thread::spawn(move || run_with(bad, Some(&b), [127, 0, 0, 4], proxy_port));
    thread::sleep(Duration::from_secs(2));
    let mut out = String::new();
    if let Ok(mut s) = UnixStream::connect(bad_sockets.join("control.sock")) {
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.read_to_string(&mut out);
    }
    assert!(!out.contains("control"), "{out}");
    let at = SocketAddr::from(([127, 0, 0, 4], web.port()));
    assert!(TcpStream::connect_timeout(&at, Duration::from_millis(300)).is_err());
}
