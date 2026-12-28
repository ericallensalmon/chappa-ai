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
//   the key unless an administrator turned the gate off on this machine. So
//   does turning on the one-time ask about calls the policy does not know.
// - A service or an override that does not count (a project section that
//   does not parse or is not trusted, a loosening whose key approval does not
//   verify) is listed with why, never shown as if it were in effect.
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
  helpNote,
  hint,
  rowNote,
  settingsBlock,
  settingsRow,
  settingsSection,
} from "./settings_widgets";
import { asTable, tableCell, tableRow } from "./settings_table";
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
  window: "approved for a while",
};

/** The mark of an allow override that does not count. */
export const INACTIVE_MARK = "not in effect: its approval with your key does not verify";

/** The key wording, unless an administrator turned the gate off. */
export const KEY_WORDING = "asks for your security key";

/** The waiting time the broker accepts, in minutes. */
export const WAIT_MINUTES = { min: 1, max: 60 } as const;

/** An RFC 3339 UTC time as "YYYY-MM-DD HH:MM UTC"; anything else as given.
 *  Pure. */
export function utcText(utc: string): string {
  const m = /^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2})(?::\d{2}(?:\.\d+)?)?Z$/.exec(utc);
  return m ? `${m[1]} ${m[2]} UTC` : utc;
}

/** Where a service comes from, in words. Pure. */
export function originText(s: ipc.BrokerServiceDto): string {
  if (s.layer === "personal") return "personal";
  const names = s.projects ?? [];
  if (names.length === 0) return "shared with a project";
  return `shared with ${names.length === 1 ? "the project" : "the projects"} ${names.join(", ")}`;
}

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

/** A GitHub App service's state, in words: the app and where it is
 *  installed once a test passed. Pure. */
export function githubAppText(app: ipc.BrokerGithubAppDto): string {
  if (!app.keySet) return "GitHub App: no key imported";
  const t = app.tested;
  if (t) {
    const name = t.appName ?? `app ${app.appId ?? "?"}`;
    const where = t.accounts.length > 0 ? t.accounts.join(", ") : "no account";
    return `GitHub App: ${name}, installed on ${where}`;
  }
  return `GitHub App: app ${app.appId ?? "?"} (key ${app.keyFingerprint ?? "?"}), not tested yet`;
}

/** Why an app id as typed cannot be sent, or null. Pure. */
export function appIdProblem(text: string): string | null {
  return /^[1-9][0-9]{0,15}$/.test(text.trim()) ? null : "The App ID is the number on the app's page on GitHub.";
}

/** What the person reads wherever a service's token may go over plain http
 *  to a server on their network. */
export const PLAIN_HTTP_WARNING =
  "Plain http: the token travels unencrypted, and anyone on that network can read it and change the replies. " +
  "The right setup is https on the server, with a certificate this computer trusts; allowing plain http is a stopgap until then.";

/** An IP address written as a URL host on a private network (10/8,
 *  172.16/12, 192.168/16, fc00::/7). Link-local and carrier-shared ranges
 *  are not private. Pure. */
export function isPrivateAddress(hostname: string): boolean {
  const v4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(hostname);
  if (v4) {
    const [a, b] = [Number(v4[1]), Number(v4[2])];
    return a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168);
  }
  const v6 = /^\[([0-9a-f:.]+)\]$/i.exec(hostname);
  return v6 !== null && /^f[cd][0-9a-f]{0,2}:/i.test(v6[1]);
}

function isIpLiteral(hostname: string): boolean {
  return /^\d{1,3}(\.\d{1,3}){3}$/.test(hostname) || hostname.startsWith("[");
}

/** Why a personal service cannot be added as typed, or null. Pure. The
 *  broker checks again (with the same rules); this only says it sooner. */
