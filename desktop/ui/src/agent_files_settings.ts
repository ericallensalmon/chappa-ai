// Settings ▸ Security ▸ Agent files: the exceptions to the agent files
// trust. Each lets one kind of change to a folder's agent files start agents
// without asking. All are off by default; turning one on asks for the
// security key (over exactly the new value), turning one off asks nothing.
// What the row shows is what counts: a stored "on" without the person's
// signed approval counts as off, and is shown off.

import * as ipc from "./ipc";
import { settingsRow, settingsSection } from "./settings_widgets";

/** One exception: its field, its label and what it lets through. */
export interface AgentFilesException {
  key: keyof ipc.AgentFilesExemptionsDto;
  label: string;
  description: string;
}

export const AGENT_FILES_EXCEPTIONS: readonly AgentFilesException[] = [
  {
    key: "untrackedLocalLists",
    label: "Don't ask about allow/deny edits in untracked local agent settings",
    description:
      "Lets agents start without asking after the allow, deny or ask lists change in a " +
      ".claude/settings.local.json the repository does not track (where an agent records your " +
      "\"always allow\" answers). Everything else in that file still asks. Turning it on needs your security key.",
  },
];

export interface AgentFilesSettingsApi {
  get(): Promise<ipc.AgentFilesExemptionsStateDto>;
  set(exemptions: ipc.AgentFilesExemptionsDto): Promise<ipc.AgentFilesExemptionsStateDto>;
}

const tauriApi: AgentFilesSettingsApi = { get: ipc.agentFilesExemptions, set: ipc.setAgentFilesExemptions };

export class AgentFilesSettings {
  readonly element: HTMLDivElement;
  private readonly api: AgentFilesSettingsApi;
  private readonly boxes = new Map<keyof ipc.AgentFilesExemptionsDto, HTMLInputElement>();
  private effective: ipc.AgentFilesExemptionsDto = { untrackedLocalLists: false };
  private readonly note: HTMLDivElement;

  constructor(api: AgentFilesSettingsApi = tauriApi) {
    this.api = api;
    const section = settingsSection(
      "AGENT FILES",
      "An agent follows the instruction, settings, command and skill files of the folder it starts in, so every " +
        "change to them asks before the next agent starts there. Each exception below lets one kind of change through " +
        "without asking; all are off unless you turn them on.",
    );
    this.element = section.element;
    this.element.dataset.role = "agentFilesSettings";
    for (const ex of AGENT_FILES_EXCEPTIONS) {
      const box = document.createElement("input");
      box.type = "checkbox";
      box.dataset.exception = ex.key;
      box.checked = false;
      box.addEventListener("change", () => void this.change(ex.key, box.checked));
      this.boxes.set(ex.key, box);
      section.card.appendChild(settingsRow(ex.label, box, ex.description));
    }
    this.note = document.createElement("div");
    this.note.dataset.role = "agentFilesNote";
    this.note.style.cssText = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-notice);line-height:1.45;";
    section.card.appendChild(this.note);
  }

  /** What counts now. */
  get current(): ipc.AgentFilesExemptionsDto {
    return { ...this.effective };
  }

  async refresh(): Promise<void> {
    try {
      this.show(await this.api.get());
    } catch {
      // Outside Tauri there is nothing to read; every exception shows off.
      this.show(null);
    }
  }

  private show(state: ipc.AgentFilesExemptionsStateDto | null): void {
    this.effective = state ? { ...state.effective } : { untrackedLocalLists: false };
    for (const [key, box] of this.boxes) box.checked = this.effective[key];
    const unapproved = state ? AGENT_FILES_EXCEPTIONS.filter((ex) => state.stored[ex.key] && !state.effective[ex.key]) : [];
    this.note.textContent = unapproved.length
      ? "An exception stored without your security key's approval counts as off."
      : "";
  }

  private async change(key: keyof ipc.AgentFilesExemptionsDto, on: boolean): Promise<void> {
    const next = { ...this.effective, [key]: on };
    try {
      this.show(await this.api.set(next));
    } catch {
      // Cancelled or refused: show what counts.
      await this.refresh();
    }
  }
}
