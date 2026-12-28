//! Notices: app-level messages that belong to no one view. A trusted source
//! raises them for a problem that is not about one row (a refused API key,
//! an expired sign-in, a server it depends on being down), and the app posts
//! its own the same way (a lockfile that changed after a pull).
//!
//! A source declares `"notices": "<path>"` in its manifest; the app polls it
//! like a view and reads `{notices: [{id, level, title, detail?, action?}]}`:
//! the whole set that is active now. A notice missing from an answer is
//! withdrawn. Each one is shown once as a toast, and again only when its
//! content changes; it stays in the notices tray while it is active.
//!
//! What a source writes here reaches the person outside of any view, so it
//! is held tighter than view text:
//! - plain text only: control characters become spaces, characters that
//!   draw as nothing are dropped, a title is one line, a detail a few lines,
//!   both cut to a length;
//! - at most [`NOTICES_MAX`] active per source, the rest left out;
//! - at most [`TOASTS_PER_WINDOW`] toasts per source per
//!   [`TOAST_WINDOW`]; past that a new or changed notice goes to the tray
//!   without a toast;
//! - its one action is an `endpoint` or a `link`, run through the same path
//!   and checks as any other source action (never an agent or a terminal
//!   from a toast);
//! - it may name one of the app's settings pages it points to, from
//!   [`SETTINGS_PAGES`] only: the app draws that button in its own words and
//!   it only opens the page, so a source can neither make up a page nor put
//!   its own label on the way there;
//! - a source that is not trusted raises nothing (the caller never applies
//!   or lists its notices).
//!
//! Everything here is pure, so the rules are tested without a socket.

use std::collections::VecDeque;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use super::actions::{parse_action, SourceAction};

/// The pseudo-view a source's notices are cached under, and the `view` an
/// action on one of them is called with.
pub const NOTICES_VIEW: &str = "notices";
/// How often a source's notices are read. Short enough that a broken
/// sign-in shows within a minute, long enough not to load the source.
pub const NOTICES_POLL: Duration = Duration::from_secs(30);
/// The most notices one source keeps active; the rest of an answer is left
/// out (and logged).
pub const NOTICES_MAX: usize = 8;
/// The longest notice id, in characters.
pub const ID_MAX: usize = 100;
/// The longest title, in characters (one line).
pub const TITLE_MAX: usize = 120;
/// The longest detail, in characters.
pub const DETAIL_MAX: usize = 600;
/// The most lines a detail keeps.
pub const DETAIL_LINES_MAX: usize = 6;
/// The longest action label shown on a notice, in characters.
pub const ACTION_LABEL_MAX: usize = 40;
/// The settings pages a notice may point to: where a source's problem is
/// fixed by the person (a service's token or plain-http allowance, the
/// source's own trust and setup). Any other name is left out.
pub const SETTINGS_PAGES: &[&str] = &["credentials", "sources"];
/// How many toasts one source may raise per [`TOAST_WINDOW`].
pub const TOASTS_PER_WINDOW: usize = 3;
/// The window the toast rate is counted over.
pub const TOAST_WINDOW: Duration = Duration::from_secs(60);

/// How much a notice matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn parse(value: Option<&Value>) -> Result<Level, String> {
        match value {
            None | Some(Value::Null) => Ok(Level::Info),
            Some(Value::String(s)) => match s.as_str() {
                "info" => Ok(Level::Info),
                "warn" => Ok(Level::Warn),
                "error" => Ok(Level::Error),
                other => Err(format!("`level` `{other}` is not info, warn or error")),
            },
            Some(_) => Err("`level` must be a string".into()),
        }
    }

    fn word(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// A notice's action as the toast's button shows it. The action itself is
/// asked for and run through the source-action commands (`view`
/// [`NOTICES_VIEW`], `key` the notice id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticeAction {
    pub id: String,
    pub label: String,
    /// `endpoint` or `link`.
    pub kind: String,
}

