// Shared by the Automation tab's tests: runs as the engine would report
// them, built from a small default with overrides.
import type { AutomationApi } from "./runs_api";
import type { AutomationRunDto, AutomationRunsDto, GateDto, VisitDto } from "./runs_types";

export const NOW = Date.parse("2026-01-15T10:30:00Z");

export const STEPS: AutomationRunDto["steps"] = [
  { id: "intake", label: "Intake", kind: "script" },
  { id: "plan", label: "Plan", kind: "agent" },
  { id: "build", label: "Build", kind: "agent" },
  { id: "review", label: "Review", kind: "agent" },
  { id: "fix", label: "Fix", kind: "agent" },
  { id: "publish", label: "Publish", kind: "script" },
];

export function visit(step: string, n: number, over: Partial<VisitDto> = {}): VisitDto {
  return {
    step,
    visit: n,
    state: "routed",
    startedUtc: "2026-01-15T10:00:00Z",
    endedUtc: "2026-01-15T10:05:00Z",
    values: {},
    result: null,
    routed: null,
    findings: [],
    recordId: null,
    agentTool: null,
    error: null,
    ...over,
  };
}

export function gate(id: string, over: Partial<GateDto> = {}): GateDto {
  return { id, step: "publish", visit: 1, ask: "Publish the draft pull request?", key: false, openedUtc: "2026-01-15T10:20:00Z", ...over };
}

export function run(id: string, over: Partial<AutomationRunDto> = {}): AutomationRunDto {
  return {
    id,
    automationId: "item-to-pr",
    automationLabel: "Work item to pull request",
    revision: 3,
    item: { kind: "work-item", sourceId: "tracker", key: `T-${id}`, title: `Item ${id}`, url: `https://tracker.example/T-${id}` },
    state: "running",
    reason: null,
    steps: STEPS,
    currentStep: "review",
    executor: { kind: "local" },
    startedUtc: "2026-01-15T10:00:00Z",
    updatedUtc: "2026-01-15T10:10:00Z",
    endedUtc: null,
    visits: [visit("intake", 1), visit("plan", 1), visit("build", 1), visit("review", 1), visit("fix", 1), visit("review", 2, { state: "started", endedUtc: null })],
    gates: [],
    ...over,
  };
}

/** A fake engine holding `data`; its calls are recorded. */
export function fakeApi(data: AutomationRunsDto): AutomationApi & { calls: unknown[][]; data: AutomationRunsDto; emit(): void } {
  let handler: (() => void) | null = null;
  const api = {
    calls: [] as unknown[][],
    data,
    runs: async () => api.data,
    act: async (runId: string, revision: number, action: unknown) => {
      api.calls.push(["act", runId, revision, action]);
    },
    setStopped: async (stopped: boolean) => {
      api.calls.push(["setStopped", stopped]);
      api.data = { ...api.data, stopped };
    },
    listen: async (h: () => void) => {
      handler = h;
      return () => {
        handler = null;
      };
    },
    emit: () => handler?.(),
  };
  return api;
}
