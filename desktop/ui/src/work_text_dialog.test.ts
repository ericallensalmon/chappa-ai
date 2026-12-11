// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type * as ipc from "./ipc";
import { setPlatform } from "./platform";
import type { WorkTextRow, WorkTextSource } from "./sources/work_text";
import { WorkTextDialog, type WorkTextDialogDeps } from "./work_text_dialog";
import { readHotkey } from "./work_text_hotkey";

const SOURCE = {
  id: "trk",
  label: "Tracker",
  trusted: true,
  trust: { linkHosts: ["tracker.example"] },
  issueKeys: { pattern: "[A-Z]{2,5}-\\d{1,6}", url: "https://tracker.example/browse/{key}", host: "tracker.example" },
} as unknown as WorkTextSource;

const ROW: WorkTextRow = { id: "trk|ABC-12", key: "ABC-12", sourceId: "trk", title: "Fix login", url: "https://tracker.example/browse/ABC-12" };

const CLAUDE = { id: 3, name: "claude", tool_type: "claude", enabled: true } as ipc.AgentToolDto;
const CODEX = { id: 4, name: "codex", tool_type: "codex", enabled: true } as ipc.AgentToolDto;

const ev = (seq: number, kind: ipc.AgentEventKind, payload: Record<string, unknown> = {}): ipc.AgentEventDto => ({ id: 9, seq, ts: seq, kind, payload });

function makeDeps(over: Partial<WorkTextDialogDeps> = {}): WorkTextDialogDeps & { [K in "openLink" | "showInWork" | "searchWork" | "draftReply" | "agentEvents" | "closeAgent" | "copyText" | "say"]: ReturnType<typeof vi.fn> } {
  return {
    sources: () => [SOURCE],
    rows: () => [ROW],
    openLink: vi.fn(async () => {}),
    showInWork: vi.fn(() => true),
    searchWork: vi.fn(),
    agentTools: async () => [CLAUDE, CODEX],
    draftReply: vi.fn(async () => ({ process_id: 9 })),
    agentEvents: vi.fn(async () => [ev(1, "turn_started"), ev(2, "turn_ended", { result: "SUMMARY: Asks about the login fix.\nREPLY: It ships Friday." })]),
    closeAgent: vi.fn(async () => null),
    copyText: vi.fn(async () => {}),
    say: vi.fn(),
    now: () => 0,
    wait: async () => {},
    ...over,
  } as never;
}

const flush = async (): Promise<void> => {
  for (let i = 0; i < 10; i++) await Promise.resolve();
};

let dialog: WorkTextDialog | null = null;
beforeEach(() => {
  setPlatform("other");
  window.localStorage.clear();
});
afterEach(() => {
  dialog?.close();
  dialog = null;
  setPlatform(null);
});

const q = <T extends Element = HTMLElement>(sel: string): T | null => document.querySelector<T>(sel) as T | null;
const qa = (sel: string): HTMLElement[] => [...document.querySelectorAll<HTMLElement>(sel)];
const click = (el: Element | null): void => {
  if (!el) throw new Error("no element");
  (el as HTMLElement).click();
};

