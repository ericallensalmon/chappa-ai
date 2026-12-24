// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import type * as ipc from "./ipc";
import { BACK_ARROW_CLASS } from "./page_header";
import { PushReviewPage, countsText, lineKind, totalsText, type PushReviewApi } from "./push_review";
import { buildNeedsYou, pushReviewSection } from "./sources/needs_you";

const FLUSH = () => new Promise((r) => setTimeout(r, 0));

function review(over: Partial<ipc.PushReviewDto> = {}): ipc.PushReviewDto {
  return {
    reviewId: "r1",
    processId: 7,
    agent: "coder",
    worktree: "/w/wt",
    branch: "feat",
    remote: "https://example.com/r.git",
    remoteName: "origin",
    base: "0123456789abcdef",
    message: "Add the thing",
    reason: "<b>done</b>",
    files: [
      { path: "a.txt", status: "M", added: 1, deleted: 1, binary: false },
      { path: "logo.png", status: "A", added: null, deleted: null, binary: true },
    ],
    patchLines: 900,
    pageLines: 400,
    ...over,
  };
}

function fakeApi(over: Partial<PushReviewApi> = {}): PushReviewApi & { calls: string[] } {
  const calls: string[] = [];
  return {
    calls,
    open: vi.fn(async () => review()),
    page: vi.fn(async (_id: string, page: number) => ({ page, pages: 3, lines: ["@@ -1 +1 @@", "-a", "+<img src=x>"] })),
    close: vi.fn(async (id: string) => void calls.push(`close ${id}`)),
    push: vi.fn(async () => ({ commit: "abcdef0123456789", branch: "feat", remoteUrl: "u", notes: [] })),
    decide: vi.fn(async () => undefined),
    ...over,
  };
}

const q = (host: HTMLElement, role: string) => host.querySelector<HTMLElement>(`[data-role="${role}"]`)!;

describe("the review-and-push page", () => {
  it("shows the whole change: every path with binary files named, the patch paged, agent text as text", async () => {
    const api = fakeApi();
    const page = new PushReviewPage({ api, onClose: () => undefined });
    document.body.appendChild(page.host);
    await page.open(7, "coder", "the workspace");
    await FLUSH();
    const files = [...q(page.host, "files").children].map((r) => r.textContent);
    expect(files).toEqual(["modified+1 −1a.txt", "addedbinarylogo.png"]);
    expect(q(page.host, "totals").textContent).toBe("2 files · +1 −1 · 1 binary");
    expect(q(page.host, "pageOf").textContent).toBe("Page 1 of 3 (900 lines)");
    // Markup from the agent or the patch is text, never elements.
    expect(page.host.querySelector("b, img")).toBeNull();
    expect(q(page.host, "reason").textContent).toContain("<b>done</b>");
    expect(q(page.host, "patch").textContent).toContain("+<img src=x>");
    q(page.host, "nextPage").click();
    await FLUSH();
    expect(api.page).toHaveBeenLastCalledWith("r1", 1);
    expect((q(page.host, "message") as HTMLTextAreaElement).value).toBe("Add the thing");
    page.host.remove();
  });

  it("leaves by the back arrow at the top left, with no X, and drops the review", async () => {
    const api = fakeApi();
    const onClose = vi.fn();
    const page = new PushReviewPage({ api, onClose });
    document.body.appendChild(page.host);
    await page.open(7, "coder", "Needs you");
    const header = page.host.firstElementChild!;
    const arrow = header.firstElementChild as HTMLButtonElement;
    expect(arrow.classList.contains(BACK_ARROW_CLASS)).toBe(true);
    expect([...page.host.querySelectorAll("button")].some((b) => /^(×|x|close)$/i.test(b.textContent!.trim()))).toBe(false);
    arrow.click();
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(page.isOpen()).toBe(false);
    expect(api.calls).toEqual(["close r1"]);
    page.host.remove();
  });

  it("pushes the edited message; a change after the review offers a new review instead", async () => {
    let first = true;
    const api = fakeApi({
      push: vi.fn(async () => {
        if (first) {
          first = false;
          throw "push refused: the change is not the one you reviewed (the worktree, its branch or the message changed since); review it again";
        }
        return { commit: "abcdef0123456789", branch: "feat", remoteUrl: "u", notes: [] };
      }),
    });
    const onDone = vi.fn();
    const page = new PushReviewPage({ api, onClose: () => undefined, onDone });
    document.body.appendChild(page.host);
    await page.open(7, "coder", "the workspace");
    await FLUSH();
    (q(page.host, "message") as HTMLTextAreaElement).value = "Edited";
    q(page.host, "push").click();
    await FLUSH();
    expect(api.push).toHaveBeenCalledWith("r1", "Edited");
    expect(q(page.host, "status").textContent).toContain("review it again");
    q(page.host, "reload").click();
    await FLUSH();
    await FLUSH();
    expect(api.open).toHaveBeenCalledTimes(2);
    q(page.host, "push").click();
    await FLUSH();
    expect(onDone).toHaveBeenCalledWith("Pushed abcdef01 to feat");
    expect(page.isOpen()).toBe(false);
    page.host.remove();
  });

  it("a push that trusts the worktree's git config shows that config on the page", async () => {
    const open = async (over: Partial<ipc.PushReviewDto>): Promise<HTMLElement> => {
      const page = new PushReviewPage({ api: fakeApi({ open: async () => review(over) }), onClose: () => undefined });
      document.body.appendChild(page.host);
      await page.open(7, "coder", "the workspace");
      await FLUSH();
      page.host.remove();
      return page.host;
    };
    const text = "[remote \"origin\"]\n\turl = https://example.com/<b>r</b>.git\n";
    const host = await open({ trustsAgentFiles: true, trustsGitFiles: [{ file: ".git/config", text }] });
    const shown = q(host, "trustsGitFiles");
    expect(shown.textContent).toContain(".git/config");
    expect(shown.textContent).toContain("https://example.com/<b>r</b>.git");
    expect(shown.querySelector("b")).toBeNull();
    const none = await open({ trustsAgentFiles: true, trustsGitFiles: [] });
    expect(none.querySelector("[data-role=trustsGitFiles]")).toBeNull();
  });

  it("asks for changes only with a note, and refuses without one", async () => {
    const api = fakeApi();
    const page = new PushReviewPage({ api, onClose: () => undefined });
    document.body.appendChild(page.host);
    await page.open(7, "coder", "the workspace");
    await FLUSH();
    q(page.host, "changes").click();
    await FLUSH();
    expect(api.decide).not.toHaveBeenCalled();
    (q(page.host, "note") as HTMLTextAreaElement).value = "split it";
    q(page.host, "changes").click();
    await FLUSH();
    expect(api.decide).toHaveBeenCalledWith(7, "changes", "split it");
    page.host.remove();
  });

  it("names binary files and colours patch lines by kind", () => {
    expect(countsText({ path: "x", status: "A", added: null, deleted: null, binary: true })).toBe("binary");
    expect(totalsText([])).toContain("No changes");
    expect(["+a", "-a", "@@ x", "diff --git", " c"].map(lineKind)).toEqual(["add", "del", "hunk", "meta", "ctx"]);
  });
});

