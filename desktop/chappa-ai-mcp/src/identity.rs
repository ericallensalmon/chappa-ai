//! Proving the control surface is the real app BEFORE the bearer token is
//! sent to it.
//!
//! ## Why
//! The app listens on a fixed loopback port. Any local user can bind that
//! port first (the app then only logs its bind failure), and a client that
//! simply connects and sends `Authorization: Bearer <token>` would hand the
//! token to whoever holds the port, then feed that program's answers to an
//! agent as tool results.
//!
//! ## Which tokens
//! The app accepts more than one token: the person's (in the token file)
//! and one per agent it spawned (handed to the agent in its environment,
//! kept by the app only as a SHA-256 digest). The check has to work for
//! each of them, so everything is keyed by the token's digest
//! `D = SHA-256(token)`, which the app holds for every live token, never by
//! the token itself.
//!
//! ## Scheme
//! 1. On a successful bind the app writes `<app-config>/control_endpoint`
//!    (owner-only, beside the token): `{addr, nonce, pid}` — the address it
//!    actually bound and a fresh random nonce for this run.
//! 2. The client connects (to the endpoint file's `addr`, or to a configured
//!    URL) and on that connection asks
//!    `GET /identity?challenge=<32 random bytes, hex>&key_id=<hex>` WITHOUT
//!    any credentials, where
//!    `key_id = first 16 bytes of BLAKE3-keyed(Kid, challenge)` and
//!    `Kid = BLAKE3-derive_key(KEY_ID_CONTEXT, D)`.
//! 3. The app computes `key_id` for the challenge under each live token's
//!    digest. For the one that matches it answers `{addr, nonce, proof}`
//!    where `proof = BLAKE3-keyed(K, challenge \0 addr \0 nonce)` and
//!    `K = BLAKE3-derive_key(PROOF_CONTEXT, D)`. When none matches it
//!    answers the same fields with a proof under a key only it knows, the
//!    same proof each time the same question is asked, so the answer does
//!    not say whether a token is live.
//! 4. The client recomputes the proof from its own token, and (with an
//!    endpoint file) checks `addr`/`nonce` equal the file's. Only then does
//!    it send the real request — with the token — on the SAME connection.
//!
//! Why this does not leak the token: what travels before the server has
//! proved itself is the challenge and a key id that is a MAC of that fresh
//! challenge under a key derived from the digest. It is new on every
//! connection (nothing links one session to the next), it cannot be turned
//! back into the digest or the token, and it is not a credential: the app
//! accepts only the token as a bearer. A program without the token's digest
//! cannot compute a proof for a fresh, unpredictable challenge, and it
//! cannot replay one it collected earlier (each challenge is new). The proof
//! covers the address the server is bound to, and the client checks it
//! against the endpoint file's, so a program on the port cannot relay the
//! challenge to a real instance listening somewhere else and pass that
//! instance's answer off as its own. With a configured URL that address
//! check is skipped (behind a proxy the app's address is not the URL's); an
//! agent token still cannot be relayed to another run of the app, because
//! each run mints its own agent tokens and knows no other run's. Keeping the
//! real request on the verified connection closes the gap a second
//! connection would open (the app exiting and the port being taken in
//! between).
//!
//! The server, for its part, answers this route for anyone: the proof is
//! keyed with a domain-separated key derived from the digest, so asking it
//! to sign chosen challenges reveals nothing usable as a bearer credential.

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ToolError;

