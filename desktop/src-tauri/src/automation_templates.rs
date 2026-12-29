//! Automation templates and roles, as the setup screen shows them.
//!
//! A template is an automation to start from ([`automation::template`]):
//! shipped with the app, or offered by a project under `automation_templates:`
//! in its project file. Using one copies it into the person's store with
//! where it came from and its version (`templates.json` there). The copy is
//! a new automation like any other: inert until the person approves it with
//! the security key on its diagram, and never active while a role it names
//! is not mapped to an agent tool (the approval's own rule).
//!
//! - **A project's templates** are part of its project file, so they are
//!   covered by the project's trust hash like everything else in it. They
//!   are offered only while the project is trusted as it is on disk now
//!   (the trust prompt's own record and, while the key gate is on, the
//!   key's grant); a file edited since offers nothing until it is trusted
//!   again.
//! - **A later version** of a template is never written over the copy.
//!   It is offered as a proposal ([`Proposals::offer`]): the approval screen
//!   draws it against the approved version, and only the person's approval
//!   with the key stores it. Until then the automation runs, or does not,
//!   exactly as before.
//! - **Roles** are mapped to agent tools once, here, for every automation
//!   that names them; a mapping is part of every approval that uses it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use automation::model::Automation;
use automation::template::{self, Template};
use project_model::yml::ProjectYml;
use serde::{Deserialize, Serialize};

use crate::agent_tools::{AgentTool, AgentToolsState};
use crate::automation_approval::{
    self as aa, Gate, InstalledGate, Proposals, Store, ToolChoiceDto,
};
use crate::scan_config::ScanConfigSource;

/// Where each copy came from, in the store's folder.
pub const ORIGINS_FILE: &str = "templates.json";
/// The source key of the templates shipped with the app.
pub const SHIPPED: &str = "shipped";
const PROJECT_PREFIX: &str = "project:";

/// The source key of a project's templates.
pub fn project_key(root: &Path) -> String {
    format!("{PROJECT_PREFIX}{}", root.display())
}

/// Where a copy came from, kept beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Origin {
    /// [`SHIPPED`] or a project's [`project_key`].
    pub from: String,
    /// The template's id there.
    pub template: String,
    /// The version copied (or last taken).
    pub version: u32,
    /// [`Template::hash`] of what was copied (or last taken).
    pub hash: String,
    /// A later template hash the person chose to keep their copy over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

/// A template on offer.
#[derive(Debug, Clone)]
pub struct Offered {
    pub from: String,
    pub from_label: String,
    pub template: Template,
    /// [`template::check`]: it is offered for reading, not for use, while
    /// any is here.
    pub problems: Vec<String>,
}

impl Offered {
    pub fn new(from: &str, from_label: &str, template: Template) -> Offered {
        let problems = template::check(&template);
        Offered {
            from: from.to_owned(),
            from_label: from_label.to_owned(),
            template,
            problems,
        }
    }
}

/// The templates shipped with the app.
pub fn shipped_offers() -> Vec<Offered> {
    template::shipped()
        .into_iter()
        .map(|t| Offered::new(SHIPPED, "Shipped with the app", t))
        .collect()
}

/// What a project's file offers.
#[derive(Debug, Clone)]
pub enum ProjectTemplates {
    /// No readable project file, or no templates in it.
    None,
    /// It has templates, but the project is not trusted as it is now.
    Untrusted,
    /// Trusted as it is now: its templates.
    Offered(Vec<Template>),
    /// Trusted, but the templates section does not read.
    Unreadable(String),
}

/// The templates of the project in `root`. The file is read once; the
/// trust hash of exactly what was read is what `is_trusted` is asked about,
/// and nothing of the section is read unless it says yes.
pub fn project_templates(root: &Path, is_trusted: &dyn Fn(&str) -> bool) -> ProjectTemplates {
    let Ok((yml, file_hash)) = ProjectYml::load_with_trust_hash(root) else {
        return ProjectTemplates::None;
    };
    let Some(section) = yml.unknown.get(template::SECTION) else {
        return ProjectTemplates::None;
    };
    let hash = crate::stack_trust::project_trust_hash(
        &file_hash,
        &crate::stack_trust::stack_sources(root, &yml.processes),
        ScanConfigSource::of(root, &yml).as_ref(),
        &crate::stack_trust::command_scripts(root, &yml.processes),
    );
    if !is_trusted(&hash) {
        return ProjectTemplates::Untrusted;
    }
    match template::templates_from_value(section, template::SECTION) {
        Ok(list) => ProjectTemplates::Offered(list),
        Err(e) => ProjectTemplates::Unreadable(e.to_string()),
    }
}

/// A project whose templates are not offered, and why.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldDto {
    pub project: String,
    pub reason: String,
}

