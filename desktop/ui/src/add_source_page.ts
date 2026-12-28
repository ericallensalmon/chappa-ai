// Settings ▸ Sources ▸ Add source: a drill-in page listing the sources
// shipped with the app and a custom one, each opening a short form.
//
// A shipped source's form makes everything a hand-written setup needs: a
// personal credential broker service for the server with read rules, the
// access token set for it in the OS keychain (the source never receives
// it, and it is written nowhere else), the plain-http allowance for a
// server on the person's network (approved with the security key, after the
// warning), and the command in the project's chappa.yml that runs the
// shipped source with the service declared. Test makes a few fixed reads
// through the service and says what it found.
//
// The planners below are pure, so what is written is tested without the
// page: the token is never part of a definition, a service, a command
// line or an environment value.

import type * as ipc from "./ipc";
import { isBackKey, mountPageHeader } from "./page_header";
import { INPUT_CSS, SELECT_CSS, SMALL_BTN_CSS } from "./settings_widgets";
import { KEY_WORDING, PLAIN_HTTP_WARNING, SERVICE_WARNING, serviceProblem } from "./credentials_section";

export type AddSourceKind = "forgejo" | "github" | "custom";

/** What the page needs from the app; a fake in tests. */
export interface AddSourceDeps {
  addService(def: ipc.BrokerServiceDef): Promise<void>;
  setToken(service: string, token: string): Promise<void>;
  allowPlainHttp(service: string, host: string): Promise<void>;
  /** The services the broker knows, to refuse a name in use. */
  serviceNames(): Promise<string[]>;
  projects(): Promise<Array<{ id: number; name: string }>>;
  saveProcess(projectId: number, def: ipc.ProcessDefDto): Promise<unknown>;
  test(kind: string, service: string, repos: string[]): Promise<ipc.AddSourceTestReport>;
  confirm(message: string, okLabel: string): Promise<boolean>;
  /** The Node on PATH can run the shipped sources: its version; rejects
   *  with what to install when it cannot. */
  nodeCheck(): Promise<string>;
}

/** The token scopes the Forgejo form recommends. */
export const FORGEJO_SCOPES =
  "Make an access token on the server (your settings ▸ Applications), read only. Best: limited to the repositories " +
  "you name below, with read:issue and read:repository. Such a token cannot say who it belongs to, so give your user " +
  "name too to mark what is yours. To show what is assigned to you across every repository instead (no repositories " +
  "named), the token needs read:user as well.";

export interface ForgejoForm {
  name: string;
  address: string;
  repos: string;
  user: string;
}

export interface ForgejoPlan {
  service: ipc.BrokerServiceDef;
  /** `host:port` for plain http to the person's network, else null. */
  plainHttpHost: string | null;
  def: ipc.ProcessDefDto;
  repos: string[];
}

const REPO = /^[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}$/;
const USER = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$/;

/** The repositories as typed: `owner/repo`, comma or space separated. */
export function parseRepos(text: string): { repos: string[]; bad: string[] } {
  const words = text.split(/[\s,]+/).filter(Boolean);
  const bad = words.filter((w) => !REPO.test(w) || w.split("/").some((p) => p === "." || p === ".."));
  return { repos: words.filter((w) => !bad.includes(w)), bad };
}

function sourceDef(name: string, env: Array<[string, string]>, source: ipc.ProcessDefDto["source"]): ipc.ProcessDefDto {
  return {
    name,
    command: "node",
    workingDir: null,
    autoStart: true,
    autoRestart: true,
    restartWhenChanged: [],
    env,
    source,
  };
}

/** What the Forgejo form writes, or why it cannot. Pure. */
export function forgejoPlan(f: ForgejoForm, existing: readonly string[]): ForgejoPlan | { error: string } {
  const name = f.name.trim();
  const address = f.address.trim().replace(/\/+$/, "");
  const service: ipc.BrokerServiceDef = {
    name,
    http: { base: address, auth: "token" },
    rules: [{ allow: "GET /api/v1/*", say: "read issues and pull requests" }],
  };
  const problem = serviceProblem(service, existing);
  if (problem) return { error: problem };
  const url = new URL(address);
  const { repos, bad } = parseRepos(f.repos);
  if (bad.length) return { error: `Repositories: ${bad.join(", ")} is not owner/repo.` };
  const user = f.user.trim();
  if (user && !USER.test(user)) return { error: "Your user name: letters, digits, dash, dot or underscore." };
  const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  const plainHttpHost =
    url.protocol === "http:" && !loopback ? `${url.hostname.toLowerCase()}:${url.port || "80"}` : null;
  const env: Array<[string, string]> = [];
  if (repos.length) env.push(["CHAPPA_FORGEJO_REPOS", repos.join(" ")]);
  if (user) env.push(["CHAPPA_FORGEJO_USER", user]);
  return {
    service,
    plainHttpHost,
    repos,
    def: sourceDef(name, env, { shipped: "forgejo", needs: [`service:${name}`] }),
  };
}

