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

/// A server on `ip` (this host's own network address) that answers every
/// connection with `model <port>`.
fn model_server(ip: std::net::IpAddr) -> u16 {
    let l = TcpListener::bind(SocketAddr::new(ip, 0)).unwrap();
    let port = l.local_addr().unwrap().port();
    thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let _ = c.write_all(format!("model {port}\n").as_bytes());
        }
    });
    port
}

/// Ask the app's side for `MODEL name`; the whole answer.
fn ask_model(h: &GatewayHost, name: &str) -> String {
    let mut s = UnixStream::connect(h.socket().unwrap()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(format!("MODEL {name}\n").as_bytes()).unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

/// The app's side of a model server: `MODEL <name>` reaches exactly the
/// approved host and port while the name is approved; another name, the
/// same host's other port, a name that now resolves to another class of
/// address (loopback, public) are refused; removing the endpoint cuts it.
/// The relay listens on its one port and hands each connection over as its
/// model server. Runs against this host's own network address (a private
/// one on the CI runners and the test box).
#[test]
fn the_app_reaches_only_the_approved_model_server_and_stops_when_it_is_removed() {
    use contain::models::{class_of, AddrClass, ModelEndpoint};
    let Some(ip) = contain::machine::primary_address().filter(|ip| class_of(*ip).is_some()) else {
        eprintln!("skipped: this host has no network address to stand in for a model server");
        return;
    };
    let class = class_of(ip).unwrap();
    let other_class = if class == AddrClass::Private {
        "8.8.8.8"
    } else {
        "10.0.0.1"
    };
    let dir = tempfile::tempdir().unwrap();
    let model = model_server(ip);
    let same_host_other_port = model_server(ip);
    let ep = |name: &str, host: &str| ModelEndpoint {
        name: name.into(),
        host: host.into(),
        port: model,
        class,
    };
    let mut cfg = HostConfig::new(dir.path().join("gw"), Vec::new(), BTreeSet::new());
    // Names: `lan.test` resolves to the server, `moved.test` to loopback,
    // `away.test` to the other class; addresses resolve as written.
    let other: std::net::IpAddr = other_class.parse().unwrap();
    cfg.resolve = Arc::new(move |h: &str, p: u16| {
        let at = match h {
            "lan.test" => ip,
            "moved.test" => std::net::IpAddr::from([127, 0, 0, 1]),
            "away.test" => other,
            literal => literal
                .parse()
                .map_err(|_| std::io::Error::other("no such name"))?,
        };
        Ok(vec![SocketAddr::new(at, p)])
    });
    cfg.models = vec![
        ep("models", &ip.to_string()),
        ep("named", "lan.test"),
        ep("moved", "moved.test"),
        ep("away", "away.test"),
    ];
    let h = GatewayHost::start(cfg).unwrap();
    // The approved server, by address and by name (the negative control).
    assert_eq!(ask_model(&h, "models"), format!("OK\nmodel {model}\n"));
    assert_eq!(ask_model(&h, "named"), format!("OK\nmodel {model}\n"));
    // A name not approved; a name that now resolves to this computer or to
    // the other class of address.
    assert!(ask_model(&h, "other").contains("not approved"));
    assert!(ask_model(&h, "moved").starts_with("NO "));
    assert!(ask_model(&h, "away").contains("was approved as"));
    // The same host's other port is nothing the gateway forwards: not as a
    // stack port, not as a model server.
    assert!(ask_port(&h, same_host_other_port).starts_with("NO "));
    assert!(h
        .reached()
        .iter()
        .any(|(k, _)| k.starts_with("models.chappa")));

    // The relay: listens on its one port, hands every connection over.
    let relay_port = {
        let l = TcpListener::bind("127.0.0.3:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let link = contain::gateway::AppLink::Socket(dir.path().join("gw"));
    thread::spawn(move || contain::gateway::run_model(link, "models", [127, 0, 0, 3], relay_port));
    let at = SocketAddr::from(([127, 0, 0, 3], relay_port));
    let read_at = || -> Option<String> {
        let mut s = TcpStream::connect_timeout(&at, Duration::from_secs(1)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        Some(out)
    };
    let mut first = None;
    for _ in 0..50 {
        first = read_at();
        if first.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(first.unwrap(), format!("model {model}\n"));

    // Removed: the next connection is refused, through the relay too.
    h.set_models(&[]);
    assert!(ask_model(&h, "models").contains("not approved"));
    assert_eq!(read_at().unwrap_or_default(), "");
    assert!(h.models().is_empty());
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