/// The unauthenticated route that answers the challenge.
pub const IDENTITY_PATH: &str = "/identity";
/// The endpoint file the app writes beside the token on each successful bind.
pub const ENDPOINT_FILE: &str = "control_endpoint";
/// BLAKE3 key-derivation contexts: each binds its derived key to one use.
/// A change to the construction bumps the version in both, and the app and
/// this crate always ship together.
const PROOF_CONTEXT: &str = "chappa-ai control-surface identity proof v2";
const KEY_ID_CONTEXT: &str = "chappa-ai control-surface identity key id v2";
/// Challenge length in bytes (sent as hex).
pub const CHALLENGE_BYTES: usize = 32;
/// Key id length in bytes (sent as hex): enough that two live tokens never
/// share one, short because it only picks a key and authenticates nothing.
pub const KEY_ID_BYTES: usize = 16;
/// The identity reply is tiny; anything bigger is not the app.
const MAX_IDENTITY_REPLY: usize = 16 * 1024;
/// A program on the port that stalls instead of answering is given this
/// long, not the full tool-call read timeout.
const IDENTITY_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// SHA-256 of a token: the form the app keeps every token it accepts in.
pub type TokenDigest = [u8; 32];

/// The digest of a token as presented (surrounding whitespace is not part
/// of a token: the app trims a presented bearer the same way).
pub fn token_digest(token: &str) -> TokenDigest {
    Sha256::digest(token.trim().as_bytes()).into()
}

/// Which key the client asks the app to prove with, for this challenge
/// only (hex).
pub fn key_id(digest: &TokenDigest, challenge: &str) -> String {
    let key = blake3::derive_key(KEY_ID_CONTEXT, digest);
    let mac = blake3::keyed_hash(&key, challenge.as_bytes());
    hex(&mac.as_bytes()[..KEY_ID_BYTES])
}

/// The proof for `challenge` (hex) under the token whose digest is
/// `digest`, given the address the app is bound to and its per-run nonce.
/// Shared by the app and the client so the two can never disagree on the
/// construction.
pub fn proof_for_digest(digest: &TokenDigest, challenge: &str, addr: &str, nonce: &str) -> String {
    let key = blake3::derive_key(PROOF_CONTEXT, digest);
    let mut hasher = blake3::Hasher::new_keyed(&key);
    hasher.update(challenge.as_bytes());
    hasher.update(&[0]);
    hasher.update(addr.as_bytes());
    hasher.update(&[0]);
    hasher.update(nonce.as_bytes());
    hasher.finalize().to_hex().to_string()
}

/// [`proof_for_digest`] from the token itself (what a client holds).
pub fn identity_proof(token: &str, challenge: &str, addr: &str, nonce: &str) -> String {
    proof_for_digest(&token_digest(token), challenge, addr, nonce)
}

/// The value of `name` in a raw query string (`a=1&b=2`), `None` when
/// absent. The identity values are plain hex, so nothing is decoded.
pub fn query_value<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then_some(v)
    })
}

/// Whether `s` is a well-formed challenge (exactly [`CHALLENGE_BYTES`] as
/// lowercase hex). The app refuses anything else.
pub fn is_valid_challenge(s: &str) -> bool {
    is_lower_hex(s, CHALLENGE_BYTES)
}

/// Whether `s` is a well-formed key id (exactly [`KEY_ID_BYTES`] as
/// lowercase hex). The app refuses anything else.
pub fn is_valid_key_id(s: &str) -> bool {
    is_lower_hex(s, KEY_ID_BYTES)
}

fn is_lower_hex(s: &str, bytes: usize) -> bool {
    s.len() == bytes * 2
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the endpoint file says about the running app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub addr: String,
    pub nonce: String,
    pub pid: Option<u64>,
}

impl Endpoint {
    /// The file's JSON form (what the app writes).
    pub fn to_json(&self) -> String {
        serde_json::json!({"addr": self.addr, "nonce": self.nonce, "pid": self.pid}).to_string()
    }
}