export function serviceProblem(def: ipc.BrokerServiceDef, existing: readonly string[]): string | null {
  if (!/^[a-z0-9][a-z0-9_-]{0,39}$/.test(def.name)) {
    return "Name: lowercase letters, digits, dash or underscore, starting with a letter or digit (at most 40).";
  }
  if (existing.includes(def.name)) return `A service named ${def.name} already exists.`;
  if (!def.http && !def.cli && !def.git) return "Give a base URL, a command-line program, a git host, or more than one.";
  if (def.http) {
    let url: URL;
    try {
      url = new URL(def.http.base);
    } catch {
      return "The base URL is not a URL.";
    }
    const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
    // Plain http off this computer: a name, or an address on a private
    // network; it carries nothing until allowed with the key.
    const network = !isIpLiteral(url.hostname) || isPrivateAddress(url.hostname);
    if (url.protocol !== "https:" && !(url.protocol === "http:" && (loopback || network))) {
      return "The base URL must use https (plain http only for this computer or a server on your own network).";
    }
    if (url.username || url.password) return "The base URL must not carry a user name or password.";
  }
  if (def.cli) {
    const p = def.cli.program;
    const absolute = p.startsWith("/") || /^[A-Za-z]:[\\/]/.test(p);
    if (!absolute && /[/\\]/.test(p)) return "The program is a name on PATH or a full path.";
    if (/[\0\n\r]/.test(p)) return "The program name holds a control character.";
  }
  if (def.git && !/^[A-Za-z0-9.-]+(:\d+)?$/.test(def.git.host)) return "The git host is a host name, like git.example.com.";
  return null;
}

export interface CredentialsSectionOptions {
  api?: BrokerApi;
  /** Confirms the loosening warning. Defaults to the security dialog. */
  confirm?: (message: string, okLabel: string) => Promise<boolean>;
  /** The clock for the audit period (ms). */
  now?: () => number;
  /** Shows the terminal a login runs in. */
  showTerminal?: (id: number) => void;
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
  private readonly unknownKeyNote: HTMLDivElement;
  private readonly waitInput: HTMLInputElement;
  private readonly showTerminal: (id: number) => void;
  private readonly addName: HTMLInputElement;
  private readonly addBase: HTMLInputElement;
  private readonly addProgram: HTMLInputElement;
  private readonly addLogin: HTMLInputElement;
  private readonly addGit: HTMLInputElement;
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
    this.showTerminal = opts.showTerminal ?? (() => undefined);
    this.element = el("div", "");
    this.element.className = "chappa-credentials-section";
    this.status = el("div", secureStatusCss("plain"));
    this.status.dataset.role = "brokerStatus";

    // --- services ---------------------------------------------------------
    const services = settingsSection(
      "SERVICES",
      {
        line: "Agents and scripts reach these only through the broker, which holds the credentials.",
        details:
          "Tokens go to the system keychain and are never shown again; a command-line login lives in the broker's " +
          "own profile.",
      },
    );
    this.services = el("div", "");
    asTable(this.services, "services");
    this.services.dataset.role = "brokerServices";
    services.card.appendChild(settingsBlock(this.status, this.services));

    this.addName = this.input("Name", "brokerAddName");
    this.addBase = this.input("https://… (base URL)", "brokerAddBase");
    this.addProgram = this.input("program", "brokerAddProgram");
    this.addLogin = this.input("login words (e.g. auth login)", "brokerAddLogin");
    this.addGit = this.input("git host (optional)", "brokerAddGit");
    this.addNote = el("div", NOTE_CSS);
    this.addNote.dataset.role = "brokerAddNote";
    const add = smallButton("Add service…", "brokerAddService");
    add.addEventListener("click", () => void this.addService());
    const addLine = el("div", LINE_CSS);
    addLine.append(this.addName, this.addBase, this.addProgram, this.addLogin, this.addGit, add);
    services.card.appendChild(
      settingsBlock(
        helpNote("Add a personal service", {
          line: "Lets agents reach one more place, on this computer only.",
          details:
            "Give a base URL, a command-line program, a git host, or more than one. Calls to it follow the policy " +
            "and your rules below.",
        }),
        addLine,
        this.addNote,
      ),
    );

