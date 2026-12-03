//! The gateway's two halves on this machine, without a container: the
//! app's side deciding over its socket, and the forwarder listening on a
//! loopback address of its own.
#![cfg(target_os = "linux")]

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use contain::host::{GatewayHost, HostConfig, GATEWAY_SOCKET};

/// A loopback server that answers every connection with `hello <port>`.
fn server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.write_all(format!("hello {port}\n").as_bytes());
        }
    });
    port
}

fn host(dir: &std::path::Path, reserved: &[u16]) -> GatewayHost {
    GatewayHost::start(HostConfig::new(
        dir.join("gw"),
        vec!["api.model.test".into()],
        reserved.iter().copied().collect(),
    ))
    .unwrap()
}

/// Ask the app's side for `PORT n`; the first line back.
fn ask_port(h: &GatewayHost, port: u16) -> String {
    let mut s = UnixStream::connect(h.socket().unwrap()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(format!("PORT {port}\n").as_bytes()).unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

#[test]
fn the_gateway_forwards_only_the_instances_current_ports() {
    let dir = tempfile::tempdir().unwrap();
    let web = server();
    let other = server();
    let h = host(dir.path(), &[]);
    // Not yet running: refused.
    assert!(ask_port(&h, web).starts_with("NO "), "before start");
    h.set_ports(&BTreeSet::from([web])).unwrap();
    assert_eq!(ask_port(&h, web), format!("OK\nhello {web}\n"));
    // A loopback port that is not the instance's: refused even though
    // something listens there.
    assert!(ask_port(&h, other).contains("not a running component"));
    // The component stops: its port goes away again.
    h.set_ports(&BTreeSet::new()).unwrap();
    assert!(ask_port(&h, web).starts_with("NO "), "after stop");
    let list = std::fs::read_to_string(dir.path().join("gw/ports")).unwrap();
    assert_eq!(list, "");
    assert!(h.refused() >= 3);
}

#[test]
fn the_apps_reserved_ports_are_never_forwarded() {
    let dir = tempfile::tempdir().unwrap();
    let control = server();
    let web = server();
    let h = host(dir.path(), &[control]);
    // Even when the stack names it as its own.
    h.set_ports(&BTreeSet::from([control, web])).unwrap();
    assert_eq!(h.ports(), BTreeSet::from([web]));
    assert!(ask_port(&h, control).contains("belongs to the app"));
    // Negative control: the instance's port beside it goes through.
    assert!(ask_port(&h, web).starts_with("OK\n"));
    let list = std::fs::read_to_string(dir.path().join("gw/ports")).unwrap();
    assert_eq!(list, format!("{web}\n"));
}

/// A CONNECT through the proxy; the whole answer.
fn connect(h: &GatewayHost, target: &str, method: &str) -> String {
    let mut s = UnixStream::connect(h.socket().unwrap()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(format!("PROXY\n{method} {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

#[test]
fn egress_reaches_only_listed_hosts_at_public_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let model = server();
    let resolver: contain::host::Resolver = Arc::new(move |host: &str, _port: u16| {
        // Every name resolves to the loopback stand-in for the model API.
        let _ = host;
        Ok(vec![SocketAddr::from(([127, 0, 0, 1], model))])
    });
    let mut cfg = HostConfig::new(
        dir.path().join("gw"),
        vec!["api.model.test".into()],
        BTreeSet::new(),
    );
    cfg.resolve = resolver.clone();
    cfg.egress_ports = vec![443];
    let h = GatewayHost::start(cfg.clone()).unwrap();
    // A listed name that resolves to loopback is refused: it would reach
    // the person's machine.
    let r = connect(&h, "api.model.test:443", "CONNECT");
    assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    assert!(r.contains("not a public address"), "{r}");
    // Not listed, wrong port, not CONNECT.
    assert!(connect(&h, "evil.test:443", "CONNECT").contains("not on the egress list"));
    assert!(connect(&h, "api.model.test:22", "CONNECT").contains("not an allowed egress port"));
    assert!(connect(&h, "http://api.model.test/", "GET").starts_with("HTTP/1.1 405"));
    drop(h);
    // Negative control: with private addresses allowed (tests only) the
    // same listed name goes through to the server behind it.
    cfg.allow_private_egress = true;
    let h = GatewayHost::start(cfg).unwrap();
    let r = connect(&h, "api.model.test:443", "CONNECT");
    assert_eq!(
        r,
        format!("HTTP/1.1 200 Connection established\r\n\r\nhello {model}\n")
    );
}

#[test]
fn the_forwarder_listens_on_the_list_and_hands_every_connection_to_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let web = server();
    let h = host(dir.path(), &[]);
    let gw_dir = dir.path().join("gw");
    // The forwarder on its own loopback address, as on the container's
    // network.
    let proxy_port = {
        let l = TcpListener::bind("127.0.0.2:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let d = gw_dir.clone();
    thread::spawn(move || contain::gateway::run(&d, [127, 0, 0, 2], proxy_port));
    let at = SocketAddr::from(([127, 0, 0, 2], web));
    let read_from = |addr: SocketAddr| -> Option<String> {
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        Some(out)
    };
    let wait_for = |want_open: bool| {
        for _ in 0..50 {
            let open = TcpStream::connect_timeout(&at, Duration::from_millis(200)).is_ok();
            if open == want_open {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("the forwarder did not follow the list (want open: {want_open})");
    };
    h.set_ports(&BTreeSet::from([web])).unwrap();
    wait_for(true);
    assert_eq!(read_from(at).unwrap(), format!("hello {web}\n"));
    h.set_ports(&BTreeSet::new()).unwrap();
    wait_for(false);
    assert!(gw_dir.join(GATEWAY_SOCKET).exists());
}
