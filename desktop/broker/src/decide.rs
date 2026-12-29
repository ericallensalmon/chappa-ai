//! Which layer decides a call, and how the call reads.
//!
//! 1. The locked layer ([`crate::builtin`]): credential-printing calls are
//!    denied; nothing overrides it.
//! 2. The person's overrides. An `allow` override (a loosening) counts
//!    only while it carries the person's key approval; a `gate` or `deny`
//!    override (a tightening) always counts, but can only make the outcome
//!    stricter, never looser, so a planted one cannot open anything.
//! 3. The baseline: the project file's rules (or, for a service the person
//!    added, that service's own rules).
//! 4. Nothing matched: refused, or a one-time ask when the person turned
//!    that option on.
//!
//! Within a layer the strictest matching rule wins.

use serde::Serialize;

use crate::call::{Call, Kind};
use crate::catalog;
use crate::pattern::{fill, Captures, Pattern, Tok};
use crate::policy::{Effect, Rule, Service};

/// The layer that decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    Builtin,
    Baseline,
    Override,
    Unknown,
}

impl Layer {
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Builtin => "builtin",
            Layer::Baseline => "baseline",
            Layer::Override => "override",
            Layer::Unknown => "unknown",
        }
    }
}

/// An override as the decision sees it.
#[derive(Debug, Clone)]
pub struct OverrideRule {
    pub id: String,
    pub effect: Effect,
    pub pattern: Pattern,
    pub text: String,
    pub say: Option<String>,
    /// For an allow override: whether the person's approval of it verifies.
    pub approved: bool,
}

/// The decision about one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub effect: Effect,
    pub layer: Layer,
    /// The deciding rule as written (or why the locked layer refused).
    pub rule: String,
    pub say: String,
    pub kind: Kind,
    /// The sentence is a reading of the call, not a rule's or the catalog's.
    pub guess: bool,
    pub highlight: bool,
    pub captures: Captures,
    /// The deciding rule's pattern, for an "always" of the same shape.
    pub shape: Option<String>,
}

fn strictest<T>(items: impl Iterator<Item = (Effect, T)>) -> Option<(Effect, T)> {
    let mut best: Option<(Effect, T)> = None;
    for (e, t) in items {
        if best.as_ref().is_none_or(|(b, _)| e > *b) {
            best = Some((e, t));
        }
    }
    best
}

/// Decide `call` on `service`. `base_layer` is the layer the service's own
/// rules count as (the baseline for a project's service, the override layer
/// for one the person added); `unknown_asks` whether a call nothing matches
/// may be asked about once.
pub fn decide(
    service: &Service,
    base_layer: Layer,
    overrides: &[OverrideRule],
    call: &Call,
    unknown_asks: bool,
    host: Option<&str>,
) -> Verdict {
    let program = service.def.cli.as_ref().map(|c| c.program.as_str());
    if let Some(why) = crate::builtin::denial(call) {
        let say = catalog::guess(call, host, program);
        return Verdict {
            effect: Effect::Deny,
            layer: Layer::Builtin,
            rule: why,
            say,
            kind: call.guessed_kind(),
            guess: true,
            highlight: true,
            captures: Vec::new(),
            shape: None,
        };
    }
    let words = call.words();
    let base = strictest(
        service
            .rules
            .iter()
            .filter_map(|r| r.matches(call).map(|c| (r.effect, (r, c)))),
    );
    let allow_ov = overrides
        .iter()
        .filter(|o| o.effect == Effect::Allow && o.approved)
        .find_map(|o| o.pattern.matches(&words).map(|c| (o, c)));
    let tight = strictest(
        overrides
            .iter()
            .filter(|o| o.effect != Effect::Allow)
            .filter_map(|o| o.pattern.matches(&words).map(|c| (o.effect, (o, c)))),
    );

    enum From<'a> {
        Rule(&'a Rule, Captures, Layer),
        Ov(&'a OverrideRule, Captures),
    }
    let mut cand: Option<(Effect, From)> = match (allow_ov, base) {
        (Some((o, c)), _) => Some((Effect::Allow, From::Ov(o, c))),
        (None, Some((e, (r, c)))) => Some((e, From::Rule(r, c, base_layer))),
        (None, None) => None,
    };
    if let Some((te, (o, c))) = tight {
        if cand.as_ref().is_none_or(|(e, _)| te > *e) {
            cand = Some((te, From::Ov(o, c)));
        }
    }
    let pack = service.def.pack.as_deref();
    let (effect, layer, rule, sentence, captures, shape) = match cand {
        Some((e, From::Rule(r, c, layer))) => {
            let s = catalog::rule_sentence(r, &c, pack, call);
            (e, layer, r.text.clone(), s, c, Some(r.text.clone()))
        }
        Some((e, From::Ov(o, c))) => {
            let s = o
                .say
                .as_ref()
                .map(|say| (fill(say, &c), None, false))
                .or_else(|| catalog::describe(pack?, call).map(|(s, k, h)| (s, Some(k), h)));
            (
                e,
                Layer::Override,
                o.text.clone(),
                s,
                c,
                Some(o.text.clone()),
            )
        }
        None => {
            let s = pack
                .and_then(|p| catalog::describe(p, call))
                .map(|(s, k, h)| (s, Some(k), h));
            let effect = if unknown_asks {
                Effect::Gate
            } else {
                Effect::Deny
            };
            (
                effect,
                Layer::Unknown,
                "not in the policy".to_owned(),
                s,
                Vec::new(),
                None,
            )
        }
    };
    let (say, kind, highlight, guess) = match sentence {
        Some((say, kind, hl)) => (
            say,
            kind.unwrap_or_else(|| call.guessed_kind()),
            hl,
            layer == Layer::Unknown,
        ),
        None => (
            catalog::guess(call, host, program),
            call.guessed_kind(),
            false,
            true,
        ),
    };
    let highlight = highlight || kind == Kind::Delete || call.looks_risky();
    Verdict {
        effect,
        layer,
        rule,
        say,
        kind,
        guess,
        highlight,
        captures,
        shape,
    }
}

/// The pattern of a call nothing matched, made into a shape: every number
/// becomes `{number}`. `None` when a word cannot be written as a pattern
/// word (it holds braces, or is a bare `*`).
pub fn shape_of_call(call: &Call) -> Option<String> {
    let words = call.words();
    let mut out = Vec::new();
    for w in &words {
        if !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit()) && w.len() <= 18 {
            out.push("{number}".to_owned());
        } else if w.contains(['{', '}'])
            || w == "*"
            || w.is_empty()
            || w.contains(char::is_whitespace)
        {
            return None;
        } else {
            out.push(w.clone());
        }
    }
    Some(match call {
        Call::Http { .. } => format!("{} /{}", out[0], out[1..].join("/")),
        Call::Cli { .. } => out.join(" "),
    })
}

