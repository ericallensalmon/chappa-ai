//! Sign-in tokens for forge hosts.
//!
//! A token comes from the forge's own command-line login (`gh auth token`,
//! `az account get-access-token`) or from a personal access token the
//! person put in the OS keychain (the credential broker's store). It lives
//! in this process only: it goes on a request to the host it is for, and
//! into the environment of the one git fetch from that host. No reply to
//! the window carries it, and every text that leaves here has it removed.

use std::collections::HashMap;
use std::io::Read as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use broker::secrets::SecretStore;

use crate::hosts::{ForgeHost, SignIn};
use crate::model::ForgeKind;

/// Where a token came from: it decides how it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A personal access token.
    Pat,
    /// A command-line login's token (an OAuth or Entra ID token).
    Cli,
}

/// A token. Its `Debug` never shows it, and it has no `Serialize`.
#[derive(Clone)]
pub struct Secret {
    value: String,
    pub source: Source,
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret({:?}, …)", self.source)
    }
}

/// The Azure DevOps resource an Entra ID token is asked for.
pub const ADO_RESOURCE: &str = "499b84ac-1321-427f-aa17-267ca6975798";

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

impl Secret {
    pub fn new(value: &str, source: Source) -> Result<Secret, String> {
        let value = broker::secrets::check_token(value)?.to_owned();
        Ok(Secret { value, source })
    }

    /// The token itself, for redacting texts.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// The `Authorization` value for the REST API.
    pub fn api_header(&self, kind: ForgeKind) -> String {
        match (kind, self.source) {
            (ForgeKind::Ado, Source::Pat) => {
                format!("Basic {}", b64(format!(":{}", self.value).as_bytes()))
            }
            _ => format!("Bearer {}", self.value),
        }
    }

    /// The `Authorization` value for git over https.
    pub fn git_header(&self, kind: ForgeKind) -> String {
        match (kind, self.source) {
            (ForgeKind::Github, _) => format!(
                "Basic {}",
                b64(format!("x-access-token:{}", self.value).as_bytes())
            ),
            (ForgeKind::Ado, Source::Pat) => {
                format!("Basic {}", b64(format!(":{}", self.value).as_bytes()))
            }
            (ForgeKind::Ado, Source::Cli) => format!("Bearer {}", self.value),
        }
    }

    /// `text` with the token, and the headers made from it, removed.
    pub fn redact(&self, text: &str) -> String {
        let mut out = broker::http::redact(text, &self.value);
        for kind in [ForgeKind::Github, ForgeKind::Ado] {
            for h in [self.api_header(kind), self.git_header(kind)] {
                if let Some(enc) = h.split_whitespace().nth(1) {
                    out = broker::http::redact(&out, enc);
                }
            }
        }
        out
    }
}

/// The keychain account a host's personal access token is kept under. The
/// `forge-sign-in:` prefix holds characters no broker service name has, so
/// the two never share an entry.
pub fn keychain_account(kind: ForgeKind, host: &str) -> String {
    format!("forge-sign-in:{}@{host}", kind.word())
}

/// The tokens for hosts.
pub trait Tokens: Send + Sync {
    /// The token to use for `host`, or `None` when it signs in with none.
    fn token(&self, host: &ForgeHost) -> Result<Option<Secret>, String>;
}

/// Tokens from the keychain and the command-line logins.
pub struct AppTokens {
    store: Arc<dyn SecretStore>,
    /// Command-line tokens, asked for at most every few minutes.
    cli: Mutex<HashMap<String, (Secret, Instant)>>,
}

/// How long a command-line token is reused before it is asked for again.
const CLI_REUSE: Duration = Duration::from_secs(300);
/// The longest a command-line login may take to answer.
const CLI_TIMEOUT: Duration = Duration::from_secs(30);

impl AppTokens {
    pub fn new(store: Arc<dyn SecretStore>) -> Self {
        AppTokens {
            store,
            cli: Mutex::new(HashMap::new()),
        }
    }

    /// Keep a personal access token for `host`.
    pub fn set_pat(&self, kind: ForgeKind, host: &str, token: &str) -> Result<(), String> {
        let token = broker::secrets::check_token(token)?;
        self.store.set(&keychain_account(kind, host), token)
    }

    pub fn clear_pat(&self, kind: ForgeKind, host: &str) -> Result<(), String> {
        self.store.clear(&keychain_account(kind, host))
    }

    /// Whether a personal access token is kept for `host` (never the token).
    pub fn has_pat(&self, kind: ForgeKind, host: &str) -> bool {
        matches!(self.store.get(&keychain_account(kind, host)), Ok(Some(_)))
    }

    /// Forget the command-line tokens (after a failed request, so the next
    /// one asks again).
    pub fn forget_cli(&self, host: &ForgeHost) {
        self.cli
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&keychain_account(host.kind, &host.host));
    }
}

