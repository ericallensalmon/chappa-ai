// The Workspace tab of the settings pane: the shared workspace file and the
// workspace commands.
//
// One file per app profile, chosen here (Choose / Change / Unlink). It has
// the shape of a project's chappa.yml limited to name, processes and stacks;
// its commands start at launch once its content is trusted, its sources are
// connected by the app, and its stacks serve every project that has none of
// its own. Trust works as a project's: the prompt lists exactly what the file
// runs, the person's key approves it, and any change of the file (or the
// setting pointing at another file) asks again.
//
// The file's commands are listed read-only: they are edited in the file, or
// from their row in the sidebar's Workspace group (written back to the file
// as it is on disk). The app-only commands keep their own group.

import type { TrustPromptData, WorkspaceCommandDto, WorkspaceFileStatusDto, WorkspaceTrustDto } from "./ipc";
import { SMALL_BTN_CSS, hint, settingsBlock, settingsRow, settingsSection } from "./settings_widgets";

/** What the app lends the section. Every call is the app's own flow. */
export interface WorkspaceSettingsApi {
  status(): Promise<WorkspaceFileStatusDto>;
  rows(): Promise<WorkspaceCommandDto[]>;
  /** The native file picker; null when cancelled. */
  pick(): Promise<string | null>;
  link(path: string): Promise<WorkspaceFileStatusDto>;
  unlink(): Promise<void>;
  trust(hash: string): Promise<WorkspaceTrustDto>;
  /** The trust prompt (the list of what the file runs); true = trust. */
  confirmTrust(prompt: TrustPromptData | null): Promise<boolean>;
  /** The unlink confirm; true = unlink. */
  confirmUnlink(path: string): Promise<boolean>;
  /** After a link, unlink or trust: the app re-reads its rows and starts what
   *  a trust answer names. */
  changed(start: string[]): Promise<void>;
}

/** The one-line state of the linked file. */
export function fileStateLine(s: WorkspaceFileStatusDto): string {
  if (!s.path) return s.error ? `Not loaded: ${s.error}` : "No workspace file is linked.";
  if (s.error) return `Not loaded: ${s.error}`;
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
      "A file shaped like chappa.yml (name, processes, stacks) whose commands belong to no project: they start " +
        "at launch, their sources feed the views, and its stacks serve every project without stacks of its own. " +
        "Paths in it are relative to its folder and must stay inside it.",
    );
    const fileCmds = settingsSection(
      "From the workspace file",
      "Edited in the file, or from the command's row in the sidebar (saved back into the file as it is on disk).",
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
    const buttons = document.createElement("div");
    buttons.style.cssText = "display:flex;gap:6px;flex-wrap:wrap;";
    buttons.appendChild(
      this.button(s.path || s.setting ? "Change…" : "Choose…", "chooseWorkspaceFile", () => this.choose()),
    );
    if (s.path || s.setting) buttons.appendChild(this.button("Unlink…", "unlinkWorkspaceFile", () => this.unlink(s)));
    if (s.path && !s.trusted && s.trustHash) {
      buttons.appendChild(this.button("Review and trust…", "trustWorkspaceFile", () => this.review(s)));
    }
    const state = hint(fileStateLine(s));
    state.dataset.role = "workspaceState";
    this.fileCard.append(
      settingsRow(s.name ? `File (${s.name})` : "File", where),
      settingsBlock(state, buttons, this.note),
    );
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
        hint(
          "Trust covers the file, the stack definitions it serves and the bytes of the scripts its auto-start " +
            "commands run inside its folder: a script changed after you trusted the file starts nothing until you " +
            "review it again.",
        ),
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

  private async review(s: WorkspaceFileStatusDto): Promise<void> {
    if (!s.trustHash) return;
    if (!(await this.api.confirmTrust(s.prompt))) return;
    const answer = await this.api.trust(s.trustHash);
    await this.api.changed(answer.start);
    await this.refresh();
  }
}
