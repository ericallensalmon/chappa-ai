// @vitest-environment jsdom
//
// The shared help control: how its details open and close, that they are tied
// to the button for a screen reader and drawn as text, and that the visible
// help stays one short line everywhere it is used.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (cmd: string) => (cmd.startsWith("list") ? [] : undefined),
  Channel: class {},
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import { AgentToolsStore, type AgentTool, type AgentToolsApi } from "./agent_tools";
import { AgentsSection } from "./agents_section";
import { commandDialog, fieldsDialog } from "./dialog";
import { EditPane } from "./edit_pane";
import { FieldHelp, placeDetails } from "./field_help";
import { RESIDUAL_TEXT } from "./gate_section";
import { SettingsPane } from "./settings_pane";
import { asTable, tableCell, tableRow } from "./settings_table";
import { formRow, formSection, settingsRow } from "./settings_widgets";
import { stubSettings } from "./term/test-utils";

/** One line at the default window width: a settings page, a form dialog. */
const PAGE_LINE_MAX = 95;
const FORM_LINE_MAX = 84;

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const key = (name: string): KeyboardEvent => new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true });
const popupOf = (b: HTMLElement): HTMLElement => document.getElementById(b.getAttribute("aria-describedby")!)!;
const lines = (root: Element): string[] =>
  [...root.querySelectorAll<HTMLElement>("[data-role=helpLine]")].map((e) => e.textContent ?? "");

function mountRow(details = "All of it."): { button: HTMLButtonElement; popup: HTMLElement; control: HTMLInputElement } {
  const control = document.createElement("input");
  const row = settingsRow("Width", control, { line: "How wide.", details });
  document.body.appendChild(row);
  const button = row.querySelector<HTMLButtonElement>(".chappa-help")!;
  return { button, popup: popupOf(button), control };
}

afterEach(() => {
  vi.useRealTimers();
  document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
  document.body.replaceChildren();
});

describe("the details of a field's help", () => {
  it("open on hover, may be entered with the pointer, and close once it has left both", () => {
    vi.useFakeTimers();
    const { button, popup } = mountRow();
    expect(popup.hidden).toBe(true);
    button.dispatchEvent(new MouseEvent("mouseenter"));
    expect(popup.hidden).toBe(false);
    button.dispatchEvent(new MouseEvent("mouseleave"));
    popup.dispatchEvent(new MouseEvent("mouseenter"));
    vi.advanceTimersByTime(5000);
    expect(popup.hidden).toBe(false);
    popup.dispatchEvent(new MouseEvent("mouseleave"));
    vi.advanceTimersByTime(5000);
    expect(popup.hidden).toBe(true);
  });

  it("open on keyboard focus and close when it moves on", () => {
    const { button, popup, control } = mountRow();
    button.focus();
    expect(popup.hidden).toBe(false);
    expect(button.getAttribute("aria-expanded")).toBe("true");
    control.focus();
    expect(popup.hidden).toBe(true);
    expect(button.getAttribute("aria-expanded")).toBe("false");
  });

  it("a click keeps them open when the pointer leaves; a second click or a press elsewhere closes them", () => {
    vi.useFakeTimers();
    const { button, popup, control } = mountRow();
    button.dispatchEvent(new MouseEvent("mouseenter"));
    button.click();
    button.dispatchEvent(new MouseEvent("mouseleave"));
    vi.advanceTimersByTime(5000);
    expect(popup.hidden).toBe(false);
    button.click();
    expect(popup.hidden).toBe(true);
    button.click();
    popup.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(popup.hidden).toBe(false);
    control.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(popup.hidden).toBe(true);
  });

  it("only one field's details show at a time", () => {
    const a = mountRow();
    const b = mountRow();
    a.button.click();
    b.button.click();
    expect(a.popup.hidden).toBe(true);
    expect(b.popup.hidden).toBe(false);
  });

  it("Escape closes them and not the dialog around them; the next Escape closes the dialog", async () => {
    const answer = vi.fn();
    void commandDialog(null).then(answer);
    const { button, popup } = mountRow();
    document.querySelector(".chappa-dialog")!.appendChild(button.closest(".chappa-settings-row")!);
    button.click();
    document.dispatchEvent(key("Escape"));
    await FLUSH();
    expect(popup.hidden).toBe(true);
    expect(answer).not.toHaveBeenCalled();
    document.dispatchEvent(key("Escape"));
    await FLUSH();
    expect(answer).toHaveBeenCalledWith(null);
  });

  it("Enter on the button shows the details instead of submitting the dialog around it", async () => {
    const answer = vi.fn();
    void fieldsDialog("Fields", []).then(answer);
    const { button, popup } = mountRow();
    document.querySelector(".chappa-dialog")!.appendChild(button.closest(".chappa-settings-row")!);
    button.focus();
    button.dispatchEvent(key("Enter"));
    await FLUSH();
    expect(popup.hidden).toBe(false);
    expect(answer).not.toHaveBeenCalled();
    document.dispatchEvent(key("Escape"));
    document.dispatchEvent(key("Escape"));
  });

  it("an Escape after the form was taken away is left to others", () => {
    const { button } = mountRow();
    button.click();
    document.body.replaceChildren();
    const e = key("Escape");
    document.dispatchEvent(e);
    expect(e.defaultPrevented).toBe(false);
  });

  it("are tied to the button, the visible line to the control, and drawn as text", () => {
    const { button, popup, control } = mountRow("<img src=x> & <b>bold</b>");
    expect(button.getAttribute("aria-label")).toBe("Details: Width");
    expect(popup.getAttribute("role")).toBe("tooltip");
    expect(document.getElementById(control.getAttribute("aria-describedby")!)!.textContent).toBe("How wide.");
    expect(popup.childElementCount).toBe(0);
    expect(popup.textContent).toBe("<img src=x> & <b>bold</b>");
  });

  it("without details there is no button, and help that changes gets or loses it", () => {
    const help = new FieldHelp("Width", "How wide.");
    document.body.append(help.button, help.element);
    expect(help.button.hidden).toBe(true);
    help.set({ line: "How wide.", details: "More." });
    expect(help.button.hidden).toBe(false);
    help.button.click();
    help.set("How wide.");
    expect(help.isOpen).toBe(false);
    expect(help.button.hidden).toBe(true);
  });

  it("stay inside the window: under the button, above it, or pushed in from an edge", () => {
    const view = { width: 800, height: 600 };
    const size = { width: 400, height: 200 };
    expect(placeDetails({ left: 100, top: 100, bottom: 116 }, size, view)).toEqual({ left: 100, top: 122 });
    expect(placeDetails({ left: 780, top: 500, bottom: 516 }, size, view)).toEqual({ left: 392, top: 294 });
    expect(placeDetails({ left: 0, top: 300, bottom: 316 }, { width: 400, height: 500 }, view)).toEqual({ left: 8, top: 92 });
    expect(placeDetails({ left: 50, top: 10, bottom: 26 }, { width: 900, height: 900 }, view)).toEqual({ left: 8, top: 8 });
  });
});