/// Every template on offer: the shipped ones, then each project's
/// (`projects`: name, folder and what it offers), and the projects that
/// offer templates the person cannot use yet.
pub fn offers(projects: Vec<(String, PathBuf, ProjectTemplates)>) -> (Vec<Offered>, Vec<HeldDto>) {
    let mut out = shipped_offers();
    let mut held = Vec::new();
    for (name, root, found) in projects {
        match found {
            ProjectTemplates::None => {}
            ProjectTemplates::Untrusted => held.push(HeldDto {
                project: name,
                reason: "offers templates, but is not trusted as it is now: open the project and answer its trust prompt".into(),
            }),
            ProjectTemplates::Unreadable(e) => held.push(HeldDto {
                project: name,
                reason: format!("its templates do not read: {e}"),
            }),
            ProjectTemplates::Offered(list) => {
                let key = project_key(&root);
                let label = format!("Project {name}");
                out.extend(list.into_iter().map(|t| Offered::new(&key, &label, t)));
            }
        }
    }
    (out, held)
}

/// The templates of the app's projects, each offered only while its
/// project is trusted as it is on disk now.
pub fn app_offers(projects: &crate::projects::Projects) -> (Vec<Offered>, Vec<HeldDto>) {
    let list: Vec<(u32, String, PathBuf)> = projects
        .store_access(|s| {
            s.list()
                .iter()
                .map(|p| (p.id, p.name.clone(), p.path.clone()))
                .collect()
        })
        .unwrap_or_default();
    let found = list
        .into_iter()
        .map(|(id, name, root)| {
            let trusted = |hash: &str| {
                projects
                    .store_access(|s| crate::projects::trusted_content(s, id, hash))
                    .unwrap_or(false)
            };
            let t = project_templates(&root, &trusted);
            (name, root, t)
        })
        .collect();
    offers(found)
}

fn find<'a>(offers: &'a [Offered], from: &str, template: &str) -> Option<&'a Offered> {
    offers
        .iter()
        .find(|o| o.from == from && o.template.id == template)
}

// ---- copies ------------------------------------------------------------------------

