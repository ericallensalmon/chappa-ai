// Wire types of the source contract (version 1). A source is a local
// process that serves these shapes over loopback HTTP; the app fetches
// them from Rust and hands them to the views. Unknown fields are ignored,
// and changes within version 1 are additive only.

/** ISO 8601 timestamp in UTC, ending in Z. */
import type { SecretFindings } from "./secret_findings";

export type Utc = string;

/** A link the user can open. Its host must be one the user trusted for the source. */
export interface Link {
  label: string;
  url: string;
}

/** A small coloured chip next to a row. */
export interface Badge {
  text: string;
  tone?: "info" | "ok" | "warn" | "bad" | "muted";
  /** Tooltip. */
  title?: string;
}

export interface Person {
  /** The source's own id for the person. */
  id?: string;
  name: string;
  /** True when this person is the signed-in user. */
  isMe?: boolean;
}

/** How current a list is, and what went wrong while building it. */
export interface Freshness {
  /** When the data was gathered; null when it never was. */
  asOf: Utc | null;
  /** The source is refreshing right now; what is served may be stale. */
  refreshing?: boolean;
  /** When the source expects to refresh next. */
  nextUtc?: Utc | null;
  /** Partial failure: render what came back and list what did not. */
  errors?: { source: string; message: string }[];
  /**
   * Informational lines about what was served, not failures: "showing 50 of
   * 212" when a search hit its cap. Shown quietly, never as a warning.
   */
  notices?: string[];
}

/** Body of every non-2xx reply. */
export interface SourceError {
  kind: string;
  message: string;
  detail?: string;
}

// ---- Work ----

export interface WorkItem {
  /** Stable and unique within the source (ABC-123, owner/repo#12). */
  key: string;
  /** Changes whenever the item does (an updated stamp, a revision). An
   *  automation runs once per item version; without one, the app
   *  fingerprints the title, type, status, labels and last-touched time. */
  version?: string | null;
  /** Values of the item fields the manifest declares, for automations. */
  fields?: FieldValues;
  title: string | null;
  type?: string | null;
  status: { label: string; category?: "todo" | "doing" | "done" | null } | null;
  url?: string | null;
  assignedToMe?: boolean;
  priority?: string | null;
  labels?: string[];
  parent?: { key: string; title?: string | null } | null;
  created?: Utc | null;
  reporter?: Person | null;
  lastTouchedUtc?: Utc | null;
  /** Working directory for "agent here" / "terminal here". Must resolve inside an allowed root. */
  folder?: string | null;
  prs?: { forge: string; repo: string; number: string; url?: string; status?: string }[];
  /** The item the environment is currently set up for. */
  active?: boolean;
  localStatus?: LocalStatus | null;
  badges?: Badge[];
  sections?: Section[];
  actions?: Action[];
  /**
   * Set: this entry ADDS TO the item `key` of the source whose manifest id
   * is `source` (a workspace source adding its folder to a tracker's item).
   * The owner's tracker fields win; this entry's folder, active, local
   * status and branches win; badges, banners, sections, actions and PRs
   * are added. Its title and url are shown only when the owner does not
   * list the item.
   */
  ref?: { source: string; key: string } | null;
  /** The item's branches, in the PRs' own terms: a PR whose source branch
   *  is one of them (on the same forge and repo) joins the item. */
  branches?: { forge: string; repo: string; branch: string }[];
  /** Shown at the top of the item's panel and as a dot on its row. */
  banners?: Banner[];
  /** Extra cells for a view laid out as a table, by column key; a cell
   *  here takes the place of the item field of the same name. */
  cells?: Record<string, Cell>;
}

export interface WorkListResponse {
  freshness: Freshness;
  items: WorkItem[];
  banners?: Banner[];
}

/** An optional local workflow on an item. Omit it and the status block hides. */
export interface LocalStatus {
  id: string;
  label: string;
  since?: Utc | null;
  actor?: string | null;
  round?: number | null;
  /** Who may leave this status: anyone, a human, or a human at exit only. */
  gate?: "any" | "human" | "human-exit" | null;
  /** A move waiting for a human to approve it. Counts as needing the user. */
  pendingApproval?: { to: string; by?: string; note?: string } | null;
  /** The moves available from here. */
  allowed: { id: string; label: string; humanOnly?: boolean; requireNote?: boolean }[];
  history?: { at: Utc; from?: string; to?: string; actor?: string; note?: string; override?: string }[];
}

