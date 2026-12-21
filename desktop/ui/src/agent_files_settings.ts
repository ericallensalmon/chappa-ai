// Settings ▸ Security ▸ Agent files: the exceptions to the agent files
// trust. Each lets one kind of change to a folder's agent files start agents
// without asking. All are off by default; turning one on asks for the
// security key (over exactly the new value), turning one off asks nothing.
// What the row shows is what counts: a stored "on" without the person's
// signed approval counts as off, and is shown off.
//
// The same section holds the check's time limit: how long the app looks
// through a start folder's repository for instruction files before it
// refuses the folder. Any limit but the built-in one needs the security key.

import * as ipc from "./ipc";
import type { HelpText } from "./field_help";
import { INPUT_CSS, rowNote, settingsRow, settingsSection } from "./settings_widgets";

/** One exception: its field, its label and what it lets through. */
export interface AgentFilesException {
  key: keyof ipc.AgentFilesExemptionsDto;
  label: string;
  help: HelpText;
}

export const AGENT_FILES_EXCEPTIONS: readonly AgentFilesException[] = [
  {
    key: "untrackedLocalLists",
    label: "Don't ask about allow/deny edits in untracked local agent settings",
    help: {
      line: "Agents then start without asking after those lists change. Needs your security key.",
      details:
        "Covers the allow, deny and ask lists in a .claude/settings.local.json the repository does not track " +
        "(where an agent records your \"always allow\" answers). Everything else in that file still asks.",
    },
  },
  {
    key: "plainGitConfig",
    label: "Don't ask again for ordinary git config changes",
    help: {
      line: "Agents then start without asking after a new remote or a tracked branch. Needs your security key.",
      details:
        "Leaves a repository's git config out while every setting in it only describes the repository: its remotes " +
        "on https, http or ssh servers, its branches, your name and email. A program that can write there could then " +
        "point a remote at another server without you being asked. Git hooks, settings that run a command, includes, " +
        "redirects, and any setting the app does not know still ask.",
    },
  },
];

const ALL_OFF: ipc.AgentFilesExemptionsDto = { untrackedLocalLists: false, plainGitConfig: false };

export interface AgentFilesSettingsApi {
  get(): Promise<ipc.AgentFilesExemptionsStateDto>;
  set(exemptions: ipc.AgentFilesExemptionsDto): Promise<ipc.AgentFilesExemptionsStateDto>;
}

const tauriApi: AgentFilesSettingsApi = { get: ipc.agentFilesExemptions, set: ipc.setAgentFilesExemptions };

export interface AgentFilesWalkApi {
  get(): Promise<ipc.AgentFilesWalkStateDto>;
  set(settings: ipc.AgentFilesWalkSettingsDto): Promise<ipc.AgentFilesWalkStateDto>;
}

const tauriWalkApi: AgentFilesWalkApi = { get: ipc.agentFilesWalkSettings, set: ipc.setAgentFilesWalkSettings };

/** The built-in time limit, when the backend cannot be asked. */
export const DEFAULT_WALK_SECS = 30;

export class AgentFilesSettings {
  readonly element: HTMLDivElement;
  private readonly api: AgentFilesSettingsApi;
  private readonly boxes = new Map<keyof ipc.AgentFilesExemptionsDto, HTMLInputElement>();
  private effective: ipc.AgentFilesExemptionsDto = { ...ALL_OFF };
  private readonly note: HTMLDivElement;
  private readonly walkApi: AgentFilesWalkApi;
  private readonly limit: HTMLInputElement;
  private readonly limitNote: HTMLDivElement;
  private walkState: ipc.AgentFilesWalkStateDto | null = null;

  constructor(api: AgentFilesSettingsApi = tauriApi, walkApi: AgentFilesWalkApi = tauriWalkApi) {
    this.api = api;
    this.walkApi = walkApi;
    const section = settingsSection(
      "AGENT FILES",
      {
        line: "A change to a folder's agent files asks you before the next agent starts there.",
        details:
          "An agent follows the instruction, settings, command and skill files of the folder it starts in. Each " +
          "exception below lets one kind of change through without asking; all are off unless you turn them on.",
      },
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
      section.card.appendChild(settingsRow(ex.label, box, ex.help));
    }
    this.note = rowNote();
    this.note.dataset.role = "agentFilesNote";
    this.note.style.color = "var(--ui-notice)";
    section.card.lastElementChild?.appendChild(this.note);
    this.limit = document.createElement("input");
    this.limit.type = "number";
    this.limit.min = "5";
    this.limit.max = "600";
    this.limit.step = "1";
    this.limit.dataset.field = "walkBudgetSecs";
    this.limit.style.cssText = `${INPUT_CSS}width:90px;`;
    this.limit.value = String(DEFAULT_WALK_SECS);
    this.limit.addEventListener("change", () => void this.changeLimit());
    const limitRow = settingsRow("Time limit for the instruction file check (seconds)", this.limit, {
      line: "A folder whose check takes longer is refused. Changing it needs your security key.",
      details:
        "Before an agent starts, the app looks through the whole repository (dependencies and build output " +
        "included) for instruction files. A folder whose check takes longer is never trusted in part. Going back " +
        "to the built-in limit needs no key.",
    });
    this.limitNote = rowNote();
    this.limitNote.dataset.role = "agentFilesWalkNote";
    this.limitNote.style.color = "var(--ui-notice)";
    limitRow.appendChild(this.limitNote);
    section.card.appendChild(limitRow);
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
    try {
      this.showLimit(await this.walkApi.get());
    } catch {
      this.showLimit(null);
    }
  }

  /** The limit that counts: a stored one without the key's approval shows
   *  the built-in one, and says so. */
  private showLimit(state: ipc.AgentFilesWalkStateDto | null | undefined): void {
    this.walkState = state ?? null;
    const fallback = state?.defaultSecs ?? DEFAULT_WALK_SECS;
    this.limit.value = String(state?.effective.budgetSecs ?? fallback);
    const unapproved = !!state && state.stored.budgetSecs !== null && state.stored.budgetSecs !== state.effective.budgetSecs;
    this.limitNote.textContent = unapproved
      ? "A time limit stored without your security key's approval counts as the built-in one."
      : "";
  }

  private async changeLimit(): Promise<void> {
    const secs = Math.round(Number(this.limit.value));
    const fallback = this.walkState?.defaultSecs ?? DEFAULT_WALK_SECS;
    const next = { budgetSecs: !Number.isFinite(secs) || secs === fallback ? null : secs };
    try {
      this.showLimit(await this.walkApi.set(next));
    } catch {
      await this.refresh();
    }
  }

  private show(state: ipc.AgentFilesExemptionsStateDto | null): void {
    this.effective = state ? { ...state.effective } : { ...ALL_OFF };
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