describe("the rows of a form", () => {
  it("nothing in a row can be wider than the row, and hiding a row keeps its layout", () => {
    const control = document.createElement("div");
    const row = formRow("A label", control, { line: "Help.", details: "More." });
    document.body.appendChild(row);
    expect(row.children).toHaveLength(3);
    for (const el of row.children) {
      expect(parseFloat(getComputedStyle(el).minWidth)).toBe(0);
      expect(getComputedStyle(el).maxWidth).toBe("100%");
    }
    expect(getComputedStyle(row).flexWrap).toBe("wrap");
    row.style.display = "none";
    row.style.display = "";
    expect(getComputedStyle(row).display).toBe("flex");
    // The settings pages' control slot may shrink and never exceeds the row.
    const slot = settingsRow("A label", document.createElement("input")).children[1] as HTMLElement;
    expect(parseFloat(slot.style.minWidth)).toBe(0);
    expect(slot.style.maxWidth).toBe("100%");
  });

  it("a line divides fields and a heavier one starts a part, the same on pages and in dialogs", () => {
    document.body.append(formSection("Part"), formRow("A", document.createElement("input")));
    const css = [...document.querySelectorAll("style")].map((s) => s.textContent).join("\n");
    expect(css).toContain(".chappa-form-row + .chappa-form-row{border-top:1px solid var(--ui-border);}");
    expect(css).toContain(".chappa-form-field + .chappa-form-field{border-top:1px solid var(--ui-border);");
    expect(css).toMatch(/\.chappa-settings-row \+ \.chappa-settings-row,[^{}]*\{border-top:1px solid var\(--ui-border\);\}/);
    expect(css).toMatch(/\.chappa-form-section\{[^}]*border-top:2px solid/);
  });

  it("the command form is divided field by field", () => {
    void commandDialog(null);
    expect(document.querySelectorAll(".chappa-dialog > .chappa-form-field")).toHaveLength(8);
    document.dispatchEvent(key("Escape"));
  });
});

