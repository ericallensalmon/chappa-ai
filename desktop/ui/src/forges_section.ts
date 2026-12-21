// Settings ▸ Credentials ▸ Forges: the GitHub and Azure DevOps hosts pull
// request pages read from, and how the app signs in to each.
//
// - Signing in reuses the forge's own command-line login (`gh`, `az`) or a
//   personal access token kept in the system keychain. A token is
//   write-only: the field hands it to the app and is emptied, and the list
//   says only whether one is kept.
// - A host's API base must be on the host itself (or `api.<host>` for
//   GitHub): the app checks it too, so a token is only ever sent where it
//   belongs.
// - "Test" signs in and names who the forge says you are.
//
// Everything the app sends back is drawn as text.

import * as fipc from "./forge_ipc";
import { inTauri } from "./ipc";
import type { ForgeHostDto, ForgeHostRowDto, ForgeKind, SignIn, SignInTestDto } from "./forge_ipc";
import { INPUT_CSS, SELECT_CSS, SMALL_BTN_CSS, settingsBlock, settingsSection } from "./settings_widgets";
import { asTable, tableCell, tableRow } from "./settings_table";
import { visibleText } from "./visible";

export interface ForgesApi {
  hosts(): Promise<ForgeHostRowDto[]>;
  save(host: ForgeHostDto): Promise<void>;
  remove(kind: ForgeKind, host: string): Promise<void>;
  setToken(kind: ForgeKind, host: string, token: string): Promise<void>;
  clearToken(kind: ForgeKind, host: string): Promise<void>;
  test(kind: ForgeKind, host: string): Promise<SignInTestDto>;
}

export const realForgesApi: ForgesApi = {
  // Outside the app (tests, a plain browser) there is no list to read.
  hosts: () => (inTauri() ? fipc.forgeHosts() : Promise.resolve([])),
  save: fipc.forgeSaveHost,
  remove: fipc.forgeRemoveHost,
  setToken: fipc.forgeSetToken,
  clearToken: fipc.forgeClearToken,
  test: fipc.forgeTest,
};

export const SIGN_IN_TEXT: Record<SignIn, string> = {
  cli: "Command-line login (gh / az)",
  token: "Personal access token",
  none: "None (public repositories)",
};

/** The API base a new host starts with. */
export function defaultApiBase(kind: ForgeKind, host: string): string {
  if (kind === "github") return host === "github.com" ? "https://api.github.com" : `https://${host}/api/v3`;
  return `https://${host}`;
}

/** A host's sign-in in words: how, and whether a token is kept. */
export function signInText(h: ForgeHostRowDto): string {
  const how = SIGN_IN_TEXT[h.signIn] ?? h.signIn;
  if (h.signIn !== "token") return how;
  return `${how}: ${h.tokenKept ? "set" : "not set"}`;
}

const LINE_CSS = "display:flex;align-items:center;flex-wrap:wrap;gap:6px 10px;padding:4px 0;";
const NAME_CSS = "font:600 var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);";
const TEXT_CSS = "font:var(--ui-size-small) var(--ui-font-mono);color:var(--ui-text-muted);word-break:break-all;";
const NOTE_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);overflow-wrap:anywhere;";

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

function smallButton(label: string, action: string, onClick: () => void): HTMLButtonElement {
  const b = el("button", SMALL_BTN_CSS, label);
  b.type = "button";
  b.dataset.action = action;
  b.addEventListener("click", onClick);
  return b;
}

function select<T extends string>(options: Record<T, string>, value: T, action: string): HTMLSelectElement {
  const s = el("select", SELECT_CSS);
  s.dataset.action = action;
  for (const [v, label] of Object.entries(options) as [T, string][]) {
    const o = document.createElement("option");
    o.value = v;
    o.textContent = label;
    s.appendChild(o);
  }
  s.value = value;
  return s;
}

export interface ForgesSectionOptions {
  api?: ForgesApi;
}

export class ForgesSection {
  readonly element: HTMLDivElement;
  private readonly api: ForgesApi;
  private readonly list: HTMLDivElement;
  private readonly status: HTMLDivElement;
  private readonly addKind: HTMLSelectElement;
  private readonly addHost: HTMLInputElement;
  private readonly addBase: HTMLInputElement;

