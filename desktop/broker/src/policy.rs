//! Services and rules: the baseline a project file declares (`broker:` in
//! `chappa.yml`, under the project's trust) and the person's own layer.
//!
//! ```yaml
//! broker:
//!   services:
//!     boards:
//!       pack: devops                 # the app's descriptions for its calls
//!       http:
//!         base: https://dev.example.com/my-org
//!         auth: basic                # bearer (default) | basic | header
//!       cli:
//!         program: az
//!         login: [login]
//!         profile_env: [TOOL_CONFIG_DIR]
//!       rules:
//!         - allow: GET /{project}/_apis/wit/workitems/{id:number}
//!           say: Read work item {id}
//!         - gate: PATCH /{project}/_apis/wit/workitems/{id:number}
//!           kind: change
//!         - deny: repos delete *
//! ```
//!
//! A rule is `allow:`, `gate:` or `deny:` with one pattern: `METHOD /path`
//! for HTTP, otherwise the CLI's arguments (the program is the service's).
//! See [`crate::pattern`] for the pattern words.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::call::{Call, Kind};
use crate::pattern::{Captures, Pattern};

/// What a rule does with a call it matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Allow,
    Gate,
    Deny,
}

impl Effect {
    pub fn as_str(self) -> &'static str {
        match self {
            Effect::Allow => "allow",
            Effect::Gate => "gate",
            Effect::Deny => "deny",
        }
    }
}

/// How the token goes with a request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    /// `Authorization: Bearer <token>`.
    #[default]
    Bearer,
    /// `Authorization: Basic base64(<user>:<token>)` (`user` may be empty).
    Basic,
    /// The token alone in the header `header:` names.
    Header,
    /// `Authorization: token <token>` (GitHub's own form; what a GitHub
    /// App's installation token always goes as).
    Token,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpDef {
    /// `https://host[:port][/prefix]`; `http://` only for a loopback host or,
    /// once the person allows it, one on their own network.
    pub base: String,
    #[serde(default)]
    pub auth: Auth,
    /// The user for `auth: basic` (empty when the service takes the token
    /// alone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The header for `auth: header`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// Seconds a request may take (default 30, at most 300).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CliDef {
    /// The program's name, looked up on PATH, or its full path.
    pub program: String,
    /// The arguments that log the CLI in, run in a terminal the person
    /// watches (never by a call).
    #[serde(default)]
    pub login: Vec<String>,
    /// Variables the CLI reads its config folder from, each pointed at the
    /// broker's own profile folder for this service. Home-folder variables
    /// point there too, whatever this says.
    #[serde(default)]
    pub profile_env: Vec<String>,
    /// Seconds a call may run (default 60, at most 600).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Bytes of output kept per stream (default 1 MiB, at most 16 MiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cap: Option<usize>,
}

/// Reserved for fetch and push through the broker; declared and shown,
/// not yet reachable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitDef {
    pub host: String,
}

/// Which installation of a GitHub App a call's token comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InstallationDef {
    /// The installation's id.
    Id(u64),
    /// `auto`: the installation on the repository the call names.
    Word(String),
}

/// Which installation, checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installation {
    Auto,
    Id(u64),
}

/// A GitHub App as the service's credential, instead of a token or a CLI
/// login: the broker signs a short request with the app's private key
/// (imported in Settings, kept in the OS keychain) and gets a short-lived
/// installation token for each call. The app's id is the person's: it is
/// kept with the key in Settings, and a project file may name it only to
/// pin which app the key must belong to.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GithubAppDef {
    /// The app the imported key must belong to (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<u64>,
    /// `auto` (default) or an installation id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation: Option<InstallationDef>,
    /// `github.com` (default) or a GitHub Enterprise Server host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl GithubAppDef {
    /// The host, lowercase (`github.com` when not given).
    pub fn host(&self) -> String {
        self.host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or(crate::githubapp::DEFAULT_HOST)
            .to_ascii_lowercase()
    }

    pub fn installation(&self) -> Result<Installation, String> {
        match &self.installation {
            None => Ok(Installation::Auto),
            Some(InstallationDef::Word(w)) if w == "auto" => Ok(Installation::Auto),
            Some(InstallationDef::Id(n)) if *n > 0 => Ok(Installation::Id(*n)),
            Some(other) => Err(format!(
                "githubApp installation is `auto` or an installation id, not {other:?}"
            )),
        }
    }
}

/// One rule as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<String>,
    /// A plain-language sentence; `{name}` takes a named capture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
}

/// One service as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<CliDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitDef>,
    /// A GitHub App in place of a token or a CLI login.
    #[serde(default, rename = "githubApp", skip_serializing_if = "Option::is_none")]
    pub github_app: Option<GithubAppDef>,
    #[serde(default)]
    pub rules: Vec<RuleDef>,
}

