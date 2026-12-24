// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { buildPrsModel } from "./prs_model";
import { PR_COLUMNS, PrsView, prGroupFoldKey, prsEmptyText, type PrsViewInput } from "./prs_view";
import { fixture, payload, pr, prsBody } from "./test-utils";
import type { PrsViewDeps } from "./prs_view";
import { source } from "./test-utils";
import { readFold } from "./view_common";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const NOW = Date.parse("2026-01-15T10:03:00Z");

const ok: ipc.ActionVerdictDto = { enabled: true, reason: null, hidden: false, cwd: null, tool: null };

function deps(over: Partial<PrsViewDeps> = {}): PrsViewDeps & { said: string[] } {
  const said: string[] = [];
  return {
    actions: vi.fn(async () => []),
    run: vi.fn(async () => ({ kind: "opened", url: "https://registry.example/x" }) as ipc.ActionOutcomeDto),
    openLink: vi.fn(async () => {}),
    onClose: vi.fn(),
    say: (t) => void said.push(t),
    now: () => NOW,
    said,
    ...over,
  };
}

function input(payloads = [payload("fx", fixture("prs"), { sourceLabel: "Fixture" })], over: Partial<PrsViewInput> = {}): PrsViewInput {
  return { model: buildPrsModel(payloads), servedBy: ["Fixture"], versions: { fx: 1 }, ...over };
}

const groups = (v: PrsView): string[] => [...v.host.querySelectorAll<HTMLElement>(".chappa-dt-body > .chappa-dt-group")].map((g) => g.dataset.group!);
const group = (v: PrsView, id: string): HTMLElement => v.host.querySelector<HTMLElement>(`.chappa-dt-body > .chappa-dt-group[data-group="${id}"]`)!;
const tab = (v: PrsView, id: string): HTMLButtonElement => v.host.querySelector<HTMLButtonElement>(`.chappa-sv-tab[data-tab="${id}"]`)!;
const rowsOf = (v: PrsView, bucket: string): string[] =>
  [...v.host.querySelectorAll<HTMLElement>(`.chappa-dt-group[data-bucket="${bucket}"] .chappa-pr-row`)].map((r) => r.dataset.id!);
const row = (v: PrsView, id: string): HTMLElement => v.host.querySelector<HTMLElement>(`.chappa-pr-row[data-id="${id}"]`)!;
const cell = (r: HTMLElement, c: string): HTMLElement => r.querySelector<HTMLElement>(`.chappa-pr-c-${c}`)!;
const label = (v: PrsView, id: string): string | null | undefined => group(v, id).querySelector(".chappa-dt-group-label")?.textContent;
const folded = (v: PrsView, id: string): boolean => group(v, id).querySelector(".chappa-dt-rows")!.classList.contains("folded");
const menu = (v: PrsView): HTMLElement | null => v.host.querySelector<HTMLElement>(".chappa-dt-menu");
const openMenu = (v: PrsView, id: string): void => row(v, id).querySelector<HTMLButtonElement>(".chappa-dt-more")!.click();

beforeEach(() => localStorage.clear());

