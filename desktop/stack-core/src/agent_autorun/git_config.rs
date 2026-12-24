//! A git config file, read as git reads it but without running git, and
//! which of its entries make git run a command.

use crate::credentials::{mask_text, MASK};

/// One `name = value` of a git config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Lowercase.
    pub section: String,
    /// As written (lowercase in the old `[section.sub]` form).
    pub sub: Option<String>,
    /// Lowercase.
    pub name: String,
    /// `None`: the name alone, which git reads as true.
    pub value: Option<String>,
}

impl Entry {
    /// `section.sub.name`.
    pub fn key(&self) -> String {
        match &self.sub {
            Some(sub) => format!("{}.{sub}.{}", self.section, self.name),
            None => format!("{}.{}", self.section, self.name),
        }
    }

    pub fn value(&self) -> &str {
        self.value.as_deref().unwrap_or("")
    }

    /// Whether it brings in another config file.
    pub fn is_include(&self) -> bool {
        self.name == "path"
            && ((self.section == "include" && self.sub.is_none()) || self.section == "includeif")
    }
}

/// The entries of a git config text as git reads them, and why reading
/// stopped when the text is not one git takes (the entries up to there are
/// still given).
pub fn parse(text: &str) -> (Vec<Entry>, Option<String>) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut p = Parser {
        chars: text.replace("\r\n", "\n").chars().collect(),
        at: 0,
        section: None,
        out: Vec::new(),
    };
    let stopped = p.run().err().map(|why| {
        let read = &p.chars[..p.at.min(p.chars.len())];
        let line = read.iter().filter(|c| **c == '\n').count() + 1;
        format!("line {line}: {why}")
    });
    (p.out, stopped)
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    section: Option<(String, Option<String>)>,
    out: Vec<Entry>,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.at += 1;
        }
        c
    }

    fn take_name(&mut self, dots: bool) -> String {
        let mut name = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '-' || (dots && c == '.') {
                name.push(c.to_ascii_lowercase());
                self.at += 1;
            } else {
                break;
            }
        }
        name
    }

    fn skip_blanks(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.at += 1;
        }
    }

    fn skip_line(&mut self) {
        while self.peek().is_some_and(|c| c != '\n') {
            self.at += 1;
        }
    }

    fn run(&mut self) -> Result<(), String> {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.at += 1;
            } else if c == '#' || c == ';' {
                self.skip_line();
            } else if c == '[' {
                self.at += 1;
                self.section = Some(self.section_header()?);
            } else if c.is_ascii_alphabetic() {
                let Some((section, sub)) = self.section.clone() else {
                    return Err("a setting before any section".to_owned());
                };
                let name = self.take_name(false);
                self.skip_blanks();
                let value = match self.bump() {
                    None | Some('\n') => None,
                    Some('=') => Some(self.value()?),
                    Some(_) => return Err(format!("`{name}` is not followed by `=`")),
                };
                self.out.push(Entry {
                    section,
                    sub,
                    name,
                    value,
                });
            } else {
                return Err(format!("`{c}` where a setting or section should start"));
            }
        }
        Ok(())
    }

    fn section_header(&mut self) -> Result<(String, Option<String>), String> {
        let bad = || "a section header that does not read".to_owned();
        let name = self.take_name(true);
        if name.is_empty() {
            return Err(bad());
        }
        let blank = matches!(self.peek(), Some(' ' | '\t'));
        self.skip_blanks();
        match self.bump() {
            Some(']') if !blank => Ok(match name.split_once('.') {
                Some((section, sub)) => (section.to_owned(), Some(sub.to_owned())),
                None => (name, None),
            }),
            Some('"') if blank => {
                let mut sub = String::new();
                loop {
                    match self.bump() {
                        None | Some('\n') => return Err(bad()),
                        Some('"') => break,
                        Some('\\') => match self.bump() {
                            None | Some('\n') => return Err(bad()),
                            Some(c) => sub.push(c),
                        },
                        Some(c) => sub.push(c),
                    }
                }
                if self.bump() != Some(']') {
                    return Err(bad());
                }
                Ok((name, Some(sub)))
            }
            _ => Err(bad()),
        }
    }

    fn value(&mut self) -> Result<String, String> {
        let mut out = String::new();
        // Blanks outside quotes, kept only when something follows them.
        let mut blanks = String::new();
        let mut quoted = false;
        loop {
            let c = match self.bump() {
                None | Some('\n') if quoted => {
                    return Err("a quote that does not end".to_owned());
                }
                None | Some('\n') => return Ok(out),
                Some(c) => c,
            };
            if !quoted && c.is_whitespace() {
                if !out.is_empty() {
                    blanks.push(c);
                }
                continue;
            }
            if !quoted && (c == '#' || c == ';') {
                self.skip_line();
                continue;
            }
            out.push_str(&std::mem::take(&mut blanks));
            match c {
                '"' => quoted = !quoted,
                '\\' => match self.bump() {
                    Some('\n') => {}
                    Some('t') => out.push('\t'),
                    Some('b') => out.push('\u{8}'),
                    Some('n') => out.push('\n'),
                    Some(c @ ('\\' | '"')) => out.push(c),
                    _ => return Err("a `\\` git does not read".to_owned()),
                },
                c => out.push(c),
            }
        }
    }
}

