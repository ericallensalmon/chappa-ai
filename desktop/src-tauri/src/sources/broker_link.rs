//! The app's loopback link that launched sources call their declared
//! credential broker services through (the protocol is
//! [`broker::source_link`]).
//!
//! One listener for every source, started the first time a source that
//! declares a `service:` need launches. Each such launch gets a secret of its
//! own ([`super::Sources::link_caller`] knows whose it is); the service's
//! token is added here, on the app's side, and never reaches the source.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use broker::engine::Broker;
use broker::source_link::{Caller, Callers, SourceLink};

use super::Sources;

/// The link's address, as `127.0.0.1:<port>`.
pub const ADDR_ENV: &str = "CHAPPA_BROKER_ADDR";
/// The launch's own secret, sent as the bearer token of every request.
pub const SECRET_ENV: &str = "CHAPPA_BROKER_SECRET";
/// The most requests served at once; more are closed unanswered, so a
/// source cannot hold every thread of the app.
const MAX_AT_ONCE: usize = 32;
/// How long the link waits for a request's head and body.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a call waiting for the person is asked about again.
const POLL: Duration = Duration::from_millis(500);

static BOUND: AtomicU16 = AtomicU16::new(0);
static STARTED: OnceLock<Result<SocketAddr, String>> = OnceLock::new();

/// The variables a launch that declares services gets: the link's address
/// and its own secret. Nothing else: no service token, no service address.
pub fn env(addr: &str, secret: &str) -> Vec<(String, String)> {
    vec![
        (ADDR_ENV.to_owned(), addr.to_owned()),
        (SECRET_ENV.to_owned(), secret.to_owned()),
    ]
}

/// The link's port once it listens (0 before): a port of the app's own,
/// which a source must not hand on.
pub fn bound_port() -> u16 {
    BOUND.load(Ordering::Relaxed)
}

/// The link's address, starting it the first time. Refused while the app's
/// credential broker is not running.
pub fn address(sources: &Sources) -> Result<String, String> {
    if crate::broker_app::installed().is_none() {
        return Err(
            "the app's credential broker is not running, so a source that declares a \
             `service:` need cannot be started"
                .to_owned(),
        );
    }
    let sources = sources.clone();
    STARTED
        .get_or_init(move || start(sources))
        .as_ref()
        .map(|a| a.to_string())
        .map_err(|e| format!("the app's link for sources' services is not listening: {e}"))
}

fn start(sources: Sources) -> Result<SocketAddr, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    BOUND.store(addr.port(), Ordering::Relaxed);
    let public = format!("http://{addr}");
    let running = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("source-broker-link".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                if running.fetch_add(1, Ordering::SeqCst) >= MAX_AT_ONCE {
                    running.fetch_sub(1, Ordering::SeqCst);
                    drop(conn);
                    continue;
                }
                let (sources, public, done) = (sources.clone(), public.clone(), running.clone());
                let spawned = std::thread::Builder::new()
                    .name("source-broker-call".into())
                    .spawn(move || {
                        serve(conn, &sources, &public);
                        done.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    running.fetch_sub(1, Ordering::SeqCst);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(addr)
}

struct ByLaunch<'a>(&'a Sources);

impl Callers for ByLaunch<'_> {
    fn caller(&self, bearer: &str) -> Option<Caller> {
        self.0.link_caller(bearer)
    }
}

fn serve(mut conn: TcpStream, sources: &Sources, public: &str) {
    let _ = conn.set_read_timeout(Some(READ_TIMEOUT));
    let _ = conn.set_write_timeout(Some(READ_TIMEOUT));
    let Some(broker): Option<Arc<Broker>> = crate::broker_app::installed() else {
        return;
    };
    let link = SourceLink {
        broker: &broker,
        public: public.to_owned(),
        poll: POLL,
    };
    match link.serve(&mut conn, &ByLaunch(sources)) {
        Ok(line) => log::info!("[sources] broker link: {line}"),
        Err(e) => log::warn!("[sources] broker link: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_is_given_the_links_address_and_its_own_secret_and_no_service_token() {
        let env = env("127.0.0.1:5", "s3cr3t");
        assert_eq!(
            env,
            vec![
                (ADDR_ENV.to_owned(), "127.0.0.1:5".to_owned()),
                (SECRET_ENV.to_owned(), "s3cr3t".to_owned()),
            ]
        );
    }
}
