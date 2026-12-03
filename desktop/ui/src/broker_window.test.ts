// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import { BrokerAsks } from "./broker_asks";
import { FakeBroker, fakeAsk, fakeState } from "./broker_fake";
import {
  AGENT_SAYS,
  GUESS_TEXT,
  KEY_HINT,
  LOOSEN_WARNING,
  exactText,
  openBrokerAsk,
  shownWord,
  type BrokerAskOptions,
} from "./broker_window";
import type * as ipc from "./ipc";
import { GateIndicators } from "./touch_gate";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

function q<T extends HTMLElement = HTMLElement>(role: string): T | null {
  return document.querySelector<T>(`[data-role=${role}]`);
}

function opts(api: FakeBroker, over: Partial<BrokerAskOptions> = {}): BrokerAskOptions {
  return { api, gateOff: false, windowMinutes: 5, focused: () => true, ...over };
}

function click(role: string): void {
  q<HTMLButtonElement>(role)!.click();
}

afterEach(() => {
  document.body.replaceChildren();
});

describe("broker approval window", () => {
  it("shows the sentence and kind, service and layer, who asked, the agent's reason marked unverified, and the exact call folded", () => {
    const api = new FakeBroker();
    void openBrokerAsk(fakeAsk(), opts(api));
    const box = q("brokerAsk")!;
    const roles = [...box.querySelectorAll<HTMLElement>("[data-role]")].map((e) => e.dataset.role);
    const order = ["brokerSay", "brokerMeta", "brokerActor", "brokerAgentSays", "brokerExact"];
    expect(order.map((r) => roles.indexOf(r))).toEqual([...order.map((r) => roles.indexOf(r))].sort((a, b) => a - b));
    expect(q("brokerKind")!.textContent).toBe("change");
    expect(q("brokerSay")!.textContent).toBe("changeMerge pull request #12");
    expect(q("brokerMeta")!.textContent).toBe("forge · HTTP · the project's shared policy");
    expect(q("brokerActor")!.textContent).toBe("Asked by agent 3 (claude) · project shop");
    const says = q("brokerAgentSays")!;
    expect(says.firstElementChild!.textContent).toBe(AGENT_SAYS);
    expect(says.textContent).toContain("unverified");
    expect(says.lastElementChild!.textContent).toBe("The checks passed, so I am merging it.");
    const exact = q<HTMLDetailsElement>("brokerExact")!;
    expect(exact.open).toBe(false);
    expect(q("brokerExactText")!.textContent).toBe("PUT /repos/shop/pulls/12/merge");
    expect(q("brokerGuess")).toBeNull();
  });

  it("the agent's reason is never shown as the description, and an ask without one shows no reason block", () => {
    const api = new FakeBroker();
    void openBrokerAsk(fakeAsk({ agentReason: undefined }), opts(api));
    expect(q("brokerAgentSays")).toBeNull();
    expect(q("brokerAsk")!.textContent).not.toContain("unverified");
  });

  it("a guessed description is marked as a guess and its exact call is unfolded", () => {
    const api = new FakeBroker();
    void openBrokerAsk(fakeAsk({ guess: true, layer: "unknown", say: "Change: PUT to merge request 12 on host" }), opts(api));
    expect(q("brokerGuess")!.textContent).toBe(GUESS_TEXT);
    expect(q<HTMLDetailsElement>("brokerExact")!.open).toBe(true);
    expect(q("brokerMeta")!.textContent).toContain("not in your policy");
  });

  it("delete, force, merge and admin calls carry the warning tone; ordinary calls do not", () => {
    const api = new FakeBroker();
    void openBrokerAsk(fakeAsk({ highlight: true, kind: "delete" }), opts(api));
    expect(q("brokerKind")!.dataset.highlight).toBe("true");
    expect(q("brokerSay")!.dataset.highlight).toBe("true");
    const warnColour = q("brokerKind")!.style.color;
    document.body.replaceChildren();
    void openBrokerAsk(fakeAsk({ highlight: false, kind: "read", say: "List pull requests" }), opts(api));
    expect(q("brokerKind")!.dataset.highlight).toBeUndefined();
    expect(q("brokerSay")!.dataset.highlight).toBeUndefined();
    expect(q("brokerKind")!.style.color).not.toBe(warnColour);
    expect(q("brokerKind")!.textContent).toBe("read");
  });

  it("nothing from the broker or the agent is drawn as markup", () => {
    const api = new FakeBroker();
    const evil = '<img src=x onerror="alert(1)"><b>bold</b>';
    void openBrokerAsk(
      fakeAsk({
        say: evil,
        service: evil,
        agentReason: evil,
        actor: { kind: "agent", label: evil, project: evil },
        exact: { argv: ["tool", evil] },
        transport: "cli",
      }),
      opts(api),
    );
    const box = q("brokerAsk")!;
    expect(box.querySelector("img")).toBeNull();
    expect(box.querySelector("b")).toBeNull();
    expect(q("brokerSay")!.textContent).toContain(evil);
    expect(q("brokerAgentSays")!.textContent).toContain(evil);
  });

  it("the exact command shows each word's boundaries and control characters as glyphs", () => {
    expect(shownWord("plain")).toBe("plain");
    expect(shownWord("two words")).toBe('"two words"');
    expect(shownWord("")).toBe('""');
    expect(shownWord("a\nb")).toBe("a␊b");
    expect(shownWord("x‮y")).toBe('"x\\\\u{202e}y"');
    expect(exactText({ argv: ["git", "push", "--force", "origin main"] })).toBe('git push --force "origin main"');
    expect(exactText({ method: "DELETE", path: "/a\r/b" })).toBe("DELETE /a␍/b");
  });

  it("under the administrator's Unprotected policy approving is a plain confirm with no key wording", () => {
    const api = new FakeBroker();
    // Gate on: the key is named.
    void openBrokerAsk(fakeAsk(), opts(api, { gateOff: false }));
    expect(q("brokerKeyHint")!.textContent).toBe(KEY_HINT);
    click("brokerAlwaysAllow");
    expect(q("brokerAsk")!.textContent).toMatch(/security key/);
    document.body.replaceChildren();
    // Gate off: the same window says nothing about a key, in either step.
    void openBrokerAsk(fakeAsk(), opts(api, { gateOff: true }));
    expect(q("brokerKeyHint")).toBeNull();
    expect(q("brokerAsk")!.textContent).not.toMatch(/key|touch|Hello/i);
    expect(q("brokerOnce")!.textContent).toBe("Approve once");
    expect(q("brokerDeny")!.textContent).toBe("Deny");
    click("brokerAlwaysAllow");
    expect(q("brokerAsk")!.textContent).not.toMatch(/key|touch|Hello/i);
  });

  it("the approval window does not open while the app's window is not focused", async () => {
    const api = new FakeBroker();
    const result = await openBrokerAsk(fakeAsk(), opts(api, { focused: () => false }));
    expect(result).toBeNull();
    expect(q("brokerAsk")).toBeNull();
    expect(api.called("decide")).toEqual([]);
  });

  it("Approve once, Approve for N minutes and Deny each send their decision once", async () => {
    for (const [role, decision] of [
      ["brokerOnce", "once"],
      ["brokerWindow", "window"],
      ["brokerDeny", "deny"],
    ] as const) {
      const api = new FakeBroker();
      const done = openBrokerAsk(fakeAsk(), opts(api));
      expect(q("brokerWindow")!.textContent).toBe("Approve for 5 min");
      click(role);
      click(role);
      expect(await done).toBe(decision);
      expect(api.called("decide")).toEqual([{ cmd: "decide", args: ["ask-1", decision, undefined] }]);
      expect(q("brokerAsk")).toBeNull();
    }
  });

  it("without an approval window the window offers no Approve for N minutes", () => {
    void openBrokerAsk(fakeAsk(), opts(new FakeBroker(), { windowMinutes: 0 }));
    expect(q("brokerWindow")).toBeNull();
    expect(q("brokerOnce")).not.toBeNull();
  });

  it("Later and Escape close the window and leave the call waiting", async () => {
    const api = new FakeBroker();
    const done = openBrokerAsk(fakeAsk(), opts(api));
    click("brokerLater");
    expect(await done).toBeNull();
    const again = openBrokerAsk(fakeAsk(), opts(api));
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(await again).toBeNull();
    expect(api.called("decide")).toEqual([]);
  });

  it("a stray Enter answers nothing: focus sits on the window, not a button", () => {
    const api = new FakeBroker();
    void openBrokerAsk(fakeAsk(), opts(api));
    expect(document.activeElement).toBe(q("brokerAsk"));
  });

  it("Always allow asks the scope and shows the rule in plain words with the loosening warning before saving", async () => {
    const api = new FakeBroker();
    const done = openBrokerAsk(fakeAsk(), opts(api));
    click("brokerAlwaysAllow");
    const confirm = q<HTMLButtonElement>("brokerScopeConfirm")!;
    // Nothing is saved, and confirming is not possible, before the rule is shown.
    expect(confirm.disabled).toBe(true);
    expect(api.called("decide")).toEqual([]);
    expect(q("brokerLoosenWarning")!.textContent).toBe(LOOSEN_WARNING);
    await FLUSH();
    expect(q<HTMLInputElement>("brokerScope-exact")!.checked).toBe(true);
    expect(q("brokerPreviewSay")!.textContent).toBe("Merge pull request #12");
    expect(q("brokerPreviewRule")!.textContent).toBe("PUT /repos/shop/pulls/12/merge");
    expect(confirm.disabled).toBe(false);
    const shape = q<HTMLInputElement>("brokerScope-shape")!;
    shape.checked = true;
    shape.dispatchEvent(new Event("change"));
    expect(confirm.disabled).toBe(true);
    await FLUSH();
    expect(q("brokerPreviewSay")!.textContent).toBe("Merge any pull request in shop");
    expect(api.called("previewAlways").map((c) => c.args)).toEqual([
      ["ask-1", "exact"],
      ["ask-1", "shape"],
    ]);
    expect(api.called("decide")).toEqual([]);
    confirm.click();
    expect(await done).toBe("always-allow");
    expect(api.called("decide")).toEqual([{ cmd: "decide", args: ["ask-1", "always-allow", "shape"] }]);
  });

  it("Always deny asks the scope too and saves a tightening without the loosening warning", async () => {
    const api = new FakeBroker();
    const done = openBrokerAsk(fakeAsk(), opts(api));
    click("brokerAlwaysDeny");
    expect(q("brokerLoosenWarning")).toBeNull();
    expect(q("brokerKeyHint")).toBeNull();
    await FLUSH();
    click("brokerScopeConfirm");
    expect(await done).toBe("always-deny");
    expect(api.called("decide")).toEqual([{ cmd: "decide", args: ["ask-1", "always-deny", "exact"] }]);
  });

  it("a slower preview for the other scope does not land under the chosen one", async () => {
    const api = new FakeBroker();
    let releaseExact: (() => void) | null = null;
    const real = api.previewAlways.bind(api);
    api.previewAlways = (id, scope) =>
      scope === "exact"
        ? new Promise<ipc.BrokerPreviewDto>((r) => {
            releaseExact = () => void real(id, scope).then(r);
          })
        : real(id, scope);
    void openBrokerAsk(fakeAsk(), opts(api));
    click("brokerAlwaysAllow");
    const shape = q<HTMLInputElement>("brokerScope-shape")!;
    shape.checked = true;
    shape.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(q("brokerPreviewSay")!.textContent).toBe("Merge any pull request in shop");
    releaseExact!();
    await FLUSH();
    await FLUSH();
    expect(q("brokerPreviewSay")!.textContent).toBe("Merge any pull request in shop");
  });

  it("the scope step leaves through its top-left back arrow without deciding", async () => {
    const api = new FakeBroker();
    void openBrokerAsk(fakeAsk(), opts(api));
    click("brokerAlwaysAllow");
    const back = q<HTMLButtonElement>("brokerScopeBack")!;
    const header = back.parentElement!;
    expect(header.firstElementChild).toBe(back);
    expect(back.getAttribute("aria-label")).toBe("Back to the request");
    back.click();
    expect(q("brokerScopeConfirm")).toBeNull();
    expect(q("brokerSay")).not.toBeNull();
    expect(api.called("decide")).toEqual([]);
  });

  it("a cancelled key prompt or a refusal leaves the call waiting and says why", async () => {
    const api = new FakeBroker();
    api.decideAnswer = () => {
      throw new Error("cancelled");
    };
    const done = openBrokerAsk(fakeAsk(), opts(api));
    click("brokerOnce");
    await FLUSH();
    expect(q("brokerAsk")).not.toBeNull();
    expect(q("brokerError")!.textContent).toBe("Not approved: the key prompt was cancelled.");
    expect(q<HTMLButtonElement>("brokerOnce")!.disabled).toBe(false);
    api.decideAnswer = () => {
      // The command rejects with the broker's text, as Tauri hands it on.
      throw "that call is no longer waiting";
    };
    click("brokerOnce");
    await FLUSH();
    expect(q("brokerError")!.textContent).toBe("that call is no longer waiting");
    click("brokerLater");
    expect(await done).toBeNull();
  });
});

