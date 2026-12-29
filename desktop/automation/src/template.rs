//! Templates: automations to start from.
//!
//! A template is one automation definition with a version and the example
//! items it is checked with. Templates come shipped with the app
//! ([`shipped`]) or offered by a project in its project file, under
//! [`SECTION`], in the same shape:
//!
//! ```yaml
//! automation_templates:
//!   review-requests:
//!     version: 1
//!     automation:                 # one automation, as in a definition file
//!       label: Review pull requests that ask for me
//!       entry: [{ on: pr, when: { pr.role: reviewing }, at: review }]
//!       steps: { ... }
//!     examples:                   # at least one; each is dry-run
//!       - name: a review request is reviewed
//!         on: pr
//!         facts: { pr.role: reviewing }
//!         outcomes: { review: [{ findings.blocking: 1 }] }
//!         ends: done              # done | needs-you | park | no-entry
//!         path: [review, post]    # optional: the steps visited, in order
//! ```
//!
//! A template is usable only when [`check`] finds nothing: the definition
//! has no validation error and every example dry-runs to the end it names.
//! Using a template copies its automation into the person's store, where it
//! is inert until approved like any other; that is the app's part. This
//! module reads, checks and hashes templates and runs nothing.
//!
//! Templates name **roles** ([`ROLES`]) rather than agent tools, so they
//! stay portable: the person maps each role to an agent tool once.

use std::collections::BTreeSet;

use stack_core::yaml::{self, Mapping, Value};

use crate::canonical::content_hash;
use crate::dry_run::{dry_run, End, Example};
use crate::model::Automation;
use crate::parse::{automation_from_value, is_name, ParseError};
use crate::validate::{validate, Severity};

/// The key a file holds its templates under.
pub const SECTION: &str = "automation_templates";
/// The most templates one file offers.
pub const MAX_TEMPLATES: usize = 32;
/// The most examples one template carries.
pub const MAX_EXAMPLES: usize = 16;
/// The longest example name.
pub const MAX_EXAMPLE_NAME: usize = 200;

/// The roles templates name, with what each one does. A template may name
/// other roles too; these are the ones the setup screen always lists.
pub const ROLES: [(&str, &str); 5] = [
    ("planner", "plans the work before anything is built"),
    ("worker", "makes the change and fixes what a review found"),
    ("reviewer", "reviews a change and reports findings"),
    (
        "adversarial-reviewer",
        "looks for what a first review missed, from another agent tool",
    ),
    (
        "triager",
        "sorts incoming feedback into what to fix and what to answer",
    ),
];

/// What a role does, when it is one of [`ROLES`].
pub fn role_about(role: &str) -> Option<&'static str> {
    ROLES.iter().find(|(r, _)| *r == role).map(|(_, a)| *a)
}

/// How an example's dry run must end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    Done,
    NeedsYou,
    Park,
    /// No entry takes the item.
    NoEntry,
}

impl Ends {
    pub const ALL: [Ends; 4] = [Ends::Done, Ends::NeedsYou, Ends::Park, Ends::NoEntry];

    pub fn as_str(self) -> &'static str {
        match self {
            Ends::Done => "done",
            Ends::NeedsYou => "needs-you",
            Ends::Park => "park",
            Ends::NoEntry => "no-entry",
        }
    }

    pub fn parse(text: &str) -> Option<Ends> {
        Ends::ALL.into_iter().find(|e| e.as_str() == text)
    }

    fn matches(self, end: &End) -> bool {
        matches!(
            (self, end),
            (Ends::Done, End::Done)
                | (Ends::NeedsYou, End::NeedsYou(_))
                | (Ends::Park, End::Park)
                | (Ends::NoEntry, End::NoEntry)
        )
    }
}

fn end_text(end: &End) -> &'static str {
    match end {
        End::Done => "done",
        End::NeedsYou(_) => "needs-you",
        End::Park => "park",
        End::NoEntry => "no-entry",
        End::VisitCap => "the visit cap",
    }
}