describe("PrsView", () => {
  it("draws the freshness line, notices, tabs with counts, the column header and the My groups in order", () => {
    const v = new PrsView(deps());
    v.update(input());
    expect(v.host.querySelector(".chappa-sv-header")?.firstElementChild?.classList.contains("chappa-back-arrow")).toBe(true);
    expect(v.host.querySelector(".chappa-sv-header .chappa-page-title")?.textContent).toBe("PRs");
    expect(v.host.querySelector(".chappa-sv-fresh")?.textContent).toBe("as of 3 min ago");
    expect([...v.host.querySelectorAll(".chappa-sv-notice")].map((n) => n.textContent)).toEqual(["showing 10 of 24 pull requests"]);
    expect([...v.host.querySelectorAll(".chappa-sv-tab")].map((t) => t.textContent)).toEqual(["My PRs (5)", "Reviewing (3)", "All (4)"]);
    expect(tab(v, "mine").getAttribute("aria-selected")).toBe("true");
    expect([...v.host.querySelectorAll(".chappa-dt-cols > *")].map((c) => c.textContent)).toEqual(PR_COLUMNS);
    expect(groups(v)).toEqual(["action", "draft", "ready", "waiting", "recent"]);
    expect(label(v, "action")).toBe("▾ Blocked on me");
    expect(group(v, "action").querySelector(".chappa-dt-group-count")?.textContent).toBe("1");
    v.dispose();
  });

  it("a row is one line of aligned cells: repo over forge, number, title over author | branch, status chips, votes, comments, age", () => {
    const v = new PrsView(deps());
    v.update(input());
    const r = row(v, "github/owner/repo/#1");
    expect(r.querySelectorAll(":scope > .chappa-dt-cell").length).toBe(PR_COLUMNS.length);
    expect(cell(r, "repo").textContent).toBe("owner/repogithub | platform");
    expect(cell(r, "number").textContent).toBe("#1");
    expect(r.querySelector(".chappa-sv-title")?.textContent).toBe("Change 1");
    expect(r.querySelector(".chappa-pr-by")?.textContent).toBe("Alex | abc-1-health → main");
    // Both reasons restate a chip, so neither is said again as a sentence.
    expect(r.querySelector(".chappa-pr-why")?.textContent).toBe("");
    expect([...cell(r, "status").querySelectorAll<HTMLElement>(".chappa-sv-chip")].map((c) => `${c.dataset.tone}:${c.textContent}`)).toEqual([
      "bad:blocked on me",
      "bad:1 check failing",
      "bad:conflicts",
    ]);
    expect(cell(r, "votes").querySelector(".chappa-pr-votes")?.textContent).toBe("0 approved · 1 waiting · 1 required");
    expect(cell(r, "comments").textContent).toBe("2 active / 1 resolved");
    expect(cell(r, "comments").querySelector<HTMLElement>(".chappa-pr-comments")?.dataset.forMe).toBe("1");
    // My own vote shows on a review.
    tab(v, "reviewing").click();
    expect(cell(row(v, "github/owner/repo/#7"), "votes").textContent).toContain("me: no vote (required)");
    v.dispose();
  });

  it("a long title stays inside its cell and shows in full on hover", () => {
    const long = "A title long enough to need more room than the title column gives it on a narrow window ".repeat(3).trim();
    const v = new PrsView(deps());
    v.update(input([payload("a", prsBody([pr("#1", { title: long })]))]));
    const title = row(v, "github/owner/repo/#1").querySelector<HTMLElement>(".chappa-sv-title")!;
    expect(title.textContent).toBe(long);
    expect(title.title).toBe(long);
    expect(document.head.textContent).toMatch(/\.chappa-dt-main\{[^}]*max-width:100%/);
    v.dispose();
  });

  it("a reason that says something no chip says stays under the title; the age is short", () => {
    const v = new PrsView(deps());
    v.update(input([payload("a", prsBody([pr("#1", { reasons: ["still a draft", "the release branch is frozen"], state: "draft", lastTouchedUtc: "2026-01-14T10:00:00Z" })]))]));
    const r = row(v, "github/owner/repo/#1");
    expect(r.querySelector(".chappa-pr-why")?.textContent).toBe("the release branch is frozen");
    expect(cell(r, "age").textContent).toBe("1 d");
    v.dispose();
  });

  it("a group folds on its compact header; the fold is remembered across tabs, polls and a new page", () => {
    const v = new PrsView(deps());
    v.update(input());
    expect(label(v, "waiting")).toBe("▸ Waiting on reviewers");
    expect(folded(v, "waiting")).toBe(true);
    group(v, "waiting").querySelector<HTMLButtonElement>(".chappa-dt-group-head")!.click();
    expect(folded(v, "waiting")).toBe(false);
    group(v, "action").querySelector<HTMLButtonElement>(".chappa-dt-group-head")!.click();
    expect(folded(v, "action")).toBe(true);
    tab(v, "reviewing").click();
    expect(v.currentTab).toBe("reviewing");
    expect(groups(v)).toEqual(["replied", "vote", "mythreads"]);
    tab(v, "mine").click();
    v.update(input(undefined, { versions: { fx: 2 } }));
    expect([folded(v, "waiting"), folded(v, "action")]).toEqual([false, true]);
    v.dispose();
    expect(readFold(prGroupFoldKey("mine", "waiting"), true)).toBe(false);
    const again = new PrsView(deps());
    again.update(input());
    expect([folded(again, "waiting"), folded(again, "action")]).toEqual([false, true]);
    again.dispose();
  });

  it("All: groups by how I am on each review, team groups folded until unfolded", () => {
    const team = (name: string) => ({ name, isGroup: true });
    const rev = (n: string, bucket: string, over: Record<string, unknown> = {}) => pr(n, { role: "reviewing", bucket, ...over });
    const body = (extra: Record<string, unknown>[] = []) =>
      prsBody([
        rev("#1", "vote", { me: { required: true, vote: "none" } }),
        rev("#2", "mythreads", { me: { required: false, vote: "none" } }),
        rev("#3", "group", { reviewers: [team("web-team"), team("db-team")] }),
        rev("#4", "group", { reviewers: [] }),
        ...extra,
      ]);
    const v = new PrsView(deps());
    v.update(input([payload("a", body())], { versions: { a: 1 } }));
    tab(v, "all").click();
    expect(groups(v)).toEqual(["required", "optional", "team:web-team", "team"]);
    expect([label(v, "required"), label(v, "optional"), label(v, "team:web-team"), label(v, "team")]).toEqual([
      "▾ Required by name",
      "▾ Optional",
      "▸ web-team",
      "▸ Through a team",
    ]);
    expect([folded(v, "required"), folded(v, "optional"), folded(v, "team:web-team"), folded(v, "team")]).toEqual([false, false, true, true]);
    const chips = (id: string) => [...cell(row(v, id), "status").querySelectorAll(".chappa-sv-chip")].map((c) => c.textContent);
    expect(chips("github/owner/repo/#3")).toEqual(["via a team", "also via db-team"]);
    // "required" is mine to give: it is in the votes column, not a status chip.
    expect(chips("github/owner/repo/#1")).toEqual(["vote asked"]);
    group(v, "team:web-team").querySelector<HTMLButtonElement>(".chappa-dt-group-head")!.click();
    v.update(input([payload("a", body([rev("#5", "group", { reviewers: [team("api-team")] })]))], { versions: { a: 2 } }));
    expect(groups(v)).toEqual(["required", "optional", "team:api-team", "team:web-team", "team"]);
    expect([folded(v, "team:web-team"), folded(v, "team:api-team")]).toEqual([false, true]);
    v.dispose();
  });

  it("each tab says why it is empty", () => {
    const v = new PrsView(deps());
    v.update(input([payload("a", prsBody([pr("#1")]))]));
    tab(v, "reviewing").click();
    expect(v.host.querySelector(".chappa-sv-empty")?.textContent).toBe(prsEmptyText(input([payload("a", prsBody([]))]), "reviewing"));
    tab(v, "all").click();
    expect(v.host.querySelector(".chappa-sv-empty")?.textContent).toBe("No open pull request lists you as a reviewer.");
    expect(groups(v)).toEqual([]);
    expect(v.host.querySelector<HTMLElement>(".chappa-dt")!.hidden).toBe(true);
    v.dispose();
  });

  it("a poll repaints in place: unchanged rows keep their nodes, a moved row changes group", () => {
    const v = new PrsView(deps());
    const body = (bucket: string) => prsBody([pr("#1"), pr("#2", { bucket })]);
    v.update(input([payload("a", body("action"))], { versions: { a: 1 } }));
    const first = row(v, "github/owner/repo/#1");
    const moved = row(v, "github/owner/repo/#2");
    expect(rowsOf(v, "action")).toEqual(["github/owner/repo/#1", "github/owner/repo/#2"]);
    v.update(input([payload("a", body("ready"))], { versions: { a: 2 } }));
    expect(row(v, "github/owner/repo/#1")).toBe(first);
    expect(row(v, "github/owner/repo/#2")).toBe(moved);
    expect(rowsOf(v, "ready")).toEqual(["github/owner/repo/#2"]);
    v.update(input([payload("a", prsBody([pr("#1")]))], { versions: { a: 3 } }));
    expect(row(v, "github/owner/repo/#2")).toBeNull();
    expect(groups(v)).toEqual(["action"]);
    v.dispose();
  });

  it("Open (the row's one inline control) opens the PR through the checked opener of its source; a refusal is said", async () => {
    const d = deps({ openLink: vi.fn(async () => Promise.reject(new Error("registry.example is not a trusted host"))) });
    const v = new PrsView(d);
    v.update(input());
    const r = row(v, "github/owner/repo/#1");
    expect([...r.querySelectorAll(".chappa-dt-acts button")].map((b) => b.textContent || b.getAttribute("aria-label"))).toEqual(["Open", "Copy", "⋯"]);
    r.querySelector<HTMLButtonElement>(".chappa-dt-open")!.click();
    expect(d.openLink).toHaveBeenCalledWith("fx", "https://registry.example/owner/repo/pull/1");
    await FLUSH();
    expect(d.said).toEqual(["registry.example is not a trusted host"]);
    // Opening the link is not opening the row's page.
    expect(v.host.querySelector(".chappa-pr-page")).toBeNull();
    v.dispose();
  });

  it("the ⋯ menu asks Rust only when it opens; identical links of two sources are one entry, hidden ones are absent", async () => {
    const actions = vi.fn(async (sourceId: string, _view: string, key: string): Promise<ipc.SourceActionDto[]> =>
      sourceId === "a"
        ? [
            { action: { kind: "link", id: "open", label: "Open", url: `https://registry.example/${key}` }, verdict: ok, needsPrompt: false },
            { action: { kind: "endpoint", id: "unsafe", label: "Force", mutates: true, confirm: null, params: null, note: null }, verdict: { ...ok, enabled: false, hidden: true }, needsPrompt: false },
          ]
        : [
            { action: { kind: "link", id: "open", label: "Open", url: `https://registry.example/github:owner/repo:#1` }, verdict: ok, needsPrompt: false },
            { action: { kind: "terminal", id: "shell", label: "Shell", cwd: "/srv/example", command: [], env: {} }, verdict: { ...ok, enabled: false, reason: "not inside an open project" }, needsPrompt: false },
          ],
    );
    const d = deps({ actions });
    const v = new PrsView(d);
    const link = [{ kind: "link", id: "open", label: "Open", url: "https://registry.example/x" }];
    const both = (va: number) =>
      input([payload("a", prsBody([pr("#1", { actions: link })], "2026-01-15T10:00:00Z")), payload("b", prsBody([pr("#1", { actions: link })], "2026-01-15T09:00:00Z"))], { versions: { a: va, b: 1 } });
    v.update(both(1));
    await FLUSH();
    expect(actions).not.toHaveBeenCalled();
    openMenu(v, "github/owner/repo/#1");
    await FLUSH();
    expect(actions.mock.calls.map((c) => c.slice(0, 3))).toEqual([
      ["a", "prs", "github:owner/repo:#1"],
      ["b", "prs", "github:owner/repo:#1"],
    ]);
    expect([...menu(v)!.querySelectorAll(".chappa-dt-menu-entry")].map((b) => b.textContent)).toEqual(["Open details"]);
    const buttons = [...menu(v)!.querySelectorAll<HTMLButtonElement>(".chappa-sv-actions .chappa-sv-action[data-action]")];
    expect(buttons.map((b) => [b.dataset.source, b.textContent, b.disabled])).toEqual([
      ["a", "Open", false],
      ["b", "Shell", true],
    ]);
    expect(buttons[1].title).toBe("not inside an open project (b)");
    // A poll with a new version reads the open menu's actions again.
    v.update(both(2));
    await FLUSH();
    expect(actions).toHaveBeenCalledTimes(4);
    buttons[0].click();
    await FLUSH();
    expect(d.run).toHaveBeenCalledWith("a", "prs", "github:owner/repo:#1", "open", false, null);
    v.dispose();
  });

  it("clicking a row opens the PR's page: every fact, its sections, all its actions; the arrow returns and Escape too", async () => {
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> =>
      key === "github:owner/repo:#2"
        ? [{ action: { kind: "panel", id: "checks", label: "Checks", endpoint: "/api/panel/checks" }, verdict: ok, needsPrompt: false }]
        : [],
    );
    const run = vi.fn(async () => ({ kind: "panel", payload: { title: "Checks for #2", sections: [] } }) as ipc.ActionOutcomeDto);
    const d = deps({ actions, run });
    const v = new PrsView(d);
    v.update(input());
    // Sections are not in the row; they are on its page.
    expect(row(v, "github/owner/repo/#2").querySelector(".chappa-sec")).toBeNull();
    row(v, "github/owner/repo/#2").querySelector<HTMLElement>(".chappa-pr-c-votes")!.click();
    await FLUSH();
    const page = v.host.querySelector<HTMLElement>(".chappa-pr-page")!;
    expect(v.host.classList.contains("covered")).toBe(true);
    expect(page.querySelector(".chappa-page-title")?.textContent).toBe("#2 Change 2");
    expect(page.querySelector(".chappa-back-arrow")?.getAttribute("aria-label")).toBe("Back to PRs");
    const fields = [...page.querySelectorAll(".chappa-dt-page-grid dt")].map((d) => d.textContent);
    expect(fields).toEqual(expect.arrayContaining(["Repo", "Number", "Author", "Status", "Votes", "Link", "Source"]));
    expect(page.querySelector('.chappa-sec[data-section="checks"]')?.classList.contains("collapsed")).toBe(false);
    // A poll keeps it current.
    v.update(input(undefined, { versions: { fx: 2 } }));
    expect(v.host.querySelector(".chappa-pr-page")).toBe(page);
    page.querySelector<HTMLButtonElement>('.chappa-pr-page-actions [data-action="checks"]')!.click();
    await FLUSH();
    expect(run).toHaveBeenCalledWith("fx", "prs", "github:owner/repo:#2", "checks", false, null);
    const panel = v.host.querySelector<HTMLElement>(".chappa-panel-page")!;
    expect(panel.querySelector(".chappa-back-arrow")?.getAttribute("aria-label")).toBe("Back to #2 Change 2");
    v.host.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(v.host.querySelector(".chappa-panel-page")).toBeNull();
    page.querySelector<HTMLButtonElement>(".chappa-back-arrow")!.click();
    expect(v.host.querySelector(".chappa-pr-page")).toBeNull();
    expect(d.onClose).not.toHaveBeenCalled();
    v.dispose();
  });

  it("the page says so when its PR is gone", () => {
    const v = new PrsView(deps());
    v.update(input([payload("a", prsBody([pr("#1"), pr("#2")]))], { versions: { a: 1 } }));
    row(v, "github/owner/repo/#2").click();
    v.update(input([payload("a", prsBody([pr("#1")]))], { versions: { a: 2 } }));
    expect(v.host.querySelector(".chappa-pr-page .chappa-dt-page-gone")?.textContent).toBe("This pull request is no longer listed.");
    v.dispose();
  });

  it("errors show as warning lines beside what came back; another contract is a banner", () => {
    const v = new PrsView(deps());
    v.update(
      input([
        payload("a", prsBody([pr("#1")], "2026-01-15T10:00:00Z", { errors: [{ source: "a:search", message: "search failed" }] }), { sourceLabel: "A" }),
        payload("b", { contract: 2, items: [] }, { sourceLabel: "B" }),
      ]),
    );
    expect([...v.host.querySelectorAll(".chappa-sv-error")].map((e) => e.textContent)).toEqual(["search failed"]);
    expect(v.host.querySelector(".chappa-sv-banner")?.textContent).toContain("B needs an update");
    expect(rowsOf(v, "action")).toEqual(["github/owner/repo/#1"]);
    v.dispose();
  });

  it("empty states say why", () => {
    const v = new PrsView(deps());
    v.update(input([], { servedBy: [] }));
    expect(v.host.querySelector(".chappa-sv-empty")?.textContent).toContain("No trusted source serves pull requests");
    v.update(input([payload("a", null)], { servedBy: ["A"] }));
    expect(v.host.querySelector(".chappa-sv-empty")?.textContent).toBe("Waiting for the first answer from A.");
    v.dispose();
  });

  it("Back and Escape leave", () => {
    const d = deps();
    const v = new PrsView(d);
    v.update(input());
    v.host.querySelector<HTMLButtonElement>(".chappa-back-arrow")!.click();
    v.host.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(d.onClose).toHaveBeenCalledTimes(2);
    v.dispose();
  });

  it("the view's banners are drawn with their actions, read as the view itself (no key)", async () => {
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> =>
      key === null
        ? [{ action: { kind: "endpoint", id: "resync", label: "Sync now", mutates: false, confirm: null, params: null, note: null }, verdict: ok, needsPrompt: false }]
        : [],
    );
    const run = vi.fn(async () => ({ kind: "done", message: "Synced" }) as ipc.ActionOutcomeDto);
    const d = deps({ actions, run });
    const v = new PrsView(d);
    v.update(input());
    await FLUSH();
    const banner = v.host.querySelector<HTMLElement>('.chappa-pr-banners .chappa-banner[data-banner="review-sync"]')!;
    banner.querySelector<HTMLButtonElement>('[data-action="resync"]')!.click();
    await FLUSH();
    expect(run).toHaveBeenCalledWith("fx", "prs", null, "resync", false, null);
    v.dispose();
  });

  it("focus(key) picks the tab holding the PR (Reviewing first, then My PRs, then All), unfolds its group and marks it", () => {
    const v = new PrsView(deps());
    expect(v.focus("github:owner/repo:#7")).toBe(true);
    v.update(input());
    expect(v.currentTab).toBe("reviewing");
    expect(row(v, "github/owner/repo/#7").classList.contains("focused")).toBe(true);
    expect(v.focus("github:owner/repo:#4")).toBe(true);
    expect(v.currentTab).toBe("mine");
    expect(folded(v, "waiting")).toBe(false);
    expect(row(v, "github/owner/repo/#4").classList.contains("focused")).toBe(true);
    expect(v.focus("GitHub:Owner/Repo:#10")).toBe(true);
    expect(v.currentTab).toBe("all");
    expect(folded(v, "team:platform-team")).toBe(false);
    expect(v.focus("github:owner/repo:#99")).toBe(false);
    v.dispose();
  });

  it("focus(key) asked before the data says so when the PR never arrives", () => {
    const d = deps();
    const v = new PrsView(d);
    v.focus("github:owner/repo:#99");
    v.update(input());
    expect(d.said).toEqual(["github:owner/repo:#99 is not in the PRs list."]);
    v.dispose();
  });
});

