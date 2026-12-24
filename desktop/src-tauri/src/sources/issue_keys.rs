//! The manifest's `issueKeys`: a pattern that finds a tracker's keys in
//! the text of other rows (a PR's title, its branch) and the URL each key
//! opens. Checked once, when the manifest is read.
//!
//! The pattern is NOT a general regular expression. The webview finds keys
//! in every title it draws, and a general pattern there would run in a
//! backtracking engine where a hostile one (`(a+)+$`) can stall the page.
//! So the pattern is a short sequence of parts, each one character set
//! with a bounded count, where a part whose count can vary never shares a
//! character with the part after it. Under those rules every key has
//! exactly one way to match, so finding keys is one forward pass with no
//! backtracking at all; the webview applies the same rules with its own
//! reader, and anything outside them refuses the manifest here first.
//!
//! The grammar, kept in step with `ui/src/sources/issue_links.ts`:
//!
//! - a part is a literal (`A`..`Z`, `a`..`z`, `0`..`9`, `-`, `_`, `#`, `!`),
//!   `\d` (a digit), or a set `[...]` of letters, digits and `_`, with
//!   ranges inside one kind (`A-Z`, `a-f`, `0-9`);
//! - a part may be followed by `{n}` or `{n,m}` with 1 <= n <= m <= 32;
//!   without one it matches exactly once (no `+`, `*` or `?`: every count
//!   is bounded and never zero);
//! - at most [`MAX_PARTS`] parts and [`MAX_PATTERN_LEN`] characters;
//! - a part whose count can vary shares no character with the next part.
//!
//! A key is a match that does not run on into a letter or digit on either
//! side (`ABC-1` is not found inside `XABC-12`).

use super::links::{source_link_shape_check, PLAIN_HTTP_RULE};
use serde::Serialize;

/// The longest pattern accepted: a key pattern is a few parts, not a program.
pub const MAX_PATTERN_LEN: usize = 64;
/// The most parts a pattern may have.
pub const MAX_PARTS: usize = 8;
/// The largest count a part may take.
pub const MAX_REPEAT: u32 = 32;
/// The longest URL template accepted.
pub const MAX_URL_LEN: usize = 512;
/// The slot in the URL template the key fills.
pub const KEY_SLOT: &str = "{key}";

/// A checked `issueKeys` entry, as the webview receives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueKeys {
    pub pattern: String,
    /// An https (or local http) URL with one `{key}` in its path or query.
    pub url: String,
}

/// One part of a pattern: the 128-bit ASCII set it matches and its count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub set: u128,
    pub min: u32,
    pub max: u32,
}

const LITERAL_EXTRA: &[u8] = b"-_#!";

fn bit(c: u8) -> u128 {
    1u128 << c
}

fn is_set_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Read a pattern into its parts, or say why it is refused.
pub fn parse_pattern(pattern: &str) -> Result<Vec<Part>, String> {
    if pattern.is_empty() {
        return Err("the pattern is empty".into());
    }
    if pattern.len() > MAX_PATTERN_LEN {
        return Err(format!(
            "the pattern is longer than {MAX_PATTERN_LEN} characters"
        ));
    }
    if !pattern.is_ascii() {
        return Err("the pattern may only use ASCII characters".into());
    }
    let b = pattern.as_bytes();
    let mut parts: Vec<Part> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let set = match b[i] {
            b'\\' => {
                if b.get(i + 1) != Some(&b'd') {
                    return Err("the only escape is `\\d` (a digit)".into());
                }
                i += 2;
                (b'0'..=b'9').fold(0u128, |s, c| s | bit(c))
            }
            b'[' => {
                let close = b[i + 1..]
                    .iter()
                    .position(|&c| c == b']')
                    .map(|p| p + i + 1)
                    .ok_or("a `[` set is not closed")?;
                let set = parse_set(&b[i + 1..close])?;
                i = close + 1;
                set
            }
            c if c.is_ascii_alphanumeric() || LITERAL_EXTRA.contains(&c) => {
                i += 1;
                bit(c)
            }
            c => {
                return Err(format!(
                    "`{}` is not allowed; use letters, digits, `-`, `_`, `#`, `!`, `\\d`, `[...]` and `{{n,m}}`",
                    c as char
                ))
            }
        };
        let (min, max) = if b.get(i) == Some(&b'{') {
            let close = b[i + 1..]
                .iter()
                .position(|&c| c == b'}')
                .map(|p| p + i + 1)
                .ok_or("a `{` count is not closed")?;
            let counts = parse_count(&b[i + 1..close])?;
            i = close + 1;
            counts
        } else {
            (1, 1)
        };
        parts.push(Part { set, min, max });
        if parts.len() > MAX_PARTS {
            return Err(format!("the pattern has more than {MAX_PARTS} parts"));
        }
    }
    for pair in parts.windows(2) {
        if pair[0].min != pair[0].max && pair[0].set & pair[1].set != 0 {
            return Err(
                "a part whose count can vary must not share characters with the part after it"
                    .into(),
            );
        }
    }
    Ok(parts)
}