export interface GithubForm {
  name: string;
  ciRepos: string;
}

/** What the GitHub form writes, or why it cannot. Pure. */
export function githubPlan(f: GithubForm): { def: ipc.ProcessDefDto } | { error: string } {
  const name = f.name.trim();
  if (!/^[A-Za-z0-9][A-Za-z0-9_. -]{0,59}$/.test(name)) return { error: "Name: letters, digits, dash, dot, space or underscore." };
  const { repos, bad } = parseRepos(f.ciRepos);
  if (bad.length) return { error: `Repositories: ${bad.join(", ")} is not owner/repo.` };
  const env: Array<[string, string]> = repos.length ? [["CHAPPA_GITHUB_CI_REPOS", repos.join(" ")]] : [];
  return { def: sourceDef(name, env, { shipped: "github", needs: ["child_process"] }) };
}

export interface CustomForm {
  name: string;
  command: string;
  needs: string;
}

/** A custom source: the command the person names, as a `source:` entry.
 *  Pure. */
export function customPlan(f: CustomForm): { def: ipc.ProcessDefDto } | { error: string } {
  const name = f.name.trim();
  if (!name) return { error: "Give the source a name." };
  const command = f.command.trim();
  if (!command) return { error: "Give the command that starts the source." };
  const needs = f.needs.split(/[\s,]+/).filter(Boolean);
  return {
    def: { name, command, workingDir: null, autoStart: true, autoRestart: true, restartWhenChanged: [], env: [], source: { needs } },
  };
}

// ---- the page ------------------------------------------------------------

const PAGE_CSS =
  "position:fixed;top:0;right:0;bottom:0;left:0;z-index:70;display:flex;flex-direction:column;overflow:auto;" +
  "background:var(--ui-bg);color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);padding:16px 32px 24px;box-sizing:border-box;outline:none;";
const HEADER_CSS = "flex:none;display:flex;align-items:center;gap:8px;margin-left:-6px;padding:0 0 10px;";
const BODY_CSS = "display:flex;flex-direction:column;gap:10px;max-width:640px;";
const CHOICE_CSS =
  "display:flex;flex-direction:column;align-items:flex-start;gap:2px;width:100%;text-align:left;padding:10px 12px;" +
  "border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-md);background:none;color:var(--ui-text);cursor:pointer;";
const CHOICE_NAME_CSS = "font:600 var(--ui-size-body) var(--ui-font-sans);";
const CHOICE_LINE_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);";
const GROUP_CSS = "font:600 var(--ui-size-caption) var(--ui-font-sans);color:var(--ui-text-muted);padding-top:6px;";
const LABEL_CSS = "display:flex;flex-direction:column;gap:3px;font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);";
const NOTE_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);line-height:1.45;white-space:pre-wrap;";
const WARN_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-warn);line-height:1.45;white-space:pre-wrap;";
const ERROR_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-warn);white-space:pre-wrap;";
const BUTTONS_CSS = "display:flex;gap:8px;flex-wrap:wrap;padding-top:4px;";

interface Choice {
  kind: AddSourceKind | "ado" | "attach";
  name: string;
  line: string;
  disabled?: boolean;
}

const SUPPORTED: Choice[] = [
  { kind: "forgejo", name: "Forgejo / Gitea", line: "Issues and pull requests from your server, through the credential broker." },
  { kind: "github", name: "GitHub", line: "Your issues, pull requests and CI runs, through the gh command line you are logged in with." },
  { kind: "ado", name: "Azure DevOps", line: "Not shipped yet: use a custom source for now.", disabled: true },
];