// ---- PRs ----

/**
 * Which group a PR sits in. For role "mine": action, draft, ready, waiting,
 * recent. For role "reviewing": replied (the PR's author has the last word
 * in a thread I started), vote (my vote is asked for and not given),
 * otherreplies (someone other than the author and me has the last word in a
 * thread I started), mythreads (I commented, nothing new), voted (I voted,
 * nothing new), group (I am on it only through a team), listed (nobody
 * asked me: it is open in a repository the project named).
 *
 * The bucket says where the ball is; the app decides what needs the user
 * from it: my PRs in action / draft / ready, and reviews in replied or
 * otherreplies, or in vote while `me.required` is set. An optional or
 * team-only review never raises attention, whatever its bucket.
 */
export type Bucket =
  | "action" | "draft" | "ready" | "waiting" | "recent"
  | "replied" | "vote" | "otherreplies" | "mythreads" | "voted" | "group" | "listed";

/**
 * One pull (or merge) request. The same PR served by two sources is one row:
 * rows are keyed by `(forge, repo, number)`, the payload with the fresher
 * `freshness.asOf` supplies the fields, and the actions of every source that
 * served it are offered, each run against its own source.
 */
export interface Pr {
  /** "github", "gitlab", "azure-devops", "forgejo", ... */
  forge: string;
  repo: string;
  /** A grouping above the repo on forges that have one; absent or null elsewhere. */
  project?: string | null;
  /** As shown to the user (#12, !345). */
  number: string;
  /** Changes whenever the PR does: its head commit is the natural one. An
   *  automation runs once per PR version; without one, the app
   *  fingerprints the title, state, branches and last-touched time. */
  version?: string | null;
  /** Values of the item fields the manifest declares, for automations. */
  fields?: FieldValues;
  url: string;
  title: string;
  author: Person;
  sourceBranch?: string;
  targetBranch?: string;
  state: "open" | "draft" | "merged" | "closed";
  closedUtc?: Utc | null;
  /** When it was opened. */
  created?: Utc | null;
  /** When anything on it last moved (a push, a comment, a vote). */
  lastTouchedUtc?: Utc | null;
  role: "mine" | "reviewing";
  /** Computed by the source. */
  bucket: Bucket;
  /** Why the PR is in its bucket; shown verbatim, one line each. */
  reasons: string[];
  /** The signed-in user as a reviewer (role "reviewing"). */
  me?: {
    /**
     * The review is required of me by name. Each source decides what that
     * means on its forge: on one without a per-reviewer required flag
     * (GitHub) it is "asked for by name, not only through a group". A
     * required review is listed under Reviewing, and its `vote` bucket
     * needs the user; one that is not required (optional, or team-only with
     * bucket `group`) is listed under All only, and never needs the user.
     */
    required?: boolean;
    /**
     * My vote. "waiting" means I voted "waiting for the author", never "has
     * not voted" (that is "none"). "approved-with-suggestions" and "waiting"
     * exist for forges with a vote scale and may never appear from others.
     */
    vote?: "approved" | "approved-with-suggestions" | "waiting" | "rejected" | "none";
  } | null;
  /** Other reviewers; `required` and `vote` read as on `me`. An entry with
   *  `isGroup` is a team: a PR that reaches me only through a team (bucket
   *  `group`) is listed under its first team's name, the others as chips. */
  reviewers?: (Person & { required?: boolean; isGroup?: boolean; vote?: string })[];
  checks?: {
    state: "passing" | "failing" | "pending" | "none";
    failing?: string[];
    pending?: string[];
  } | null;
  threads?: { active: number; resolved: number; needsMe: number } | null;
  mergeable?: "yes" | "conflicts" | "unknown" | null;
  /** Keys of the Work items this PR belongs to. */
  workKeys?: string[];
  badges?: Badge[];
  /** Extra facts a forge has (check runs, deployments), shown folded in
   *  the row. Their actions belong to the PR. */
  sections?: Section[];
  actions?: Action[];
  /** Extra cells for a view laid out as a table, by column key; a cell
   *  here takes the place of the PR field of the same name. */
  cells?: Record<string, Cell>;
}