/// Read and validate the endpoint file. A missing file means no app has
/// bound its control surface (or an app too old to write one is running);
/// the error says both, and the token is never sent anywhere.
pub fn read_endpoint_file(path: &Path) -> Result<Endpoint, ToolError> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        ToolError::Unreachable(format!(
            "no endpoint file at {} ({e}); the app writes it each time its control surface starts \
             (an app older than this server never writes it: update the app)",
            path.display()
        ))
    })?;
    let bad = |why: &str| {
        ToolError::Untrusted(format!(
            "endpoint file {} is unusable: {why}",
            path.display()
        ))
    };
    let value: Value = serde_json::from_str(&text).map_err(|_| bad("not JSON"))?;
    let addr = value["addr"]
        .as_str()
        .ok_or_else(|| bad("no addr"))?
        .to_owned();
    let nonce = value["nonce"]
        .as_str()
        .ok_or_else(|| bad("no nonce"))?
        .to_owned();
    let parsed: SocketAddr = addr.parse().map_err(|_| bad("addr is not ip:port"))?;
    // The app only ever binds loopback; anything else in the file was not
    // written by it.
    if !parsed.ip().is_loopback() {
        return Err(bad("addr is not a loopback address"));
    }
    if nonce.is_empty() {
        return Err(bad("empty nonce"));
    }
    Ok(Endpoint {
        addr,
        nonce,
        pid: value["pid"].as_u64(),
    })
}

/// A fresh challenge from the OS RNG. An RNG failure is an error, never a
/// predictable fallback (a predictable challenge would let a program collect
/// answers from the real app ahead of time and replay them later).
pub fn new_challenge() -> Result<String, ToolError> {
    let mut bytes = [0u8; CHALLENGE_BYTES];
    getrandom::fill(&mut bytes)
        .map_err(|e| ToolError::Untrusted(format!("no randomness for the challenge: {e}")))?;
    Ok(hex(&bytes))
}

/// A connection the identity check and the request travel on: TCP to the
/// app's loopback address, or (inside a contained agent) the per-agent
/// Unix socket the app mounted.
pub trait Conn: std::io::Read + Write {
    /// Who answers, for messages.
    fn describe(&self) -> Option<String>;
    fn current_read_timeout(&self) -> Option<Duration>;
    fn limit_reads(&self, timeout: Duration);
}

impl Conn for TcpStream {
    fn describe(&self) -> Option<String> {
        self.peer_addr().ok().map(|a| a.to_string())
    }
    fn current_read_timeout(&self) -> Option<Duration> {
        self.read_timeout().ok().flatten()
    }
    fn limit_reads(&self, timeout: Duration) {
        let _ = self.set_read_timeout(Some(timeout));
    }
}

#[cfg(unix)]
impl Conn for std::os::unix::net::UnixStream {
    fn describe(&self) -> Option<String> {
        self.peer_addr()
            .ok()
            .and_then(|a| a.as_pathname().map(|p| p.display().to_string()))
    }
    fn current_read_timeout(&self) -> Option<Duration> {
        self.read_timeout().ok().flatten()
    }
    fn limit_reads(&self, timeout: Duration) {
        let _ = self.set_read_timeout(Some(timeout));
    }
}