/// An example item a template is dry-run with, and where it must end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateExample {
    pub name: String,
    pub example: Example,
    pub ends: Ends,
    /// The steps it must visit, in order, when given.
    pub path: Option<Vec<String>>,
}

/// One template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    /// The template's id, which is also the id its copy gets by default.
    pub id: String,
    /// Raised by whoever changes the template; shown beside a change.
    pub version: u32,
    pub automation: Automation,
    pub examples: Vec<TemplateExample>,
}

impl Template {
    /// The hash a copy records, to tell later whether the template changed:
    /// the content hash of its automation (the version is a label; a change
    /// without a new version still shows).
    pub fn hash(&self) -> String {
        content_hash(&self.automation)
    }

    /// The roles its agent steps name.
    pub fn roles(&self) -> BTreeSet<String> {
        crate::approval::roles_used(&self.automation)
    }
}

fn err(path: &str, message: impl Into<String>) -> ParseError {
    ParseError {
        path: path.to_owned(),
        message: message.into(),
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn mapping<'a>(v: &'a Value, path: &str) -> Result<&'a Mapping, ParseError> {
    v.as_mapping().ok_or_else(|| err(path, "expected a map"))
}

fn only_keys(m: &Mapping, allowed: &[&str], path: &str) -> Result<(), ParseError> {
    for k in m.keys() {
        match k.as_str() {
            Some(k) if allowed.contains(&k) => {}
            Some(k) => {
                return Err(err(
                    path,
                    format!("unknown key `{k}` (expected: {})", allowed.join(", ")),
                ))
            }
            None => return Err(err(path, "a key must be text")),
        }
    }
    Ok(())
}

/// Read a file whose only key is [`SECTION`].
pub fn parse_templates(text: &str) -> Result<Vec<Template>, ParseError> {
    let v: Value = yaml::from_str(text).map_err(|e| err("", e.to_string()))?;
    let m = mapping(&v, "")?;
    only_keys(m, &[SECTION], "")?;
    match m.get(SECTION) {
        None => Ok(Vec::new()),
        Some(section) => templates_from_value(section, SECTION),
    }
}

/// The templates of a [`SECTION`] value (a map of template id to body), in
/// id order. `path` prefixes error paths.
pub fn templates_from_value(v: &Value, path: &str) -> Result<Vec<Template>, ParseError> {
    if v.is_null() {
        return Ok(Vec::new());
    }
    let m = mapping(v, path)?;
    if m.len() > MAX_TEMPLATES {
        return Err(err(path, format!("more than {MAX_TEMPLATES} templates")));
    }
    let mut out = Vec::new();
    for (k, body) in m.iter() {
        let id = k
            .as_str()
            .ok_or_else(|| err(path, "a template id must be text"))?;
        let at = join(path, id);
        if !is_name(id) {
            return Err(err(
                &at,
                format!("`{id}` is not a template id (letters, digits, - and _)"),
            ));
        }
        out.push(template_from_value(id, body, &at)?);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

fn template_from_value(id: &str, v: &Value, path: &str) -> Result<Template, ParseError> {
    let m = mapping(v, path)?;
    only_keys(m, &["version", "automation", "examples"], path)?;
    let version = match m.get("version") {
        None => return Err(err(path, "a template needs a `version`")),
        Some(v) => v
            .as_u64()
            .filter(|n| *n >= 1)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| err(&join(path, "version"), "expected a whole number from 1"))?,
    };
    let automation = match m.get("automation") {
        None => return Err(err(path, "a template needs an `automation`")),
        Some(a) => automation_from_value(a, &join(path, "automation"))?,
    };
    let mut examples = Vec::new();
    if let Some(list) = m.get("examples") {
        let p = join(path, "examples");
        let items = list
            .as_sequence()
            .ok_or_else(|| err(&p, "expected a list"))?;
        if items.len() > MAX_EXAMPLES {
            return Err(err(&p, format!("more than {MAX_EXAMPLES} examples")));
        }
        for (i, item) in items.iter().enumerate() {
            examples.push(example_from_value(item, &format!("{p}[{}]", i + 1))?);
        }
    }
    Ok(Template {
        id: id.to_owned(),
        version,
        automation,
        examples,
    })
}

fn example_from_value(v: &Value, path: &str) -> Result<TemplateExample, ParseError> {
    let m = mapping(v, path)?;
    only_keys(
        m,
        &["name", "on", "facts", "outcomes", "ends", "path"],
        path,
    )?;
    let name = m
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.trim().is_empty() && n.len() <= MAX_EXAMPLE_NAME)
        .ok_or_else(|| {
            err(
                path,
                format!("an example needs a `name` of at most {MAX_EXAMPLE_NAME} bytes"),
            )
        })?
        .to_owned();
    let ends = m
        .get("ends")
        .and_then(Value::as_str)
        .and_then(Ends::parse)
        .ok_or_else(|| {
            err(
                path,
                "an example needs `ends`: done, needs-you, park or no-entry",
            )
        })?;
    let path_list = match m.get("path") {
        None => None,
        Some(p) => {
            let items = p
                .as_sequence()
                .ok_or_else(|| err(&join(path, "path"), "expected a list of step names"))?;
            let mut steps = Vec::with_capacity(items.len());
            for s in items {
                let s = s
                    .as_str()
                    .filter(|s| is_name(s))
                    .ok_or_else(|| err(&join(path, "path"), "expected a list of step names"))?;
                steps.push(s.to_owned());
            }
            Some(steps)
        }
    };
    // The dry run's own reader takes the item part.
    let mut item = Mapping::new();
    for key in ["on", "facts", "outcomes"] {
        if let Some(v) = m.get(key) {
            item.insert(Value::String(key.to_owned()), v.clone());
        }
    }
    let example = Example::from_value(&Value::Mapping(item)).map_err(|e| err(path, e.0))?;
    Ok(TemplateExample {
        name,
        example,
        ends,
        path: path_list,
    })
}

