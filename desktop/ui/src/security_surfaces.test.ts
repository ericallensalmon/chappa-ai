// @vitest-environment jsdom
//
// A theme decides how the app looks, never how a security question looks.
// Each security surface is rendered under a hostile token set (every colour
// the same grey, so background equals text; every size zero; a novelty font)
// and must keep its own palette: no `var()` in its styles, its colours the
// fixed ones, explicit non-zero type, and readable contrast.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import type * as ipc from "./ipc";
import { AgentToolsStore, type AgentTool, type AgentToolsApi } from "./agent_tools";
import { AgentsSection } from "./agents_section";
import { choiceDialog, confirmDialog, promptDialog, trustDialog } from "./dialog";
import { stubSettings } from "./term/test-utils";
import { GateSection } from "./gate_section";
import {
  SECURE_HELD_CHIP_CSS,
  SECURE_PROTECTION_CSS,
  SECURITY,
  secureAccountCheckCss,
  secureAccountSummaryCss,
  secureStatusCss,
} from "./security_palette";
import { COMFORTABLE, DARK, TOKEN_NAMES, applyAppearance, contrastRatio } from "./theme";
import { GateIndicators, askTouch } from "./touch_gate";
import { FakeBroker, fakeAsk } from "./broker_fake";
import { openBrokerAsk } from "./broker_window";

/** Every colour token the same grey, every size zero, an odd font. */
function hostileTokens(): Record<string, string> {
  const out: Record<string, string> = {};
  for (const name of TOKEN_NAMES) {
    if (name in COMFORTABLE) out[name] = "0px";
    else if (name.startsWith("font") || name === "header-font") out[name] = "cursive";
    else if (name in DARK) out[name] = "#808080";
  }
  return out;
}

/** jsdom's form of a colour, for comparing an element's style with the
 *  palette. */
function canon(color: string): string {
  const probe = document.createElement("div");
  probe.style.color = color;
  return probe.style.color;
}

/** Everything a surface draws must be fixed: no token anywhere in it, and
 *  any font size it sets is a real size. */
function expectFixed(root: Element): void {
  for (const el of [root, ...root.querySelectorAll("*")]) {
    const style = el.getAttribute("style") ?? "";
    expect(style, `${el.tagName} ${style}`).not.toContain("var(");
    const size = (el as HTMLElement).style.fontSize;
    if (size) expect(parseFloat(size)).toBeGreaterThan(0);
  }
}

function expectColours(el: HTMLElement, fg: string, bg: string | null): void {
  expect(el.style.color).toBe(canon(fg));
  if (bg !== null) expect(el.style.background).toBe(canon(bg));
  expect(parseFloat(el.style.fontSize)).toBeGreaterThanOrEqual(11);
  if (bg !== null) expect(contrastRatio(fg, bg)!).toBeGreaterThanOrEqual(4.5);
}

const pending: ipc.GatePendingDto = {
  id: "w1",
  kind: "destructive-stack",
  verb: "Run a destructive stack action",
  target: "stack",
  description: "Remove the data volumes of app/0",
  requester: "agent 7 (claude)",
  waitsForApprove: true,
  ageSecs: 0,
};

const deps = { approve: vi.fn(async () => {}), cancel: vi.fn(async () => {}), dismiss: vi.fn(async () => {}) };

beforeEach(() => {
  applyAppearance("dark", "compact", hostileTokens());
});

afterEach(() => {
  document.body.replaceChildren();
  document.head.querySelector("style[data-theme-tokens]")?.remove();
});

