//! A GitHub App as a service's credential.
//!
//! Instead of a person's token or a CLI login, a service may act as a
//! GitHub App: its pull requests and reviews are then the app's bot's, so
//! the person is the reviewer, and with branch protection that requires a
//! review an agent cannot merge its own work.
//!
//! - The app's private key is imported once in Settings (behind the
//!   person's key), kept in the OS keychain as bytes and never shown again.
//! - Each call gets an installation token: the broker signs a short JSON web
//!   token with the key (RS256, issued a minute back, valid at most ten
//!   minutes), asks GitHub for the installation on the call's repository
//!   (or uses the configured one) and for a token limited to that
//!   repository, and keeps the token until five minutes before it expires.
//! - The token goes with that one call only: in the `Authorization` header
//!   of an HTTP call, or in the environment of one CLI call (`GH_TOKEN`,
//!   `GH_ENTERPRISE_TOKEN` for an enterprise host). It is removed from
//!   everything that comes back and from the audit log, like any token.
//! - Requests to GitHub follow no redirect, and use the app's own
//!   `HTTPS_PROXY` / `NO_PROXY` like the HTTP transport.

use std::collections::HashMap;
use std::io::Read as _;
use std::sync::Mutex;
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::call::Call;
use crate::policy::Installation;

/// The host a GitHub App lives on unless a service names another.
pub const DEFAULT_HOST: &str = "github.com";
/// The signed request is issued this far back, for clocks that run ahead.
pub const JWT_BACKDATE_SECS: u64 = 60;
/// And expires this long after now: issued-to-expiry stays within GitHub's
/// ten minutes.
pub const JWT_AHEAD_SECS: u64 = 540;
/// A kept installation token is used until this long before it expires.
pub const REFRESH_MARGIN_SECS: u64 = 300;
/// An installation found for a repository is remembered this long.
const INSTALLATION_TTL_SECS: u64 = 3600;
/// The longest key text accepted.
pub const MAX_KEY_TEXT: usize = 16 * 1024;
const TIMEOUT_SECS: u64 = 30;
const REPLY_CAP: u64 = 1024 * 1024;
const API_VERSION: &str = "2022-11-28";

/// What a call that names no repository is told when the installation is
/// found by repository.
pub const NEED_REPO: &str = "this service finds the app's installation by repository: name it (`--repo owner/repo`, or a `/repos/{owner}/{repo}/…` path), or set `installation:` to the installation's id";

fn is_loopback(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((n, p)) if p.bytes().all(|b| b.is_ascii_digit()) => n,
        _ => host,
    };
    name == "localhost" || name == "127.0.0.1"
}

/// Check a host as written: a host name, optionally with `:port`.
pub fn check_host(host: &str) -> Result<(), String> {
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (host, None),
    };
    let name_ok = !name.is_empty()
        && name.len() <= 253
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && !name.starts_with(['.', '-']);
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|n| n > 0));
    if name_ok && port_ok {
        Ok(())
    } else {
        Err(format!(
            "githubApp host `{host}` is a host name like github.com or git.example.com"
        ))
    }
}

/// The REST API base for `host`: `https://api.github.com` for github.com,
/// `https://<host>/api/v3` for an enterprise server (plain http only for
/// this machine, like every service base).
pub fn api_base(host: &str) -> String {
    if host == DEFAULT_HOST {
        "https://api.github.com".to_owned()
    } else if is_loopback(host) {
        format!("http://{host}/api/v3")
    } else {
        format!("https://{host}/api/v3")
    }
}

/// The variables that hand a token to the `gh` program for one call:
/// `GH_TOKEN` for github.com, `GH_ENTERPRISE_TOKEN` (and the host) for an
/// enterprise server.
pub fn cli_env(host: &str, token: &str) -> Vec<(String, String)> {
    if host == DEFAULT_HOST {
        vec![("GH_TOKEN".into(), token.into())]
    } else {
        vec![
            ("GH_ENTERPRISE_TOKEN".into(), token.into()),
            ("GH_HOST".into(), host.into()),
        ]
    }
}