const CUSTOM: Choice[] = [
  { kind: "custom", name: "A command", line: "A program you name, run as a source (a chappa.yml command with a source: key)." },
  { kind: "attach", name: "One running elsewhere", line: "Attach a source started outside the app: its address and token file." },
];

export interface AddSourcePageOptions {
  deps: AddSourceDeps;
  container: HTMLElement;
  /** The page was left. */
  onClose(): void;
  /** The person chose to attach a running source: show that line. */
  onAttach(): void;
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

function input(field: string, placeholder = "", type = "text"): HTMLInputElement {
  const i = el("input", `${INPUT_CSS}width:100%;box-sizing:border-box;`);
  i.type = type;
  i.placeholder = placeholder;
  i.spellcheck = false;
  i.autocomplete = "off";
  i.dataset.field = field;
  return i;
}

function labelled(text: string, control: HTMLElement): HTMLLabelElement {
  const l = el("label", LABEL_CSS);
  l.append(document.createTextNode(text), control);
  return l;
}

function button(label: string, action: string): HTMLButtonElement {
  const b = el("button", SMALL_BTN_CSS, label);
  b.type = "button";
  b.dataset.action = action;
  return b;
}

export class AddSourcePage {
  readonly element: HTMLDivElement;
  private readonly deps: AddSourceDeps;
  private readonly opts: AddSourcePageOptions;
  private readonly body: HTMLDivElement;
  private readonly header: ReturnType<typeof mountPageHeader>;
  private kind: AddSourceKind | null = null;
  /** Services this page made, so Test then Add does not make one twice. */
  private readonly made = new Set<string>();

  constructor(opts: AddSourcePageOptions) {
    this.opts = opts;
    this.deps = opts.deps;
    this.element = el("div", PAGE_CSS);
    this.element.className = "chappa-add-source-page";
    this.element.setAttribute("role", "dialog");
    this.element.setAttribute("aria-label", "Add source");
    this.element.tabIndex = -1;
    const head = el("div", HEADER_CSS);
    this.header = mountPageHeader(head, { title: "Add source", backTo: "Sources", onBack: () => this.back() });
    this.body = el("div", BODY_CSS);
    this.element.append(head, this.body);
    this.element.addEventListener("keydown", (e) => {
      if (!isBackKey(e)) return;
      e.preventDefault();
      e.stopPropagation();
      this.back();
    });
    opts.container.appendChild(this.element);
    this.showList();
    this.header.arrow.focus();
  }

  close(): void {
    this.element.remove();
    this.opts.onClose();
  }

  /** From a form, back to the list; from the list, out of the page. */
  private back(): void {
    if (this.kind) this.showList();
    else this.close();
  }

  private showList(): void {
    this.kind = null;
    this.header.setTitle("Add source");
    this.header.setBackTo("Sources");
    this.body.replaceChildren();
    const group = (title: string, choices: Choice[]) => {
      this.body.appendChild(el("div", GROUP_CSS, title));
      for (const c of choices) {
        const b = el("button", CHOICE_CSS);
        b.type = "button";
        b.dataset.choice = c.kind;
        b.disabled = c.disabled === true;
        if (b.disabled) b.style.opacity = "0.55";
        b.append(el("span", CHOICE_NAME_CSS, c.name), el("span", CHOICE_LINE_CSS, c.line));
        b.addEventListener("click", () => this.choose(c.kind));
        this.body.appendChild(b);
      }
    };
    group("Shipped with the app", SUPPORTED);
    group("Custom", CUSTOM);
  }

  private choose(kind: Choice["kind"]): void {
    if (kind === "ado") return;
    if (kind === "attach") {
      this.close();
      this.opts.onAttach();
      return;
    }
    this.kind = kind;
    this.header.setBackTo("the list of sources");
    this.body.replaceChildren();
    void this.showForm(kind);
  }

