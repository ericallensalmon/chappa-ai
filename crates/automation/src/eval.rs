//! The evaluator: whether conditions hold, and what a step resolves to.
//!
//! Every `when` (entry rules, values tables, routing tables) is decided
//! here, against [`Facts`]. A condition on a fact that is not set, or that
//! has another type than the condition expects, is false: a row only
//! matches on what is known.

use std::collections::BTreeMap;
use std::fmt;

use crate::facts::{FactValue, Facts};
use crate::model::{Automation, Comparison, Condition, Entry, Guard, Literal, Op, Trigger};

/// Whether `cond` holds for `facts`.
pub fn holds(cond: &Condition, facts: &Facts) -> bool {
    match cond {
        Condition::Compare(c) => compare_holds(c, facts),
    }
}

/// Whether every condition holds (true for none).
pub fn all_hold(conds: &[Condition], facts: &Facts) -> bool {
    conds.iter().all(|c| holds(c, facts))
}

/// Whether a row's guard holds.
pub fn guard_holds(guard: &Guard, facts: &Facts) -> bool {
    match guard {
        Guard::Otherwise => true,
        Guard::When(conds) => all_hold(conds, facts),
    }
}

fn compare_holds(c: &Comparison, facts: &Facts) -> bool {
    let Some(fact) = facts.get(&c.field) else {
        return false;
    };
    match (c.op, fact, &c.value) {
        (Op::Eq, FactValue::Text(a), Literal::Text(b)) => a == b,
        (Op::Eq, FactValue::Number(a), Literal::Number(b)) => a == b,
        (Op::Eq, FactValue::Flag(a), Literal::Flag(b)) => a == b,
        (Op::Ne, FactValue::Text(a), Literal::Text(b)) => a != b,
        (Op::Ne, FactValue::Number(a), Literal::Number(b)) => a != b,
        (Op::Ne, FactValue::Flag(a), Literal::Flag(b)) => a != b,
        (Op::In, FactValue::Text(a), Literal::List(items)) => items
            .iter()
            .any(|i| matches!(i, Literal::Text(b) if b == a)),
        (Op::In, FactValue::Number(a), Literal::List(items)) => items
            .iter()
            .any(|i| matches!(i, Literal::Number(b) if b == a)),
        (Op::Has, FactValue::List(items), Literal::Text(b)) => items.iter().any(|a| a == b),
        (Op::Glob, FactValue::Text(a), Literal::Text(p)) => glob_match(p, a),
        (Op::Glob, FactValue::List(items), Literal::Text(p)) => {
            items.iter().any(|a| glob_match(p, a))
        }
        (Op::Gt, FactValue::Number(a), Literal::Number(b)) => a > b,
        (Op::Lt, FactValue::Number(a), Literal::Number(b)) => a < b,
        (Op::Ge, FactValue::Number(a), Literal::Number(b)) => a >= b,
        (Op::Le, FactValue::Number(a), Literal::Number(b)) => a <= b,
        _ => false,
    }
}

#[derive(Clone, Copy)]
enum Tok {
    Lit(char),
    /// `?`: one character other than `/`.
    One,
    /// `*`: any run of characters without `/`.
    Star,
    /// `**`: any run of characters.
    Any,
    /// `**/`: nothing, or any run of characters ending in `/`.
    Dirs,
}

fn tokens(pattern: &str) -> Vec<Tok> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                if chars.get(i + 2) == Some(&'/') {
                    out.push(Tok::Dirs);
                    i += 3;
                } else {
                    out.push(Tok::Any);
                    i += 2;
                }
            }
            '*' => {
                out.push(Tok::Star);
                i += 1;
            }
            '?' => {
                out.push(Tok::One);
                i += 1;
            }
            c => {
                out.push(Tok::Lit(c));
                i += 1;
            }
        }
    }
    out
}