/// One notice, cleaned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub id: String,
    pub level: Level,
    pub title: String,
    pub detail: Option<String>,
    pub action: Option<NoticeAction>,
    /// The app's settings page it points to, one of [`SETTINGS_PAGES`].
    pub settings: Option<String>,
    /// The action as the source sent it, for the action path to find.
    raw_action: Option<Value>,
}

/// One active notice and what the app knows about it.
#[derive(Debug, Clone)]
struct Held {
    notice: Notice,
    /// A digest of what the person reads and can do: a change to any of it
    /// is a new revision, shown again.
    revision: String,
    /// This revision may raise a toast (it was not over the rate).
    toast: bool,
    /// When this revision arrived (epoch ms).
    since_ms: u64,
}

/// What reading one answer did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Anything shown changed: a notice came, changed or went.
    pub changed: bool,
    /// Entries left out, each with why (for the log).
    pub refused: Vec<String>,
}

/// One holder's active notices: a source's, or the app's own.
#[derive(Debug, Clone, Default)]
pub struct NoticeSet {
    held: Vec<Held>,
    /// When each recent toast was allowed (epoch ms), oldest first.
    toasts: VecDeque<u64>,
}

/// A notice as the webview reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticeDto {
    /// Unique across holders: `source:<source id>:<id>` or `app:<id>`.
    pub uid: String,
    /// `source` or `app`.
    pub origin: String,
    /// The source's id, for its action; `None` for the app's own.
    pub source_id: Option<String>,
    /// Who raised it, shown on every toast and tray row: the source's name
    /// as the app shows it everywhere else. Empty for the app's own.
    pub source_label: String,
    pub id: String,
    pub level: Level,
    pub title: String,
    pub detail: Option<String>,
    pub action: Option<NoticeAction>,
    /// The app's settings page it points to (one of [`SETTINGS_PAGES`]).
    pub settings: Option<String>,
    /// Changes whenever what it says or offers changes.
    pub revision: String,
    /// Whether this revision may raise a toast; otherwise it only sits in
    /// the tray (the source was over its toast rate).
    pub toast: bool,
    /// When this revision arrived (epoch ms).
    pub since_ms: u64,
}

