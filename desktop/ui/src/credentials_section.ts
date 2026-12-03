// Settings ▸ Credentials: the credential broker's services, the person's own
// overrides, the unknown-call option and the audit log.
//
// - Tokens are write-only. The field takes a token and hands it to the
//   broker (which keeps it in the OS keychain); nothing ever reads one back,
//   so the tab says only "set" or "not set" and the field is emptied as soon
//   as the token is sent.
// - "Log in" asks the broker to open the service's CLI login in a terminal
//   pane, with the broker's own login profile.
// - A personal service, like every "always allow", allows more than the
//   project's shared policy: adding one shows the warning first, and asks for
//   the key unless an administrator turned the gate off on this machine.
// - Every override is listed with when and from which ask it was made and is
//   revoked with one click; one that allows more stays marked "allowed by
//   your override" for as long as it exists, here and in the audit log.
//
// Everything the broker sends is drawn as text.

import { realBrokerApi, type BrokerApi } from "./broker_api";
import { confirmDialog } from "./dialog";
import type * as ipc from "./ipc";
import { secureStatusCss } from "./security_palette";
import {
  CHECKBOX_CSS,
  INPUT_CSS,
  SELECT_CSS,
  SMALL_BTN_CSS,
  hint,
  settingsBlock,
  settingsRow,
  settingsSection,
} from "./settings_widgets";
import { visibleText } from "./visible";

/** The permanent mark of an override that allows more than the shared
 *  policy. */
export const OVERRIDE_MARK = "allowed by your override";

/** The warning before a personal service is added. */
export const SERVICE_WARNING =
  "A personal service lets agents reach one more place, beyond what the project's shared policy allows. " +
  "Its calls still follow the rules you add for it; calls without a rule are refused.";

/** How far back the audit log looks, by choice. */
export const AUDIT_PERIODS: ReadonlyArray<{ value: string; label: string; secs: number | null }> = [
  { value: "hour", label: "Last hour", secs: 3600 },
  { value: "day", label: "Last 24 hours", secs: 86_400 },
  { value: "week", label: "Last 7 days", secs: 7 * 86_400 },
  { value: "all", label: "Everything kept", secs: null },
];

export const AUDIT_LIMIT = 200;

/** The audit log's layer column, in words. */
export const AUDIT_LAYER_TEXT: Record<ipc.BrokerAuditEntryDto["layer"], string> = {
  builtin: "built-in",
  baseline: "shared policy",
  override: "your override",
  unknown: "not in policy",
  "one-time": "one-time approval",
};

/** Whether an audit entry ran because of a loosening override. Pure. */
export function allowedByOverride(e: ipc.BrokerAuditEntryDto): boolean {
  return e.layer === "override" && !/deny|denied|refus|block/i.test(e.outcome);
}

/** A token's state, in words. Pure. */
export function tokenText(set: boolean): string {
  return set ? "Token: set" : "Token: not set";
}

/** A CLI login's state, in words. Pure. */
export function loginText(loggedIn: boolean | null): string {
  return loggedIn === null ? "Login: unknown" : loggedIn ? "Login: logged in" : "Login: not logged in";
}

/** Why a personal service cannot be added as typed, or null. Pure. The
 *  broker checks again; this only says it sooner. */
export function serviceProblem(def: ipc.BrokerServiceDef, existing: readonly string[]): string | null {
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(def.name)) {
    return "Name: letters, digits, dot, dash or underscore, starting with a letter or digit.";
  }
  if (existing.includes(def.name)) return `A service named ${def.name} already exists.`;
  if (!def.http && !def.cli) return "Give a base URL, a command-line program, or both.";
  if (def.http) {
    let url: URL;
    try {
      url = new URL(def.http.base);
    } catch {
      return "The base URL is not a URL.";
    }
    const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
    if (url.protocol !== "https:" && !(url.protocol === "http:" && loopback)) {
      return "The base URL must use https (plain http only for this computer).";
    }
    if (url.username || url.password) return "The base URL must not carry a user name or password.";
  }
  if (def.cli && !/^[^\s/\\]+$/.test(def.cli.program)) return "The program is one name, without a path or spaces.";
  return null;
}

