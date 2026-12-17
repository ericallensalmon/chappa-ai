//! The forge hosts the person signs in to, and pull request addresses.
//!
//! A host is a kind (GitHub or Azure DevOps), the web and git host, the
//! REST API base, and how the app signs in there. Every request for a pull
//! request on that host goes to that API base and its git host only; a
//! pull request on a host not in the list is not opened.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::model::ForgeKind;

/// How the app signs in to a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SignIn {
    /// The forge's own command-line login (`gh` for GitHub, `az` for Azure
    /// DevOps), asked for a token when one is needed.
    Cli,
    /// A personal access token kept in the OS keychain.
    Token,
    /// No sign-in: public repositories only.
    None,
}

/// One forge host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeHost {
    pub kind: ForgeKind,
    /// The web and git host, lowercase, with a port when not the default:
    /// `github.com`, `git.example.com`, `dev.azure.com`.
    pub host: String,
    /// The REST API base: `https://api.github.com`, `https://<host>/api/v3`
    /// for an Enterprise Server, `https://dev.azure.com`.
    pub api_base: String,
    pub sign_in: SignIn,
    /// Azure DevOps: the organization the sign-in test asks about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
}

/// The hosts every install starts with.
pub fn default_hosts() -> Vec<ForgeHost> {
    vec![
        ForgeHost {
            kind: ForgeKind::Github,
            host: "github.com".into(),
            api_base: "https://api.github.com".into(),
            sign_in: SignIn::Cli,
            organization: None,
        },
        ForgeHost {
            kind: ForgeKind::Ado,
            host: "dev.azure.com".into(),
            api_base: "https://dev.azure.com".into(),
            sign_in: SignIn::Cli,
            organization: None,
        },
    ]
}

/// Whether `host` is a host name, optionally with `:port`, lowercase.
pub fn check_host_name(host: &str) -> Result<(), String> {
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (host, None),
    };
    let name_ok = !name.is_empty()
        && name.len() <= 253
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && !name.starts_with(['.', '-'])
        && !name.ends_with(['.', '-']);
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|n| n > 0));
    if name_ok && port_ok {
        Ok(())
    } else {
        Err(format!(
            "`{host}` is not a host name like github.com or git.example.com"
        ))
    }
}

/// `host[:port]` of a URL, lowercase.
pub fn host_of(url: &Url) -> Option<String> {
    let name = url.host_str()?.to_ascii_lowercase();
    Some(match url.port() {
        Some(p) => format!("{name}:{p}"),
        None => name,
    })
}

fn is_name_part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s != "."
        && s != ".."
        && !s.starts_with('-')
        && !s.chars().any(|c| c.is_control() || c == '/' || c == '\\')
}

impl ForgeHost {
    /// Check a host as the person entered it. The API base must be https
    /// (plain http only to this machine) on the host itself, or on
    /// `api.<host>` for GitHub, so a token for one host is never sent to
    /// another.
    pub fn check(&self) -> Result<(), String> {
        check_host_name(&self.host)?;
        let base = broker::http::check_base(&self.api_base)?;
        let api_host = host_of(&base).ok_or("the API base has no host")?;
        let same = api_host == self.host
            || (self.kind == ForgeKind::Github && api_host == format!("api.{}", self.host));
        if !same {
            return Err(format!(
                "the API base `{}` is not on {} (sign-in tokens go to the host they are for only)",
                self.api_base, self.host
            ));
        }
        if let Some(org) = &self.organization {
            if !is_name_part(org) || org.contains(' ') {
                return Err(format!("`{org}` is not an organization name"));
            }
        }
        Ok(())
    }

    /// The `https://<host>` every git fetch goes to.
    pub fn git_origin(&self) -> String {
        let scheme = if self.api_base.starts_with("http://") {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{}", self.host)
    }
}

/// A pull request: where it lives and its number.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrRef {
    pub kind: ForgeKind,
    pub host: String,
    /// `owner/name` (GitHub) or `organization/project/repository` (Azure
    /// DevOps).
    pub repo: String,
    pub number: u64,
}

