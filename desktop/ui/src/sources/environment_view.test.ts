// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { buildEnvironmentModel, type EnvSourceInfo } from "./environment_model";
import {
  ENV_COLUMNS,
  EnvironmentView,
  META_FOLD_CHARS,
  environmentEmptyText,
  groupFoldKey,
  metaText,
  notDeployedKey,
  type EnvironmentViewInput,
} from "./environment_view";
import { fixture, healthFixture, payload } from "./test-utils";
import type { SourceViewDeps } from "./view_common";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const NOW = Date.parse("2026-01-15T10:03:00Z");
const ok: ipc.ActionVerdictDto = { enabled: true, reason: null, hidden: false, cwd: null, tool: null };

function deps(over: Partial<SourceViewDeps> = {}): SourceViewDeps & { said: string[] } {
  const said: string[] = [];
  return {
    actions: vi.fn(async () => []),
    run: vi.fn(async () => ({ kind: "done", message: "pong" }) as unknown as ipc.ActionOutcomeDto),
    openLink: vi.fn(async () => {}),
    onClose: vi.fn(),
    say: (t) => void said.push(t),
    now: () => NOW,
    said,
    ...over,
  };
}

type Body = Record<string, unknown> & { components: Record<string, unknown>[]; groups: Record<string, unknown>[] };
/** The fixture as a source that sends no `severity` sends it: only its
 *  first fact section (the others mark severities), so the header is the
 *  one such a source always had. */
const body = (): Body => {
  const b = fixture("environment") as unknown as Body & { facts: unknown[] };
  return { ...b, facts: b.facts.slice(0, 1) };
};
/** The whole fixture: its facts carry severities and placements. */
const quietBody = (): Body => fixture("environment") as unknown as Body;
const fx = (b: unknown = body(), id = "fx", label = "Fixture") => payload(id, b, { sourceLabel: label });
function input(payloads = [fx()], over: Partial<EnvironmentViewInput> = {}): EnvironmentViewInput {
  return { model: buildEnvironmentModel(payloads), servedBy: ["Fixture"], versions: { fx: 1 }, ...over };
}

const row = (v: EnvironmentView, key: string): HTMLElement | null => v.host.querySelector<HTMLElement>(`.chappa-env-row[data-key="${key}"]`);
const rowIds = (v: EnvironmentView): string[] => [...v.host.querySelectorAll<HTMLElement>(".chappa-env-row")].map((r) => r.dataset.id!);
const toggle = (v: EnvironmentView, source = "fx"): HTMLButtonElement =>
  v.host.querySelector<HTMLButtonElement>(`.chappa-env-block[data-source="${source}"] .chappa-env-toggle`)!;
const groupHead = (v: EnvironmentView, id: string, source = "fx"): HTMLButtonElement =>
  v.host.querySelector<HTMLButtonElement>(`.chappa-env-block[data-source="${source}"] .chappa-env-group[data-group="${id}"] .chappa-env-group-toggle`)!;
const folded = (v: EnvironmentView, id: string, source = "fx"): boolean =>
  v.host.querySelector(`.chappa-env-block[data-source="${source}"] .chappa-env-group[data-group="${id}"]`)!.classList.contains("folded");
const stored = (key: string): string | null => window.localStorage.getItem(`chappa-ai.section-collapsed.${key}`);
const endpoint = (a: Record<string, unknown> & { id: string; label: string }): ipc.SourceActionDto => ({
  action: { kind: "endpoint", mutates: false, confirm: null, params: null, note: null, ...a } as unknown as ipc.SourceActionDto["action"],
  verdict: ok,
  needsPrompt: false,
});

/** The fixture with a stack-wide action and a group's action. */
function withActions(): Body {
  const b = body();
  b.actions = [{ kind: "endpoint", id: "up", label: "Bring up", mutates: true, confirm: "Bring the stack up" }];
  b.groups[1] = { ...b.groups[1], actions: [{ kind: "endpoint", id: "app:up", label: "Up", mutates: true, confirm: "Run the up script" }] };
  return b;
}

beforeEach(() => window.localStorage.clear());
afterEach(() => document.querySelectorAll(".chappa-dialog-backdrop, .chappa-dialog").forEach((d) => d.remove()));