  constructor(opts: ForgesSectionOptions = {}) {
    this.api = opts.api ?? realForgesApi;
    const section = settingsSection(
      "FORGES",
      {
        line: "The hosts pull request pages read from.",
        details:
          "The app signs in with the forge's command-line login or a personal access token kept in the system " +
          "keychain; tokens go only to their own host and never to agents.",
      },
    );
    this.element = section.element;
    this.element.dataset.role = "forges";
    this.status = el("div", NOTE_CSS);
    this.status.dataset.role = "forgeStatus";
    this.list = el("div", "");
    asTable(this.list, "hosts");
    this.list.dataset.role = "forgeHosts";
    this.addKind = select<ForgeKind>({ github: "GitHub", ado: "Azure DevOps" }, "github", "forgeAddKind");
    this.addHost = el("input", INPUT_CSS);
    this.addHost.placeholder = "host (git.example.com)";
    this.addHost.dataset.action = "forgeAddHost";
    this.addBase = el("input", INPUT_CSS);
    this.addBase.placeholder = "API base (filled in)";
    this.addBase.dataset.action = "forgeAddBase";
    const fill = (): void => {
      const host = this.addHost.value.trim().toLowerCase();
      if (host) this.addBase.placeholder = defaultApiBase(this.addKind.value as ForgeKind, host);
    };
    this.addHost.addEventListener("input", fill);
    this.addKind.addEventListener("change", fill);
    const add = smallButton("Add host", "forgeAdd", () => void this.add());
    const line = el("div", LINE_CSS);
    line.append(this.addKind, this.addHost, this.addBase, add);
    section.card.appendChild(settingsBlock(this.status, this.list, line));
  }

  activate(): void {
    void this.refresh();
  }

  async refresh(): Promise<void> {
    let hosts: ForgeHostRowDto[];
    try {
      hosts = await this.api.hosts();
    } catch (err) {
      this.say(String(err));
      return;
    }
    this.list.textContent = "";
    for (const h of hosts) this.list.appendChild(this.row(h));
  }

  private say(text: string): void {
    this.status.textContent = text;
  }

  private async run(what: () => Promise<unknown>, done?: string): Promise<void> {
    try {
      await what();
      this.say(done ?? "");
    } catch (err) {
      this.say(String(err));
    }
    await this.refresh();
  }

  private row(h: ForgeHostRowDto): HTMLDivElement {
    const how = select<SignIn>(SIGN_IN_TEXT, h.signIn, "forgeSignIn");
    how.addEventListener("change", () => void this.run(() => this.api.save({ ...this.plain(h), signIn: how.value as SignIn })));
    const state = el("span", TEXT_CSS, signInText(h));
    state.dataset.role = "signInState";
    // What only some hosts have (a token, an organization) and the test's
    // answer go on a line of their own, so they move nothing above.
    const more = el("div", `${LINE_CSS}padding:0;`);
    if (h.signIn === "token") {
      const token = el("input", INPUT_CSS);
      token.type = "password";
      token.autocomplete = "off";
      token.placeholder = h.tokenKept ? "replace the token" : "paste a token";
      token.dataset.action = "forgeToken";
      const keep = smallButton("Keep token", "forgeKeepToken", () => {
        const value = token.value;
        token.value = "";
        void this.run(() => this.api.setToken(h.kind, h.host, value), "Token kept in the system keychain.");
      });
      more.append(token, keep);
      if (h.tokenKept) more.appendChild(smallButton("Clear token", "forgeClearToken", () => void this.run(() => this.api.clearToken(h.kind, h.host))));
    }
    if (h.kind === "ado") {
      const org = el("input", INPUT_CSS);
      org.placeholder = "organization (for the test)";
      org.value = h.organization ?? "";
      org.dataset.action = "forgeOrg";
      org.addEventListener("change", () => void this.run(() => this.api.save({ ...this.plain(h), organization: org.value.trim() || null })));
      more.appendChild(org);
    }
    const result = el("span", NOTE_CSS);
    result.dataset.role = "testResult";
    more.appendChild(result);
    const box = tableRow(
      tableCell("name", el("span", NAME_CSS, `${h.kind === "github" ? "GitHub" : "Azure DevOps"} · ${visibleText(h.host)}`)),
      tableCell("address", el("span", TEXT_CSS, visibleText(h.apiBase))),
      tableCell(
        "actions",
        smallButton("Test", "forgeTest", () => {
          result.textContent = "Signing in…";
          this.api.test(h.kind, h.host).then(
            (r) => (result.textContent = `Signed in to ${visibleText(r.host)} as ${visibleText(r.who)}.`),
            (err) => (result.textContent = String(err)),
          );
        }),
        smallButton("Remove", "forgeRemove", () => void this.run(() => this.api.remove(h.kind, h.host))),
      ),
      tableCell("signIn", how),
      tableCell("state", state),
      tableCell("none"),
      more,
    );
    box.dataset.host = h.host;
    box.dataset.kind = h.kind;
    return box;
  }

  private plain(h: ForgeHostRowDto): ForgeHostDto {
    return { kind: h.kind, host: h.host, apiBase: h.apiBase, signIn: h.signIn, organization: h.organization ?? null };
  }

  private async add(): Promise<void> {
    const kind = this.addKind.value as ForgeKind;
    const host = this.addHost.value.trim().toLowerCase();
    if (!host) {
      this.say("Name the host first.");
      return;
    }
    const apiBase = this.addBase.value.trim() || defaultApiBase(kind, host);
    await this.run(async () => {
      await this.api.save({ kind, host, apiBase, signIn: "cli", organization: null });
      this.addHost.value = "";
      this.addBase.value = "";
    }, `Added ${host}.`);
  }
}
