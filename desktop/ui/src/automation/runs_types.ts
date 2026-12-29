// The automation runs as the Automation tab shows them: the shapes the
// engine answers with (camelCase on the wire, like every other DTO).
//
// Words: an automation is a definition made of steps; an automation run is
// one item moving through one automation; a visit is one execution of a
// step inside a run (a step in a loop has several, shown as "Review
// (round 2)"). "Workflow" keeps its own meaning (an item's status flow) and
// does not appear here.
//
// The engine decides every state, every routing and whether an action is
// allowed; the tab only shows what it reports and asks for actions, each
// against the run revision it showed.

/** Where an automation run is in its life. */
export type AutomationRunState =
  | "queued"
  | "running"
  | "waiting-person"
  | "waiting-external"
  | "done"
  | "parked"
  | "stopped"
  | "superseded";

/** Where one visit of a step is. */
export type VisitState = "pending" | "started" | "reported" | "routed" | "failed";

export type StepKind = "script" | "agent" | "wait";

/** The work item or pull request a run is about, as its source lists it. */
export interface AutomationItemDto {
  kind: "work-item" | "pr";
  /** The source the item came from: its link opens only after that source's
   *  trusted-host check. */
  sourceId: string;
  /** The item's key in that source (a work item's key, a PR's action key). */
  key: string;
  title: string;
  url: string | null;
}

/** One step of the automation, in definition order (the step strip). */
export interface AutomationStepDto {
  id: string;
  label: string;
  kind: StepKind;
}

/** Where the run's agent steps run: on this machine, or handed to a
 *  delegate by name. */
export type AutomationExecutorDto = { kind: "local" } | { kind: "delegate"; name: string };

/** Which routing row a visit matched, and the engine's account of why. */
export interface RoutedDto {
  /** The row's place in the step's routing table, from 1. */
  row: number;
  /** The step it went to, or a reserved target (`needs-you`, `done`, `park`). */
  goto: string;
  why: string;
}

/** A review finding an agent step reported. */
export interface FindingDto {
  kind: "question" | "nit" | "issue" | "suggestion";
  blocking: boolean;
  file: string | null;
  line: number | null;
  claim: string;
  status: "open" | "fixed" | "answered" | "wont-fix";
}

/** One execution of a step. */
export interface VisitDto {
  step: string;
  /** Which time this step ran in the run, from 1. */
  visit: number;
  state: VisitState;
  startedUtc: string | null;
  endedUtc: string | null;
  /** The values the step's values table resolved to (skill, tool, mode). */
  values: Record<string, string>;
  /** A script step's result (`ok`, `fail`), or the verdict an agent step
   *  reported. */
  result: string | null;
  routed: RoutedDto | null;
  findings: FindingDto[];
  /** The agent run record the visit launched, when it launched one. */
  recordId: string | null;
  agentTool: string | null;
  /** Why the visit failed. */
  error: string | null;
}

/** A person gate the run waits on. */
export interface GateDto {
  id: string;
  step: string;
  visit: number;
  /** The one sentence saying what is asked. */
  ask: string;
  /** Answering it needs the security key. */
  key: boolean;
  openedUtc: string;
}

export interface AutomationRunDto {
  id: string;
  automationId: string;
  automationLabel: string;
  /** Bumped by the engine on every change; an action names the revision it
   *  was asked from, and the engine refuses one asked from an older one. */
  revision: number;
  item: AutomationItemDto;
  state: AutomationRunState;
  /** Why the run is parked, stopped or waiting, when it says. */
  reason: string | null;
  steps: AutomationStepDto[];
  currentStep: string | null;
  executor: AutomationExecutorDto;
  startedUtc: string;
  updatedUtc: string;
  endedUtc: string | null;
  /** Every visit, oldest first. */
  visits: VisitDto[];
  /** The person gates open now. */
  gates: GateDto[];
}

/** The engine's answer: every run it keeps, and whether the stop switch is
 *  on (no new visit starts). */
export interface AutomationRunsDto {
  stopped: boolean;
  runs: AutomationRunDto[];
}

/** What a person can ask of a run. */
export type RunActionDto =
  | { kind: "rerun"; step: string }
  | { kind: "skip"; step: string }
  | { kind: "send-back"; step: string }
  | { kind: "stop" }
  | { kind: "continue"; gate: string };
