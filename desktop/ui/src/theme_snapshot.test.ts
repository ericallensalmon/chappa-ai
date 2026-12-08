// @vitest-environment jsdom
//
// The built-in Dark theme must draw exactly what the hard-coded colours drew
// before the UI moved to tokens. This renders representative views (sidebar,
// terminal pane chrome, settings tabs, source views with table rows, chips and
// the active row, dialogs, notifications, the record pane), collects every
// stylesheet the modules inject and every element's inline style, substitutes
// each `var(--ui-…)` with its Dark/comfortable value, and compares against a
// snapshot that was recorded from the literal-colour code. A changed colour,
// size or family under Dark fails here; an intended visual change updates the
// snapshot on purpose.
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (cmd: string) =>
    cmd === "data_safety_state"
      ? { blocks: [], agents: [], held: [{ termId: 1, count: 2 }] }
      : cmd.startsWith("list")
        ? []
        : undefined,
  Channel: class {},
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import type * as ipc from "./ipc";
import { App } from "./app";
import { Dashboard } from "./dashboard";
import { addProjectDialog, commandDialog, confirmDialog, fieldsDialog, promptDialog, trustDialog } from "./dialog";
import { NotifyBanners } from "./notify_banners";
import { NotifyCenter } from "./notify_center";
import { NotifyDrawer } from "./notify_drawer";
import { RecordPane, recordView } from "./record_pane";
import { SettingsPane } from "./settings_pane";
import { buildEnvironmentModel } from "./sources/environment_model";
import { EnvironmentView } from "./sources/environment_view";
import { buildPrsModel } from "./sources/prs_model";
import { PrsView } from "./sources/prs_view";
import { fixture, payload } from "./sources/test-utils";
import { WorkView } from "./sources/work_view";
import { resolveTokens } from "./theme";
import { GateIndicators } from "./touch_gate";
import type { TerminalApi } from "./term/panel";
import { stubSettings } from "./term/test-utils";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const NOW = Date.parse("2026-01-15T10:03:00Z");

/** One inline style in jsdom's own serialisation: the probe re-parses the
 *  resolved text so `#16181d` and `rgb(22, 24, 29)` compare equal. */
function canonical(style: string): string {
  const probe = document.createElement("div");
  probe.style.cssText = resolveTokens(style);
  return probe.getAttribute("style") ?? "";
}

function describeEl(el: Element): string {
  const cls = typeof el.className === "string" && el.className ? "." + el.className.trim().split(/\s+/).join(".") : "";
  const role = el.getAttribute("data-role") ?? el.getAttribute("data-action") ?? el.getAttribute("data-setting");
  return `${el.tagName.toLowerCase()}${cls}${role ? `[${role}]` : ""}`;
}

/** Every distinct inline style under `root`, in first-seen order. */
function inlineStyles(root: Element): string[] {
  const out = new Set<string>();
  for (const el of [root, ...root.querySelectorAll("*")]) {
    const s = el.getAttribute("style");
    if (s) out.add(`${describeEl(el)} => ${canonical(s)}`);
  }
  return [...out];
}

/** Every stylesheet a module injected (the theme's own token sheet excluded:
 *  it is what gets substituted, not what is drawn). */
function sheets(): string[] {
  return [...document.querySelectorAll("style")]
    .filter((s) => !s.hasAttribute("data-theme-tokens"))
    .map((s) => resolveTokens(s.textContent ?? "").trim())
    .sort();
}

function terminalApi(): TerminalApi {
  const project = { id: 1, name: "p", path: "/p", icon: null, notificationLevel: null };
  const known: Record<string, unknown> = {
    createTerminal: 1,
    startProjectProcess: 42,
    restartProjectProcess: 42,
    listProjects: [project],
    listTerminals: [],
    listAgentTools: { tools: [], machine_mode_types: ["claude", "opencode"] },
    openProject: {
      project,
      trustPending: false,
      trustCommands: [],
      trustHash: "h",
      processes: [
        { name: "dev", command: "npm run dev", status: "running", term_id: 7, auto_start: true, favorite: true },
        { name: "test", command: "npm test", status: "stopped", term_id: null, auto_start: false, favorite: false },
      ],
    },
  };
  return new Proxy({} as TerminalApi, {
    get: (_t, name: string) => {
      if (name === "then") return undefined;
      if (name in known) return vi.fn(async () => known[name]);
      if (name.startsWith("list")) return vi.fn(async () => []);
      return vi.fn(async () => null);
    },
  });
}

