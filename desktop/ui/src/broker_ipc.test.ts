// @vitest-environment jsdom
/// <reference types="node" />
// The window against the broker's real answers: `broker_ipc.json` is
// written by the Rust test `src-tauri/tests/broker_ipc.rs` from a real
// broker (real gate, software authenticator), so the shapes here are the
// commands' own, not a fake's guess. A change of shape on the Rust side
// fails there until the file is written again, and then fails here until
// the window follows.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>());
vi.mock("@tauri-apps/api/core", () => ({ invoke, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import { realBrokerApi } from "./broker_api";
import { FakeBroker } from "./broker_fake";
import { openBrokerAsk } from "./broker_window";
import { CredentialsSection, INACTIVE_MARK, OVERRIDE_MARK } from "./credentials_section";
import * as ipc from "./ipc";
import { askTouch } from "./touch_gate";

interface Fixture {
  state: ipc.BrokerStateDto;
  pending: ipc.BrokerPendingDto[];
  previewExact: ipc.BrokerPreviewDto;
  previewShape: ipc.BrokerPreviewDto;
  decideOnceRefusal: { prefix: string; request: ipc.GatePendingDto };
  decideAlwaysRefusal: { prefix: string; request: ipc.GatePendingDto };
  decideUnfocusedRefusal: string;
  decideDenied: ipc.BrokerDecideResult;
  audit: ipc.BrokerAuditEntryDto[];
  auditBadSince: string;
}

const FIXTURE: Fixture = JSON.parse(
  readFileSync(join(process.cwd(), "..", "src-tauri", "tests", "fixtures", "broker_ipc.json"), "utf8"),
);

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

function fixtureBroker(): FakeBroker {
  const api = new FakeBroker(structuredClone(FIXTURE.state), structuredClone(FIXTURE.pending));
  api.previews = { exact: FIXTURE.previewExact, shape: FIXTURE.previewShape };
  api.auditValue = structuredClone(FIXTURE.audit);
  return api;
}

function q<T extends HTMLElement = HTMLElement>(role: string, root: ParentNode = document): T | null {
  return root.querySelector<T>(`[data-role="${role}"]`);
}

afterEach(() => {
  document.body.replaceChildren();
  invoke.mockReset();
  ipc.setTouchHandler(null);
});

describe("the broker's real answers in the window", () => {
  it("the approval window draws each waiting call the broker lists", async () => {
    const [merge, close] = FIXTURE.pending;
    const api = fixtureBroker();
    const opts = { api, gateOff: FIXTURE.state.gateOff, windowMinutes: 5, focused: () => true };

    const first = openBrokerAsk(merge, opts);
    expect(q("brokerSay")!.textContent).toContain("Merge pull request #12 in shop/site");
    expect(q("brokerSay")!.dataset.highlight).toBe("true");
    expect(q("brokerKind")!.textContent).toBe("change");
    expect(q("brokerMeta")!.textContent).toBe("forge · HTTP · the project's shared policy");
    expect(q("brokerActor")!.textContent).toBe("Asked by agent 7 (claude) · project shop");
    expect(q("brokerAgentSays")!.textContent).toContain("The checks passed.");
    expect(q("brokerExactText")!.textContent).toBe("PUT /repos/shop/site/pulls/12/merge");
    expect(q("brokerKeyHint")).not.toBeNull();
    q<HTMLButtonElement>("brokerLater")!.click();
    expect(await first).toBeNull();

    const second = openBrokerAsk(close, opts);
    expect(q("brokerSay")!.textContent).toContain("Close work item 42");
    expect(q("brokerMeta")!.textContent).toBe("boards · command line · the project's shared policy");
    expect(q("brokerExactText")!.textContent).toBe("boards item close 42");
    expect(q("brokerAgentSays")).toBeNull();
    q<HTMLButtonElement>("brokerLater")!.click();
    expect(await second).toBeNull();
  });

  it("the scope step shows the broker's own preview of an always-allow", async () => {
    const api = fixtureBroker();
    void openBrokerAsk(FIXTURE.pending[0], { api, gateOff: false, windowMinutes: 0, focused: () => true });
    q<HTMLButtonElement>("brokerAlwaysAllow")!.click();
    await FLUSH();
    expect(q("brokerPreviewSay")!.textContent).toBe(FIXTURE.previewExact.say);
    expect(q("brokerPreviewRule")!.textContent).toBe(FIXTURE.previewExact.rule);
    q<HTMLInputElement>("brokerScope-shape")!.click();
    await FLUSH();
    expect(q("brokerPreviewSay")!.textContent).toBe(FIXTURE.previewShape.say);
    expect(q("brokerPreviewRule")!.textContent).toBe(FIXTURE.previewShape.rule);
  });

  it("an approval that needs the key rejects with the gate's request, the prompt answers it, and the decision is sent again", async () => {
    const request = FIXTURE.decideOnceRefusal.request;
    expect(FIXTURE.decideOnceRefusal.prefix).toBe(ipc.TOUCH_REQUIRED);
    invoke
      .mockRejectedValueOnce(FIXTURE.decideOnceRefusal.prefix + JSON.stringify(request))
      .mockResolvedValueOnce(FIXTURE.decideDenied);
    const handler = vi.fn(async (_r: ipc.GatePendingDto) => {});
    ipc.setTouchHandler(handler);
    const result = await realBrokerApi.decide(FIXTURE.pending[0].id, "once");
    expect(result).toEqual({ ok: true });
    expect(handler).toHaveBeenCalledTimes(1);
    expect(handler.mock.calls[0][0].kind).toBe("broker-call");
    expect(invoke.mock.calls).toEqual([
      ["broker_decide", { id: FIXTURE.pending[0].id, decision: "once" }],
      ["broker_decide", { id: FIXTURE.pending[0].id, decision: "once" }],
    ]);
  });

  it("a refusal from the broker is shown in the window and the call keeps waiting", async () => {
    invoke.mockRejectedValue(FIXTURE.decideUnfocusedRefusal);
    const done = openBrokerAsk(FIXTURE.pending[0], {
      api: realBrokerApi,
      gateOff: false,
      windowMinutes: 0,
      focused: () => true,
    });
    q<HTMLButtonElement>("brokerOnce")!.click();
    await FLUSH();
    await FLUSH();
    expect(q("brokerAsk")).not.toBeNull();
    expect(q("brokerError")!.textContent).toBe(FIXTURE.decideUnfocusedRefusal);
    expect(q<HTMLButtonElement>("brokerOnce")!.disabled).toBe(false);
    q<HTMLButtonElement>("brokerLater")!.click();
    expect(await done).toBeNull();
  });

  it("the key prompt for a broker call and for a loosening says what is being approved", async () => {
    for (const [refusal, verb, words] of [
      [FIXTURE.decideOnceRefusal, "Approve a call to an outside service", "Merge pull request #12 in shop/site"],
      [FIXTURE.decideAlwaysRefusal, "Let agents reach more outside services without asking", "Always allow on forge"],
    ] as const) {
      let approve!: () => void;
      const prompt = askTouch(refusal.request, {
        approve: () => new Promise<void>((r) => (approve = r)),
        cancel: async () => {},
        dismiss: async () => {},
      });
      const box = q("touchPrompt")!;
      expect(box.textContent).toContain(verb);
      expect(box.textContent).toContain(words);
      // Never the raw kind id.
      expect(box.textContent).not.toContain(refusal.request.kind);
      approve();
      await prompt;
    }
  });

  it("Settings ▸ Credentials draws the broker's state: where each service comes from, what does not count, and the options", async () => {
    const api = fixtureBroker();
    const shown: number[] = [];
    const section = new CredentialsSection({
      api,
      confirm: async () => true,
      showTerminal: (id) => shown.push(id),
      // The fixture's stand-in time, so the default period covers it.
      now: () => Date.parse("2026-01-02T04:00:00Z"),
    });
    document.body.appendChild(section.element);
    section.activate();
    await FLUSH();
    await FLUSH();
    const forge = section.element.querySelector<HTMLElement>('[data-service="forge"]')!;
    expect(forge.textContent).toContain("shared with the projects shop, docs");
    expect(q("brokerTokenState", forge)!.textContent).toBe("Token: set");
    expect(q("brokerGit", forge)!.textContent).toBe("git: forge.example.test");
    const boards = section.element.querySelector<HTMLElement>('[data-service="boards"]')!;
    expect(q("brokerLoginState", boards)!.textContent).toBe("Login: not logged in");
    // A project section that does not parse: one row, no name, the reason.
    const broken = q("brokerSectionProblem", section.element)!;
    expect(broken.textContent).toContain("broken");
    expect(broken.textContent).toContain(FIXTURE.state.services.find((s) => s.name === "")!.problem!);
    // A personal service whose approval does not verify says so.
    const mine = section.element.querySelector<HTMLElement>('[data-service="mine"]')!;
    expect(q("brokerServiceProblem", mine)!.textContent).toContain("not approved with your key");
    // An allow override that does not count is not marked as allowing.
    const [allow, deny] = section.element.querySelectorAll<HTMLElement>("[data-role=brokerOverride]");
    expect(q("brokerOverrideInactive", allow)!.textContent).toBe(INACTIVE_MARK);
    expect(allow.textContent).not.toContain(OVERRIDE_MARK);
    expect(allow.textContent).toContain("2026-01-02 03:04 UTC");
    expect(deny.textContent).toContain("Always deny · forge");
    // Options.
    expect(section.element.querySelector<HTMLInputElement>("[data-setting=brokerWaitMinutes]")!.value).toBe("10");
    expect(q("brokerUnknownKeyNote", section.element)!.textContent).toBe("Turning this on asks for your security key.");
    // The audit log: the broker's layers in words, no "null" for a call
    // that never ran.
    const rows = section.element.querySelectorAll<HTMLElement>("[data-role=brokerAuditEntry]");
    expect(rows).toHaveLength(FIXTURE.audit.length);
    expect(rows[0].textContent).toContain("built-in");
    expect(rows[0].textContent).not.toContain("null");
    // Log in shows the terminal the broker started.
    api.loginTerminal = 77;
    boards.querySelector<HTMLButtonElement>("[data-action=brokerLogin]")!.click();
    await FLUSH();
    await FLUSH();
    expect(api.called("login")).toEqual([{ cmd: "login", args: ["boards"] }]);
    expect(shown).toEqual([77]);
  });

  it("the waiting time is sent as a number in the broker's range, and anything else is refused here", async () => {
    const api = fixtureBroker();
    const section = new CredentialsSection({ api, confirm: async () => true });
    document.body.appendChild(section.element);
    section.activate();
    await FLUSH();
    await FLUSH();
    const wait = section.element.querySelector<HTMLInputElement>("[data-setting=brokerWaitMinutes]")!;
    wait.value = "0";
    wait.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.called("setOption")).toEqual([]);
    expect(wait.value).toBe("10");
    wait.value = "25";
    wait.dispatchEvent(new Event("change"));
    await FLUSH();
    await FLUSH();
    expect(api.called("setOption")).toEqual([{ cmd: "setOption", args: ["waitMinutes", 25] }]);
  });

  it("the audit query goes flat, and a time the broker cannot read comes back as its refusal", async () => {
    invoke.mockResolvedValueOnce(FIXTURE.audit).mockRejectedValueOnce(FIXTURE.auditBadSince);
    const since = "2026-01-01T00:00:00.000Z";
    expect(await realBrokerApi.audit({ limit: 200, since, service: "boards" })).toEqual(FIXTURE.audit);
    expect(invoke.mock.calls[0]).toEqual(["broker_audit", { limit: 200, since, service: "boards" }]);
    await expect(realBrokerApi.audit({ limit: 1, since: "yesterday" })).rejects.toBe(FIXTURE.auditBadSince);
  });

  it("log in resolves with the terminal the broker started", async () => {
    invoke.mockResolvedValueOnce(12);
    expect(await realBrokerApi.login("boards")).toBe(12);
    expect(invoke.mock.calls[0]).toEqual(["broker_login", { service: "boards" }]);
  });
});