export interface PrListResponse {
  freshness: Freshness;
  items: Pr[];
  banners?: Banner[];
}

// ---- Needs you ----

/** Attention the source raises beyond what the app derives itself. */
export interface AttentionItem {
  /** Stable; notifications fire on ids not seen before. */
  id: string;
  title: string;
  detail: string;
  /** Section heading the item is listed under. */
  group: string;
  severity?: "info" | "warn" | "bad";
  opens?: { view: "work" | "prs" | "environment"; key: string } | { url: string };
  actions?: Action[];
}

export interface AttentionListResponse {
  freshness: Freshness;
  items: AttentionItem[];
}

// ---- Environment ----

export type ComponentState =
  | "up" | "starting" | "unhealthy"
  | "crashloop" | "stopped-problem" | "stopped-idle"
  | "oneshot-ok" | "oneshot-failed"
  | "not-deployed";

export interface Component {
  id: string;
  /** Id of an entry in EnvironmentResponse.groups. */
  group: string;
  label?: string;
  /** A oneshot runs to completion (migrations, seed jobs). Default "service". */
  kind?: "service" | "oneshot";
  state: ComponentState;
  uptime?: string | null;
  restarts?: number | null;
  exitCode?: number | null;
  source?: { mode: "prebuilt" | "source" | "dev"; ref?: string | null; commit?: string | null } | null;
  links?: (Link & { browser?: boolean })[];
  /**
   * An HTTP check. "health" passes on 2xx only, "web" on 2xx or 3xx, "any"
   * on any status; no response at all is always down.
   */
  probe?: { url: string; rule: "health" | "web" | "any"; up: boolean; status?: number | null } | null;
  hint?: string | null;
  badges?: Badge[];
  /** Extra facts (configuration, volumes), shown folded in the row. Their
   *  actions belong to the component. */
  sections?: Section[];
  actions?: Action[];
}

export interface EnvironmentResponse {
  freshness: Freshness;
  /** Count per state; the header shows the non-zero ones. */
  summary?: Partial<Record<ComponentState, number>>;
  /** Display order. A group's `actions` are drawn on its header; they are
   *  judged and called with `target.key` = the group's id. */
  groups: { id: string; label: string; actions?: Action[] }[];
  components: Component[];
  /** Stack-wide actions, drawn once in the view's header; judged and
   *  called with `target.key` = null, like the view's banners'. */
  actions?: Action[];
  /** Runtimes, memory, dirty clones and the like. A section with
   *  `kind: "meta"` describes the runner instead (shown apart, muted); one
   *  with a `status` is drawn as that one badge, its rows the details. */
  facts?: Section[];
  /** Drives the view's alert dot. `kind: "state"`: the alert only restates
   *  the component's red state, which the view already lists in its problem
   *  banner, so it is not drawn again as a line. */
  alerts?: { text: string; severity: "warn" | "bad"; componentId?: string; kind?: "state" }[];
  banners?: Banner[];
}

// ---- Actions, sections, banners, panels ----

/** Extra environment for a launched agent or terminal; names match [A-Z_][A-Z0-9_]*. */
export type ActionEnv = Record<string, string>;

