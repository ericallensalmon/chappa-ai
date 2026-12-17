// The agent files check while it runs: before an agent starts, the app looks
// through the start folder's repository for instruction files, and in a
// large folder that takes a while. A check that runs longer than a moment
// shows here as "Checking agent files… N entries" with Cancel. Cancel stops
// that folder's check: the start waiting on it is refused, nothing is
// trusted, and nothing starts.

import * as ipc from "./ipc";
import { visibleText } from "./visible";

const BOX_CSS =
  "position:fixed;right:16px;bottom:16px;z-index:60;display:flex;flex-direction:column;gap:6px;max-width:420px;";
const ROW_CSS =
  "display:flex;align-items:center;gap:10px;padding:8px 10px;border-radius:6px;" +
  "background:var(--ui-bg-menu);color:var(--ui-text);border:1px solid var(--ui-border);box-shadow:0 4px 16px var(--ui-shadow);" +
  "font:var(--ui-size-small) var(--ui-font-sans);";

/** The count as the row shows it. */
export function walkProgressText(folder: string, entries: number): string {
  return `Checking agent files in ${visibleText(folder)}… ${entries.toLocaleString("en-US")} entries`;
}

export class AgentFilesProgress {
  readonly element: HTMLDivElement;
  private readonly rows = new Map<string, { row: HTMLDivElement; text: HTMLSpanElement }>();
  private readonly cancel: (folder: string) => Promise<unknown>;

  constructor(cancel: (folder: string) => Promise<unknown> = ipc.agentFilesCancelWalk) {
    this.cancel = cancel;
    this.element = document.createElement("div");
    this.element.className = "chappa-agent-files-progress";
    this.element.style.cssText = BOX_CSS;
  }

  /** One report from the backend: a running check shows (or updates) its
   *  row; a finished one goes. */
  update(ev: ipc.AgentFilesWalkEventDto): void {
    if (ev.phase === "finished") {
      this.rows.get(ev.folder)?.row.remove();
      this.rows.delete(ev.folder);
      return;
    }
    if (ev.phase !== "running") return;
    let shown = this.rows.get(ev.folder);
    if (!shown) {
      const row = document.createElement("div");
      row.style.cssText = ROW_CSS;
      row.dataset.role = "agentFilesProgress";
      const text = document.createElement("span");
      text.style.cssText = "flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;";
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = "Cancel";
      button.dataset.action = "cancelAgentFilesCheck";
      button.title = "Stop the check: the agent does not start, and nothing is trusted";
      const folder = ev.folder;
      button.addEventListener("click", () => {
        button.disabled = true;
        void this.cancel(folder).catch(() => {});
      });
      row.append(text, button);
      this.element.appendChild(row);
      shown = { row, text };
      this.rows.set(ev.folder, shown);
    }
    shown.text.textContent = walkProgressText(ev.folder, ev.entries);
    shown.text.title = ev.folder;
  }
}