// ---- the key -------------------------------------------------------------------

/// Load a private key kept as DER (PKCS#1, as GitHub hands it out, or
/// PKCS#8).
pub fn load_key(der: &[u8]) -> Result<RsaKeyPair, String> {
    RsaKeyPair::from_der(der)
        .or_else(|_| RsaKeyPair::from_pkcs8(der))
        .map_err(|e| format!("the key is not an RSA private key that can sign: {e}"))
}

/// The key as the person gives it (the `.pem` file GitHub downloads, or its
/// text pasted), as DER, checked to be a usable RSA key.
pub fn key_from_text(text: &str) -> Result<Vec<u8>, String> {
    let text = text.trim();
    if text.len() > MAX_KEY_TEXT {
        return Err("that is too long for a private key".to_owned());
    }
    if text.contains("ENCRYPTED") {
        return Err(
            "the key is protected by a passphrase: use the .pem file GitHub gave you, as it is"
                .to_owned(),
        );
    }
    // Read as one string, not by lines: a key pasted into a one-line field
    // loses its line breaks.
    const BEGIN: &str = "-----BEGIN ";
    let start = text.find(BEGIN).ok_or(
        "not a private key: choose the .pem file GitHub gave you, or paste its whole text",
    )?;
    let rest = &text[start + BEGIN.len()..];
    let label_end = rest.find("-----").ok_or("not a private key")?;
    let label = &rest[..label_end];
    if label != "RSA PRIVATE KEY" && label != "PRIVATE KEY" {
        return Err("not an RSA private key: a GitHub App's key is one".to_owned());
    }
    let rest = &rest[label_end + 5..];
    let end = format!("-----END {label}-----");
    let body = &rest[..rest
        .find(&end)
        .ok_or("the key's text is cut short: its END line is missing")?];
    if body.contains(':') {
        return Err("the key carries headers (is it protected by a passphrase?)".to_owned());
    }
    let b64: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let der = STANDARD
        .decode(b64.as_bytes())
        .map_err(|_| "the key's text is damaged (not base64)".to_owned())?;
    load_key(&der)?;
    Ok(der)
}

/// A short fingerprint of the key's public half: what the person reads to
/// tell keys apart, and what an approval of an import covers.
pub fn fingerprint(der: &[u8]) -> Result<String, String> {
    let kp = load_key(der)?;
    let h = Sha256::digest(kp.public().as_ref());
    Ok(h.iter().take(8).map(|b| format!("{b:02x}")).collect())
}

/// The JSON web token that authenticates the app itself: RS256, issued
/// [`JWT_BACKDATE_SECS`] before `now`, expiring [`JWT_AHEAD_SECS`] after it,
/// issued by `app_id`.
pub fn jwt(app_id: u64, der: &[u8], now: u64) -> Result<String, String> {
    let kp = load_key(der)?;
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = json!({
        "iat": now.saturating_sub(JWT_BACKDATE_SECS),
        "exp": now + JWT_AHEAD_SECS,
        "iss": app_id.to_string(),
    });
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).map_err(|e| e.to_string())?);
    let input = format!("{header}.{payload}");
    let mut sig = vec![0u8; kp.public().modulus_len()];
    kp.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        input.as_bytes(),
        &mut sig,
    )
    .map_err(|_| "signing the app's request failed".to_owned())?;
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig)))
}

// ---- which repository a call is for -----------------------------------------------

/// A repository a call names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Repo {
    pub owner: String,
    pub name: String,
}

