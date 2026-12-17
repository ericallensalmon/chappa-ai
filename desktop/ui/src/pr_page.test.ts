// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import type { DiffPageDto, DiffRowDto, OpenedPrDto, PrFileDto, ThreadSetDto } from "./forge_ipc";
import { BACK_ARROW_CLASS } from "./page_header";
import { PrPage, type PrPageApi } from "./pr_page";
import { DIFF_MODE_KEY } from "./pr_page_model";

const FLUSH = () => new Promise((r) => setTimeout(r, 0));

function opened(): OpenedPrDto {
  return {
    id: "s1",
    pr: { kind: "github", host: "github.com", repo: "o/r", number: 7 },
    detail: {
      kind: "github",
      host: "github.com",
      repo: "o/r",
      number: 7,
      title: "Add the widget",
      description: "Adds **it**.\n\n![x](https://example.com/track.png)\n\n<img src=x onerror=alert(1)>",
      state: "open",
      author: "alice",
      sourceBranch: "feature",
      targetBranch: "main",
      headSha: "1".repeat(40),
      targetSha: null,
      reviewers: [{ name: "bob", vote: "approved", required: true, isGroup: false }],
      mergeable: { state: "conflicts", text: "Has conflicts with the target branch" },
      webUrl: "https://github.com/o/r/pull/7",
      created: null,
      updated: null,
    },
    diffAvailable: true,
    base: "b".repeat(40),
    head: "1".repeat(40),
    notes: [],
  };
}

function files(): PrFileDto[] {
  const f = (path: string, over: Partial<PrFileDto> = {}): PrFileDto => ({
    path,
    oldPath: null,
    status: "modified",
    additions: 2,
    deletions: 1,
    binary: false,
    kind: "file",
    oldBlob: "o".repeat(40),
    newBlob: "n".repeat(40),
    viewed: false,
    ...over,
  });
  return [f("src/a.rs"), f("logo.png", { binary: true, additions: null, deletions: null })];
}

const ctx = (o: number, n: number): DiffRowDto => ({ kind: "context", old: o, new: n, text: `line ${n}`, cut: 0 });

function diffRows(): DiffRowDto[] {
  return [
    ...Array.from({ length: 12 }, (_, i) => ctx(i + 1, i + 1)),
    { kind: "removed", old: 13, new: null, text: "old <b>13</b>", cut: 0 },
    { kind: "added", old: null, new: 13, text: "new 13", cut: 0 },
    ctx(14, 14),
  ];
}

function threads(): ThreadSetDto {
  const comment = (body: string) => [{ id: "c", author: "bob", body, created: null }];
  return {
    inline: [
      { id: "t1", path: "src/a.rs", side: "right", line: 13, originalLine: 13, outdated: false, resolved: false, status: null, comments: comment("Why?") },
      { id: "t2", path: "src/a.rs", side: "left", line: 13, originalLine: 13, outdated: false, resolved: false, status: null, comments: comment("Old one") },
    ],
    outdated: [
      { id: "t3", path: "gone.rs", side: "right", line: null, originalLine: 4, outdated: true, resolved: false, status: null, comments: comment("Stale") },
    ],
    general: [{ id: "t4", path: null, side: "right", line: null, originalLine: null, outdated: false, resolved: false, status: null, comments: comment("Overall fine") }],
  };
}

function fakeApi(over: Partial<PrPageApi> = {}): PrPageApi {
  return {
    open: vi.fn(async () => opened()),
    files: vi.fn(async () => files()),
    diff: vi.fn(async (_id: string, path: string, page: number): Promise<DiffPageDto> => {
      if (path === "logo.png") {
        return { path, kind: "binary", oldBlob: null, newBlob: null, firstRow: 0, rows: [], page: 0, pages: 1, totalRows: 0, notes: ["A binary file: named, not shown."] };
      }
      return { path, kind: "text", oldBlob: "o".repeat(40), newBlob: "n".repeat(40), firstRow: page * 15, rows: diffRows(), page, pages: 2, totalRows: 30, notes: [] };
    }),
    threads: vi.fn(async () => threads()),
    checks: vi.fn(async () => [
      { name: "build", state: "success" as const, description: "", kind: "check", blocking: false },
      { name: "test", state: "failure" as const, description: "2 failed", kind: "check", blocking: true },
    ]),
    setViewed: vi.fn(async () => undefined),
    close: vi.fn(async () => undefined),
    ...over,
  };
}

