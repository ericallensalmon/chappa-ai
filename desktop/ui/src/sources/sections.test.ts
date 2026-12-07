// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { SectionsBlock, bannerEl, paintBanners, readBanners, readSection, readSections, type SectionsContext } from "./sections";
import { fixture } from "./test-utils";
import type { SourceViewDeps } from "./view_common";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const ok: ipc.ActionVerdictDto = { enabled: true, reason: null, hidden: false, cwd: null, tool: null };

function deps(over: Partial<SourceViewDeps> = {}): SourceViewDeps & { said: string[] } {
  const said: string[] = [];
  return {
    actions: vi.fn(async () => []),
    run: vi.fn(async () => ({ kind: "done", message: "pong" }) as ipc.ActionOutcomeDto),
    openLink: vi.fn(async () => {}),
    onClose: vi.fn(),
    say: (t) => void said.push(t),
    now: () => Date.parse("2026-01-15T10:03:00Z"),
    said,
    ...over,
  };
}

const details = () => readSections(fixture("work").items[0].sections);
const target = { sourceId: "fx", sourceLabel: "Fixture", view: "work", key: "ABC-1" };
const ctx = (over: Partial<SectionsContext> = {}): SectionsContext => ({ sourceId: "fx", target, version: "fx:1", ...over });

describe("reading sections and banners", () => {
  it("reads the fixture's section as sent", () => {
    expect(details()).toEqual([
      {
        id: "details",
        title: "Details",
        collapsed: false,
        rows: [
          { label: "Branch", value: "abc-1-health" },
          { label: "Docs", links: [{ label: "Spec", url: "https://registry.example/docs/abc-1" }], badges: [{ text: "draft", tone: "muted" }] },
        ],
        more: { label: "Show history", rows: [{ label: "Created", value: "2026-01-02" }] },
        actions: [{ kind: "link", id: "open-docs", label: "Open docs", url: "https://registry.example/docs/abc-1" }],
      },
    ]);
  });

  it("is lenient: id and title required, label-less rows and url-less links dropped, empty more dropped, first of a repeated id kept", () => {
    expect(readSection({ id: "x" })).toBeNull();
    expect(readSection({ title: "x" })).toBeNull();
    expect(readSection("x")).toBeNull();
    expect(readSections([{ id: "a", title: "A", rows: [{ label: "L", value: 3, links: [{ label: "no url" }, { url: "https://registry.example/x" }] }], more: { label: "More", rows: [] } }, { id: "a", title: "Again" }, null])).toEqual([
      { id: "a", title: "A", collapsed: false, rows: [{ label: "L", links: [{ label: "https://registry.example/x", url: "https://registry.example/x" }] }] },
    ]);
    expect(readSections("nope")).toEqual([]);
  });

  it("banners: id and title required, unknown tone is info, lines kept as text", () => {
    expect(readBanners([{ id: "a", tone: "bad", title: "A", lines: ["one", 2, "[two](https://x.example)"] }, { id: "b", tone: "loud", title: "B" }, { title: "no id" }])).toEqual([
      { id: "a", tone: "bad", title: "A", lines: ["one", "two"] },
      { id: "b", tone: "info", title: "B", lines: [] },
    ]);
  });
});