describe("PrsView and work items", () => {
  it("a PR joined to work items carries a chip per item key in its ITEMS cell that opens the item in Work", () => {
    const openView = vi.fn(() => true);
    const v = new PrsView(deps({ openView }));
    const workItems = new Map([
      ["github/owner/repo/#1", [{ rowId: "fx|ABC-1", key: "ABC-1", title: "Add a health route to api", how: "linked" as const }, { rowId: "ws|ABC-9", key: "ABC-9", title: "ABC-9", how: "key in title" as const }]],
    ]);
    v.update(input(undefined, { workItems }));
    const chips = [...cell(row(v, "github/owner/repo/#1"), "items").querySelectorAll<HTMLButtonElement>(".chappa-pr-item")];
    expect(chips.map((c) => [c.textContent, c.dataset.how, c.title])).toEqual([
      ["ABC-1", "linked", "ABC-1 Add a health route to api (linked by the item); show it in Work"],
      ["ABC-9", "key in title", "ABC-9 (matched by key in title); show it in Work"],
    ]);
    chips[1].click();
    expect(openView).toHaveBeenCalledWith("work", "ws|ABC-9");
    // The chip is not a click on the row.
    expect(v.host.querySelector(".chappa-pr-page")).toBeNull();
    v.dispose();
  });

  it("another source's item actions sit in the menu after the PR's own", async () => {
    const actions = vi.fn(async (sourceId: string, _view: string, _key: string | null, owner?: string): Promise<ipc.SourceActionDto[]> =>
      owner
        ? [{ action: { kind: "endpoint", id: "later", label: "Review later", mutates: false, confirm: null, params: null, note: null }, verdict: ok, needsPrompt: false }]
        : sourceId === "fx"
          ? [{ action: { kind: "link", id: "open", label: "Open", url: "https://registry.example/owner/repo/pull/1" }, verdict: ok, needsPrompt: false }]
          : [],
    );
    const v = new PrsView(deps({ actions }));
    const sources = [
      source("fx", ["prs"], { label: "Fixture", manifestId: "fixture" }),
      source("ws", ["work"], { label: "Workspaces", manifestId: "workspaces", trust: { id: "workspaces", label: "Workspaces", linkHosts: [], roots: [], views: ["work"], hash: "h", itemActions: [{ id: "later", label: "Review later", view: "prs", sources: ["*"], mutates: false, confirm: null }] } }),
    ];
    v.update(input(undefined, { sources, versions: { fx: 1, ws: 1 } }));
    openMenu(v, "github/owner/repo/#1");
    await FLUSH();
    expect(actions).toHaveBeenCalledWith("ws", "prs", "github:owner/repo:#1", "fx");
    const btns = [...menu(v)!.querySelectorAll<HTMLButtonElement>(".chappa-sv-actions > .chappa-sv-action[data-action]")];
    expect(btns.map((b) => [b.dataset.source, b.dataset.action, b.dataset.owner ?? null])).toEqual([
      ["fx", "open", null],
      ["ws", "later", "fx"],
    ]);
    v.dispose();
  });

  it("the same action offered by two stacks is one entry; which stack runs it is asked, then its own confirm", async () => {
    const review = (enabled: boolean): ipc.SourceActionDto => ({
      action: { kind: "endpoint", id: "review-env", label: "Review with environment", mutates: false, confirm: null, params: null, note: null },
      verdict: { ...ok, enabled, reason: enabled ? null : "untrusted" },
      needsPrompt: false,
    });
    const actions = vi.fn(async (sourceId: string, _v: string, _k: string | null, owner?: string): Promise<ipc.SourceActionDto[]> =>
      owner ? [review(sourceId !== "st-c")] : [],
    );
    const run = vi.fn(async () => ({ kind: "done", message: "Started" }) as ipc.ActionOutcomeDto);
    const v = new PrsView(deps({ actions, run }));
    const stack = (id: string, label: string) =>
      source(id, ["environment"], { label, manifestId: id, trust: { id, label, linkHosts: [], roots: [], views: ["environment"], hash: "h", itemActions: [{ id: "review-env", label: "Review with environment", view: "prs", sources: ["*"], mutates: false, confirm: null }] } });
    const sources = [source("fx", ["prs"], { label: "Fixture", manifestId: "fixture" }), stack("st-a", "Stack slot 0"), stack("st-b", "Stack slot 1"), stack("st-c", "Stack slot 2")];
    v.update(input(undefined, { sources, versions: { fx: 1, "st-a": 1, "st-b": 1, "st-c": 1 } }));
    openMenu(v, "github/owner/repo/#1");
    await FLUSH();
    const entries = [...menu(v)!.querySelectorAll<HTMLButtonElement>('.chappa-sv-action[data-action="review-env"]')];
    expect(entries.map((b) => [b.textContent, b.dataset.offers])).toEqual([["Review with environment…", "st-a st-b st-c"]]);
    entries[0].click();
    await FLUSH();
    // Only the stacks whose verdict allows it are offered.
    const select = document.querySelector<HTMLSelectElement>('.chappa-dialog-field[data-name="via"]')!;
    expect([...select.options].map((o) => o.textContent)).toEqual(["(choose one)", "Stack slot 0", "Stack slot 1"]);
    select.value = "1";
    document.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await FLUSH();
    expect(run).toHaveBeenCalledWith("st-b", "prs", "github:owner/repo:#1", "review-env", false, null, "fx");
    v.dispose();
  });
});

