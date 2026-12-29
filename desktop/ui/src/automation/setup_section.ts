// Settings ▸ Agents ▸ Automation roles and templates.
//
// Roles: each role an automation names (planner, worker, reviewer, ...) is
// mapped to one agent tool here, once, for every automation that names it.
// An automation whose role is not mapped cannot be approved, so it starts
// nothing.
//
// Templates: the automations shipped with the app and those a trusted
// project offers. Use copies one into the person's store, where it is new
// and inert until approved with the security key on its approval page. A
// copy whose template has a new version offers it for review; the review
// opens the approval page, and nothing changes until the key approves it.
//
// Text from a template (a project's file) is shown as text with invisible
// characters made visible.

import * as ipc from "../ipc";
import type { ApprovalTarget } from "./approval";
import { visibleText } from "../visible";
import { INPUT_CSS, SELECT_CSS, SMALL_BTN_CSS, hint, settingsRow, settingsSection } from "../settings_widgets";

/** The app's commands; tests pass a fake. */
export interface AutomationSetupApi {
  setup(): Promise<ipc.AutomationSetupDto>;
  mapRole(role: string, tool: number | null): Promise<void>;
  use(from: string, template: string, id: string): Promise<void>;
  update(id: string): Promise<string>;
  keep(id: string): Promise<void>;
}

export const tauriAutomationSetup: AutomationSetupApi = {
  setup: ipc.automationSetup,
  mapRole: ipc.automationMapRole,
  use: ipc.automationTemplateUse,
  update: ipc.automationTemplateUpdate,
  keep: ipc.automationTemplateKeep,
};

export interface AutomationSetupOptions {
  /** Absent: the app's commands, only inside the app. */
  api?: AutomationSetupApi;
  /** Opens a stored automation's or a proposal's approval page. Absent: the
   *  section says where to find it instead. */
  openApproval?: (target: ApprovalTarget) => void;
}

const ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

function smallButton(text: string, action: string, onClick: () => void): HTMLButtonElement {
  const b = el("button", SMALL_BTN_CSS, text);
  b.type = "button";
  b.dataset.action = action;
  b.addEventListener("click", onClick);
  return b;
}

const LINE_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);line-height:1.45;";
const ERROR_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-danger);line-height:1.45;";
const BLOCK_CSS = "display:flex;flex-direction:column;gap:4px;padding:8px 0;border-top:1px solid var(--ui-border);";
const ROW_CSS = "display:flex;gap:8px;align-items:center;flex-wrap:wrap;";

export class AutomationSetupSection {
  readonly element: HTMLDivElement;
  private readonly api: AutomationSetupApi | null;
  private readonly opts: AutomationSetupOptions;
  private readonly rolesCard: HTMLDivElement;
  private readonly templatesCard: HTMLDivElement;
  private readonly status: HTMLDivElement;
  private dto: ipc.AutomationSetupDto | null = null;
  private busy = false;
  /** The ids typed for each template's copy, kept across redraws. */
  private readonly typed = new Map<string, string>();

  constructor(opts: AutomationSetupOptions = {}) {
    this.opts = opts;
    this.api = opts.api ?? (ipc.inTauri() ? tauriAutomationSetup : null);
    this.element = el("div", "");
    this.element.className = "chappa-automation-setup";
    const roles = settingsSection("AUTOMATION ROLES", {
      line: "The agent tool each role in an automation runs.",
      details:
        "Set once for every automation that names the role. An automation with a role that is not mapped cannot be approved, and changing a mapping asks you to approve each automation that uses it again.",
    });
    this.rolesCard = roles.card;
    const templates = settingsSection("AUTOMATION TEMPLATES", {
      line: "Automations to start from: shipped with the app, or offered by a trusted project.",
      details:
        "Use copies one into your automations. The copy does nothing until you approve it with your security key. When a template changes, the new version is offered for review and replaces your copy only when you approve it.",
    });
    this.templatesCard = templates.card;
    this.status = el("div", ERROR_CSS);
    this.status.dataset.role = "status";
    this.status.setAttribute("role", "status");
    this.element.append(roles.element, templates.element, this.status);
  }

  /** The pane opened: read the setup. */
  activate(): void {
    void this.load();
  }

  deactivate(): void {}

  dispose(): void {
    this.element.remove();
  }

  /** What is shown now (for tests). */
  get shown(): ipc.AutomationSetupDto | null {
    return this.dto;
  }

  async load(): Promise<void> {
    if (!this.api) return;
    try {
      this.draw(await this.api.setup());
    } catch (err) {
      this.say(String(err));
    }
  }

  private say(text: string): void {
    this.status.textContent = text;
  }