export type Action =
  | {
      kind: "agent"; id: string; label: string;
      cwd: string;
      /** First prompt; shown to the user before it runs. */
      prompt: string;
      /** Agent tool name; absent means the project's default agent tool. */
      tool?: string;
      title?: string;
      env?: ActionEnv;
    }
  | {
      kind: "terminal"; id: string; label: string;
      cwd: string;
      /** argv, never a shell string. */
      command?: string[];
      env?: ActionEnv;
    }
  | {
      kind: "endpoint"; id: string; label: string;
      /** True when the call changes something. */
      mutates: boolean;
      /** Question shown before the call. Required when mutates: without it the action is not rendered. */
      confirm?: string;
      params?: Record<string, unknown>;
      /** Whether the user may or must add a note. */
      note?: "optional" | "required";
      /** What the confirm dialog asks for; each value goes into `params`
       *  under its name (replacing a fixed param of that name), checked by
       *  the app against the declaration before the call. */
      inputs?: EndpointInput[];
      /** Set: offered but not accepted now; drawn disabled with this as its
       *  tooltip, and the app refuses a call. Trimmed, at most 200 chars. */
      disabled?: string;
    }
  | { kind: "link"; id: string; label: string; url: string }
  /** Opens a drill-in page served by the source's endpoint. */
  | { kind: "panel"; id: string; label: string; endpoint: string };

export type SectionTone = "ok" | "warn" | "bad" | "muted";

/** A chart's colour role: the section tones plus the accent. A source
 *  never names a colour; the theme decides what each role looks like. */
export type ChartTone = SectionTone | "accent";

/** One line of a chart. `points` are `[t, v]` pairs: `t` in epoch
 *  milliseconds, `v` a number or null (a gap: the line breaks there). */
export interface ChartSeries {
  id: string;
  label: string;
  points: [number, number | null][];
  /** Without one the series takes the next colour of the theme's palette. */
  tone?: ChartTone;
  style?: "line" | "step" | "area";
}

/** A horizontal line across the chart: a target, a budget, a baseline. */
export interface ChartRef {
  label: string;
  value: number;
  tone?: ChartTone;
  style?: "solid" | "dashed";
}

/** A shaded range of values. */
export interface ChartBand {
  label: string;
  from: number;
  to: number;
  tone?: ChartTone;
}

/** A moment (or, with `end`, a window) marked across the chart. */
export interface ChartEvent {
  t: number;
  end?: number;
  label: string;
  detail?: string;
  tone?: ChartTone;
  /** Opened through the same host check as every other link. */
  link?: Link;
}

/** A time-series chart. All times are epoch milliseconds. */
export interface Chart {
  /** Shown on the axis and in tooltips; at most 12 characters. */
  unit?: string;
  /** Default: the span of every point and event. */
  range?: { from: number; to: number };
  y?: { min?: number; max?: number; scale?: "linear" | "log" };
  series: ChartSeries[];
  refs?: ChartRef[];
  bands?: ChartBand[];
  events?: ChartEvent[];
  /** Written by the app's reader, never read from a source: what it trimmed
   *  or changed ("drawn on a linear scale"), shown under the chart. */
  notices?: string[];
}

/** A measured number, drawn with its change against a baseline (or how it
 *  stands against a target) and, optionally, a small trend. The app picks
 *  the colour from the numbers; a cell's own `tone` overrides it. */
export interface Metric {
  value: number;
  /** For `format: "number"` (the default); at most 12 characters. */
  unit?: string;
  baseline?: number;
  target?: number;
  /** Which way is an improvement. Without it a change is neither good nor bad. */
  better?: "lower" | "higher";
  /** A change this small (absolute, or `pct` percent of the baseline) is noise. */
  noise?: number | { pct: number };
  /** Recent values (drawn as a sparkline), or a direction word. */
  trend?: number[] | "up" | "down" | "flat";
  /** `duration-ms`: the value is milliseconds; `bytes`; `percent`: the
   *  value is a percentage already (99.95, not 0.9995). */
  format?: "number" | "percent" | "duration-ms" | "bytes";
}

/** One column of a table section. */
export interface TableColumn {
  /** The key of the rows' `cells`; the key `label` places the row label. */
  key: string;
  label: string;
  /** Default: right for numbers and metrics, else left. */
  align?: "left" | "right" | "center";
  /** `user` is a person's name, drawn as text. */
  kind?: "text" | "number" | "metric" | "date" | "link" | "chip" | "user";
  width?: "auto" | "narrow" | "wide";
  sortable?: boolean;
}

/** One table cell: text, a number, or a fuller object. `sort` overrides
 *  what the column sorts the row by; `tone` overrides a metric's own. */