describe("lists line up in columns", () => {
  it("every agent row has the same cells in the same order, whatever is empty", async () => {
    const base = { tool_type: "claude", program: "claude", args: [], enabled: true, model: null, runtime: { kind: "host" } };
    const tools = [
      { ...base, id: 1, name: "a" },
      { ...base, id: 2, name: "b", model: "model-large", transport: "json", run_as: "worker" },
      { ...base, id: 3, name: "c".repeat(80), runtime: { kind: "docker_exec", container: "box", user: "dev", workdir: "/w", tty: true } },
    ] as unknown as AgentTool[];
    const api = {
      listAgentTools: async () => ({
        tools,
        machine_mode_types: ["claude"],
        protection: { 3: { kind: "protected", label: "protected", detail: "how far it goes" } },
      }),
    } as unknown as AgentToolsApi;
    const settings = stubSettings();
    await settings.store.load();
    const section = new AgentsSection({
      store: new AgentToolsStore(api),
      settings: settings.store,
      accounts: { check: async () => ({ passed: true, summary: "separate user" }) } as never,
    });
    document.body.appendChild(section.element);
    section.activate();
    await FLUSH();
    const rows = [...section.element.querySelectorAll<HTMLElement>(".chappa-agent-row")];
    expect(rows).toHaveLength(3);
    const list = rows[0].parentElement!;
    expect(list.dataset.table).toBe("agents");
    expect(getComputedStyle(list).display).toBe("grid");
    for (const row of rows) {
      const cells = [...row.children] as HTMLElement[];
      expect(cells.map((c) => c.dataset.cell)).toEqual([
        "toggle", "name", "type", "model", "runtime", "tags", "protection", "actions",
      ]);
      // An empty cell keeps its place: nothing takes it out of the grid.
      expect(cells.every((c) => !c.hidden && c.style.display === "")).toBe(true);
    }
    const empty = (row: HTMLElement): (string | undefined)[] =>
      ([...row.children] as HTMLElement[]).filter((c) => c.dataset.empty !== undefined).map((c) => c.dataset.cell);
    expect(rows.map(empty)).toEqual([["model", "tags", "protection"], ["protection"], ["model", "tags"]]);
    // What is cut short is whole in the tooltip.
    const name = rows[2].querySelector<HTMLElement>(".chappa-agent-name")!;
    expect(name.title).toBe("c".repeat(80));
    expect(name.style.textOverflow).toBe("ellipsis");
    expect(rows[2].querySelector<HTMLElement>(".chappa-agent-runtime")!.title).toContain("box");
    section.dispose();
  });

  it("rows take their columns from the list, and an empty cell adds no width", () => {
    const list = document.createElement("div");
    asTable(list, "sources");
    list.append(tableRow(tableCell("name", document.createElement("span")), tableCell("status"), tableCell("actions")));
    document.body.appendChild(list);
    const css = [...document.querySelectorAll("style")].map((s) => s.textContent).join("\n");
    expect(css).toMatch(/\.chappa-table-row\{[^}]*grid-template-columns:subgrid/);
    expect(css).toContain(".chappa-table-cell[data-empty]{padding-right:0;}");
    expect(css).not.toMatch(/\.chappa-table\{[^}]*gap/);
    expect([...list.querySelectorAll<HTMLElement>("[data-empty]")].map((c) => c.dataset.cell)).toEqual(["status", "actions"]);
  });
});