/// Everything that keeps `t` from being used, at once: validation errors,
/// no example, and each example that does not dry-run to the end (and
/// path) it names. Empty: the template may be copied.
pub fn check(t: &Template) -> Vec<String> {
    let mut out: Vec<String> = validate(&t.automation)
        .into_iter()
        .filter(|p| p.severity == Severity::Error)
        .map(|p| p.to_string())
        .collect();
    if !out.is_empty() {
        return out;
    }
    if t.examples.is_empty() {
        out.push("a template needs at least one example to dry-run".into());
    }
    for ex in &t.examples {
        match dry_run(&t.automation, &ex.example) {
            Err(e) => out.push(format!("example \"{}\": {e}", ex.name)),
            Ok(run) => {
                if !ex.ends.matches(&run.end) {
                    out.push(format!(
                        "example \"{}\" ends at {}, not {}",
                        ex.name,
                        end_text(&run.end),
                        ex.ends.as_str()
                    ));
                }
                if let Some(want) = &ex.path {
                    let got = run.path();
                    if got != want.iter().map(String::as_str).collect::<Vec<_>>() {
                        out.push(format!(
                            "example \"{}\" visits [{}], not [{}]",
                            ex.name,
                            got.join(", "),
                            want.join(", ")
                        ));
                    }
                }
            }
        }
    }
    out
}

/// The template files shipped with the app, by file name.
pub const SHIPPED_FILES: [(&str, &str); 3] = [
    (
        "review-requests.yml",
        include_str!("../templates/review-requests.yml"),
    ),
    (
        "my-pr-feedback.yml",
        include_str!("../templates/my-pr-feedback.yml"),
    ),
    (
        "item-to-pr.yml",
        include_str!("../templates/item-to-pr.yml"),
    ),
];

/// The templates shipped with the app, in id order. A shipped file that
/// does not read is a build mistake the tests catch; here it is left out
/// rather than taking every other template with it.
pub fn shipped() -> Vec<Template> {
    let mut out: Vec<Template> = SHIPPED_FILES
        .iter()
        .flat_map(|(_, text)| parse_templates(text).unwrap_or_default())
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}
