// The Workspace tab of the settings pane: the shared workspace file and the
// workspace commands.
//
// One file per app profile, chosen here (Choose / Change / Unlink), named
// chappa.workspace.yml so the folder's chappa.yml stays free for a project.
// It has the shape of a project's chappa.yml limited to name, processes and
// secretScan; its stacks live in the chappa.stack.yml beside it (a file still
// named chappa.yml may hold them itself, and is offered a one-click rename).
// Its commands start at launch once its content is trusted, its sources are
// connected by the app, and its stacks serve every project that has none of
// its own. Trust works as a project's: the prompt lists exactly what the file
// runs, the person's key approves it, and any change of the file (or the
// setting pointing at another file) asks again.
//
// The file's commands are listed read-only: they are edited in the file, or
// from their row in the sidebar's Workspace group (written back to the file
// as it is on disk). The app-only commands keep their own group.
//
// A file that is not loaded is shown as an error block (see file_problems):
// what it means, what is wrong and how to fix it, with Open file.

import { problemBlock } from "./file_problems";
import type {
  FileProblemDto,
  TrustPromptData,
  WorkspaceCommandDto,
  WorkspaceFileStatusDto,
  WorkspaceTrustDto,
} from "./ipc";
import { SMALL_BTN_CSS, helpNote, hint, settingsBlock, settingsRow, settingsSection } from "./settings_widgets";

/** What the app lends the section. Every call is the app's own flow. */
export interface WorkspaceSettingsApi {
  status(): Promise<WorkspaceFileStatusDto>;
  rows(): Promise<WorkspaceCommandDto[]>;
  /** The native file picker; null when cancelled. */
  pick(): Promise<string | null>;
  link(path: string): Promise<WorkspaceFileStatusDto>;
  unlink(): Promise<void>;
  trust(hash: string): Promise<WorkspaceTrustDto>;
  /** The trust prompt (the list of what the file runs) for the content
   *  `hash` names; true = trust. */
  confirmTrust(prompt: TrustPromptData | null, hash: string): Promise<boolean>;
  /** The unlink confirm; true = unlink. */
  confirmUnlink(path: string): Promise<boolean>;
  /** Move a file still named chappa.yml to chappa.workspace.yml. */
  rename(): Promise<WorkspaceFileStatusDto>;
  /** The rename confirm; true = rename. */
  confirmRename(path: string): Promise<boolean>;
  /** After a link, unlink or trust: the app re-reads its rows and starts what
   *  a trust answer names. */
  changed(start: string[]): Promise<void>;
  /** Open a file that is not loaded at its line; absent: no button. */
  openFile?(problem: FileProblemDto): void;
}

/** The problem of a status that does not load: the described one, or the
 *  bare reason when the app sent only that. No status (no workspace state
 *  answered) has none. */
export function statusProblem(s: WorkspaceFileStatusDto | null | undefined): FileProblemDto | null {
  if (!s) return null;
  if (s.problem) return s.problem;
  if (!s.error) return null;
  return {
    kind: "workspace",
    file: s.path ?? s.setting ?? "",
    message: s.error,
    hint: null,
    key: null,
    line: null,
    contentHash: null,
  };
}

/** The line about the file's gitleaks config, when it names one. */
export function scanConfigLine(s: WorkspaceFileStatusDto): string | null {
  const c = s.scanConfig;
  if (!c) return null;
  const head = `secretScan.config: ${c.rel}`;
  if (c.state === "used") {
    return `${head}, used by the stack runner this file starts (the worktrees of its stacks), on top of the built-in rules and the Settings config.`;
  }
  if (c.state === "not-trusted") return `${head}, not used until you trust the file.`;
  return `${head}, not used: ${c.reason ?? "it cannot be read"}.`;
}

/** The workspace file's own name. */
export const WORKSPACE_FILE_NAME = "chappa.workspace.yml";

/** The start of the refusal to add a project whose chappa.yml is the linked
 *  workspace file (the app's own wording). */
export const WORKSPACE_FILE_CLASH = "this folder's chappa.yml is the linked workspace file";

/** Whether an add-project failure is that clash, which the rename resolves. */
export function isWorkspaceFileClash(err: unknown): boolean {
  const text = err instanceof Error ? err.message : String(err);
  return text.includes(WORKSPACE_FILE_CLASH);
}