describe("EnvironmentView", () => {
  it("draws the header: name, toned chips, the facts line, banners and alerts, with the back arrow", () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    expect(v.host.querySelector(".chappa-sv-header")?.firstElementChild?.classList.contains("chappa-back-arrow")).toBe(true);
    expect(v.host.querySelector(".chappa-sv-header .chappa-page-title")?.textContent).toBe("Environment");
    expect(v.host.querySelector(".chappa-sv-fresh")?.textContent).toBe("as of 3 min ago");
    expect(v.host.querySelector(".chappa-env-source")?.textContent).toBe("Fixture");
    const chips = [...v.host.querySelectorAll<HTMLElement>(".chappa-env-chips .chappa-sv-chip")].map((c) => `${c.dataset.tone}:${c.textContent}`);
    expect(chips).toEqual([
      "ok:1 up",
      "warn:1 starting",
      "bad:1 unhealthy",
      "bad:1 in a crash loop",
      "bad:1 deployed but not running",
      "muted:1 stopped",
      "muted:1 ran ok",
      "bad:1 failed",
      "muted:1 not deployed",
      "warn:endpoints 1/3",
    ]);
    // Facts as one compact line, and a way to every section and its actions.
    expect([...v.host.querySelectorAll(".chappa-env-fact")].map((f) => f.textContent)).toEqual(["Node:22", "Memory:6.1 GiB free"]);
    expect(v.host.querySelector(".chappa-env-details-link")?.textContent).toBe("Details");
    expect(v.host.querySelector(".chappa-env-banners .chappa-banner-title")?.textContent).toBe("Images are out of date");
    expect([...v.host.querySelectorAll<HTMLElement>(".chappa-env-alert")].map((a) => `${a.dataset.severity}:${a.textContent}`)).toEqual([
      "bad:db is unhealthy",
      "warn:web is slow to start",
      "warn:Disk is 85 percent full",
    ]);
    v.dispose();
  });

  it("groups in the source's order, each header '<label> (up/total up)', rows under one column header", () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    expect([...v.host.querySelectorAll(".chappa-env-col")].map((c) => c.textContent)).toEqual(ENV_COLUMNS);
    expect([...v.host.querySelectorAll(".chappa-env-group-toggle")].map((g) => g.textContent)).toEqual([
      "▾ Application (1/4 up)",
      "▾ Data (0/2 up)",
      "▾ Jobs (0/2 up)",
    ]);
    // Not deployed hidden by default; group order, then the source's order.
    expect(rowIds(v)).toEqual(["api", "web", "worker", "mailer", "db", "queue", "migrate", "seed"]);
    v.dispose();
  });

  it("a row is one dense line: state pill, name with badges and a muted second line, mode and ref, uptime, endpoint pill, links", () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    const api = row(v, "fx|api")!;
    expect(api.querySelectorAll(".chappa-env-cell").length).toBe(ENV_COLUMNS.length);
    const pill = api.querySelector<HTMLElement>(".chappa-env-c-state .chappa-env-pill")!;
    expect([pill.dataset.tone, pill.textContent]).toEqual(["ok", "up"]);
    expect(api.querySelector(".chappa-env-name")?.textContent).toBe("API");
    expect([...api.querySelectorAll(".chappa-env-badges .chappa-sv-chip")].map((c) => c.textContent)).toEqual(["dev"]);
    const sub = api.querySelector<HTMLElement>(".chappa-env-sub")!;
    expect([sub.textContent, sub.title]).toEqual(["Serving from your working copy", "Serving from your working copy"]);
    expect(api.querySelector(".chappa-env-mode")?.textContent).toBe("dev");
    expect(api.querySelector<HTMLElement>(".chappa-env-mode")!.title).toContain("working copy");
    expect(api.querySelector(".chappa-env-ref")?.textContent).toBe("1a2b3c4 abc-1-health");
    expect(api.querySelector(".chappa-env-uptime")?.textContent).toBe("3h 12m");
    const ep = api.querySelector<HTMLElement>(".chappa-env-endpoint")!;
    expect([ep.textContent, ep.dataset.tone]).toEqual(["answers", "ok"]);
    expect(ep.title).toContain("https://dev.example.test/api/health");
    expect(row(v, "fx|web")!.querySelector(".chappa-env-endpoint")?.textContent).toBe("no answer");
    expect(row(v, "fx|queue")!.querySelector(".chappa-env-endpoint")?.textContent).toBe("–");
    expect(row(v, "fx|db")!.querySelector(".chappa-env-ref")?.textContent).toBe("registry.example/db:16");
    // Links: the browser one first, each with its whole URL as the tooltip.
    const links = [...api.querySelectorAll<HTMLButtonElement>(".chappa-env-link")];
    expect(links.map((l) => [l.textContent, l.dataset.browser ?? ""])).toEqual([
      ["https://dev.example.test/api", "true"],
      ["https://dev.example.test/api/docs", ""],
    ]);
    expect(links[0].title).toBe("Open https://dev.example.test/api in the browser");
    // No action buttons on a row until it is reached.
    expect(api.querySelector(".chappa-sv-action")).toBeNull();
    // A one-shot carries its chip; component alerts mark the row.
    expect([...row(v, "fx|migrate")!.querySelectorAll(".chappa-env-badges .chappa-sv-chip")].map((c) => c.textContent)).toEqual(["one-shot"]);
    expect(row(v, "fx|db")!.dataset.alert).toBe("bad");
    expect(row(v, "fx|web")!.dataset.alert).toBe("warn");
    expect(row(v, "fx|api")!.dataset.alert).toBeUndefined();
    v.dispose();
  });

  it("a group folds from its header and stays folded for that stack only, across pages", () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    groupHead(v, "data").click();
    expect(groupHead(v, "data").textContent).toBe("▸ Data (0/2 up)");
    expect(groupHead(v, "data").getAttribute("aria-expanded")).toBe("false");
    expect(folded(v, "data")).toBe(true);
    expect(stored(groupFoldKey("fx", "data"))).toBe("1");
    v.dispose();
    const w = new EnvironmentView(deps());
    w.update(input([fx(), fx(body(), "two", "Second")], { servedBy: ["Fixture", "Second"] }));
    expect(folded(w, "data")).toBe(true);
    expect(folded(w, "data", "two")).toBe(false);
    groupHead(w, "data").click();
    expect(folded(w, "data")).toBe(false);
    expect(stored(groupFoldKey("fx", "data"))).toBeNull();
    w.dispose();
  });

  it("not deployed: hidden behind the toggle; shown dimmed in their own group; the choice is remembered per stack", () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    expect(toggle(v).textContent).toBe("Show components that are not deployed (1)");
    expect(toggle(v).getAttribute("aria-pressed")).toBe("false");
    expect(row(v, "fx|search")).toBeNull();
    toggle(v).click();
    expect(toggle(v).getAttribute("aria-pressed")).toBe("true");
    const search = row(v, "fx|search")!;
    expect(search.classList.contains("dim")).toBe(true);
    expect(search.closest<HTMLElement>(".chappa-env-group")?.dataset.group).toBe("data");
    expect(row(v, "fx|db")!.classList.contains("dim")).toBe(false);
    // The group counts only what is deployed.
    expect(groupHead(v, "data").textContent).toBe("▾ Data (0/2 up)");
    expect(stored(notDeployedKey("fx"))).toBe("1");
    v.update(input());
    expect(row(v, "fx|search")).not.toBeNull();
    v.dispose();
    const w = new EnvironmentView(deps());
    w.update(input([fx(), fx(body(), "two", "Second")], { servedBy: ["Fixture", "Second"] }));
    expect(row(w, "fx|search")).not.toBeNull();
    expect(row(w, "two|search")).toBeNull();
    // A group of only not-deployed components says so.
    const b = body();
    b.components = b.components.filter((c) => c.group !== "data" || c.state === "not-deployed");
    w.update(input([fx(b)]));
    expect(groupHead(w, "data").textContent).toBe("▾ Data (1 not deployed)");
    toggle(w).click();
    expect(row(w, "fx|search")).toBeNull();
    // No not-deployed components: no toggle.
    const none = body();
    none.components = none.components.filter((c) => c.state !== "not-deployed");
    w.update(input([fx(none)]));
    expect(toggle(w).hidden).toBe(true);
    w.dispose();
  });

  it("stack-wide actions sit in the header and a group's on its header, asked for with their keys; rows ask for nothing yet", async () => {
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> =>
      key === null
        ? [endpoint({ id: "up", label: "Bring up" }), endpoint({ id: "check-images", label: "Check again" })]
        : key === "data"
          ? [endpoint({ id: "app:up", label: "Up" })]
          : [endpoint({ id: "ping", label: "Ping" })],
    );
    const v = new EnvironmentView(deps({ actions }));
    v.update(input([fx(withActions())]));
    await FLUSH();
    const keys = actions.mock.calls.map((c) => (c as unknown[])[2]);
    expect(keys.filter((k) => k === null).length).toBe(2);
    expect(keys.filter((k) => k !== null)).toEqual(["data", "jobs"]);
    expect([...v.host.querySelectorAll<HTMLElement>(".chappa-sv-header-actions .chappa-sv-action")].map((b) => b.dataset.action)).toEqual(["up"]);
    expect([...v.host.querySelectorAll<HTMLElement>('.chappa-env-group[data-group="data"] .chappa-env-group-actions .chappa-sv-action')].map((b) => b.dataset.action)).toEqual([
      "app:up",
    ]);
    expect(v.host.querySelector('.chappa-env-group[data-group="app"] .chappa-env-group-actions .chappa-sv-action')).toBeNull();
    v.dispose();
  });

  it("the header's Up opens the picker: the default, named selections or ticked groups and components, sent with the call", async () => {
    const up = endpoint({
      id: "up",
      label: "Bring up",
      mutates: true,
      confirm: "Pull api; start api, db.",
      inputs: [
        {
          name: "selection",
          label: "Bring up",
          kind: "choice",
          required: true,
          default: "default",
          max: null,
          options: [
            { value: "default", label: "Default: everything not normally off" },
            { value: "named:backend", label: "backend: api, db" },
            { value: "picked", label: "Only what is ticked below" },
          ],
        },
        { name: "pick", label: "Ticked", kind: "multi", required: false, default: null, max: null, options: [{ value: "group:data", label: "Data (group)" }, { value: "api", label: "API" }] },
      ],
    });
    const d = deps({ actions: vi.fn(async (_s: string, _v: string, key: string | null) => (key === null ? [up] : [])) });
    const v = new EnvironmentView(d);
    document.body.appendChild(v.host);
    v.update(input([fx(withActions())]));
    await FLUSH();
    v.host.querySelector<HTMLButtonElement>('.chappa-sv-header-actions .chappa-sv-action[data-action="up"]')!.click();
    await FLUSH();
    const dialog = document.querySelector<HTMLElement>(".chappa-dialog")!;
    expect(dialog.querySelector(".chappa-dialog-message")?.textContent).toBe("Fixture asks:\nPull api; start api, db.");
    const select = dialog.querySelector<HTMLSelectElement>('select[data-name="selection"]')!;
    expect([...select.options].map((o) => o.value)).toEqual(["", "default", "named:backend", "picked"]);
    expect(select.value).toBe("default");
    expect([...dialog.querySelectorAll<HTMLInputElement>('[data-name="pick"] input')].map((c) => c.value)).toEqual(["group:data", "api"]);
    select.value = "picked";
    dialog.querySelector<HTMLInputElement>('[data-name="pick"] input[value="group:data"]')!.checked = true;
    [...dialog.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "Bring up")!.click();
    await FLUSH();
    expect(d.run).toHaveBeenCalledWith("fx", "environment", null, "up", true, null, undefined, { selection: "picked", pick: ["group:data"] });
    v.host.remove();
    v.dispose();
  });

  it("header buttons: the manifest's declared ones, then the answer's stack-wide ones, in the page header only; a change confirms first", async () => {
    // Rust lists the view's own actions: the declared header ones first,
    // then the answer's, then a banner's (same key, drawn on its banner).
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> =>
      key === null
        ? [
            endpoint({ id: "resync", label: "Sync now" }),
            endpoint({ id: "up", label: "Bring up", mutates: true, confirm: "Bring the stack up?" }),
            endpoint({ id: "check-images", label: "Check again" }),
          ]
        : [],
    );
    const d = deps({ actions });
    const v = new EnvironmentView(d);
    document.body.appendChild(v.host);
    const declaring = { id: "fx", label: "Fixture", trusted: true, views: [{ name: "environment", headerActions: ["resync"], layout: null }] } as unknown as ipc.SourceDto;
    v.update(input([fx(withActions())], { sources: [declaring] }));
    await FLUSH();
    const header = v.host.querySelector(".chappa-sv-header .chappa-sv-header-actions")!;
    expect([...header.querySelectorAll<HTMLElement>(".chappa-sv-action")].map((b) => [b.dataset.action, b.textContent])).toEqual([
      ["resync", "Sync now"],
      ["up", "Bring up"],
    ]);
    // Nothing of the old per-stack cell remains, and the banner's action
    // is not drawn in the header.
    expect(v.host.querySelector(".chappa-env-stack-actions")).toBeNull();
    expect(v.host.querySelector(".chappa-env-block .chappa-sv-header-actions")).toBeNull();
    header.querySelector<HTMLButtonElement>('[data-action="resync"]')!.click();
    await FLUSH();
    expect(d.run).toHaveBeenLastCalledWith("fx", "environment", null, "resync", false, null);
    (d.run as ReturnType<typeof vi.fn>).mockClear();
    header.querySelector<HTMLButtonElement>('[data-action="up"]')!.click();
    await FLUSH();
    expect(document.querySelector(".chappa-dialog")?.textContent).toContain("Bring the stack up?");
    document.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
    await FLUSH();
    expect(d.run).not.toHaveBeenCalled();
    v.host.remove();
    v.dispose();
  });

  it("a stack without header actions draws none, and a source that declares none keeps the answer's buttons", async () => {
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> =>
      key === null ? [endpoint({ id: "up", label: "Bring up" }), endpoint({ id: "check-images", label: "Check again" })] : [],
    );
    const v = new EnvironmentView(deps({ actions }));
    const none = body();
    delete none.actions;
    v.update(input([fx(none)]));
    await FLUSH();
    // An answer that offers no stack-wide action: no header cell.
    expect(v.host.querySelector(".chappa-sv-header-actions")).toBeNull();
    expect(actions.mock.calls.filter((c) => (c as unknown[])[2] === null).length).toBe(1); // its banner's
    v.update(input([fx(withActions())], { versions: { fx: 2 } }));
    await FLUSH();
    expect([...v.host.querySelectorAll<HTMLElement>(".chappa-sv-header-actions .chappa-sv-action")].map((b) => b.dataset.action)).toEqual(["up"]);
    // The answer stops offering it: the header empties.
    v.update(input([fx(none)], { versions: { fx: 3 } }));
    await FLUSH();
    expect(v.host.querySelector(".chappa-sv-header-actions .chappa-sv-action")).toBeNull();
    v.dispose();
  });

  it("two stacks offering the same header action each name their source on the button", async () => {
    const actions = vi.fn(async (): Promise<ipc.SourceActionDto[]> => [endpoint({ id: "up", label: "Bring up" })]);
    const d = deps({ actions });
    const v = new EnvironmentView(d);
    v.update(input([fx(withActions()), fx(withActions(), "two", "Second")], { servedBy: ["Fixture", "Second"], versions: { fx: 1, two: 1 } }));
    await FLUSH();
    const buttons = [...v.host.querySelectorAll<HTMLButtonElement>(".chappa-sv-header-actions .chappa-sv-action")];
    expect(buttons.map((b) => [b.dataset.source, b.textContent])).toEqual([
      ["fx", "Bring up (Fixture)"],
      ["two", "Bring up (Second)"],
    ]);
    buttons[1].click();
    await FLUSH();
    expect(d.run).toHaveBeenLastCalledWith("two", "environment", null, "up", false, null);
    v.dispose();
  });

  it("row actions: shown on hover once the row is reached, and in the keyboard-reachable ⋯ menu", async () => {
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> =>
      key === "api" ? [endpoint({ id: "ping", label: "Ping" })] : [],
    );
    const d = deps({ actions });
    const v = new EnvironmentView(d);
    document.body.appendChild(v.host);
    v.update(input());
    await FLUSH();
    expect(actions.mock.calls.some((c) => (c as unknown[])[2] === "api")).toBe(false);
    const api = row(v, "fx|api")!;
    api.dispatchEvent(new MouseEvent("mouseenter"));
    await FLUSH();
    const hover = api.querySelector<HTMLButtonElement>('.chappa-env-inline .chappa-sv-action[data-action="ping"]')!;
    expect(hover.textContent).toBe("Ping");
    hover.click();
    await FLUSH();
    expect(d.run).toHaveBeenCalledWith("fx", "environment", "api", "ping", false, null);
    // A click on an action does not open the row's page.
    expect(v.host.querySelector(".chappa-env-page")).toBeNull();
    const more = api.querySelector<HTMLButtonElement>(".chappa-env-more")!;
    expect(more.getAttribute("aria-haspopup")).toBe("menu");
    more.focus();
    more.click();
    await FLUSH();
    const menu = v.host.querySelector<HTMLElement>(".chappa-env-menu")!;
    expect(menu.dataset.key).toBe("fx|api");
    expect(more.getAttribute("aria-expanded")).toBe("true");
    expect([...menu.querySelectorAll<HTMLButtonElement>(".chappa-sv-action")].map((b) => b.textContent)).toEqual(["Open details", "Ping"]);
    expect(document.activeElement?.textContent).toBe("Open details");
    // Escape closes the menu, back on its button, without leaving the view.
    menu.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(v.host.querySelector(".chappa-env-menu")).toBeNull();
    expect(document.activeElement).toBe(more);
    expect(d.onClose).not.toHaveBeenCalled();
    more.click();
    v.host.querySelector<HTMLButtonElement>(".chappa-env-menu-open")!.click();
    expect(v.host.querySelector<HTMLElement>(".chappa-env-page")?.dataset.key).toBe("fx|api");
    v.host.remove();
    v.dispose();
  });

  it("clicking a row opens its page with everything, left by the top-left back arrow", async () => {
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> =>
      key === "worker" ? [endpoint({ id: "restart", label: "Restart" })] : [],
    );
    const withRestart = body();
    withRestart.components.find((x) => x.id === "worker")!.actions = [{ kind: "endpoint", id: "restart", label: "Restart", mutates: false }];
    const v = new EnvironmentView(deps({ actions }));
    v.update(input([fx(withRestart)]));
    row(v, "fx|worker")!.click();
    await FLUSH();
    const page = v.host.querySelector<HTMLElement>(".chappa-env-page")!;
    expect(page.dataset.key).toBe("fx|worker");
    expect(v.host.classList.contains("covered")).toBe(true);
    const head = page.querySelector(".chappa-sv-header")!;
    expect(head.firstElementChild?.classList.contains("chappa-back-arrow")).toBe(true);
    expect(head.querySelector(".chappa-page-title")?.textContent).toBe("Worker");
    expect(page.querySelector(".chappa-env-page-state .chappa-env-pill")?.textContent).toBe("deployed but not running");
    const grid = [...page.querySelectorAll(".chappa-env-page-grid dt")].map((dt) => `${dt.textContent}=${dt.nextElementSibling?.textContent}`);
    expect(grid).toEqual(["Id=worker", "Hint=Was running; no stop was requested", "Details=exit 137"]);
    expect([...page.querySelectorAll<HTMLElement>(".chappa-env-page-actions .chappa-sv-action")].map((b) => b.textContent)).toEqual(["Restart"]);
    expect(page.textContent).not.toContain("×");
    // A poll keeps it current; a component no longer reported says so.
    const b = body();
    b.components = b.components.filter((c) => c.id !== "worker");
    v.update(input([fx(b)], { versions: { fx: 2 } }));
    expect(page.querySelector(".chappa-env-gone")?.textContent).toBe("This component is no longer reported.");
    page.querySelector<HTMLButtonElement>(".chappa-back-arrow")!.click();
    expect(v.host.querySelector(".chappa-env-page")).toBeNull();
    expect(v.host.classList.contains("covered")).toBe(false);
    v.dispose();
  });

  it("a component's page shows its sections, links and probe; Details opens every fact section", () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    row(v, "fx|api")!.querySelector<HTMLButtonElement>(".chappa-env-name")!.click();
    const page = v.host.querySelector<HTMLElement>(".chappa-env-page")!;
    expect(page.querySelector('.chappa-sec[data-section="config"]')).not.toBeNull();
    expect([...page.querySelectorAll(".chappa-env-page-links .chappa-env-link")].map((l) => l.textContent)).toEqual(["Open ↗", "Docs"]);
    expect(page.textContent).toContain("health up 200");
    page.querySelector<HTMLButtonElement>(".chappa-back-arrow")!.click();
    v.host.querySelector<HTMLButtonElement>(".chappa-env-details-link")!.click();
    const facts = v.host.querySelector<HTMLElement>(".chappa-env-facts-page")!;
    expect(facts.querySelector(".chappa-page-title")?.textContent).toBe("Fixture: details");
    expect(facts.querySelector('.chappa-sec[data-section="runtimes"]')).not.toBeNull();
    v.dispose();
  });

  it("a poll repaints in place: unchanged rows keep their nodes, a changed one updates", () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    const before = row(v, "fx|api");
    const b = body();
    b.components[1] = { ...b.components[1], state: "up" };
    v.update(input([fx(b)], { versions: { fx: 2 } }));
    expect(row(v, "fx|api")).toBe(before);
    expect(row(v, "fx|web")!.querySelector(".chappa-env-pill")?.textContent).toBe("up");
    v.dispose();
  });

  it("holds sixty components with a light row each and no row action asked for until reached", async () => {
    const b = body();
    b.groups = [
      { id: "g1", label: "One" },
      { id: "g2", label: "Two" },
    ];
    b.components = Array.from({ length: 60 }, (_, i) => ({
      id: `svc-${i}`,
      group: i % 2 ? "g2" : "g1",
      state: i % 5 ? "up" : "stopped-idle",
      hint: `app-0-svc-${i} (podman)`,
      actions: [{ kind: "endpoint", id: "ping", label: "Ping", mutates: false }],
    }));
    delete b.summary;
    const actions = vi.fn(async () => []);
    const v = new EnvironmentView(deps({ actions }));
    v.update(input([fx(b)]));
    await FLUSH();
    expect(rowIds(v).length).toBe(60);
    expect(v.host.querySelectorAll(".chappa-env-groups *").length / 60).toBeLessThan(25);
    expect(actions.mock.calls.every((c) => (c as unknown[])[2] === null)).toBe(true);
    expect(groupHead(v, "g1").textContent).toBe("▾ One (24/30 up)");
    v.dispose();
  });

  it("links open through the checked opener; a refusal is said", async () => {
    const d = deps({ openLink: vi.fn(async () => Promise.reject(new Error("dev.example.test is not a trusted host"))) });
    const v = new EnvironmentView(d);
    v.update(input());
    row(v, "fx|api")!.querySelector<HTMLButtonElement>(".chappa-env-link")!.click();
    await FLUSH();
    expect(d.openLink).toHaveBeenCalledWith("fx", "https://dev.example.test/api");
    expect(d.said).toEqual(["dev.example.test is not a trusted host"]);
    expect(v.host.querySelector(".chappa-env-page")).toBeNull();
    v.dispose();
  });

  it("one block per source, each with its own toggle; another contract is a banner", () => {
    const v = new EnvironmentView(deps());
    v.update(input([fx(), fx(body(), "two", "Second"), fx({ contract: 9 }, "old", "Old")], { servedBy: ["Fixture", "Second", "Old"] }));
    expect([...v.host.querySelectorAll(".chappa-env-source")].map((s) => s.textContent)).toEqual(["Fixture", "Second"]);
    toggle(v, "two").click();
    expect(row(v, "two|search")).not.toBeNull();
    expect(row(v, "fx|search")).toBeNull();
    expect(v.host.querySelector(".chappa-sv-banner")?.textContent).toContain("Old needs an update");
    v.dispose();
  });

  it("focus scrolls to and marks a row, unfolding its group and unhiding a not-deployed one; a focus before the first answer waits", () => {
    const v = new EnvironmentView(deps());
    v.update(input());
    groupHead(v, "data").click();
    expect(v.focus("db")).toBe(true);
    expect(row(v, "fx|db")!.classList.contains("focused")).toBe(true);
    expect(folded(v, "data")).toBe(false);
    expect(v.focus("search")).toBe(true);
    expect(row(v, "fx|db")!.classList.contains("focused")).toBe(false);
    expect(row(v, "fx|search")!.classList.contains("focused")).toBe(true);
    expect(v.focus("nope")).toBe(false);
    v.dispose();

    window.localStorage.clear();
    const w = new EnvironmentView(deps());
    w.update(input([fx(null)]));
    expect(w.focus("queue")).toBe(false);
    w.update(input());
    expect(row(w, "fx|queue")!.classList.contains("focused")).toBe(true);
    w.dispose();
  });

  it("empty states: no source, and waiting for the first answer", () => {
    expect(environmentEmptyText({ model: buildEnvironmentModel([]), servedBy: [], versions: {} })).toContain("No trusted source serves an environment");
    const v = new EnvironmentView(deps());
    v.update(input([fx(null)]));
    expect(v.host.querySelector(".chappa-sv-empty")?.textContent).toBe("Waiting for the first answer from Fixture.");
    expect(v.host.querySelector(".chappa-env-wait")?.textContent).toBe("Waiting for the first answer from Fixture.");
    v.dispose();
  });
});