/// Whether `text` matches the glob `pattern`. `*` is any run of characters
/// without `/`, `**` any run at all, `**/` nothing or any run of directories,
/// `?` one character other than `/`; every other character, `[` included,
/// is itself. The same on every OS: `\` is an ordinary character.
///
/// Matched by a table over pattern and text positions, so the time is
/// their lengths multiplied, whatever the pattern.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let toks = tokens(pattern);
    let text: Vec<char> = text.chars().collect();
    let n = text.len();
    // next[j]: tokens i+1.. match text j..; cur[j]: tokens i.. match text j..
    let mut next = vec![false; n + 1];
    next[n] = true;
    for tok in toks.iter().rev() {
        let mut cur = vec![false; n + 1];
        match *tok {
            Tok::Lit(c) => {
                for (j, &t) in text.iter().enumerate() {
                    cur[j] = t == c && next[j + 1];
                }
            }
            Tok::One => {
                for (j, &t) in text.iter().enumerate() {
                    cur[j] = t != '/' && next[j + 1];
                }
            }
            Tok::Star => {
                cur[n] = next[n];
                for (j, &t) in text.iter().enumerate().rev() {
                    cur[j] = next[j] || (t != '/' && cur[j + 1]);
                }
            }
            Tok::Any => {
                cur[n] = next[n];
                for j in (0..n).rev() {
                    cur[j] = next[j] || cur[j + 1];
                }
            }
            Tok::Dirs => {
                // Some k >= j with text[k] == '/' and the rest matching
                // after it, or nothing consumed.
                let mut later = false;
                cur[n] = next[n];
                for (j, &t) in text.iter().enumerate().rev() {
                    later = later || (t == '/' && next[j + 1]);
                    cur[j] = next[j] || later;
                }
            }
        }
        next = cur;
    }
    next[0]
}

/// Why a step could not be resolved. A valid definition never gives one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    UnknownStep(String),
    /// No routing row matched: the step has no `otherwise` row.
    NoRoute(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::UnknownStep(s) => write!(f, "there is no step `{s}`"),
            ResolveError::NoRoute(s) => write!(f, "no routing row of step `{s}` matched"),
        }
    }
}

impl std::error::Error for ResolveError {}

/// Where an item goes from a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// The routing row that matched (0-based).
    pub row: usize,
    pub goto: String,
    pub ask: Option<String>,
}

/// What a step gets and where the item goes after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub values: BTreeMap<String, String>,
    pub route: Route,
}

/// The first entry for `trigger` whose conditions hold, with its index.
/// An automation bound to a source (`source:`) takes only that source's
/// items: its `source.<field>` facts mean what that source declared, and
/// another source's fields of the same name could mean something else.
pub fn entry_for<'a>(
    a: &'a Automation,
    trigger: Trigger,
    facts: &Facts,
) -> Option<(usize, &'a Entry)> {
    if let Some(bound) = &a.source {
        if !matches!(facts.get("item.source"), Some(FactValue::Text(s)) if s == bound) {
            return None;
        }
    }
    a.entry
        .iter()
        .enumerate()
        .find(|(_, e)| e.on == trigger && all_hold(&e.when, facts))
}

/// The values `step` gets: for each name, the first matching row that sets
/// it.
pub fn values_for(
    a: &Automation,
    step: &str,
    facts: &Facts,
) -> Result<BTreeMap<String, String>, ResolveError> {
    let s = a
        .steps
        .get(step)
        .ok_or_else(|| ResolveError::UnknownStep(step.to_owned()))?;
    let mut out = BTreeMap::new();
    for row in &s.values {
        if guard_holds(&row.guard, facts) {
            for (k, v) in &row.set {
                out.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    Ok(out)
}

/// Where the item goes from `step`: the first routing row that matches.
pub fn route_for(a: &Automation, step: &str, facts: &Facts) -> Result<Route, ResolveError> {
    let s = a
        .steps
        .get(step)
        .ok_or_else(|| ResolveError::UnknownStep(step.to_owned()))?;
    s.next
        .iter()
        .enumerate()
        .find(|(_, r)| guard_holds(&r.guard, facts))
        .map(|(i, r)| Route {
            row: i,
            goto: r.goto.clone(),
            ask: r.ask.clone(),
        })
        .ok_or_else(|| ResolveError::NoRoute(step.to_owned()))
}

/// Given these facts, which values `step` gets and where the item goes
/// next.
pub fn resolve(a: &Automation, step: &str, facts: &Facts) -> Result<Resolution, ResolveError> {
    Ok(Resolution {
        values: values_for(a, step, facts)?,
        route: route_for(a, step, facts)?,
    })
}