export type Cell =
  | string
  | number
  | { text?: string; value?: number; unit?: string; tone?: SectionTone; link?: Link; metric?: Metric; sort?: string | number };

/** How an Environment status entry reads: `ok` folds into the header's
 *  verdict, `warning` / `problem` show beside it (and raise it), `info` is
 *  context, listed under Details. */
export type Severity = "ok" | "warning" | "problem" | "info";

/** Where an Environment status entry is drawn: in the header (a chip, or
 *  for `info` the identity line), or only under Details. */
export type Placement = "header" | "details";

/** One row of a section. */
export interface SectionRow {
  label: string;
  value?: string;
  links?: Link[];
  badges?: Badge[];
  /** `tone` colours the row's chip in the Environment facts line. */
  tone?: SectionTone;
  /** A table section's cells by column key. */
  cells?: Record<string, Cell>;
  /** Drawn in place of `value` (send `value` too, as a summary for app
   *  versions that do not draw metrics). */
  metric?: Metric;
  /** In an Environment fact: what the entry says about the stack. A
   *  stack whose facts carry any `severity` gets the quieter header. */
  severity?: Severity;
  placement?: Placement;
  /** Actions about this row alone (a repo's terminal, adding a repo),
   *  drawn on the row. They belong to whatever holds the section (its
   *  item's key, or the view's own) like the section's actions. */
  actions?: Action[];
}

/** A titled block of label/value rows. */
export interface Section {
  id: string;
  title: string;
  collapsed?: boolean;
  /** Where the Environment header shows it: "meta" = about the runner
   *  (instance, slot, bound item), not the stack's health. "timeseries" =
   *  a chart (`chart`) drawn above the rows; the Environment header leaves
   *  it out, its details page shows it. */
  kind?: "meta" | "timeseries";
  /** Set with `kind: "timeseries"`. */
  chart?: Chart;
  /** Set: the Environment header shows the section as one badge
   *  ("Data: clean ✓") opening its rows. */
  status?: { label: string; text: string; tone: SectionTone };
  /** In an Environment fact: the severity of its `status` badge and the
   *  default of its rows'; `placement` likewise. */
  severity?: Severity;
  placement?: Placement;
  /** Set: the rows are drawn as a table with these columns (cells by key);
   *  the Environment header leaves the section out, its details page
   *  shows it. */
  columns?: TableColumn[];
  /** A table's starting order. */
  sort?: { key: string; dir: "asc" | "desc" };
  rows: SectionRow[];
  /** Rows folded behind a toggle labelled `label`. */
  more?: { label: string; rows: SectionRow[] };
  actions?: Action[];
  /** Written by the app's reader, never read from a source: what it left
   *  out of a table ("Showing 200 of 340 rows"), shown under it. */
  notices?: string[];
}

export interface Banner {
  id: string;
  tone: "info" | "warn" | "bad";
  title: string;
  lines?: string[];
  actions?: Action[];
  /** Secret-scan findings the banner lists itself (see `secret_findings`). */
  findings?: SecretFindings;
}

/** Body of an endpoint action call. */
export interface ActionRequest {
  id: string;
  /**
   * `source` and `item` are set on calls about a row another source owns:
   * an item action, or an action of an entry that adds to another source's
   * item. `source` is the owner's manifest id, `item` the owner's row as
   * the app last received it (left out when the owner does not list it).
   * Untrusted input to the receiving source.
   */
  target: { view: string; key: string | null; source?: string; item?: WorkItem | Pr };
  params?: Record<string, unknown>;
  note?: string;
  /** Set only after the user accepted the action's confirm text. A mutating call without it is refused. */
  confirmed?: boolean;
}

/** The job the app runs for a 202 reply that carries one. */
export interface RunBlock {
  argv: string[];
  cwd: string;
  env?: ActionEnv;
  title?: string;
}

/** Reply to an endpoint action: 200 done, 202 started (optionally with a run), 503 outcome unknown. */
export interface ActionResult {
  message?: string;
  jobId?: string;
  run?: RunBlock;
}

export interface JobStatus {
  state: "running" | "done" | "failed";
  log?: string;
}