/// Where each copy in `store` came from, by automation id.
pub fn origins(store: &Store) -> BTreeMap<String, Origin> {
    std::fs::read_to_string(store.dir().join(ORIGINS_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_origins(store: &Store, all: &BTreeMap<String, Origin>) -> Result<(), String> {
    std::fs::create_dir_all(store.dir()).map_err(|e| e.to_string())?;
    project_model::atomic::write_json_atomic(&store.dir().join(ORIGINS_FILE), all)
}

/// Copy template `template` from `from` into `store` as the new automation
/// `id`, recording where it came from. It approves nothing: the copy is new
/// and inert until the person approves it.
pub fn use_template(
    store: &Store,
    offers: &[Offered],
    from: &str,
    template: &str,
    id: &str,
    gate: &dyn Gate,
) -> Result<(), String> {
    let o = find(offers, from, template)
        .ok_or_else(|| format!("there is no template `{template}` on offer from there"))?;
    if let Some(p) = o.problems.first() {
        return Err(format!("this template cannot be used: {p}"));
    }
    store.create(id, &o.template.automation, gate)?;
    let mut all = origins(store);
    all.insert(
        id.to_owned(),
        Origin {
            from: o.from.clone(),
            template: o.template.id.clone(),
            version: o.template.version,
            hash: o.template.hash(),
            kept: None,
        },
    );
    write_origins(store, &all)
}

/// One copy, as the setup screen lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyDto {
    pub id: String,
    pub label: Option<String>,
    pub from_label: String,
    pub template: String,
    /// The version copied (or last taken).
    pub version: u32,
    /// The template's version on offer now; `None` when it is not offered
    /// any more.
    pub latest: Option<u32>,
    /// The template on offer differs from the copy, and the person has not
    /// chosen to keep theirs over it.
    pub update: bool,
}

fn copy_state(
    origin: &Origin,
    stored: &Automation,
    offered: Option<&Offered>,
) -> (Option<u32>, bool, bool) {
    let Some(o) = offered else {
        return (None, false, false);
    };
    let now = o.template.hash();
    let same = automation::canonical::content_hash(stored) == now;
    // The copy is the template as it is now (the person took the update):
    // the record follows.
    let follow = same && origin.hash != now;
    let update = !same
        && now != origin.hash
        && origin.kept.as_deref() != Some(now.as_str())
        && o.problems.is_empty();
    (Some(o.template.version), update, follow)
}

/// Every copy in `store` whose automation is still there, and whether its
/// template has a version to review.
pub fn copies(store: &Store, offers: &[Offered]) -> Vec<CopyDto> {
    let stored: BTreeMap<String, Automation> = store.automations().into_iter().collect();
    let mut all = origins(store);
    let mut out = Vec::new();
    let mut moved = false;
    for (id, origin) in all.iter_mut() {
        let Some(a) = stored.get(id) else {
            continue;
        };
        let offered = find(offers, &origin.from, &origin.template);
        let (latest, update, follow) = copy_state(origin, a, offered);
        if follow {
            if let Some(o) = offered {
                origin.version = o.template.version;
                origin.hash = o.template.hash();
                origin.kept = None;
                moved = true;
            }
        }
        out.push(CopyDto {
            id: id.clone(),
            label: a.label.clone(),
            from_label: offered
                .map(|o| o.from_label.clone())
                .unwrap_or_else(|| from_label(&origin.from)),
            template: origin.template.clone(),
            version: origin.version,
            latest,
            update,
        });
    }
    if moved {
        let _ = write_origins(store, &all);
    }
    out
}

fn from_label(from: &str) -> String {
    match from.strip_prefix(PROJECT_PREFIX) {
        Some(path) => format!("A project at {path}"),
        None => "Shipped with the app".into(),
    }
}

fn update_for<'a>(
    store: &Store,
    offers: &'a [Offered],
    id: &str,
) -> Result<(Origin, &'a Offered), String> {
    let origin = origins(store)
        .remove(id)
        .ok_or_else(|| format!("`{id}` was not copied from a template"))?;
    let stored = store
        .automations()
        .into_iter()
        .find(|(i, _)| i == id)
        .map(|(_, a)| a)
        .ok_or_else(|| format!("there is no automation `{id}` in the store that reads"))?;
    let o = find(offers, &origin.from, &origin.template)
        .ok_or_else(|| format!("the template `{}` is not on offer now", origin.template))?;
    if let Some(p) = o.problems.first() {
        return Err(format!("the template's new version cannot be used: {p}"));
    }
    if automation::canonical::content_hash(&stored) == o.template.hash() {
        return Err(format!("`{id}` is already the template's current version"));
    }
    Ok((origin, o))
}

/// Offer the current version of the template automation `id` was copied
/// from, as a proposal the person reviews on the approval screen. Nothing
/// is written; the proposal's id.
pub fn offer_update(
    store: &Store,
    offers: &[Offered],
    proposals: &Proposals,
    id: &str,
) -> Result<String, String> {
    let (origin, o) = update_for(store, offers, id)?;
    let name = o
        .template
        .automation
        .label
        .clone()
        .unwrap_or_else(|| o.template.id.clone());
    let by = format!(
        "The template \"{name}\" ({}), version {}",
        o.from_label, o.template.version
    );
    let reason = format!(
        "A new version of the template this automation was copied from (you have version {}). Approving replaces your copy with it.",
        origin.version
    );
    proposals.offer(&by, id, o.template.automation.clone(), &reason, store)
}

/// Keep automation `id` as it is over its template's current version: the
/// update is not offered again until the template changes once more.
pub fn keep_mine(store: &Store, offers: &[Offered], id: &str) -> Result<(), String> {
    let (_, o) = update_for(store, offers, id)?;
    let hash = o.template.hash();
    let mut all = origins(store);
    if let Some(origin) = all.get_mut(id) {
        origin.kept = Some(hash);
    }
    write_origins(store, &all)
}

// ---- the setup screen --------------------------------------------------------------

/// One role, as the setup screen maps it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleRowDto {
    pub role: String,
    /// What it does, for the roles templates name.
    pub about: Option<String>,
    /// The agent tool it is mapped to.
    pub tool: Option<u32>,
    /// Why the mapping does not work now.
    pub problem: Option<String>,
    /// The automations in the store that name it.
    pub used_by: Vec<String>,
}

/// One template on offer.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferedDto {
    pub from: String,
    pub from_label: String,
    pub id: String,
    pub version: u32,
    pub label: Option<String>,
    pub description: Option<String>,
    pub roles: Vec<String>,
    /// Its roles that are not mapped yet: a copy cannot be approved until
    /// they are.
    pub unmapped: Vec<String>,
    pub problems: Vec<String>,
    /// The automations in the store copied from it.
    pub copies: Vec<String>,
    /// The id a copy gets unless another is given: the template's, or the
    /// first free one after it.
    pub suggested_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupDto {
    pub roles: Vec<RoleRowDto>,
    pub tool_choices: Vec<ToolChoiceDto>,
    pub templates: Vec<OfferedDto>,
    pub held: Vec<HeldDto>,
    pub copies: Vec<CopyDto>,
}