impl Repo {
    fn parse(text: &str) -> Result<Repo, String> {
        let parts: Vec<&str> = text.split('/').collect();
        // `owner/repo`, or `host/owner/repo` as gh also takes it.
        let (owner, name) = match parts.as_slice() {
            [o, n] | [_, o, n] => (*o, n.strip_suffix(".git").unwrap_or(n)),
            _ => return Err(format!("`{text}` is not owner/repo")),
        };
        let ok = |s: &str| {
            !s.is_empty()
                && s.len() <= 100
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        if ok(owner) && ok(name) {
            Ok(Repo {
                owner: owner.to_owned(),
                name: name.to_owned(),
            })
        } else {
            Err(format!("`{text}` is not owner/repo"))
        }
    }

    fn key(&self) -> String {
        format!("{}/{}", self.owner, self.name).to_ascii_lowercase()
    }
}

/// The repository `call` names, if any: `--repo`/`-R` (or `repo <verb>
/// owner/repo`) for the `gh` program, `/repos/{owner}/{repo}/…` for the API.
pub fn repo_of(call: &Call) -> Result<Option<Repo>, String> {
    match call {
        Call::Cli { argv } => {
            let mut found: Option<&str> = None;
            let mut i = 0;
            while i < argv.len() {
                let a = argv[i].as_str();
                let value = if a == "--repo" || a == "-R" {
                    i += 1;
                    Some(
                        argv.get(i)
                            .map(String::as_str)
                            .ok_or("`--repo` needs owner/repo")?,
                    )
                } else {
                    a.strip_prefix("--repo=")
                };
                if let Some(v) = value {
                    if found.is_some_and(|f| f != v) {
                        return Err("the call names two repositories".to_owned());
                    }
                    found = Some(v);
                }
                i += 1;
            }
            if found.is_none() && argv.first().map(String::as_str) == Some("repo") {
                found = argv
                    .get(2)
                    .map(String::as_str)
                    .filter(|a| !a.starts_with('-'));
            }
            found.map(Repo::parse).transpose()
        }
        Call::Http { segments, .. } => match segments.as_slice() {
            [first, owner, name, ..] if first == "repos" => {
                Repo::parse(&format!("{owner}/{name}")).map(Some)
            }
            _ => Ok(None),
        },
    }
}

// ---- talking to GitHub --------------------------------------------------------------

fn redact_all(text: &str, secrets: &[&str]) -> String {
    secrets
        .iter()
        .fold(text.to_owned(), |t, s| crate::http::redact(&t, s))
}

/// One request to the app's API, authenticated as `auth` (`Bearer <jwt>`).
/// Answers the status and the JSON body (null when it is not JSON).
fn request(
    method: &str,
    url: &str,
    auth: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let parsed = url::Url::parse(url).map_err(|e| format!("`{url}`: {e}"))?;
    let proxy = crate::http::proxy_for(&parsed, &|n| std::env::var(n).ok())?;
    let proxy = match &proxy {
        Some(p) => Some(
            ureq::Proxy::new(p)
                .map_err(|_| "the proxy in HTTPS_PROXY cannot be used".to_owned())?,
        ),
        None => None,
    };
    let agent = crate::http::agent_for(
        &parsed,
        proxy,
        "credential-broker",
        crate::http::Waits {
            total: Some(Duration::from_secs(TIMEOUT_SECS)),
            ..crate::http::Waits::default()
        },
    );
    let mut headers = vec![
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", API_VERSION),
        ("Authorization", auth),
    ];
    let bytes = match body {
        Some(b) => {
            headers.push(("Content-Type", "application/json"));
            Some(serde_json::to_vec(b).map_err(|e| e.to_string())?)
        }
        None => None,
    };
    let resp = match crate::http::run(&agent, method, url, &headers, bytes.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            let secret = auth.split_whitespace().last().unwrap_or_default();
            return Err(redact_all(
                &format!("GitHub could not be reached: {e}"),
                &[secret],
            ));
        }
    };
    let status = resp.status().as_u16();
    let mut buf = Vec::new();
    resp.into_body()
        .into_reader()
        .take(REPLY_CAP)
        .read_to_end(&mut buf)
        .map_err(|e| format!("reading GitHub's answer: {e}"))?;
    Ok((status, serde_json::from_slice(&buf).unwrap_or(Value::Null)))
}