/** What the rename does, for its confirm and its offer. */
export function renameText(path: string): string {
  return (
    `Rename the workspace file ${path} to ${WORKSPACE_FILE_NAME}?\n\n` +
    `Its commands move to ${WORKSPACE_FILE_NAME} and its stacks to chappa.stack.yml beside it, the setting ` +
    `follows, and chappa.yml is removed so the folder can be a project. The new file is not trusted yet: ` +
    `nothing in it starts until you review and trust it.`
  );
}

/** The one-line state of the linked file. */
export function fileStateLine(s: WorkspaceFileStatusDto): string {
  if (!s.path) return s.error ? "Not loaded." : "No workspace file is linked.";
  if (s.error) return "Not loaded.";
  if (s.trusted) return "Trusted: its auto-start commands start at launch and its sources are connected.";
  return "Not trusted: nothing in it starts, its sources are not connected and its stacks are read-only until you review and trust it.";
}

export class WorkspaceSection {
  readonly element: HTMLDivElement;
  private readonly api: WorkspaceSettingsApi;
  private readonly fileCard: HTMLDivElement;
  private readonly fileCmdsCard: HTMLDivElement;
  private readonly appCmdsCard: HTMLDivElement;
  private note: HTMLDivElement;

  constructor(api: WorkspaceSettingsApi) {
    this.api = api;
    this.element = document.createElement("div");
    this.element.className = "chappa-workspace-section";
    const file = settingsSection(
      "Workspace file",
      {
        line: "A file of commands that belong to no project; its auto-start ones run at launch.",
        details:
          "It is shaped like chappa.yml (name, processes, secretScan). Its commands' sources feed the views, and " +
          "its stacks (in the chappa.stack.yml beside it) serve every project without stacks of its own. Paths in " +
          "it are relative to its folder and must stay inside it.\n\n" +
          `Name a new one ${WORKSPACE_FILE_NAME}: the folder's chappa.yml stays free for a project.`,
      },
    );
    const fileCmds = settingsSection(
      "From the workspace file",
      {
        line: "Edit these in the file, or from the command's row in the sidebar.",
        details: "An edit in the sidebar is saved back into the file as it is on disk.",
      },
    );
    const appCmds = settingsSection("App-only commands", "Kept by this app alone; add and edit them in the sidebar.");
    this.fileCard = file.card;
    this.fileCmdsCard = fileCmds.card;
    this.appCmdsCard = appCmds.card;
    this.note = hint("");
    this.element.append(file.element, fileCmds.element, appCmds.element);
    void this.refresh();
  }

  /** Re-read the status and the rows and rebuild. */
  async refresh(): Promise<void> {
    let status: WorkspaceFileStatusDto;
    let rows: WorkspaceCommandDto[];
    try {
      [status, rows] = await Promise.all([this.api.status(), this.api.rows()]);
    } catch (e) {
      this.fileCard.textContent = "";
      this.fileCard.appendChild(settingsBlock(hint(e instanceof Error ? e.message : String(e))));
      return;
    }
    this.renderFile(status);
    this.renderRows(this.fileCmdsCard, rows.filter((r) => r.group === "file"), "The workspace file defines no commands.");
    this.renderRows(this.appCmdsCard, rows.filter((r) => r.group !== "file"), "No app-only commands.");
  }

  dispose(): void {
    this.element.remove();
  }

  private button(label: string, action: string, run: () => Promise<void>): HTMLButtonElement {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = label;
    b.style.cssText = SMALL_BTN_CSS;
    b.dataset.action = action;
    b.addEventListener("click", () => {
      this.note.textContent = "";
      void run().catch((e: unknown) => {
        this.note.textContent = e instanceof Error ? e.message : String(e);
      });
    });
    return b;
  }

