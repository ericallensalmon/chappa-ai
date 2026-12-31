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
  /** The model the step asked for, or the one its agent named. Absent from
   *  older engines. */
  model?: string | null;
  /** The tokens its agent reported. */
  usage?: VisitUsageDto | null;
  /** What its agent reported it cost, in millionths of a US dollar. */
  costMicros?: number | null;
}

/** The tokens an agent reported for one visit. */
export interface VisitUsageDto {
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  reasoningTokens: number;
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
  /** What holds the run (its run window, the person) or held it up (a
   *  period automation could not run). Absent from older engines. */
  delay?: DelayDto | null;
  /** What the run's publishing steps drafted, oldest first. Absent from
   *  older engines. */
  drafts?: DraftDto[];
  /** Agent instruction files found in the dependency folders of the run's
   *  folder, oldest first. Absent from older engines. */
  quarantined?: QuarantinedDto[];
}

/** One instruction file a dependency brought into the run's folder: moved
 *  out of it (or left there, when the project keeps them). */
export interface QuarantinedDto {
  atUtc: string;
  /** The step whose visit swept it; null for a sweep of no step. */
  step: string | null;
  /** When it was swept: `after-script`, `before-agent`, `after-agent`,
   *  `watch`. */
  when: string;
  /** Relative to the run's folder. */
  path: string;
  /** The package it came with, by its folder. */
  package: string;
  size: number;
  sha256: string;
  /** Where the link pointed, when it was a link. */
  link: string | null;
  /** Where the file is now; null when it was kept or a link was removed. */
  movedTo: string | null;
  kept: boolean;
}

/** One draft a publishing step left: a push, a pull request, a review or a
 *  reply. It waits for the person (or the automation's automatic posting)
 *  until it is posted or discarded. */
export interface DraftDto {
  id: number;
  step: string | null;
  visit: number | null;
  kind: "push" | "pr" | "review" | "reply" | string;
  status: "pending" | "edited" | "stale" | "posted" | "discarded" | string;
  title: string | null;
  body: string;
  target: string | null;
  /** Made against an older version of the item: posting asks first. */
  olderItem: boolean;
  postedRef: string | null;
  /** `human:<name>` or `automation:<run>`. */
  postedBy: string | null;
  createdUtc: string;
  payload: Record<string, unknown>;
}

/** A period automation could not run, as it touched one run. */
export interface LateDto {
  /** `delayed` (it could have moved and did not) or `missed-window` (its
   *  run window opened and closed inside the period). */
  kind: "delayed" | "missed-window";
  fromUtc: string;
  toUtc: string;
  cause: MissedCause;
  windowOpenedUtc: string | null;
  windowClosedUtc: string | null;
}

export interface DelayDto {
  /** The run window it waits for (`22:00-06:00`, local time). */
  window: string | null;
  /** When it may start: the window's next opening. */
  untilUtc: string | null;
  /** It waits for the person: its item changed while an earlier run of it
   *  was under way or waited on them. */
  offer: boolean;
  late: LateDto | null;
}

/** Why automation could not run: the app was closed, it stopped without
 *  closing (a crash, a power loss), or the machine slept while it was open. */
export type MissedCause = "closed" | "stopped" | "slept";

/** One period automation could not run, and the runs it held up. */
export interface MissedNoticeDto {
  gap: number;
  fromUtc: string;
  toUtc: string;
  cause: MissedCause;
  delayed: string[];
  missed: string[];
  /** Run windows missed (one per automation and day). */
  missedWindows: number;
  /** The runs "Run now" would start (still held). */
  held: string[];
}

/** The engine's answer: every run it keeps, and whether the stop switch is
 *  on (no new visit starts). */
export interface AutomationRunsDto {
  stopped: boolean;
  runs: AutomationRunDto[];
  /** Periods automation could not run, newest first. */
  missed?: MissedNoticeDto[];
  /** Why the intake rules are not in force, when they are not. */
  intakeProblem?: string | null;
  /** The keep-awake setting and whether the machine is held awake. Absent
   *  from older engines. */
  keepAwake?: KeepAwakeDto;
}

/** Keep-awake as the engine reports it. */
export interface KeepAwakeDto {
  /** The setting is on. */
  on: boolean;
  /** There is work, so the hold is wanted. */
  wanted: boolean;
  /** The system holds the machine awake. */
  held: boolean;
  /** Why it could not be held, while it is wanted. */
  problem: string | null;
}

/** An automation a person can start on a Work or PR row. */
export interface StartOptionDto {
  id: string;
  label: string;
}

/** What a person can ask of a run. */
export type RunActionDto =
  | { kind: "rerun"; step: string }
  | { kind: "skip"; step: string }
  | { kind: "send-back"; step: string }
  | { kind: "stop" }
  | { kind: "continue"; gate: string };