describe("EnvironmentView header", () => {
  const meta = (rows: { label: string; value: string }[]) => ({ id: "stack", kind: "meta", title: "Stack env · slot 0", rows });
  const RUNNER = [
    { label: "Instance", value: "env-0" },
    { label: "Slot", value: "0 of 2 · ports 15000–15005 (block 15000–15049)" },
    { label: "Hostname", value: "dev.example.test" },
    { label: "Bound item", value: "none" },
    { label: "Channel", value: "main" },
    { label: "Definition", value: "chappa.yml" },
    { label: "Scripts", value: "App reports 56 components; their actions run App's scripts" },
  ];
  const status = (id: string, label: string, text: string, tone: string) => ({
    id,
    title: id === "data-safety" ? "Data safety" : "Secret scan",
    status: { label, text, tone },
    rows: [{ label: "State", value: text }],
  });
  const header = (extra: Record<string, unknown>): Body => ({ ...body(), ...extra }) as Body;

  it("runner metadata is one muted line under the name, folded with a details toggle when long", () => {
    const v = new EnvironmentView(deps());
    v.update(input([fx(header({ facts: [meta(RUNNER), ...(body().facts as unknown[])] }))]));
    const line = v.host.querySelector<HTMLElement>(".chappa-env-meta")!;
    expect(line.hidden).toBe(false);
    // Right under the title line, before the facts.
    expect(line.previousElementSibling?.classList.contains("chappa-env-titleline")).toBe(true);
    const text = line.querySelector(".chappa-env-meta-text")!.textContent!;
    expect(text.startsWith("Instance env-0 · Slot 0 of 2")).toBe(true);
    expect(text).toContain("Scripts App reports 56 components; their actions run App's scripts");
    // Not among the facts, which keep what the stack reports.
    expect([...v.host.querySelectorAll(".chappa-env-fact")].map((f) => f.textContent)).toEqual(["Node:22", "Memory:6.1 GiB free"]);
    const more = line.querySelector<HTMLButtonElement>(".chappa-env-meta-toggle")!;
    expect(text.length).toBeGreaterThan(META_FOLD_CHARS);
    expect([more.hidden, more.textContent, line.classList.contains("open")]).toEqual([false, "details", false]);
    more.click();
    expect([more.textContent, line.classList.contains("open"), more.getAttribute("aria-expanded")]).toEqual(["less", true, "true"]);
    v.dispose();

    const short = new EnvironmentView(deps());
    short.update(input([fx(header({ facts: [meta([{ label: "Instance", value: "env-0" }])] }))]));
    expect(short.host.querySelector<HTMLButtonElement>(".chappa-env-meta-toggle")!.hidden).toBe(true);
    short.dispose();
    // Nothing marked: no line at all.
    const plain = new EnvironmentView(deps());
    plain.update(input());
    expect(plain.host.querySelector<HTMLElement>(".chappa-env-meta")!.hidden).toBe(true);
    plain.dispose();
    expect(
      metaText([
        { label: "Bound item", value: "none", section: "s", tone: null },
        { label: "Flag", value: "", section: "s", tone: null },
      ]),
    ).toBe("Bound item none · Flag");
  });

  it("facts are chips coloured by their tone", () => {
    const v = new EnvironmentView(deps());
    const rows = [
      { label: "docker", value: "v29", tone: "ok" },
      { label: "podman", value: "not reachable", tone: "bad" },
      { label: "Disk", value: "40 GiB" },
    ];
    v.update(input([fx(header({ facts: [{ id: "engines", title: "Engines", rows }] }))]));
    const chips = [...v.host.querySelectorAll<HTMLElement>(".chappa-env-fact")].map((f) => `${f.dataset.tone ?? "-"}:${f.textContent}`);
    expect(chips).toEqual(["ok:docker:v29", "bad:podman:not reachable", "-:Disk:40 GiB"]);
    v.dispose();
  });

  it("data safety and the secret scan are one badge each; clean ones open on click, others open by themselves", () => {
    const v = new EnvironmentView(deps());
    const at = (data: string, dataTone: string, scan: string, scanTone: string) =>
      input([fx(header({ facts: [status("data-safety", "Data", data, dataTone), status("secret-scan", "Scan", scan, scanTone)] }))]);
    v.update(at("clean", "ok", "clean", "ok"));
    const badges = () => [...v.host.querySelectorAll<HTMLButtonElement>(".chappa-env-status")];
    const opened = () => v.host.querySelectorAll(".chappa-env-status-details .chappa-sec").length;
    expect(badges().map((b) => `${b.dataset.tone}:${b.textContent}:${b.getAttribute("aria-expanded")}`)).toEqual([
      "ok:Data: clean ✓:false",
      "ok:Scan: clean ✓:false",
    ]);
    // Their rows are not facts of the line.
    expect(v.host.querySelectorAll(".chappa-env-fact").length).toBe(0);
    expect(opened()).toBe(0);
    badges()[0].click();
    expect(badges()[0].getAttribute("aria-expanded")).toBe("true");
    expect(opened()).toBe(1);
    expect(v.host.querySelector(".chappa-env-status-details .chappa-sec-value")?.textContent).toBe("clean");
    badges()[0].click();
    expect(opened()).toBe(0);
    // Something not clean: red, and its details are shown without a click.
    v.update(at("clean", "ok", "possible secrets", "bad"));
    expect(badges()[1].dataset.tone).toBe("bad");
    expect(badges()[1].textContent).toBe("Scan: possible secrets ✗");
    expect(opened()).toBe(1);
    // ...until the user folds it.
    badges()[1].click();
    expect(opened()).toBe(0);
    v.update(at("not checked", "warn", "possible secrets", "bad"));
    expect(badges()[0].textContent).toBe("Data: not checked !");
    expect(opened()).toBe(1);
    v.dispose();
  });

  it("problem rows collapse into one short banner whose entries lead to the row", () => {
    const comps = (n: number) =>
      Array.from({ length: n }, (_, i) => ({ id: `c${i}`, group: "app", state: i === 0 ? "up" : "stopped-problem", hint: `the long detail of c${i}` }));
    const make = (n: number) =>
      header({
        components: comps(n),
        alerts: comps(n)
          .filter((c) => c.state !== "up")
          .map((c) => ({ text: `${c.id} is deployed but not running: ${c.hint}`, severity: "bad", componentId: c.id, kind: "state" })),
        banners: [],
      });
    const v = new EnvironmentView(deps());
    v.update(input([fx(make(3))]));
    const banner = () => v.host.querySelector<HTMLElement>(".chappa-env-problems")!;
    const entries = () => [...banner().querySelectorAll<HTMLButtonElement>(".chappa-env-problem")].map((b) => b.textContent);
    expect(banner().hidden).toBe(false);
    expect(entries()).toEqual(["c1: deployed but not running", "c2: deployed but not running"]);
    // The detail stays on the row, not in the banner; state alerts are not repeated.
    expect(banner().textContent).not.toContain("long detail");
    expect(v.host.querySelectorAll(".chappa-env-alert").length).toBe(0);
    // An entry leads to its row.
    banner().querySelector<HTMLButtonElement>('.chappa-env-problem[data-id="c2"]')!.click();
    expect(row(v, "fx|c2")!.classList.contains("focused")).toBe(true);

    v.update(input([fx(make(10))]));
    expect(entries()).toEqual(["c1: deployed but not running", "c2: deployed but not running", "c3: deployed but not running"]);
    const more = banner().querySelector<HTMLButtonElement>(".chappa-env-problems-more")!;
    expect(more.textContent).toBe("and 6 more");
    more.click();
    expect(entries().length).toBe(9);
    expect(banner().querySelector(".chappa-env-problems-more")).toBeNull();
    // Nothing red: no banner.
    v.update(input([fx(make(1))]));
    expect(banner().hidden).toBe(true);
    v.dispose();
  });

  it("alerts that say more than the state still show as lines", () => {
    const v = new EnvironmentView(deps());
    const alerts = [
      { text: "db is unhealthy", severity: "bad", componentId: "db", kind: "state" },
      { text: "db: data not clean", severity: "bad", componentId: "db" },
    ];
    v.update(input([fx(header({ alerts }))]));
    expect([...v.host.querySelectorAll(".chappa-env-alert")].map((a) => a.textContent)).toEqual(["db: data not clean"]);
    v.dispose();
  });

  it("a secret-scan alert that the notice lists shows its count once and points at the notice", () => {
    const v = new EnvironmentView(deps());
    const banners = [
      {
        id: "secret-scan",
        tone: "bad",
        title: "Agents are blocked on app/0: possible secrets in what they would read",
        lines: [],
        findings: {
          summary: "1 possible secret in api (ABC-1's worktree) · agents are blocked until fixed or acknowledged",
          total: 1,
          groups: [{ title: "api (ABC-1's worktree)", files: [{ path: ".env", file: ".work/ABC-1/src/api/.env", hits: [{ line: 1, rule: "generic-api-key", ruleText: "API key" }] }] }],
        },
      },
    ];
    const alerts = [{ text: "secret scan: api worktree: 1 possible secret — agents blocked", severity: "bad", banner: "secret-scan" }];
    v.update(input([fx(header({ banners, alerts }))]));
    const alert = v.host.querySelector<HTMLElement>(".chappa-env-alert")!;
    expect(alert.textContent).toBe("secret scan: api worktree: 1 possible secret — agents blocked listed above");
    const notice = v.host.querySelector<HTMLElement>('.chappa-banner[data-banner="secret-scan"]')!;
    expect(notice.querySelectorAll(".chappa-sf-file")).toHaveLength(1);
    // The file appears once on the page: in the notice, not in the alert.
    expect([...v.host.querySelectorAll(".chappa-env-alert, .chappa-banner-line")].some((e) => e.textContent?.includes(".env"))).toBe(false);
    alert.querySelector<HTMLButtonElement>(".chappa-env-alert-show")!.click();
    expect(notice.classList.contains("chappa-env-flash")).toBe(true);
    // Without the notice (an older source's alert), no link.
    v.update(input([fx(header({ alerts }))]));
    expect(v.host.querySelector(".chappa-env-alert-show")).toBeNull();
    v.dispose();
  });
});