// Each test renders whole views in jsdom; on a slow or busy machine that
// passes vitest's default per-test limit, which is not what this checks.
describe("built-in Dark draws what the literal colours drew", { timeout: 30_000 }, () => {
  it("dialogs", async () => {
    const views: Record<string, string[]> = {};
    const grab = (name: string): void => {
      views[name] = [...document.body.children].flatMap(inlineStyles);
      document.body.replaceChildren();
    };
    void confirmDialog("Close the running terminal?", { okLabel: "Close" });
    grab("confirm");
    void trustDialog(
      "Run these commands?",
      {
        kind: "file",
        data: {
          kind: "project",
          root: "/p",
          commands: [
            { key: "a", name: "a", runs: "auto", shell: "npm run dev" },
            { key: "b", name: "b", runs: "click", shell: "cargo build" },
          ],
          previous: { state: "first" },
        },
      },
      {},
    );
    grab("trust");
    void promptDialog("Name", { value: "x" });
    grab("prompt");
    void fieldsDialog("Fields", [
      { name: "a", label: "Text", kind: "text", value: "" },
      { name: "b", label: "Check", kind: "checkbox", value: true },
    ] as never);
    grab("fields");
    void commandDialog(null, {});
    grab("command");
    void addProjectDialog({ pick: async () => null } as never);
    grab("addProject");
    expect(views).toMatchSnapshot();
  });

  it("the security-key indicators and waiting list", async () => {
    const ind = new GateIndicators({ approve: vi.fn(), cancel: vi.fn(), dismiss: vi.fn() } as never);
    const pending: ipc.GatePendingDto = {
      id: "w1",
      kind: "destructive-stack",
      verb: "Run a destructive stack action",
      target: "stack",
      description: "Remove the data volumes",
      requester: "agent 7",
      waitsForApprove: true,
      ageSecs: 0,
    };
    ind.render({
      state: "unprotected",
      detail: null,
      authenticator: "a key",
      since: 1_700_000_000,
      keys: [],
      touchWindowMinutes: 5,
      requireSecurityKey: false,
      windowSecsLeft: 90,
      pending: [pending],
      platform: "windows",
      prompt: "Touch your key",
      adminCommand: "admin",
      policyPath: "policy",
    } as ipc.GateStatusDto);
    await ind.openList();
    expect([...document.body.children].flatMap(inlineStyles)).toMatchSnapshot();
    document.body.replaceChildren();
  });

  it("settings, every tab", async () => {
    // Minimum contrast off, so the terminal preview shows the palette's own
    // colours rather than the ones lifted to the default ratio. A saved
    // non-default text contrast also records the picker moving its
    // selection off the default step.
    const harness = stubSettings({ textContrast: "strong", minimumContrast: 1 });
    await harness.store.load();
    const pane = new SettingsPane({ store: harness.store });
    document.body.appendChild(pane.element);
    pane.open();
    const tabs: Record<string, string[]> = {};
    const buttons = [...pane.element.querySelectorAll<HTMLButtonElement>("[role=tab], [data-tab]")];
    tabs.first = inlineStyles(pane.element);
    const seen = new Set(tabs.first);
    for (const b of buttons) {
      b.click();
      await FLUSH();
      // Only what this tab adds: the chrome around it is already recorded.
      tabs[b.dataset.tab ?? b.textContent ?? "?"] = inlineStyles(pane.element).filter((l) => !seen.has(l) && seen.add(l));
    }
    expect(tabs).toMatchSnapshot();
    document.body.replaceChildren();
  });

  it("source views: rows, chips, column headers and the active row", async () => {
    const deps = {
      actions: vi.fn(async () => []),
      run: vi.fn(async () => ({ kind: "done", message: "ok" })),
      openLink: vi.fn(async () => {}),
      onClose: vi.fn(),
      say: () => {},
      now: () => NOW,
      openView: vi.fn(() => true),
    } as never;
    const work = new WorkView(deps);
    document.body.appendChild(work.host);
    work.update({
      payloads: [payload("fx", fixture("work"), { sourceLabel: "Fixture" })],
      needsUpdate: [],
      loadedPrs: new Set(),
      servedBy: ["Fixture"],
      versions: { fx: 1 },
    } as never);
    work.host.querySelector<HTMLElement>(".chappa-work-row")?.click();
    await FLUSH();
    const prs = new PrsView(deps);
    document.body.appendChild(prs.host);
    prs.update({ model: buildPrsModel([payload("fx", fixture("prs"), { sourceLabel: "Fixture" })]), servedBy: ["Fixture"], versions: { fx: 1 } } as never);
    const env = new EnvironmentView(deps);
    document.body.appendChild(env.host);
    env.update({ model: buildEnvironmentModel([payload("fx", fixture("environment"), { sourceLabel: "Fixture" })]), servedBy: ["Fixture"], versions: { fx: 1 } } as never);
    expect({ work: inlineStyles(work.host), prs: inlineStyles(prs.host), env: inlineStyles(env.host) }).toMatchSnapshot();
    document.body.replaceChildren();
  });

  it("the record pane, the dashboard and notifications", async () => {
    const pane = new RecordPane({ onAction: vi.fn(), onNewAgent: vi.fn() });
    document.body.appendChild(pane.host);
    const run = {
      status: "failed",
      started_at_ms: NOW - 200_000,
      ended_at_ms: NOW - 120_000,
      exit_code: 1,
      summary: "## Build\n- **ok**, `make.log`",
      summary_source: "osc",
    };
    pane.show(recordView({ kind: "agent", name: "claude", lastRun: run } as never, NOW));
    pane.setTail({ kind: "text", lines: ["tail line"] });
    const dash = new Dashboard({ onJump: vi.fn(), onAction: vi.fn(), onClose: vi.fn(), loadRuns: vi.fn(async () => []) } as never);
    document.body.appendChild(dash.host);
    const center = new NotifyCenter({ now: () => NOW });
    const host = document.createElement("div");
    document.body.appendChild(host);
    const banners = new NotifyBanners({ container: host, onFocus: vi.fn(), onOpenCenter: vi.fn(), projectLabel: () => "p" });
    const drawer = new NotifyDrawer({ container: host, center, onFocus: vi.fn(), projectLabel: () => "p" } as never);
    void banners;
    void drawer;
    expect({ record: inlineStyles(pane.host), dashboard: inlineStyles(dash.host), notify: inlineStyles(host) }).toMatchSnapshot();
    document.body.replaceChildren();
  });

  it("the sidebar and the terminal pane chrome", async () => {
    const root = document.createElement("div");
    document.body.appendChild(root);
    const app = new App({ root, api: terminalApi(), confirm: async () => false, confirmProjectTrust: async () => false });
    await app.mount();
    await app.newShell();
    await app.openProject(1);
    await FLUSH();
    expect(inlineStyles(root)).toMatchSnapshot();
  });

  // Last, so every module above has injected its stylesheet.
  it("every injected stylesheet", () => {
    expect(sheets()).toMatchSnapshot();
  });
});