export interface CredentialsSectionOptions {
  api?: BrokerApi;
  /** Confirms the loosening warning. Defaults to the security dialog. */
  confirm?: (message: string, okLabel: string) => Promise<boolean>;
  /** The clock for the audit period (ms). */
  now?: () => number;
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

function smallButton(label: string, action: string): HTMLButtonElement {
  const b = el("button", SMALL_BTN_CSS, label);
  b.type = "button";
  b.dataset.action = action;
  return b;
}

const LINE_CSS = "display:flex;align-items:center;flex-wrap:wrap;gap:6px 10px;padding:4px 0;";
const NAME_CSS = "font:600 var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);";
const TEXT_CSS = "font:var(--ui-size-small) var(--ui-font-mono);color:var(--ui-text-muted);word-break:break-all;";
const NOTE_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-warn);";
const AUDIT_ROW_CSS =
  "display:grid;grid-template-columns:150px 1fr;gap:2px 10px;padding:6px 0;border-top:1px solid var(--ui-border-subtle);" +
  "font:var(--ui-size-small) var(--ui-font-mono);color:var(--ui-text);word-break:break-all;";

export class CredentialsSection {
  readonly element: HTMLDivElement;
  private readonly api: BrokerApi;
  private readonly confirm: (message: string, okLabel: string) => Promise<boolean>;
  private readonly now: () => number;
  private readonly services: HTMLDivElement;
  private readonly overrides: HTMLDivElement;
  private readonly unknownToggle: HTMLInputElement;
  private readonly addName: HTMLInputElement;
  private readonly addBase: HTMLInputElement;
  private readonly addProgram: HTMLInputElement;
  private readonly addLogin: HTMLInputElement;
  private readonly addNote: HTMLDivElement;
  private readonly auditService: HTMLSelectElement;
  private readonly auditPeriod: HTMLSelectElement;
  private readonly auditList: HTMLDivElement;
  private readonly status: HTMLDivElement;
  private state: ipc.BrokerStateDto | null = null;
  private active = false;