describe("EnvironmentView quieter header", () => {
  const MANIFEST = fixture("manifest") as unknown as { linkHosts: string[]; issueKeys: { pattern: string; url: string } };
  const source = (over: Partial<ipc.SourceDto> = {}) =>
    ({
      id: "fx",
      trusted: true,
      trust: { linkHosts: MANIFEST.linkHosts },
      issueKeys: MANIFEST.issueKeys,
      ...over,
    }) as unknown as ipc.SourceDto;
  const quiet = (sources: ipc.SourceDto[] | null = [source()], b: Body = quietBody()) => input([fx(b)], sources ? { sources } : {});
  const q = (v: EnvironmentView, sel: string) => v.host.querySelector<HTMLElement>(sel);
  const texts = (v: EnvironmentView, sel: string) => [...v.host.querySelectorAll<HTMLElement>(sel)].map((e) => e.textContent);

  it("one verdict, only what is not ok beside it, the counts once as text, and none of the old chips", () => {
    const v = new EnvironmentView(deps());
    v.update(quiet());
    const verdict = q(v, ".chappa-env-verdict")!;
    expect([verdict.textContent, verdict.dataset.tone, verdict.hidden]).toEqual(["5 problems", "bad", false]);
    expect(texts(v, ".chappa-env-qchips > *")).toEqual(["Definition:changed since bring-up", "Endpoints:1 of 3 answer"]);
    expect(texts(v, ".chappa-env-count")).toEqual(["2 up", "1 starting", "4 down", "1 stopped"]);
    // The endpoint count, the per-state chips, the facts line and the
    // runner line are gone; healthy checks do not shout.
    expect(q(v, ".chappa-env-chips")!.hidden).toBe(true);
    expect(q(v, ".chappa-env-factsline")!.hidden).toBe(true);
    expect(q(v, ".chappa-env-meta")!.hidden).toBe(true);
    expect(v.host.querySelector(".chappa-env-head")!.textContent).not.toContain("endpoints");
    expect(texts(v, ".chappa-env-qchips > *").join(" ")).not.toContain("Engine");
    // Problem rows and banners stay: they need the person.
    expect(q(v, ".chappa-env-problems")!.hidden).toBe(false);
    expect(q(v, ".chappa-env-banners .chappa-banner-title")?.textContent).toBe("Images are out of date");
    v.dispose();
  });

  it("the verdict opens every check, worst first, ok ones included", () => {
    const v = new EnvironmentView(deps());
    v.update(quiet());
    expect(q(v, ".chappa-env-checks")!.hidden).toBe(true);
    q(v, ".chappa-env-verdict")!.click();
    expect(q(v, ".chappa-env-verdict")!.getAttribute("aria-expanded")).toBe("true");
    expect(q(v, ".chappa-env-checks")!.hidden).toBe(false);
    expect([...v.host.querySelectorAll<HTMLElement>(".chappa-env-check")].map((c) => `${c.dataset.tone}:${c.textContent}`)).toEqual([
      "bad:✗Definition: changed since bring-up",
      "warn:!Endpoints: 1 of 3 answer",
      "ok:✓Engine: running",
      "ok:✓Hosts entry: present",
    ]);
    q(v, ".chappa-env-verdict")!.click();
    expect(q(v, ".chappa-env-checks")!.hidden).toBe(true);
    v.dispose();
  });

  it("the not-deployed count is the toggle", () => {
    const v = new EnvironmentView(deps());
    v.update(quiet());
    const nd = () => q(v, ".chappa-env-nd") as HTMLButtonElement;
    expect(q(v, ".chappa-env-toggle")!.hidden).toBe(true);
    expect([nd().textContent, nd().getAttribute("aria-pressed")]).toEqual(["1 not deployed ▸", "false"]);
    expect(row(v, "fx|search")).toBeNull();
    nd().click();
    expect([nd().textContent, nd().getAttribute("aria-pressed")]).toEqual(["1 not deployed ▾", "true"]);
    expect(row(v, "fx|search")).not.toBeNull();
    expect(stored(notDeployedKey("fx"))).toBe("1");
    v.dispose();
  });

  it("one identity line: the hostname a link that opens the stack, the bound item a tracker link", async () => {
    const d = deps();
    const v = new EnvironmentView(d);
    v.update(quiet());
    expect(texts(v, ".chappa-env-identity > :not(.chappa-env-sep)")).toEqual(["dev.example.test", "ABC-1", "nightly"]);
    const host = q(v, ".chappa-env-identity .chappa-env-host") as HTMLButtonElement;
    expect(host.dataset.url).toBe("https://dev.example.test/");
    host.click();
    expect(d.openLink).toHaveBeenLastCalledWith("fx", "https://dev.example.test/");
    const key = q(v, ".chappa-env-identity .chappa-issue-link")!;
    expect(key.textContent).toBe("ABC-1");
    key.click();
    expect(d.openLink).toHaveBeenLastCalledWith("fx", "https://registry.example/browse/ABC-1");
    await FLUSH();
    v.dispose();
  });

  it("the hostname is a link only on a host the source declared", () => {
    for (const sources of [
      [source({ trust: { linkHosts: ["registry.example"] } as never })],
      [source({ trusted: false })],
      null,
    ]) {
      const v = new EnvironmentView(deps());
      v.update(quiet(sources));
      expect(q(v, ".chappa-env-host")).toBeNull();
      expect(texts(v, ".chappa-env-identity > :not(.chappa-env-sep)")[0]).toBe("dev.example.test");
      v.dispose();
    }
  });

  it("Details lists the rest as two columns, with each section's actions", async () => {
    const d = deps({
      actions: vi.fn(async (_s: string, _v: string, key: string | null) => (key === null ? [endpoint({ id: "vpn-connect", label: "Connect" })] : [])),
    });
    const v = new EnvironmentView(d);
    v.update(quiet());
    const toggleDetails = () => q(v, ".chappa-env-details-toggle") as HTMLButtonElement;
    expect(q(v, ".chappa-env-qdetails")!.hidden).toBe(true);
    toggleDetails().click();
    await FLUSH();
    expect(q(v, ".chappa-env-qdetails")!.hidden).toBe(false);
    expect(texts(v, ".chappa-env-qdetails-title")).toEqual(["Runtimes", "Runner", "Network"]);
    expect(texts(v, '.chappa-env-qdetails dl[data-section="runner"] dt')).toEqual(["Instance", "Slot", "Ports"]);
    expect(texts(v, '.chappa-env-qdetails dl[data-section="network"] dd')).toEqual(["off (optional)", "chappa-env-0"]);
    expect(texts(v, ".chappa-env-qdetails .chappa-sv-action")).toEqual(["Connect"]);
    // Every fact, with its actions, stays one click further.
    expect(q(v, ".chappa-env-qdetails .chappa-env-details-link")?.textContent).toBe("Every fact, with its actions");
    v.dispose();
  });

  it("everything a source sends in the header stays text", () => {
    const b = quietBody() as Body & { facts: Record<string, unknown>[] };
    const evil = "<img src=x onerror=alert(1)>";
    b.facts = [
      { id: "x", title: "<b>x</b>", kind: "meta", rows: [{ label: evil, value: evil, severity: "info", placement: "header", links: [{ label: evil, url: "javascript:alert(1)" }] }] },
      { id: "y", title: "Y", rows: [{ label: evil, value: `${evil} ABC-9`, severity: "problem" }] },
    ];
    const v = new EnvironmentView(deps());
    v.update(quiet([source()], b));
    q(v, ".chappa-env-verdict")!.click();
    q(v, ".chappa-env-details-toggle")!.click();
    expect(v.host.querySelector(".chappa-env-head img, .chappa-env-head b b")).toBeNull();
    expect(q(v, ".chappa-env-host")).toBeNull();
    expect(texts(v, ".chappa-env-identity > *")).toEqual([evil]);
    expect(q(v, ".chappa-env-qchip")!.textContent).toBe(`${evil}:${evil} ABC-9`);
    v.dispose();
  });
});