  private async showForm(kind: AddSourceKind): Promise<void> {
    const title = { forgejo: "Forgejo / Gitea", github: "GitHub", custom: "Custom source" }[kind];
    this.header.setTitle(`Add source: ${title}`);
    const project = el("select", `${SELECT_CSS}width:100%;`);
    project.dataset.field = "project";
    for (const p of await this.deps.projects().catch(() => [])) {
      const o = document.createElement("option");
      o.value = String(p.id);
      o.textContent = p.name;
      project.appendChild(o);
    }
    if (this.kind !== kind) return;
    const error = el("div", ERROR_CSS);
    error.dataset.role = "addSourceError";
    const where = el(
      "div",
      NOTE_CSS,
      "Add source writes this to the project's chappa.yml (made if the project has none), where you can review and share it. Nothing written there is a secret.",
    );
    this.body.append(labelled("Project", project));
    if (!project.options.length) {
      this.body.append(el("div", NOTE_CSS, "Add a project first: a source belongs to one."));
      return;
    }
    const projectId = () => Number(project.value);
    if (kind === "forgejo") this.forgejoForm(projectId, where, error);
    else if (kind === "github") this.githubForm(projectId, where, error);
    else this.customForm(projectId, where, error);
  }

  private forgejoForm(projectId: () => number, where: HTMLElement, error: HTMLElement): void {
    const name = input("name", "forgejo");
    name.value = "forgejo";
    const address = input("address", "https://forge.example.test");
    const repos = input("repos", "owner/app, owner/lib");
    const user = input("user", "your user name on the server");
    const token = input("token", "the access token", "password");
    const scopes = el("div", NOTE_CSS, FORGEJO_SCOPES);
    const plain = el("div", WARN_CSS);
    plain.dataset.role = "plainHttpWarning";
    const allowPlain = document.createElement("input");
    allowPlain.type = "checkbox";
    allowPlain.dataset.field = "allowPlainHttp";
    const plainRow = el("label", LABEL_CSS);
    plainRow.style.flexDirection = "row";
    plainRow.style.alignItems = "center";
    plainRow.append(allowPlain, document.createTextNode(`Allow plain http to this server (${KEY_WORDING})`));
    const plainBox = el("div", "display:none;flex-direction:column;gap:4px;");
    plainBox.append(plain, plainRow);
    const updatePlain = () => {
      let host: string | null = null;
      try {
        const u = new URL(address.value.trim());
        if (u.protocol === "http:" && !["localhost", "127.0.0.1", "[::1]"].includes(u.hostname)) host = u.host;
      } catch {
        /* not a URL yet */
      }
      plainBox.style.display = host ? "flex" : "none";
      plain.textContent = host ? `${host} is reached over plain http. ${PLAIN_HTTP_WARNING}` : "";
    };
    address.addEventListener("input", updatePlain);
    const report = el("div", NOTE_CSS);
    report.dataset.role = "addSourceReport";
    const test = button("Test", "addSourceTest");
    const add = button("Add source", "addSourceSave");
    const buttons = el("div", BUTTONS_CSS);
    buttons.append(test, add);
    this.body.append(
      labelled("Name (of the source and of its credential service)", name),
      labelled("Server address", address),
      plainBox,
      labelled("Repositories to show (owner/repo; leave empty for what is assigned to you everywhere)", repos),
      labelled("Your user name (only used when the token cannot say who it belongs to)", user),
      scopes,
      labelled("Access token (kept in the system keychain; the source never receives it)", token),
      where,
      buttons,
      report,
      error,
    );
    const plan = async (): Promise<ForgejoPlan | null> => {
      error.textContent = "";
      const existing = (await this.deps.serviceNames().catch(() => [])).filter((n) => !this.made.has(n));
      const p = forgejoPlan({ name: name.value, address: address.value, repos: repos.value, user: user.value }, existing);
      if ("error" in p) {
        error.textContent = p.error;
        return null;
      }
      return p;
    };
    /** The service, its token and its plain-http allowance; true when
     *  they are in place. The token field is emptied once it is set. */
    const prepare = async (p: ForgejoPlan): Promise<boolean> => {
      const svc = p.service.name;
      if (!this.made.has(svc)) {
        const ok = await this.deps.confirm(
          `Add the personal service ${svc} (${p.service.http?.base}) for this source, allowed to read only (GET /api/v1/*)?\n\n${SERVICE_WARNING}\n\nAdding it ${KEY_WORDING}.`,
          "Add service",
        );
        if (!ok) return false;
        await this.deps.addService(p.service);
        this.made.add(svc);
      }
      const typed = token.value;
      if (typed) {
        await this.deps.setToken(svc, typed);
        token.value = "";
        token.placeholder = "set; type again to replace it";
      }
      if (p.plainHttpHost && allowPlain.checked) {
        const ok = await this.deps.confirm(
          `Let ${svc} send its token over plain http to ${p.plainHttpHost}?\n\n${PLAIN_HTTP_WARNING}\n\nYour security key approves this.`,
          "Allow plain http",
        );
        if (!ok) return false;
        await this.deps.allowPlainHttp(svc, p.plainHttpHost);
        allowPlain.checked = false;
        allowPlain.disabled = true;
      }
      return true;
    };
    const guarded = (btn: HTMLButtonElement, fn: () => Promise<void>) =>
      btn.addEventListener("click", () => {
        btn.disabled = true;
        void fn()
          .catch((e) => {
            error.textContent = String(e instanceof Error ? e.message : e);
          })
          .finally(() => {
            btn.disabled = false;
          });
      });
    guarded(test, async () => {
      const p = await plan();
      if (!p || !(await this.nodeReady(error)) || !(await prepare(p))) return;
      const r = await this.deps.test("forgejo", p.service.name, p.repos);
      const typedUser = user.value.trim();
      const differs = r.user && typedUser && r.user.toLowerCase() !== typedUser.toLowerCase();
      report.textContent = [
        r.ok ? "It works." : "Not yet:",
        ...r.lines,
        ...(differs ? [`The server says the token belongs to ${r.user}; that is used, not ${typedUser}.`] : []),
      ].join("\n");
    });
    guarded(add, async () => {
      const p = await plan();
      if (!p || !(await this.nodeReady(error)) || !(await prepare(p))) return;
      await this.deps.saveProcess(projectId(), p.def);
      this.close();
    });
  }

