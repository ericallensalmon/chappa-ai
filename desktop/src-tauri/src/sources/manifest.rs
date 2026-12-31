//! The source manifest (`GET /chappa/v1/manifest`): parsing, the closed
//! endpoint list, the poll-interval clamp, the trust hash, and the two
//! address rules (loopback only; paths relative to the source's address).
//!
//! Everything here is pure, so the rules are tested without a socket.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use project_model::link_hosts::{any_port_host, check_any_port_host};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::actions::{parse_action, NoteRule, SourceAction};
use super::identity::MANIFEST_PATH;
use super::issue_keys::{check_issue_keys, IssueKeys};

/// The one contract version this build speaks. Changes within it are
/// additive; a breaking change would move to `/chappa/v2`.
pub const CONTRACT_VERSION: u64 = 1;
/// `pollSeconds` bounds. Below 15 s a poller would be a load on the
/// source's upstream; above an hour the view would be stale by any reading.
pub const POLL_MIN: Duration = Duration::from_secs(15);
pub const POLL_MAX: Duration = Duration::from_secs(3600);
/// What a view polls at when the manifest names no interval.
pub const POLL_DEFAULT: Duration = Duration::from_secs(60);
/// The optional `workflows` list is fetched like a view, at this cadence.
pub const WORKFLOWS_POLL: Duration = Duration::from_secs(300);
/// A failing view backs off exponentially up to this multiple of its
/// interval, so a source that is down is probed, not hammered, and comes
/// back within eight intervals of recovering.
pub const BACKOFF_CAP_MULTIPLIER: u32 = 8;
/// The rail views a source can serve, in rail order.
pub const VIEW_NAMES: [&str; 4] = ["work", "prs", "attention", "environment"];
/// The pseudo-view under which the `workflows` list is cached.
pub const WORKFLOWS_VIEW: &str = "workflows";
/// The views whose rows another source's `itemActions` may be offered on.
pub const ITEM_ACTION_VIEWS: [&str; 2] = ["work", "prs"];
/// `on.sources` value meaning "the rows of every other source".
pub const ANY_SOURCE: &str = "*";

/// A path the source named in its manifest. Private field: the ONLY ways
/// to get one are parsing a manifest and [`Endpoint::manifest`], so a request
/// for a path the source did not declare cannot be expressed at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Endpoint(String);

impl Endpoint {
    /// The manifest route itself, the one fixed path of the contract.
    pub fn manifest() -> Self {
        Endpoint(MANIFEST_PATH.to_owned())
    }

    pub fn path(&self) -> &str {
        &self.0
    }

    pub(crate) fn declared(path: &str, what: &str) -> Result<Self, ManifestError> {
        validate_endpoint_path(path)
            .map_err(|why| ManifestError::Invalid(format!("{what}: {why}")))?;
        Ok(Endpoint(path.to_owned()))
    }

    /// A path a TRUSTED source's own payload named (a `panel` action's
    /// `endpoint`). The caller has already found the path in the cached
    /// payload — that lookup is the closed list for panels, as the manifest
    /// is for views — and this applies the same shape rules.
    pub(crate) fn named_in_payload(path: &str) -> Result<Self, String> {
        validate_endpoint_path(path)?;
        Ok(Endpoint(path.to_owned()))
    }

    /// This endpoint with its `{placeholder}` filled in (`jobs/{id}`,
    /// `item/{key}`). The value is percent-encoded so a job id with `/`,
    /// `?` or spaces stays one path segment and cannot reach another route.
    pub fn with_placeholder(&self, name: &str, value: &str) -> Endpoint {
        let slot = format!("{{{name}}}");
        Endpoint(self.0.replace(&slot, &percent_encode(value)))
    }

    /// Whether the path carries `{name}` (a `jobs` path needs `{id}`).
    pub fn has_placeholder(&self, name: &str) -> bool {
        self.0.contains(&format!("{{{name}}}"))
    }
}

/// RFC 3986 unreserved characters pass; everything else, byte by byte, is
/// `%XX`. Strict on purpose: the value fills ONE path segment.
pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// One view the source serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ViewEndpoint {
    pub list: Endpoint,
    /// Item detail, with a `{key}` placeholder (Work only).
    pub item: Option<Endpoint>,
    /// Already clamped to [`POLL_MIN`]..=[`POLL_MAX`].
    pub poll: Duration,
    /// Actions drawn in the view's page header. They are the view's own
    /// actions (`target.key` = null, like the payload's own `actions`):
    /// listed, judged and run through the same path, never on their own.
    pub header_actions: Vec<SourceAction>,
    /// How the view draws its rows; presentation only.
    pub layout: ViewLayout,
}

/// The views a source may lay out as a table and give primary row actions.
pub const LAYOUT_VIEWS: [&str; 2] = ["work", "prs"];
/// The most header actions a view keeps; the rest are dropped.
pub const HEADER_ACTIONS_MAX: usize = 8;
/// The most columns a table layout keeps.
pub const LAYOUT_COLUMNS_MAX: usize = 12;
/// The most item actions a view may draw on each row.
pub const PRIMARY_MAX: usize = 2;
const COLUMN_KINDS: [&str; 7] = ["text", "chip", "date", "user", "link", "number", "metric"];
const COLUMN_ALIGNS: [&str; 3] = ["left", "right", "center"];
const COLUMN_WIDTHS: [&str; 3] = ["auto", "narrow", "wide"];
/// Longest column key and label kept.
const COLUMN_TEXT_MAX: usize = 80;

/// How a view draws its rows. Every field is presentation: read leniently,
/// so a value this build does not know (a later column kind, a misspelt
/// layout) falls back to the default instead of refusing the source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewLayout {
    /// `"table"` draws the declared columns; anything else is the list.
    pub table: bool,
    pub columns: Vec<ViewColumn>,
    /// The starting order, on a declared column.
    pub sort: Option<ViewSort>,
    /// Up to [`PRIMARY_MAX`] item action ids drawn on each row.
    pub primary: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewColumn {
    pub key: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<String>,
    pub sortable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ViewSort {
    pub key: String,
    /// `asc` or `desc`.
    pub dir: String,
}

/// One line of text from `v`: control characters dropped, trimmed, cut to
/// `max` characters; `None` when nothing is left.
fn short_text(v: Option<&Value>, max: usize) -> Option<String> {
    let s: String = v?
        .as_str()?
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max)
        .collect();
    (!s.is_empty()).then_some(s)
}

/// A view's `layout`, `columns`, `sort` and `primary`, read leniently (see
/// [`ViewLayout`]). A table without one usable column is the list.
fn parse_layout(view: &serde_json::Map<String, Value>) -> ViewLayout {
    let mut columns: Vec<ViewColumn> = Vec::new();
    for raw in view
        .get("columns")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(c) = raw.as_object() else { continue };
        let Some(key) = short_text(c.get("key"), COLUMN_TEXT_MAX) else {
            continue;
        };
        if columns.iter().any(|x| x.key == key) {
            continue;
        }
        let pick = |field: &str, known: &[&str]| -> Option<String> {
            c.get(field)
                .and_then(Value::as_str)
                .filter(|s| known.contains(s))
                .map(str::to_owned)
        };
        columns.push(ViewColumn {
            label: short_text(c.get("label"), COLUMN_TEXT_MAX).unwrap_or_else(|| key.clone()),
            kind: pick("kind", &COLUMN_KINDS),
            align: pick("align", &COLUMN_ALIGNS),
            width: pick("width", &COLUMN_WIDTHS),
            sortable: c.get("sortable") == Some(&Value::Bool(true)),
            key,
        });
        if columns.len() == LAYOUT_COLUMNS_MAX {
            break;
        }
    }
    let table = view.get("layout").and_then(Value::as_str) == Some("table") && !columns.is_empty();
    if !table {
        columns.clear();
    }
    let sort = view.get("sort").and_then(Value::as_object).and_then(|s| {
        let key = s.get("key").and_then(Value::as_str)?;
        columns.iter().any(|c| c.key == key).then(|| ViewSort {
            key: key.to_owned(),
            dir: if s.get("dir").and_then(Value::as_str) == Some("desc") {
                "desc".into()
            } else {
                "asc".into()
            },
        })
    });
    let mut primary: Vec<String> = Vec::new();
    for id in view
        .get("primary")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let Some(id) = id.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if !primary.iter().any(|p| p == id) {
            primary.push(id.to_owned());
        }
        if primary.len() == PRIMARY_MAX {
            break;
        }
    }
    ViewLayout {
        table,
        columns,
        sort,
        primary,
    }
}

/// A view's `headerActions`: each parsed as any action a source sends. An
/// entry that does not parse, or repeats an id, is left out (and logged),
/// as a payload's broken action is: one bad button does not take the
/// source down. A mutating endpoint without a confirm text is kept here
/// and left out where actions are judged, like every other.
fn parse_header_actions(name: &str, view: &serde_json::Map<String, Value>) -> Vec<SourceAction> {
    let mut out: Vec<SourceAction> = Vec::new();
    let list = match view.get("headerActions") {
        None | Some(Value::Null) => return out,
        Some(Value::Array(list)) => list,
        Some(_) => {
            log::warn!("[sources] views.{name}.headerActions is not a list; left out");
            return out;
        }
    };
    for (i, raw) in list.iter().enumerate() {
        match parse_action(raw) {
            Ok(action) if out.iter().any(|a| a.id() == action.id()) => {
                log::warn!(
                    "[sources] views.{name}.headerActions[{i}]: the id `{}` is used twice; left out",
                    action.id()
                );
            }
            Ok(action) => out.push(action),
            Err(why) => log::warn!("[sources] views.{name}.headerActions[{i}]: {why}; left out"),
        }
        if out.len() == HEADER_ACTIONS_MAX {
            break;
        }
    }
    out
}