/// Run the challenge on an open connection. `expected` = the endpoint file's
/// record (the address and run the answer must describe); `None` = an
/// explicitly configured URL, where only the proof itself is checked (a
/// proxy in front of the app reports the app's own address, not the URL's).
///
/// On success the connection is ready for the authenticated request and the
/// verified `(addr, nonce)` is returned. Nothing token-bearing has been
/// written to the socket either way.
pub fn verify_connection<S: Conn>(
    stream: &mut S,
    host_header: &str,
    prefix: &str,
    token: &str,
    expected: Option<&Endpoint>,
) -> Result<(String, String), ToolError> {
    let where_ = stream.describe().unwrap_or_else(|| host_header.to_owned());
    let challenge = new_challenge()?;
    let digest = token_digest(token);
    let key = key_id(&digest, &challenge);
    // Capped, never raised: a caller that already set a shorter read
    // timeout on the stream keeps it.
    let cap = match stream.current_read_timeout() {
        Some(t) if t < IDENTITY_READ_TIMEOUT => t,
        _ => IDENTITY_READ_TIMEOUT,
    };
    stream.limit_reads(cap);
    let req = format!(
        "GET {prefix}{IDENTITY_PATH}?challenge={challenge}&key_id={key} HTTP/1.1\r\nHost: {host_header}\r\nContent-Length: 0\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| ToolError::Unreachable(format!("{where_}: {e}")))?;
    let (status, body) = read_one_reply(stream).map_err(|why| {
        ToolError::Untrusted(format!(
            "the program at {where_} did not answer the identity check ({why})"
        ))
    })?;
    if status != 200 {
        return Err(ToolError::Untrusted(format!(
            "the program at {where_} answered {status} to the identity check: either something other than \
             chappa-ai holds the port, or the app is older than this server (update the app)"
        )));
    }
    let value: Value = serde_json::from_slice(&body).map_err(|_| {
        ToolError::Untrusted(format!(
            "the program at {where_} sent a malformed identity answer"
        ))
    })?;
    let field = |k: &str| value[k].as_str().unwrap_or("").to_owned();
    let (addr, nonce, proof) = (field("addr"), field("nonce"), field("proof"));
    let want = proof_for_digest(&digest, &challenge, &addr, &nonce);
    if !constant_time_eq(want.as_bytes(), proof.as_bytes()) {
        return Err(ToolError::Untrusted(format!(
            "the program at {where_} could not prove it holds the control token: another program may be \
             holding the port, the token file belongs to a different app config, or this is an agent \
             token the app no longer holds (its row closed, or the app restarted)"
        )));
    }
    if let Some(ep) = expected {
        if addr != ep.addr || nonce != ep.nonce {
            return Err(ToolError::Untrusted(format!(
                "the app at {where_} proved itself for {addr} (run {nonce}), not the endpoint file's \
                 {} (run {}): the endpoint file is stale or the answer was relayed",
                ep.addr, ep.nonce
            )));
        }
    }
    Ok((addr, nonce))
}

/// Connect to the endpoint file's address and verify it — the app's own
/// check, on a failed bind, of whether an existing endpoint file belongs to a
/// live instance (keep it) or a dead run (remove it). Never sends the token.
pub fn probe_endpoint(
    endpoint_file: &Path,
    token: &str,
    connect_timeout: Duration,
) -> Result<Endpoint, ToolError> {
    let ep = read_endpoint_file(endpoint_file)?;
    let addr: SocketAddr = ep
        .addr
        .parse()
        .map_err(|_| ToolError::Untrusted(format!("bad endpoint addr {}", ep.addr)))?;
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout)
        .map_err(|e| ToolError::Unreachable(format!("{addr}: {e}")))?;
    let _ = stream.set_write_timeout(Some(connect_timeout));
    verify_connection(&mut stream, &ep.addr, "", token, Some(&ep))?;
    Ok(ep)
}

/// Read exactly one reply off a keep-alive connection, bounded by
/// [`MAX_IDENTITY_REPLY`]. The server writes nothing past this reply until
/// the next request, so any leftover byte means something other than the
/// app is talking, and the connection is not used for the token.
fn read_one_reply<S: std::io::Read>(stream: &mut S) -> Result<(u16, Vec<u8>), String> {
    let mut buffered = Vec::new();
    let reply = crate::http::read_response(stream, &mut buffered, MAX_IDENTITY_REPLY)
        .map_err(|e| e.to_string())?;
    if !buffered.is_empty() {
        return Err("unexpected bytes after the reply".into());
    }
    Ok((reply.status, reply.body))
}