/** What the app posts to the jobs endpoint when a `run` job's pane exits. */
export interface JobExitReport {
  exitCode: number;
  endedUtc: Utc;
  /** The pane's text, capped with a truncation marker. */
  output: string;
}

/** A drill-in page. The app re-polls it while it is open. */
export interface PanelResponse {
  title: string;
  freshness: Freshness;
  banners?: Banner[];
  sections: Section[];
  actions?: Action[];
}

// ---- Manifest ----

export interface ViewEndpoint {
  list: string;
  /** Item detail path with a {key} placeholder (work only). */
  item?: string;
  /** Clamped by the app to 15..3600. */
  pollSeconds?: number;
  /** Buttons in the view's page header: the view's own actions (called
   *  with `target.key` = null), judged and confirmed like every other. At
   *  most 8; an entry that does not parse, or repeats an id, is left out. */
  headerActions?: Action[];
  /** Work and PRs: `"table"` draws `columns` instead of the built-in list.
   *  A column's `key` names an item field (`key`, `title`, `status`,
   *  `author`, `created`, …) or one of the item's own `cells`. */
  layout?: "list" | "table";
  /** At most 12; `width`, `align`, `kind` and `sortable` as for a table
   *  section. Unknown values fall back to the defaults. */
  columns?: TableColumn[];
  /** The table's starting order, on one of its columns. */
  sort?: { key: string; dir: "asc" | "desc" };
  /** Work and PRs: up to two item action ids drawn as buttons on every
   *  row that offers them (not only in the item's page). */
  primary?: string[];
}

/** `GET /chappa/v1/manifest`. Every view is optional; the app calls only the paths named here. */
export interface Manifest {
  contract: 1;
  source: { id: string; label: string; version: string };
  views: {
    work?: ViewEndpoint;
    prs?: ViewEndpoint;
    attention?: ViewEndpoint;
    environment?: ViewEndpoint;
  };
  /** Optional list of the source's local workflows. */
  workflows?: string;
  /** POST target for endpoint actions. */
  actions?: string;
  /** Job status path with an {id} placeholder. */
  jobs?: string;
  /** Hosts links may open on; the user approves this list. `host:*` is
   *  any port on that host. */
  linkHosts: string[];
  /** Extra directories the source wants to launch in; the user approves them. */
  roots?: string[];
  /** Where the app posts `{source, key, item}` each time a row of another
   *  source that this one adds to changes (after that source's Work poll).
   *  Part of what the user trusts. */
  ownerUpdates?: string;
  /** Where the app reads the notices the source raises now
   *  (`NoticesAnswer`), every 30 s and after its actions. Part of what the
   *  user trusts. */
  notices?: string;
  /** Actions offered on OTHER sources' rows (endpoint only; a mutating one
   *  needs `confirm`, where `{key}`, `{title}` and `{source}` are filled by
   *  the app). Part of what the user trusts. */
  itemActions?: (Extract<Action, { kind: "endpoint" }> & { on: { view: "work" | "prs"; sources: string[] | "*" } })[];
  /** This source's tracker keys, linked wherever the app draws a PR's
   *  title or branch. `pattern` is the small key grammar (letters, digits,
   *  `-_#!`, `\d`, `[A-Z0-9_]` sets, `{n}` / `{n,m}` counts up to 32);
   *  `url` holds `{key}` once, after a host from `linkHosts`. A bad entry
   *  makes the manifest unusable. */
  issueKeys?: { pattern: string; url: string };
  /** Forge writes, each at its own path: only these three operations exist
   *  (no merge). Each names the credential broker service (declared under
   *  the source's `needs` as `service:<name>`) its forge call goes through;
   *  the app refuses one that names none. Part of what the user trusts. */
  writes?: WriteEndpoint[];
  /** Item fields automations may route on, as `source.<name>`: a name of
   *  a lowercase letter then lowercase letters, digits and `_` (at most
   *  32), at most 32 fields, at most one `spend`. A bad declaration makes
   *  the manifest unusable. Part of what the user trusts. */
  fields?: Record<string, { type: FieldType }>;
}