/// The `broker:` section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrokerSection {
    #[serde(default)]
    pub services: IndexMap<String, ServiceDef>,
}

/// A rule, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub effect: Effect,
    pub transport: &'static str,
    pub pattern: Pattern,
    /// The rule as written (`allow: <this>`).
    pub text: String,
    pub say: Option<String>,
    pub kind: Option<Kind>,
}

/// A service, parsed and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub def: ServiceDef,
    pub rules: Vec<Rule>,
}

/// Whether `name` is a usable service name: lowercase letters, digits,
/// `-` and `_`, starting with a letter or digit, at most 40.
pub fn valid_service_name(name: &str) -> bool {
    let mut c = name.chars();
    matches!(c.next(), Some(f) if f.is_ascii_lowercase() || f.is_ascii_digit())
        && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && name.len() <= 40
}

const METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

/// Parse a rule's pattern text: `METHOD /path` (the method may be a
/// `{A|B}` choice or `*`) for HTTP, otherwise CLI words.
pub fn parse_rule_text(text: &str) -> Result<(&'static str, Pattern), String> {
    let text = text.trim();
    let mut words = text.split_whitespace();
    let first = words.next().ok_or("an empty rule")?;
    let second = words.next();
    let is_method = METHODS.contains(&first)
        || first == "*"
        || (first.starts_with('{')
            && first.ends_with('}')
            && first[1..first.len() - 1]
                .rsplit(':')
                .next()
                .is_some_and(|b| b.split('|').all(|m| METHODS.contains(&m))));
    if is_method && second.is_some_and(|s| s.starts_with('/')) {
        if words.next().is_some() {
            return Err(format!("`{text}`: an HTTP rule is `METHOD /path`"));
        }
        let path = second.unwrap_or("/");
        let mut pat_words = vec![first.to_owned()];
        let inner = path.trim_start_matches('/');
        let inner = inner.strip_suffix('/').unwrap_or(inner);
        if !inner.is_empty() {
            for seg in inner.split('/') {
                if seg.is_empty() {
                    return Err(format!("`{text}`: the path has an empty segment"));
                }
                pat_words.push(seg.to_owned());
            }
        }
        if pat_words.iter().any(|w| w == "." || w == "..") {
            return Err(format!("`{text}`: no `.` or `..` segments"));
        }
        return Ok(("http", Pattern::parse(&pat_words)?));
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    Ok(("cli", Pattern::parse(&words)?))
}

impl Rule {
    pub fn parse(def: &RuleDef) -> Result<Rule, String> {
        let set: Vec<(Effect, &String)> = [
            (Effect::Allow, def.allow.as_ref()),
            (Effect::Gate, def.gate.as_ref()),
            (Effect::Deny, def.deny.as_ref()),
        ]
        .into_iter()
        .filter_map(|(e, t)| t.map(|t| (e, t)))
        .collect();
        let [(effect, text)] = set.as_slice() else {
            return Err("a rule has exactly one of allow:, gate: or deny:".to_owned());
        };
        let (transport, pattern) = parse_rule_text(text)?;
        Ok(Rule {
            effect: *effect,
            transport,
            pattern,
            text: text.trim().to_owned(),
            say: def.say.clone(),
            kind: def.kind,
        })
    }

    /// Whether this rule matches `call`, with its captures.
    pub fn matches(&self, call: &Call) -> Option<Captures> {
        if self.transport != call.transport() {
            return None;
        }
        self.pattern.matches(&call.words())
    }
}

fn check_header_name(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 64
        && h.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn check_env_name(n: &str) -> bool {
    let mut c = n.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphabetic() || f == '_')
        && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && n.len() <= 64
}

impl Service {
    /// Check a service as written.
    pub fn parse(name: &str, def: &ServiceDef) -> Result<Service, String> {
        if !valid_service_name(name) {
            return Err(format!(
                "`{name}`: a service name is lowercase letters, digits, `-` and `_`"
            ));
        }
        if def.http.is_none() && def.cli.is_none() && def.git.is_none() {
            return Err(format!("{name}: a service needs http:, cli: or git:"));
        }
        if let Some(h) = &def.http {
            crate::http::check_service_base(&h.base).map_err(|e| format!("{name}: {e}"))?;
            if h.auth == Auth::Header && !h.header.as_deref().is_some_and(check_header_name) {
                return Err(format!("{name}: auth: header needs a header name"));
            }
            if h.user
                .as_deref()
                .is_some_and(|u| u.contains([':', '\r', '\n']))
            {
                return Err(format!("{name}: the user may not hold `:` or a line break"));
            }
        }
        if let Some(c) = &def.cli {
            if c.program.trim().is_empty() || c.program.contains('\0') {
                return Err(format!("{name}: cli needs a program"));
            }
            if let Some(bad) = c.profile_env.iter().find(|n| !check_env_name(n)) {
                return Err(format!("{name}: `{bad}` is not a variable name"));
            }
        }
        if let Some(app) = &def.github_app {
            check_github_app(name, def, app)?;
        }
        if let Some(p) = &def.pack {
            if crate::catalog::pack(p).is_none() {
                return Err(format!("{name}: no service pack is called `{p}`"));
            }
        }
        let rules = def
            .rules
            .iter()
            .map(|r| Rule::parse(r).map_err(|e| format!("{name}: {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        for r in &rules {
            if r.transport == "http" && def.http.is_none() {
                return Err(format!(
                    "{name}: `{}` is an HTTP rule but the service has no http:",
                    r.text
                ));
            }
            if r.transport == "cli" && def.cli.is_none() {
                return Err(format!(
                    "{name}: `{}` is a CLI rule but the service has no cli:",
                    r.text
                ));
            }
        }
        Ok(Service {
            name: name.to_owned(),
            def: def.clone(),
            rules,
        })
    }
}

/// A GitHub App needs a transport to be used with, and its installation
/// token goes only to the app's own API host: an HTTP base elsewhere would
/// carry the token to another host.
fn check_github_app(name: &str, def: &ServiceDef, app: &GithubAppDef) -> Result<(), String> {
    if def.http.is_none() && def.cli.is_none() {
        return Err(format!(
            "{name}: githubApp needs http: (the API) or cli: (the gh program) to be used with"
        ));
    }
    let host = app.host();
    crate::githubapp::check_host(&host).map_err(|e| format!("{name}: {e}"))?;
    app.installation().map_err(|e| format!("{name}: {e}"))?;
    if app.app_id == Some(0) {
        return Err(format!("{name}: githubApp appId is a positive number"));
    }
    if let Some(h) = &def.http {
        let api = crate::githubapp::api_base(&host);
        if crate::http::origin_of(&h.base) != crate::http::origin_of(&api) {
            return Err(format!(
                "{name}: with githubApp on {host} the http base is on {api} (the app's token goes there only)"
            ));
        }
        if h.auth != Auth::Bearer || h.user.is_some() || h.header.is_some() {
            return Err(format!(
                "{name}: with githubApp the token goes as `Authorization: token …`; leave auth:, user: and header: out"
            ));
        }
    }
    Ok(())
}

/// A project's baseline, parsed from the value of its `broker:` key. A
/// section that does not parse yields its error; the caller treats that
/// as no baseline at all (nothing is allowed by a broken file).
pub fn parse_section(value: &stack_core::yaml::Value) -> Result<Vec<Service>, String> {
    let section: BrokerSection =
        stack_core::yaml::from_value(value.clone()).map_err(|e| format!("broker: {e}"))?;
    section
        .services
        .iter()
        .map(|(n, d)| Service::parse(n, d))
        .collect()
}

/// The lines a trust prompt shows for a `broker:` section: each service
/// with where it reaches, then each rule as written. Shown exactly as
/// written, control characters as glyphs.
pub fn trust_lines(value: &stack_core::yaml::Value) -> Vec<String> {
    let vis = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
            .collect()
    };
    let section: BrokerSection = match stack_core::yaml::from_value(value.clone()) {
        Ok(s) => s,
        Err(e) => return vec![format!("broker: does not parse, so it allows nothing: {e}")],
    };
    let mut out = Vec::new();
    for (name, def) in &section.services {
        let mut line = format!("broker service {}:", vis(name));
        if let Some(h) = &def.http {
            line.push_str(&format!(" http {}", vis(&h.base)));
        }
        if let Some(c) = &def.cli {
            line.push_str(&format!(" cli {}", vis(&c.program)));
        }
        if let Some(g) = &def.git {
            line.push_str(&format!(" git {}", vis(&g.host)));
        }
        if let Some(a) = &def.github_app {
            line.push_str(&format!(" as a GitHub App on {}", vis(&a.host())));
            if let Some(id) = a.app_id {
                line.push_str(&format!(" (app {id})"));
            }
            if let Some(InstallationDef::Id(n)) = &a.installation {
                line.push_str(&format!(" installation {n}"));
            }
        }
        for r in &def.rules {
            for (e, t) in [("allow", &r.allow), ("gate", &r.gate), ("deny", &r.deny)] {
                if let Some(t) = t {
                    line.push_str(&format!("\n    {e}: {}", vis(t)));
                }
            }
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(s: &str) -> stack_core::yaml::Value {
        stack_core::yaml::from_str(s).unwrap()
    }

    #[test]
    fn a_section_parses_into_services_and_rules() {
        let v = yaml(
            r#"
services:
  boards:
    http: { base: "https://dev.example.com/org", auth: basic }
    cli: { program: az, login: [login], profile_env: [TOOL_CONFIG_DIR] }
    rules:
      - allow: GET /{project}/_apis/wit/workitems/{id:number}
        say: Read work item {id}
      - gate: "{PATCH|PUT} /{project}/_apis/wit/workitems/{id:number}"
        kind: change
      - deny: repos delete *
"#,
        );
        let s = parse_section(&v).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].rules.len(), 3);
        assert_eq!(s[0].rules[0].transport, "http");
        assert_eq!(s[0].rules[1].effect, Effect::Gate);
        assert_eq!(s[0].rules[2].transport, "cli");
        let call = Call::http("GET", "/p/_apis/wit/workitems/7", None).unwrap();
        assert_eq!(
            s[0].rules[0].matches(&call),
            Some(vec![
                ("project".into(), "p".into()),
                ("id".into(), "7".into())
            ])
        );
        assert!(s[0].rules[2]
            .matches(&Call::cli(vec!["repos".into(), "delete".into()]).unwrap())
            .is_some());
    }

    #[test]
    fn a_github_app_is_used_with_a_transport_and_its_token_goes_to_its_api_host_only() {
        let s = parse_section(&yaml(
            "services: { gh: { githubApp: { host: github.com, installation: auto }, cli: { program: gh } } }",
        ))
        .unwrap();
        let app = s[0].def.github_app.as_ref().unwrap();
        assert_eq!(app.host(), "github.com");
        assert_eq!(app.installation(), Ok(Installation::Auto));
        let s = parse_section(&yaml(
            "services: { gh: { githubApp: { appId: 12, installation: 34 }, http: { base: 'https://api.github.com' } } }",
        ))
        .unwrap();
        let app = s[0].def.github_app.as_ref().unwrap();
        assert_eq!(
            (app.app_id, app.installation()),
            (Some(12), Ok(Installation::Id(34)))
        );
        // An enterprise host: its API is under /api/v3 on that host.
        assert!(parse_section(&yaml(
            "services: { gh: { githubApp: { host: git.example.com }, http: { base: 'https://git.example.com/api/v3' } } }",
        ))
        .is_ok());
        let trust = trust_lines(&yaml(
            "services: { gh: { githubApp: { host: github.com, appId: 12 }, cli: { program: gh } } }",
        ));
        assert!(
            trust[0].contains("as a GitHub App on github.com (app 12)"),
            "{trust:?}"
        );
        for bad in [
            // Nothing to use it with.
            "services: { gh: { githubApp: {} } }",
            // An http base on another host would carry the app's token there.
            "services: { gh: { githubApp: {}, http: { base: 'https://example.com' } } }",
            "services: { gh: { githubApp: { host: git.example.com }, http: { base: 'https://api.github.com' } } }",
            // The token's form is fixed.
            "services: { gh: { githubApp: {}, http: { base: 'https://api.github.com', auth: basic } } }",
            "services: { gh: { githubApp: { installation: some }, cli: { program: gh } } }",
            "services: { gh: { githubApp: { installation: 0 }, cli: { program: gh } } }",
            "services: { gh: { githubApp: { appId: 0 }, cli: { program: gh } } }",
            "services: { gh: { githubApp: { host: 'https://github.com' }, cli: { program: gh } } }",
            "services: { gh: { githubApp: { key: x }, cli: { program: gh } } }",
        ] {
            assert!(parse_section(&yaml(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn malformed_sections_and_rules_are_refused() {
        for bad in [
            "services: { X: { cli: { program: az } } }",
            "services: { a: {} }",
            "services: { a: { http: { base: 'http://192.0.2.7' } } }",
            "services: { a: { http: { base: 'https://user:pw@example.com' } } }",
            "services: { a: { cli: { program: az }, rules: [ { allow: x, deny: y } ] } }",
            "services: { a: { cli: { program: az }, rules: [ { allow: 'GET /x' } ] } }",
            "services: { a: { http: { base: 'https://e.com' }, rules: [ { allow: 'list' } ] } }",
            "services: { a: { cli: { program: az, profile_env: ['A B'] } } }",
            "services: { a: { cli: { program: az }, unknown: 1 } }",
            "services: { a: { cli: { program: az }, pack: nosuchpack } }",
        ] {
            assert!(parse_section(&yaml(bad)).is_err(), "{bad}");
        }
    }
}