    // --- overrides --------------------------------------------------------
    const overrides = settingsSection(
      "YOUR OVERRIDES",
      {
        line: "Your own rules on top of the project's shared policy.",
        details: "They come from \"Always allow\" and \"Always deny\". Revoking one takes effect at once.",
      },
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
      void this.run(() => this.api.setOption("oneTimeUnknown", value));
    });
    const unknownRow = settingsRow("Ask me about calls the policy does not know", this.unknownToggle, {
      line: "On: such a call waits for your approval. Off: it is refused.",
      details: "The approval shows the exact call, with a description marked as a guess.",
    });
    this.unknownKeyNote = rowNote();
    this.unknownKeyNote.style.color = "var(--ui-warn)";
    this.unknownKeyNote.dataset.role = "brokerUnknownKeyNote";
    unknownRow.appendChild(this.unknownKeyNote);
    unknown.card.appendChild(unknownRow);
    this.waitInput = el("input", `${INPUT_CSS}width:64px;`);
    this.waitInput.type = "number";
    this.waitInput.min = String(WAIT_MINUTES.min);
    this.waitInput.max = String(WAIT_MINUTES.max);
    this.waitInput.step = "1";
    this.waitInput.dataset.setting = "brokerWaitMinutes";
    this.waitInput.addEventListener("change", () => {
      const n = Number(this.waitInput.value);
      if (!Number.isInteger(n) || n < WAIT_MINUTES.min || n > WAIT_MINUTES.max) {
        this.status.textContent = `The waiting time is ${WAIT_MINUTES.min} to ${WAIT_MINUTES.max} minutes.`;
        if (this.state) this.waitInput.value = String(this.state.options.waitMinutes);
        return;
      }
      void this.run(() => this.api.setOption("waitMinutes", n));
    });
    unknown.card.appendChild(
      settingsRow(
        "Minutes a call waits for you",
        this.waitInput,
        "A call that needs your approval is refused when nobody decides in this time.",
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
    this.unknownKeyNote.textContent =
      state.gateOff || state.options.oneTimeUnknown ? "" : `Turning this on ${KEY_WORDING}.`;
    this.waitInput.value = String(state.options.waitMinutes);
    this.services.replaceChildren(...state.services.map((s) => this.serviceRow(s)));
    if (state.services.length === 0) this.services.appendChild(hint("No services declared."));
    this.overrides.replaceChildren(...state.overrides.map((o) => this.overrideRow(o)));
    if (state.overrides.length === 0) this.overrides.appendChild(hint("None."));
    this.renderServiceFilter();
  }

  private serviceRow(s: ipc.BrokerServiceDto): HTMLDivElement {
    const row = tableRow();
    row.dataset.role = "brokerService";
    row.dataset.service = s.name;
    if (s.name === "") {
      // A project's section that cannot be used: nothing in it counts.
      row.dataset.role = "brokerSectionProblem";
      const names = (s.projects ?? []).join(", ");
      row.append(
        el("div", NAME_CSS, `The broker section of ${names || "a project"} is not used`),
        el("div", secureStatusCss("warn"), s.problem ?? ""),
      );
      return row;
    }
    const actions: HTMLElement[] = [];
    if (s.layer === "personal") {
      const remove = smallButton("Remove", "brokerRemoveService");
      remove.addEventListener("click", () => {
        void this.confirm(`Remove the personal service ${s.name}? Agents can no longer reach it.`, "Remove").then(
          (ok) => (ok ? this.run(() => this.api.removeService(s.name)) : undefined),
        );
      });
      actions.push(remove);
    }
    row.append(
      tableCell("name", el("span", NAME_CSS, s.name)),
      tableCell("state", el("span", TEXT_CSS, originText(s))),
      tableCell("actions", ...actions),
    );
    if (s.problem) {
      const p = el("div", secureStatusCss("warn"), s.problem);
      p.dataset.role = "brokerServiceProblem";
      row.appendChild(p);
    }
    if (s.http) {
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
      const controls: HTMLElement[] = [field, set];
      if (s.http.tokenSet) {
        const clear = smallButton("Clear", "brokerClearToken");
        clear.addEventListener("click", () => void this.run(() => this.api.clearToken(s.name)));
        controls.push(clear);
      }
      const line = tableRow(
        tableCell("name", el("span", TEXT_CSS, visibleText(s.http.base))),
        tableCell("state", state),
        tableCell("actions", ...controls),
      );
      line.dataset.role = "brokerHttp";
      row.appendChild(line);
      const host = s.http.networkHost;
      if (host) row.appendChild(this.plainHttpLine(s.name, host, s.http.networkAllowed === true));
    }
    if (s.cli) {
      const controls: HTMLElement[] = [];
      let state: HTMLSpanElement;
      if (s.githubApp) {
        // Each call gets the app's token; the program needs no login.
        state = el("span", TEXT_CSS, "Login: not needed (acts as the GitHub App)");
      } else {
        state = el("span", TEXT_CSS, loginText(s.cli.loggedIn));
        const login = smallButton("Log in", "brokerLogin");
        login.title = "Opens the program's login in a terminal pane, with the broker's own profile.";
        login.addEventListener(
          "click",
          () =>
            void this.run(async () => {
              this.showTerminal(await this.api.login(s.name));
            }),
        );
        controls.push(login);
      }
      state.dataset.role = "brokerLoginState";
      const line = tableRow(
        tableCell("name", el("span", TEXT_CSS, visibleText(s.cli.program))),
        tableCell("state", state),
        tableCell("actions", ...controls),
      );
      line.dataset.role = "brokerCli";
      row.appendChild(line);
    }
    if (s.githubApp) row.appendChild(this.githubAppBlock(s.name, s.githubApp));
    if (s.git) {
      const line = tableRow(
        tableCell("name", el("span", TEXT_CSS, `git: ${visibleText(s.git.host)}`)),
        tableCell("state"),
        tableCell("actions"),
      );
      line.dataset.role = "brokerGit";
      row.appendChild(line);
    }
    return row;
  }

  /** A GitHub App service: its state, the key import (a file or pasted
   *  text, write-only like a token), Test and Remove. */
  private githubAppBlock(service: string, app: ipc.BrokerGithubAppDto): HTMLDivElement {
    const block = el("div", "");
    block.dataset.role = "brokerGithubApp";
    const head = el("div", LINE_CSS);
    const state = el("span", TEXT_CSS, visibleText(githubAppText(app)));
    state.dataset.role = "brokerGithubAppState";
    head.append(state);
    if (app.installation !== "auto") head.append(el("span", TEXT_CSS, `installation ${app.installation}`));
    block.appendChild(head);
    if (app.configAppId !== undefined && app.appId !== undefined && app.configAppId !== app.appId) {
      const p = el(
        "div",
        secureStatusCss("warn"),
        `The project file names app ${app.configAppId}; the imported key is for app ${app.appId}, so calls are refused.`,
      );
      p.dataset.role = "brokerGithubAppMismatch";
      block.appendChild(p);
    }

    const line = el("div", LINE_CSS);
    const appId = el("input", `${INPUT_CSS}width:90px;`);
    appId.type = "text";
    appId.inputMode = "numeric";
    appId.autocomplete = "off";
    appId.spellcheck = false;
    appId.placeholder = "App ID";
    appId.dataset.role = "brokerGithubAppId";
    const known = app.appId ?? app.configAppId;
    if (known !== undefined) appId.value = String(known);
    // Write-only, like a token: never filled from anything the broker says,
    // emptied the moment its value is sent. A password field also keeps a
    // pasted key off the screen (its line breaks are dropped; the broker
    // reads the key without them).
    const keyField = el("input", `${INPUT_CSS}width:200px;`);
    keyField.type = "password";
    keyField.autocomplete = "off";
    keyField.spellcheck = false;
    keyField.placeholder = app.keySet ? "paste a new private key" : "paste the private key";
    keyField.dataset.role = "brokerGithubAppKey";
    const file = document.createElement("input");
    file.type = "file";
    file.accept = ".pem";
    file.style.display = "none";
    file.dataset.role = "brokerGithubAppFile";
    const choose = smallButton("Choose .pem file…", "brokerGithubAppChoose");
    choose.addEventListener("click", () => file.click());
    const send = (key: string): void => {
      keyField.value = "";
      const problem = appIdProblem(appId.value);
      if (problem) {
        this.status.textContent = problem;
        return;
      }
      if (key.trim() === "") {
        this.status.textContent = "Choose the app's .pem file, or paste its text.";
        return;
      }
      void this.run(() => this.api.setGithubApp(service, Number(appId.value.trim()), key));
    };
    file.addEventListener("change", () => {
      const f = file.files?.[0];
      file.value = "";
      if (!f) return;
      void f.text().then(send, () => {
        this.status.textContent = "The file could not be read.";
      });
    });
    const importKey = smallButton(app.keySet ? "Replace key" : "Import key", "brokerGithubAppImport");
    importKey.title = "Keeps the key in the system keychain; asks for your security key.";
    importKey.addEventListener("click", () => send(keyField.value));
    line.append(appId, keyField, importKey, choose, file);
    block.appendChild(line);

    if (app.keySet) {
      const actions = el("div", LINE_CSS);
      const test = smallButton("Test", "brokerGithubAppTest");
      test.title = "Makes a token for the app and reports where it is installed. The token is never shown.";
      test.addEventListener("click", () => void this.testApp(service));
      const remove = smallButton("Remove key", "brokerGithubAppRemove");
      remove.addEventListener("click", () => {
        void this.confirm(
          `Remove the GitHub App key of ${service}? Agents' calls through it are refused until a key is imported again.`,
          "Remove",
        ).then((ok) => (ok ? this.run(() => this.api.clearGithubApp(service)) : undefined));
      });
      actions.append(test, remove);
      block.appendChild(actions);
    }
    return block;
  }

  private async testApp(service: string): Promise<void> {
    this.status.textContent = "Testing the GitHub App…";
    try {
      const r = await this.api.testGithubApp(service);
      const where = r.accounts.length > 0 ? r.accounts.join(", ") : "no account";
      this.status.textContent = visibleText(
        `Test passed: ${r.appName ?? `app ${r.appId}`}, installed on ${where} (a token was made for installation ${r.installation}).`,
      );
    } catch (e) {
      this.status.textContent = `Test failed: ${String(e instanceof Error ? e.message : e)}`;
    }
    await this.refreshStateOnly();
  }

  private overrideRow(o: ipc.BrokerOverrideDto): HTMLDivElement {
    const row = el("div", "padding:6px 0;");
    row.dataset.role = "brokerOverride";
    row.dataset.effect = o.effect;
    const head = el("div", LINE_CSS);
    const effect = o.effect === "allow" ? "Always allow" : o.effect === "deny" ? "Always deny" : "Always ask";
    head.append(el("span", NAME_CSS, `${effect} · ${o.service}`));
    const revoke = smallButton("Revoke", "brokerRevoke");
    revoke.style.marginLeft = "auto";
    revoke.addEventListener("click", () => void this.run(() => this.api.removeOverride(o.id)));
    head.appendChild(revoke);
    row.appendChild(head);
    if (o.say) row.appendChild(el("div", "font:var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);", o.say));
    row.appendChild(el("div", TEXT_CSS, visibleText(o.rule)));
    const from = o.fromAsk ? ` · from the ask "${o.fromAsk}"` : "";
    row.appendChild(
      el("div", TEXT_CSS, `${o.scope === "exact" ? "this exact call" : "calls of this shape"} · ${utcText(o.createdUtc)}${from}`),
    );
    if (o.effect === "allow" && o.active === false) {
      const mark = el("div", secureStatusCss("warn"), INACTIVE_MARK);
      mark.dataset.role = "brokerOverrideInactive";
      row.appendChild(mark);
    } else if (o.effect === "allow") {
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
    const left = el("div", "color:var(--ui-text-muted);", utcText(e.utc));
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
    const git = this.addGit.value.trim();
    const def: ipc.BrokerServiceDef = { name };
    if (base) def.http = { base };
    if (program) def.cli = { program, login: login ? login.split(/\s+/) : [] };
    if (git) def.git = { host: git };
    const problem = serviceProblem(def, (this.state?.services ?? []).map((s) => s.name));
    if (problem) {
      this.addNote.textContent = problem;
      return;
    }
    const key = this.state?.gateOff ? "" : `\n\nAdding it ${KEY_WORDING}.`;
    const reach = [def.http?.base, def.cli?.program, def.git ? `git on ${def.git.host}` : undefined]
      .filter(Boolean)
      .join(" and ");
    const ok = await this.confirm(`Add the personal service ${name} (${reach})?\n\n${SERVICE_WARNING}${key}`, "Add service");
    if (!ok) return;
    await this.run(async () => {
      await this.api.addService(def);
      for (const i of [this.addName, this.addBase, this.addProgram, this.addLogin, this.addGit]) i.value = "";
    });
  }

  /** The plain-http line of a service whose base is on the person's
   *  network: the warning, always, and allowing that exact host (with the
   *  key, after a confirmation that says the same) or taking it back. */
  private plainHttpLine(service: string, host: string, allowed: boolean): HTMLElement {
    const warn = el(
      "div",
      secureStatusCss("warn"),
      allowed
        ? `Allowed: the token goes to ${host} over plain http. ${PLAIN_HTTP_WARNING}`
        : `Off: nothing is sent to ${host} until you allow plain http for it. ${PLAIN_HTTP_WARNING}`,
    );
    warn.dataset.role = "brokerPlainHttpWarning";
    const button = allowed
      ? smallButton("Stop plain http", "brokerRemovePlainHttp")
      : smallButton("Allow plain http…", "brokerAllowPlainHttp");
    button.addEventListener("click", () => {
      if (allowed) {
        void this.run(() => this.api.removePlainHttp(service));
        return;
      }
      void (async () => {
        const ok = await this.confirm(
          `Let ${service} send its token over plain http to ${host}?\n\n${PLAIN_HTTP_WARNING}\n\nYour security key approves this.`,
          "Allow plain http",
        );
        if (ok) await this.run(() => this.api.allowPlainHttp(service, host));
      })();
    });
    const line = tableRow(tableCell("name", warn), tableCell("actions", button));
    line.dataset.role = "brokerPlainHttp";
    return line;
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