  private renderFile(s: WorkspaceFileStatusDto): void {
    this.fileCard.textContent = "";
    const where = document.createElement("span");
    where.dataset.role = "workspacePath";
    where.textContent = s.path ?? s.setting ?? "None";
    where.title = s.path ?? s.setting ?? "";
    where.style.cssText = "min-width:0;overflow-wrap:anywhere;";
    const buttons = document.createElement("div");
    buttons.style.cssText = "display:flex;gap:6px;flex-wrap:wrap;";
    buttons.appendChild(
      this.button(s.path || s.setting ? "Change…" : "Choose…", "chooseWorkspaceFile", () => this.choose()),
    );
    if (s.path || s.setting) buttons.appendChild(this.button("Unlink…", "unlinkWorkspaceFile", () => this.unlink(s)));
    if (s.path && !s.trusted && s.trustHash) {
      buttons.appendChild(this.button("Review and trust…", "trustWorkspaceFile", () => this.review(s)));
    }
    if (s.path && s.renameOffer) {
      buttons.appendChild(
        this.button(`Rename to ${WORKSPACE_FILE_NAME}…`, "renameWorkspaceFile", () => this.rename(s)),
      );
    }
    const state = hint(fileStateLine(s));
    state.dataset.role = "workspaceState";
    const problem = statusProblem(s);
    const open = this.api.openFile?.bind(this.api);
    this.fileCard.append(
      settingsRow(s.name ? `File (${s.name})` : "File", where),
      problem
        ? settingsBlock(problemBlock(problem, open ? { open } : {}), buttons, this.note)
        : settingsBlock(state, buttons, this.note),
    );
    const scan = scanConfigLine(s);
    if (scan) {
      const line = hint(scan);
      line.dataset.role = "workspaceScanConfig";
      this.fileCard.appendChild(settingsBlock(line));
    }
    if (s.path && s.renameOffer) {
      const offer = hint(
        `This file is named chappa.yml, which keeps its folder from being a project. Rename it to ` +
          `${WORKSPACE_FILE_NAME} (its stacks move to chappa.stack.yml beside it) to free the name.`,
      );
      offer.dataset.role = "workspaceRenameOffer";
      this.fileCard.appendChild(settingsBlock(offer));
    }
    if (s.clashes.length > 0) {
      this.fileCard.appendChild(
        settingsBlock(
          hint(
            `Not run: ${s.clashes.join(", ")} (an app-only command has the same name; rename one of them).`,
          ),
        ),
      );
    }
    this.fileCard.appendChild(
      settingsBlock(
        helpNote("What trust covers", {
          line: "The file and what it runs: after any change nothing starts until you review it again.",
          details:
            "Trust covers the file, the stack definitions it serves, the gitleaks config it names and the bytes of " +
            "the scripts its auto-start commands run inside its folder: any of them changed after you trusted the " +
            "file starts nothing until you review it again.",
        }),
      ),
    );
  }

  private renderRows(card: HTMLDivElement, rows: WorkspaceCommandDto[], empty: string): void {
    card.textContent = "";
    if (rows.length === 0) {
      card.appendChild(settingsBlock(hint(empty)));
      return;
    }
    for (const r of rows) {
      const flags = [
        r.autoStart ? "auto-start" : null,
        r.source ? "source" : null,
        r.status,
        r.problem ? `cannot run: ${r.problem}` : null,
      ].filter((f): f is string => f !== null);
      const line = document.createElement("span");
      line.textContent = `${r.command}  ·  ${flags.join(" · ")}`;
      line.title = r.workingDir ? `in ${r.workingDir}` : "";
      // One width for every row, so the commands start at the same place.
      line.style.cssText = "width:340px;max-width:100%;overflow-wrap:anywhere;";
      const row = settingsRow(r.name, line);
      row.dataset.command = r.name;
      card.appendChild(row);
    }
  }

  private async choose(): Promise<void> {
    const path = await this.api.pick();
    if (!path) return;
    // The app asks for trust as the link's change arrives; until then the
    // file's Review button asks the same.
    await this.api.link(path);
    await this.api.changed([]);
    await this.refresh();
  }

  private async unlink(s: WorkspaceFileStatusDto): Promise<void> {
    if (!(await this.api.confirmUnlink(s.path ?? s.setting ?? ""))) return;
    await this.api.unlink();
    await this.api.changed([]);
    await this.refresh();
  }

  private async rename(s: WorkspaceFileStatusDto): Promise<void> {
    if (!(await this.api.confirmRename(s.path ?? ""))) return;
    // The app asks for trust as the change arrives; until then the file's
    // Review button asks the same.
    await this.api.rename();
    await this.api.changed([]);
    await this.refresh();
  }

  private async review(s: WorkspaceFileStatusDto): Promise<void> {
    if (!s.trustHash) return;
    if (!(await this.api.confirmTrust(s.prompt, s.trustHash))) return;
    const answer = await this.api.trust(s.trustHash);
    await this.api.changed(answer.start);
    await this.refresh();
  }
}
