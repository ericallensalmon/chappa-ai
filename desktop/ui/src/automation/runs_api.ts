// The Automation tab's seam to the engine: read the runs, ask for an action
// on one, flip the stop switch, hear about changes. Tests hand in a fake;
// the app's default goes through the Tauri commands.

import * as ipc from "../ipc";
import type { AutomationRunsDto, RunActionDto } from "./runs_types";

export interface AutomationApi {
  runs(): Promise<AutomationRunsDto>;
  /** Ask for `action` on a run, as of the revision the page showed. The
   *  engine judges it (and refuses one asked from an older revision). */
  act(runId: string, revision: number, action: RunActionDto): Promise<void>;
  /** The stop switch: on, no new visit starts and running automation agents
   *  are stopped; off, stopped runs may be resumed one by one. */
  setStopped(stopped: boolean): Promise<void>;
  /** Called whenever any run (or the switch) changed; answers the unlisten. */
  listen(handler: () => void): Promise<() => void>;
}

/** The event the engine emits after any change to a run or the switch. */
export const AUTOMATION_RUNS_EVENT = "automation-runs-changed";

export const tauriAutomationApi: AutomationApi = {
  runs: () => ipc.call<AutomationRunsDto>("automation_runs"),
  act: (runId, revision, action) => ipc.call<void>("automation_run_action", { runId, revision, action }),
  setStopped: (stopped) => ipc.call<void>("automation_set_stopped", { stopped }),
  listen: (handler) => ipc.listenEvent<unknown>(AUTOMATION_RUNS_EVENT, () => handler()),
};

/** Whether a failed read means this build has no automation engine at all
 *  (the command is not registered), as opposed to the engine failing. */
export function engineMissing(error: unknown): boolean {
  const text = error instanceof Error ? error.message : String(error);
  if (/\bnot found\b|\bnot allowed\b|unknown command/i.test(text)) return true;
  return typeof window === "undefined" || !ipc.inTauri();
}
