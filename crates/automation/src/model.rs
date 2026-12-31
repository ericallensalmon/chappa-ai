//! The parsed shape of an automation definition.
//!
//! Values here are already normalised: the conditions of a row are sorted
//! and duplicates removed (a row ANDs them, so their order means nothing),
//! and defaults are not stored apart from their absence. Two definitions
//! that mean the same thing compare equal and serialise to the same bytes.

use std::collections::BTreeMap;

/// Targets a routing row may name besides a step. `needs-you` is a person
/// gate: the automation run waits for a person. `done` ends the run; `park`
/// sets it aside without finishing it.
pub const RESERVED_TARGETS: [&str; 3] = [NEEDS_YOU, DONE, PARK];
pub const NEEDS_YOU: &str = "needs-you";
pub const DONE: &str = "done";
pub const PARK: &str = "park";

/// The names a values table may set, with what each one picks. A step's
/// effective values are these and nothing else, so a misspelt name is an
/// error rather than a value nobody reads.
pub const VALUE_NAMES: [(&str, &str); 9] = [
    (
        "skill",
        "text placed at the head of an agent step's prompt, for example a slash command the tool understands",
    ),
    ("tool", "the agent tool to launch instead of the role's tool"),
    ("model", "the model the agent tool is asked to use"),
    ("mode", "how a publishing step publishes, for example draft"),
    (
        "batching",
        "how incoming review feedback is grouped into one automation run: review-round, comment, or window:<time> (for example window:30m); read at the step a pr-feedback entry starts at",
    ),
    (
        "feedback_from",
        "whose review comments a pr-feedback automation acts on: reviewers (the default: people asked to review, or with a say in the repository) or anyone",
    ),
    ("address_to", "who posted comments are addressed to"),
    ("prompt_add", "text added to the end of an agent step's prompt"),
    (
        "env",
        "the project environment the step works in; an exclusive one is used by one automation run at a time",
    ),
];

/// Whether `name` is one of [`VALUE_NAMES`].
pub fn is_value_name(name: &str) -> bool {
    VALUE_NAMES.iter().any(|(n, _)| *n == name)
}

/// How review feedback on a pull request is grouped into automation runs
/// (the `batching` value of the step a `pr-feedback` entry starts at).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Batching {
    /// One run per review round: the comments one review submitted.
    ReviewRound,
    /// One run per comment.
    Comment,
    /// One run for every comment that arrives within this many
    /// milliseconds of the first.
    Window(i64),
}

pub const BATCHING_REVIEW_ROUND: &str = "review-round";
pub const BATCHING_COMMENT: &str = "comment";
pub const BATCHING_WINDOW_PREFIX: &str = "window:";
/// The shortest and longest collecting window.
pub const WINDOW_MIN_MS: i64 = 60_000;
pub const WINDOW_MAX_MS: i64 = 24 * 3_600_000;

impl Batching {
    /// `review-round`, `comment`, or `window:<n><s|m|h>` between one minute
    /// and a day.
    pub fn parse(text: &str) -> Result<Batching, String> {
        let t = text.trim();
        match t {
            BATCHING_REVIEW_ROUND => return Ok(Batching::ReviewRound),
            BATCHING_COMMENT => return Ok(Batching::Comment),
            _ => {}
        }
        let bad = || {
            format!(
                "`batching: {t}` is not a way to group feedback (review-round, comment, or window:<time> such as window:30m)"
            )
        };
        let span = t.strip_prefix(BATCHING_WINDOW_PREFIX).ok_or_else(bad)?;
        let unit = match span.chars().last() {
            Some('s') => 1_000,
            Some('m') => 60_000,
            Some('h') => 3_600_000,
            _ => return Err(bad()),
        };
        let digits = &span[..span.len() - 1];
        if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let ms = digits.parse::<i64>().map_err(|_| bad())? * unit;
        if !(WINDOW_MIN_MS..=WINDOW_MAX_MS).contains(&ms) {
            return Err(format!(
                "`batching: {t}`: a collecting window is between one minute and a day"
            ));
        }
        Ok(Batching::Window(ms))
    }
}

/// Whose review comments a `pr-feedback` automation acts on (the
/// `feedback_from` value of the step its entry starts at). Anything wider
/// than the default is part of the definition, so it is approved with the
/// security key like the rest of it.
pub const FEEDBACK_FROM_REVIEWERS: &str = "reviewers";
pub const FEEDBACK_FROM_ANYONE: &str = "anyone";
pub const FEEDBACK_FROM: [&str; 2] = [FEEDBACK_FROM_REVIEWERS, FEEDBACK_FROM_ANYONE];

/// A file's `automations:` section: automations by id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutomationFile {
    pub automations: BTreeMap<String, Automation>,
}