describe("push asks in Needs you", () => {
  const ask: ipc.PushReviewAskDto = {
    id: "a1",
    processId: 7,
    projectId: 1,
    agent: "coder",
    branch: "feat",
    remote: "https://example.com/r.git",
    message: "Add‮the thing\nbody",
    reason: null,
    ageSecs: 120,
  };

  it("lists each ask as a counted row whose action opens the review", () => {
    const open = vi.fn();
    const model = buildNeedsYou({ terminals: [], work: [], prs: null, attention: [], pushReviews: [{ ask, project: "web", open }] });
    const section = model.sections.find((s) => s.id === "push-reviews")!;
    expect(model.count).toBe(1);
    const row = section.rows[0];
    expect(row.title).toBe("coder asks to push feat");
    expect(row.local?.label).toBe("Review and push");
    row.local!.run();
    expect(open).toHaveBeenCalledTimes(1);
  });

  it("shows the agent's message with its invisible characters made visible, first line only", () => {
    const row = pushReviewSection([{ ask, project: null, open: () => undefined }])!.rows[0];
    expect(row.detail).not.toContain("‮");
    expect(row.detail).not.toContain("body");
  });
});

describe("auto-run files in a contained agent's change", () => {
  it("lead the review page above the message and the patch, named one by one", async () => {
    const api = fakeApi({
      open: vi.fn(async () =>
        review({ autorun: [".claude/settings.json", ".github/workflows/ci.yml"] }),
      ),
    });
    const page = new PushReviewPage({ api, onClose: () => undefined });
    document.body.appendChild(page.host);
    await page.open(7, "coder", "the workspace");
    await FLUSH();
    const box = q(page.host, "autorun");
    expect(box.getAttribute("role")).toBe("alert");
    expect(box.textContent).toContain("2 files that run on their own");
    expect(box.textContent).toContain(".claude/settings.json");
    expect(box.textContent).toContain(".github/workflows/ci.yml");
    // Above the message and the patch.
    const order = [...page.host.querySelectorAll("[data-role]")].map((e) => (e as HTMLElement).dataset.role);
    expect(order.indexOf("autorun")).toBeLessThan(order.indexOf("message"));
    expect(order.indexOf("autorun")).toBeLessThan(order.indexOf("patch"));
    page.host.remove();
    // A change that touches none carries no warning.
    const plain = new PushReviewPage({ api: fakeApi(), onClose: () => undefined });
    document.body.appendChild(plain.host);
    await plain.open(7, "coder", "the workspace");
    await FLUSH();
    expect(plain.host.querySelector('[data-role="autorun"]')).toBeNull();
    plain.host.remove();
  });
});