describe("waiting broker calls", () => {
  it("a call that starts waiting is announced, never opened by itself, and opens from the waiting list", async () => {
    const api = new FakeBroker(fakeState(), [fakeAsk()]);
    const asks = new BrokerAsks(api, () => true);
    const announced: string[] = [];
    asks.onNew((a) => announced.push(a.id));
    const indicators = new GateIndicators(
      { approve: vi.fn(async () => {}), cancel: vi.fn(async () => {}), dismiss: vi.fn(async () => {}) },
      asks,
    );
    await asks.start();
    expect(announced).toEqual(["ask-1"]);
    expect(q("brokerAsk")).toBeNull();
    const pill = q("gateWaiting")!;
    expect(pill.style.display).toBe("");
    expect(pill.textContent).toBe("1 approval waiting");
    // The same call again is not announced twice.
    api.emitPendingChanged();
    await FLUSH();
    expect(announced).toEqual(["ask-1"]);
    expect(q("brokerAsk")).toBeNull();
    // The person picks it from the list: now the window opens.
    await indicators.openList();
    const row = q("brokerPending")!;
    expect(row.textContent).toContain("Merge pull request #12");
    row.querySelector<HTMLButtonElement>("[data-role=brokerReview]")!.click();
    await FLUSH();
    expect(q("brokerAsk")).not.toBeNull();
    expect(q("gateList")).toBeNull();
    click("brokerOnce");
    await FLUSH();
    await FLUSH();
    expect(q("brokerAsk")).toBeNull();
    expect(pill.style.display).toBe("none");
  });

  it("the waiting list does not open the window while the app's window is not focused", async () => {
    const api = new FakeBroker(fakeState(), [fakeAsk()]);
    const asks = new BrokerAsks(api, () => false);
    await asks.start();
    expect(await asks.open("ask-1")).toBeNull();
    expect(q("brokerAsk")).toBeNull();
  });

  it("the window takes the gate's state: under the Unprotected policy it says nothing about a key", async () => {
    const api = new FakeBroker(fakeState({ gateOff: true }), [fakeAsk()]);
    const asks = new BrokerAsks(api, () => true);
    await asks.start();
    void asks.open("ask-1");
    await FLUSH();
    expect(q("brokerAsk")).not.toBeNull();
    expect(q("brokerKeyHint")).toBeNull();
    // And a second open while one is showing does not stack another.
    expect(await asks.open("ask-1")).toBeNull();
    expect(document.querySelectorAll("[data-role=brokerAsk]").length).toBe(1);
  });
});