/// GitHub's own words about a refusal, short and without control
/// characters.
fn their_message(v: &Value) -> String {
    v.get("message")
        .and_then(Value::as_str)
        .map(|m| {
            let m: String = m.chars().filter(|c| !c.is_control()).take(200).collect();
            format!(" (GitHub says: {m})")
        })
        .unwrap_or_default()
}

fn refused(status: u16, what: &str, v: &Value) -> String {
    let why = match status {
        401 => "GitHub did not accept the app's signed request: check the app id and that the key is the app's current private key".to_owned(),
        403 => format!("GitHub refused {what}: the app lacks a permission it needs, or the request was rate limited"),
        404 => format!("GitHub found no {what}"),
        422 => format!("GitHub refused {what}: the installation does not include that repository"),
        s => format!("GitHub answered {s} to {what}"),
    };
    format!("{why}{}", their_message(v))
}

/// Which app, with which key, against which API.
pub struct App<'a> {
    /// The service the token is for (tokens are kept per service).
    pub service: &'a str,
    pub host: &'a str,
    pub app_id: u64,
    pub key: &'a [u8],
    pub installation: Installation,
}

impl App<'_> {
    fn api(&self) -> String {
        api_base(self.host)
    }
}

/// An installation token.
#[derive(Debug, Clone)]
pub struct Minted {
    pub token: String,
    pub expires_at: u64,
    pub installation: u64,
}

/// What a test of the app found: its name, where it is installed, and the
/// installation a token was made for. Never the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestReport {
    pub app_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_slug: Option<String>,
    /// The accounts the app is installed on.
    pub accounts: Vec<String>,
    /// The installation a token was made for.
    pub installation: u64,
    pub tested_utc: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TokenKey {
    service: String,
    host: String,
    app_id: u64,
    installation: u64,
    repo: Option<String>,
}

/// The installations found by repository: (host, app id, owner/repo) →
/// (installation id, until when it is trusted).
type Installs = HashMap<(String, u64, String), (u64, u64)>;

/// Mints installation tokens and keeps each until shortly before it
/// expires.
#[derive(Default)]
pub struct Minter {
    tokens: Mutex<HashMap<TokenKey, Minted>>,
    installations: Mutex<Installs>,
}

impl Minter {
    /// A token for `app`, limited to `repo` when the call names one.
    pub fn token(&self, app: &App, repo: Option<&Repo>, now: u64) -> Result<Minted, String> {
        let installation = match app.installation {
            Installation::Id(n) => n,
            Installation::Auto => self.installation_for(app, repo.ok_or(NEED_REPO)?, now)?,
        };
        let key = TokenKey {
            service: app.service.to_owned(),
            host: app.host.to_owned(),
            app_id: app.app_id,
            installation,
            repo: repo.map(Repo::key),
        };
        if let Some(m) = self.tokens().get(&key) {
            if m.expires_at > now + REFRESH_MARGIN_SECS {
                return Ok(m.clone());
            }
        }
        let jwt = jwt(app.app_id, app.key, now)?;
        let body = match repo {
            Some(r) => json!({ "repositories": [r.name] }),
            None => json!({}),
        };
        let url = format!(
            "{}/app/installations/{installation}/access_tokens",
            app.api()
        );
        let (status, v) = request("POST", &url, &format!("Bearer {jwt}"), Some(&body))?;
        let what = match repo {
            Some(r) => format!(
                "a token for {}/{} from installation {installation}",
                r.owner, r.name
            ),
            None => format!("a token from installation {installation}"),
        };
        if status == 404 {
            return Err(format!(
                "GitHub knows no installation {installation} of this app{}",
                their_message(&v)
            ));
        }
        if !(200..300).contains(&status) {
            return Err(redact_all(&refused(status, &what, &v), &[&jwt]));
        }
        let token = v
            .get("token")
            .and_then(Value::as_str)
            .filter(|t| t.len() >= 8 && !t.chars().any(|c| c.is_whitespace() || c.is_control()))
            .ok_or("GitHub's answer held no usable token")?
            .to_owned();
        let expires_at = v
            .get("expires_at")
            .and_then(Value::as_str)
            .and_then(crate::audit::parse_rfc3339)
            .ok_or("GitHub's answer did not say when the token expires")?;
        let minted = Minted {
            token,
            expires_at,
            installation,
        };
        let mut tokens = self.tokens();
        tokens.retain(|_, m| m.expires_at > now);
        tokens.insert(key, minted.clone());
        Ok(minted)
    }