/// One automation: where items come in, and the steps they move through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Automation {
    pub label: Option<String>,
    pub description: Option<String>,
    /// The source whose items it takes, by the id its manifest gives
    /// itself. Only an item of that source starts it, and its conditions
    /// may name the `source.<field>` facts that source declares.
    pub source: Option<String>,
    /// Entry points, in order: an arriving item starts at the first entry
    /// whose trigger is the item's and whose conditions hold.
    pub entry: Vec<Entry>,
    pub steps: BTreeMap<String, Step>,
    /// Where and what its publishing steps may write. Without one, every
    /// post and push waits for a person, who picks where it goes.
    pub publish: Option<Publish>,
}

/// What an automation's publishing steps may write: one forge, the
/// repositories it may write to, the prefix of every branch it pushes, and
/// the write operations it may use. The automatic posting a person turns
/// on with the security key is bound to exactly this, so it never reaches
/// further than what was approved.
///
/// There is no field for a target branch, a merge or a protected branch:
/// a push goes to the run's own branch, which must start with
/// `branch_prefix`, a pull request merges into nothing on its own, and
/// the validator refuses a prefix that could name a default or protected
/// branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publish {
    /// The source that writes to the forge, by the id its manifest gives
    /// itself (`github`, `forgejo`).
    pub forge: String,
    /// The repositories (`owner/name`, `*` and `?` allowed) it may write
    /// to.
    pub repos: String,
    /// What every branch it pushes starts with; ends with `/`.
    pub branch_prefix: String,
    /// The write operations it may use, as written, sorted and without
    /// duplicates (the validator says which it knows).
    pub writes: Vec<String>,
}

/// The write operations a `publish` section may allow.
pub const PUBLISH_WRITES: [&str; 4] = [
    WRITE_OPEN_PR,
    WRITE_REVIEW_COMMENTS,
    WRITE_REPLY,
    WRITE_PUSH,
];
pub const WRITE_OPEN_PR: &str = "open-pr";
pub const WRITE_REVIEW_COMMENTS: &str = "review-comments";
pub const WRITE_REPLY: &str = "reply";
pub const WRITE_PUSH: &str = "push";

/// How a publishing step publishes (its `mode` value). `branch-only`
/// pushes the branch and opens nothing.
pub const PUBLISH_MODES: [&str; 3] = [MODE_DRAFT, MODE_READY, MODE_BRANCH_ONLY];
pub const MODE_DRAFT: &str = "draft";
pub const MODE_READY: &str = "ready";
pub const MODE_BRANCH_ONLY: &str = "branch-only";

/// The built-in steps that post or push, after `builtin:`.
pub const PUBLISH_PR: &str = "publish-pr";
pub const PUSH_BRANCH: &str = "push-branch";
pub const POST_REVIEW: &str = "post-review";
pub const DRAFT_REPLIES: &str = "draft-replies";
pub const PUBLISHING_BUILTINS: [&str; 4] = [PUBLISH_PR, PUSH_BRANCH, POST_REVIEW, DRAFT_REPLIES];

/// The publishing built-in a step runs, if it runs one.
pub fn publishing_builtin(step: &Step) -> Option<&'static str> {
    let name = step.run.as_deref()?.strip_prefix("builtin:")?;
    if step.kind != StepKind::Script {
        return None;
    }
    PUBLISHING_BUILTINS.into_iter().find(|b| *b == name)
}

/// Where items of one trigger kind start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub on: Trigger,
    /// Empty: every item of this trigger kind.
    pub when: Vec<Condition>,
    pub at: String,
}

/// What brings an item to an automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Trigger {
    /// A work item from a source.
    WorkItem,
    /// A pull request from a source.
    Pr,
    /// New review feedback on a pull request.
    PrFeedback,
    /// A person starting it by hand.
    Manual,
}

impl Trigger {
    pub const ALL: [Trigger; 4] = [
        Trigger::WorkItem,
        Trigger::Pr,
        Trigger::PrFeedback,
        Trigger::Manual,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Trigger::WorkItem => "work-item",
            Trigger::Pr => "pr",
            Trigger::PrFeedback => "pr-feedback",
            Trigger::Manual => "manual",
        }
    }

    pub fn parse(text: &str) -> Option<Trigger> {
        Trigger::ALL.into_iter().find(|t| t.as_str() == text)
    }
}

/// What a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StepKind {
    /// A built-in action or a trusted command.
    Script,
    /// An agent launched for a role, reporting typed output.
    Agent,
    /// Waiting on something outside: checks, a delegate, a run window.
    Wait,
}

impl StepKind {
    pub const ALL: [StepKind; 3] = [StepKind::Script, StepKind::Agent, StepKind::Wait];

    pub fn as_str(self) -> &'static str {
        match self {
            StepKind::Script => "script",
            StepKind::Agent => "agent",
            StepKind::Wait => "wait",
        }
    }

    pub fn parse(text: &str) -> Option<StepKind> {
        StepKind::ALL.into_iter().find(|k| k.as_str() == text)
    }
}

/// What must hold before a step's effect happens (for a publishing step:
/// before anything is posted).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Gate {
    #[default]
    None,
    /// A person says yes in Needs you.
    Person,
    /// A person says yes with the security key.
    PersonKey,
    /// The environment's check command passes.
    Check,
    /// The change's CI passes.
    Ci,
}

