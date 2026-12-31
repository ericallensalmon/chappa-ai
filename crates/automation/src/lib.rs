//! Automation definitions.
//!
//! An **automation** is a definition made of **steps**; an **automation
//! run** is one item moving through it; a **visit** is one execution of a
//! step inside a run (a step in a loop has several). This crate reads a
//! definition ([`parse`]), says what is wrong with it ([`validate`]),
//! answers "given these facts, which values does this step get and where
//! does the item go next" ([`eval`]), walks an example item through it
//! ([`dry_run`]), and writes the one canonical form and content hash every
//! later consumer shares ([`canonical`]), and reads what an agent step
//! reports into the facts routing reads ([`report`]), and reads and checks
//! the templates automations start from ([`template`]). It runs nothing,
//! but it decides: the run loop's decisions are a pure state machine
//! ([`machine`]: a run's journal, one event and read-only answers of the
//! world in, the journal writes and the actions to take out), with the
//! feature level an engine declares ([`level`]) and a conformance suite
//! every engine replays ([`conformance`]).
//!
//! # The format
//!
//! ```yaml
//! automations:
//!   review-queue:
//!     label: Review pull requests asking for me
//!     entry:                      # first entry that takes the item wins
//!       - on: pr                  # work-item | pr | pr-feedback | manual
//!         when: { pr.role: reviewing }
//!         at: review
//!     steps:
//!       review:
//!         kind: agent             # script | agent | wait
//!         role: reviewer
//!         compare: { head: pr.head, base: pr.target }
//!         values:                 # per name, the first matching row decides
//!           - when: { item.repo: { glob: "*/frontend" } }
//!             set: { skill: /frontend-reviewer }
//!           - otherwise: { skill: /reviewer }
//!         produces: findings
//!         next:                   # first matching row wins
//!           - when: { findings.blocking: { gt: 0 }, visits: { lt: 3 } }
//!             goto: review
//!           - when: { findings.blocking: { gt: 0 } }
//!             goto: needs-you
//!             ask: Still blocking after three rounds
//!           - otherwise: post
//!       post:
//!         kind: script
//!         run: builtin:post-review
//!         gate: person            # none | person | person-key | check | ci
//!         next: [{ otherwise: done }]
//! ```
//!
//! - **Source fields.** `source: <id>` binds an automation to one source:
//!   only that source's items start it, and its conditions may name the
//!   item fields that source declares, as `source.<name>`
//!   ([`source_fields`]). The validator is told what the source declares.
//! - **Conditions** (`when`) name facts from [`facts::FACTS`] and compare
//!   them with `eq`, `ne`, `in`, `has`, `glob`, `gt`, `lt`, `ge` or `le`.
//!   `{fact: value}` is `eq`; `{fact: {op: value}}` names the operator. A
//!   row ANDs its conditions; rows are tried in order. The stored form is a
//!   list of conditions tagged by kind, `[{compare: {field, op, value}}]`,
//!   which reads back too, so a further kind of condition can be added
//!   beside `compare` without changing stored definitions.
//! - **Routing** (`next`) is one ordered table per step and must end in
//!   `otherwise`. A target is a step or `needs-you` (a person is asked;
//!   `ask` says what), `done` or `park`. Loops are ordinary rows; every
//!   loop needs a row bounded by `visits`.
//! - **Values** (`values`) set the names in [`model::VALUE_NAMES`]. For
//!   each name, the first matching row that sets it decides it, so a row
//!   for one case and an `otherwise` row for the rest combine.
//! - **Gates** say what must hold before a step's effect happens.
//! - **Publishing** (`publish`) names the one forge, the repositories, the
//!   branch prefix and the write operations the publishing steps
//!   (`builtin:publish-pr`, `push-branch`, `post-review`, `draft-replies`)
//!   may use. Without it every post waits for a person; with it a person
//!   may let the automation post on its own over exactly that ([`publish`]).
//!   A merge, a target branch or a protected branch cannot be written.

pub mod approval;
pub mod canonical;
pub mod conformance;
pub mod dry_run;
pub mod eval;
pub mod facts;
pub mod level;
pub mod machine;
pub mod model;
pub mod parse;
pub mod publish;
pub mod report;
pub mod source_fields;
pub mod template;
pub mod validate;

pub use approval::{document as approval_document, document_hash, Document};
pub use canonical::{canonical_bytes, content_hash, to_yaml};
pub use dry_run::{dry_run, DryRun, End, Example};
pub use eval::{resolve, Resolution, Route};
pub use facts::{FactValue, Facts};
pub use model::{Automation, AutomationFile, Publish};
pub use parse::{parse_automation, parse_canonical, parse_file, ParseError};
pub use report::{ReportError, StepReport};
pub use template::{check as check_template, shipped as shipped_templates, Template};
pub use validate::{validate, Problem};