fn parse_set(body: &[u8]) -> Result<u128, String> {
    if body.is_empty() {
        return Err("a `[]` set is empty".into());
    }
    let mut set = 0u128;
    let mut j = 0;
    while j < body.len() {
        let c = body[j];
        if !is_set_char(c) {
            return Err(format!(
                "`{}` is not allowed in a set; use letters, digits, `_` and ranges like `A-Z`",
                c as char
            ));
        }
        if body.get(j + 1) == Some(&b'-') && j + 2 < body.len() {
            let end = body[j + 2];
            let same_kind = (c.is_ascii_uppercase() && end.is_ascii_uppercase())
                || (c.is_ascii_lowercase() && end.is_ascii_lowercase())
                || (c.is_ascii_digit() && end.is_ascii_digit());
            if !same_kind || end < c {
                return Err(format!(
                    "`{}-{}` is not a range inside one kind of character",
                    c as char, end as char
                ));
            }
            for x in c..=end {
                set |= bit(x);
            }
            j += 3;
        } else if body.get(j + 1) == Some(&b'-') {
            return Err("a `-` in a set must sit between the two ends of a range".into());
        } else {
            set |= bit(c);
            j += 1;
        }
    }
    Ok(set)
}

fn parse_count(body: &[u8]) -> Result<(u32, u32), String> {
    let text = std::str::from_utf8(body).map_err(|_| "a count is not readable".to_owned())?;
    let num = |s: &str| -> Result<u32, String> {
        if s.is_empty() || s.len() > 2 || !s.bytes().all(|c| c.is_ascii_digit()) {
            return Err(format!(
                "`{{{text}}}` is not a count like `{{3}}` or `{{1,6}}`"
            ));
        }
        Ok(s.parse().unwrap_or(0))
    };
    let (min, max) = match text.split_once(',') {
        Some((a, b)) => (num(a)?, num(b)?),
        None => {
            let n = num(text)?;
            (n, n)
        }
    };
    if min < 1 || max > MAX_REPEAT || min > max {
        return Err(format!(
            "`{{{text}}}` must count from 1 to {MAX_REPEAT}, smallest first"
        ));
    }
    Ok((min, max))
}

/// The keys `parts` finds in `text`, in order. One forward pass: at each
/// start that does not follow a letter or digit, each part takes the run
/// of its characters (up to its maximum), which the disjointness rule makes
/// the only way it can match.
pub fn find_keys<'a>(text: &'a str, parts: &[Part]) -> Vec<&'a str> {
    let b = text.as_bytes();
    let word = |i: usize| b.get(i).is_some_and(|c| c.is_ascii_alphanumeric());
    let mut out = Vec::new();
    let mut start = 0;
    while start < b.len() {
        if start > 0 && word(start - 1) {
            start += 1;
            continue;
        }
        match match_at(b, start, parts) {
            Some(end) if !word(end) => {
                out.push(&text[start..end]);
                start = end;
            }
            _ => start += 1,
        }
    }
    out
}

fn match_at(b: &[u8], start: usize, parts: &[Part]) -> Option<usize> {
    let mut at = start;
    for p in parts {
        let mut n = 0;
        while n < p.max && b.get(at).is_some_and(|&c| c < 128 && p.set & bit(c) != 0) {
            at += 1;
            n += 1;
        }
        if n < p.min {
            return None;
        }
    }
    Some(at)
}

/// Check `issueKeys` against the manifest's declared hosts: the pattern by
/// the grammar above, the URL as a link this source may open (its host one
/// of `link_hosts`, https or local http), with exactly one `{key}` after
/// the host, so a key can never move the link to another host.
pub fn check_issue_keys(
    pattern: &str,
    url: &str,
    link_hosts: &[String],
) -> Result<IssueKeys, String> {
    let parts = parse_pattern(pattern).map_err(|why| format!("pattern: {why}"))?;
    if parts.iter().map(|p| p.min).sum::<u32>() < 2 {
        return Err("pattern: a key must be at least two characters long".into());
    }
    if url.len() > MAX_URL_LEN {
        return Err(format!("url: longer than {MAX_URL_LEN} characters"));
    }
    if url.matches(KEY_SLOT).count() != 1 {
        return Err("url: must hold `{key}` exactly once".into());
    }
    let authority_end = url
        .find("://")
        .map(|s| s + 3)
        .and_then(|from| url[from..].find(['/', '?', '#']).map(|p| p + from))
        .ok_or("url: must be a full URL with a path, like `https://host/browse/{key}`")?;
    if url[..authority_end].contains('{') {
        return Err("url: `{key}` must come after the host".into());
    }
    let checked = source_link_shape_check(&url.replace(KEY_SLOT, "KEY-1"), link_hosts, &|_| false)
        .map_err(|why| format!("url: {why}"))?;
    // Listing checks skip the name lookup that decides plain http on a
    // name; a template is fixed, so it is held to the stricter rule now:
    // plain http only to a host that is this machine without a lookup.
    if checked.plain_http && !is_local_literal(&checked.host) {
        return Err(format!("url: {PLAIN_HTTP_RULE}; use https"));
    }
    Ok(IssueKeys {
        pattern: pattern.to_owned(),
        url: url.to_owned(),
    })
}

