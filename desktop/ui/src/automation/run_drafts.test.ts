// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { RunPage, draftLabel, draftOpen, postedByText, type RunDraftDeps, type RunPageDeps } from "./run_page";
import type { AutomationRunDto, DraftDto } from "./runs_types";
import { NOW, run } from "./runs_fixtures";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));

function draft(id: number, over: Partial<DraftDto> = {}): DraftDto {
  return {
    id,
    step: "review",
    visit: 1,
    kind: "push",
    status: "pending",
    title: "auto/t-a",
    body: "T-a: Item a",
    target: null,
    olderItem: false,
    postedRef: null,
    postedBy: null,
    createdUtc: "2026-12-01T00:00:00Z",
    payload: { branch: "auto/t-a", defaultBranch: "main" },
    ...over,
  };
}

function drafts(): RunDraftDeps & { [K in keyof RunDraftDeps]: ReturnType<typeof vi.fn> } {
  return {
    edit: vi.fn(async () => {}),
    post: vi.fn(async () => {}),
    discard: vi.fn(async () => {}),
    rerun: vi.fn(async () => {}),
  } as never;
}

function page(r: AutomationRunDto, d: RunDraftDeps | undefined, confirm = vi.fn(async () => true)) {
  const deps: RunPageDeps = {
    now: () => NOW,
    act: vi.fn(async () => {}),
    confirm,
    openItem: () => true,
    openLink: vi.fn(async () => {}),
    openRecord: vi.fn(),
    drafts: d,
  };
  const p = new RunPage(deps, r, () => {});
  document.body.appendChild(p.el);
  return p;
}

const box = (root: ParentNode, id: number): HTMLElement => root.querySelector<HTMLElement>(`.chappa-auto-draft[data-draft="${id}"]`)!;
const action = (root: ParentNode, name: string): HTMLButtonElement | null => root.querySelector<HTMLButtonElement>(`button[data-action="${name}"]`);

afterEach(() => document.body.replaceChildren());

describe("the drafts on a run's page", () => {
  it("lists every draft with what it is and its state; only waiting ones offer post, edit, discard and make again", () => {
    const r = run("a", {
      drafts: [
        draft(1),
        draft(2, { kind: "pr", title: "Item a", body: "For T-a.", target: "src-1", payload: { repo: "acme/app", head: "auto/t-a", base: "main", draft: true, addressTo: "rev" } }),
        draft(3, { kind: "reply", status: "posted", postedRef: "acme/app#7", postedBy: "automation:a", body: "Done." }),
      ],
    });
    const p = page(r, drafts());
    expect([...p.el.querySelectorAll<HTMLElement>(".chappa-auto-draft")].map((e) => e.dataset.draft)).toEqual(["1", "2", "3"]);
    expect(box(p.el, 1).querySelector(".chappa-auto-visit-title")?.textContent).toBe("Push of auto/t-a");
    expect(box(p.el, 2).querySelector(".chappa-auto-visit-title")?.textContent).toBe("Draft pull request");
    expect(box(p.el, 2).textContent).toContain("Addressed to @rev when posted");
    for (const name of ["post", "edit", "discard", "rerun-draft"]) {
      expect(action(box(p.el, 1), name), name).not.toBeNull();
      expect(action(box(p.el, 3), name), name).toBeNull();
    }
    expect(box(p.el, 3).querySelector(".chappa-auto-draft-posted")?.textContent).toBe("Posted acme/app#7 automatically, by this run");
  });

  it("without draft actions in this build the drafts are shown only", () => {
    const p = page(run("a", { drafts: [draft(1)] }), undefined);
    expect(box(p.el, 1)).not.toBeNull();
    expect(action(p.el, "post")).toBeNull();
  });

  it("posting hands the run and the draft to the app, which previews and confirms it", async () => {
    const d = drafts();
    const r = run("a", { drafts: [draft(1)] });
    const p = page(r, d);
    action(p.el, "post")!.click();
    await FLUSH();
    expect(d.post).toHaveBeenCalledTimes(1);
    expect(d.post.mock.calls[0][1].id).toBe(1);
  });

  it("an edit is saved with the typed text, and a draft against an older item is marked", async () => {
    const d = drafts();
    const p = page(run("a", { drafts: [draft(2, { kind: "reply", title: "thread", body: "old", olderItem: true })] }), d);
    expect(box(p.el, 2).querySelector(".chappa-sv-chip")?.textContent).toBe("item changed");
    action(p.el, "edit")!.click();
    const text = p.el.querySelector<HTMLTextAreaElement>(".chappa-auto-draft-body-edit")!;
    text.value = "new words";
    text.dispatchEvent(new Event("input"));
    action(p.el, "save")!.click();
    await FLUSH();
    expect(d.edit).toHaveBeenCalledWith(expect.objectContaining({ id: 2 }), "thread", "new words");
    expect(p.el.querySelector(".chappa-auto-draft-body-edit")).toBeNull();
  });

  it("discard and make again ask first, and nothing happens when the person says no", async () => {
    const d = drafts();
    const no = vi.fn(async () => false);
    const p = page(run("a", { drafts: [draft(1)] }), d, no);
    action(p.el, "discard")!.click();
    action(p.el, "rerun-draft")!.click();
    await FLUSH();
    expect(no).toHaveBeenCalledTimes(2);
    expect(d.discard).not.toHaveBeenCalled();
    expect(d.rerun).not.toHaveBeenCalled();
  });

  it("names who posted and which drafts still wait", () => {
    expect(postedByText("human:sam")).toBe("by sam");
    expect(postedByText("automation:r-1")).toBe("automatically, by this run");
    expect(draftOpen(draft(1, { status: "stale" }))).toBe(true);
    expect(draftOpen(draft(1, { status: "discarded" }))).toBe(false);
    expect(draftLabel(draft(1, { kind: "pr", payload: { draft: false } }))).toBe("Pull request (ready for review)");
  });
});