  constructor(opts: CredentialsSectionOptions = {}) {
    this.api = opts.api ?? realBrokerApi;
    this.confirm = opts.confirm ?? ((message, okLabel) => confirmDialog(message, { okLabel, safeDefault: true }));
    this.now = opts.now ?? Date.now;
    this.element = el("div", "");
    this.element.className = "chappa-credentials-section";
    this.status = el("div", secureStatusCss("plain"));
    this.status.dataset.role = "brokerStatus";

    // --- services ---------------------------------------------------------
    const services = settingsSection(
      "SERVICES",
      "Agents and scripts reach these only through the broker, which holds the credentials. Tokens go to the " +
        "system keychain and are never shown again; a command-line login lives in the broker's own profile.",
    );
    this.services = el("div", "");
    this.services.dataset.role = "brokerServices";
    services.card.appendChild(settingsBlock(this.status, this.services));

    this.addName = this.input("Name", "brokerAddName");
    this.addBase = this.input("https://… (base URL)", "brokerAddBase");
    this.addProgram = this.input("program", "brokerAddProgram");
    this.addLogin = this.input("login command (e.g. program login)", "brokerAddLogin");
    this.addNote = el("div", NOTE_CSS);
    this.addNote.dataset.role = "brokerAddNote";
    const add = smallButton("Add service…", "brokerAddService");
    add.addEventListener("click", () => void this.addService());
    const addLine = el("div", LINE_CSS);
    addLine.append(this.addName, this.addBase, this.addProgram, this.addLogin, add);
    services.card.appendChild(
      settingsBlock(hint("Add a personal service (only on this computer):"), addLine, this.addNote),
    );

    // --- overrides --------------------------------------------------------
    const overrides = settingsSection(
      "YOUR OVERRIDES",
      "Your own rules on top of the project's shared policy, from \"Always allow\" and \"Always deny\". " +
        "Revoking one takes effect at once.",
    );
    this.overrides = el("div", "");
    this.overrides.dataset.role = "brokerOverrides";
    overrides.card.appendChild(settingsBlock(this.overrides));

    // --- unknown calls ----------------------------------------------------
    const unknown = settingsSection("CALLS NOT IN THE POLICY");
    this.unknownToggle = document.createElement("input");
    this.unknownToggle.type = "checkbox";
    this.unknownToggle.style.cssText = CHECKBOX_CSS;
    this.unknownToggle.dataset.setting = "brokerOneTimeUnknown";
    this.unknownToggle.addEventListener("change", () => {
      const value = this.unknownToggle.checked;
      this.api.setOption("oneTimeUnknown", value).then(
        () => this.refresh(),
        () => this.refresh(),
      );
    });
    unknown.card.appendChild(
      settingsRow(
        "Ask me about calls the policy does not know",
        this.unknownToggle,
        "Off: such calls are refused. On: each one waits for your approval, with a description marked as a guess " +
          "and the exact call shown.",
      ),
    );

    // --- audit log --------------------------------------------------------
    const audit = settingsSection("AUDIT LOG", "Every call through the broker: who asked, what ran, and why it was allowed.");
    this.auditService = el("select", SELECT_CSS);
    this.auditService.dataset.role = "brokerAuditService";
    this.auditPeriod = el("select", SELECT_CSS);
    this.auditPeriod.dataset.role = "brokerAuditPeriod";
    for (const p of AUDIT_PERIODS) {
      const o = document.createElement("option");
      o.value = p.value;
      o.textContent = p.label;
      this.auditPeriod.appendChild(o);
    }
    this.auditPeriod.value = "day";
    this.auditService.addEventListener("change", () => void this.loadAudit());
    this.auditPeriod.addEventListener("change", () => void this.loadAudit());
    const reload = smallButton("Refresh", "brokerAuditRefresh");
    reload.addEventListener("click", () => void this.loadAudit());
    const filters = el("div", LINE_CSS);
    filters.append(this.auditService, this.auditPeriod, reload);
    this.auditList = el("div", "");
    this.auditList.dataset.role = "brokerAudit";
    audit.card.appendChild(settingsBlock(filters, this.auditList));

    this.element.append(services.element, overrides.element, unknown.element, audit.element);
    this.renderServiceFilter();
  }

  private input(placeholder: string, role: string): HTMLInputElement {
    const i = el("input", `${INPUT_CSS}width:160px;`);
    i.type = "text";
    i.placeholder = placeholder;
    i.spellcheck = false;
    i.autocomplete = "off";
    i.dataset.role = role;
    return i;
  }

  activate(): void {
    this.active = true;
    void this.refresh();
  }

  deactivate(): void {
    this.active = false;
  }

  /** Read the broker's state and the audit log again. */
  async refresh(): Promise<void> {
    try {
      const state = await this.api.state();
      if (!state) throw new Error("no answer");
      this.render(state);
    } catch {
      this.state = null;
      this.status.textContent = "The credential broker is not available.";
      this.services.replaceChildren();
      this.overrides.replaceChildren();
      return;
    }
    if (this.active) await this.loadAudit();
  }

  render(state: ipc.BrokerStateDto): void {
    this.state = state;
    this.status.textContent = "";
    this.unknownToggle.checked = state.options.oneTimeUnknown;
    this.services.replaceChildren(...state.services.map((s) => this.serviceRow(s)));
    if (state.services.length === 0) this.services.appendChild(hint("No services declared."));
    this.overrides.replaceChildren(...state.overrides.map((o) => this.overrideRow(o)));
    if (state.overrides.length === 0) this.overrides.appendChild(hint("None."));
    this.renderServiceFilter();
  }