impl Gate {
    pub const ALL: [Gate; 5] = [
        Gate::None,
        Gate::Person,
        Gate::PersonKey,
        Gate::Check,
        Gate::Ci,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Gate::None => "none",
            Gate::Person => "person",
            Gate::PersonKey => "person-key",
            Gate::Check => "check",
            Gate::Ci => "ci",
        }
    }

    pub fn parse(text: &str) -> Option<Gate> {
        Gate::ALL.into_iter().find(|g| g.as_str() == text)
    }
}

/// One node of an automation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub kind: StepKind,
    pub label: Option<String>,
    /// For a script step: `builtin:<name>` or a trusted command. For a wait
    /// step: what it waits on.
    pub run: Option<String>,
    /// For an agent step: the role, mapped to an agent tool in settings.
    pub role: Option<String>,
    /// For an agent step: prompt text.
    pub prompt: Option<String>,
    /// What the step reports, for example `plan`, `branch` or `findings`.
    pub produces: Option<String>,
    /// For an agent step: a new session with no carried context.
    pub fresh: bool,
    /// For an agent step: must use a different agent tool than that step.
    pub differs_from: Option<String>,
    /// For a reviewing step: which two refs it compares, as fact names.
    pub compare: Option<Compare>,
    pub gate: Gate,
    /// Per-step values: for each name, the first row that matches and sets
    /// it decides it.
    pub values: Vec<ValuesRow>,
    /// Where the item goes next: the first row that matches decides. The
    /// last row is `otherwise`.
    pub next: Vec<RouteRow>,
}

impl Step {
    /// A step of `kind` with nothing else set.
    pub fn new(kind: StepKind) -> Step {
        Step {
            kind,
            label: None,
            run: None,
            role: None,
            prompt: None,
            produces: None,
            fresh: false,
            differs_from: None,
            compare: None,
            gate: Gate::None,
            values: Vec::new(),
            next: Vec::new(),
        }
    }
}

/// The two refs a reviewing step compares, each named by a fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compare {
    pub head: String,
    pub base: String,
}

/// When a row applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    /// When every condition holds. Never empty.
    When(Vec<Condition>),
    /// Always: the fallback row.
    Otherwise,
}

impl Guard {
    /// The conditions, none for `otherwise`.
    pub fn conditions(&self) -> &[Condition] {
        match self {
            Guard::When(c) => c,
            Guard::Otherwise => &[],
        }
    }

    pub fn is_otherwise(&self) -> bool {
        matches!(self, Guard::Otherwise)
    }
}

/// A row of a routing table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRow {
    pub guard: Guard,
    /// A step id or one of [`RESERVED_TARGETS`].
    pub goto: String,
    /// What a person is asked, when the target is `needs-you`.
    pub ask: Option<String>,
}

/// A row of a values table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValuesRow {
    pub guard: Guard,
    pub set: BTreeMap<String, String>,
}

/// A condition on the facts. Stored tagged by its kind, so a further kind
/// can join this one without changing the stored form of existing ones.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Condition {
    /// A named fact compared with a literal.
    Compare(Comparison),
}

impl Condition {
    /// The kind tag the stored form carries.
    pub fn kind(&self) -> &'static str {
        match self {
            Condition::Compare(_) => "compare",
        }
    }
}

/// `field op value`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Comparison {
    pub field: String,
    pub op: Op,
    pub value: Literal,
}

/// A comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Op {
    Eq,
    Ne,
    /// The fact is one of the listed values.
    In,
    /// The fact (a list) contains the value.
    Has,
    /// The fact (or, for a list, any element of it) matches the pattern.
    Glob,
    Gt,
    Lt,
    Ge,
    Le,
}

impl Op {
    pub const ALL: [Op; 9] = [
        Op::Eq,
        Op::Ne,
        Op::In,
        Op::Has,
        Op::Glob,
        Op::Gt,
        Op::Lt,
        Op::Ge,
        Op::Le,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Op::Eq => "eq",
            Op::Ne => "ne",
            Op::In => "in",
            Op::Has => "has",
            Op::Glob => "glob",
            Op::Gt => "gt",
            Op::Lt => "lt",
            Op::Ge => "ge",
            Op::Le => "le",
        }
    }

    pub fn parse(text: &str) -> Option<Op> {
        Op::ALL.into_iter().find(|o| o.as_str() == text)
    }
}

/// A literal in a condition. Numbers are whole.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Literal {
    Text(String),
    Number(i64),
    Flag(bool),
    /// Only as the value of `in`; its elements are never lists.
    List(Vec<Literal>),
}

impl Literal {
    pub fn text(s: &str) -> Literal {
        Literal::Text(s.to_owned())
    }
}

/// A comparison condition, for building definitions in code.
pub fn compare(field: &str, op: Op, value: Literal) -> Condition {
    Condition::Compare(Comparison {
        field: field.to_owned(),
        op,
        value,
    })
}