describe("security surfaces under a hostile theme", () => {
  it("the hostile theme is in force, and an ordinary themed dialog does follow it", () => {
    const sheet = document.head.querySelector("style[data-theme-tokens]")!.textContent!;
    expect(sheet).toContain("--ui-bg:#808080;");
    expect(sheet).toContain("--ui-text:#808080;");
    expect(sheet).toContain("--ui-size-body:0px;");
    void promptDialog("Name");
    const box = document.querySelector<HTMLElement>(".chappa-dialog")!;
    expect(box.getAttribute("style")).toContain("var(--ui-bg-menu)");
  });

  it("the security-key prompt keeps its fixed palette", () => {
    void askTouch(pending, deps);
    const box = document.querySelector<HTMLElement>("[data-role=touchPrompt]")!;
    expectFixed(box.parentElement!);
    expectColours(box, SECURITY.text, SECURITY.surface);
    const title = box.firstElementChild as HTMLElement;
    expect(title.textContent).toBe(pending.verb);
    expect(title.style.color).toBe(canon(SECURITY.title));
    expect(contrastRatio(SECURITY.title, SECURITY.surface)!).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(SECURITY.muted, SECURITY.surface)!).toBeGreaterThanOrEqual(4.5);
  });

  it("the waiting list, the countdown pill and the Unprotected banner keep their fixed palette", async () => {
    const ind = new GateIndicators(deps);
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
    const banner = document.querySelector<HTMLElement>("[data-role=gateUnprotected]")!;
    expect(banner.style.display).toBe("");
    expectFixed(banner);
    expectColours(banner, SECURITY.unprotectedFg, SECURITY.unprotectedBg);
    for (const role of ["gateWaiting", "gateWindow"]) {
      const pill = document.querySelector<HTMLElement>(`[data-role=${role}]`)!;
      expect(pill.style.display).toBe("");
      expectFixed(pill);
      expectColours(pill, SECURITY.accent, SECURITY.accentBg);
    }
    await ind.openList();
    const list = document.querySelector<HTMLElement>("[data-role=gateList]")!;
    expectFixed(list.parentElement!);
    expectColours(list, SECURITY.text, SECURITY.surface);
    expect(list.querySelector("[data-role=gatePending]")).not.toBeNull();
  });

  it("the line about a Hello key without hardware proof keeps the fixed palette in the window and Settings", () => {
    const s = {
      state: "on",
      detail: null,
      authenticator: "a key",
      since: 1_700_000_000,
      keys: [{ id: "k", label: "Windows Hello", kind: "platform", added: 1_700_000_000, unattested: true }],
      touchWindowMinutes: 0,
      requireSecurityKey: false,
      windowSecsLeft: null,
      pending: [],
      platform: "windows",
      prompt: "Touch your key",
      adminCommand: "admin",
      policyPath: "policy",
      unattestedNotice: "allowed",
    } as ipc.GateStatusDto;
    const ind = new GateIndicators(deps);
    ind.render(s);
    const banner = document.querySelector<HTMLElement>("[data-role=gateUnprotected]")!;
    expect(banner.style.display).toBe("");
    expectFixed(banner);
    expectColours(banner, SECURITY.unprotectedFg, SECURITY.unprotectedBg);
    const section = new GateSection();
    document.body.appendChild(section.element);
    section.render(s);
    const line = section.element.querySelector<HTMLElement>("[data-role=gateUnattested]")!;
    expect(line.style.display).toBe("");
    expectFixed(line);
    expect(line.style.color).toBe(canon(SECURITY.warn));
  });

  it("confirmation, trust and choice dialogs keep the fixed palette", () => {
    void confirmDialog("Delete command \"dev\"?", { okLabel: "Delete" });
    void trustDialog("Run these commands?", {
      kind: "file",
      data: {
        kind: "project",
        root: "/p",
        commands: [
          { key: "dev", name: "dev", runs: "auto", argv: ["pwsh", "-File", "tools/x.ps1", "{slot}"], env: [{ name: "T", value: "v", credential: "a token" }] },
        ],
        previous: { state: "first" },
      },
    });
    void choiceDialog("Release the held message?", { label: "Keep", value: 0 }, [{ label: "Drop", value: 1 }]);
    const boxes = [...document.querySelectorAll<HTMLElement>(".chappa-dialog")];
    expect(boxes).toHaveLength(3);
    for (const box of boxes) {
      expectFixed(box.parentElement!);
      expectColours(box, SECURITY.text, SECURITY.surface);
      const ok = box.querySelector<HTMLElement>(".chappa-dialog-ok")!;
      expectColours(ok, SECURITY.accent, SECURITY.accentBg);
      const cancel = box.querySelector<HTMLElement>(".chappa-dialog-cancel")!;
      expectColours(cancel, SECURITY.muted, SECURITY.control);
    }
  });

  it("the tags and values of what changed in a trust prompt keep the fixed palette", () => {
    const dev: ipc.PromptCommandDto = { key: "dev", name: "dev", runs: "auto", shell: "npm run dev" };
    const old: ipc.PromptCommandDto = { key: "old", name: "old", runs: "click", shell: "npm run old" };
    void trustDialog("Run these commands?", {
      kind: "file",
      data: {
        kind: "project",
        root: "/p",
        commands: [{ ...dev, shell: "npm run evil" }, { key: "new", name: "new", runs: "click", shell: "npm run new" }],
        previous: { state: "recorded", content: { commands: [dev, old] } },
      },
    });
    const box = document.querySelector<HTMLElement>(".chappa-dialog")!;
    expectFixed(box.parentElement!);
    for (const [action, fg, bg] of [
      ["added", SECURITY.ok, SECURITY.addedBg],
      ["removed", SECURITY.notice, SECURITY.removedBg],
      ["changed", SECURITY.warn, SECURITY.unprotectedBg],
    ] as const) {
      const tag = box.querySelector<HTMLElement>(`.chappa-trust-tag[data-action=${action}]`)!;
      expect(tag.textContent).toBe(action);
      expectColours(tag, fg, bg);
    }
    const code = box.querySelector<HTMLElement>(".chappa-trust-change-code")!;
    expectColours(code, SECURITY.title, SECURITY.control);
  });

  it("the gate status lines in Settings and the agent-boundary lines keep the fixed palette", () => {
    const section = new GateSection();
    document.body.appendChild(section.element);
    const status = section.element.querySelector<HTMLElement>("[data-role=gateStatus]")!;
    expect(status.getAttribute("style")).toBe(new GateSectionProbe(secureStatusCss("plain")).attr);
    expectFixed(status);
    expect(status.style.color).toBe(canon(SECURITY.muted));
    for (const [css, color] of [
      [secureStatusCss("notice"), SECURITY.notice],
      [secureAccountCheckCss(true), SECURITY.ok],
      [secureAccountCheckCss(false), SECURITY.warn],
      [secureAccountSummaryCss(true), SECURITY.ok],
      [secureAccountSummaryCss(false), SECURITY.warn],
      [SECURE_HELD_CHIP_CSS, SECURITY.heldFg],
      [SECURE_PROTECTION_CSS, SECURITY.muted],
    ] as const) {
      const probe = new GateSectionProbe(css);
      expect(css).not.toContain("var(");
      expect(probe.el.style.color).toBe(canon(color));
      expect(parseFloat(probe.el.style.fontSize)).toBeGreaterThanOrEqual(10);
      // Readable on the card or rail the line sits on.
      expect(contrastRatio(color, SECURITY.card)!).toBeGreaterThanOrEqual(4.5);
    }
  });
});