/** What a declared field holds: text (at most 256 bytes), a whole number
 *  (not negative), true/false, a list of at most 32 texts of at most 64
 *  bytes, or spend (US dollars the item's work elsewhere has cost so far,
 *  counted against the person's daily automation spend). */
export type FieldType = "text" | "number" | "flag" | "list" | "spend";

/** A row's field values, one record each. A value of the wrong type or over
 *  its cap is dropped (and noted on the automation run); an undeclared
 *  field is ignored. Keys beside `value` are reserved for what is said
 *  about a value later. */
export type FieldValues = Record<string, { value: unknown } | null>;

/** The forge writes the app knows. */
export type WriteOp = "open-pr" | "review-comments" | "reply";

/** One `writes` entry of a manifest. */
export interface WriteEndpoint {
  op: WriteOp;
  path: string;
  mutates: true;
  service: string;
}

/** A line of a pull request's diff, on its old (`left`) or new (`right`) side. */
export interface LineComment {
  path: string;
  line: number;
  side: "left" | "right";
  body: string;
}

/** What one write does. Comment text already carries the kind label and
 *  the addressee the app added (`[question] @alice ...`). */
export type ForgeWrite =
  | { op: "open-pr"; repo: string; head: string; base: string; title: string; body: string; draft: boolean }
  | { op: "review-comments"; repo: string; number: number; body: string | null; comments: LineComment[] }
  | {
      op: "reply";
      repo: string;
      number: number;
      thread:
        | { kind: "line"; commentId: number | null; path: string; line: number; side: "left" | "right" }
        | { kind: "conversation" };
      body: string;
    };

type WithoutOp<T> = T extends unknown ? Omit<T, "op"> : never;

/** `POST {writes[].path}` (with `X-Chappa-Actor`): the preview first
 *  (`preview: true`, which changes nothing), then the call the person
 *  confirmed (`confirmed: true`). A source refuses any actor but
 *  `human:...` (403 `people-only`) and an unconfirmed call (409
 *  `not-confirmed`). */
export interface WriteRequest {
  op: WriteOp;
  write: WithoutOp<ForgeWrite>;
  preview?: true;
  confirmed?: true;
}

/** The answer to a preview: one-line title, the forge call(s), the text posted. */
export interface WritePreviewAnswer {
  preview: { title: string; call: string; text: string };
}

/** The answer to a posted write (200). A refusal is `{kind, message}`:
 *  `rate-limited` (429, nothing posted, with `retryUtc`), `broker-refused`
 *  (403), `forge-refused` (502), `uncertain` (503, may or may not have
 *  been posted; never retried). */
export interface WriteDone {
  message: string;
  /** The number the forge gave a new pull request. */
  number?: number;
}

/** One input of an endpoint action: a choice, several choices, one line of
 *  text (at most `max` characters, default 200) or a number (at most `max`). */
export interface EndpointInput {
  name: string;
  label: string;
  kind: "choice" | "multi" | "text" | "number";
  options?: { value: string; label: string }[];
  required?: boolean;
  default?: unknown;
  max?: number;
}

/** One notice a source raises: a problem that is not about one row (a
 *  refused key, an expired sign-in). `id` (letters, digits, `._:/-`, at
 *  most 100) de-duplicates it: the app shows it once, and again only when
 *  its content changes. Text is plain: a title of one line (cut at 120
 *  characters), a detail of up to 6 lines (600 characters). Its one action
 *  is an `endpoint` or a `link`, called with `target: {view: "notices",
 *  key: id}`. A warning or an error also stands in the notification bell
 *  while it is listed; one with an action or a `settings` page is a Needs
 *  you row while it is listed. */
export interface SourceNotice {
  id: string;
  level?: "info" | "warn" | "error";
  title: string;
  detail?: string;
  action?: Extract<Action, { kind: "endpoint" | "link" }>;
  /** The app's settings page where the person fixes it; any other name is
   *  left out. The app words the button itself. */
  settings?: "credentials" | "sources";
}

/** `GET {notices}`: every notice active now. One no longer listed is
 *  withdrawn. At most 8 are kept. */
export interface NoticesAnswer {
  notices: SourceNotice[];
}