fn free_id(store: &Store, base: &str) -> String {
    if !store.contains(base) {
        return base.to_owned();
    }
    (2..1000)
        .map(|n| format!("{base}-{n}"))
        .find(|id| automation::parse::is_name(id) && !store.contains(id))
        .unwrap_or_else(|| base.to_owned())
}

/// The setup screen: roles and their tools, the templates on offer, and
/// the copies made from them.
pub fn setup(
    store: &Store,
    offers: &[Offered],
    held: Vec<HeldDto>,
    saved: &[AgentTool],
) -> SetupDto {
    let role_map = store.roles();
    let stored = store.automations();
    let mut names: Vec<String> = template::ROLES
        .iter()
        .map(|(r, _)| (*r).to_owned())
        .collect();
    let mut more: BTreeSet<String> = BTreeSet::new();
    for (_, a) in &stored {
        more.extend(automation::approval::roles_used(a));
    }
    for o in offers {
        more.extend(o.template.roles());
    }
    for r in more {
        if !names.contains(&r) {
            names.push(r);
        }
    }
    let roles = names
        .into_iter()
        .map(|role| {
            let tool = role_map.get(&role).copied();
            let problem = tool.and_then(|id| {
                (!saved.iter().any(|t| t.id == id)).then(|| {
                    format!("mapped to agent tool {id}, which no longer exists; choose another")
                })
            });
            RoleRowDto {
                about: template::role_about(&role).map(str::to_owned),
                used_by: stored
                    .iter()
                    .filter(|(_, a)| automation::approval::roles_used(a).contains(&role))
                    .map(|(id, _)| id.clone())
                    .collect(),
                role,
                tool,
                problem,
            }
        })
        .collect();
    let all_origins = origins(store);
    let templates = offers
        .iter()
        .map(|o| {
            let roles: Vec<String> = o.template.roles().into_iter().collect();
            OfferedDto {
                from: o.from.clone(),
                from_label: o.from_label.clone(),
                id: o.template.id.clone(),
                version: o.template.version,
                label: o.template.automation.label.clone(),
                description: o.template.automation.description.clone(),
                unmapped: roles
                    .iter()
                    .filter(|r| {
                        role_map
                            .get(*r)
                            .is_none_or(|id| !saved.iter().any(|t| t.id == *id))
                    })
                    .cloned()
                    .collect(),
                roles,
                problems: o.problems.clone(),
                copies: all_origins
                    .iter()
                    .filter(|(id, g)| {
                        g.from == o.from
                            && g.template == o.template.id
                            && stored.iter().any(|(s, _)| s == *id)
                    })
                    .map(|(id, _)| id.clone())
                    .collect(),
                suggested_id: free_id(store, &o.template.id),
            }
        })
        .collect();
    SetupDto {
        roles,
        tool_choices: saved
            .iter()
            .map(|t| ToolChoiceDto {
                id: t.id,
                name: t.name.clone(),
            })
            .collect(),
        templates,
        held,
        copies: copies(store, offers),
    }
}

// ---- the window's commands -----------------------------------------------------------

/// The automation setup screen.
#[tauri::command]
pub async fn automation_setup(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    projects: tauri::State<'_, crate::projects::Projects>,
) -> Result<SetupDto, String> {
    crate::sources::main_window_only(&window)?;
    let tools = tools.inner().clone();
    let projects = projects.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = aa::store()?;
        let (offers, held) = app_offers(&projects);
        Ok(setup(store, &offers, held, &tools.list()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Copy template `template` from `from` into the store as automation `id`.
/// The copy is inert until approved.
#[tauri::command]
pub async fn automation_template_use(
    window: tauri::Window,
    projects: tauri::State<'_, crate::projects::Projects>,
    from: String,
    template: String,
    id: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    let projects = projects.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = aa::store()?;
        let (offers, _) = app_offers(&projects);
        use_template(store, &offers, &from, &template, &id, &InstalledGate)?;
        aa::notify_changed();
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Offer the template's current version for automation `id` as a proposal;
/// the window opens it on the approval screen. The proposal's id.
#[tauri::command]
pub async fn automation_template_update(
    window: tauri::Window,
    projects: tauri::State<'_, crate::projects::Projects>,
    id: String,
) -> Result<String, String> {
    crate::sources::main_window_only(&window)?;
    let projects = projects.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = aa::store()?;
        let (offers, _) = app_offers(&projects);
        offer_update(store, &offers, aa::proposals(), &id)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Keep automation `id` over its template's current version.
#[tauri::command]
pub async fn automation_template_keep(
    window: tauri::Window,
    projects: tauri::State<'_, crate::projects::Projects>,
    id: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    let projects = projects.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let store = aa::store()?;
        let (offers, _) = app_offers(&projects);
        keep_mine(store, &offers, &id)
    })
    .await
    .map_err(|e| e.to_string())?
}