impl PrRef {
    /// Check the parts: a host name, a repository path of the forge's
    /// shape, a number.
    pub fn check(&self) -> Result<(), String> {
        check_host_name(&self.host)?;
        let parts: Vec<&str> = self.repo.split('/').collect();
        let want = match self.kind {
            ForgeKind::Github => 2,
            ForgeKind::Ado => 3,
        };
        if parts.len() != want || !parts.iter().all(|p| is_name_part(p)) {
            return Err(format!(
                "`{}` is not a {} repository path",
                self.repo,
                self.kind.label()
            ));
        }
        if self.number == 0 {
            return Err("a pull request number starts at 1".to_owned());
        }
        Ok(())
    }

    /// The parts of the repository path.
    pub fn repo_parts(&self) -> Vec<&str> {
        self.repo.split('/').collect()
    }

    /// The key a pull request is known by (sessions, viewed marks).
    pub fn key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.kind.word(),
            self.host,
            self.repo,
            self.number
        )
    }
}

/// The pull request a web address names:
///
/// - GitHub: `https://<host>/<owner>/<repo>/pull/<n>` (anything after the
///   number, like `/files`, is ignored);
/// - Azure DevOps: `https://dev.azure.com/<org>/<project>/_git/<repo>/pullrequest/<n>`,
///   and the older `https://<org>.visualstudio.com/<project>/_git/<repo>/pullrequest/<n>`,
///   which is the same pull request on dev.azure.com.
pub fn parse_pr_url(text: &str) -> Result<PrRef, String> {
    let text = text.trim();
    let bad = || format!("`{text}` is not a GitHub or Azure DevOps pull request address");
    let url = Url::parse(text).map_err(|_| bad())?;
    if url.scheme() != "https" {
        return Err(bad());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("a pull request address carries no user name or password".to_owned());
    }
    let mut host = host_of(&url).ok_or_else(bad)?;
    let mut segs: Vec<String> = Vec::new();
    for s in url.path_segments().ok_or_else(bad)? {
        if s.is_empty() {
            continue;
        }
        let decoded = percent_decode(s).ok_or_else(bad)?;
        segs.push(decoded);
    }
    if let Some(org) = host.strip_suffix(".visualstudio.com") {
        if org.contains('.') || org.contains(':') || org.is_empty() {
            return Err(bad());
        }
        segs.insert(0, org.to_owned());
        host = "dev.azure.com".to_owned();
    }
    let number = |s: &str| -> Result<u64, String> {
        s.parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && !s.starts_with('0'))
            .ok_or_else(bad)
    };
    let r = if segs.len() >= 6 && segs[2] == "_git" && segs[4].eq_ignore_ascii_case("pullrequest") {
        PrRef {
            kind: ForgeKind::Ado,
            host,
            repo: format!("{}/{}/{}", segs[0], segs[1], segs[3]),
            number: number(&segs[5])?,
        }
    } else if segs.len() >= 4 && segs[2] == "pull" {
        PrRef {
            kind: ForgeKind::Github,
            host,
            repo: format!("{}/{}", segs[0], segs[1]),
            number: number(&segs[3])?,
        }
    } else {
        return Err(bad());
    };
    r.check().map_err(|_| bad())?;
    Ok(r)
}

/// `%XX` decoded; `None` when it is not UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The person's hosts, kept in a file of the app's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostList {
    pub hosts: Vec<ForgeHost>,
}

impl Default for HostList {
    fn default() -> Self {
        HostList {
            hosts: default_hosts(),
        }
    }
}