  private githubForm(projectId: () => number, where: HTMLElement, error: HTMLElement): void {
    const name = input("name", "github");
    name.value = "github";
    const ci = input("ciRepos", "owner/repo (optional)");
    const add = button("Add source", "addSourceSave");
    this.body.append(
      labelled("Name", name),
      el(
        "div",
        NOTE_CSS,
        "It asks GitHub through the gh command line, as the account you are logged in with (gh auth login), so no token is kept here. It starts gh, so it is trusted by its whole folder: the files shipped with the app.",
      ),
      labelled("Repositories whose CI runs to show (besides those of your pull requests and issues)", ci),
      where,
      add,
      error,
    );
    add.addEventListener("click", () => {
      error.textContent = "";
      const p = githubPlan({ name: name.value, ciRepos: ci.value });
      if ("error" in p) {
        error.textContent = p.error;
        return;
      }
      void this.nodeReady(error)
        .then((ready) => (ready ? this.deps.saveProcess(projectId(), p.def).then(() => true) : false))
        .then(
          (saved) => {
            if (saved) this.close();
          },
          (e) => {
            error.textContent = String(e instanceof Error ? e.message : e);
          },
        );
    });
  }

  /** Whether the Node on PATH can run a shipped source; when it cannot,
   *  `error` says what to install and nothing is made. */
  private async nodeReady(error: HTMLElement): Promise<boolean> {
    try {
      await this.deps.nodeCheck();
      return true;
    } catch (e) {
      error.textContent = String(e instanceof Error ? e.message : e);
      return false;
    }
  }

  private customForm(projectId: () => number, where: HTMLElement, error: HTMLElement): void {
    const name = input("name", "my-source");
    const command = input("command", "node tools/my-source/index.mjs");
    const needs = input("needs", "worker, fs_write:.cache/my-source (optional)");
    const add = button("Add source", "addSourceSave");
    this.body.append(
      labelled("Name", name),
      labelled("Command (run from the project folder)", command),
      labelled("Needs, beyond reading and loading its own files", needs),
      el(
        "div",
        NOTE_CSS,
        "The app gives it an address and a token when it starts it, and polls it only after you have reviewed what it asks for. See the sources guide for what a source serves.",
      ),
      where,
      add,
      error,
    );
    add.addEventListener("click", () => {
      error.textContent = "";
      const p = customPlan({ name: name.value, command: command.value, needs: needs.value });
      if ("error" in p) {
        error.textContent = p.error;
        return;
      }
      void this.deps.saveProcess(projectId(), p.def).then(
        () => this.close(),
        (e) => {
          error.textContent = String(e instanceof Error ? e.message : e);
        },
      );
    });
  }
}