describe("issue keys in PR titles and branches", () => {
  const manifest = fixture("manifest") as unknown as { linkHosts: string[]; issueKeys: { pattern: string; url: string } };
  const tracker = (over: Partial<ipc.SourceDto> = {}) =>
    source("fx", ["prs"], { trust: { linkHosts: manifest.linkHosts } as ipc.SourceDto["trust"], issueKeys: manifest.issueKeys, ...over });

  it("a key a trusted source declares is a link to its tracker, even with no such item in Work", () => {
    const d = deps();
    const v = new PrsView(d);
    v.update(input(undefined, { sources: [tracker()] }));
    const r = row(v, "github/owner/repo/#5");
    const title = r.querySelector<HTMLElement>(".chappa-sv-title")!;
    expect(title.textContent).toBe("Change 5, follows up ABC-77");
    const link = title.querySelector<HTMLElement>(".chappa-issue-link")!;
    expect(link.dataset.url).toBe("https://registry.example/browse/ABC-77");
    // The branch line links its key too.
    expect([...r.querySelectorAll<HTMLElement>(".chappa-pr-by .chappa-issue-link")].map((l) => l.textContent)).toEqual(["ABC-3"]);
    // Opening the key opens the tracker, not the PR's page.
    link.click();
    expect(d.openLink).toHaveBeenCalledWith("fx", "https://registry.example/browse/ABC-77");
    expect(v.host.querySelector(".chappa-pr-page")).toBeNull();
    v.dispose();
  });

  it("an untrusted source's keys, or keys with no rule, stay plain text", () => {
    for (const sources of [[tracker({ trusted: false })], [tracker({ issueKeys: null })], undefined]) {
      const v = new PrsView(deps());
      v.update(input(undefined, sources ? { sources } : {}));
      expect(v.host.querySelector(".chappa-issue-link")).toBeNull();
      expect(row(v, "github/owner/repo/#5").querySelector(".chappa-sv-title")?.textContent).toBe("Change 5, follows up ABC-77");
      v.dispose();
    }
  });

  /** The fixture with PR #5's why line naming a key. */
  const withWhy = () => {
    const prs = fixture("prs") as unknown as { items: Record<string, unknown>[] };
    const five = prs.items.find((p) => p.number === "#5")!;
    five.reasons = ["Reopens ABC-9 <b>later</b>"];
    return [payload("fx", prs, { sourceLabel: "Fixture" })];
  };
  const openPage = (v: PrsView): HTMLElement => {
    row(v, "github/owner/repo/#5").querySelector<HTMLElement>(".chappa-pr-c-votes")!.click();
    return v.host.querySelector<HTMLElement>(".chappa-pr-page")!;
  };

  it("the PR's page links the keys in its title, branch and why lines, as text otherwise", () => {
    const d = deps();
    const v = new PrsView(d);
    v.update(input(withWhy(), { sources: [tracker()] }));
    const page = openPage(v);
    const title = page.querySelector<HTMLElement>(".chappa-page-title")!;
    expect(title.textContent).toBe("#5 Change 5, follows up ABC-77");
    expect([...title.querySelectorAll<HTMLElement>(".chappa-issue-link")].map((l) => l.dataset.url)).toEqual(["https://registry.example/browse/ABC-77"]);
    const field = (name: string) => page.querySelector<HTMLElement>(`.chappa-dt-page-grid dd[data-field="${name}"]`)!;
    expect([...field("Branch").querySelectorAll<HTMLElement>(".chappa-issue-link")].map((l) => l.textContent)).toEqual(["ABC-3"]);
    const why = field("Why");
    expect(why.textContent).toBe("Reopens ABC-9 <b>later</b>");
    expect(why.querySelector("b")).toBeNull();
    const key = why.querySelector<HTMLElement>(".chappa-issue-link")!;
    expect(key.textContent).toBe("ABC-9");
    key.click();
    expect(d.openLink).toHaveBeenCalledWith("fx", "https://registry.example/browse/ABC-9");
    // The page stays open: a key opens the tracker, nothing else.
    expect(v.host.querySelector(".chappa-pr-page")).toBe(page);
    // Trust withdrawn: the same page draws them as plain text.
    v.update(input(withWhy(), { sources: [tracker({ trusted: false })] }));
    expect(page.querySelector(".chappa-issue-link")).toBeNull();
    expect(title.textContent).toBe("#5 Change 5, follows up ABC-77");
    expect(field("Why").textContent).toBe("Reopens ABC-9 <b>later</b>");
    v.dispose();
  });
});

