//! The forwarder in a contained agent's gateway container (see
//! `contain::gateway`). Linux only: it runs inside a Linux container.

#[cfg(unix)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut dir = String::from(contain::plan::GATEWAY_DIR);
    let mut proxy = contain::plan::PROXY_PORT;
    let mut i = 0;
    while i < args.len() {
        match (args[i].as_str(), args.get(i + 1)) {
            ("--dir", Some(v)) => dir = v.clone(),
            ("--proxy-port", Some(v)) => {
                proxy = v.parse().unwrap_or_else(|_| {
                    eprintln!("gateway: --proxy-port needs a port");
                    std::process::exit(2)
                })
            }
            _ => {
                eprintln!("usage: chappa-gateway [--dir DIR] [--proxy-port PORT]");
                std::process::exit(2)
            }
        }
        i += 2;
    }
    if let Err(e) = contain::gateway::run(std::path::Path::new(&dir), [0, 0, 0, 0], proxy) {
        eprintln!("gateway: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(unix))]
fn main() {
    eprintln!("chappa-gateway runs inside a Linux container");
    std::process::exit(2);
}