const q = (host: HTMLElement, role: string) => host.querySelector<HTMLElement>(`[data-role="${role}"]`)!;

async function openPage(api = fakeApi()): Promise<{ page: PrPage; api: PrPageApi; closed: { n: number } }> {
  const closed = { n: 0 };
  const page = new PrPage({ api, onClose: () => void closed.n++ });
  document.body.appendChild(page.host);
  await page.open("https://github.com/o/r/pull/7", "PRs");
  await FLUSH();
  await FLUSH();
  return { page, api, closed };
}

function fileRow(page: PrPage, path: string): HTMLButtonElement {
  return page.host.querySelector<HTMLButtonElement>(`.chappa-prv-node[data-path="${path}"]`)!;
}

beforeEach(() => {
  localStorage.clear();
  document.body.textContent = "";
});

describe("the pull request page", () => {
  it("shows the facts, the files and the overview, the forge's text as text", async () => {
    const { page } = await openPage();
    expect(page.host.querySelector(".chappa-page-title")?.textContent).toBe("#7 Add the widget");
    const facts = q(page.host, "facts");
    expect(facts.querySelector('[data-fact="Reviewers"]')?.textContent).toContain("bob: approved (required)");
    expect(facts.querySelector('[data-fact="Merge"]')?.getAttribute("data-tone")).toBe("bad");
    expect(facts.querySelector('[data-fact="Checks"]')?.textContent).toContain("2 checks: 1 failing, 1 passed");
    expect(q(page.host, "totals").textContent).toBe("2 files · +2 −1 · 0 of 2 viewed");
    expect(fileRow(page, "src/a.rs")).toBeTruthy();
    // No image or markup from the description reaches the page.
    const desc = q(page.host, "description");
    expect(desc.querySelector("img")).toBeNull();
    expect(desc.querySelector("a")).toBeNull();
    expect(desc.textContent).toContain("<img src=x onerror=alert(1)>");
    expect(desc.querySelector("strong")?.textContent).toBe("it");
    expect(q(page.host, "general").textContent).toContain("Overall fine");
    expect(q(page.host, "outdated").textContent).toContain("gone.rs:4 (the code has changed since)");
    expect(q(page.host, "checks").textContent).toContain("failure · test (required) — 2 failed");
  });

  it("shows a file's diff with every line anchored and its threads at their lines", async () => {
    const { page } = await openPage();
    fileRow(page, "src/a.rs").click();
    await FLUSH();
    const diff = q(page.host, "diff");
    expect(diff.dataset.mode).toBe("unified");
    const removed = diff.querySelector<HTMLElement>('.chappa-prv-line[data-kind="removed"]')!;
    expect(JSON.parse(removed.dataset.anchor!)).toEqual(["src/a.rs", "left", 13, "o".repeat(40)]);
    expect(removed.textContent).toContain("old <b>13</b>");
    expect(removed.querySelector("b")).toBeNull();
    const added = diff.querySelector<HTMLElement>('.chappa-prv-line[data-kind="added"]')!;
    expect(JSON.parse(added.dataset.anchor!)).toEqual(["src/a.rs", "right", 13, "n".repeat(40)]);
    const threadsAfter = (line: HTMLElement): string => (line.nextElementSibling as HTMLElement).textContent ?? "";
    expect(threadsAfter(removed)).toContain("Old one");
    expect(threadsAfter(added)).toContain("Why?");
    // Lines 1–9 are folded; three lines of context stay above the change.
    const gap = q(page.host, "gap");
    expect(gap.textContent).toContain("9 unchanged lines from line 1");
    expect(diff.querySelectorAll('.chappa-prv-line[data-kind="context"]').length).toBe(4);
    (gap.querySelector('[data-role="gapUp"]') as HTMLButtonElement).click();
    expect(q(page.host, "gap")).toBeNull();
    expect(q(page.host, "diff").querySelectorAll('.chappa-prv-line[data-kind="context"]').length).toBe(13);
  });

  it("switches between the four views and remembers the choice", async () => {
    const { page } = await openPage();
    fileRow(page, "src/a.rs").click();
    await FLUSH();
    (q(page.host, "mode-split") as HTMLButtonElement).click();
    expect(localStorage.getItem(DIFF_MODE_KEY)).toBe("split");
    let diff = q(page.host, "diff");
    expect(diff.dataset.mode).toBe("split");
    const pair = [...diff.querySelectorAll<HTMLElement>(".chappa-prv-line")].find((l) => l.textContent?.includes("new 13"))!;
    const cells = pair.querySelectorAll<HTMLElement>(".chappa-prv-cell");
    expect(cells[0].dataset.side).toBe("left");
    expect(cells[1].dataset.side).toBe("right");

    (q(page.host, "mode-changes") as HTMLButtonElement).click();
    diff = q(page.host, "diff");
    expect(diff.querySelectorAll('.chappa-prv-line[data-kind="context"]').length).toBe(0);
    expect(diff.querySelectorAll(".chappa-prv-line").length).toBe(2);
    expect(q(page.host, "gap")).toBeNull();

    (q(page.host, "mode-file") as HTMLButtonElement).click();
    diff = q(page.host, "diff");
    const lines = [...diff.querySelectorAll<HTMLElement>(".chappa-prv-line")];
    expect(lines.length).toBe(14);
    expect(lines.filter((l) => l.dataset.kind === "added").length).toBe(1);
    expect(lines.every((l) => l.dataset.side === "right")).toBe(true);

    // A new page starts in the remembered view.
    const again = await openPage();
    fileRow(again.page, "src/a.rs").click();
    await FLUSH();
    expect(q(again.page.host, "diff").dataset.mode).toBe("file");
  });

  it("pages through a long diff", async () => {
    const { page, api } = await openPage();
    fileRow(page, "src/a.rs").click();
    await FLUSH();
    expect((q(page.host, "prevPage") as HTMLButtonElement).disabled).toBe(true);
    (q(page.host, "nextPage") as HTMLButtonElement).click();
    await FLUSH();
    expect(api.diff).toHaveBeenLastCalledWith("s1", "src/a.rs", 1);
    expect((q(page.host, "nextPage") as HTMLButtonElement).disabled).toBe(true);
  });

  it("names a binary file without a diff", async () => {
    const { page } = await openPage();
    fileRow(page, "logo.png").click();
    await FLUSH();
    expect(q(page.host, "note").textContent).toContain("binary");
    expect(q(page.host, "diff")).toBeNull();
  });

  it("marks a file viewed", async () => {
    const { page, api } = await openPage();
    fileRow(page, "src/a.rs").click();
    await FLUSH();
    const box = q(page.host, "viewed") as HTMLInputElement;
    box.checked = true;
    box.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.setViewed).toHaveBeenCalledWith("s1", "src/a.rs", true);
    expect(fileRow(page, "src/a.rs").dataset.viewed).toBe("");
    expect(q(page.host, "totals").textContent).toContain("1 of 2 viewed");
  });

  it("leaves by the back arrow or Escape and drops the session", async () => {
    const { page, api, closed } = await openPage();
    page.host.querySelector<HTMLButtonElement>(`.${BACK_ARROW_CLASS}`)!.click();
    expect(closed.n).toBe(1);
    expect(page.isOpen()).toBe(false);
    expect(api.close).toHaveBeenCalledWith("s1");
    await page.open("https://github.com/o/r/pull/7", "PRs");
    page.host.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(closed.n).toBe(2);
  });

  it("shows why a pull request did not open", async () => {
    const { page } = await openPage(fakeApi({ open: vi.fn(async () => Promise.reject("example.com is not a GitHub host the app signs in to")) }));
    expect(q(page.host, "error").textContent).toContain("is not a GitHub host");
  });
});
