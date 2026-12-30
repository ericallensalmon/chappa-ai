//! Word patterns: what a rule matches.
//!
//! A CLI call is matched word by word over its arguments (the program
//! itself is the service's), an HTTP call segment by segment over its path.
//! A pattern word is one of:
//!
//! - a literal, compared exactly;
//! - `{number}` or `{name:number}`: one word of ASCII digits;
//! - `{a|b|c}` or `{name:a|b|c}`: one of the listed literals;
//! - `{name}`: any one word, captured under `name`;
//! - `*`: any one word; as the LAST word, the rest (zero words or more).
//!
//! Named captures fill the rule's `say:` sentence. Nothing here is a
//! regular expression: a rule can only say "this word", "a number", "one of
//! these", "any one word" or "anything after this point", so what a rule
//! allows is readable from the rule.

use std::fmt;

/// One word of a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    Lit(String),
    Number(Option<String>),
    OneOf(Option<String>, Vec<String>),
    Any(Option<String>),
    /// A trailing `*`: zero or more words.
    Rest,
}

/// A parsed pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    toks: Vec<Tok>,
}

/// What a match captured, in pattern order.
pub type Captures = Vec<(String, String)>;

/// The longest number a `{number}` word takes: ids, not arbitrary data.
const MAX_NUMBER_DIGITS: usize = 18;

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name.len() <= 40
}

fn parse_word(word: &str, last: bool) -> Result<Tok, String> {
    if word == "*" {
        return Ok(if last { Tok::Rest } else { Tok::Any(None) });
    }
    if let Some(inner) = word.strip_prefix('{').and_then(|w| w.strip_suffix('}')) {
        let (name, body) = match inner.split_once(':') {
            Some((n, b)) => (Some(n), b),
            None if inner.contains('|') => (None, inner),
            None if inner == "number" => (None, inner),
            None => (Some(inner), "*"),
        };
        if let Some(n) = name {
            if !valid_name(n) {
                return Err(format!("`{word}`: `{n}` is not a capture name"));
            }
        }
        let name = name.map(str::to_owned);
        if body == "number" {
            return Ok(Tok::Number(name));
        }
        if body == "*" {
            return Ok(Tok::Any(name));
        }
        let alts: Vec<String> = body.split('|').map(str::to_owned).collect();
        if alts.iter().any(|a| {
            a.is_empty() || a.contains(['{', '}', '*']) || a.chars().any(char::is_whitespace)
        }) {
            return Err(format!("`{word}`: every choice must be a plain word"));
        }
        return Ok(Tok::OneOf(name, alts));
    }
    if word.contains(['{', '}']) {
        return Err(format!(
            "`{word}`: braces only wrap a whole word (`{{number}}`, `{{a|b}}`, `{{name}}`)"
        ));
    }
    if word.is_empty() || word.chars().any(|c| c.is_control()) {
        return Err("a pattern word must be visible text".to_owned());
    }
    Ok(Tok::Lit(word.to_owned()))
}

impl Pattern {
    /// Parse pattern words.
    pub fn parse<S: AsRef<str>>(words: &[S]) -> Result<Pattern, String> {
        let n = words.len();
        let toks = words
            .iter()
            .enumerate()
            .map(|(i, w)| parse_word(w.as_ref(), i + 1 == n))
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = Vec::new();
        for t in &toks {
            if let Tok::Number(Some(n)) | Tok::OneOf(Some(n), _) | Tok::Any(Some(n)) = t {
                if seen.contains(n) {
                    return Err(format!("the capture `{n}` appears twice"));
                }
                seen.push(n.clone());
            }
        }
        Ok(Pattern { toks })
    }

    /// A pattern of exactly these literal words (an "exact call" override).
    pub fn exact<S: AsRef<str>>(words: &[S]) -> Pattern {
        Pattern {
            toks: words
                .iter()
                .map(|w| Tok::Lit(w.as_ref().to_owned()))
                .collect(),
        }
    }

    pub fn toks(&self) -> &[Tok] {
        &self.toks
    }

    /// Whether every word of `words` is taken, and what was captured.
    pub fn matches<S: AsRef<str>>(&self, words: &[S]) -> Option<Captures> {
        let mut caps = Vec::new();
        let mut i = 0;
        for tok in &self.toks {
            if *tok == Tok::Rest {
                return Some(caps);
            }
            let w = words.get(i)?.as_ref();
            i += 1;
            match tok {
                Tok::Lit(l) => {
                    if l != w {
                        return None;
                    }
                }
                Tok::Number(name) => {
                    if w.is_empty()
                        || w.len() > MAX_NUMBER_DIGITS
                        || !w.bytes().all(|b| b.is_ascii_digit())
                    {
                        return None;
                    }
                    if let Some(n) = name {
                        caps.push((n.clone(), w.to_owned()));
                    }
                }
                Tok::OneOf(name, alts) => {
                    if !alts.iter().any(|a| a == w) {
                        return None;
                    }
                    if let Some(n) = name {
                        caps.push((n.clone(), w.to_owned()));
                    }
                }
                Tok::Any(name) => {
                    if let Some(n) = name {
                        caps.push((n.clone(), w.to_owned()));
                    }
                }
                Tok::Rest => unreachable!(),
            }
        }
        (i == words.len()).then_some(caps)
    }

