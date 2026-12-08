// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { ActionsCell, type CellTarget, type SourceViewDeps } from "./view_common";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const ok: ipc.ActionVerdictDto = { enabled: true, reason: null, hidden: false, cwd: null, tool: null };

function endpoint(id: string, label: string, over: Partial<ipc.SourceActionDto["verdict"]> = {}): ipc.SourceActionDto {
  return { action: { kind: "endpoint", id, label, mutates: false, confirm: null, params: null, note: null }, verdict: { ...ok, ...over }, needsPrompt: false };
}

function deps(list: ipc.SourceActionDto[]): SourceViewDeps {
  return {
    actions: vi.fn(async () => list),
    run: vi.fn(async () => ({ kind: "done", message: "ok" }) as ipc.ActionOutcomeDto),
    openLink: vi.fn(async () => {}),
    onClose: vi.fn(),
    say: vi.fn(),
    now: () => 0,
  };
}

// An item's slot buttons: Activate first, its variants tucked under it.
const slot = (): ipc.SourceActionDto[] => [
  endpoint("activate", "Activate in slot 0"),
  endpoint("activate-no-save", "Activate in slot 0 without saving"),
  endpoint("bind", "Bind to slot 0 without Up", { enabled: false, reason: "busy" }),
  endpoint("archive", "Archive"),
];
const target = (menus?: Record<string, string>): CellTarget => ({
  sourceId: "st",
  sourceLabel: "Stack",
  view: "work",
  key: "ABC-1",
  ...(menus ? { menus } : {}),
});
const MENUS = { "activate-no-save": "activate", bind: "activate" };

function mounted(cell: ActionsCell): HTMLElement {
  document.body.appendChild(cell.el);
  return cell.el;
}

const key = (el: Element, k: string): boolean => el.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));

afterEach(() => {
  document.body.textContent = "";
});