describe("start work from text: the dialog", () => {
  it("shows each item the text names with its source and its link host first, and opens nothing by itself", async () => {
    const deps = makeDeps();
    dialog = new WorkTextDialog(deps, "Hey, any news on https://tracker.example/browse/ABC-12 ? Also XY-7.");
    await flush();
    const refs = qa(".chappa-ftx-ref");
    expect(refs.map((r) => r.dataset.key)).toEqual(["ABC-12", "XY-7"]);
    expect(refs[0].querySelector(".chappa-ftx-src")!.textContent).toBe("Tracker · Fix login");
    const link = refs[0].querySelector(".chappa-ftx-link")!;
    expect(link.firstElementChild!.className).toBe("chappa-ftx-host");
    expect(link.firstElementChild!.textContent).toBe("tracker.example");
    expect(link.textContent).toBe("tracker.example /browse/ABC-12");
    // Only a loaded item can be shown in Work.
    expect(refs[0].querySelector(".chappa-ftx-show")).not.toBeNull();
    expect(refs[1].querySelector(".chappa-ftx-show")).toBeNull();
    expect(deps.openLink).not.toHaveBeenCalled();
    expect(deps.showInWork).not.toHaveBeenCalled();
    expect(deps.draftReply).not.toHaveBeenCalled();
  });

  it("a click opens the item's link through the checked opener, or shows it in Work", async () => {
    const deps = makeDeps();
    dialog = new WorkTextDialog(deps, "ABC-12");
    click(q(".chappa-ftx-ref .chappa-ftx-open"));
    expect(deps.openLink).toHaveBeenCalledWith("trk", "https://tracker.example/browse/ABC-12");
    click(q(".chappa-ftx-ref .chappa-ftx-show"));
    expect(deps.showInWork).toHaveBeenCalledWith("trk|ABC-12");
    expect(dialog.isOpen).toBe(false);
  });

  it("text without a key offers a search of the work sources", async () => {
    const deps = makeDeps();
    dialog = new WorkTextDialog(deps, "The export button does nothing\nsince this morning");
    expect(qa(".chappa-ftx-ref")).toHaveLength(0);
    const search = q(".chappa-ftx-search")!;
    expect(search.textContent).toContain("The export button does nothing");
    click(search);
    expect(deps.searchWork).toHaveBeenCalledWith("The export button does nothing");
  });

  it("finds again as the text is edited", () => {
    dialog = new WorkTextDialog(makeDeps(), "nothing here");
    const input = q<HTMLTextAreaElement>(".chappa-ftx-input")!;
    input.value = "now DE-4";
    input.dispatchEvent(new Event("input"));
    expect(qa(".chappa-ftx-ref").map((r) => r.dataset.key)).toEqual(["DE-4"]);
  });

  it("drafts a reply with the picked tool, shows summary and reply editable, closes the agent, and sends nothing", async () => {
    const deps = makeDeps();
    dialog = new WorkTextDialog(deps, "When does the login fix ship?");
    await flush();
    const select = q<HTMLSelectElement>(".chappa-ftx select")!;
    // Only a tool whose CLI reads the text from standard input is offered.
    expect([...select.options].map((o) => o.value)).toEqual(["3"]);
    await dialog.startDraft();
    expect(deps.draftReply).toHaveBeenCalledWith(3, "When does the login fix ship?");
    expect(q(".chappa-ftx-summary")!.textContent).toBe("Asks about the login fix.");
    const reply = q<HTMLTextAreaElement>(".chappa-ftx-reply")!;
    expect(reply.value).toBe("It ships Friday.");
    expect(q<HTMLElement>(".chappa-ftx-draft")!.hidden).toBe(false);
    expect(deps.closeAgent).toHaveBeenCalledWith(9);
    reply.value = "It ships Friday, promise.";
    click(q(".chappa-ftx-copy"));
    expect(deps.copyText).toHaveBeenCalledWith("It ships Friday, promise.");
    // The only thing that left the dialog is the clipboard write the
    // person clicked; nothing opened, nothing was sent.
    expect(deps.openLink).not.toHaveBeenCalled();
  });

  it("a draft that fails says why, and one still running stops when the dialog closes", async () => {
    const failing = makeDeps({ agentEvents: vi.fn(async () => [ev(1, "error", { message: "not signed in" })]) as never });
    dialog = new WorkTextDialog(failing, "hello");
    await flush();
    await dialog.startDraft();
    expect(q(".chappa-ftx-status")!.textContent).toContain("not signed in");
    expect(q<HTMLElement>(".chappa-ftx-draft")!.hidden).toBe(true);
    dialog.close();

    let release: () => void = () => {};
    const slow = makeDeps({
      agentEvents: vi.fn(async () => [ev(1, "turn_started")]) as never,
      wait: () =>
        new Promise<void>((r) => {
          release = () => r();
        }),
    });
    dialog = new WorkTextDialog(slow, "hello");
    await flush();
    const running = dialog.startDraft();
    await flush();
    dialog.close();
    expect(slow.closeAgent).toHaveBeenCalledWith(9);
    release();
    await running;
  });

  it("sets and clears its hotkey, refusing an app chord", async () => {
    dialog = new WorkTextDialog(makeDeps(), "");
    const set = qa(".chappa-ftx-foot .chappa-ftx-btn")[0];
    expect(set.textContent).toBe("Set…");
    click(set);
    document.dispatchEvent(new KeyboardEvent("keydown", { code: "KeyT", key: "t", ctrlKey: true, shiftKey: true }));
    expect(readHotkey()).toBeNull();
    document.dispatchEvent(new KeyboardEvent("keydown", { code: "KeyK", key: "k", ctrlKey: true, shiftKey: true }));
    expect(readHotkey()).toBe("Mod+Shift+K");
    expect(set.textContent).toBe("Ctrl+Shift+K");
  });
});