/// Compare without stopping at the first difference.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proof_depends_on_every_input() {
        let base = identity_proof("tok", "c", "127.0.0.1:1", "n");
        assert_eq!(base.len(), 64);
        assert_eq!(base, identity_proof("tok", "c", "127.0.0.1:1", "n"));
        assert_ne!(base, identity_proof("tok2", "c", "127.0.0.1:1", "n"));
        assert_ne!(base, identity_proof("tok", "d", "127.0.0.1:1", "n"));
        assert_ne!(base, identity_proof("tok", "c", "127.0.0.1:2", "n"));
        assert_ne!(base, identity_proof("tok", "c", "127.0.0.1:1", "m"));
        // The separators keep field boundaries unambiguous.
        assert_ne!(
            identity_proof("tok", "ab", "c", "n"),
            identity_proof("tok", "a", "bc", "n")
        );
    }

    #[test]
    fn the_proof_is_keyed_by_the_tokens_digest() {
        let digest = token_digest("tok");
        assert_eq!(
            digest,
            token_digest("  tok\n"),
            "a presented token is trimmed"
        );
        assert_eq!(
            identity_proof("tok", "c", "a", "n"),
            proof_for_digest(&digest, "c", "a", "n")
        );
        assert_ne!(
            proof_for_digest(&digest, "c", "a", "n"),
            proof_for_digest(&token_digest("tok2"), "c", "a", "n")
        );
    }

    #[test]
    fn a_key_id_is_per_token_and_per_challenge_and_shows_no_key() {
        let (a, b) = (token_digest("tok-a"), token_digest("tok-b"));
        let c1 = "ab".repeat(CHALLENGE_BYTES);
        let c2 = "cd".repeat(CHALLENGE_BYTES);
        let id = key_id(&a, &c1);
        assert!(is_valid_key_id(&id), "{id}");
        assert_eq!(id, key_id(&a, &c1));
        assert_ne!(id, key_id(&b, &c1), "another token, another id");
        assert_ne!(id, key_id(&a, &c2), "another challenge, another id");
        // Neither the digest nor the proof key shows in it.
        assert!(!hex(&a).contains(&id));
        assert!(!hex(&blake3::derive_key(PROOF_CONTEXT, &a)).contains(&id));
        assert!(!is_valid_key_id(&id.to_uppercase()));
        assert!(!is_valid_key_id(&c1));
    }

    #[test]
    fn query_values_are_matched_by_whole_name() {
        let q = "challenge=ab&key_id=cd";
        assert_eq!(query_value(q, "challenge"), Some("ab"));
        assert_eq!(query_value(q, "key_id"), Some("cd"));
        assert_eq!(query_value(q, "id"), None);
        assert_eq!(query_value("xchallenge=ab", "challenge"), None);
        assert_eq!(query_value("", "challenge"), None);
    }

    #[test]
    fn challenges_are_fresh_and_well_formed() {
        let a = new_challenge().unwrap();
        let b = new_challenge().unwrap();
        assert!(is_valid_challenge(&a), "{a}");
        assert_ne!(a, b);
        assert!(!is_valid_challenge("abc"));
        assert!(!is_valid_challenge(&a.to_uppercase()));
    }

    #[test]
    fn endpoint_files_must_name_a_loopback_address() {
        let dir = std::env::temp_dir().join(format!("chappa-ai-mcp-ep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(ENDPOINT_FILE);
        std::fs::write(&path, r#"{"addr":"10.0.0.5:8324","nonce":"n"}"#).unwrap();
        assert!(matches!(
            read_endpoint_file(&path),
            Err(ToolError::Untrusted(_))
        ));
        std::fs::write(&path, "garbage").unwrap();
        assert!(matches!(
            read_endpoint_file(&path),
            Err(ToolError::Untrusted(_))
        ));
        std::fs::write(&path, r#"{"addr":"127.0.0.1:8324","nonce":"n","pid":7}"#).unwrap();
        let ep = read_endpoint_file(&path).unwrap();
        assert_eq!(
            ep,
            Endpoint {
                addr: "127.0.0.1:8324".into(),
                nonce: "n".into(),
                pid: Some(7)
            }
        );
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(
            read_endpoint_file(&path),
            Err(ToolError::Unreachable(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
