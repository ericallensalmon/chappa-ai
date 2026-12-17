//! One call through the broker, as asked and as checked.

use serde::{Deserialize, Serialize};

/// The largest request body passed on to a service.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// The most arguments, and the longest argument, a CLI call may carry.
pub const MAX_ARGS: usize = 200;
pub const MAX_ARG_BYTES: usize = 32 * 1024;
/// The longest path (with its query) an HTTP call may carry.
pub const MAX_PATH_BYTES: usize = 8 * 1024;

/// What a call does, as the person reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Read,
    Change,
    Delete,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Read => "Read",
            Kind::Change => "Change",
            Kind::Delete => "Delete",
        }
    }
}

/// A call: the program's arguments (the program is the service's), or a
/// method and a path under the service's base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Cli {
        argv: Vec<String>,
    },
    Http {
        method: String,
        /// The path's segments, percent-decoded: what rules match.
        segments: Vec<String>,
        /// The query, as given (without `?`).
        query: Option<String>,
        body: Option<Vec<u8>>,
    },
}

impl Call {
    /// A CLI call. Every argument must be text without NUL; the program
    /// is never one of them.
    pub fn cli(argv: Vec<String>) -> Result<Call, String> {
        if argv.len() > MAX_ARGS {
            return Err(format!("at most {MAX_ARGS} arguments"));
        }
        if argv
            .iter()
            .any(|a| a.len() > MAX_ARG_BYTES || a.contains('\0'))
        {
            return Err("an argument is too long or holds a NUL".to_owned());
        }
        Ok(Call::Cli { argv })
    }

    /// An HTTP call: `path` starts with `/`, may carry a `?query`, and is
    /// checked segment by segment (see [`split_path`]).
    pub fn http(method: &str, path: &str, body: Option<Vec<u8>>) -> Result<Call, String> {
        let method = method.trim().to_ascii_uppercase();
        if !matches!(
            method.as_str(),
            "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE"
        ) {
            return Err(format!("method `{method}` is not one the broker sends"));
        }
        if path.len() > MAX_PATH_BYTES {
            return Err("the path is too long".to_owned());
        }
        let (p, query) = match path.split_once('?') {
            Some((p, q)) => (p, Some(q.to_owned())),
            None => (path, None),
        };
        if let Some(q) = &query {
            if q.chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '#')
            {
                return Err("the query holds a space, a control character or `#`".to_owned());
            }
        }
        if body.as_ref().is_some_and(|b| b.len() > MAX_BODY_BYTES) {
            return Err(format!("the body is larger than {MAX_BODY_BYTES} bytes"));
        }
        Ok(Call::Http {
            method,
            segments: split_path(p)?,
            query,
            body,
        })
    }

    pub fn transport(&self) -> &'static str {
        match self {
            Call::Cli { .. } => "cli",
            Call::Http { .. } => "http",
        }
    }

    /// The words rules match: the arguments, or the method then the path
    /// segments.
    pub fn words(&self) -> Vec<String> {
        match self {
            Call::Cli { argv } => argv.clone(),
            Call::Http {
                method, segments, ..
            } => std::iter::once(method.clone())
                .chain(segments.iter().cloned())
                .collect(),
        }
    }

    /// The path as it is sent: each segment encoded again from what was
    /// matched, so the request is exactly what the rule saw.
    pub fn http_path(&self) -> Option<String> {
        match self {
            Call::Http {
                segments, query, ..
            } => {
                let mut p = String::new();
                for s in segments {
                    p.push('/');
                    p.push_str(&encode_segment(s));
                }
                if p.is_empty() {
                    p.push('/');
                }
                if let Some(q) = query {
                    p.push('?');
                    p.push_str(q);
                }
                Some(p)
            }
            Call::Cli { .. } => None,
        }
    }

    /// How the call reads in the audit log and the waiting list.
    pub fn display(&self, program: Option<&str>) -> String {
        match self {
            Call::Cli { argv } => {
                let mut words: Vec<String> = program.map(str::to_owned).into_iter().collect();
                words.extend(argv.iter().map(|a| shown_arg(a)));
                words.join(" ")
            }
            Call::Http { method, .. } => {
                format!("{method} {}", self.http_path().unwrap_or_default())
            }
        }
    }

    /// The kind read from the call alone: the HTTP method, or the CLI's
    /// verbs. The guess a call gets when neither a rule nor the catalog
    /// says.
    pub fn guessed_kind(&self) -> Kind {
        match self {
            Call::Http { method, .. } => match method.as_str() {
                "GET" | "HEAD" => Kind::Read,
                "DELETE" => Kind::Delete,
                _ => Kind::Change,
            },
            Call::Cli { argv } => {
                let verbs: Vec<&str> = argv
                    .iter()
                    .map(String::as_str)
                    .take_while(|a| !a.starts_with('-'))
                    .collect();
                const DELETE: [&str; 6] = ["delete", "remove", "rm", "purge", "destroy", "drop"];
                const READ: [&str; 9] = [
                    "show", "list", "get", "query", "search", "view", "describe", "ls", "status",
                ];
                if verbs.iter().any(|v| DELETE.contains(v)) {
                    Kind::Delete
                } else if verbs.last().is_some_and(|v| READ.contains(v)) {
                    Kind::Read
                } else {
                    Kind::Change
                }
            }
        }
    }

    /// Whether the call should be shown in the warning tone whatever its
    /// rule says: deleting, forcing, merging or administering.
    pub fn looks_risky(&self) -> bool {
        const WORDS: [&str; 7] = [
            "merge",
            "merges",
            "admin",
            "permissions",
            "policies",
            "force",
            "--force",
        ];
        match self {
            Call::Cli { argv } => argv.iter().any(|a| {
                let a = a.to_ascii_lowercase();
                WORDS.contains(&a.as_str())
                    || a == "-f"
                    || a.starts_with("--force")
                    || a == "--hard"
                    || a == "--yes"
            }),
            Call::Http { segments, .. } => segments
                .iter()
                .any(|s| WORDS.contains(&s.to_ascii_lowercase().as_str())),
        }
    }
}

