//! The locked layer: calls that print, export or manage a credential are
//! refused, whatever any baseline or override says.
//!
//! The broker exists so an agent can use a service without holding its
//! credential. A call that hands the credential (or a fresh token minted
//! from it, or a secret the service stores) back to the caller undoes
//! that, so these are checked before every other layer and nothing can
//! allow them. Logging a CLI in or out is the person's own step in a
//! terminal they watch, never a call.

use crate::call::Call;

/// CLI words that print or export a credential wherever they appear.
const CLI_WORDS: [&str; 14] = [
    "get-access-token",
    "print-access-token",
    "print-identity-token",
    "get-session-token",
    "get-login-password",
    "get-authorization-token",
    "--show-token",
    "--show-keys",
    "--show-secrets",
    "--show-secret",
    "login",
    "logout",
    "token",
    "tokens",
];

/// CLI word pairs (in this order, anywhere in the arguments) that read a
/// stored secret back or show the CLI's own credential.
const CLI_PAIRS: [(&str, &str); 9] = [
    ("auth", "token"),
    ("auth", "status"),
    ("secret", "show"),
    ("secret", "download"),
    ("secret", "get"),
    ("configure", "get"),
    ("config", "view"),
    ("profile", "list"),
    ("credential", "list"),
];

/// CLI subcommands that manage the stored login or keys of the CLI.
const CLI_GROUPS: [&str; 4] = ["profile", "credentials", "credential-helper", "keychain"];

/// Path segments (lower-cased) of requests that manage or read tokens and
/// stored secrets on a service.
const HTTP_SEGMENTS: [&str; 15] = [
    "token",
    "tokens",
    "tokenadmin",
    "tokenadministration",
    "authorizations",
    "pats",
    "personal-access-tokens",
    "personal_access_tokens",
    "personalaccesstokens",
    "secrets",
    "serviceendpoint",
    "securefiles",
    "ssh-keys",
    "gpg_keys",
    "keys",
];

/// Why `call` is refused by the locked layer, if it is. A CLI call's words
/// are its arguments; the program is the service's and never one of them.
pub fn denial(call: &Call) -> Option<String> {
    match call {
        Call::Cli { argv } => {
            let lower: Vec<String> = argv.iter().map(|a| a.to_ascii_lowercase()).collect();
            // `--flag=value` counts as its flag.
            let words: Vec<&str> = lower
                .iter()
                .map(|a| a.split('=').next().unwrap_or(a))
                .collect();
            if let Some(w) = words.iter().find(|w| CLI_WORDS.contains(w)) {
                return Some(format!("`{w}` prints, exports or manages a credential"));
            }
            for (a, b) in CLI_PAIRS {
                if let Some(i) = words.iter().position(|w| *w == a) {
                    if words[i + 1..].contains(&b) {
                        return Some(format!("`{a} {b}` reads a stored credential back"));
                    }
                }
            }
            if let Some(w) = words
                .iter()
                .take_while(|w| !w.starts_with('-'))
                .find(|w| CLI_GROUPS.contains(w))
            {
                return Some(format!("`{w}` manages the CLI's own login"));
            }
            None
        }
        Call::Http {
            segments, query, ..
        } => {
            if let Some(s) = segments
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .find(|s| HTTP_SEGMENTS.contains(&s.as_str()))
            {
                return Some(format!("`{s}` manages tokens or reads stored secrets"));
            }
            let q = query.as_deref().unwrap_or("").to_ascii_lowercase();
            if q.contains("access_token") || q.contains("show_token") {
                return Some("the query asks for a token".to_owned());
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(s: &str) -> Call {
        Call::cli(s.split(' ').map(str::to_owned).collect()).unwrap()
    }

    #[test]
    fn credential_printing_calls_are_denied_and_ordinary_reads_are_not() {
        for bad in [
            "account get-access-token",
            "account get-access-token --resource x",
            "auth token",
            "keyvault secret show --name x",
            "login",
            "devops login --org x",
            "logout",
            "profile list",
            "profile add --profile x",
            "x --show-token=true",
            "CONFIG VIEW --raw",
        ] {
            assert!(denial(&cli(bad)).is_some(), "{bad}");
        }
        for ok in [
            "repos pr list",
            "boards work-item show --id 4",
            "nrql query --query x",
        ] {
            assert!(denial(&cli(ok)).is_none(), "{ok}");
        }
        for bad in [
            "/_apis/tokens/pats",
            "/org/_apis/Tokens",
            "/repos/o/r/actions/secrets",
            "/applications/1/token",
            "/rest/pat/latest/tokens",
            "/x?access_token=1",
        ] {
            assert!(
                denial(&Call::http("GET", bad, None).unwrap()).is_some(),
                "{bad}"
            );
        }
        assert!(denial(&Call::http("GET", "/repos/o/r/pulls", None).unwrap()).is_none());
    }
}