describe("SectionsBlock", () => {
  it("draws title, label/value rows, links through the checked opener, badges, the folded more rows", async () => {
    const d = deps();
    const b = new SectionsBlock(d);
    b.update(details(), ctx());
    const sec = b.el.querySelector<HTMLElement>('.chappa-sec[data-section="details"]')!;
    expect(sec.querySelector(".chappa-sec-head")?.textContent).toBe("▾ Details");
    const rows = [...sec.querySelectorAll<HTMLElement>(".chappa-sec-body > .chappa-sec-row")];
    expect(rows.map((r) => r.querySelector(".chappa-sec-label")?.textContent)).toEqual(["Branch", "Docs"]);
    expect(rows[0].querySelector(".chappa-sec-value")?.textContent).toBe("abc-1-health");
    expect(rows[1].querySelector(".chappa-sv-chip")?.textContent).toBe("draft");
    rows[1].querySelector<HTMLButtonElement>(".chappa-sec-link")!.click();
    expect(d.openLink).toHaveBeenCalledWith("fx", "https://registry.example/docs/abc-1");
    const more = sec.querySelector<HTMLButtonElement>(".chappa-sec-more")!;
    expect(more.textContent).toBe("▸ Show history");
    expect(sec.querySelector(".chappa-sec-more-rows")?.classList.contains("folded")).toBe(true);
    more.click();
    expect(sec.querySelector(".chappa-sec-more")?.textContent).toBe("▾ Show history");
    expect(sec.querySelector(".chappa-sec-more-rows")?.classList.contains("folded")).toBe(false);
    expect(sec.querySelector(".chappa-sec-more-rows .chappa-sec-value")?.textContent).toBe("2026-01-02");
    await FLUSH();
  });

  it("collapses on its head, starts collapsed when the source says so, and keeps the choice across updates", () => {
    const b = new SectionsBlock(deps());
    const s = [{ id: "a", title: "A", collapsed: true, rows: [{ label: "L" }] }];
    b.update(s, ctx());
    const sec = () => b.el.querySelector<HTMLElement>('.chappa-sec[data-section="a"]')!;
    expect(sec().classList.contains("collapsed")).toBe(true);
    expect(sec().querySelector(".chappa-sec-head")?.getAttribute("aria-expanded")).toBe("false");
    sec().querySelector<HTMLButtonElement>(".chappa-sec-head")!.click();
    expect(sec().classList.contains("collapsed")).toBe(false);
    const node = sec();
    b.update([{ ...s[0], rows: [{ label: "L2" }] }], ctx({ version: "fx:2" }));
    expect(sec()).toBe(node);
    expect(sec().classList.contains("collapsed")).toBe(false);
    expect(sec().querySelector(".chappa-sec-label")?.textContent).toBe("L2");
    b.update([], ctx());
    expect(b.el.children.length).toBe(0);
  });

  it("section actions: only the section's own ids out of the item's judged list, run against the item", async () => {
    const actions = vi.fn(async (): Promise<ipc.SourceActionDto[]> => [
      { action: { kind: "endpoint", id: "ping", label: "Ping", mutates: false, confirm: null, params: null, note: null }, verdict: ok, needsPrompt: false },
      { action: { kind: "link", id: "open-docs", label: "Open docs", url: "https://registry.example/docs/abc-1" }, verdict: ok, needsPrompt: false },
    ]);
    const d = deps({ actions });
    const b = new SectionsBlock(d);
    b.update(details(), ctx());
    await FLUSH();
    expect(actions).toHaveBeenCalledWith("fx", "work", "ABC-1");
    const buttons = [...b.el.querySelectorAll<HTMLButtonElement>(".chappa-sv-action")];
    expect(buttons.map((x) => x.dataset.action)).toEqual(["open-docs"]);
    buttons[0].click();
    await FLUSH();
    expect(d.run).toHaveBeenCalledWith("fx", "work", "ABC-1", "open-docs", false, null);
    // The same version does not ask again.
    b.update(details(), ctx());
    expect(actions).toHaveBeenCalledTimes(1);
  });

  it("without a target, a section's actions are drawn disabled with the reason and never ask Rust", () => {
    const d = deps();
    const b = new SectionsBlock(d);
    b.update(details(), ctx({ target: null, reason: "not here" }));
    const btn = b.el.querySelector<HTMLButtonElement>(".chappa-sv-action")!;
    expect([btn.textContent, btn.disabled, btn.title]).toEqual(["Open docs", true, "not here"]);
    expect(d.actions).not.toHaveBeenCalled();
  });
});

describe("banners", () => {
  it("tone, title, lines; actions judged under the banner's id", async () => {
    const actions = vi.fn(async (): Promise<ipc.SourceActionDto[]> => [
      { action: { kind: "endpoint", id: "resync", label: "Resync", mutates: false, confirm: null, params: null, note: null }, verdict: ok, needsPrompt: false },
    ]);
    const d = deps({ actions });
    const [banner] = readBanners([{ id: "sync", tone: "warn", title: "Syncing", lines: ["a minute old"], actions: [{ kind: "endpoint", id: "resync", label: "Resync", mutates: false }] }]);
    const el = bannerEl(d, banner, ctx({ target: { ...target, key: "sync" } }));
    expect(el.dataset.tone).toBe("warn");
    expect(el.querySelector(".chappa-banner-title")?.textContent).toBe("Syncing");
    expect(el.querySelector(".chappa-banner-line")?.textContent).toBe("a minute old");
    await FLUSH();
    expect(actions).toHaveBeenCalledWith("fx", "work", "sync");
    expect(el.querySelector<HTMLButtonElement>(".chappa-sv-action")?.textContent).toBe("Resync");
  });

  it("paintBanners redraws only when they changed", () => {
    const parent = document.createElement("div");
    const [banner] = readBanners([{ id: "a", tone: "info", title: "A" }]);
    paintBanners(parent, deps(), [{ banner, ctx: ctx() }]);
    const first = parent.firstElementChild;
    paintBanners(parent, deps(), [{ banner, ctx: ctx() }]);
    expect(parent.firstElementChild).toBe(first);
    paintBanners(parent, deps(), []);
    expect(parent.children.length).toBe(0);
  });
});