/// The parsed, validated manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Manifest {
    pub id: String,
    pub label: String,
    pub version: String,
    /// Only the known view names, in [`VIEW_NAMES`] order.
    pub views: BTreeMap<String, ViewEndpoint>,
    pub workflows: Option<Endpoint>,
    pub actions: Option<Endpoint>,
    pub jobs: Option<Endpoint>,
    /// As declared (the trust hash sorts its own copy).
    pub link_hosts: Vec<String>,
    pub roots: Vec<String>,
    /// Actions this source offers on OTHER sources' rows (a "Start work"
    /// before the source has anything of its own about the item).
    pub item_actions: Vec<ItemAction>,
    /// Where the app posts the owner rows this source adds to, each time
    /// one changes (`{source, key, item}`), so it sees a tracker's status
    /// move without waiting for the next action.
    pub owner_updates: Option<Endpoint>,
    /// Where the source lists the notices it raises now (see
    /// [`super::notices`]). Part of what the user trusts: a source that
    /// starts raising notices asks again.
    pub notices: Option<Endpoint>,
    /// Where this source's keys link from other rows' text: a pattern that
    /// finds them and the URL each opens, on one of `link_hosts`.
    pub issue_keys: Option<IssueKeys>,
    /// Where a stack runner lists the ports a contained agent's gateway may
    /// forward now (`{ports: [..]}`). Read-only, so not part of the trust
    /// hash; only a trusted source is ever asked.
    pub gateway_ports: Option<Endpoint>,
    /// The forge writes it declares (see [`super::writes`]): a closed list
    /// of operations, each through a credential broker service. Part of
    /// what the user trusts.
    pub writes: super::writes::Writes,
    /// The item fields it declares (`fields`), read by automations as
    /// `source.<name>` facts, and its spend field. Part of what the user
    /// trusts: what an automation may route on is what was approved.
    #[serde(skip)]
    pub fields: automation::source_fields::Declared,
}

/// One `itemActions` entry: always an `endpoint` action (an agent or a
/// terminal would need a folder that cannot exist yet), plus where it is
/// offered. A mutating one carries its confirm text, or the manifest is
/// refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemAction {
    pub action: SourceAction,
    /// `work` or `prs`.
    pub view: String,
    /// The manifest ids of the sources whose rows get it, sorted; `["*"]`
    /// for every other source.
    pub sources: Vec<String>,
}

impl ItemAction {
    pub fn id(&self) -> &str {
        self.action.id()
    }

    /// Whether it is offered on a `view` row owned by the source whose
    /// manifest id is `owner`.
    pub fn offered_on(&self, view: &str, owner: &str) -> bool {
        self.view == view && self.sources.iter().any(|s| s == ANY_SOURCE || s == owner)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    /// A different contract version: the source (or the app) needs an update.
    NeedsUpdate { contract: Option<u64> },
    /// Not a manifest this build can use; the reason is shown as the error.
    Invalid(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::NeedsUpdate { contract: Some(c) } => {
                write!(
                    f,
                    "the source speaks contract version {c}; this app speaks {CONTRACT_VERSION}"
                )
            }
            ManifestError::NeedsUpdate { contract: None } => {
                f.write_str("the manifest names no contract version")
            }
            ManifestError::Invalid(why) => write!(f, "unusable manifest: {why}"),
        }
    }
}

/// Parse and validate a manifest body. Unknown fields and unknown view
/// names are ignored (additive changes within the contract). A wrong
/// contract version is reported as [`ManifestError::NeedsUpdate`] before
/// anything else is looked at, so the user sees "needs update", not a
/// validation message about a shape this build does not know.
pub fn parse_manifest(value: &Value) -> Result<Manifest, ManifestError> {
    let obj = value
        .as_object()
        .ok_or_else(|| ManifestError::Invalid("not a JSON object".into()))?;
    match obj.get("contract").and_then(Value::as_u64) {
        Some(CONTRACT_VERSION) => {}
        other => return Err(ManifestError::NeedsUpdate { contract: other }),
    }
    let source = obj
        .get("source")
        .and_then(Value::as_object)
        .ok_or_else(|| ManifestError::Invalid("no `source` object".into()))?;
    let text = |map: &serde_json::Map<String, Value>, key: &str| -> Result<String, ManifestError> {
        map.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                ManifestError::Invalid(format!("`source.{key}` must be a non-empty string"))
            })
    };
    let id = text(source, "id")?;
    let label = text(source, "label")?;
    // The id and label name the source on every chip and dialog that says
    // what it does; a character that does not show as itself would make
    // two different names read the same.
    for (key, value) in [("id", &id), ("label", &label)] {
        if let Some(c) = stack_core::glyphs::first_hidden(value, &[]) {
            return Err(ManifestError::Invalid(format!(
                "`source.{key}` holds U+{:04X}, a character that does not show as itself",
                c as u32
            )));
        }
    }
    let version = text(source, "version")?;

    let mut views = BTreeMap::new();
    if let Some(declared) = obj.get("views") {
        let declared = declared
            .as_object()
            .ok_or_else(|| ManifestError::Invalid("`views` must be an object".into()))?;
        for name in VIEW_NAMES {
            let Some(view) = declared.get(name) else {
                continue;
            };
            let view = view.as_object().ok_or_else(|| {
                ManifestError::Invalid(format!("`views.{name}` must be an object"))
            })?;
            let list = view.get("list").and_then(Value::as_str).ok_or_else(|| {
                ManifestError::Invalid(format!("`views.{name}.list` must be a path"))
            })?;
            let list = Endpoint::declared(list, &format!("views.{name}.list"))?;
            let item = match view.get("item") {
                None | Some(Value::Null) => None,
                Some(Value::String(path)) => {
                    Some(Endpoint::declared(path, &format!("views.{name}.item"))?)
                }
                Some(_) => {
                    return Err(ManifestError::Invalid(format!(
                        "`views.{name}.item` must be a path"
                    )))
                }
            };
            let poll = match view.get("pollSeconds") {
                None | Some(Value::Null) => POLL_DEFAULT,
                Some(Value::Number(n)) => clamp_poll(n.as_f64().unwrap_or(0.0)),
                Some(_) => {
                    return Err(ManifestError::Invalid(format!(
                        "`views.{name}.pollSeconds` must be a number"
                    )))
                }
            };
            let layout = if LAYOUT_VIEWS.contains(&name) {
                parse_layout(view)
            } else {
                ViewLayout::default()
            };
            views.insert(
                name.to_owned(),
                ViewEndpoint {
                    list,
                    item,
                    poll,
                    header_actions: parse_header_actions(name, view),
                    layout,
                },
            );
        }
    }
    let optional = |key: &str| -> Result<Option<Endpoint>, ManifestError> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(path)) => Endpoint::declared(path, key).map(Some),
            Some(_) => Err(ManifestError::Invalid(format!("`{key}` must be a path"))),
        }
    };
    let strings = |key: &str| -> Result<Vec<String>, ManifestError> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            ManifestError::Invalid(format!(
                                "`{key}` entries must be non-empty strings"
                            ))
                        })
                })
                .collect(),
            Some(_) => Err(ManifestError::Invalid(format!("`{key}` must be a list"))),
        }
    };
    let link_hosts = strings("linkHosts")?;
    for host in &link_hosts {
        validate_link_host(host)
            .map_err(|why| ManifestError::Invalid(format!("linkHosts `{host}`: {why}")))?;
    }
    let roots = strings("roots")?;
    for root in &roots {
        validate_root(root)
            .map_err(|why| ManifestError::Invalid(format!("roots `{root}`: {why}")))?;
    }
    Ok(Manifest {
        id,
        label,
        version,
        views,
        workflows: optional("workflows")?,
        actions: optional("actions")?,
        jobs: optional("jobs")?,
        roots,
        item_actions: parse_item_actions(obj.get("itemActions"))?,
        owner_updates: optional("ownerUpdates")?,
        notices: optional("notices")?,
        gateway_ports: optional("gatewayPorts")?,
        writes: super::writes::parse_writes(obj.get("writes"))?,
        fields: automation::source_fields::Declared::from_json(obj.get("fields"))
            .map_err(ManifestError::Invalid)?,
        issue_keys: parse_issue_keys(obj.get("issueKeys"), &link_hosts)?,
        link_hosts,
    })
}

/// `issueKeys: {pattern, url}`. A bad one refuses the manifest, as a bad
/// path does: a pattern outside the safe grammar or a URL off the declared
/// hosts is never half-used.
fn parse_issue_keys(
    value: Option<&Value>,
    link_hosts: &[String],
) -> Result<Option<IssueKeys>, ManifestError> {
    let entry = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(entry)) => entry,
        Some(_) => {
            return Err(ManifestError::Invalid(
                "`issueKeys` must be an object with `pattern` and `url`".into(),
            ))
        }
    };
    let field = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| ManifestError::Invalid(format!("`issueKeys.{key}` must be a string")))
    };
    check_issue_keys(field("pattern")?, field("url")?, link_hosts)
        .map(Some)
        .map_err(|why| ManifestError::Invalid(format!("issueKeys {why}")))
}

/// A root must name one folder whatever the app's working directory is:
/// rooted (`/srv/x`, `C:\x`, and on Windows `\x`), never relative
/// (`x`, `./x`, `~/x`, `C:x`), and free of `..`.
fn validate_root(root: &str) -> Result<(), &'static str> {
    let path = std::path::Path::new(root);
    if !path.has_root() {
        return Err("must be an absolute folder");
    }
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err("must not climb with `..`");
    }
    Ok(())
}