  private async act(run: () => Promise<void>): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    this.say("");
    try {
      await run();
    } catch (err) {
      this.say(String(err));
    } finally {
      this.busy = false;
    }
    await this.load();
  }

  /** Draw `dto`. Exposed for tests; `load` is the usual way. */
  draw(dto: ipc.AutomationSetupDto): void {
    this.dto = dto;
    this.drawRoles(dto);
    this.drawTemplates(dto);
  }

  private drawRoles(dto: ipc.AutomationSetupDto): void {
    const rows: HTMLElement[] = [];
    for (const r of dto.roles) {
      const select = el("select", SELECT_CSS);
      select.dataset.role = "role-tool";
      select.dataset.name = r.role;
      select.setAttribute("aria-label", `Agent tool for the role ${r.role}`);
      const none = el("option", "", "(not mapped)");
      none.value = "";
      select.appendChild(none);
      for (const t of dto.toolChoices) {
        const o = el("option", "", visibleText(t.name));
        o.value = String(t.id);
        select.appendChild(o);
      }
      select.value = r.tool === null || !dto.toolChoices.some((t) => t.id === r.tool) ? "" : String(r.tool);
      select.addEventListener("change", () => {
        const v = select.value === "" ? null : Number(select.value);
        void this.act(() => this.api!.mapRole(r.role, v));
      });
      const parts = [r.about ? visibleText(r.about) : null, r.usedBy.length ? `used by ${r.usedBy.map((x) => visibleText(x)).join(", ")}` : null];
      const line = parts.filter(Boolean).join(" · ");
      const row = settingsRow(visibleText(r.role), select, line ? { line } : undefined);
      row.dataset.roleRow = r.role;
      rows.push(row);
      if (r.problem) {
        const p = el("div", ERROR_CSS, visibleText(r.problem));
        p.dataset.role = "role-problem";
        rows.push(p);
      }
    }
    if (dto.toolChoices.length === 0) rows.push(hint("Add an agent tool above to map roles to it."));
    this.rolesCard.replaceChildren(...rows);
  }

  private drawTemplates(dto: ipc.AutomationSetupDto): void {
    const parts: HTMLElement[] = [];
    for (const t of dto.templates) parts.push(this.template(t));
    for (const h of dto.held) {
      const p = el("div", LINE_CSS, `${visibleText(h.project)}: ${visibleText(h.reason)}`);
      p.dataset.role = "held";
      parts.push(p);
    }
    if (dto.copies.length > 0) {
      parts.push(el("div", `${LINE_CSS}padding-top:8px;font-weight:600;`, "Copied from templates"));
      for (const c of dto.copies) parts.push(this.copy(c));
    }
    this.templatesCard.replaceChildren(...parts);
  }

  private template(t: ipc.AutomationTemplateDto): HTMLElement {
    const key = `${t.from}\u0000${t.id}`;
    const box = el("div", BLOCK_CSS);
    box.dataset.template = t.id;
    box.dataset.from = t.from;
    box.appendChild(el("div", "font-weight:600;", `${visibleText(t.label ?? t.id)} (version ${t.version})`));
    box.appendChild(el("div", LINE_CSS, visibleText(t.fromLabel)));
    if (t.description) box.appendChild(el("div", LINE_CSS, visibleText(t.description)));
    if (t.roles.length) {
      const roles = t.roles.map((r) => (t.unmapped.includes(r) ? `${visibleText(r)} (not mapped)` : visibleText(r)));
      const line = el("div", LINE_CSS, `Roles: ${roles.join(", ")}`);
      line.dataset.role = "template-roles";
      box.appendChild(line);
    }
    if (t.copies.length) box.appendChild(el("div", LINE_CSS, `In use as ${t.copies.map((x) => visibleText(x)).join(", ")}`));
    if (t.problems.length) {
      const p = el("div", ERROR_CSS);
      p.dataset.role = "template-problems";
      p.appendChild(el("div", "", "This template cannot be used:"));
      for (const line of t.problems) p.appendChild(el("div", "", visibleText(line)));
      box.appendChild(p);
      return box;
    }
    const row = el("div", ROW_CSS);
    const id = el("input", `${INPUT_CSS}width:200px;`);
    id.dataset.role = "copy-id";
    id.setAttribute("aria-label", `Id for the copy of ${visibleText(t.label ?? t.id)}`);
    id.value = this.typed.get(key) ?? t.suggestedId;
    id.addEventListener("input", () => this.typed.set(key, id.value));
    const use = smallButton("Use", "use-template", () => {
      const name = id.value.trim();
      if (!ID_PATTERN.test(name)) {
        this.say("An id is letters, digits, - and _, starting with a letter or digit.");
        return;
      }
      void this.act(async () => {
        await this.api!.use(t.from, t.id, name);
        this.typed.delete(key);
        this.say(`Copied as ${name}. It does nothing until you approve it.`);
        if (this.opts.openApproval) this.opts.openApproval({ kind: "stored", id: name });
      });
    });
    row.append(id, use);
    box.appendChild(row);
    return box;
  }

  private copy(c: ipc.AutomationCopyDto): HTMLElement {
    const box = el("div", BLOCK_CSS);
    box.dataset.copy = c.id;
    const latest = c.latest === null ? "the template is no longer offered" : c.update ? `version ${c.latest} is available` : "up to date";
    box.appendChild(
      el("div", "", `${visibleText(c.label ?? c.id)} (${visibleText(c.id)}): from ${visibleText(c.template)}, version ${c.version}; ${latest}`),
    );
    box.appendChild(el("div", LINE_CSS, visibleText(c.fromLabel)));
    if (c.update) {
      const row = el("div", ROW_CSS);
      row.append(
        smallButton("Review the new version", "review-update", () => {
          void this.act(async () => {
            const pid = await this.api!.update(c.id);
            if (this.opts.openApproval) this.opts.openApproval({ kind: "proposal", id: pid });
            else this.say("The new version waits for you in Needs you.");
          });
        }),
        smallButton("Keep mine", "keep-mine", () => void this.act(() => this.api!.keep(c.id))),
      );
      box.appendChild(row);
    }
    return box;
  }
}