  private serviceRow(s: ipc.BrokerServiceDto): HTMLDivElement {
    const row = el("div", "padding:6px 0;");
    row.dataset.role = "brokerService";
    row.dataset.service = s.name;
    const head = el("div", LINE_CSS);
    head.append(
      el("span", NAME_CSS, s.name),
      el("span", TEXT_CSS, s.layer === "personal" ? "personal" : "shared with the project"),
    );
    if (s.layer === "personal") {
      const remove = smallButton("Remove", "brokerRemoveService");
      remove.addEventListener("click", () => {
        void this.confirm(`Remove the personal service ${s.name}? Agents can no longer reach it.`, "Remove").then(
          (ok) => (ok ? this.run(() => this.api.removeService(s.name)) : undefined),
        );
      });
      head.appendChild(remove);
    }
    row.appendChild(head);
    if (s.http) {
      const line = el("div", LINE_CSS);
      line.dataset.role = "brokerHttp";
      const state = el("span", TEXT_CSS, tokenText(s.http.tokenSet));
      state.dataset.role = "brokerTokenState";
      // Write-only: a password field that is never filled from anything the
      // broker says, and is emptied the moment its value is sent.
      const field = el("input", `${INPUT_CSS}width:200px;`);
      field.type = "password";
      field.autocomplete = "off";
      field.spellcheck = false;
      field.placeholder = s.http.tokenSet ? "replace token" : "paste token";
      field.dataset.role = "brokerTokenInput";
      const set = smallButton("Set token", "brokerSetToken");
      set.addEventListener("click", () => {
        const token = field.value;
        field.value = "";
        if (token.trim() === "") return;
        void this.run(() => this.api.setToken(s.name, token));
      });
      line.append(el("span", TEXT_CSS, visibleText(s.http.base)), state, field, set);
      if (s.http.tokenSet) {
        const clear = smallButton("Clear", "brokerClearToken");
        clear.addEventListener("click", () => void this.run(() => this.api.clearToken(s.name)));
        line.appendChild(clear);
      }
      row.appendChild(line);
    }
    if (s.cli) {
      const line = el("div", LINE_CSS);
      line.dataset.role = "brokerCli";
      const state = el("span", TEXT_CSS, loginText(s.cli.loggedIn));
      state.dataset.role = "brokerLoginState";
      const login = smallButton("Log in", "brokerLogin");
      login.title = "Opens the program's login in a terminal pane, with the broker's own profile.";
      login.addEventListener("click", () => void this.run(() => this.api.login(s.name)));
      line.append(el("span", TEXT_CSS, visibleText(s.cli.program)), state, login);
      row.appendChild(line);
    }
    return row;
  }

  private overrideRow(o: ipc.BrokerOverrideDto): HTMLDivElement {
    const row = el("div", "padding:6px 0;");
    row.dataset.role = "brokerOverride";
    row.dataset.effect = o.effect;
    const head = el("div", LINE_CSS);
    const effect = o.effect === "allow" ? "Always allow" : o.effect === "deny" ? "Always deny" : "Always ask";
    head.append(el("span", NAME_CSS, `${effect} · ${o.service}`));
    const revoke = smallButton("Revoke", "brokerRevoke");
    revoke.addEventListener("click", () => void this.run(() => this.api.removeOverride(o.id)));
    head.appendChild(revoke);
    row.appendChild(head);
    if (o.say) row.appendChild(el("div", "font:var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);", o.say));
    row.appendChild(el("div", TEXT_CSS, visibleText(o.rule)));
    const from = o.fromAsk ? ` · from the ask "${o.fromAsk}"` : "";
    row.appendChild(
      el("div", TEXT_CSS, `${o.scope === "exact" ? "this exact call" : "calls of this shape"} · ${o.createdUtc}${from}`),
    );
    if (o.effect === "allow") {
      const mark = el("div", secureStatusCss("warn"), `${OVERRIDE_MARK} — more than the project's shared policy`);
      mark.dataset.role = "brokerOverrideMark";
      row.appendChild(mark);
    }
    return row;
  }

  private renderServiceFilter(): void {
    const keep = this.auditService.value;
    this.auditService.replaceChildren();
    const all = document.createElement("option");
    all.value = "";
    all.textContent = "All services";
    this.auditService.appendChild(all);
    for (const s of this.state?.services ?? []) {
      const o = document.createElement("option");
      o.value = s.name;
      o.textContent = s.name;
      this.auditService.appendChild(o);
    }
    this.auditService.value = [...this.auditService.options].some((o) => o.value === keep) ? keep : "";
  }