    fn installation_for(&self, app: &App, repo: &Repo, now: u64) -> Result<u64, String> {
        let key = (app.host.to_owned(), app.app_id, repo.key());
        if let Some((id, until)) = self.installs().get(&key) {
            if *until > now {
                return Ok(*id);
            }
        }
        let jwt = jwt(app.app_id, app.key, now)?;
        let url = format!(
            "{}/repos/{}/{}/installation",
            app.api(),
            crate::call::encode_segment(&repo.owner),
            crate::call::encode_segment(&repo.name)
        );
        let (status, v) = request("GET", &url, &format!("Bearer {jwt}"), None)?;
        if status == 404 {
            return Err(format!(
                "the app is not installed on {}/{}: install it there from the app's page on GitHub{}",
                repo.owner,
                repo.name,
                their_message(&v)
            ));
        }
        if !(200..300).contains(&status) {
            return Err(redact_all(
                &refused(
                    status,
                    &format!("the installation on {}/{}", repo.owner, repo.name),
                    &v,
                ),
                &[&jwt],
            ));
        }
        let id = v
            .get("id")
            .and_then(Value::as_u64)
            .ok_or("GitHub's answer named no installation")?;
        self.installs()
            .insert(key, (id, now + INSTALLATION_TTL_SECS));
        Ok(id)
    }