describe("PrsView: the summary line and what a source declares about its page", () => {
  const declaring = (look: { headerActions?: string[]; layout?: unknown }): ipc.SourceDto => {
    const s = source("a", ["prs"], { label: "A", manifestId: "a" });
    s.views[0] = { ...s.views[0], ...look } as (typeof s.views)[0];
    return s;
  };
  const shown = [{ sourceId: "a", sourceLabel: "A" }];
  const actionsOf = (el: Element | null) =>
    [...(el?.querySelectorAll<HTMLButtonElement>(".chappa-sv-action") ?? [])].map((b) => [b.dataset.action, b.textContent, b.disabled, b.title]);
  const endpoint = (id: string, label: string, over: Partial<{ mutates: boolean; confirm: string | null }> = {}, verdict = ok): ipc.SourceActionDto => ({
    action: { kind: "endpoint", id, label, mutates: false, confirm: null, params: null, note: null, ...over } as ipc.SourceActionDto["action"],
    verdict,
    needsPrompt: false,
  });

  it("under the title: who opened it with branch → target, then why it is here, one line each with the whole text on hover", () => {
    const why = "the release branch is frozen until the incident review on Friday has signed off every open change";
    const v = new PrsView(deps());
    v.update(input([payload("a", prsBody([pr("#1", { author: { name: "Alex" }, sourceBranch: "feature/a-very-long-branch-name", targetBranch: "release/2026.01", reasons: [why, "<i>not markup</i>"] })]))]));
    const r = row(v, "github/owner/repo/#1");
    const by = r.querySelector<HTMLElement>(".chappa-pr-by")!;
    const line = r.querySelector<HTMLElement>(".chappa-pr-why")!;
    expect([by.textContent, by.title]).toEqual(["Alex | feature/a-very-long-branch-name → release/2026.01", "Alex | feature/a-very-long-branch-name → release/2026.01"]);
    expect([line.textContent, line.title]).toEqual([`${why} · <i>not markup</i>`, `${why} · <i>not markup</i>`]);
    expect(line.querySelector("i")).toBeNull();
    expect(document.head.textContent).toMatch(/\.chappa-pr-by,\.chappa-pr-why\{[^}]*text-overflow:ellipsis;white-space:nowrap;/);
    v.dispose();
  });

  it("an old manifest draws the page as before: the built-in columns, no header buttons, no row buttons", async () => {
    const d = deps();
    const v = new PrsView(d);
    v.update(input(undefined, { sources: [source("fx", ["prs"])], shown: [{ sourceId: "fx", sourceLabel: "Fixture" }] }));
    await FLUSH();
    expect([...v.host.querySelectorAll(".chappa-dt-cols > *")].map((c) => c.textContent)).toEqual(PR_COLUMNS);
    expect(v.host.querySelector(".chappa-sv-header-actions")).toBeNull();
    expect([...v.host.querySelectorAll(".chappa-dt-primary")].every((p) => p.childElementCount === 0)).toBe(true);
    // Only the source's banner (the view's own) was asked about; no row.
    expect((d.actions as ReturnType<typeof vi.fn>).mock.calls.every((c) => c[2] === null)).toBe(true);
    v.dispose();
  });

  it("header buttons of the shown source only, as the view's own; a change confirms before it runs", async () => {
    const run = vi.fn(async () => ({ kind: "done", message: "ok" }) as ipc.ActionOutcomeDto);
    const d = deps({
      run,
      actions: vi.fn(async (_s: string, _v: string, key: string | null) =>
        key === null ? [endpoint("request-reviews", "Request reviews", { mutates: true, confirm: "Ask the default reviewers?" }), endpoint("resync", "Sync now")] : [],
      ),
    });
    const v = new PrsView(d);
    document.body.appendChild(v.host);
    const body = prsBody([pr("#1")]);
    v.update(input([payload("a", body)], { sources: [declaring({ headerActions: ["request-reviews"] })], shown }));
    await FLUSH();
    const header = v.host.querySelector(".chappa-sv-header-actions");
    // The banner's "resync" is the view's own too, but not a header id.
    expect(actionsOf(header)).toEqual([["request-reviews", "Request reviews", false, "Changes something; asks first"]]);
    header!.querySelector<HTMLButtonElement>("button")!.click();
    await FLUSH();
    expect(document.querySelector(".chappa-dialog")?.textContent).toContain("Ask the default reviewers?");
    document.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await FLUSH();
    expect(run).toHaveBeenCalledWith("a", "prs", null, "request-reviews", true, null);
    // Picking another source drops them.
    v.update(input([payload("b", body)], { sources: [declaring({ headerActions: ["request-reviews"] }), source("b", ["prs"])], shown: [{ sourceId: "b", sourceLabel: "B" }] }));
    await FLUSH();
    expect(actionsOf(header)).toEqual([]);
    v.dispose();
  });

  it("primary row buttons: only the declared ids a PR carries, judged by Rust, beside Open", async () => {
    const d = deps({
      actions: vi.fn(async (_s: string, _v: string, key: string | null) =>
        key === "github:owner/repo:#1" ? [endpoint("merge", "Merge", {}, { ...ok, enabled: false, reason: "checks are failing" }), endpoint("ping", "Ping")] : [],
      ),
    });
    const v = new PrsView(d);
    const withActions = pr("#1", { actions: [{ kind: "endpoint", id: "merge", label: "Merge", mutates: false }, { kind: "endpoint", id: "ping", label: "Ping", mutates: false }] });
    v.update(input([payload("a", prsBody([withActions, pr("#2")]))], { sources: [declaring({ layout: { table: false, columns: [], sort: null, primary: ["merge"] } })], shown }));
    await FLUSH();
    expect(actionsOf(row(v, "github/owner/repo/#1").querySelector(".chappa-dt-primary"))).toEqual([["merge", "Merge", true, "checks are failing"]]);
    expect(row(v, "github/owner/repo/#2").querySelector(".chappa-dt-primary")!.childElementCount).toBe(0);
    expect(d.actions).not.toHaveBeenCalledWith("a", "prs", "github:owner/repo:#2");
    expect(d.run).not.toHaveBeenCalled();
    v.dispose();
  });

  it("a table layout: declared columns from the PR's fields and own cells, the declared order, the summary lines under the title", async () => {
    const layout = {
      table: true,
      columns: [
        { key: "number", label: "#", align: "right" },
        { key: "title", label: "Title", sortable: true },
        { key: "author", label: "Author", kind: "user" },
        { key: "size", label: "Lines", kind: "number", sortable: true },
        { key: "url", label: "Link", kind: "link" },
      ],
      sort: { key: "size", dir: "asc" },
      primary: [],
    };
    const d = deps();
    const v = new PrsView(d);
    const body = prsBody([pr("#1", { cells: { size: 120 }, sourceBranch: "a", targetBranch: "main", reasons: ["waiting on a decision"] }), pr("#2", { cells: { size: 34 } }), pr("#3")]);
    v.update(input([payload("a", body)], { sources: [declaring({ layout })], shown }));
    const order = () => [...v.host.querySelectorAll<HTMLElement>(".chappa-pr-row")].map((r) => r.dataset.id);
    expect(order()).toEqual(["github/owner/repo/#2", "github/owner/repo/#1", "github/owner/repo/#3"]);
    const r = row(v, "github/owner/repo/#1");
    expect([...r.querySelectorAll<HTMLElement>(".chappa-lt-cell")].map((c) => c.querySelector(".chappa-lt-value, .chappa-sv-title")?.textContent)).toEqual(["#1", "Change #1", "Alex", "120", "Open"]);
    expect(r.querySelector('[data-col="number"]')?.getAttribute("data-align")).toBe("right");
    expect([...r.querySelectorAll<HTMLElement>(".chappa-lt-subline")].map((l) => [l.textContent, l.title])).toEqual([
      ["Alex | a → main", "Alex | a → main"],
      ["waiting on a decision", "waiting on a decision"],
    ]);
    // A link cell opens through the checked opener, not the row.
    r.querySelector<HTMLButtonElement>('[data-col="url"] button')!.click();
    await FLUSH();
    expect(d.openLink).toHaveBeenCalledWith("a", "https://registry.example/owner/repo/pull/1");
    expect(v.openPrPage).toBeNull();
    // The title opens the PR's page.
    r.querySelector<HTMLButtonElement>(".chappa-sv-title")!.click();
    expect(v.openPrPage?.id).toBe("github/owner/repo/#1");
    v.dispose();
  });
});