  /** The audit query the filters describe. Pure over the controls. */
  auditQuery(): ipc.BrokerAuditQuery {
    const q: ipc.BrokerAuditQuery = { limit: AUDIT_LIMIT };
    const period = AUDIT_PERIODS.find((p) => p.value === this.auditPeriod.value);
    if (period?.secs) q.since = new Date(this.now() - period.secs * 1000).toISOString();
    if (this.auditService.value) q.service = this.auditService.value;
    return q;
  }

  async loadAudit(): Promise<void> {
    let entries: ipc.BrokerAuditEntryDto[];
    try {
      entries = (await this.api.audit(this.auditQuery())) ?? [];
    } catch (e) {
      this.auditList.replaceChildren(hint(`The audit log could not be read: ${String(e)}`));
      return;
    }
    if (entries.length === 0) {
      this.auditList.replaceChildren(hint("Nothing in this period."));
      return;
    }
    this.auditList.replaceChildren(...entries.map((e) => this.auditRow(e)));
  }

  private auditRow(e: ipc.BrokerAuditEntryDto): HTMLDivElement {
    const row = el("div", AUDIT_ROW_CSS);
    row.dataset.role = "brokerAuditEntry";
    const left = el("div", "color:var(--ui-text-muted);", e.utc);
    const right = el("div", "");
    const status = e.status === null || e.status === undefined ? "" : ` · ${e.status}`;
    const bytes = e.bytes === null || e.bytes === undefined ? "" : ` · ${e.bytes} bytes`;
    right.append(
      el("div", "", `${e.service} · ${e.transport} · ${visibleText(e.call)}`),
      el(
        "div",
        "color:var(--ui-text-muted);",
        `${e.actor} · ${AUDIT_LAYER_TEXT[e.layer] ?? e.layer} · ${visibleText(e.rule)} · ${e.outcome}${status}${bytes}`,
      ),
    );
    if (allowedByOverride(e)) {
      const mark = el("div", secureStatusCss("warn"), OVERRIDE_MARK);
      mark.dataset.role = "brokerAuditOverrideMark";
      right.appendChild(mark);
    }
    row.append(left, right);
    return row;
  }

  private async addService(): Promise<void> {
    this.addNote.textContent = "";
    const name = this.addName.value.trim();
    const base = this.addBase.value.trim();
    const program = this.addProgram.value.trim();
    const login = this.addLogin.value.trim();
    const def: ipc.BrokerServiceDef = { name };
    if (base) def.http = { base };
    if (program) def.cli = { program, login: login ? login.split(/\s+/) : [] };
    const problem = serviceProblem(def, (this.state?.services ?? []).map((s) => s.name));
    if (problem) {
      this.addNote.textContent = problem;
      return;
    }
    const key = this.state?.gateOff ? "" : "\n\nAdding it asks for your security key.";
    const reach = [def.http?.base, def.cli?.program].filter(Boolean).join(" and ");
    const ok = await this.confirm(`Add the personal service ${name} (${reach})?\n\n${SERVICE_WARNING}${key}`, "Add service");
    if (!ok) return;
    await this.run(async () => {
      await this.api.addService(def);
      for (const i of [this.addName, this.addBase, this.addProgram, this.addLogin]) i.value = "";
    });
  }

  /** Run one change, show its error, then read the state again. */
  private async run(change: () => Promise<void>): Promise<void> {
    try {
      await change();
      this.status.textContent = "";
    } catch (e) {
      const text = String(e instanceof Error ? e.message : e);
      this.status.textContent = text.includes("cancelled") ? "Not changed: the key prompt was cancelled." : text;
      await this.refreshStateOnly();
      return;
    }
    await this.refreshStateOnly();
  }

  private async refreshStateOnly(): Promise<void> {
    const note = this.status.textContent;
    try {
      const state = await this.api.state();
      if (state) this.render(state);
      this.status.textContent = note;
    } catch {
      // Keep what is on screen.
    }
  }
}