impl Tokens for AppTokens {
    fn token(&self, host: &ForgeHost) -> Result<Option<Secret>, String> {
        match host.sign_in {
            SignIn::None => Ok(None),
            SignIn::Token => match self.store.get(&keychain_account(host.kind, &host.host))? {
                Some(t) => Secret::new(&t, Source::Pat).map(Some),
                None => Err(format!(
                    "no personal access token is kept for {}: add one in Settings, Credentials, Forges",
                    host.host
                )),
            },
            SignIn::Cli => {
                let key = keychain_account(host.kind, &host.host);
                if let Some((s, at)) = self
                    .cli
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&key)
                {
                    if at.elapsed() < CLI_REUSE {
                        return Ok(Some(s.clone()));
                    }
                }
                let s = cli_token(host)?;
                self.cli
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, (s.clone(), Instant::now()));
                Ok(Some(s))
            }
        }
    }
}

/// The program and arguments that print a host's command-line token.
pub fn cli_command(host: &ForgeHost) -> (String, Vec<String>) {
    match host.kind {
        ForgeKind::Github => (
            "gh".to_owned(),
            vec![
                "auth".into(),
                "token".into(),
                "--hostname".into(),
                host.host.clone(),
            ],
        ),
        ForgeKind::Ado => (
            // `az` is a batch file on Windows; its arguments here are fixed.
            if cfg!(windows) { "az.cmd" } else { "az" }.to_owned(),
            vec![
                "account".into(),
                "get-access-token".into(),
                "--resource".into(),
                ADO_RESOURCE.into(),
                "--query".into(),
                "accessToken".into(),
                "--output".into(),
                "tsv".into(),
            ],
        ),
    }
}

/// Ask the host's command-line login for a token.
fn cli_token(host: &ForgeHost) -> Result<Secret, String> {
    let (program, args) = cli_command(host);
    let mut cmd = Command::new(&program);
    stack_core::child_env::scrub(&mut cmd);
    stack_core::child_env::no_window(&mut cmd);
    cmd.args(&args)
        .env("GH_PROMPT_DISABLED", "1")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_ENTERPRISE_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let login = match host.kind {
        ForgeKind::Github => format!("gh auth login --hostname {}", host.host),
        ForgeKind::Ado => "az login".to_owned(),
    };
    let mut child = cmd.spawn().map_err(|e| {
        format!("`{program}` could not run ({e}): install it and run `{login}`, or keep a personal access token for {} instead", host.host)
    })?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if started.elapsed() > CLI_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("`{program}` did not answer in time"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("`{program}`: {e}")),
        }
    };
    let mut out = String::new();
    let mut err = String::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_string(&mut out);
    }
    if let Some(mut s) = child.stderr.take() {
        let _ = s.read_to_string(&mut err);
    }
    let token = out.trim();
    if !status.success() || token.is_empty() {
        let why = err.lines().next().unwrap_or("").trim();
        let why = broker::http::redact(why, token);
        return Err(format!(
            "`{program}` has no sign-in for {} ({why}); run `{login}`",
            host.host
        ));
    }
    Secret::new(token, Source::Cli)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_carry_the_token_the_way_each_forge_reads_it() {
        let pat = Secret::new("abc123", Source::Pat).unwrap();
        assert_eq!(pat.api_header(ForgeKind::Github), "Bearer abc123");
        // ":abc123"
        assert_eq!(pat.api_header(ForgeKind::Ado), "Basic OmFiYzEyMw==");
        assert_eq!(pat.git_header(ForgeKind::Ado), "Basic OmFiYzEyMw==");
        // "x-access-token:abc123"
        assert_eq!(
            pat.git_header(ForgeKind::Github),
            "Basic eC1hY2Nlc3MtdG9rZW46YWJjMTIz"
        );
        let cli = Secret::new("tok", Source::Cli).unwrap();
        assert_eq!(cli.git_header(ForgeKind::Ado), "Bearer tok");
        assert!(!format!("{pat:?}").contains("abc123"));
        let text = "a abc123 b OmFiYzEyMw== c eC1hY2Nlc3MtdG9rZW46YWJjMTIz";
        let red = pat.redact(text);
        assert!(
            !red.contains("abc123") && !red.contains("OmFiYzEyMw=="),
            "{red}"
        );
        assert!(!red.contains("eC1hY2Nlc3MtdG9rZW46YWJjMTIz"), "{red}");
    }

    #[test]
    fn a_kept_token_is_read_for_its_own_host_only() {
        let store = Arc::new(broker::secrets::MemoryStore::default());
        let tokens = AppTokens::new(store);
        let mut host = crate::hosts::default_hosts()[0].clone();
        host.sign_in = SignIn::Token;
        assert!(tokens.token(&host).is_err(), "none kept yet");
        tokens
            .set_pat(ForgeKind::Github, "github.com", "ghp_x1")
            .unwrap();
        assert!(tokens.has_pat(ForgeKind::Github, "github.com"));
        assert_eq!(tokens.token(&host).unwrap().unwrap().value(), "ghp_x1");
        let mut other = host.clone();
        other.host = "git.example.com".into();
        other.api_base = "https://git.example.com/api/v3".into();
        assert!(tokens.token(&other).is_err());
        host.sign_in = SignIn::None;
        assert!(tokens.token(&host).unwrap().is_none());
    }
}