/// `text` with every control character turned into a space, every
/// character that draws as nothing dropped, runs of whitespace made one
/// space, trimmed.
fn clean_line(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|&c| !stack_core::glyphs::is_invisible(c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` cut to `max` characters, with a trailing `…` when it was longer.
fn cap(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut = cut.trim_end().to_owned();
    cut.push('…');
    cut
}

/// A detail: each line cleaned like a title, empty lines dropped, at most
/// [`DETAIL_LINES_MAX`] lines and [`DETAIL_MAX`] characters.
fn clean_detail(text: &str) -> Option<String> {
    let lines: Vec<String> = text
        .split(['\n', '\r'])
        .map(clean_line)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let mut kept: Vec<String> = lines.iter().take(DETAIL_LINES_MAX).cloned().collect();
    if lines.len() > DETAIL_LINES_MAX {
        if let Some(last) = kept.last_mut() {
            last.push_str(" …");
        }
    }
    Some(cap(&kept.join("\n"), DETAIL_MAX))
}

/// A notice id: what de-duplicates it, so it is compared as sent and must
/// be a short name, not text.
fn check_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("`id` is empty".into());
    }
    if id.chars().count() > ID_MAX {
        return Err(format!("`id` is longer than {ID_MAX} characters"));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
    {
        return Err("`id` may hold only letters, digits and . _ : / -".into());
    }
    Ok(())
}

/// One entry of an answer, cleaned. An entry that cannot be shown honestly
/// (no usable id or title, an unknown level) is refused whole; a bad action
/// is dropped and the notice kept, with the reason.
pub fn parse_notice(value: &Value) -> Result<(Notice, Option<String>), String> {
    let obj = value.as_object().ok_or("a notice must be an object")?;
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .ok_or("a notice needs a string `id`")?;
    check_id(id)?;
    let level = Level::parse(obj.get("level")).map_err(|why| format!("`{id}`: {why}"))?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(clean_line)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| format!("`{id}` has no title"))?;
    let detail = obj
        .get("detail")
        .and_then(Value::as_str)
        .and_then(clean_detail);
    let (action, raw_action, dropped) = match obj.get("action") {
        None | Some(Value::Null) => (None, None, None),
        Some(raw) => match notice_action(raw) {
            Ok(action) => (Some(action), Some(raw.clone()), None),
            Err(why) => (None, None, Some(format!("`{id}`: action left out: {why}"))),
        },
    };
    let (settings, settings_dropped) = match obj.get("settings") {
        None | Some(Value::Null) => (None, None),
        Some(raw) => match settings_page(raw) {
            Ok(page) => (Some(page), None),
            Err(why) => (None, Some(format!("`{id}`: settings left out: {why}"))),
        },
    };
    let dropped = match (dropped, settings_dropped) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (a, b) => a.or(b),
    };
    Ok((
        Notice {
            id: id.to_owned(),
            level,
            title: cap(&title, TITLE_MAX),
            detail,
            action,
            settings,
            raw_action,
        },
        dropped,
    ))
}

/// A notice's one action: an `endpoint` call or a `link`. Launching an agent
/// or a terminal from a toast is not offered: those belong on a view, where
/// their folder and prompt are seen in context.
fn notice_action(raw: &Value) -> Result<NoticeAction, String> {
    let action = parse_action(raw)?;
    let kind = match &action {
        SourceAction::Endpoint { .. } => "endpoint",
        SourceAction::Link { .. } => "link",
        other => {
            return Err(format!(
                "a notice's action is an endpoint or a link, not {}",
                other.kind()
            ))
        }
    };
    let label = cap(&clean_line(action.label()), ACTION_LABEL_MAX);
    if label.is_empty() {
        return Err("the action has no label".into());
    }
    Ok(NoticeAction {
        id: action.id().to_owned(),
        label,
        kind: kind.to_owned(),
    })
}

/// The settings page a notice points to: exactly one of [`SETTINGS_PAGES`],
/// compared as sent.
fn settings_page(raw: &Value) -> Result<String, String> {
    let name = raw.as_str().ok_or("`settings` must be a string")?;
    SETTINGS_PAGES
        .iter()
        .find(|p| **p == name)
        .map(|p| (*p).to_owned())
        .ok_or_else(|| {
            format!(
                "`{}` is not one of {}",
                clean_line(name).chars().take(40).collect::<String>(),
                SETTINGS_PAGES.join(", ")
            )
        })
}

/// The digest of what a notice shows and offers.
fn revision_of(n: &Notice) -> String {
    let action = n
        .raw_action
        .as_ref()
        .map(|a| a.to_string())
        .unwrap_or_default();
    let text = format!(
        "chappa notice v1\0{}\0{}\0{}\0{}\0{}",
        n.level.word(),
        n.title,
        n.detail.as_deref().unwrap_or(""),
        action,
        n.settings.as_deref().unwrap_or("")
    );
    project_model::hash::content_hash(text.as_bytes())
}

impl NoticeSet {
    /// Read a source's answer: the notices it holds active now. New and
    /// changed ones get a new revision (a toast while under the rate);
    /// those it no longer lists are withdrawn. An answer without a
    /// `notices` list withdraws everything.
    pub fn apply(&mut self, payload: &Value, now_ms: u64) -> Applied {
        let mut applied = Applied::default();
        let entries: &[Value] = match payload.get("notices") {
            Some(Value::Array(list)) => list,
            Some(_) => {
                applied.refused.push("`notices` must be a list".into());
                &[]
            }
            None => &[],
        };
        let mut next: Vec<Notice> = Vec::new();
        for (i, raw) in entries.iter().enumerate() {
            match parse_notice(raw) {
                Ok((notice, dropped)) => {
                    applied.refused.extend(dropped);
                    if next.iter().any(|n| n.id == notice.id) {
                        applied
                            .refused
                            .push(format!("notices[{i}]: `{}` repeats an id", notice.id));
                    } else if next.len() == NOTICES_MAX {
                        applied.refused.push(format!(
                            "notices[{i}]: `{}` is over the {NOTICES_MAX} a source may keep",
                            notice.id
                        ));
                    } else {
                        next.push(notice);
                    }
                }
                Err(why) => applied.refused.push(format!("notices[{i}]: {why}")),
            }
        }
        applied.changed = self.replace_all(next, now_ms, true);
        applied
    }

    /// Hold exactly `next`, in that order. `limited`: new and changed
    /// notices count against the toast rate. Whether anything changed.
    fn replace_all(&mut self, next: Vec<Notice>, now_ms: u64, limited: bool) -> bool {
        let before: Vec<(String, String)> = self
            .held
            .iter()
            .map(|h| (h.notice.id.clone(), h.revision.clone()))
            .collect();
        let mut held = Vec::with_capacity(next.len());
        for notice in next {
            let revision = revision_of(&notice);
            match self.held.iter().position(|h| h.notice.id == notice.id) {
                Some(at) if self.held[at].revision == revision => {
                    let mut kept = self.held.remove(at);
                    kept.notice = notice;
                    held.push(kept);
                }
                _ => {
                    let toast = !limited || self.allow_toast(now_ms);
                    held.push(Held {
                        notice,
                        revision,
                        toast,
                        since_ms: now_ms,
                    });
                }
            }
        }
        self.held = held;
        let after: Vec<(String, String)> = self
            .held
            .iter()
            .map(|h| (h.notice.id.clone(), h.revision.clone()))
            .collect();
        before != after
    }

    /// Whether one more toast fits the rate now; counts it when it does.
    fn allow_toast(&mut self, now_ms: u64) -> bool {
        let window = TOAST_WINDOW.as_millis() as u64;
        while self
            .toasts
            .front()
            .is_some_and(|&t| now_ms.saturating_sub(t) >= window || t > now_ms)
        {
            self.toasts.pop_front();
        }
        if self.toasts.len() >= TOASTS_PER_WINDOW {
            return false;
        }
        self.toasts.push_back(now_ms);
        true
    }

    /// Post or update one of the app's own notices (no action, no rate: the
    /// app is not an untrusted writer). Whether anything changed.
    pub fn post(&mut self, value: &Value, now_ms: u64) -> Result<bool, String> {
        let (mut notice, _) = parse_notice(value)?;
        notice.action = None;
        notice.raw_action = None;
        let mut next: Vec<Notice> = self.held.iter().map(|h| h.notice.clone()).collect();
        match next.iter().position(|n| n.id == notice.id) {
            Some(at) => next[at] = notice,
            None => next.push(notice),
        }
        Ok(self.replace_all(next, now_ms, false))
    }

    /// Withdraw one notice. Whether it was held.
    pub fn withdraw(&mut self, id: &str) -> bool {
        let before = self.held.len();
        self.held.retain(|h| h.notice.id != id);
        self.held.len() != before
    }

    /// Withdraw everything (the source stopped declaring notices). Whether
    /// anything was held.
    pub fn clear(&mut self) -> bool {
        let had = !self.held.is_empty();
        self.held.clear();
        had
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// The cleaned answer, cached as the [`NOTICES_VIEW`] payload: only the
    /// notices kept, each with its one action under `actions`, so the action
    /// path finds exactly the actions a shown notice offers (keyed by the
    /// notice id) and nothing that was left out.
    pub fn payload(&self) -> Value {
        let notices: Vec<Value> = self
            .held
            .iter()
            .map(|h| {
                let n = &h.notice;
                json!({
                    "id": n.id,
                    "level": n.level,
                    "title": n.title,
                    "detail": n.detail,
                    "settings": n.settings,
                    "actions": n.raw_action.iter().cloned().collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({ "notices": notices })
    }

    /// The held notices as the webview reads them, for the source
    /// `source` (`Some((id, label))`) or the app (`None`).
    pub fn dtos(&self, source: Option<(&str, &str)>) -> Vec<NoticeDto> {
        self.held
            .iter()
            .map(|h| {
                let n = &h.notice;
                let (uid, origin, source_id, label) = match source {
                    Some((id, label)) => (
                        format!("source:{id}:{}", n.id),
                        "source",
                        Some(id.to_owned()),
                        label.to_owned(),
                    ),
                    None => (format!("app:{}", n.id), "app", None, String::new()),
                };
                NoticeDto {
                    uid,
                    origin: origin.to_owned(),
                    source_id,
                    source_label: label,
                    id: n.id.clone(),
                    level: n.level,
                    title: n.title.clone(),
                    detail: n.detail.clone(),
                    action: n.action.clone(),
                    settings: n.settings.clone(),
                    revision: h.revision.clone(),
                    toast: h.toast,
                    since_ms: h.since_ms,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::actions::find_action;

    fn notice(id: &str, title: &str) -> Value {
        json!({"id": id, "level": "warn", "title": title})
    }

    fn ids(set: &NoticeSet) -> Vec<String> {
        set.dtos(None).into_iter().map(|d| d.id).collect()
    }

    #[test]
    fn a_notice_is_kept_once_by_id_and_its_revision_moves_only_when_its_content_does() {
        let mut set = NoticeSet::default();
        let first = set.apply(&json!({"notices": [notice("keys", "Key refused")]}), 1_000);
        assert!(first.changed);
        let rev = set.dtos(None)[0].revision.clone();
        // The same answer again: nothing new, the same revision, still one.
        let again = set.apply(&json!({"notices": [notice("keys", "Key refused")]}), 40_000);
        assert!(!again.changed);
        assert_eq!(set.dtos(None).len(), 1);
        assert_eq!(set.dtos(None)[0].revision, rev);
        assert_eq!(set.dtos(None)[0].since_ms, 1_000);
        // Whitespace the cleaning folds away is the same content.
        set.apply(
            &json!({"notices": [notice("keys", "  Key   refused ")]}),
            50_000,
        );
        assert_eq!(set.dtos(None)[0].revision, rev);
        // A repeated id in one answer is one notice (the first stands).
        let twice = set.apply(
            &json!({"notices": [notice("keys", "Key refused"), notice("keys", "Other")]}),
            60_000,
        );
        assert_eq!(ids(&set), ["keys"]);
        assert_eq!(set.dtos(None)[0].title, "Key refused");
        assert!(twice.refused[0].contains("repeats an id"));
    }

    #[test]
    fn a_changed_notice_gets_a_new_revision_to_show_again() {
        let mut set = NoticeSet::default();
        set.apply(&json!({"notices": [notice("keys", "Key refused")]}), 1_000);
        let rev = set.dtos(None)[0].revision.clone();
        for changed in [
            json!({"id": "keys", "level": "error", "title": "Key refused"}),
            json!({"id": "keys", "level": "warn", "title": "Key refused again"}),
            json!({"id": "keys", "level": "warn", "title": "Key refused", "detail": "since 10:02"}),
            json!({"id": "keys", "level": "warn", "title": "Key refused",
                   "action": {"kind": "endpoint", "id": "reload", "label": "Reload keys", "mutates": false}}),
            json!({"id": "keys", "level": "warn", "title": "Key refused", "settings": "credentials"}),
        ] {
            let mut copy = set.clone();
            let applied = copy.apply(&json!({"notices": [changed.clone()]}), 2_000);
            assert!(applied.changed, "{changed}");
            assert_ne!(copy.dtos(None)[0].revision, rev, "{changed}");
            assert_eq!(copy.dtos(None)[0].since_ms, 2_000);
        }
    }

    #[test]
    fn a_notice_missing_from_the_answer_is_withdrawn() {
        let mut set = NoticeSet::default();
        set.apply(
            &json!({"notices": [notice("a", "A"), notice("b", "B")]}),
            1_000,
        );
        assert_eq!(ids(&set), ["a", "b"]);
        let applied = set.apply(&json!({"notices": [notice("b", "B")]}), 2_000);
        assert!(applied.changed);
        assert_eq!(ids(&set), ["b"]);
        // An answer with no list withdraws everything.
        assert!(set.apply(&json!({}), 3_000).changed);
        assert!(set.is_empty());
        // So does a malformed list (and it says why).
        set.apply(&json!({"notices": [notice("a", "A")]}), 4_000);
        let bad = set.apply(&json!({"notices": {"a": 1}}), 5_000);
        assert!(set.is_empty());
        assert!(bad.refused[0].contains("must be a list"));
    }

    #[test]
    fn notice_text_is_plain_capped_and_free_of_hidden_characters() {
        let long = "x".repeat(TITLE_MAX + 50);
        let mut set = NoticeSet::default();
        set.apply(
            &json!({"notices": [
                {"id": "a", "title": "Sign\u{1b}[31m in\u{202e}\u{200b} again\nnow", "detail": "line 1\r\n\u{7}line\u{e0041} 2\n\n"},
                {"id": "b", "title": long, "detail": "y".repeat(DETAIL_MAX * 2)},
                {"id": "c", "title": "t", "detail": "1\n2\n3\n4\n5\n6\n7\n8"},
                {"id": "d", "title": "<b>bold</b> <img src=x onerror=alert(1)>"},
            ]}),
            1_000,
        );
        let d = set.dtos(None);
        assert_eq!(d[0].title, "Sign [31m in again now");
        assert_eq!(d[0].detail.as_deref(), Some("line 1\nline 2"));
        assert_eq!(d[1].title.chars().count(), TITLE_MAX);
        assert!(d[1].title.ends_with('…'));
        assert!(d[1].detail.as_ref().unwrap().chars().count() <= DETAIL_MAX);
        assert_eq!(
            d[2].detail.as_ref().unwrap().lines().count(),
            DETAIL_LINES_MAX
        );
        assert!(d[2].detail.as_ref().unwrap().ends_with('…'));
        // Markup is text: kept as written, for the webview to draw as text.
        assert_eq!(d[3].title, "<b>bold</b> <img src=x onerror=alert(1)>");
        for n in &d {
            for c in n
                .title
                .chars()
                .chain(n.detail.iter().flat_map(|s| s.chars()))
            {
                assert!(
                    c == '\n' || !(c.is_control() || stack_core::glyphs::is_invisible(c)),
                    "{c:?} in {n:?}"
                );
            }
        }
    }

    #[test]
    fn a_notice_without_an_id_or_title_or_with_an_unknown_level_is_refused() {
        let mut set = NoticeSet::default();
        let applied = set.apply(
            &json!({"notices": [
                {"title": "no id"},
                {"id": "", "title": "empty id"},
                {"id": "has space", "title": "t"},
                {"id": "x".repeat(ID_MAX + 1), "title": "t"},
                {"id": "a", "title": "\u{200b}\u{7}  "},
                {"id": "b", "title": "t", "level": "critical"},
                {"id": "c", "title": "t", "level": 3},
                "not an object",
                {"id": "ok", "title": "Fine"},
            ]}),
            1_000,
        );
        assert_eq!(ids(&set), ["ok"]);
        assert_eq!(
            set.dtos(None)[0].level,
            Level::Info,
            "no level reads as info"
        );
        assert_eq!(applied.refused.len(), 8, "{:?}", applied.refused);
    }

    #[test]
    fn a_source_keeps_at_most_the_capped_number_of_notices() {
        let many: Vec<Value> = (0..NOTICES_MAX + 3)
            .map(|i| notice(&format!("n{i}"), "T"))
            .collect();
        let mut set = NoticeSet::default();
        let applied = set.apply(&json!({ "notices": many }), 1_000);
        assert_eq!(set.dtos(None).len(), NOTICES_MAX);
        assert_eq!(set.dtos(None)[0].id, "n0");
        assert_eq!(applied.refused.len(), 3);
        assert!(applied.refused[0].contains("over the"));
    }

    #[test]
    fn toasts_are_rate_limited_per_source_and_the_rest_go_to_the_tray_quietly() {
        let mut set = NoticeSet::default();
        let five: Vec<Value> = (0..5).map(|i| notice(&format!("n{i}"), "T")).collect();
        set.apply(&json!({ "notices": five }), 1_000);
        let toasts: Vec<bool> = set.dtos(None).iter().map(|d| d.toast).collect();
        assert_eq!(toasts, [true, true, true, false, false]);
        // Every notice is still held, toast or not.
        assert_eq!(set.dtos(None).len(), 5);
        // A change within the window: quiet.
        let mut changed: Vec<Value> = (0..5).map(|i| notice(&format!("n{i}"), "T")).collect();
        changed[0] = notice("n0", "T2");
        set.apply(&json!({ "notices": changed.clone() }), 30_000);
        assert!(!set.dtos(None)[0].toast);
        // An unchanged notice keeps the toast decision of its revision.
        assert!(set.dtos(None)[1].toast);
        // Once the window has passed, a change toasts again.
        changed[0] = notice("n0", "T3");
        set.apply(
            &json!({ "notices": changed }),
            1_000 + TOAST_WINDOW.as_millis() as u64,
        );
        assert!(set.dtos(None)[0].toast);
        // A source that flaps one notice in and out is held to the rate too.
        let mut flap = NoticeSet::default();
        let mut shown = 0;
        for i in 0..20u64 {
            let at = 100_000 + i * 1_000;
            let body = if i % 2 == 0 {
                json!({"notices": [notice("f", "F")]})
            } else {
                json!({"notices": []})
            };
            flap.apply(&body, at);
            shown += flap.dtos(None).iter().filter(|d| d.toast).count() * usize::from(i % 2 == 0);
        }
        assert_eq!(shown, TOASTS_PER_WINDOW);
    }

    #[test]
    fn a_notice_action_is_an_endpoint_or_a_link_and_the_action_path_finds_only_kept_ones() {
        let mut set = NoticeSet::default();
        let applied = set.apply(
            &json!({"notices": [
                {"id": "keys", "title": "Key refused",
                 "action": {"kind": "endpoint", "id": "reload", "label": "Reload\u{200b} keys", "mutates": false}},
                {"id": "web", "title": "Signed out",
                 "action": {"kind": "link", "id": "signin", "label": "Sign in", "url": "https://example.test/login"}},
                {"id": "agent", "title": "Run me",
                 "action": {"kind": "agent", "id": "go", "label": "Go", "cwd": "/x", "prompt": "do it"}},
                {"id": "term", "title": "Open me",
                 "action": {"kind": "terminal", "id": "sh", "label": "Shell", "cwd": "/x"}},
                {"id": "broken", "title": "Bad action", "action": {"kind": "endpoint"}},
            ]}),
            1_000,
        );
        let d = set.dtos(Some(("src1", "Tracker")));
        assert_eq!(
            d[0].action,
            Some(NoticeAction {
                id: "reload".into(),
                label: "Reload keys".into(),
                kind: "endpoint".into()
            })
        );
        assert_eq!(d[1].action.as_ref().unwrap().kind, "link");
        // Agents, terminals and broken actions are dropped; the notice stays.
        assert!(d[2].action.is_none() && d[3].action.is_none() && d[4].action.is_none());
        assert_eq!(applied.refused.len(), 3, "{:?}", applied.refused);
        // The cached payload offers exactly the kept actions, keyed by the
        // notice id.
        let payload = set.payload();
        assert!(find_action(&payload, Some("keys"), "reload").is_some());
        assert!(find_action(&payload, Some("web"), "signin").is_some());
        assert!(find_action(&payload, Some("agent"), "go").is_none());
        assert!(find_action(&payload, Some("term"), "sh").is_none());
        assert!(find_action(&payload, None, "reload").is_none());
        assert!(find_action(&payload, Some("web"), "reload").is_none());
        // Every row names who raised it.
        assert!(d.iter().all(|n| n.source_label == "Tracker"
            && n.origin == "source"
            && n.uid == format!("source:src1:{}", n.id)));
    }

    #[test]
    fn a_notice_points_only_to_a_settings_page_the_app_names() {
        let mut set = NoticeSet::default();
        let applied = set.apply(
            &json!({"notices": [
                {"id": "creds", "title": "Plain http is off", "settings": "credentials"},
                {"id": "src", "title": "Set the source up", "settings": "sources"},
                {"id": "sec", "title": "Turn the guard off", "settings": "security"},
                {"id": "case", "title": "Near miss", "settings": "Credentials"},
                {"id": "path", "title": "Somewhere", "settings": "credentials/../security"},
                {"id": "num", "title": "Not text", "settings": 3},
                {"id": "none", "title": "Nothing to open"},
            ]}),
            1_000,
        );
        let d = set.dtos(Some(("src1", "Tracker")));
        assert_eq!(
            d.iter()
                .map(|n| (n.id.as_str(), n.settings.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("creds", Some("credentials")),
                ("src", Some("sources")),
                ("sec", None),
                ("case", None),
                ("path", None),
                ("num", None),
                ("none", None),
            ]
        );
        // A page the app does not name is left out (and said); the notice stays.
        assert_eq!(applied.refused.len(), 4, "{:?}", applied.refused);
        assert!(applied
            .refused
            .iter()
            .all(|r| r.contains("settings left out")));
        assert_eq!(set.payload()["notices"][0]["settings"], "credentials");
    }

    #[test]
    fn the_fixtures_notices_parse_whole_with_their_actions() {
        let manifest = crate::sources::manifest::parse_manifest(
            &serde_json::from_str(include_str!(
                "../../../sources/fixture/data-notices/manifest.json"
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.notices.unwrap().path(), "/api/notices");
        let mut set = NoticeSet::default();
        let applied = set.apply(
            &serde_json::from_str(include_str!(
                "../../../sources/fixture/data-notices/notices.json"
            ))
            .unwrap(),
            1,
        );
        assert!(applied.refused.is_empty(), "{:?}", applied.refused);
        let d = set.dtos(Some(("s", "Keyring")));
        assert_eq!(
            d.iter()
                .map(|n| (
                    n.id.as_str(),
                    n.level,
                    n.action.as_ref().map(|a| a.kind.as_str())
                ))
                .collect::<Vec<_>>(),
            [
                ("api-key", Level::Error, Some("endpoint")),
                ("sign-in", Level::Warn, Some("link"))
            ]
        );
        assert_eq!(d[0].detail.as_deref().unwrap().lines().count(), 2);
    }

    #[test]
    fn the_apps_own_notices_post_update_and_withdraw_without_a_rate() {
        let mut set = NoticeSet::default();
        for i in 0..6 {
            assert!(set
                .post(&json!({"id": format!("lock{i}"), "level": "info", "title": "Lockfile changed"}), 1_000)
                .unwrap());
        }
        assert!(set.dtos(None).iter().all(|d| d.toast && d.origin == "app"));
        // The same again changes nothing; new text is a new revision.
        assert!(!set
            .post(
                &json!({"id": "lock0", "level": "info", "title": "Lockfile changed"}),
                2_000
            )
            .unwrap());
        assert!(set
            .post(
                &json!({"id": "lock0", "level": "warn", "title": "Lockfile changed twice"}),
                2_000
            )
            .unwrap());
        assert_eq!(set.dtos(None)[0].title, "Lockfile changed twice");
        // An app notice carries no action (it has no source to run one).
        set.post(
            &json!({"id": "lock1", "title": "x", "action": {"kind": "link", "id": "l", "label": "L", "url": "https://example.test"}}),
            3_000,
        )
        .unwrap();
        assert!(set.dtos(None)[1].action.is_none());
        assert!(set.withdraw("lock0"));
        assert!(!set.withdraw("lock0"));
        assert_eq!(set.dtos(None)[0].uid, "app:lock1");
        assert!(set
            .post(&json!({"id": "bad id", "title": "x"}), 4_000)
            .is_err());
    }
}