/// `itemActions`: a list of endpoint actions, each with `on: {view, sources}`.
/// Any bad entry refuses the manifest (as a bad path does): an action the
/// user is asked to trust must mean exactly what it says.
fn parse_item_actions(value: Option<&Value>) -> Result<Vec<ItemAction>, ManifestError> {
    let list = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) => list,
        Some(_) => {
            return Err(ManifestError::Invalid(
                "`itemActions` must be a list".into(),
            ))
        }
    };
    let mut out: Vec<ItemAction> = Vec::new();
    for (i, raw) in list.iter().enumerate() {
        let bad = |why: String| ManifestError::Invalid(format!("itemActions[{i}]: {why}"));
        let action = parse_action(raw).map_err(bad)?;
        if !matches!(action, SourceAction::Endpoint { .. }) {
            return Err(bad(format!(
                "`{}` is a `{}` action; only `endpoint` actions can be offered on other sources' rows",
                action.id(),
                action.kind()
            )));
        }
        if action.is_unconfirmable_mutation() {
            return Err(bad(format!(
                "`{}` changes something and has no `confirm` text",
                action.id()
            )));
        }
        if out.iter().any(|a| a.id() == action.id()) {
            return Err(bad(format!("the id `{}` is used twice", action.id())));
        }
        let on = raw
            .get("on")
            .and_then(Value::as_object)
            .ok_or_else(|| bad("`on` must be an object with `view` and `sources`".into()))?;
        let view = on
            .get("view")
            .and_then(Value::as_str)
            .filter(|v| ITEM_ACTION_VIEWS.contains(v))
            .ok_or_else(|| {
                bad(format!(
                    "`on.view` must be one of {}",
                    ITEM_ACTION_VIEWS.join(", ")
                ))
            })?
            .to_owned();
        let mut sources: Vec<String> = match on.get("sources") {
            Some(Value::String(s)) if s == ANY_SOURCE => vec![ANY_SOURCE.to_owned()],
            Some(Value::Array(ids)) => ids
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            bad("`on.sources` entries must be non-empty source ids".into())
                        })
                })
                .collect::<Result<_, _>>()?,
            _ => {
                return Err(bad(
                    "`on.sources` must be a list of source ids or \"*\"".into()
                ))
            }
        };
        if sources.iter().any(|s| s == ANY_SOURCE) {
            sources = vec![ANY_SOURCE.to_owned()];
        }
        sources.sort();
        sources.dedup();
        out.push(ItemAction {
            action,
            view,
            sources,
        });
    }
    Ok(out)
}

/// A manifest path is RELATIVE TO THE SOURCE'S ADDRESS: an absolute path on
/// the same host, nothing more. A URL (`http://…`), a protocol-relative
/// `//host/…`, a bare `host/path`, or anything with whitespace or control
/// characters is refused, so a manifest can never point the poller at
/// another host, and so the request line stays one line.
pub fn validate_endpoint_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("empty path".into());
    }
    if !path.starts_with('/') {
        return Err(format!(
            "`{path}` is not relative to the source's address (must start with `/`)"
        ));
    }
    if path.starts_with("//") {
        return Err(format!("`{path}` would name another host"));
    }
    if path.contains("://") {
        return Err(format!("`{path}` is a URL, not a path"));
    }
    if path.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err(format!(
            "`{path}` contains whitespace or control characters"
        ));
    }
    if path.split(['/', '?', '#']).any(|seg| seg == "..") {
        return Err(format!("`{path}` climbs with `..`"));
    }
    Ok(())
}

/// A link host is a bare host name (optionally `:port`): no scheme, no
/// path. The one wildcard is a whole port, `host:*` (any port on that
/// host), and only on a host that names one party (see
/// [`project_model::link_hosts`]). The later link enforcement compares
/// hosts exactly.
fn validate_link_host(host: &str) -> Result<(), String> {
    if host.contains("://") || host.contains('/') {
        return Err("must be a bare host name, no scheme or path".into());
    }
    if host.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err("contains whitespace or control characters".into());
    }
    if let Some(bare) = any_port_host(host) {
        return check_any_port_host(&bare);
    }
    if host.contains('*') {
        return Err(
            "the only wildcard allowed is a whole port (`host:*`), never part of the host".into(),
        );
    }
    Ok(())
}

/// Clamp a declared `pollSeconds` into the contract's range; a value that is
/// not a positive number polls at the minimum.
pub fn clamp_poll(seconds: f64) -> Duration {
    if !seconds.is_finite() || seconds <= 0.0 {
        return POLL_MIN;
    }
    Duration::from_secs_f64(seconds).clamp(POLL_MIN, POLL_MAX)
}

/// The delay before the next attempt after `failures` consecutive failures
/// of a view polled every `poll`: `poll × 2^failures`, capped at
/// `poll × 8`. Zero failures is the plain interval.
pub fn backoff_delay(poll: Duration, failures: u32) -> Duration {
    let factor = 2u32
        .saturating_pow(failures.min(8))
        .min(BACKOFF_CAP_MULTIPLIER);
    poll.saturating_mul(factor)
}

/// The address a source listens on must be a loopback IP literal with a
/// port. A host name (even `localhost`) is refused: it needs a resolver,
/// and what it resolves to is not under this check's control.
pub fn parse_loopback_addr(text: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = text
        .trim()
        .parse()
        .map_err(|_| format!("`{text}` is not an `ip:port` address"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "`{text}` is not a loopback address; a source must listen on 127.0.0.1 or [::1]"
        ));
    }
    if addr.port() == 0 {
        return Err(format!("`{text}` names no port"));
    }
    Ok(addr)
}

/// What the user approves: the source's id and the lists it asked for.
/// Sorted copies, so the hash does not change when a source reorders them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustSummary {
    pub id: String,
    pub label: String,
    pub link_hosts: Vec<String>,
    pub roots: Vec<String>,
    pub views: Vec<String>,
    /// The actions it offers on other sources' rows, sorted by id.
    pub item_actions: Vec<ItemActionSummary>,
    /// It is sent the rows of other sources' items it adds to, whenever one
    /// changes.
    pub owner_updates: bool,
    /// It may raise notices: a toast and an entry in the notices tray.
    pub notices: bool,
    /// What in other rows' text it turns into links, and where they open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_keys: Option<IssueKeysSummary>,
    /// The actions its views' page headers offer, in view order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ActionSummary>,
    /// The item fields it declares for automations, `<name>: <type>`,
    /// sorted by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    /// For a launched source: the files it runs, by content (changed ones
    /// first against what was kept when it was last trusted). Empty for an
    /// attached source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<stack_core::content_trust::FilesSummary>,
    /// For a launched source: how it is held to what is trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<super::HoldSummary>,
    /// What was trusted for it last, for the list of what changed.
    pub previous: crate::trust_prompt::Previous<SourceContent>,
    pub hash: String,
}

impl TrustSummary {
    /// How it is held and the files it runs, as plain text (the exact
    /// details a prompt folds away, and what logs and tests read).
    pub fn content_text(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        if let Some(h) = &self.hold {
            out.push(h.exact.clone());
        }
        for f in &self.files {
            for c in &f.changes {
                out.push(format!("{} changed since trusted: {}", f.what, c.text));
                out.extend(c.files.iter().map(|l| format!("    {l}")));
            }
            out.push(format!(
                "{} covered by content ({} {}; a change to any asks again):",
                f.what,
                f.total,
                if f.total == 1 { "file" } else { "files" }
            ));
            out.extend(f.files.iter().map(|l| format!("    {l}")));
            out.extend(f.packages.iter().map(|l| format!("    {l}")));
            if let Some(r) = &f.refusal {
                out.push(format!("{} cannot be trusted: {r}", f.what));
            }
        }
        out.join("\n")
    }
}

/// What is kept of a source's trust prompt when it is trusted, to say what
/// changed at the next one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceContent {
    pub label: String,
    pub views: Vec<String>,
    pub link_hosts: Vec<String>,
    pub roots: Vec<String>,
    #[serde(default)]
    pub actions: Vec<ActionSummary>,
    #[serde(default)]
    pub item_actions: Vec<ItemActionSummary>,
    #[serde(default)]
    pub owner_updates: bool,
    #[serde(default)]
    pub notices: bool,
    #[serde(default)]
    pub issue_keys: Option<IssueKeysSummary>,
    #[serde(default)]
    pub fields: Vec<String>,
    /// How it was held ([`super::guard::Hold::tag`]), with its trust folder.
    #[serde(default)]
    pub hold: Option<String>,
}

impl SourceContent {
    pub fn of(t: &TrustSummary) -> SourceContent {
        SourceContent {
            label: t.label.clone(),
            views: t.views.clone(),
            link_hosts: t.link_hosts.clone(),
            roots: t.roots.clone(),
            actions: t.actions.clone(),
            item_actions: t.item_actions.clone(),
            owner_updates: t.owner_updates,
            notices: t.notices,
            issue_keys: t.issue_keys.clone(),
            fields: t.fields.clone(),
            hold: t.hold.as_ref().map(|h| h.tag.clone()),
        }
    }
}

/// One action a view's page header offers, as the trust prompt lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionSummary {
    pub id: String,
    pub label: String,
    pub view: String,
    /// `agent`, `terminal`, `endpoint`, `link` or `panel`.
    pub kind: String,
    pub mutates: bool,
    #[serde(default)]
    pub confirm: Option<String>,
}

/// What the trust dialog says about a source's issue keys: the pattern
/// that finds them and the host their links open on (the full template
/// too, for the record).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueKeysSummary {
    pub pattern: String,
    pub url: String,
    pub host: String,
}

/// What the trust dialog says about one item action, and what the webview
/// needs to know which rows to ask about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemActionSummary {
    pub id: String,
    pub label: String,
    pub view: String,
    pub sources: Vec<String>,
    pub mutates: bool,
    pub confirm: Option<String>,
}

/// JSON with every object's keys sorted, so a source re-serialising the same
/// `params` in another key order keeps the same hash.
fn canonical_value(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical_value(&map[k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_value)
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => other.to_string(),
    }
}

