//! The forwarder in a contained agent's gateway container (see
//! `contain::gateway`). Linux only: it runs inside a Linux container.
//!
//! `chappa-gateway [--dir DIR] [--proxy-port PORT]`: the app's socket and
//! port list are in DIR (a Linux host).
//! `chappa-gateway --app HOST:PORT --sockets DIR [--proxy-port PORT]`: the
//! app is reached over TCP with the secret in `CHAPPA_GATEWAY_SECRET`, and
//! the agent's sockets are served in DIR (the app runs outside the VM the
//! containers run in).
//! `chappa-gateway (--dir DIR | --app HOST:PORT) --model NAME:PORT`: a model
//! server's relay: it listens on PORT only and hands each connection to the
//! app as that approved model server.

#[cfg(unix)]
fn main() {
    use contain::gateway::{AppLink, SECRET_ENV};
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = || -> ! {
        eprintln!(
            "usage: chappa-gateway [--dir DIR | --app HOST:PORT --sockets DIR] [--proxy-port PORT]\n       \
             chappa-gateway [--dir DIR | --app HOST:PORT] --model NAME:PORT"
        );
        std::process::exit(2)
    };
    let mut dir = String::from(contain::plan::GATEWAY_DIR);
    let mut app: Option<String> = None;
    let mut sockets: Option<String> = None;
    let mut model: Option<(String, u16)> = None;
    let mut proxy = contain::plan::PROXY_PORT;
    let mut i = 0;
    while i < args.len() {
        match (args[i].as_str(), args.get(i + 1)) {
            ("--dir", Some(v)) => dir = v.clone(),
            ("--app", Some(v)) => app = Some(v.clone()),
            ("--sockets", Some(v)) => sockets = Some(v.clone()),
            ("--model", Some(v)) => {
                model = Some(contain::gateway::parse_model(v).unwrap_or_else(|| {
                    eprintln!("gateway: --model needs NAME:PORT");
                    std::process::exit(2)
                }))
            }
            ("--proxy-port", Some(v)) => {
                proxy = v.parse().unwrap_or_else(|_| {
                    eprintln!("gateway: --proxy-port needs a port");
                    std::process::exit(2)
                })
            }
            _ => usage(),
        }
        i += 2;
    }
    let link = match app {
        Some(addr) => {
            let secret = std::env::var(SECRET_ENV).unwrap_or_default();
            if secret.is_empty() {
                eprintln!("gateway: --app needs the link secret in {SECRET_ENV}");
                std::process::exit(2);
            }
            AppLink::Tcp { addr, secret }
        }
        None if sockets.is_some() => usage(),
        None => AppLink::Socket(std::path::PathBuf::from(&dir)),
    };
    if let Some((name, port)) = model {
        if sockets.is_some() {
            usage();
        }
        if let Err(e) = contain::gateway::run_model(link, &name, [0, 0, 0, 0], port) {
            eprintln!("gateway: {e}");
            std::process::exit(1);
        }
        return;
    }
    let sockets = sockets.map(std::path::PathBuf::from);
    if let Err(e) = contain::gateway::run_with(link, sockets.as_deref(), [0, 0, 0, 0], proxy) {
        eprintln!("gateway: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() {
    eprintln!("chappa-gateway runs inside a Linux container");
    std::process::exit(2);
}