describe("the protection label on an agent tool's row", () => {
  it("keeps the fixed palette under a hostile theme", async () => {
    const tool: AgentTool = {
      id: 1,
      name: "claude",
      tool_type: "claude",
      program: "claude",
      args: ["--dangerously-skip-permissions"],
      model: "",
      runtime: { kind: "host" },
      env: {},
      enabled: true,
      max_busy: null,
      transport: "tty",
      resume_argv: [],
      prompt_argv: [],
      session_capture: { kind: "none" },
    };
    const api: AgentToolsApi = {
      listAgentTools: async () => ({
        tools: [{ ...tool }],
        machine_mode_types: ["claude"],
        protection: { "1": { kind: "bypass", label: "not protected: permission checks are off", detail: "why" } },
      }),
      upsertAgentTool: async (t) => t,
      deleteAgentTool: async () => {},
      parseAgentCommand: async () => ({ tool, docker_detected: false, warnings: [] }),
    };
    const store = new AgentToolsStore(api);
    const settings = stubSettings();
    await settings.store.load();
    const section = new AgentsSection({ store, settings: settings.store, modalContainer: document.body });
    document.body.appendChild(section.element);
    section.activate();
    for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
    const line = section.element.querySelector<HTMLElement>(".chappa-agent-protection")!;
    expect(line.textContent).toBe("not protected: permission checks are off");
    expect(line.style.display).toBe("");
    expectFixed(line);
    expect(line.style.color).toBe(canon(SECURITY.muted));
    expect(contrastRatio(SECURITY.muted, SECURITY.card)!).toBeGreaterThanOrEqual(4.5);
    section.dispose();
  });

  it("the broker approval window and its scope step keep the fixed palette", async () => {
    const api = new FakeBroker();
    const opts = { api, gateOff: false, windowMinutes: 5, focused: () => true };
    void openBrokerAsk(fakeAsk({ highlight: true }), opts);
    const box = document.querySelector<HTMLElement>("[data-role=brokerAsk]")!;
    expectFixed(box.parentElement!);
    expectColours(box, SECURITY.text, SECURITY.surface);
    const say = box.querySelector<HTMLElement>("[data-role=brokerSay]")!;
    expect(say.style.color).toBe(canon(SECURITY.warn));
    expect(contrastRatio(SECURITY.warn, SECURITY.surface)!).toBeGreaterThanOrEqual(4.5);
    const tag = box.querySelector<HTMLElement>("[data-role=brokerKind]")!;
    expectColours(tag, SECURITY.warn, SECURITY.unprotectedBg);
    const agentLabel = box.querySelector<HTMLElement>("[data-role=brokerAgentSays]")!.firstElementChild as HTMLElement;
    expect(agentLabel.style.color).toBe(canon(SECURITY.notice));
    expect(contrastRatio(SECURITY.notice, SECURITY.surface)!).toBeGreaterThanOrEqual(4.5);
    box.querySelector<HTMLButtonElement>("[data-role=brokerAlwaysAllow]")!.click();
    await new Promise((r) => setTimeout(r, 0));
    expectFixed(box.parentElement!);
    const warning = box.querySelector<HTMLElement>("[data-role=brokerLoosenWarning]")!;
    expectColours(warning, SECURITY.unprotectedFg, SECURITY.unprotectedBg);
    document.body.replaceChildren();
    void openBrokerAsk(fakeAsk({ highlight: false }), opts);
    const plain = document.querySelector<HTMLElement>("[data-role=brokerKind]")!;
    expectColours(plain, SECURITY.accent, SECURITY.accentBg);
  });
});

/** An element carrying one CSS string, to read it back the way jsdom
 *  serialises it. */
class GateSectionProbe {
  readonly el = document.createElement("div");
  constructor(css: string) {
    this.el.style.cssText = css;
  }
  get attr(): string | null {
    return this.el.getAttribute("style");
  }
}