/// One item action in canonical form: everything that decides what it does
/// and where it is offered.
fn canonical_item_action(item: &ItemAction) -> String {
    let quoted = |s: &str| Value::String(s.to_owned()).to_string();
    let (mutates, confirm, params, note, inputs, preview) = match &item.action {
        SourceAction::Endpoint {
            mutates,
            confirm,
            params,
            note,
            inputs,
            preview,
            ..
        } => (
            *mutates,
            confirm.as_deref(),
            params.as_ref(),
            *note,
            inputs.as_slice(),
            *preview,
        ),
        _ => (false, None, None, None, &[][..], false),
    };
    let note = note.map(|n| match n {
        NoteRule::Optional => "optional",
        NoteRule::Required => "required",
    });
    let sources: Vec<String> = item.sources.iter().map(|s| quoted(s)).collect();
    // What it asks for is part of what it does; left out when it asks for
    // nothing, so an item action trusted before inputs existed keeps its form.
    let inputs = if inputs.is_empty() {
        String::new()
    } else {
        format!(
            ",\"inputs\":{}",
            canonical_value(&serde_json::to_value(inputs).unwrap_or(Value::Null))
        )
    };
    // An action whose question the source writes when it is clicked asks
    // something the trust prompt cannot show; left out when it does not, so
    // every item action trusted before keeps its form.
    let inputs = if preview {
        format!("{inputs},\"preview\":true")
    } else {
        inputs
    };
    format!(
        "{{\"id\":{},\"label\":{},\"mutates\":{},\"confirm\":{},\"note\":{},\"params\":{},\"view\":{},\"sources\":[{}]{}}}",
        quoted(item.id()),
        quoted(item.action.label()),
        mutates,
        confirm.map_or_else(|| "null".to_owned(), quoted),
        note.map_or_else(|| "null".to_owned(), quoted),
        params.map_or_else(|| "null".to_owned(), canonical_value),
        quoted(&item.view),
        sources.join(","),
        inputs
    )
}

fn sorted_item_actions(manifest: &Manifest) -> Vec<&ItemAction> {
    let mut items: Vec<&ItemAction> = manifest.item_actions.iter().collect();
    items.sort_by(|a, b| a.id().cmp(b.id()));
    items
}