/// Why an entry is a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finding {
    /// What git does with it.
    pub why: &'static str,
    /// Its value is a command line git runs, shown as a command of its own.
    pub command: bool,
}

/// Whether git runs what `e` names, or `e` lets it run more than it does by
/// default. `None` for every other entry, whose bytes are covered all the
/// same.
pub fn finding(e: &Entry) -> Option<Finding> {
    let run = |why| Some(Finding { why, command: true });
    let note = |why| {
        Some(Finding {
            why,
            command: false,
        })
    };
    let value = e.value();
    // An empty value runs nothing (it clears one set elsewhere).
    if value.is_empty() {
        return None;
    }
    let switch = ["true", "false", "yes", "no", "on", "off", "0", "1"]
        .iter()
        .any(|w| value.eq_ignore_ascii_case(w));
    let shell = value.trim_start().starts_with('!');
    let helper = value.contains("::");
    match (e.section.as_str(), e.name.as_str()) {
        // A switch turns git's own monitor or the person's pager on or off.
        ("core", "fsmonitor") | ("pager", _) if switch => None,
        ("core", "fsmonitor") => run("git runs it on every status"),
        ("core", "hookspath") => note("git runs the hooks of that folder"),
        ("core", "attributesfile") => note("it can bind files to filter and diff drivers"),
        ("init", "templatedir") => note("git copies hooks from it into new repositories"),
        ("core", "sshcommand" | "gitproxy") => run("git runs it to reach a remote"),
        ("core", "pager") | ("pager", _) => run("git runs it to show output"),
        ("core", "editor") | ("sequence", "editor") => run("git runs it to edit a text"),
        ("core", "askpass") | ("credential", "helper") => run("git runs it to get credentials"),
        ("core", "alternaterefscommand") => run("git runs it on a fetch"),
        ("filter", "clean" | "smudge" | "process") => {
            run("git runs it on files it compares, adds or checks out")
        }
        ("diff", "textconv" | "command" | "external") | ("interactive", "difffilter") => {
            run("git runs it to show a change")
        }
        ("merge", "driver") => run("git runs it to merge a file"),
        ("mergetool" | "difftool" | "guitool", "cmd" | "path") => run("git runs it as a tool"),
        ("gpg", "program" | "defaultkeycommand") => run("git runs it to sign or check a signature"),
        ("alias", _) if shell => run("git runs it as a subcommand"),
        ("hook", "command") => run("git runs it as a hook"),
        ("trailer", "command" | "cmd") => run("git runs it on a commit message"),
        ("browser" | "man", "cmd" | "path") | ("web", "browser") => run("git runs it to show help"),
        ("tar", "command") => run("git runs it to make an archive"),
        ("uploadpack", "packobjectshook") => run("git runs it to serve a fetch"),
        ("remote", "uploadpack" | "receivepack" | "vcs") | ("lfs", "path") => {
            run("git runs it to reach a remote")
        }
        ("submodule", "update") if shell => run("git runs it to update a submodule"),
        ("protocol", "allow") => note("it decides which kinds of remote git may use"),
        // `<helper>::<address>` runs that remote helper; `ext::` any command.
        ("remote" | "submodule", "url" | "pushurl") if helper => {
            run("git runs a remote helper for this address")
        }
        ("url", _) if helper || e.sub.as_deref().is_some_and(|s| s.contains("::")) => {
            note("git runs a remote helper for this address")
        }
        _ => None,
    }
}

/// Whether every entry of a config file only describes the repository, as
/// git and hosting tools write it: it runs nothing, names no file and leads
/// git to no program. The one list of such settings, for a push's approval
/// and for the person's exception; whatever is not on it, or has a value
/// not expected there, is not plain.
///
/// A remote counts by its value too: only `https`, `http` and `ssh`
/// addresses. A helper address (`ext::`) runs a program, and a folder on
/// this machine runs that repository's hooks on a push. A remote with no
/// address, and a branch's remote that is not one of the file's, are read by
/// git as such a folder.
pub fn is_plain_config(entries: &[Entry]) -> bool {
    let addressed = |remote: &str| {
        entries
            .iter()
            .any(|e| e.section == "remote" && e.name == "url" && e.sub.as_deref() == Some(remote))
    };
    entries.iter().all(|e| {
        is_plain(e)
            && match e.section.as_str() {
                "remote" => e.sub.as_deref().is_some_and(addressed),
                "branch" if e.name == "remote" => e.value() == "." || addressed(e.value()),
                _ => true,
            }
    })
}