/// An argument as shown: control characters as a glyph, so an argument
/// cannot redraw the line it is shown on.
pub fn shown_arg(a: &str) -> String {
    let shown: String = a
        .chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect();
    if shown.is_empty() || shown.contains(char::is_whitespace) || shown.contains(['"', '\'']) {
        format!("'{}'", shown.replace('\'', "'\\''"))
    } else {
        shown
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// A path's segments, percent-decoded. Refused: a path that does not start
/// with `/`, an empty segment (`//`) other than a trailing one, `.` and
/// `..`, a segment that decodes to a `/`, a `\` or a control character,
/// bad percent escapes, and anything not UTF-8. What a rule matched is then
/// exactly the path the service receives.
pub fn split_path(path: &str) -> Result<Vec<String>, String> {
    let rest = path
        .strip_prefix('/')
        .ok_or("the path must start with `/`")?;
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let mut out = Vec::new();
    for raw in rest.split('/') {
        if raw.is_empty() {
            return Err("the path has an empty segment (`//`)".to_owned());
        }
        let bytes = raw.as_bytes();
        let mut dec = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let hi = bytes.get(i + 1).copied().and_then(hex_val);
                let lo = bytes.get(i + 2).copied().and_then(hex_val);
                match (hi, lo) {
                    (Some(h), Some(l)) => dec.push(h * 16 + l),
                    _ => return Err("the path has a bad `%` escape".to_owned()),
                }
                i += 3;
            } else {
                dec.push(bytes[i]);
                i += 1;
            }
        }
        let seg = String::from_utf8(dec).map_err(|_| "the path is not UTF-8".to_owned())?;
        if seg == "." || seg == ".." {
            return Err("the path has a `.` or `..` segment".to_owned());
        }
        if seg.contains(['/', '\\', '?', '#']) || seg.chars().any(|c| c.is_control()) {
            return Err(
                "a path segment holds `/`, `\\`, `?`, `#` or a control character".to_owned(),
            );
        }
        out.push(seg);
    }
    Ok(out)
}

/// Percent-encode one segment: unreserved characters and the sub-delimiters
/// that paths use stay, everything else is escaped.
pub fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_could_leave_its_base_is_refused() {
        for bad in [
            "x",
            "//evil.example/x",
            "/a//b",
            "/a/../b",
            "/a/%2e%2e/b",
            "/a/%2Fb",
            "/a/%5Cb",
            "/a/%0d%0a",
            "/a/%zz",
            "/a/%",
        ] {
            assert!(split_path(bad).is_err(), "{bad}");
        }
        assert_eq!(split_path("/").unwrap(), Vec::<String>::new());
        assert_eq!(split_path("/a/b%20c/").unwrap(), vec!["a", "b c"]);
    }

    #[test]
    fn the_sent_path_is_the_matched_segments_encoded_again() {
        let c = Call::http("get", "/a/b%20c/%41?x=1&y=2", None).unwrap();
        assert_eq!(c.http_path().unwrap(), "/a/b%20c/A?x=1&y=2");
        assert_eq!(c.words(), vec!["GET", "a", "b c", "A"]);
        assert!(Call::http("TRACE", "/", None).is_err());
        assert!(Call::http("GET", "/a?b c", None).is_err());
    }

    #[test]
    fn kinds_are_guessed_from_the_method_or_the_verbs() {
        let h = |m: &str| Call::http(m, "/x", None).unwrap().guessed_kind();
        assert_eq!(h("GET"), Kind::Read);
        assert_eq!(h("POST"), Kind::Change);
        assert_eq!(h("DELETE"), Kind::Delete);
        let c = |s: &str| {
            Call::cli(s.split(' ').map(str::to_owned).collect())
                .unwrap()
                .guessed_kind()
        };
        assert_eq!(c("repos pr list --top 5"), Kind::Read);
        assert_eq!(c("repos pr update --id 4"), Kind::Change);
        assert_eq!(c("repos delete --id 4"), Kind::Delete);
    }
}