describe("EnvironmentView quieter header: status sections", () => {
  it("a status that is not ok is a chip that opens its rows; an ok one folds into the verdict", () => {
    const b = quietBody() as Body & { facts: Record<string, unknown>[] };
    b.facts = [
      { id: "data-safety", title: "Data safety", status: { label: "Data", text: "not clean", tone: "bad" }, rows: [{ label: "Dirty tables", value: "3" }] },
      { id: "scan", title: "Secret scan", status: { label: "Scan", text: "clean", tone: "ok" }, rows: [{ label: "Files", value: "12" }] },
      { id: "engine", title: "Engine", rows: [{ label: "Engine", value: "running", severity: "ok" }] },
    ];
    const v = new EnvironmentView(deps());
    v.update(input([fx(b)]));
    const chips = () => [...v.host.querySelectorAll<HTMLButtonElement>(".chappa-env-qchips .chappa-env-status")];
    const opened = () => [...v.host.querySelectorAll<HTMLElement>(".chappa-env-status-details .chappa-sec")].map((s) => s.dataset.section);
    expect(chips().map((c) => [c.textContent, c.dataset.tone])).toEqual([["Data: not clean ✗", "bad"]]);
    // Closed to start with: the chip already says what is wrong.
    expect(opened()).toEqual([]);
    chips()[0].click();
    expect(opened()).toEqual(["data-safety"]);
    expect(chips()[0].getAttribute("aria-expanded")).toBe("true");
    chips()[0].click();
    expect(opened()).toEqual([]);
    // The ok scan is among the checks, and opens from there.
    v.host.querySelector<HTMLButtonElement>(".chappa-env-verdict")!.click();
    v.host.querySelector<HTMLButtonElement>('.chappa-env-check[data-entry="scan|status"]')!.click();
    expect(opened()).toEqual(["scan"]);
    v.dispose();
  });
});