    /// Check the app end to end: GitHub knows it by this key, where it is
    /// installed, and that a token can be made (for the configured
    /// installation, or the first one). The token is kept like any other,
    /// never reported.
    pub fn test(&self, app: &App, now: u64) -> Result<TestReport, String> {
        let jwt = jwt(app.app_id, app.key, now)?;
        let bearer = format!("Bearer {jwt}");
        let (status, me) = request("GET", &format!("{}/app", app.api()), &bearer, None)?;
        if !(200..300).contains(&status) {
            return Err(redact_all(&refused(status, "the app", &me), &[&jwt]));
        }
        let (status, list) = request(
            "GET",
            &format!("{}/app/installations?per_page=100", app.api()),
            &bearer,
            None,
        )?;
        if !(200..300).contains(&status) {
            return Err(redact_all(
                &refused(status, "the app's installations", &list),
                &[&jwt],
            ));
        }
        let installs: Vec<(u64, String)> = list
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|i| {
                        Some((
                            i.get("id")?.as_u64()?,
                            i.pointer("/account/login")?.as_str()?.to_owned(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let chosen = match app.installation {
            Installation::Id(n) => installs
                .iter()
                .find(|(id, _)| *id == n)
                .map(|(id, _)| *id)
                .ok_or(format!("installation {n} is not one of this app's"))?,
            Installation::Auto => installs
                .first()
                .map(|(id, _)| *id)
                .ok_or("the app is not installed anywhere yet: install it on a repository from its page on GitHub")?,
        };
        let pinned = App {
            installation: Installation::Id(chosen),
            ..*app
        };
        self.token(&pinned, None, now)?;
        let text = |k: &str| -> Option<String> {
            me.get(k)
                .and_then(Value::as_str)
                .map(|s| s.chars().filter(|c| !c.is_control()).take(100).collect())
        };
        Ok(TestReport {
            app_id: app.app_id,
            app_name: text("name"),
            app_slug: text("slug"),
            accounts: installs.into_iter().map(|(_, a)| a).collect(),
            installation: chosen,
            tested_utc: now,
        })
    }

    /// Every token kept for `service`, to keep them out of what goes back.
    pub fn tokens_of(&self, service: &str) -> Vec<String> {
        self.tokens()
            .iter()
            .filter(|(k, _)| k.service == service)
            .map(|(_, m)| m.token.clone())
            .collect()
    }

    /// Drop what is kept for `service` (its key changed or was removed).
    pub fn forget(&self, service: &str) {
        self.tokens().retain(|k, _| k.service != service);
    }

    fn tokens(&self) -> std::sync::MutexGuard<'_, HashMap<TokenKey, Minted>> {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn installs(&self) -> std::sync::MutexGuard<'_, Installs> {
        self.installations.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};

    fn hex_key(text: &str) -> Vec<u8> {
        let h: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
            .collect()
    }

    fn key_a() -> Vec<u8> {
        hex_key(include_str!("../tests/fixtures/test-app-a.der.hex"))
    }

    fn key_b() -> Vec<u8> {
        hex_key(include_str!("../tests/fixtures/test-app-b.der.hex"))
    }

    /// The key as a `.pem` file holds it. The label is put together here so
    /// this source never holds a key-shaped block.
    fn pem(der: &[u8], label: &str) -> String {
        let b64 = STANDARD.encode(der);
        let mut out = format!("-----BEGIN {label}-----\n");
        for chunk in b64.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(chunk).unwrap());
            out.push('\n');
        }
        out.push_str(&format!("-----END {label}-----\n"));
        out
    }

    const RSA_LABEL: &str = concat!("RSA PRIVATE", " KEY");

    fn verifies(jwt: &str, der: &[u8]) -> bool {
        let (input, sig) = jwt.rsplit_once('.').unwrap();
        let sig = URL_SAFE_NO_PAD.decode(sig).unwrap();
        let kp = load_key(der).unwrap();
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, kp.public().as_ref())
            .verify(input.as_bytes(), &sig)
            .is_ok()
    }

    fn part(jwt: &str, i: usize) -> Value {
        let p = jwt.split('.').nth(i).unwrap();
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).unwrap()).unwrap()
    }

    #[test]
    fn the_apps_signed_request_is_rs256_by_its_key_short_lived_and_issued_by_the_app() {
        let now = 1_800_000_000;
        let t = jwt(4242, &key_a(), now).unwrap();
        assert_eq!(t.split('.').count(), 3);
        assert_eq!(part(&t, 0), json!({"alg": "RS256", "typ": "JWT"}));
        let claims = part(&t, 1);
        assert_eq!(claims["iss"], "4242");
        let iat = claims["iat"].as_u64().unwrap();
        let exp = claims["exp"].as_u64().unwrap();
        assert_eq!(iat, now - 60, "issued a minute back");
        assert!(
            exp > now && exp - iat <= 600,
            "at most ten minutes: {claims}"
        );
        assert!(verifies(&t, &key_a()), "signed by the app's key");
        // Negative controls: another key's signature, or claims changed
        // after signing, do not verify.
        assert!(!verifies(&t, &key_b()));
        let mut parts: Vec<&str> = t.split('.').collect();
        let forged = URL_SAFE_NO_PAD.encode(br#"{"iat":0,"exp":9999999999,"iss":"4242"}"#);
        parts[1] = &forged;
        assert!(!verifies(&parts.join("."), &key_a()));
    }

    #[test]
    fn a_key_is_taken_from_its_pem_text_and_anything_else_is_refused() {
        let der = key_a();
        assert_eq!(key_from_text(&pem(&der, RSA_LABEL)).unwrap(), der);
        // Pasted with stray spaces and Windows line ends.
        let pasted = format!("  {}  ", pem(&der, RSA_LABEL).replace('\n', "\r\n"));
        assert_eq!(key_from_text(&pasted).unwrap(), der);
        // Pasted into a one-line field, which drops the line breaks.
        let one_line = pem(&der, RSA_LABEL).replace('\n', "");
        assert_eq!(key_from_text(&one_line).unwrap(), der);
        assert_eq!(fingerprint(&der).unwrap().len(), 16);
        assert_ne!(fingerprint(&der).unwrap(), fingerprint(&key_b()).unwrap());
        let full = pem(&der, RSA_LABEL);
        for bad in [
            String::new(),
            "ghp_notakey".to_owned(),
            pem(&der, concat!("PUBLIC", " KEY")),
            pem(&der, concat!("ENCRYPTED PRIVATE", " KEY")),
            full[..full.len() / 2].to_owned(),
            pem(&der[..600], RSA_LABEL),
            full.replace("MII", "M!I"),
        ] {
            assert!(key_from_text(&bad).is_err(), "{bad:.40}");
        }
    }

    #[test]
    fn the_api_and_the_cli_variables_follow_the_host() {
        assert_eq!(api_base("github.com"), "https://api.github.com");
        assert_eq!(
            api_base("git.example.com"),
            "https://git.example.com/api/v3"
        );
        assert_eq!(api_base("127.0.0.1:8080"), "http://127.0.0.1:8080/api/v3");
        assert_eq!(
            cli_env("github.com", "t1"),
            [("GH_TOKEN".to_owned(), "t1".to_owned())]
        );
        let e = cli_env("git.example.com", "t2");
        assert!(e.contains(&("GH_ENTERPRISE_TOKEN".into(), "t2".into())));
        assert!(e.contains(&("GH_HOST".into(), "git.example.com".into())));
        assert!(!e.iter().any(|(k, _)| k == "GH_TOKEN"));
        for ok in ["github.com", "git.example.com", "localhost:3000"] {
            assert!(check_host(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "GitHub.com",
            "https://github.com",
            "a b",
            "x:0",
            "x/y",
            ".x",
        ] {
            assert!(check_host(bad).is_err(), "{bad}");
        }
    }

    fn cli(words: &str) -> Call {
        Call::cli(words.split(' ').map(str::to_owned).collect()).unwrap()
    }

    #[test]
    fn the_repository_comes_from_the_calls_own_words() {
        let r = |o: &str, n: &str| {
            Some(Repo {
                owner: o.into(),
                name: n.into(),
            })
        };
        assert_eq!(repo_of(&cli("pr view 1 --repo o/r")).unwrap(), r("o", "r"));
        assert_eq!(repo_of(&cli("pr view 1 -R o/r")).unwrap(), r("o", "r"));
        assert_eq!(repo_of(&cli("pr view 1 --repo=o/r")).unwrap(), r("o", "r"));
        assert_eq!(
            repo_of(&cli("pr view 1 --repo github.com/o/r")).unwrap(),
            r("o", "r")
        );
        assert_eq!(repo_of(&cli("repo view o/r")).unwrap(), r("o", "r"));
        assert_eq!(repo_of(&cli("pr list")).unwrap(), None);
        let http = Call::http("GET", "/repos/o/r/pulls/3", None).unwrap();
        assert_eq!(repo_of(&http).unwrap(), r("o", "r"));
        assert_eq!(
            repo_of(&Call::http("GET", "/user", None).unwrap()).unwrap(),
            None
        );
        for bad in [
            "pr view 1 --repo o",
            "pr view 1 --repo ../r",
            "pr view 1 --repo o/r --repo x/y",
            "pr view 1 --repo",
        ] {
            assert!(repo_of(&cli(bad)).is_err(), "{bad}");
        }
    }
}