impl IssueKeys {
    /// The `host[:port]` its links open on, lowercased, as the trust
    /// dialog names it. A checked template always has one; the whole URL
    /// stands in for it otherwise.
    pub fn url_host(&self) -> String {
        self.url
            .split_once("://")
            .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
            .filter(|a| !a.is_empty())
            .unwrap_or(&self.url)
            .to_ascii_lowercase()
    }
}

/// `localhost` or a loopback IP literal, with or without a port.
fn is_local_literal(host: &str) -> bool {
    let bare = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    bare == "localhost"
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = "[A-Z][A-Z0-9]{1,9}-\\d{1,7}";

    #[test]
    fn a_tracker_style_pattern_finds_whole_keys_only() {
        let parts = parse_pattern(DEFAULT).unwrap();
        assert_eq!(
            find_keys("ABC-12: fix login, see ABC-3 and ABC-4x", &parts),
            ["ABC-12", "ABC-3"]
        );
        assert_eq!(find_keys("feature/ABC-123-retry", &parts), ["ABC-123"]);
        assert!(
            find_keys("ABC-12345678", &parts).is_empty(),
            "too many digits"
        );
        assert!(find_keys("abc-1 A-1", &parts).is_empty());
        let hash = parse_pattern("#\\d{1,6}").unwrap();
        assert_eq!(find_keys("fixes #42 and PR#7", &hash), ["#42"]);
    }

    /// Patterns a backtracking engine would stall on cannot be written: no
    /// groups, no alternation, no unbounded or optional counts, no
    /// ambiguous neighbours. Removing the neighbour rule lets the last
    /// pattern through, which this test catches.
    #[test]
    fn issue_key_patterns_outside_the_grammar_are_refused() {
        for bad in [
            "",
            "(a+)+$",
            "[A-Z]+-\\d+",
            "A*",
            "A?B",
            "a|b",
            ".{1,5}",
            "[^A]",
            "\\w{2}",
            "[A-Z]{0,3}",
            "[A-Z]{1,33}",
            "[A-Z]{3,2}",
            "[A-Z]{1,999}",
            "[a-Z]",
            "[Z-A]",
            "[A-]",
            "[]",
            "[A-Z",
            "A{1,2",
            "ABCDEFGHI",
            "é",
            "[A-Z0-9]{1,9}[0-9]{1,3}",
        ] {
            assert!(parse_pattern(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(parse_pattern(&"A".repeat(MAX_PATTERN_LEN + 1)).is_err());
        for ok in [
            DEFAULT,
            "#\\d{1,6}",
            "![0-9]{1,6}",
            "[A-Z]{2,5}-[0-9]{1,6}",
            "PROJ-\\d{1,6}",
        ] {
            assert!(parse_pattern(ok).is_ok(), "{ok:?}: {:?}", parse_pattern(ok));
        }
    }

    #[test]
    fn finding_keys_is_one_pass_on_hostile_text() {
        let parts = parse_pattern("[A-Z]{1,32}-\\d{1,32}").unwrap();
        let text = "A".repeat(200_000);
        let started = std::time::Instant::now();
        assert!(find_keys(&text, &parts).is_empty());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn the_issue_url_must_open_on_a_declared_host_with_the_key_after_it() {
        let hosts = vec!["tracker.example".to_owned(), "localhost:*".to_owned()];
        let ok = check_issue_keys(DEFAULT, "https://tracker.example/browse/{key}", &hosts).unwrap();
        assert_eq!(ok.url, "https://tracker.example/browse/{key}");
        assert!(check_issue_keys(DEFAULT, "https://tracker.example/?q={key}", &hosts).is_ok());
        assert!(check_issue_keys(DEFAULT, "http://localhost:8080/i/{key}", &hosts).is_ok());
        for (url, why) in [
            ("https://evil.example/browse/{key}", "not one of the hosts"),
            (
                "https://tracker.example.evil.example/{key}",
                "not one of the hosts",
            ),
            ("http://tracker.example/browse/{key}", "plain http"),
            ("javascript:alert(1)//{key}", "full URL"),
            ("https://{key}.tracker.example/x", "after the host"),
            ("https://tracker.example{key}/x", "after the host"),
            ("https://tracker.example/browse/", "exactly once"),
            ("https://tracker.example/{key}/{key}", "exactly once"),
            ("https://user@tracker.example/{key}", "credentials"),
        ] {
            match check_issue_keys(DEFAULT, url, &hosts) {
                Err(msg) => assert!(msg.contains(why), "{url}: {msg}"),
                Ok(_) => panic!("{url} must be refused"),
            }
        }
        assert!(
            check_issue_keys("A", "https://tracker.example/{key}", &hosts)
                .unwrap_err()
                .contains("two characters")
        );
        assert!(
            check_issue_keys("(a+)+", "https://tracker.example/{key}", &hosts)
                .unwrap_err()
                .starts_with("pattern:")
        );
    }
}