/// How an "always" of `scope` reads before it is confirmed: the sentence
/// with every capture shown as "any <name>" for a shape.
pub fn shape_sentence(say_template: Option<&str>, pattern: &Pattern) -> String {
    match say_template {
        Some(t) => {
            let caps: Captures = pattern
                .toks()
                .iter()
                .filter_map(|t| match t {
                    Tok::Number(Some(n)) | Tok::OneOf(Some(n), _) | Tok::Any(Some(n)) => {
                        Some((n.clone(), format!("(any {n})")))
                    }
                    _ => None,
                })
                .collect();
            fill(t, &caps)
        }
        None => format!("Calls of the shape {pattern}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{parse_section, Service};

    fn service(rules: &str) -> Service {
        let v: stack_core::yaml::Value = stack_core::yaml::from_str(&format!(
            "services: {{ s: {{ pack: forge, http: {{ base: 'https://h.example.com' }}, cli: {{ program: tool }}, rules: {rules} }} }}"
        ))
        .unwrap();
        parse_section(&v).unwrap().remove(0)
    }

    fn ov(effect: Effect, text: &str, approved: bool) -> OverrideRule {
        let (_, pattern) = crate::policy::parse_rule_text(text).unwrap();
        OverrideRule {
            id: "o".into(),
            effect,
            pattern,
            text: text.into(),
            say: None,
            approved,
        }
    }

    fn get(path: &str) -> Call {
        Call::http("GET", path, None).unwrap()
    }

    #[test]
    fn the_locked_layer_beats_every_other_layer() {
        let s = service("[ { allow: 'GET /*' }, { allow: 'auth token' } ]");
        let ovs = [
            ov(Effect::Allow, "GET /tokens", true),
            ov(Effect::Allow, "auth token", true),
        ];
        let v = decide(&s, Layer::Baseline, &ovs, &get("/tokens"), true, None);
        assert_eq!((v.effect, v.layer), (Effect::Deny, Layer::Builtin));
        let c = Call::cli(vec!["auth".into(), "token".into()]).unwrap();
        let v = decide(&s, Layer::Baseline, &ovs, &c, true, None);
        assert_eq!((v.effect, v.layer), (Effect::Deny, Layer::Builtin));
        // Negative control: the same allow decides a call the locked layer
        // does not cover.
        let v = decide(&s, Layer::Baseline, &ovs, &get("/repos"), true, None);
        assert_eq!(v.effect, Effect::Allow);
    }

    #[test]
    fn overrides_beat_the_baseline_but_only_an_approved_allow_loosens() {
        let s = service("[ { gate: 'GET /repos/{o}/{r}/pulls' }, { deny: 'GET /x' } ]");
        let call = get("/repos/a/b/pulls");
        // Baseline alone: gate.
        let v = decide(&s, Layer::Baseline, &[], &call, false, None);
        assert_eq!((v.effect, v.layer), (Effect::Gate, Layer::Baseline));
        // An approved allow override wins.
        let v = decide(
            &s,
            Layer::Baseline,
            &[ov(Effect::Allow, "GET /repos/{o}/{r}/pulls", true)],
            &call,
            false,
            None,
        );
        assert_eq!((v.effect, v.layer), (Effect::Allow, Layer::Override));
        // The same override without the person's approval counts for nothing.
        let v = decide(
            &s,
            Layer::Baseline,
            &[ov(Effect::Allow, "GET /repos/{o}/{r}/pulls", false)],
            &call,
            false,
            None,
        );
        assert_eq!((v.effect, v.layer), (Effect::Gate, Layer::Baseline));
        // A tightening override applies without approval...
        let v = decide(
            &s,
            Layer::Baseline,
            &[ov(Effect::Deny, "GET /repos/*", false)],
            &get("/repos/a"),
            true,
            None,
        );
        assert_eq!((v.effect, v.layer), (Effect::Deny, Layer::Override));
        // ...but never loosens: a gate override over a baseline deny stays deny.
        let v = decide(
            &s,
            Layer::Baseline,
            &[ov(Effect::Gate, "GET /x", false)],
            &get("/x"),
            false,
            None,
        );
        assert_eq!((v.effect, v.layer), (Effect::Deny, Layer::Baseline));
        // And a tightening override beats an approved allow override.
        let v = decide(
            &s,
            Layer::Baseline,
            &[
                ov(Effect::Allow, "GET /repos/{o}/{r}/pulls", true),
                ov(Effect::Deny, "GET /repos/*", false),
            ],
            &get("/repos/a"),
            false,
            None,
        );
        assert_eq!(v.effect, Effect::Deny);
    }

    #[test]
    fn an_unknown_call_is_refused_unless_the_one_time_ask_is_on() {
        let s = service("[ { allow: 'GET /a' } ]");
        let v = decide(
            &s,
            Layer::Baseline,
            &[],
            &get("/b"),
            false,
            Some("h.example.com"),
        );
        assert_eq!((v.effect, v.layer), (Effect::Deny, Layer::Unknown));
        let v = decide(
            &s,
            Layer::Baseline,
            &[],
            &get("/b"),
            true,
            Some("h.example.com"),
        );
        assert_eq!((v.effect, v.layer), (Effect::Gate, Layer::Unknown));
        assert!(v.guess);
        assert_eq!(v.say, "Read: GET /b on h.example.com");
        // Negative control: a rule that matches is not unknown.
        let v = decide(&s, Layer::Baseline, &[], &get("/a"), false, None);
        assert_eq!((v.effect, v.layer), (Effect::Allow, Layer::Baseline));
    }

    #[test]
    fn within_a_layer_the_strictest_matching_rule_wins() {
        let s = service("[ { allow: 'GET /*' }, { gate: 'GET /a' } ]");
        let v = decide(&s, Layer::Baseline, &[], &get("/a"), false, None);
        assert_eq!(v.effect, Effect::Gate);
        assert_eq!(v.rule, "GET /a");
    }

    #[test]
    fn sentences_come_from_the_rule_then_the_pack_then_a_guess() {
        let s = service(
            "[ { gate: 'PUT /repos/{owner}/{repo}/pulls/{id:number}/merge' }, \
               { gate: 'DELETE /x/{n}', say: 'Remove {n}' }, { gate: 'POST /y' } ]",
        );
        let v = decide(
            &s,
            Layer::Baseline,
            &[],
            &Call::http("PUT", "/repos/o/r/pulls/3/merge", None).unwrap(),
            false,
            None,
        );
        assert_eq!(v.say, "Merge pull request #3 in o/r");
        assert!(v.highlight && !v.guess);
        let v = decide(
            &s,
            Layer::Baseline,
            &[],
            &Call::http("DELETE", "/x/k", None).unwrap(),
            false,
            None,
        );
        assert_eq!(
            (v.say.as_str(), v.kind, v.highlight),
            ("Remove k", Kind::Delete, true)
        );
        let v = decide(
            &s,
            Layer::Baseline,
            &[],
            &Call::http("POST", "/y", None).unwrap(),
            false,
            None,
        );
        assert!(v.guess);
        assert_eq!(v.kind, Kind::Change);
    }

    #[test]
    fn a_call_becomes_a_shape_with_numbers_as_wildcards() {
        let c = Call::http("PUT", "/repos/o/r/pulls/12/merge", None).unwrap();
        assert_eq!(
            shape_of_call(&c).unwrap(),
            "PUT /repos/o/r/pulls/{number}/merge"
        );
        let c = Call::cli(vec!["pr".into(), "show".into(), "--id".into(), "4".into()]).unwrap();
        assert_eq!(shape_of_call(&c).unwrap(), "pr show --id {number}");
        let c = Call::cli(vec!["q".into(), "{x}".into()]).unwrap();
        assert!(shape_of_call(&c).is_none());
    }
}