describe("EnvironmentView alert fixes", () => {
  /** The fixture with a stack-wide Up, a group's script Up, a restart on
   *  the api row, and `alerts` in place of its own. */
  function fixing(alerts: Record<string, unknown>[]): Body {
    const b = withActions();
    b.components = b.components.map((c) =>
      c.id === "api" ? { ...c, actions: [{ kind: "endpoint", id: "restart", label: "Restart", mutates: true, confirm: "Run the `restart` script for api: node restart.js api." }] } : c,
    );
    b.alerts = alerts;
    return b;
  }
  const fixButtons = (v: EnvironmentView): [string | undefined, string | null][] =>
    [...v.host.querySelectorAll<HTMLElement>(".chappa-env-alert")].map((a) => {
      const btn = a.querySelector<HTMLButtonElement>(".chappa-env-alert-fix");
      return [a.childNodes[0]?.textContent ?? undefined, btn ? btn.textContent : null];
    });
  const fixOf = (v: EnvironmentView, text: string): HTMLButtonElement =>
    [...v.host.querySelectorAll<HTMLElement>(".chappa-env-alert")].find((a) => a.childNodes[0]?.textContent === text)!.querySelector<HTMLButtonElement>(".chappa-env-alert-fix")!;
  const engineDeps = (state: Partial<ipc.ContainedEngineStateDto>) => {
    const s: ipc.ContainedEngineStateDto = { state: "stopped", say: "The podman machine m1 is stopped.", machine: "m1", can_start: true, ...state };
    return {
      state: vi.fn(async () => s),
      start: vi.fn(async (): Promise<ipc.ContainedEngineStateDto> => ({ state: "ready", say: "The podman machine m1 is running.", machine: "m1", can_start: false })),
    };
  };
  const commands = (known: Record<string, string>) => ({
    command: vi.fn((_s: string, name: string) => (name in known ? { command: known[name] } : null)),
    runCommand: vi.fn(async () => {}),
  });

  it("a fix is a button with the app's own label, only while what it names is offered", () => {
    const fixes = { ...commands({ "allow-relay": "node scripts/allow.js" }), engine: engineDeps({ can_start: false }) };
    const v = new EnvironmentView(deps({ fixes }));
    v.update(
      input([
        fx(
          fixing([
            { text: "api keeps crashing", severity: "bad", componentId: "api", fix: { verb: "restart", component: "api", key: "api", action: "restart" } },
            { text: "nothing runs", severity: "bad", fix: { verb: "up", key: null, action: "up" } },
            { text: "app is wedged", severity: "warn", fix: { verb: "up", component: "app", key: "data", action: "app:up" } },
            // The script's words never label the button.
            { text: "a label is sent", severity: "warn", fix: { verb: "up", key: null, action: "up", label: "Delete everything" } },
            { text: "the relay rule is missing", severity: "warn", fix: { command: "allow-relay" } },
            // Not offered now: an unknown component, a verb the row lacks,
            // a command the project does not have.
            { text: "ghost is gone", severity: "warn", fix: { verb: "restart", component: "ghost", key: "ghost", action: "restart" } },
            { text: "api should stop", severity: "warn", fix: { verb: "stop", component: "api", key: "api", action: "stop" } },
            { text: "unknown command", severity: "warn", fix: { command: "make-it-so" } },
            // An action whose id is not the verb it claims: the label would
            // say one thing and the button run another.
            { text: "start claims up", severity: "warn", fix: { verb: "start", key: null, action: "up" } },
            { text: "status is no fix", severity: "warn", fix: { verb: "status", key: null, action: "status" } },
            { text: "custom is not yet", severity: "warn", fix: { action: "pull-images" } },
          ]),
        ),
      ]),
    );
    expect(fixButtons(v)).toEqual([
      ["api keeps crashing", "Restart API"],
      ["nothing runs", "Bring up"],
      ["app is wedged", "Bring up app"],
      ["a label is sent", "Bring up"],
      ["the relay rule is missing", "Run allow-relay"],
      ["ghost is gone", null],
      ["api should stop", null],
      ["unknown command", null],
      ["start claims up", null],
      ["status is no fix", null],
      ["custom is not yet", null],
    ]);
    expect(fixOf(v, "the relay rule is missing").title).toContain("node scripts/allow.js");
    v.dispose();
  });

  it("pressing a fix makes the same call as the action's own button", async () => {
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> =>
      key === null ? [endpoint({ id: "up", label: "Bring up" })] : key === "api" ? [endpoint({ id: "restart", label: "Restart", mutates: true, confirm: "Run the `restart` script for api: node restart.js api." })] : [],
    );
    const d = deps({ actions });
    const v = new EnvironmentView(d);
    document.body.appendChild(v.host);
    v.update(
      input([
        fx(
          fixing([
            { text: "nothing runs", severity: "bad", fix: { verb: "up", key: null, action: "up" } },
            { text: "api keeps crashing", severity: "bad", componentId: "api", fix: { verb: "restart", component: "api", key: "api", action: "restart" } },
          ]),
        ),
      ]),
    );
    await FLUSH();
    const run = d.run as ReturnType<typeof vi.fn>;
    v.host.querySelector<HTMLButtonElement>('.chappa-sv-header-actions [data-action="up"]')!.click();
    await FLUSH();
    fixOf(v, "nothing runs").click();
    await FLUSH();
    expect(run).toHaveBeenCalledTimes(2);
    expect(run.mock.calls[1]).toEqual(run.mock.calls[0]);
    expect(run.mock.calls[0]).toEqual(["fx", "environment", null, "up", false, null]);
    // A verb that changes something asks first, with the source's confirm
    // (the exact command); cancelled, nothing runs.
    run.mockClear();
    fixOf(v, "api keeps crashing").click();
    await FLUSH();
    expect(actions).toHaveBeenCalledWith("fx", "environment", "api");
    expect(document.querySelector(".chappa-dialog")?.textContent).toContain("node restart.js api.");
    document.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
    await FLUSH();
    expect(run).not.toHaveBeenCalled();
    v.host.remove();
    v.dispose();
  });

  it("a fix whose action went away or is disabled meanwhile says so and runs nothing", async () => {
    const actions = vi.fn(async (): Promise<ipc.SourceActionDto[]> => [endpoint({ id: "up", label: "Bring up", disabled: "a job is running" })]);
    const d = deps({ actions });
    const v = new EnvironmentView(d);
    v.update(
      input([
        fx(
          fixing([
            { text: "nothing runs", severity: "bad", fix: { verb: "up", key: null, action: "up" } },
            { text: "app is wedged", severity: "warn", fix: { verb: "up", component: "app", key: "data", action: "app:up" } },
          ]),
        ),
      ]),
    );
    fixOf(v, "nothing runs").click();
    await FLUSH();
    fixOf(v, "app is wedged").click();
    await FLUSH();
    expect(d.run).not.toHaveBeenCalled();
    expect(d.said).toEqual(["Bring up: a job is running", "Bring up app: it is not offered now."]);
    v.dispose();
  });

  it("a data-safety check that has not run offers the row's own check, pressed as the row's button", async () => {
    const check = endpoint({ id: "data-safety-check", label: "Run data-safety check" });
    const actions = vi.fn(async (_s: string, _v: string, key: string | null): Promise<ipc.SourceActionDto[]> => (key === "db" ? [check] : []));
    const d = deps({ actions });
    const v = new EnvironmentView(d);
    document.body.appendChild(v.host);
    const b = fixing([
      { text: "db has a data-safety check that has not run since it started", severity: "warn", componentId: "db", kind: "fact", fix: { check: "data-safety", key: "db", action: "data-safety-check" } },
      // The queue row offers no check: no button.
      { text: "queue has a data-safety check that has not run since it started", severity: "warn", componentId: "queue", kind: "fact", fix: { check: "data-safety", key: "queue", action: "data-safety-check" } },
    ]);
    b.components = b.components.map((c) => (c.id === "db" ? { ...c, actions: [{ kind: "endpoint", id: "data-safety-check", label: "Run data-safety check" }] } : c));
    v.update(input([fx(b)]));
    expect(fixButtons(v)).toEqual([
      ["db has a data-safety check that has not run since it started", "Run Database's data-safety check"],
      ["queue has a data-safety check that has not run since it started", null],
    ]);
    fixOf(v, "db has a data-safety check that has not run since it started").click();
    await FLUSH();
    expect(actions).toHaveBeenCalledWith("fx", "environment", "db");
    expect(d.run).toHaveBeenLastCalledWith("fx", "environment", "db", "data-safety-check", false, null);
    v.host.remove();
    v.dispose();
  });

  it("a command fix starts the command through the app's own start", async () => {
    const fixes = { ...commands({ "allow-relay": "node scripts/allow.js" }), engine: engineDeps({ can_start: false }) };
    const d = deps({ fixes });
    const v = new EnvironmentView(d);
    v.update(input([fx(fixing([{ text: "the relay rule is missing", severity: "warn", fix: { command: "allow-relay" } }]))]));
    fixOf(v, "the relay rule is missing").click();
    await FLUSH();
    expect(fixes.runCommand).toHaveBeenCalledWith("fx", "allow-relay");
    expect(d.run).not.toHaveBeenCalled();
    // Without the app's side (no command lookup), no button at all.
    const bare = new EnvironmentView(deps());
    bare.update(input([fx(fixing([{ text: "the relay rule is missing", severity: "warn", fix: { command: "allow-relay" } }]))]));
    expect(fixButtons(bare)).toEqual([["the relay rule is missing", null]]);
    bare.dispose();
    v.dispose();
  });

  it("an unreachable podman engine offers to start a stopped podman machine the way Settings does", async () => {
    const engine = engineDeps({});
    const d = deps({ fixes: { ...commands({}), engine } });
    const v = new EnvironmentView(d);
    const alert = { text: "podman is not reachable: Cannot connect to Podman", severity: "bad", kind: "fact", fix: { machine: "podman" } };
    v.update(input([fx(fixing([alert]))]));
    // Asked of the app first; the button shows once it says the machine
    // is stopped and can be started.
    expect(fixButtons(v)).toEqual([[alert.text, null]]);
    await FLUSH();
    expect(engine.state).toHaveBeenCalledTimes(1);
    expect(fixButtons(v)).toEqual([[alert.text, "Start the podman machine"]]);
    fixOf(v, alert.text).click();
    await FLUSH();
    await FLUSH();
    expect(engine.start).toHaveBeenCalledTimes(1);
    expect(d.said).toEqual(["The podman machine m1 is running."]);
    // Running now: no button.
    expect(fixButtons(v)).toEqual([[alert.text, null]]);
    // A machine the app cannot start (none, or not stopped): no button.
    const stuck = engineDeps({ state: "no-machine", machine: null, can_start: false });
    const w = new EnvironmentView(deps({ fixes: { ...commands({}), engine: stuck } }));
    w.update(input([fx(fixing([alert]))]));
    await FLUSH();
    expect(fixButtons(w)).toEqual([[alert.text, null]]);
    w.dispose();
    v.dispose();
  });

  it("what another source adds keeps no fix: its alerts run through it alone", () => {
    const listing = [
      { id: "fx", label: "Fixture", trusted: true, manifestId: "fixture", views: [] },
      { id: "hs", label: "Endpoint health", trusted: true, manifestId: "health", views: [] },
    ] as unknown as (ipc.SourceDto & EnvSourceInfo)[];
    const health = { ...healthFixture("environment"), alerts: [{ text: "probe failed", severity: "bad", fix: { verb: "up", key: null, action: "up" } }] };
    const payloads = [fx(fixing([])), payload("hs", health, { sourceLabel: "Endpoint health" })];
    const model = buildEnvironmentModel(payloads, [], listing);
    expect(model.blocks.length).toBe(1);
    expect(model.blocks[0].added[0].alerts.map((a) => [a.text, a.fix ?? null])).toEqual([["probe failed", null]]);
    const v = new EnvironmentView(deps());
    v.update({ model, servedBy: ["Fixture", "Endpoint health"], versions: { fx: 1, hs: 1 }, sources: listing });
    const lines = [...v.host.querySelectorAll<HTMLElement>(".chappa-env-alert")].filter((a) => a.textContent?.startsWith("probe failed"));
    expect(lines.length).toBe(1);
    expect(lines[0].querySelector(".chappa-env-alert-fix")).toBeNull();
    v.dispose();
  });
});