describe("visible help stays one short line", () => {
  beforeEach(() => document.body.replaceChildren());

  it("on every settings page, with nothing long outside the details but what the key does not stop", async () => {
    const harness = stubSettings({});
    await harness.store.load();
    const pane = new SettingsPane({
      store: harness.store,
      projects: { list: () => [] } as never,
      workspace: {
        status: async () => ({ path: "/w/chappa.workspace.yml", setting: "/w/chappa.workspace.yml", trusted: true, clashes: [] }),
        rows: async () => [],
      } as never,
    });
    pane.open();
    await FLUSH();
    const all = lines(pane.element);
    expect(all.length).toBeGreaterThan(60);
    expect(all.filter((l) => l.length > PAGE_LINE_MAX || l.includes("\n") || l === "")).toEqual([]);
    const long = [...pane.element.querySelectorAll<HTMLElement>("div,span,p,label")]
      .filter((e) => e.childElementCount === 0 && !e.classList.contains("chappa-help-popup"))
      .map((e) => e.textContent ?? "")
      .filter((t) => t.length > PAGE_LINE_MAX);
    expect(long).toEqual([RESIDUAL_TEXT]);
    pane.dispose();
  });

  it("on the edit project page", () => {
    const pane = new EditPane({
      info: () => ({ name: "p", path: "/p", initials: null, color: null, notificationLevel: null, ymlError: null, running: 0, total: 0, open: true }),
      rename: async () => {},
      setLevel: () => {},
      setIdentity: () => {},
    });
    const all = lines(pane.element);
    expect(all).toHaveLength(3);
    expect(all.filter((l) => l.length > PAGE_LINE_MAX)).toEqual([]);
    pane.dispose();
  });

  it.each([true, false])("in the agent tool form, for every runtime, capture and transport (Windows: %s)", async (windows) => {
    const tool = { id: 1, name: "a", tool_type: "claude", program: "claude", args: [] } as unknown as AgentTool;
    const api = {
      listAgentTools: async () => ({ tools: [tool], machine_mode_types: ["claude"], protection: {} }),
    } as unknown as AgentToolsApi;
    const settings = stubSettings();
    await settings.store.load();
    const engine = { state: async () => ({ state: "ready", say: "ok", machine: null, can_start: false }), start: vi.fn() };
    const section = new AgentsSection({
      store: new AgentToolsStore(api),
      settings: settings.store,
      windows,
      engine: engine as never,
    });
    document.body.appendChild(section.element);
    section.activate();
    await FLUSH();
    section.element.querySelector<HTMLButtonElement>("[data-action=addAgent]")!.click();
    const modal = section.modalElement!;
    const seen = new Set(lines(modal));
    const note = (): void => lines(modal).forEach((l) => seen.add(l));
    for (const b of modal.querySelectorAll<HTMLButtonElement>("[data-field=runtime] button")) {
      b.click();
      note();
    }
    const capture = modal.querySelector<HTMLSelectElement>("[data-field=session_capture]")!;
    for (const o of [...capture.options]) {
      capture.value = o.value;
      capture.dispatchEvent(new Event("change"));
      note();
    }
    const type = modal.querySelector<HTMLSelectElement>("[data-field=tool_type]")!;
    type.value = "codex";
    type.dispatchEvent(new Event("change"));
    note();
    expect(seen.size).toBeGreaterThan(20);
    expect([...seen].filter((l) => l.length > FORM_LINE_MAX || l.includes("\n") || l === "")).toEqual([]);
    section.dispose();
  });

  it("the Transport picker sits in its row like the Runtime one, its hint on the line below", async () => {
    const tool = { id: 1, name: "a", tool_type: "claude", program: "claude", args: [] } as unknown as AgentTool;
    const api = {
      listAgentTools: async () => ({ tools: [tool], machine_mode_types: ["claude"], protection: {} }),
    } as unknown as AgentToolsApi;
    const settings = stubSettings();
    await settings.store.load();
    const section = new AgentsSection({ store: new AgentToolsStore(api), settings: settings.store });
    section.activate();
    await FLUSH();
    section.element.querySelector<HTMLSelectElement>("[data-field=newAgentType]")!.value = "claude";
    section.element.querySelector<HTMLButtonElement>("[data-action=addAgent]")!.click();
    const modal = section.modalElement!;
    const type = modal.querySelector<HTMLSelectElement>("[data-field=tool_type]")!;
    // Away from a type with a machine mode and back: the picker keeps its row.
    for (const t of ["codex", "claude"]) {
      type.value = t;
      type.dispatchEvent(new Event("change"));
    }
    const shape = (name: string): unknown => {
      const picker = modal.querySelector<HTMLElement>(`[data-field=${name}]`)!;
      const row = picker.parentElement!;
      return [row.className, [...row.children].indexOf(picker), picker.style.display, picker.hidden, row.children.length];
    };
    expect(shape("transport")).toEqual(shape("runtime"));
    expect(shape("transport")).toEqual(["chappa-form-row", 1, "inline-flex", false, 3]);
    const hint = modal.querySelector<HTMLElement>(".chappa-agent-transport-hint")!;
    expect(hint.style.whiteSpace).not.toBe("nowrap");
    expect(hint.style.flex).toBe("1 1 100%");
    section.dispose();
  });
});

describe("a setting that loosens security says so on the visible line", () => {
  it("keeps the consequence out of the details", async () => {
    const harness = stubSettings({});
    await harness.store.load();
    const pane = new SettingsPane({ store: harness.store });
    const lineOf = (selector: string): string => {
      const control = pane.element.querySelector<HTMLElement>(selector)!;
      return control.closest(".chappa-settings-row")!.querySelector("[data-role=helpLine]")!.textContent!;
    };
    expect(lineOf("[data-setting=clipboardWrites]")).toMatch(/any terminal output replace your clipboard/);
    expect(lineOf("[data-field=agentJobs]")).toMatch(/run agent-written code as you/);
    expect(lineOf("[data-setting=secretScanPolicy]")).toMatch(/can read what was found/);
    expect(lineOf("[data-setting=secretScanConfig]")).toMatch(/can hide findings/);
    expect(lineOf("[data-exception=untrackedLocalLists]")).toMatch(/without asking/);
    expect(lineOf("[data-exception=plainGitConfig]")).toMatch(/without asking/);
    expect(lineOf("[data-role=lanLinkHost]")).toMatch(/can read or change what is shown/);
    expect(lineOf("[data-role=gateWindow]")).toMatch(/agent running as you can use that/);
    expect(lineOf("[data-role=gateRequireKey]")).toMatch(/can approve whatever dialog is open/);
    expect(lineOf("[data-field=reviewerEnabled]")).toMatch(/changes are sent to the endpoint/);
    pane.dispose();
  });
});