describe("actions on a section's rows", () => {
  // A stack's Repos block: its worktrees with their own buttons, the repos
  // the item lacks folded into one line, each with its Add.
  const repos = (): ReturnType<typeof readSections> =>
    readSections([
      {
        id: "repos",
        title: "Repos",
        rows: [{ label: "api", value: "task/ABC-1 · 1a2b3c4d", actions: [{ kind: "terminal", id: "terminal:api", label: "Terminal", cwd: "/w/api" }] }],
        more: {
          label: "+2 repositories not in this item",
          rows: [
            { label: "web", value: "not in this item", actions: [{ kind: "endpoint", id: "add-repo:web", label: "Add", mutates: true, confirm: "Add web", preview: true }] },
            { label: "docs", value: "not in this item", actions: [{ kind: "endpoint", id: "add-repo:docs", label: "Add", mutates: true, confirm: "Add docs" }] },
          ],
        },
      },
    ]);
  const judged = (): ipc.SourceActionDto[] => [
    { action: { kind: "terminal", id: "terminal:api", label: "Terminal", cwd: "/w/api", command: [], env: {} }, verdict: ok, needsPrompt: false },
    { action: { kind: "endpoint", id: "add-repo:web", label: "Add", mutates: true, confirm: "Add web", params: null, note: null, preview: true }, verdict: ok, needsPrompt: false },
    { action: { kind: "endpoint", id: "add-repo:docs", label: "Add", mutates: true, confirm: "Add docs", params: null, note: null }, verdict: ok, needsPrompt: false },
  ];

  it("each row draws its own buttons, named for it, and the rest fold into one line that Enter opens", async () => {
    const actions = vi.fn(async () => judged());
    const b = new SectionsBlock(deps({ actions }));
    b.update(repos(), ctx());
    await FLUSH();
    expect(actions).toHaveBeenCalledWith("fx", "work", "ABC-1");
    const rows = [...b.el.querySelectorAll<HTMLElement>(".chappa-sec-row")];
    const buttonsOf = (row: HTMLElement) => [...row.querySelectorAll<HTMLButtonElement>(".chappa-sec-row-actions .chappa-sv-action")];
    expect(rows.map((r) => r.querySelector(".chappa-sec-label")!.textContent)).toEqual(["api", "web", "docs"]);
    expect(buttonsOf(rows[0]).map((x) => [x.dataset.action, x.textContent, x.getAttribute("aria-label")])).toEqual([["terminal:api", "Terminal", "Terminal (api)"]]);
    expect(buttonsOf(rows[1]).map((x) => [x.dataset.action, x.getAttribute("aria-label")])).toEqual([["add-repo:web", "Add (web)"]]);
    expect(buttonsOf(rows[2]).map((x) => x.dataset.action)).toEqual(["add-repo:docs"]);
    // No section-level button bar: the buttons are the rows'.
    expect(b.el.querySelectorAll(".chappa-sec-body > .chappa-sv-actions")).toHaveLength(0);
    // Folded by default; the toggle is a button (Enter and Space press it).
    const toggle = b.el.querySelector<HTMLButtonElement>(".chappa-sec-more")!;
    expect([toggle.tagName, toggle.textContent, toggle.getAttribute("aria-expanded")]).toEqual(["BUTTON", "▸ +2 repositories not in this item", "false"]);
    expect(b.el.querySelector(".chappa-sec-more-rows")!.classList.contains("folded")).toBe(true);
    toggle.click();
    const opened = b.el.querySelector<HTMLButtonElement>(".chappa-sec-more")!;
    expect([opened.textContent, opened.getAttribute("aria-expanded")]).toEqual(["▾ +2 repositories not in this item", "true"]);
    expect(b.el.querySelector(".chappa-sec-more-rows")!.classList.contains("folded")).toBe(false);
  });

  it("without a target a row's buttons are drawn disabled with the reason, and Rust is not asked", () => {
    const d = deps();
    const b = new SectionsBlock(d);
    b.update(repos(), ctx({ target: null, reason: "not here" }));
    const btns = [...b.el.querySelectorAll<HTMLButtonElement>(".chappa-sec-row-actions .chappa-sv-action")];
    expect(btns.map((x) => [x.textContent, x.disabled, x.title])).toEqual([
      ["Terminal", true, "not here"],
      ["Add", true, "not here"],
      ["Add", true, "not here"],
    ]);
    expect(d.actions).not.toHaveBeenCalled();
  });

  it("reads a row's actions, and a section counts as carrying actions through its rows", async () => {
    const [s] = repos();
    expect(s.rows[0].actions?.map((a) => a.id)).toEqual(["terminal:api"]);
    expect(s.more?.rows.map((r) => r.actions?.[0].id)).toEqual(["add-repo:web", "add-repo:docs"]);
    const { sectionHasActions } = await import("./sections");
    expect(sectionHasActions(s)).toBe(true);
    expect(sectionHasActions(readSections([{ id: "x", title: "X", rows: [{ label: "a", value: "b" }] }])[0])).toBe(false);
  });
});