impl HostList {
    /// The list in `file`; the defaults when there is none. A file that
    /// does not parse is an error (not silently replaced).
    pub fn load(file: &Path) -> Result<HostList, String> {
        match fs::read_to_string(file) {
            Ok(text) => {
                let list: HostList =
                    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
                Ok(HostList {
                    hosts: list
                        .hosts
                        .into_iter()
                        .filter(|h| h.check().is_ok())
                        .collect(),
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HostList::default()),
            Err(e) => Err(format!("{}: {e}", file.display())),
        }
    }

    pub fn save(&self, file: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_file(file, text.as_bytes())
    }

    pub fn find(&self, kind: ForgeKind, host: &str) -> Option<&ForgeHost> {
        self.hosts.iter().find(|h| h.kind == kind && h.host == host)
    }

    /// Add `h`, or replace the entry of the same kind and host.
    pub fn upsert(&mut self, h: ForgeHost) -> Result<(), String> {
        h.check()?;
        match self
            .hosts
            .iter_mut()
            .find(|x| x.kind == h.kind && x.host == h.host)
        {
            Some(x) => *x = h,
            None => self.hosts.push(h),
        }
        Ok(())
    }

    pub fn remove(&mut self, kind: ForgeKind, host: &str) {
        self.hosts.retain(|h| !(h.kind == kind && h.host == host));
    }
}

/// Write `bytes` to `file` through a temporary file beside it, so a reader
/// never sees half a file.
pub fn write_file(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = file.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    stack_core::atomic_file::rename_over(&tmp, file).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", file.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_and_azure_devops_addresses_parse() {
        let r = parse_pr_url("https://github.com/o/r/pull/12/files").unwrap();
        assert_eq!(
            (r.kind, r.host.as_str(), r.repo.as_str(), r.number),
            (ForgeKind::Github, "github.com", "o/r", 12)
        );
        let r = parse_pr_url("https://git.example.com:8443/o/r/pull/3").unwrap();
        assert_eq!(r.host, "git.example.com:8443");
        let r = parse_pr_url("https://dev.azure.com/org/My%20Project/_git/repo/pullrequest/77")
            .unwrap();
        assert_eq!(
            (r.kind, r.host.as_str(), r.repo.as_str(), r.number),
            (ForgeKind::Ado, "dev.azure.com", "org/My Project/repo", 77)
        );
        let r = parse_pr_url("https://org.visualstudio.com/proj/_git/repo/pullrequest/5").unwrap();
        assert_eq!(
            (r.host.as_str(), r.repo.as_str()),
            ("dev.azure.com", "org/proj/repo")
        );
        for bad in [
            "http://github.com/o/r/pull/1",
            "https://github.com/o/r/issues/1",
            "https://github.com/o/r/pull/0",
            "https://github.com/o/r/pull/x",
            "https://user:pw@github.com/o/r/pull/1",
            "https://github.com/o/../pull/1",
            "not a url",
            "https://dev.azure.com/org/p/_git/r/pullrequest/01",
        ] {
            assert!(parse_pr_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_api_base_on_another_host_is_refused() {
        let mut h = default_hosts()[0].clone();
        h.check().unwrap();
        h.api_base = "https://evil.example.com".into();
        assert!(h.check().is_err());
        h.api_base = "http://api.github.com".into();
        assert!(h.check().is_err(), "plain http to a remote host");
        let ghes = ForgeHost {
            kind: ForgeKind::Github,
            host: "git.example.com".into(),
            api_base: "https://git.example.com/api/v3".into(),
            sign_in: SignIn::Token,
            organization: None,
        };
        ghes.check().unwrap();
        let mut ado = default_hosts()[1].clone();
        ado.api_base = "https://api.dev.azure.com".into();
        assert!(ado.check().is_err(), "the api. prefix is GitHub's only");
    }

    #[test]
    fn the_host_list_keeps_one_entry_per_host() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("forges.json");
        let mut list = HostList::load(&file).unwrap();
        assert_eq!(list.hosts.len(), 2);
        let mut gh = list.hosts[0].clone();
        gh.sign_in = SignIn::Token;
        list.upsert(gh).unwrap();
        assert_eq!(list.hosts.len(), 2);
        list.save(&file).unwrap();
        let back = HostList::load(&file).unwrap();
        assert_eq!(back.hosts[0].sign_in, SignIn::Token);
        let mut list = back;
        list.remove(ForgeKind::Ado, "dev.azure.com");
        assert_eq!(list.hosts.len(), 1);
    }
}
