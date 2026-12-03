//! `bind`: record which work item a slot is working on, and nothing else.
//!
//! Activate binds a slot to an item and applies a plan (rebuilds and
//! restarts what builds from the item's repos). Someone who brings the
//! stack up piece by piece needs only the first half: the slot's record
//! says the item, so builds, scripts and the safety checks use its
//! worktrees from then on, and nothing is stopped, started or rebuilt now.
//!
//! The binding is a statement of what the caller works on, not a gate: the
//! person may make it, and so may an agent of the project the stack belongs
//! to (the app checks that before it forwards the call; this runner only
//! records who it says asked). It is kept in the app-private gate storage
//! with the rest of the slot's binding, never in the work folder, and it
//! carries its actor until an activation or an up runs from it, so the
//! Environment can say "bound by <actor> without Up" while what runs may
//! still come from the item the slot had before. The instance's intent
//! record is left alone: it keeps naming the item the slot was last brought
//! up from, which is what an activation then releases and saves.
//!
//! Refused: an item with no workspace (`404 unknown-target`), an item with
//! no worktree for any repo this stack names, or with one of those
//! worktrees missing on disk (`409 missing-repos`), and any binding while
//! a change of the instance is running (`409 busy`, checked by the server
//! like every other changing action).
//!
//! The same call serves the Work overlay's `bind` action and the app's
//! control route that `chappa-stack bind` uses.

use std::path::Path;

use stack_core::intent::ActiveRecord;
use stack_core::workspace::ItemRecord;

use crate::project::Loaded;
use crate::workspaces::{refused, Accepted};

/// The action id, on the item overlay and in the control route's call.
pub const BIND_ID: &str = "bind";

/// The refusal kind of a call that names another slot than this runner's.
pub const OTHER_SLOT: &str = "other-slot";

/// The refusal kind of an item without the stack's repos.
pub const MISSING_REPOS: &str = "missing-repos";

/// Why `rec` cannot be bound to a slot of this stack, or `None`.
pub fn missing_repos(loaded: &Loaded, dir: &Path, rec: &ItemRecord) -> Option<String> {
    let stack_repos = loaded.stack.repos();
    let mine: Vec<&String> = rec
        .repos
        .keys()
        .filter(|r| stack_repos.contains_key(*r))
        .collect();
    if mine.is_empty() {
        let names: Vec<&str> = stack_repos.keys().map(String::as_str).collect();
        return Some(if names.is_empty() {
            format!(
                "stack {} builds and runs nothing from a repo, so there is nothing to bind {} to",
                loaded.stack_name, rec.item_ref.key
            )
        } else {
            format!(
                "{} has no worktree for any repo of stack {} ({}); add one first",
                rec.item_ref.key,
                loaded.stack_name,
                names.join(", ")
            )
        });
    }
    let gone: Vec<String> = mine
        .iter()
        .filter_map(|r| {
            let wt = rec.worktree(dir, r)?;
            (!wt.is_dir()).then(|| format!("{r} ({})", wt.display()))
        })
        .collect();
    if !gone.is_empty() {
        return Some(format!(
            "{}'s worktree is missing for {}",
            rec.item_ref.key,
            gone.join(", ")
        ));
    }
    None
}

/// The confirm of the overlay's `bind` action.
pub fn confirm(loaded: &Loaded, rec: &ItemRecord) -> String {
    let stack_repos = loaded.stack.repos();
    let repos: Vec<&str> = rec
        .repos
        .keys()
        .filter(|r| stack_repos.contains_key(*r))
        .map(String::as_str)
        .collect();
    format!(
        "Record slot {} as working on {} ({}) without bringing anything up: builds, scripts and the safety checks use its worktrees from now on; nothing is stopped, started or rebuilt now, and the Environment shows the binding as without Up until an up or an activation runs.",
        loaded.slot,
        rec.item_ref.key,
        repos.join(", ")
    )
}

/// Bind the slot `loaded` serves to `rec` (in `dir`), recorded as `actor`'s.
/// `busy` is the running change of the instance, if any. Binding the item
/// the slot already has changes nothing (an up already run from it stays
/// recorded).
pub fn accept(
    loaded: &Loaded,
    dir: &Path,
    rec: &ItemRecord,
    actor: &str,
    confirmed: bool,
    busy: Option<&str>,
    now_utc: &str,
) -> Accepted {
    if !confirmed {
        return refused(
            409,
            "confirmation-required",
            "a mutating action must be confirmed",
        );
    }
    if let Some(why) = busy {
        return refused(
            409,
            "busy",
            format!("{why}; wait for it to end, or cancel it, then bind again"),
        );
    }
    if let Some(why) = missing_repos(loaded, dir, rec) {
        return refused(409, MISSING_REPOS, why);
    }
    if loaded.binding.item.as_deref() == Some(rec.key.as_str()) && !loaded.binding.from_work_folder
    {
        return Accepted::Done(format!(
            "Slot {} is already bound to {}",
            loaded.slot, rec.item_ref.key
        ));
    }
    let gate = match loaded.gate() {
        Ok(g) => g,
        Err(e) => return refused(500, "gate-storage", e),
    };
    let instance = loaded.instance_id();
    let mut active = match ActiveRecord::load(&gate) {
        Ok(a) => a,
        Err(e) => return refused(500, "gate-storage", e.to_string()),
    };
    active.set_without_up(loaded.slot, &rec.key, &instance, now_utc, actor);
    if let Err(e) = active.save(&gate) {
        return refused(500, "gate-storage", e.to_string());
    }
    Accepted::Done(format!(
        "Slot {} is bound to {} without Up (by {actor})",
        loaded.slot, rec.item_ref.key
    ))
}