describe("an action's ▾ menu", () => {
  it("one primary button with a ▾; the tucked actions only in its menu; the rest unchanged", async () => {
    const cell = new ActionsCell(deps(slot()));
    const el = mounted(cell);
    cell.load([target(MENUS)], "st:1");
    await FLUSH();
    const bar = [...el.children].map((c) => (c.classList.contains("chappa-sv-split") ? "split" : (c as HTMLElement).dataset.action));
    expect(bar).toEqual(["split", "archive"]);
    const split = el.querySelector<HTMLElement>(".chappa-sv-split")!;
    expect([split.getAttribute("role"), split.getAttribute("aria-label")]).toEqual(["group", "Activate in slot 0"]);
    const [primary, toggle] = [...split.querySelectorAll<HTMLButtonElement>(":scope > button")];
    expect(primary.dataset.action).toBe("activate");
    expect([toggle.textContent, toggle.getAttribute("aria-haspopup"), toggle.getAttribute("aria-expanded"), toggle.getAttribute("aria-label")]).toEqual([
      "▾",
      "menu",
      "false",
      "More ways to Activate in slot 0",
    ]);
    const menu = split.querySelector<HTMLElement>('[role="menu"]')!;
    expect(menu.hidden).toBe(true);
    const items = [...menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
    expect(items.map((b) => [b.dataset.action, b.disabled, b.title])).toEqual([
      ["activate-no-save", false, "Ask the source to do this"],
      ["bind", true, "busy"],
    ]);
  });

  it("is reached by keyboard: ↓ or a click opens it on its first live entry, ↑ ↓ move, Escape closes it back to the ▾", async () => {
    const cell = new ActionsCell(deps([...slot(), endpoint("bind-2", "Bind later")]));
    const el = mounted(cell);
    cell.load([target({ ...MENUS, "bind-2": "activate" })], "st:1");
    await FLUSH();
    const toggle = el.querySelector<HTMLButtonElement>(".chappa-sv-more")!;
    const menu = el.querySelector<HTMLElement>('[role="menu"]')!;
    toggle.focus();
    key(toggle, "ArrowDown");
    expect(menu.hidden).toBe(false);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect((document.activeElement as HTMLElement).dataset.action).toBe("activate-no-save");
    // The disabled entry is skipped.
    key(document.activeElement!, "ArrowDown");
    expect((document.activeElement as HTMLElement).dataset.action).toBe("bind-2");
    key(document.activeElement!, "ArrowDown");
    expect((document.activeElement as HTMLElement).dataset.action).toBe("activate-no-save");
    key(document.activeElement!, "ArrowUp");
    expect((document.activeElement as HTMLElement).dataset.action).toBe("bind-2");
    // Escape closes the menu only: the page behind does not see it.
    const behind = vi.fn();
    document.addEventListener("keydown", behind);
    key(document.activeElement!, "Escape");
    document.removeEventListener("keydown", behind);
    expect(behind).not.toHaveBeenCalled();
    expect(menu.hidden).toBe(true);
    expect(document.activeElement).toBe(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    // A click opens it too, and a click elsewhere closes it.
    toggle.click();
    expect(menu.hidden).toBe(false);
    document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(menu.hidden).toBe(true);
  });

  it("choosing an entry closes the menu and runs that action, not the primary", async () => {
    const d = deps(slot());
    const cell = new ActionsCell(d);
    const el = mounted(cell);
    cell.load([target(MENUS)], "st:1");
    await FLUSH();
    el.querySelector<HTMLButtonElement>(".chappa-sv-more")!.click();
    el.querySelector<HTMLButtonElement>('[data-action="activate-no-save"]')!.click();
    await FLUSH();
    expect(el.querySelector<HTMLElement>('[role="menu"]')!.hidden).toBe(true);
    expect(d.run).toHaveBeenCalledTimes(1);
    expect(d.run).toHaveBeenCalledWith("st", "work", "ABC-1", "activate-no-save", false, null);
  });

  it("when the primary is not offered, what was tucked under it is drawn as buttons of its own", async () => {
    const cell = new ActionsCell(deps(slot().filter((e) => e.action.id !== "activate")));
    const el = mounted(cell);
    cell.load([target(MENUS)], "st:1");
    await FLUSH();
    expect(el.querySelector(".chappa-sv-split")).toBeNull();
    expect([...el.querySelectorAll<HTMLButtonElement>(".chappa-sv-action")].map((b) => b.dataset.action)).toEqual(["activate-no-save", "bind", "archive"]);
  });

  it("without menus the bar is flat, as before", async () => {
    const cell = new ActionsCell(deps(slot()));
    const el = mounted(cell);
    cell.load([target()], "st:1");
    await FLUSH();
    expect(el.querySelector(".chappa-sv-split")).toBeNull();
    expect([...el.querySelectorAll<HTMLButtonElement>(".chappa-sv-action")].map((b) => b.dataset.action)).toEqual(["activate", "activate-no-save", "bind", "archive"]);
  });
});

describe("a stack's custom actions", () => {
  const stackActions = (): ipc.SourceActionDto[] => [
    endpoint("up", "Bring up"),
    endpoint("action:pull", "Pull images"),
    endpoint("down", "Take down"),
    endpoint("action:reseed", "Reseed", { enabled: false, reason: "busy" }),
    endpoint("db:action:wipe", "Wipe db"),
  ];
  const onStack: CellTarget = { sourceId: "st", sourceLabel: "Stack", view: "environment", key: null };

  it("go in one Actions ▾ menu where the first would be, the verbs unchanged", async () => {
    const d = deps(stackActions());
    const cell = new ActionsCell(d);
    const el = mounted(cell);
    cell.load([onStack], "st:1");
    await FLUSH();
    const bar = [...el.children].map((c) => (c.classList.contains("chappa-sv-split") ? "menu" : (c as HTMLElement).dataset.action));
    expect(bar).toEqual(["up", "menu", "down"]);
    const toggle = el.querySelector<HTMLButtonElement>(".chappa-sv-split > button")!;
    expect([toggle.textContent, toggle.getAttribute("aria-label"), toggle.getAttribute("aria-haspopup")]).toEqual(["Actions ▾", "Actions", "menu"]);
    const items = [...el.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
    expect(items.map((b) => [b.dataset.action, b.textContent, b.disabled])).toEqual([
      ["action:pull", "Pull images", false],
      ["action:reseed", "Reseed", true],
      ["db:action:wipe", "Wipe db", false],
    ]);
    toggle.click();
    items[0].click();
    await FLUSH();
    expect(d.run).toHaveBeenCalledWith("st", "environment", null, "action:pull", false, null);
  });

  it("on a work item's page too; on a component's row they stay buttons of the row", async () => {
    const cell = new ActionsCell(deps([endpoint("archive", "Archive"), endpoint("action:pull", "Pull images")]));
    const el = mounted(cell);
    cell.load([target()], "st:1");
    await FLUSH();
    expect(el.querySelector(".chappa-sv-split > button")!.textContent).toBe("Actions ▾");

    const row = new ActionsCell(deps([endpoint("restart", "Restart"), endpoint("action:reindex", "Reindex")]));
    const rowEl = mounted(row);
    row.load([{ sourceId: "st", sourceLabel: "Stack", view: "environment", key: "api" }], "st:1");
    await FLUSH();
    expect(rowEl.querySelector(".chappa-sv-split")).toBeNull();
    expect([...rowEl.querySelectorAll<HTMLButtonElement>(".chappa-sv-action")].map((b) => b.dataset.action)).toEqual(["restart", "action:reindex"]);
  });

  it("an id that only looks like one is drawn as itself", async () => {
    const cell = new ActionsCell(deps([endpoint("transaction:pull", "Pull"), endpoint("action:", "Empty"), endpoint("actions:pull", "Plural")]));
    const el = mounted(cell);
    cell.load([onStack], "st:1");
    await FLUSH();
    expect(el.querySelector(".chappa-sv-split")).toBeNull();
  });
});