describe("PrsView: copying a row", () => {
  const formats = (v: PrsView): string[] => [...v.host.querySelectorAll<HTMLElement>(".chappa-copy-item")].map((i) => i.dataset.format!);
  const clips: string[] = [];
  beforeEach(() => {
    clips.length = 0;
    Object.defineProperty(navigator, "clipboard", { value: { writeText: vi.fn(async (t: string) => void clips.push(t)) }, configurable: true });
  });

  it("the ID is repo#number as the row shows them; each format copies its own text", async () => {
    const d = deps();
    const v = new PrsView(d);
    v.update(input());
    const r = row(v, "github/owner/repo/#1");
    r.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
    expect(formats(v)).toEqual(["id-title", "id", "link", "rich"]);
    for (const f of ["id", "id-title", "link", "rich"]) {
      r.querySelector<HTMLButtonElement>(".chappa-dt-copy")!.click();
      v.host.querySelector<HTMLButtonElement>(`.chappa-copy-item[data-format="${f}"]`)!.click();
      await FLUSH();
    }
    expect(clips).toEqual([
      "owner/repo#1",
      "owner/repo#1 Change 1",
      "https://registry.example/owner/repo/pull/1",
      // jsdom has no rich clipboard: the titled link goes as Markdown.
      "[owner/repo#1 Change 1](https://registry.example/owner/repo/pull/1)",
    ]);
    expect(d.said.at(-1)).toBe("Copied a link to owner/repo#1 as Markdown");
    // The row's page did not open.
    expect(v.openPrPage).toBeNull();
    v.dispose();
  });

  it("a PR without a link offers no link formats; Ctrl+Shift+C says it has none", async () => {
    const d = deps();
    const v = new PrsView(d);
    v.update(input([payload("fx", prsBody([pr("#4", { url: "" })]), { sourceLabel: "Fixture" })]));
    const r = row(v, "github/owner/repo/#4");
    r.querySelector<HTMLButtonElement>(".chappa-dt-copy")!.click();
    expect(formats(v)).toEqual(["id-title", "id"]);
    r.dispatchEvent(new KeyboardEvent("keydown", { key: "C", ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }));
    await FLUSH();
    expect(clips).toEqual([]);
    expect(d.said).toEqual(["owner/repo#4 has no link to copy."]);
    v.dispose();
  });
});