/// The canonical JSON the trust hash is taken over:
/// `{"id":…,"linkHosts":[sorted],"roots":[sorted],"views":[sorted keys]}`
/// with exactly those keys in that order and no whitespace, plus
/// `"itemActions":[…sorted by id]` after `views` when the source offers
/// any, then `"ownerUpdates":"<path>"` when it asks to be sent owner rows,
/// then `"issueKeys":{"pattern":…,"url":…}` when it links issue keys,
/// then `"notices"` and `"writes"` (see [`super::writes::canonical_writes`]),
/// then `"fields":{"<name>":"<type>",…}` when it declares item fields
/// (each left out otherwise, so a source without them keeps the hash it was
/// trusted under). Built by hand rather than through a map so the key order
/// cannot depend on how `serde_json` was compiled.
pub fn canonical_trust_json(manifest: &Manifest) -> String {
    let mut hosts = manifest.link_hosts.clone();
    hosts.sort();
    hosts.dedup();
    let mut roots = manifest.roots.clone();
    roots.sort();
    roots.dedup();
    let views: Vec<&String> = manifest.views.keys().collect(); // BTreeMap: sorted
    let list = |items: &[String]| -> String {
        let quoted: Vec<String> = items
            .iter()
            .map(|s| Value::String(s.clone()).to_string())
            .collect();
        format!("[{}]", quoted.join(","))
    };
    let view_names: Vec<String> = views.into_iter().cloned().collect();
    let items = sorted_item_actions(manifest);
    let item_actions = if items.is_empty() {
        String::new()
    } else {
        format!(
            ",\"itemActions\":[{}]",
            items
                .into_iter()
                .map(canonical_item_action)
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    let owner_updates = match &manifest.owner_updates {
        Some(path) => format!(
            ",\"ownerUpdates\":{}",
            Value::String(path.path().to_owned())
        ),
        None => String::new(),
    };
    // Where issue-key links open is something the user approves: adding
    // them, or moving them to another site, asks again. The pattern and the
    // rest of the URL only decide which text links and which page on that
    // already approved site it opens, so editing them (a new project
    // prefix, another path) does not; the dialog still shows both.
    let issue_keys = match &manifest.issue_keys {
        Some(keys) => format!(
            ",\"issueKeys\":{{\"origin\":{}}}",
            Value::String(issue_key_origin(keys))
        ),
        None => String::new(),
    };
    // Raising notices puts the source's words in front of the person
    // outside its views: starting to, or moving where they are read from,
    // asks again. Left out when it raises none, so every hash trusted
    // before keeps its form.
    let notices = match &manifest.notices {
        Some(path) => format!(",\"notices\":{}", Value::String(path.path().to_owned())),
        None => String::new(),
    };
    // Writing to a forge in the person's name: declaring a write, moving
    // it, or sending it through another broker service asks again. Left out
    // when it declares none, so every hash trusted before keeps its form.
    let writes = super::writes::canonical_writes(&manifest.writes);
    // What automations may route on, and what counts as spend: declaring a
    // field, changing its type or dropping it asks again. Left out when it
    // declares none, so every hash trusted before keeps its form.
    let fields = if manifest.fields.is_empty() {
        String::new()
    } else {
        format!(",\"fields\":{}", manifest.fields.canonical_json())
    };
    format!(
        "{{\"id\":{},\"linkHosts\":{},\"roots\":{},\"views\":{}{}{}{}{}{}{}}}",
        Value::String(manifest.id.clone()),
        list(&hosts),
        list(&roots),
        list(&view_names),
        item_actions,
        owner_updates,
        issue_keys,
        notices,
        writes,
        fields
    )
}

/// `scheme://host` of where a source's issue keys open.
fn issue_key_origin(keys: &IssueKeys) -> String {
    let scheme = keys
        .url
        .split("://")
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    format!("{scheme}://{}", keys.url_host())
}

/// The trust hash: BLAKE3 hex of [`canonical_trust_json`], like the project
/// file's content hash. Trust covers exactly this hash; any change to the
/// id, the hosts, the roots, the set of views or the item actions re-arms
/// the gate.
pub fn trust_hash(manifest: &Manifest) -> String {
    project_model::hash::content_hash(canonical_trust_json(manifest).as_bytes())
}

pub fn trust_summary(manifest: &Manifest) -> TrustSummary {
    let mut link_hosts = manifest.link_hosts.clone();
    link_hosts.sort();
    link_hosts.dedup();
    let mut roots = manifest.roots.clone();
    roots.sort();
    roots.dedup();
    TrustSummary {
        id: manifest.id.clone(),
        label: manifest.label.clone(),
        link_hosts,
        roots,
        views: manifest.views.keys().cloned().collect(),
        item_actions: sorted_item_actions(manifest)
            .into_iter()
            .map(|item| {
                let (mutates, confirm) = match &item.action {
                    SourceAction::Endpoint {
                        mutates, confirm, ..
                    } => (*mutates, confirm.clone()),
                    _ => (false, None),
                };
                ItemActionSummary {
                    id: item.id().to_owned(),
                    label: item.action.label().to_owned(),
                    view: item.view.clone(),
                    sources: item.sources.clone(),
                    mutates,
                    confirm,
                }
            })
            .collect(),
        owner_updates: manifest.owner_updates.is_some(),
        notices: manifest.notices.is_some(),
        issue_keys: manifest.issue_keys.as_ref().map(|k| IssueKeysSummary {
            pattern: k.pattern.clone(),
            url: k.url.clone(),
            host: k.url_host(),
        }),
        actions: manifest
            .views
            .iter()
            .flat_map(|(view, v)| {
                v.header_actions.iter().map(move |a| {
                    let (kind, mutates, confirm) = match a {
                        SourceAction::Agent { .. } => ("agent", false, None),
                        SourceAction::Terminal { .. } => ("terminal", false, None),
                        SourceAction::Endpoint {
                            mutates, confirm, ..
                        } => ("endpoint", *mutates, confirm.clone()),
                        SourceAction::Link { .. } => ("link", false, None),
                        SourceAction::Panel { .. } => ("panel", false, None),
                    };
                    ActionSummary {
                        id: a.id().to_owned(),
                        label: a.label().to_owned(),
                        view: view.clone(),
                        kind: kind.to_owned(),
                        mutates,
                        confirm,
                    }
                })
            })
            .chain(super::writes::summaries(&manifest.writes))
            .collect(),
        fields: manifest.fields.lines(),
        files: Vec::new(),
        hold: None,
        previous: crate::trust_prompt::Previous::First,
        hash: trust_hash(manifest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The example source's manifest, verbatim: the parser must accept what
    /// the documentation tells source authors to write.
    const FIXTURE: &str = include_str!("../../../sources/fixture/data/manifest.json");

    fn fixture() -> Manifest {
        parse_manifest(&serde_json::from_str(FIXTURE).unwrap()).unwrap()
    }

    #[test]
    fn the_fixture_manifest_parses_with_every_field() {
        let m = fixture();
        assert_eq!(
            (m.id.as_str(), m.label.as_str(), m.version.as_str()),
            ("fixture", "Fixture", "0.1.0")
        );
        assert_eq!(
            m.views.keys().cloned().collect::<Vec<_>>(),
            ["attention", "environment", "prs", "work"]
        );
        assert_eq!(m.views["work"].list.path(), "/api/work");
        assert_eq!(
            m.views["work"].item.as_ref().unwrap().path(),
            "/api/work/{key}"
        );
        assert_eq!(m.views["work"].poll, Duration::from_secs(60));
        assert_eq!(m.views["prs"].poll, Duration::from_secs(300));
        assert_eq!(
            m.views["attention"].poll, POLL_DEFAULT,
            "no pollSeconds = the default"
        );
        assert!(m.views["prs"].item.is_none());
        assert_eq!(m.workflows.as_ref().unwrap().path(), "/api/workflows");
        assert_eq!(m.actions.as_ref().unwrap().path(), "/api/actions");
        assert_eq!(m.jobs.as_ref().unwrap().path(), "/api/jobs/{id}");
        assert_eq!(m.link_hosts, ["registry.example", "dev.example.test"]);
        assert_eq!(m.roots, ["/srv/example"]);
        let ids = |v: &ViewEndpoint| {
            v.header_actions
                .iter()
                .map(|a| a.id().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&m.views["work"]), ["resync-work", "open-board"]);
        assert_eq!(ids(&m.views["prs"]), ["request-reviews"]);
        assert_eq!(m.views["work"].layout.primary, ["agent-here", "ping"]);
        assert!(!m.views["work"].layout.table);
        let prs = &m.views["prs"].layout;
        assert!(prs.table);
        assert_eq!(
            prs.columns
                .iter()
                .map(|c| c.key.as_str())
                .collect::<Vec<_>>(),
            [
                "repo",
                "number",
                "title",
                "author",
                "status",
                "size",
                "lastTouchedUtc"
            ]
        );
        assert_eq!(
            prs.sort,
            Some(ViewSort {
                key: "lastTouchedUtc".into(),
                dir: "desc".into()
            })
        );
        assert_eq!(prs.primary, ["checks"]);
    }

    fn work_view(view: Value) -> ViewEndpoint {
        let mut v = view;
        v["list"] = json!("/w");
        let m = parse_manifest(&json!({
            "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
            "views": {"work": v, "environment": {"list": "/e", "layout": "table", "columns": [{"key": "a"}], "primary": ["p"]}}
        }))
        .unwrap();
        assert_eq!(
            m.views["environment"].layout,
            ViewLayout::default(),
            "only Work and PRs take a layout"
        );
        m.views["work"].clone()
    }

    #[test]
    fn a_view_layout_is_read_leniently_and_a_view_without_one_is_the_list() {
        // No layout fields: the list, exactly as before they existed.
        assert_eq!(work_view(json!({})).layout, ViewLayout::default());
        // A layout this build does not know, or a table without one usable
        // column, is the list; a source is never refused over how it looks.
        for odd in [
            json!({"layout": "kanban", "columns": [{"key": "title"}]}),
            json!({"layout": "table"}),
            json!({"layout": "table", "columns": "title"}),
            json!({"layout": "table", "columns": [{"label": "no key"}, 3, null]}),
            json!({"layout": 7, "columns": [{"key": "title"}]}),
        ] {
            let l = work_view(odd.clone()).layout;
            assert!(
                !l.table && l.columns.is_empty() && l.sort.is_none(),
                "{odd}"
            );
        }
        let l = work_view(json!({
            "layout": "table",
            "columns": [
                {"key": "title", "label": "Title", "kind": "text", "width": "wide", "sortable": true},
                {"key": "title", "label": "again"},
                {"key": "points", "kind": "progress", "align": "middle", "width": "huge", "sortable": "yes"},
                {"key": "  who\u{7}  ", "kind": "user"},
            ],
            "sort": {"key": "points", "dir": "down"},
        }))
        .layout;
        assert!(l.table);
        assert_eq!(
            l.columns,
            [
                ViewColumn {
                    key: "title".into(),
                    label: "Title".into(),
                    kind: Some("text".into()),
                    align: None,
                    width: Some("wide".into()),
                    sortable: true,
                },
                ViewColumn {
                    key: "points".into(),
                    label: "points".into(),
                    kind: None,
                    align: None,
                    width: None,
                    sortable: false,
                },
                ViewColumn {
                    key: "who".into(),
                    label: "who".into(),
                    kind: Some("user".into()),
                    align: None,
                    width: None,
                    sortable: false,
                },
            ],
            "the first of a key stands, unknown values fall back, text is one trimmed line"
        );
        assert_eq!(
            l.sort,
            Some(ViewSort {
                key: "points".into(),
                dir: "asc".into()
            })
        );
        // A sort on a column the table does not have is no sort.
        let l =
            work_view(json!({"layout": "table", "columns": [{"key": "a"}], "sort": {"key": "b"}}))
                .layout;
        assert_eq!(l.sort, None);
        // At most twelve columns.
        let many: Vec<Value> = (0..20).map(|i| json!({"key": format!("c{i}")})).collect();
        let l = work_view(json!({"layout": "table", "columns": many})).layout;
        assert_eq!(l.columns.len(), LAYOUT_COLUMNS_MAX);
        assert_eq!(l.columns[11].key, "c11");
    }

    #[test]
    fn a_view_draws_at_most_two_distinct_primary_actions_on_its_rows() {
        let p = |v: Value| work_view(json!({"primary": v})).layout.primary;
        assert_eq!(p(json!(["a", "a", " ", 5, "b", "c"])), ["a", "b"]);
        assert_eq!(p(json!(["only"])), ["only"]);
        assert!(p(json!("a")).is_empty());
        // Primary actions need no table.
        assert!(!work_view(json!({"primary": ["a"]})).layout.table);
    }

    #[test]
    fn header_actions_parse_like_a_payloads_and_leave_out_what_does_not() {
        let ids = |v: Value| {
            work_view(json!({"headerActions": v}))
                .header_actions
                .iter()
                .map(|a| a.id().to_owned())
                .collect::<Vec<_>>()
        };
        assert!(ids(json!(null)).is_empty());
        assert!(ids(json!("sync")).is_empty(), "not a list: none");
        assert_eq!(
            ids(json!([
                {"kind": "endpoint", "id": "sync", "label": "Sync", "mutates": false},
                {"kind": "endpoint", "id": "sync", "label": "Sync again", "mutates": false},
                {"kind": "launch-missiles", "id": "odd", "label": "Odd"},
                {"kind": "link", "id": "board", "label": "Board"},
                {"kind": "panel", "id": "away", "label": "Away", "endpoint": "http://elsewhere.example/x"},
                {"kind": "endpoint", "id": "wipe", "label": "Wipe", "mutates": true},
                {"kind": "link", "id": "docs", "label": "Docs", "url": "https://registry.example/docs"},
            ])),
            ["sync", "away", "wipe", "docs"],
            "a repeated id, an unknown kind and a link without a url are left out; a panel off the \
             source and a change without a confirm are kept here and judged where every action is"
        );
        let many: Vec<Value> = (0..12)
            .map(|i| json!({"kind": "endpoint", "id": format!("a{i}"), "label": "A", "mutates": false}))
            .collect();
        assert_eq!(ids(Value::Array(many)).len(), HEADER_ACTIONS_MAX);
        // Every view may declare them.
        let m = parse_manifest(&json!({
            "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
            "views": {"environment": {"list": "/e", "headerActions": [{"kind": "endpoint", "id": "up", "label": "Up", "mutates": false}]}}
        }))
        .unwrap();
        assert_eq!(m.views["environment"].header_actions.len(), 1);
    }

    #[test]
    fn how_a_view_looks_is_not_part_of_what_trust_covers() {
        let base = json!({
            "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
            "views": {"work": {"list": "/w"}}
        });
        let mut shaped = base.clone();
        shaped["views"]["work"] = json!({
            "list": "/w",
            "headerActions": [{"kind": "endpoint", "id": "sync", "label": "Sync", "mutates": false}],
            "layout": "table", "columns": [{"key": "title"}], "primary": ["a"]
        });
        // The view's own actions are judged on every call, as a payload's
        // are; the hash covers what the source may reach (hosts, roots,
        // views, actions on other sources' rows), so re-shaping a page
        // does not ask for trust again.
        assert_eq!(
            trust_hash(&parse_manifest(&base).unwrap()),
            trust_hash(&parse_manifest(&shaped).unwrap())
        );
    }

    #[test]
    fn a_relative_root_refuses_the_manifest() {
        let with = |root: &str| {
            let mut v: Value = serde_json::from_str(FIXTURE).unwrap();
            v["roots"] = serde_json::json!([root]);
            parse_manifest(&v)
        };
        for bad in ["srv/example", "./x", "~/code", "..", "/srv/../etc", "C:x"] {
            match with(bad) {
                Err(ManifestError::Invalid(why)) => assert!(why.contains("roots"), "{why}"),
                other => panic!("{bad}: {other:?}"),
            }
        }
        assert_eq!(with("/srv/example").unwrap().roots, ["/srv/example"]);
        if cfg!(windows) {
            assert!(with(r"C:\srv\example").is_ok());
        }
    }

    #[test]
    fn placeholders_are_filled_with_one_encoded_segment() {
        let jobs = fixture().jobs.unwrap();
        assert!(jobs.has_placeholder("id"));
        assert!(!jobs.has_placeholder("key"));
        assert_eq!(
            jobs.with_placeholder("id", "job-1").path(),
            "/api/jobs/job-1"
        );
        assert_eq!(
            jobs.with_placeholder("id", "a/b?c=d e#f").path(),
            "/api/jobs/a%2Fb%3Fc%3Dd%20e%23f"
        );
        assert_eq!(
            jobs.with_placeholder("id", "../other").path(),
            "/api/jobs/..%2Fother"
        );
        assert_eq!(percent_encode("A-z_0.9~"), "A-z_0.9~");
        assert_eq!(percent_encode("é"), "%C3%A9");
        // A payload-named panel path gets the same shape rules as the manifest.
        assert_eq!(
            Endpoint::named_in_payload("/api/panel/validate")
                .unwrap()
                .path(),
            "/api/panel/validate"
        );
        assert!(Endpoint::named_in_payload("http://10.0.0.5/x").is_err());
        assert!(Endpoint::named_in_payload("/api/../x").is_err());
        assert!(Endpoint::named_in_payload("api/panel").is_err());
    }

    #[test]
    fn a_wrong_or_missing_contract_is_needs_update_not_a_crash() {
        let mut v: Value = serde_json::from_str(FIXTURE).unwrap();
        v["contract"] = json!(2);
        assert_eq!(
            parse_manifest(&v),
            Err(ManifestError::NeedsUpdate { contract: Some(2) })
        );
        v.as_object_mut().unwrap().remove("contract");
        assert_eq!(
            parse_manifest(&v),
            Err(ManifestError::NeedsUpdate { contract: None })
        );
        // The version check comes first: a v2 manifest with shapes this build
        // does not know is still "needs update".
        assert!(matches!(
            parse_manifest(&json!({"contract": 2, "views": "not an object"})),
            Err(ManifestError::NeedsUpdate { .. })
        ));
    }

    /// A source's id and label are how people tell it apart; a manifest
    /// whose id or label carries a control or invisible character is
    /// refused rather than shown as a name that reads like another.
    #[test]
    fn a_source_name_with_an_invisible_character_is_refused() {
        let with = |id: &str, label: &str| {
            parse_manifest(
                &json!({"contract": 1, "source": {"id": id, "label": label, "version": "1"}}),
            )
        };
        assert!(with("tracker", "Tracker — 界").is_ok());
        for (id, label) in [
            ("tracker", "Track\u{200b}er"),
            ("tracker", "Tracker\u{e0041}"),
            ("tracker", "Tra\ncker"),
            ("tracker", "\u{202e}rekcarT"),
            ("tra\u{2060}cker", "Tracker"),
            ("tracker", "Tracker\u{3164}"),
        ] {
            let err = with(id, label).unwrap_err().to_string();
            assert!(
                err.contains("does not show as itself"),
                "{id:?} {label:?}: {err}"
            );
        }
    }

    #[test]
    fn unknown_fields_and_unknown_views_are_ignored() {
        let v = json!({
            "contract": 1,
            "source": {"id": "x", "label": "X", "version": "1", "extra": true},
            "views": {"work": {"list": "/w", "future": 1}, "calendar": {"list": "/cal"}},
            "future": {"a": 1}
        });
        let m = parse_manifest(&v).unwrap();
        assert_eq!(m.views.keys().cloned().collect::<Vec<_>>(), ["work"]);
        assert!(m.link_hosts.is_empty() && m.roots.is_empty());
        // Every view is optional.
        let bare = parse_manifest(
            &json!({"contract": 1, "source": {"id": "x", "label": "X", "version": "1"}}),
        )
        .unwrap();
        assert!(bare.views.is_empty());
    }

    #[test]
    fn poll_seconds_are_clamped_to_the_contract_range() {
        assert_eq!(clamp_poll(14.0), Duration::from_secs(15));
        assert_eq!(clamp_poll(15.0), Duration::from_secs(15));
        assert_eq!(clamp_poll(3600.0), Duration::from_secs(3600));
        assert_eq!(clamp_poll(3601.0), Duration::from_secs(3600));
        assert_eq!(clamp_poll(0.0), Duration::from_secs(15));
        assert_eq!(clamp_poll(-5.0), Duration::from_secs(15));
        assert_eq!(clamp_poll(f64::NAN), Duration::from_secs(15));
        let m = parse_manifest(&json!({
            "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
            "views": {"work": {"list": "/w", "pollSeconds": 1}, "prs": {"list": "/p", "pollSeconds": 99999}}
        }))
        .unwrap();
        assert_eq!(m.views["work"].poll, POLL_MIN);
        assert_eq!(m.views["prs"].poll, POLL_MAX);
    }

    #[test]
    fn endpoint_paths_must_be_relative_to_the_source() {
        for ok in ["/api/work", "/api/work/{key}", "/a?b=c", "/"] {
            assert!(validate_endpoint_path(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "api/work",
            "http://127.0.0.1:5000/api/work",
            "https://evil.example/api",
            "//evil.example/api",
            "/api/../other",
            "/api/w ork",
            "/api/w\u{7f}ork",
            "/api/w\r\nX-Injected: 1",
        ] {
            assert!(
                validate_endpoint_path(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
        // A manifest naming such a path is unusable as a whole.
        let v = json!({
            "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
            "views": {"work": {"list": "http://10.0.0.5/api/work"}}
        });
        assert!(matches!(parse_manifest(&v), Err(ManifestError::Invalid(_))));
        let v = json!({
            "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
            "actions": "//other.host/actions"
        });
        assert!(matches!(parse_manifest(&v), Err(ManifestError::Invalid(_))));
    }

    #[test]
    fn link_hosts_are_bare_host_names() {
        let with = |host: &str| {
            parse_manifest(&json!({
                "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
                "linkHosts": [host]
            }))
        };
        assert!(with("github.com").is_ok());
        assert!(with("git.example.test:8443").is_ok());
        assert!(with("https://github.com").is_err());
        assert!(with("github.com/org").is_err());
        assert!(with("*.github.com").is_err());
    }

    /// `host:*` is any port on one named host; every other wildcard, and a
    /// port wildcard on something that is not one party's host, refuses the
    /// manifest with the reason.
    #[test]
    fn link_hosts_take_a_port_wildcard_on_a_named_host_only() {
        let with = |host: &str| {
            parse_manifest(&json!({
                "contract": 1, "source": {"id": "x", "label": "X", "version": "1"},
                "linkHosts": [host]
            }))
        };
        for ok in [
            "localhost:*",
            "127.0.0.1:*",
            "[::1]:*",
            "192.0.2.7:*",
            "dev.example.test:*",
            "example.com:*",
            "Dev.Example.Test:*",
        ] {
            assert!(
                with(ok).is_ok(),
                "{ok} must be accepted: {:?}",
                with(ok).err()
            );
        }
        let refused = [
            ("*", "only wildcard"),
            ("*:*", "bare `*`"),
            (":*", "needs a host"),
            ("*.example.com:*", "only the port"),
            ("dev.*.example.com:*", "only the port"),
            ("*.example.com", "only wildcard"),
            ("example.com:8*", "only wildcard"),
            ("com:*", "single label"),
            ("test:*", "single label"),
            ("devbox:*", "single label"),
            ("co.uk:*", "public suffix"),
            ("github.io:*", "public suffix"),
            ("::1:*", "brackets"),
        ];
        for (bad, why) in refused {
            match with(bad) {
                Err(ManifestError::Invalid(msg)) => assert!(msg.contains(why), "{bad:?}: {msg}"),
                other => panic!("{bad:?} must be refused, got {other:?}"),
            }
        }
    }

    #[test]
    fn only_loopback_ip_literals_are_accepted_as_source_addresses() {
        assert!(parse_loopback_addr("127.0.0.1:5000").is_ok());
        assert!(
            parse_loopback_addr("127.5.6.7:1").is_ok(),
            "the whole 127/8 block is loopback"
        );
        assert!(parse_loopback_addr("[::1]:9").is_ok());
        assert!(
            parse_loopback_addr(" 127.0.0.1:5000 ").is_ok(),
            "surrounding whitespace is trimmed"
        );
        for bad in [
            "10.0.0.5:5000",
            "0.0.0.0:5000",
            "[::]:5000",
            "192.168.1.2:80",
            "localhost:5000",
            "127.0.0.1",
            "127.0.0.1:0",
            "http://127.0.0.1:5000",
            "",
        ] {
            assert!(parse_loopback_addr(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn backoff_doubles_per_failure_and_caps_at_eight_intervals() {
        let poll = Duration::from_secs(60);
        assert_eq!(backoff_delay(poll, 0), Duration::from_secs(60));
        assert_eq!(backoff_delay(poll, 1), Duration::from_secs(120));
        assert_eq!(backoff_delay(poll, 2), Duration::from_secs(240));
        assert_eq!(backoff_delay(poll, 3), Duration::from_secs(480));
        assert_eq!(
            backoff_delay(poll, 4),
            Duration::from_secs(480),
            "capped at poll × 8"
        );
        assert_eq!(backoff_delay(poll, 40), Duration::from_secs(480));
        assert_eq!(
            backoff_delay(POLL_MAX, u32::MAX),
            POLL_MAX * 8,
            "no overflow at the extremes"
        );
    }

    #[test]
    fn the_trust_hash_covers_id_hosts_roots_and_view_names_in_canonical_form() {
        let mut m = fixture();
        // Issue keys and fields have their own tests; this one is about the
        // base form.
        m.issue_keys = None;
        m.fields = Default::default();
        assert_eq!(
            canonical_trust_json(&m),
            r#"{"id":"fixture","linkHosts":["dev.example.test","registry.example"],"roots":["/srv/example"],"views":["attention","environment","prs","work"]}"#
        );
        let hash = trust_hash(&m);
        assert_eq!(hash.len(), 64);
        // Reordering the declared lists does not change the hash…
        let mut reordered = m.clone();
        reordered.link_hosts.reverse();
        assert_eq!(trust_hash(&reordered), hash);
        // …nor does anything the hash does not cover (paths, intervals,
        // version, label), because those are not what the user approved.
        let mut cosmetic = m.clone();
        cosmetic.version = "9.9.9".into();
        cosmetic.label = "Other".into();
        cosmetic.views.get_mut("work").unwrap().poll = POLL_MAX;
        cosmetic.actions = None;
        assert_eq!(trust_hash(&cosmetic), hash);
        // …but a new host, a new root, a new view or another id all do.
        let mut host = m.clone();
        host.link_hosts.push("evil.example".into());
        assert_ne!(trust_hash(&host), hash);
        // An entry that gains a port wildcard is a different approval.
        let mut any_port = m.clone();
        any_port.link_hosts = vec!["dev.example.test:*".into(), "registry.example".into()];
        assert_ne!(trust_hash(&any_port), hash);
        assert!(canonical_trust_json(&any_port)
            .contains(r#""linkHosts":["dev.example.test:*","registry.example"]"#));
        let mut root = m.clone();
        root.roots.push("/".into());
        assert_ne!(trust_hash(&root), hash);
        let mut fewer = m.clone();
        fewer.views.remove("prs");
        assert_ne!(trust_hash(&fewer), hash);
        let mut id = m.clone();
        id.id = "fixture2".into();
        assert_ne!(trust_hash(&id), hash);
        // Strings are JSON-escaped, so a quote in an id cannot forge the shape.
        let mut quoted = m.clone();
        quoted.id = "a\",\"linkHosts\":[\"x".into();
        assert!(canonical_trust_json(&quoted).starts_with(r#"{"id":"a\",\"linkHosts\":[\"x","#));
        let summary = trust_summary(&m);
        assert_eq!(summary.hash, hash);
        assert_eq!(summary.link_hosts, ["dev.example.test", "registry.example"]);
        assert_eq!(summary.views, ["attention", "environment", "prs", "work"]);
        assert!(summary.item_actions.is_empty());
    }

    #[test]
    fn issue_keys_are_checked_against_the_declared_hosts_when_the_manifest_is_read() {
        let m = fixture();
        let keys = m.issue_keys.as_ref().unwrap();
        assert_eq!(keys.pattern, "[A-Z]{2,5}-[0-9]{1,6}");
        assert_eq!(keys.url, "https://registry.example/browse/{key}");
        let with = |entry: Value| {
            let mut v: Value = serde_json::from_str(FIXTURE).unwrap();
            v["issueKeys"] = entry;
            parse_manifest(&v)
        };
        assert!(with(Value::Null).unwrap().issue_keys.is_none());
        for (bad, why) in [
            (
                json!({"pattern": "[A-Z]{2,5}-[0-9]{1,6}", "url": "https://tracker.other.example/browse/{key}"}),
                "not one of the hosts",
            ),
            (
                json!({"pattern": "(a+)+$", "url": "https://registry.example/browse/{key}"}),
                "pattern",
            ),
            (
                json!({"pattern": "[A-Z]+-[0-9]+", "url": "https://registry.example/browse/{key}"}),
                "pattern",
            ),
            (
                json!({"pattern": "[A-Z]{2,5}-[0-9]{1,6}", "url": "https://{key}.registry.example/"}),
                "after the host",
            ),
            (json!({"pattern": "[A-Z]{2,5}-[0-9]{1,6}"}), "issueKeys.url"),
            (json!("[A-Z]{2,5}-[0-9]{1,6}"), "must be an object"),
        ] {
            match with(bad.clone()) {
                Err(ManifestError::Invalid(msg)) => assert!(msg.contains(why), "{bad}: {msg}"),
                other => panic!("{bad} must refuse the manifest, got {other:?}"),
            }
        }
    }

    /// Where issue-key links open is approved like the hosts are: adding or
    /// dropping `issueKeys`, or moving them to another site, asks again;
    /// a new pattern or another path on the same site does not. The dialog
    /// names the pattern, the URL and the host. A source that declares
    /// none keeps exactly the canonical form (so the hash) it had before
    /// issue keys existed.
    #[test]
    fn issue_keys_are_part_of_what_trust_covers_and_a_source_without_them_keeps_its_hash() {
        // The fixture's item fields are covered on their own.
        let mut m = fixture();
        m.fields = Default::default();
        let mut plain = m.clone();
        plain.issue_keys = None;
        assert_eq!(
            canonical_trust_json(&plain),
            r#"{"id":"fixture","linkHosts":["dev.example.test","registry.example"],"roots":["/srv/example"],"views":["attention","environment","prs","work"]}"#
        );
        assert_eq!(
            trust_hash(&plain),
            project_model::hash::content_hash(canonical_trust_json(&plain).as_bytes())
        );
        assert!(trust_summary(&plain).issue_keys.is_none());
        assert!(
            serde_json::to_value(trust_summary(&plain))
                .unwrap()
                .get("issueKeys")
                .is_none(),
            "a source without issue keys sends the dialog nothing new"
        );

        assert!(
            canonical_trust_json(&m).ends_with(
                r#","views":["attention","environment","prs","work"],"issueKeys":{"origin":"https://registry.example"}}"#
            ),
            "{}",
            canonical_trust_json(&m)
        );
        let hash = trust_hash(&m);
        assert_ne!(hash, trust_hash(&plain), "adding them asks again");
        let with = |entry: Value| {
            let mut v: Value = serde_json::from_str(FIXTURE).unwrap();
            v["issueKeys"] = entry;
            v.as_object_mut().unwrap().remove("fields");
            trust_hash(&parse_manifest(&v).unwrap())
        };
        assert_eq!(
            with(
                json!({"url": "https://registry.example/browse/{key}", "pattern": "[A-Z]{2,5}-[0-9]{1,6}"})
            ),
            hash,
            "the same entry in another key order is no change"
        );
        assert_eq!(
            with(
                json!({"pattern": "[A-Z]{2,9}-[0-9]{1,6}", "url": "https://registry.example/browse/{key}"})
            ),
            hash,
            "a new pattern on the same site does not ask again"
        );
        assert_eq!(
            with(
                json!({"pattern": "[A-Z]{2,5}-[0-9]{1,6}", "url": "https://registry.example/issues/{key}"})
            ),
            hash,
            "another path on the same site does not ask again"
        );
        assert_ne!(
            with(
                json!({"pattern": "[A-Z]{2,5}-[0-9]{1,6}", "url": "https://dev.example.test/browse/{key}"})
            ),
            hash,
            "another declared host asks again"
        );

        let summary = trust_summary(&m);
        assert_eq!(summary.hash, hash);
        assert_eq!(
            summary.issue_keys,
            Some(IssueKeysSummary {
                pattern: "[A-Z]{2,5}-[0-9]{1,6}".into(),
                url: "https://registry.example/browse/{key}".into(),
                host: "registry.example".into(),
            })
        );
        assert_eq!(
            serde_json::to_value(&summary).unwrap()["issueKeys"],
            json!({"pattern": "[A-Z]{2,5}-[0-9]{1,6}", "url": "https://registry.example/browse/{key}", "host": "registry.example"})
        );
    }

    /// The overlay fixture's manifest: a second source that adds to the
    /// first one's work items and offers actions on its rows.
    const OVERLAY_FIXTURE: &str =
        include_str!("../../../sources/fixture/data-overlay/manifest.json");

    fn with_item_actions(items: Value) -> Result<Manifest, ManifestError> {
        parse_manifest(&json!({
            "contract": 1, "source": {"id": "ws", "label": "Workspaces", "version": "1"},
            "views": {"work": {"list": "/api/work"}}, "actions": "/api/actions",
            "itemActions": items
        }))
    }

    #[test]
    fn item_actions_are_endpoint_actions_with_a_place_to_be_offered() {
        let m = parse_manifest(&serde_json::from_str(OVERLAY_FIXTURE).unwrap()).unwrap();
        assert_eq!(
            m.item_actions
                .iter()
                .map(ItemAction::id)
                .collect::<Vec<_>>(),
            ["start-work", "review-later"]
        );
        let start = &m.item_actions[0];
        assert_eq!(
            (start.view.as_str(), start.sources.as_slice()),
            ("work", &["fixture".to_owned()][..])
        );
        assert!(start.offered_on("work", "fixture"));
        assert!(
            !start.offered_on("work", "other"),
            "only the listed sources' rows"
        );
        assert!(!start.offered_on("prs", "fixture"), "only the named view");
        let later = &m.item_actions[1];
        assert_eq!(
            (later.view.as_str(), later.sources.as_slice()),
            ("prs", &[ANY_SOURCE.to_owned()][..])
        );
        assert!(later.offered_on("prs", "anything"));

        // "*" as a string, or inside a list, means every other source.
        let ok = |sources: Value| {
            with_item_actions(json!([{"kind": "endpoint", "id": "x", "label": "X", "mutates": false, "on": {"view": "work", "sources": sources}}]))
                .unwrap()
                .item_actions[0]
                .sources
                .clone()
        };
        assert_eq!(ok(json!("*")), ["*"]);
        assert_eq!(ok(json!(["tracker", "*"])), ["*"]);
        assert_eq!(ok(json!(["b", "a", "b"])), ["a", "b"]);
        assert!(ok(json!([])).is_empty(), "an empty list is offered nowhere");

        let bad = |entry: Value| match with_item_actions(json!([entry])) {
            Err(ManifestError::Invalid(why)) => why,
            other => panic!("{other:?}"),
        };
        let on = json!({"view": "work", "sources": "*"});
        assert!(bad(
            json!({"kind": "agent", "id": "a", "label": "A", "cwd": "/x", "prompt": "p", "on": on})
        )
        .contains("only `endpoint`"));
        assert!(bad(
            json!({"kind": "link", "id": "l", "label": "L", "url": "https://x", "on": on})
        )
        .contains("only `endpoint`"));
        assert!(bad(
            json!({"kind": "endpoint", "id": "m", "label": "M", "mutates": true, "on": on})
        )
        .contains("no `confirm`"));
        assert!(
            bad(json!({"kind": "endpoint", "id": "m", "label": "M", "mutates": false}))
                .contains("`on`")
        );
        assert!(bad(json!({"kind": "endpoint", "id": "m", "label": "M", "mutates": false, "on": {"view": "environment", "sources": "*"}})).contains("`on.view`"));
        assert!(bad(json!({"kind": "endpoint", "id": "m", "label": "M", "mutates": false, "on": {"view": "work"}})).contains("`on.sources`"));
        assert!(bad(json!({"kind": "endpoint", "id": "m", "label": "M", "mutates": false, "on": {"view": "work", "sources": "tracker"}})).contains("`on.sources`"));
        assert!(bad(json!({"kind": "endpoint", "id": "m", "label": "M", "mutates": false, "on": {"view": "work", "sources": [""]}})).contains("non-empty"));
        assert!(
            bad(json!({"kind": "endpoint", "label": "M", "mutates": false, "on": on}))
                .contains("`id`")
        );
        let twice = with_item_actions(json!([
            {"kind": "endpoint", "id": "m", "label": "M", "mutates": false, "on": on},
            {"kind": "endpoint", "id": "m", "label": "N", "mutates": false, "on": on}
        ]));
        assert!(matches!(twice, Err(ManifestError::Invalid(why)) if why.contains("used twice")));
        assert!(
            matches!(with_item_actions(json!({"id": "m"})), Err(ManifestError::Invalid(why)) if why.contains("must be a list"))
        );
        assert!(with_item_actions(Value::Null)
            .unwrap()
            .item_actions
            .is_empty());
    }

    #[test]
    fn owner_updates_are_a_declared_path_and_part_of_what_trust_covers() {
        let base = json!({"contract": 1, "source": {"id": "ws", "label": "Workspaces", "version": "1"}, "views": {"work": {"list": "/api/work"}}});
        let plain = parse_manifest(&base).unwrap();
        assert!(plain.owner_updates.is_none());
        assert!(!trust_summary(&plain).owner_updates);
        let mut v = base.clone();
        v["ownerUpdates"] = json!("/api/work/owner");
        let asking = parse_manifest(&v).unwrap();
        assert_eq!(
            asking.owner_updates.as_ref().unwrap().path(),
            "/api/work/owner"
        );
        assert!(trust_summary(&asking).owner_updates);
        assert!(
            canonical_trust_json(&asking)
                .ends_with(r#","views":["work"],"ownerUpdates":"/api/work/owner"}"#),
            "{}",
            canonical_trust_json(&asking)
        );
        assert!(
            !canonical_trust_json(&plain).contains("ownerUpdates"),
            "a source without it keeps its old canonical form"
        );
        assert_ne!(trust_hash(&asking), trust_hash(&plain));
        let mut moved = v.clone();
        moved["ownerUpdates"] = json!("/api/owner");
        assert_ne!(
            trust_hash(&parse_manifest(&moved).unwrap()),
            trust_hash(&asking)
        );
        for bad in [
            json!("http://10.0.0.5/owner"),
            json!("owner"),
            json!("/a/../b"),
            json!(7),
        ] {
            let mut v = base.clone();
            v["ownerUpdates"] = bad.clone();
            assert!(
                matches!(parse_manifest(&v), Err(ManifestError::Invalid(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn raising_notices_is_a_declared_path_and_part_of_what_trust_covers() {
        let base = json!({"contract": 1, "source": {"id": "kr", "label": "Keys", "version": "1"}, "views": {"work": {"list": "/api/work"}}});
        let plain = parse_manifest(&base).unwrap();
        assert!(plain.notices.is_none());
        assert!(!trust_summary(&plain).notices);
        assert!(
            !canonical_trust_json(&plain).contains("notices"),
            "a source without notices keeps its old canonical form"
        );
        let mut v = base.clone();
        v["notices"] = json!("/api/notices");
        let raising = parse_manifest(&v).unwrap();
        assert_eq!(raising.notices.as_ref().unwrap().path(), "/api/notices");
        assert!(trust_summary(&raising).notices);
        assert!(SourceContent::of(&trust_summary(&raising)).notices);
        assert!(
            canonical_trust_json(&raising)
                .ends_with(r#","views":["work"],"notices":"/api/notices"}"#),
            "{}",
            canonical_trust_json(&raising)
        );
        // Starting to raise notices, or moving them, asks again.
        assert_ne!(trust_hash(&raising), trust_hash(&plain));
        let mut moved = v.clone();
        moved["notices"] = json!("/api/alerts");
        assert_ne!(
            trust_hash(&parse_manifest(&moved).unwrap()),
            trust_hash(&raising)
        );
        for bad in [
            json!("http://10.0.0.5/n"),
            json!("n"),
            json!("/a/../b"),
            json!(true),
        ] {
            let mut v = base.clone();
            v["notices"] = bad.clone();
            assert!(
                matches!(parse_manifest(&v), Err(ManifestError::Invalid(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn item_actions_are_part_of_what_trust_covers() {
        let m = parse_manifest(&serde_json::from_str(OVERLAY_FIXTURE).unwrap()).unwrap();
        let canon = canonical_trust_json(&m);
        assert!(
            canon.ends_with(r#","views":["work"],"itemActions":[{"id":"review-later","label":"Review later","mutates":false,"confirm":null,"note":null,"params":null,"view":"prs","sources":["*"]},{"id":"start-work","label":"Start work","mutates":true,"confirm":"Create a workspace for {key} — {title}","note":"optional","params":{"from":"tracker","slot":0},"view":"work","sources":["fixture"]}],"ownerUpdates":"/api/work/owner"}"#),
            "{canon}"
        );
        let hash = trust_hash(&m);
        // Reordering the entries or their params' keys is not a change…
        let mut reordered = m.clone();
        reordered.item_actions.reverse();
        assert_eq!(trust_hash(&reordered), hash);
        let mut v: Value = serde_json::from_str(OVERLAY_FIXTURE).unwrap();
        v["itemActions"][0]["params"] = json!({"slot": 0, "from": "tracker"});
        assert_eq!(trust_hash(&parse_manifest(&v).unwrap()), hash);
        // …but every part of what an item action does or where it shows is.
        for change in [
            json!({"label": "Begin"}),
            json!({"confirm": "Do it to {key}?"}),
            json!({"mutates": false, "confirm": null}),
            json!({"note": "required"}),
            json!({"params": {"from": "tracker", "slot": 1}}),
            json!({"on": {"view": "work", "sources": "*"}}),
            json!({"on": {"view": "prs", "sources": ["fixture"]}}),
            json!({"id": "begin"}),
        ] {
            let mut v: Value = serde_json::from_str(OVERLAY_FIXTURE).unwrap();
            for (k, val) in change.as_object().unwrap() {
                v["itemActions"][0][k] = val.clone();
            }
            assert_ne!(trust_hash(&parse_manifest(&v).unwrap()), hash, "{change}");
        }
        let mut none = m.clone();
        none.item_actions.clear();
        assert_ne!(trust_hash(&none), hash, "dropping them is a change too");
        assert!(
            !canonical_trust_json(&none).contains("itemActions"),
            "a source without item actions keeps its old canonical form"
        );
        // Inputs are part of what an item action does.
        let mut v: Value = serde_json::from_str(OVERLAY_FIXTURE).unwrap();
        v["itemActions"][0]["inputs"] =
            json!([{"name": "slot", "label": "Slot", "kind": "number", "max": 3}]);
        let asking = parse_manifest(&v).unwrap();
        assert_ne!(trust_hash(&asking), hash);
        assert!(canonical_trust_json(&asking).contains(r#""inputs":[{"default":null,"kind":"number","label":"Slot","max":3,"name":"slot","required":false}]"#), "{}", canonical_trust_json(&asking));
        let summary = trust_summary(&m);
        assert_eq!(
            summary
                .item_actions
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            ["review-later", "start-work"]
        );
        let start = &summary.item_actions[1];
        assert_eq!(
            (start.label.as_str(), start.view.as_str(), start.mutates),
            ("Start work", "work", true)
        );
        assert_eq!(
            start.confirm.as_deref(),
            Some("Create a workspace for {key} — {title}")
        );
        assert_eq!(start.sources, ["fixture"]);
    }

    #[test]
    fn declaring_or_changing_a_source_field_asks_for_trust_again() {
        let base = json!({
            "contract": 1,
            "source": {"id": "tracker", "label": "Tracker", "version": "1"},
            "views": {"work": {"list": "/w"}}
        });
        let with = |fields: Value| {
            let mut v = base.clone();
            v["fields"] = fields;
            parse_manifest(&v)
        };
        let plain = parse_manifest(&base).unwrap();
        // Declaring none keeps the form every hash was trusted under.
        assert!(!canonical_trust_json(&plain).contains("fields"));
        assert_eq!(
            trust_hash(&with(json!({})).unwrap()),
            trust_hash(&plain),
            "an empty declaration is none"
        );
        let declared =
            with(json!({"stage": {"type": "text"}, "spent": {"type": "spend"}})).unwrap();
        let hash = trust_hash(&declared);
        assert_ne!(hash, trust_hash(&plain), "declaring a field asks again");
        assert!(canonical_trust_json(&declared)
            .ends_with(r#","fields":{"spent":"spend","stage":"text"}}"#));
        // The order they are written in is not a change, nor a key the
        // declaration does not use yet.
        assert_eq!(
            trust_hash(
                &with(json!({"spent": {"type": "spend"}, "stage": {"type": "text", "about": "x"}}))
                    .unwrap()
            ),
            hash
        );
        // Another field, another type, a dropped field: each asks again.
        for changed in [
            json!({"stage": {"type": "text"}, "spent": {"type": "spend"}, "holder": {"type": "text"}}),
            json!({"stage": {"type": "list"}, "spent": {"type": "spend"}}),
            json!({"stage": {"type": "text"}, "spent": {"type": "number"}}),
            json!({"stage": {"type": "text"}}),
        ] {
            assert_ne!(
                trust_hash(&with(changed.clone()).unwrap()),
                hash,
                "{changed}"
            );
        }
        // The prompt lists what is declared.
        assert_eq!(
            trust_summary(&declared).fields,
            ["spent: spend", "stage: text"]
        );
        assert!(trust_summary(&plain).fields.is_empty());
        // A declaration the app cannot read makes the manifest unusable.
        for bad in [
            json!({"Stage": {"type": "text"}}),
            json!({"stage": {"type": "date"}}),
            json!(["stage"]),
        ] {
            assert!(
                matches!(with(bad.clone()), Err(ManifestError::Invalid(_))),
                "{bad}"
            );
        }
    }
}