    /// The literal words of the pattern, wildcards left out: what a guess
    /// at a call's meaning may read.
    pub fn literals(&self) -> impl Iterator<Item = &str> {
        self.toks.iter().filter_map(|t| match t {
            Tok::Lit(l) => Some(l.as_str()),
            _ => None,
        })
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let words: Vec<String> = self
            .toks
            .iter()
            .map(|t| match t {
                Tok::Lit(l) => l.clone(),
                Tok::Number(None) => "{number}".to_owned(),
                Tok::Number(Some(n)) => format!("{{{n}:number}}"),
                Tok::OneOf(None, a) => format!("{{{}}}", a.join("|")),
                Tok::OneOf(Some(n), a) => format!("{{{n}:{}}}", a.join("|")),
                Tok::Any(None) | Tok::Rest => "*".to_owned(),
                Tok::Any(Some(n)) => format!("{{{n}}}"),
            })
            .collect();
        f.write_str(&words.join(" "))
    }
}

/// A captured value as it may appear in a sentence the person reads: visible
/// characters only, at most 80 of them.
pub fn shown_value(v: &str) -> String {
    let mut s: String = v
        .chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .take(80)
        .collect();
    if v.chars().count() > 80 {
        s.push('…');
    }
    s
}

/// `say` with each `{name}` (or `{name:…}`) replaced by its capture.
pub fn fill(say: &str, caps: &Captures) -> String {
    let mut out = String::new();
    let mut rest = say;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) => {
                let inner = &after[..close];
                let name = inner.split(':').next().unwrap_or(inner);
                match caps.iter().find(|(n, _)| n == name) {
                    Some((_, v)) => out.push_str(&shown_value(v)),
                    None => {
                        out.push('{');
                        out.push_str(inner);
                        out.push('}');
                    }
                }
                rest = &after[close + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Pattern {
        Pattern::parse(&s.split(' ').collect::<Vec<_>>()).unwrap()
    }

    fn w(s: &str) -> Vec<&str> {
        s.split(' ').collect()
    }

    #[test]
    fn literals_numbers_choices_and_wildcards_match_word_by_word() {
        let pat = p("repos pr show --id {id:number}");
        assert_eq!(
            pat.matches(&w("repos pr show --id 12")),
            Some(vec![("id".into(), "12".into())])
        );
        assert!(pat.matches(&w("repos pr show --id 12x")).is_none());
        assert!(pat.matches(&w("repos pr show --id 12 --x")).is_none());
        assert!(pat.matches(&w("repos pr show --id")).is_none());
        let pat = p("rest api {v:2|3|latest} issue {key}");
        assert_eq!(
            pat.matches(&w("rest api 3 issue AB-1")),
            Some(vec![
                ("v".into(), "3".into()),
                ("key".into(), "AB-1".into())
            ])
        );
        assert!(pat.matches(&w("rest api 4 issue AB-1")).is_none());
        let pat = p("a * c");
        assert!(pat.matches(&w("a b c")).is_some());
        assert!(pat.matches(&w("a c")).is_none());
    }

    #[test]
    fn a_trailing_star_takes_the_rest_and_nothing_else_does() {
        let pat = p("repos pr list *");
        assert!(pat.matches(&w("repos pr list")).is_some());
        assert!(pat.matches(&w("repos pr list --top 5")).is_some());
        assert!(pat.matches(&w("repos pr")).is_none());
        // Without it, extra words do not match.
        assert!(p("repos pr list")
            .matches(&w("repos pr list --top 5"))
            .is_none());
    }

    #[test]
    fn malformed_patterns_are_refused() {
        for bad in ["{1x}", "a{b}", "{a|}", "{n:a|{b}}", "{id:number} {id}"] {
            assert!(
                Pattern::parse(&bad.split(' ').collect::<Vec<_>>()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn display_round_trips() {
        for s in [
            "repos pr show --id {id:number}",
            "a {x|y} {n:x|y} {number} {name} * b *",
        ] {
            assert_eq!(p(s).to_string(), s);
            assert_eq!(p(&p(s).to_string()), p(s));
        }
    }

    #[test]
    fn say_is_filled_from_captures_and_shows_only_visible_text() {
        let caps = vec![
            ("id".into(), "12".into()),
            ("key".into(), "A\x1b[2J".into()),
        ];
        assert_eq!(
            fill("Merge pull request #{id}", &caps),
            "Merge pull request #12"
        );
        assert_eq!(fill("Move {key} on", &caps), "Move A\u{FFFD}[2J on");
        assert_eq!(fill("Keep {other} and {", &caps), "Keep {other} and {");
    }
}