describe("PrsView: a pull request's own page", () => {
  const onForge = (url: string): boolean => url.startsWith("https://registry.example/");

  it("a row on a forge host opens the PR's own page; its menu offers it first, the details second", () => {
    const opened: string[] = [];
    const v = new PrsView(deps({ openPullRequest: (u) => void opened.push(u), readsPullRequest: onForge }));
    v.update(input());
    row(v, "github/owner/repo/#1").querySelector<HTMLButtonElement>(".chappa-sv-title")!.click();
    expect(opened).toEqual(["https://registry.example/owner/repo/pull/1"]);
    expect(v.openPrPage).toBeNull();
    openMenu(v, "github/owner/repo/#1");
    const entries = [...menu(v)!.querySelectorAll<HTMLButtonElement>(".chappa-dt-menu-entry")];
    expect(entries.map((b) => b.textContent)).toEqual(["Open", "Open details"]);
    entries[1].click();
    expect(v.openPrPage?.id).toBe("github/owner/repo/#1");
    v.dispose();
  });

  it("a row on a host the app does not read keeps opening its details", () => {
    const opened: string[] = [];
    const v = new PrsView(deps({ openPullRequest: (u) => void opened.push(u), readsPullRequest: () => false }));
    v.update(input());
    row(v, "github/owner/repo/#1").querySelector<HTMLButtonElement>(".chappa-sv-title")!.click();
    expect(opened).toEqual([]);
    expect(v.openPrPage?.id).toBe("github/owner/repo/#1");
    v.dispose();
  });

  it("a row of a forge the page cannot read never opens it, whatever its address", () => {
    const opened: string[] = [];
    const v = new PrsView(deps({ openPullRequest: (u) => void opened.push(u), readsPullRequest: () => true }));
    const data = input();
    for (const g of [...data.model.mine, ...data.model.reviewing, ...data.model.all]) for (const r of g.rows) r.forge = "Forgejo";
    v.update(data);
    row(v, "github/owner/repo/#1").querySelector<HTMLButtonElement>(".chappa-sv-title")!.click();
    expect(opened).toEqual([]);
    expect(v.openPrPage?.id).toBe("github/owner/repo/#1");
    openMenu(v, "github/owner/repo/#1");
    const entries = [...menu(v)!.querySelectorAll<HTMLButtonElement>(".chappa-dt-menu-entry")];
    expect(entries.map((b) => b.textContent)).toEqual(["Open details"]);
    v.dispose();
  });

  it("Open PR URL… asks for an address and opens only a pull request address", async () => {
    const opened: string[] = [];
    const d = deps({ openPullRequest: (u) => void opened.push(u) });
    const v = new PrsView(d);
    document.body.appendChild(v.host);
    v.update(input());
    const ask = async (text: string): Promise<void> => {
      v.host.querySelector<HTMLButtonElement>('[data-action="openPrUrl"]')!.click();
      await FLUSH();
      const field = document.querySelector<HTMLInputElement>(".chappa-dialog-input")!;
      field.value = text;
      document.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
      await FLUSH();
    };
    await ask("https://example.com/not/a/pr");
    expect(opened).toEqual([]);
    expect(d.said).toEqual(["That is not a GitHub or Azure DevOps pull request address."]);
    await ask(" https://github.com/o/r/pull/9 ");
    expect(opened).toEqual(["https://github.com/o/r/pull/9"]);
    v.dispose();
    v.host.remove();
  });

  it("without the page there is no Open PR URL… button", () => {
    const v = new PrsView(deps());
    expect(v.host.querySelector('[data-action="openPrUrl"]')).toBeNull();
    v.dispose();
  });
});