/// [`is_plain_config`] of a config text; one that does not read is not.
pub fn is_plain_text(text: &str) -> bool {
    let (entries, stopped) = parse(text);
    stopped.is_none() && is_plain_config(&entries)
}

fn is_plain(e: &Entry) -> bool {
    let value = e.value();
    let one_of = |words: &[&str]| words.iter().any(|w| value.eq_ignore_ascii_case(w));
    let off = one_of(&["false", "no", "off", "0"]);
    let switch = e.value.is_none() || off || one_of(&["true", "yes", "on", "1"]);
    match (e.section.as_str(), e.sub.as_deref(), e.name.as_str()) {
        ("core", None, "repositoryformatversion") => one_of(&["0", "1"]),
        ("core", None, "filemode" | "bare" | "ignorecase" | "precomposeunicode" | "longpaths") => {
            switch
        }
        // Git writes it only to turn links off.
        ("core", None, "symlinks") => off,
        ("core", None, "logallrefupdates") => switch || one_of(&["always"]),
        ("core", None, "autocrlf") => switch || one_of(&["input"]),
        ("core", None, "eol") => one_of(&["lf", "crlf", "native"]),
        ("branch", Some(_), "remote") => true,
        ("branch", Some(_), "merge") => value.starts_with("refs/"),
        ("branch", Some(_), "rebase") => switch || one_of(&["merges"]),
        // Notes hosting tools keep there; git does not read them.
        ("branch", Some(_), "vscode-merge-base" | "gh-merge-base" | "github-pr-owner-number")
        | ("remote", Some(_), "gh-resolved") => true,
        ("remote", Some(_), "url" | "pushurl") => is_plain_address(value),
        ("remote", Some(_), "fetch") => value.trim_start_matches(['+', '^']).starts_with("refs/"),
        ("submodule", Some(name), "url") => !name.contains("..") && is_plain_address(value),
        ("submodule", Some(name), "active") => !name.contains("..") && switch,
        ("user", None, "name" | "email") => true,
        ("extensions", None, "worktreeconfig") => switch,
        ("extensions", None, "objectformat") => one_of(&["sha1", "sha256"]),
        _ => false,
    }
}

/// Whether a remote's address is on a server git reaches itself: `https`,
/// `http`, `ssh` or `user@host:path`. Everything else (a helper address, a
/// folder on this machine, an address shaped like an option) is not.
fn is_plain_address(address: &str) -> bool {
    if address.contains("::") || address.contains('\\') {
        return false;
    }
    if address.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let word = |s: &str, more: &str| {
        s.starts_with(|c: char| c.is_ascii_alphanumeric())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || more.contains(c))
    };
    let (authority, port) = match address.split_once("://") {
        Some((scheme, rest)) => {
            if !["https", "http", "ssh"].contains(&scheme) {
                return false;
            }
            (rest.split('/').next().unwrap_or(""), true)
        }
        None => match address.split_once(':') {
            // One letter before the `:` is a drive.
            Some((host, path)) if host.len() > 1 && !path.is_empty() && !path.starts_with('-') => {
                (host, false)
            }
            _ => return false,
        },
    };
    let (user, host) = match authority.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, authority),
    };
    user.is_none_or(|u| word(u, "._~%+:=-")) && word(host, if port { ".-:" } else { ".-" })
}

/// Whether an attributes text binds files to a filter, diff or merge
/// driver by name.
pub fn names_driver(text: &str) -> bool {
    text.lines()
        .map(str::trim_start)
        .filter(|l| !l.starts_with('#'))
        .flat_map(str::split_whitespace)
        .any(|word| {
            ["filter=", "diff=", "merge="]
                .iter()
                .any(|a| word.strip_prefix(a).is_some_and(|v| !v.is_empty()))
        })
}

/// A config text as the prompt shows and keeps it: the user and password of
/// an address and secret-shaped text masked. User info holding anything but
/// the characters an address has there stays readable: it could be code.
pub fn masked(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || "._~%+:=-".contains(c)))
            .unwrap_or(tail.len());
        if end > 0 && tail[end..].starts_with('@') {
            out.push_str(MASK);
        } else {
            out.push_str(&tail[..end]);
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    mask_text(&out)
}
