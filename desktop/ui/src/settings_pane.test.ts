// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import { setPlatform } from "./platform";
import { ThemeCatalogStore, type AppearanceApi } from "./appearance";
import type * as ipc from "./ipc";
import { SettingsPane } from "./settings_pane";
import { stubSettings } from "./term/test-utils";
import type { Settings } from "./settings";

async function makePane(
  seed: Partial<Settings> = {},
  canonical: (s: Settings) => Settings = (s) => s,
): Promise<{ pane: SettingsPane; harness: ReturnType<typeof stubSettings> }> {
  const harness = stubSettings(seed, canonical);
  await harness.store.load();
  const pane = new SettingsPane({ store: harness.store });
  pane.open();
  return { pane, harness };
}

function control<T extends HTMLElement>(pane: SettingsPane, setting: string): T {
  return pane.element.querySelector<T>(`[data-setting="${setting}"]`)!;
}

describe("SettingsPane — About", () => {
  it("Open log folder opens the app's log folder, and a failure is shown beside it", async () => {
    const harness = stubSettings();
    await harness.store.load();
    let opened = 0;
    let fail = false;
    const pane = new SettingsPane({
      store: harness.store,
      openLogFolder: async () => {
        opened += 1;
        if (fail) throw new Error("cannot open the log folder: no file manager");
      },
    });
    pane.open("about");
    const button = pane.element.querySelector<HTMLButtonElement>('[data-tab="about"] [data-action="openLogFolder"]')!;
    expect(button.textContent).toBe("Open log folder");
    button.click();
    await Promise.resolve();
    expect(opened).toBe(1);
    fail = true;
    button.click();
    await new Promise((r) => setTimeout(r, 0));
    expect(opened).toBe(2);
    expect(button.parentElement!.textContent).toContain("no file manager");
    pane.dispose();
    // The pane remembered About: later panes must open on their default.
    localStorage.removeItem("chappa.settings.tab");
  });

  it("shows the app's version with the commit it was built from, and unknown when that cannot be read", async () => {
    const harness = stubSettings();
    await harness.store.load();
    const pane = new SettingsPane({
      store: harness.store,
      buildInfo: async () => ({ version: "0.1.0", commit: "0123456789ab-dirty" }),
    });
    pane.open("about");
    const text = () => pane.element.querySelector<HTMLElement>('[data-tab="about"] [data-role="buildVersion"]')!.textContent;
    await new Promise((r) => setTimeout(r, 0));
    expect(text()).toBe("0.1.0 (commit 0123456789ab-dirty)");
    pane.dispose();

    const failing = new SettingsPane({
      store: harness.store,
      buildInfo: async () => {
        throw new Error("no such command");
      },
    });
    failing.open("about");
    await new Promise((r) => setTimeout(r, 0));
    expect(failing.element.querySelector('[data-role="buildVersion"]')!.textContent).toBe("unknown");
    failing.dispose();
    localStorage.removeItem("chappa.settings.tab");
  });
});

describe("SettingsPane — terminal section", () => {
  it("renders the synthetic-prompt-marks toggle OFF on fresh defaults", async () => {
    // Deliberate: the heuristic guesses (an Enter that only cancels a dialog
    // still plants a mark), so nothing may turn it on implicitly.
    const { pane } = await makePane();
    const toggle = control<HTMLInputElement>(pane, "syntheticPromptMarks");
    expect(toggle.checked).toBe(false);
    pane.dispose();
  });

  it("says out loud that synthetic marks guess", async () => {
    const { pane } = await makePane();
    expect(pane.element.textContent).toMatch(/guess/i);
    pane.dispose();
  });

  it("persists a toggle immediately — there is no Save button", async () => {
    const { pane, harness } = await makePane();
    expect(pane.element.textContent).not.toMatch(/\bSave\b/);
    const toggle = control<HTMLInputElement>(pane, "copyOnSelect");
    toggle.checked = true;
    toggle.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.api.setSettings).toHaveBeenCalledTimes(1);
    expect(harness.saved()!.copyOnSelect).toBe(true);
    pane.dispose();
  });

  it("offers EXACTLY the two bundled faces — no system enumeration", async () => {
    const { pane } = await makePane();
    const select = control<HTMLSelectElement>(pane, "fontFamily");
    expect([...select.options].map((o) => o.value)).toEqual(["Geist Mono", "JetBrains Mono"]);
    pane.dispose();
  });

  it("steps the font size in CSS px and stops ON the bounds", async () => {
    const { pane, harness } = await makePane({ fontSize: 17 });
    const up = pane.element.querySelector<HTMLButtonElement>('[data-action="fontSizeUp"]')!;
    const down = pane.element.querySelector<HTMLButtonElement>('[data-action="fontSizeDown"]')!;
    expect(control<HTMLElement>(pane, "fontSize").textContent).toBe("17 px");
    up.click();
    await Promise.resolve();
    expect(harness.saved()!.fontSize).toBe(18);
    expect(control<HTMLElement>(pane, "fontSize").textContent).toBe("18 px");
    // At the ceiling: the button disables and one more press writes nothing.
    expect(up.disabled).toBe(true);
    expect(down.disabled).toBe(false);
    up.click();
    await Promise.resolve();
    expect(harness.api.setSettings).toHaveBeenCalledTimes(1);
    pane.dispose();
  });

  it("snaps a control back when Rust returns a different canonical value", async () => {
    // The store adopts the RETURNED value; the pane re-syncs from it, so a
    // clamp is visible instead of silently diverging from the terminal.
    const { pane, harness } = await makePane({ fontSize: 17 }, (s) => ({ ...s, fontSize: 12 }));
    pane.element.querySelector<HTMLButtonElement>('[data-action="fontSizeUp"]')!.click();
    await Promise.resolve();
    await Promise.resolve();
    expect(harness.store.get().fontSize).toBe(12);
    expect(control<HTMLElement>(pane, "fontSize").textContent).toBe("12 px");
    pane.dispose();
  });

  it("shows the three stop grace periods on the Terminal tab, writes a change and snaps to Rust's clamp", async () => {
    const { pane, harness } = await makePane({}, (s) => ({
      ...s,
      jobStopGraceS: Math.min(60, Math.max(0, s.jobStopGraceS)),
    }));
    const command = pane.element.querySelector<HTMLInputElement>('[data-tab="terminal"] [data-setting="commandStopGraceS"]')!;
    const job = control<HTMLInputElement>(pane, "jobStopGraceS");
    const restart = control<HTMLInputElement>(pane, "restartStopGraceS");
    expect([command.value, job.value, restart.value]).toEqual(["3", "10", "1"]);
    expect(pane.element.textContent).toContain("Stopping programs");
    command.value = "0";
    command.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.saved()!.commandStopGraceS).toBe(0);
    job.value = "600";
    job.dispatchEvent(new Event("change"));
    await Promise.resolve();
    await Promise.resolve();
    expect(harness.store.get().jobStopGraceS).toBe(60);
    expect(job.value).toBe("60");
    pane.dispose();
  });

  it("scroll-speed and line-height pickers write through the segmented rows", async () => {
    const { pane, harness } = await makePane();
    const speed = control<HTMLElement>(pane, "scrollWheelSpeed");
    speed.querySelectorAll<HTMLButtonElement>("button")[5].click(); // "6x"
    await Promise.resolve();
    expect(harness.saved()!.scrollWheelSpeed).toBe(6);
    const lh = control<HTMLElement>(pane, "lineHeight");
    expect([...lh.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
      "1.0", "1.1", "1.2", "1.3", "1.4", "1.5", "1.6", "1.7", "1.8",
    ]);
    lh.querySelectorAll<HTMLButtonElement>("button")[5].click(); // 1.5
    await Promise.resolve();
    expect(harness.saved()!.lineHeight).toBe(1.5);
    pane.dispose();
  });
});

describe("SettingsPane — text contrast and the live preview", () => {
  it("the contrast pickers write through and show the stored steps", async () => {
    const { pane, harness } = await makePane({ minimumContrast: 5 });
    const tc = control<HTMLElement>(pane, "textContrast");
    expect([...tc.querySelectorAll("button")].map((b) => b.textContent)).toEqual(["None", "Light", "Medium", "Strong"]);
    expect(tc.querySelector('[aria-checked="true"]')?.textContent).toBe("Medium");
    tc.querySelectorAll<HTMLButtonElement>("button")[1].click();
    await Promise.resolve();
    expect(harness.saved()!.textContrast).toBe("light");
    const mc = control<HTMLElement>(pane, "minimumContrast");
    expect([...mc.querySelectorAll("button")].map((b) => b.textContent)).toEqual(["Off", "3:1", "4.5:1", "7:1"]);
    // A stored off-step ratio shows as its nearest step.
    expect(mc.querySelector('[aria-checked="true"]')?.textContent).toBe("4.5:1");
    mc.querySelectorAll<HTMLButtonElement>("button")[3].click();
    await Promise.resolve();
    expect(harness.saved()!.minimumContrast).toBe(7);
    pane.dispose();
  });

  it("the preview exists only while the pane is open on the Terminal tab", async () => {
    const harness = stubSettings();
    await harness.store.load();
    const pane = new SettingsPane({ store: harness.store });
    document.body.appendChild(pane.element);
    expect(pane.termPreview).toBeNull();
    pane.open("terminal");
    const first = pane.termPreview!;
    expect(first).not.toBeNull();
    expect(pane.element.contains(first.element)).toBe(true);
    // It sits in the terminal appearance card, under the appearance rows.
    const card = control<HTMLElement>(pane, "lineHeight").closest(".chappa-settings-card")!;
    expect(card.contains(first.element)).toBe(true);
    expect(first.element.textContent).toContain("il1I");

    pane.selectTab("appearance");
    expect(pane.termPreview).toBeNull();
    expect(first.element.isConnected).toBe(false);

    pane.selectTab("terminal");
    const second = pane.termPreview!;
    expect(second).not.toBeNull();
    expect(second).not.toBe(first);

    pane.close();
    expect(pane.termPreview).toBeNull();
    expect(second.element.isConnected).toBe(false);

    pane.open("about");
    expect(pane.termPreview).toBeNull();
    pane.dispose();
    localStorage.removeItem("chappa.settings.tab");
    document.body.replaceChildren();
  });
});

/** Whether `el` or a row around it is hidden. */
function hiddenRow(el: HTMLElement): boolean {
  for (let n: HTMLElement | null = el; n; n = n.parentElement) if (n.hidden) return true;
  return false;
}

describe("SettingsPane — Option as Meta", () => {
  afterEach(() => setPlatform(null));

  it("shows the toggle on macOS, OFF by default, and writes it through", async () => {
    setPlatform("mac");
    const { pane, harness } = await makePane();
    const toggle = control<HTMLInputElement>(pane, "optionAsMeta");
    expect(hiddenRow(toggle)).toBe(false);
    expect(toggle.checked).toBe(false);
    // The Ctrl rows it stands in for are hidden there.
    expect(hiddenRow(control<HTMLInputElement>(pane, "ctrlVPastes"))).toBe(true);
    toggle.checked = true;
    toggle.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.saved()!.optionAsMeta).toBe(true);
    toggle.checked = false;
    toggle.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.saved()!.optionAsMeta).toBe(false);
    pane.dispose();
  });

  it("reflects a stored ON value", async () => {
    setPlatform("mac");
    const { pane } = await makePane({ optionAsMeta: true });
    expect(control<HTMLInputElement>(pane, "optionAsMeta").checked).toBe(true);
    pane.dispose();
  });

  it("hides the toggle elsewhere, where Alt is always Meta", async () => {
    setPlatform("other");
    const { pane } = await makePane();
    expect(hiddenRow(control<HTMLInputElement>(pane, "optionAsMeta"))).toBe(true);
    expect(hiddenRow(control<HTMLInputElement>(pane, "ctrlVPastes"))).toBe(false);
    pane.dispose();
  });
});

describe("SettingsPane — at launch", () => {
  it("leads the Terminal tab with the three start-up choices, Nothing on fresh defaults, and writes a pick", async () => {
    const { pane, harness } = await makePane();
    const picker = control<HTMLElement>(pane, "atLaunch");
    const buttons = [...picker.querySelectorAll<HTMLButtonElement>("button")];
    expect(buttons.map((b) => b.textContent)).toEqual(["Nothing", "Select the last project", "Re-open the last project"]);
    expect(buttons.map((b) => b.getAttribute("aria-checked"))).toEqual(["true", "false", "false"]);
    buttons[1].click();
    await Promise.resolve();
    expect(harness.saved()!.atLaunch).toBe("select-last");
    await harness.store.update({ atLaunch: "reopen-last" });
    expect(picker.querySelectorAll("button")[2].getAttribute("aria-checked")).toBe("true");
    pane.dispose();
  });
});

describe("SettingsPane — clipboard keys", () => {
  it("renders both toggles ON on fresh defaults (the deliberate upgrade default)", async () => {
    const { pane } = await makePane();
    expect(control<HTMLInputElement>(pane, "ctrlVPastes").checked).toBe(true);
    expect(control<HTMLInputElement>(pane, "ctrlCCopyOnly").checked).toBe(true);
    pane.dispose();
  });

  it("persists each toggle immediately — no Save button", async () => {
    const { pane, harness } = await makePane();
    const v = control<HTMLInputElement>(pane, "ctrlVPastes");
    v.checked = false;
    v.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.api.setSettings).toHaveBeenCalledTimes(1);
    expect(harness.saved()!.ctrlVPastes).toBe(false);
    // The other clipboard key is untouched by the same full-struct write.
    expect(harness.saved()!.ctrlCCopyOnly).toBe(true);

    const c = control<HTMLInputElement>(pane, "ctrlCCopyOnly");
    c.checked = false;
    c.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.saved()!.ctrlCCopyOnly).toBe(false);
    expect(harness.saved()!.ctrlVPastes).toBe(false);
    pane.dispose();
  });

  it("says out loud that Ctrl+C never reaches the terminal (honest description)", async () => {
    const { pane } = await makePane();
    expect(pane.element.textContent).toMatch(/Ctrl\+C never reaches the terminal; stop a process from its rail row/);
    // …and that ^V's TUI consequence is deliberate, not an oversight.
    expect(pane.element.textContent).toMatch(/\^V never reaches a TUI — deliberate/);
    pane.dispose();
  });

  it("re-syncs from a store notification (a Rust canonical value snaps the control)", async () => {
    const { pane, harness } = await makePane();
    expect(control<HTMLInputElement>(pane, "ctrlVPastes").checked).toBe(true);
    // An outside update (another window, a Rust clamp) re-syncs the control.
    await harness.store.update({ ctrlVPastes: false, ctrlCCopyOnly: false });
    expect(control<HTMLInputElement>(pane, "ctrlVPastes").checked).toBe(false);
    expect(control<HTMLInputElement>(pane, "ctrlCCopyOnly").checked).toBe(false);
    pane.dispose();
  });
});

describe("SettingsPane — shell profiles", () => {
  const profiles = [
    { name: "Windows PowerShell", command: "powershell.exe -NoLogo", enabled: true },
    { name: "Git Bash", command: "C:\\Program Files\\Git\\bin\\bash.exe", enabled: false },
  ];

  it("lists every profile with its enable toggle", async () => {
    const { pane } = await makePane({ shellProfiles: profiles });
    const rows = pane.element.querySelectorAll<HTMLElement>("[data-profile]");
    expect([...rows].map((r) => r.dataset.profile)).toEqual(["Windows PowerShell", "Git Bash"]);
    const toggles = pane.element.querySelectorAll<HTMLInputElement>('[data-field="enabled"]');
    expect([...toggles].map((t) => t.checked)).toEqual([true, false]);
    pane.dispose();
  });

  it("an enable toggle rewrites only that profile", async () => {
    const { pane, harness } = await makePane({ shellProfiles: profiles });
    const toggle = pane.element.querySelectorAll<HTMLInputElement>('[data-field="enabled"]')[1];
    toggle.checked = true;
    toggle.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.saved()!.shellProfiles).toEqual([
      profiles[0],
      { ...profiles[1], enabled: true },
    ]);
    pane.dispose();
  });

  it("adding a profile requires non-empty fields (the only validation)", async () => {
    const { pane, harness } = await makePane();
    const name = pane.element.querySelector<HTMLInputElement>('[data-field="newProfileName"]')!;
    const command = pane.element.querySelector<HTMLInputElement>('[data-field="newProfileCommand"]')!;
    const add = pane.element.querySelector<HTMLButtonElement>('[data-action="addProfile"]')!;

    add.click(); // both blank
    await Promise.resolve();
    expect(harness.api.setSettings).not.toHaveBeenCalled();

    name.value = "   ";
    command.value = "sh";
    add.click(); // whitespace-only name
    await Promise.resolve();
    expect(harness.api.setSettings).not.toHaveBeenCalled();

    name.value = "Bash";
    command.value = "";
    add.click(); // no command line
    await Promise.resolve();
    expect(harness.api.setSettings).not.toHaveBeenCalled();

    name.value = "Bash";
    command.value = "/bin/bash -l";
    add.click();
    await Promise.resolve();
    await Promise.resolve();
    expect(harness.saved()!.shellProfiles).toEqual([
      { name: "Bash", command: "/bin/bash -l", enabled: true },
    ]);
    // The add fields clear so the next entry starts blank.
    expect(name.value).toBe("");
    expect(command.value).toBe("");
    pane.dispose();
  });

  it("edits commit on `change` (blur/Enter), not per keystroke", async () => {
    const { pane, harness } = await makePane({ shellProfiles: profiles });
    const cmd = pane.element.querySelectorAll<HTMLInputElement>('[data-field="command"]')[0];
    cmd.value = "pwsh.exe -NoLogo";
    cmd.dispatchEvent(new Event("input"));
    expect(harness.api.setSettings).not.toHaveBeenCalled();
    cmd.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.saved()!.shellProfiles[0].command).toBe("pwsh.exe -NoLogo");
    pane.dispose();
  });

  it("an emptied name reverts instead of storing a nameless profile", async () => {
    const { pane, harness } = await makePane({ shellProfiles: profiles });
    const nameInput = pane.element.querySelectorAll<HTMLInputElement>('[data-field="name"]')[0];
    nameInput.value = "";
    nameInput.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.api.setSettings).not.toHaveBeenCalled();
    expect(nameInput.value).toBe("Windows PowerShell");
    pane.dispose();
  });

  it("the execution-profile dropdown offers the builtins plus every profile name", async () => {
    const { pane } = await makePane({ shellProfiles: profiles, defaultExecProfile: "cmd" });
    const select = control<HTMLSelectElement>(pane, "defaultExecProfile");
    expect([...select.options].map((o) => o.value)).toEqual([
      "cmd",
      "sh",
      "Windows PowerShell",
      "Git Bash",
    ]);
    expect(select.value).toBe("cmd");
    pane.dispose();
  });
});

describe("SettingsPane — full-window layout", () => {
  it("covers the whole window instead of docking as a 420px drawer", async () => {
    // The host verdict: the drawer was too narrow and the "Line
    // height" label sat under its picker.
    const { pane } = await makePane();
    const s = pane.element.style;
    expect(s.position).toBe("fixed");
    expect([s.top, s.right, s.bottom, s.left]).toEqual(["0px", "0px", "0px", "0px"]);
    expect(s.width).toBe("");
    pane.dispose();
  });

  it("stretches the content to the full window width under a pinned header", async () => {
    const { pane } = await makePane();
    const column = pane.element.querySelector<HTMLElement>(".chappa-settings-column")!;
    // No centred max-width column — full-width, so the sections use the
    // whole screen.
    expect(column.style.maxWidth).toBe("");
    expect(column.style.width).toBe("100%");
    // The header (with the back control) sits ABOVE the column and never
    // scrolls: only the column scrolls, the pane itself does not.
    expect(pane.element.querySelector(".chappa-settings-header .chappa-settings-close")).not.toBeNull();
    expect(column.style.overflowY).toBe("auto");
    expect(pane.element.style.overflow).toBe("hidden");
    // One panel per tab, each with at least one section.
    const panels = [...column.querySelectorAll<HTMLElement>(".chappa-settings-panel")];
    expect(panels.map((p) => p.dataset.tab)).toEqual(["terminal", "appearance", "agents", "mcp", "sources", "security", "credentials", "timers", "about"]);
    for (const p of panels) expect(p.querySelectorAll(".chappa-settings-section").length).toBeGreaterThan(0);
    pane.dispose();
  });

  it("gives the row text a stable basis so a wide control wraps instead of covering it", async () => {
    const { pane } = await makePane();
    const lh = control<HTMLElement>(pane, "lineHeight");
    const row = lh.closest<HTMLElement>(".chappa-settings-row")!;
    expect(row.querySelector<HTMLElement>(".chappa-settings-row-text")!.style.flex).toBe("1 1 240px");
    expect(row.style.flexWrap).toBe("wrap");
    // The title is a <label for>, never a wrapper (a wrapper would forward a
    // click on the words to the picker's first button).
    const label = row.querySelector<HTMLLabelElement>("label")!;
    expect(label.htmlFor).toBe(lh.id);
    pane.dispose();
  });
});

describe("SettingsPane — dismissal", () => {
  it("Escape closes the pane", async () => {
    const { pane } = await makePane();
    expect(pane.isOpen()).toBe(true);
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    expect(pane.isOpen()).toBe(false);
    expect(pane.element.style.display).toBe("none");
    pane.dispose();
  });

  it("the × closes the pane and reports it", async () => {
    const harness = stubSettings();
    await harness.store.load();
    let closes = 0;
    const pane = new SettingsPane({ store: harness.store, onClose: () => (closes += 1) });
    pane.open();
    pane.element.querySelector<HTMLButtonElement>(".chappa-settings-close")!.click();
    expect(pane.isOpen()).toBe(false);
    expect(closes).toBe(1);
    pane.dispose();
  });

  it("a press on empty space INSIDE the view does not close it", async () => {
    // There is no outside-click dismiss any more: a full-window view has no
    // outside, and the old capture-phase listener could only ever have closed
    // the pane mid-gesture.
    const { pane, harness } = await makePane();
    const column = pane.element.querySelector<HTMLElement>(".chappa-settings-column")!;
    column.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    pane.element.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(pane.isOpen()).toBe(true);

    // …and the controls beneath the press still work.
    const toggle = control<HTMLInputElement>(pane, "copyOnSelect");
    toggle.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    toggle.checked = true;
    toggle.dispatchEvent(new Event("change"));
    await Promise.resolve();
    expect(harness.api.setSettings).toHaveBeenCalledTimes(1);
    expect(pane.isOpen()).toBe(true);
    pane.dispose();
  });

  it("a press outside the view no longer closes it either", async () => {
    const { pane } = await makePane();
    document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(pane.isOpen()).toBe(true);
    pane.dispose();
  });

  it("a closed pane stops listening (no stray Escape handling)", async () => {
    const { pane } = await makePane();
    pane.close();
    const ev = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
    document.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(false);
    pane.dispose();
  });
});

describe("SettingsPane — tabs", () => {
  const TAB_KEY = "chappa.settings.tab";
  const tabs = (pane: SettingsPane): HTMLButtonElement[] => [
    ...pane.element.querySelectorAll<HTMLButtonElement>('[role="tab"]'),
  ];
  const visiblePanels = (pane: SettingsPane): string[] =>
    [...pane.element.querySelectorAll<HTMLElement>(".chappa-settings-panel")]
      .filter((p) => !p.hidden)
      .map((p) => p.dataset.tab!);

  it("shows Terminal first and exactly one tab's panel at a time", async () => {
    localStorage.removeItem(TAB_KEY);
    const { pane } = await makePane();
    expect(tabs(pane).map((t) => t.textContent)).toEqual(["Terminal", "Appearance", "Agents", "MCP", "Sources", "Security", "Credentials", "Timers", "About"]);
    expect(pane.activeTab).toBe("terminal");
    expect(visiblePanels(pane)).toEqual(["terminal"]);
    expect(tabs(pane).map((t) => t.getAttribute("aria-selected"))).toEqual(["true", "false", "false", "false", "false", "false", "false", "false", "false"]);
    tabs(pane)[2].click();
    expect(pane.activeTab).toBe("agents");
    expect(visiblePanels(pane)).toEqual(["agents"]);
    expect(tabs(pane).map((t) => t.getAttribute("aria-selected"))).toEqual(["false", "false", "true", "false", "false", "false", "false", "false", "false"]);
    // The timer knobs live on their own tab, not under Agents.
    expect(pane.element.querySelector('[data-tab="timers"] [data-setting="timerConfirmMs"]')).not.toBeNull();
    expect(pane.element.querySelector('[data-tab="agents"] [data-setting="timerConfirmMs"]')).toBeNull();
    pane.dispose();
  });

  it("the selected tab is highlighted: no inline colour on a tab hides the stylesheet's selected state", async () => {
    const { pane } = await makePane();
    for (const t of tabs(pane)) {
      expect(t.style.background).toBe("");
      expect(t.style.backgroundColor).toBe("");
      expect(t.style.color).toBe("");
    }
    const sheet = [...document.querySelectorAll("style")].map((s) => s.textContent ?? "").join("\n");
    expect(sheet).toMatch(/\.chappa-settings-tab\[aria-selected="true"\]\{[^}]*background:var\(--ui-bg-selected\)[^}]*box-shadow:inset 0 -2px 0 var\(--ui-accent\)/);
    pane.dispose();
  });

  it("Left/Right (and Home/End) move between tabs and focus the moved-to tab", async () => {
    localStorage.removeItem(TAB_KEY);
    const { pane } = await makePane();
    const list = pane.element.querySelector<HTMLElement>('[role="tablist"]')!;
    const key = (k: string) => list.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true }));
    key("ArrowRight");
    expect(pane.activeTab).toBe("appearance");
    expect(document.activeElement).toBe(tabs(pane)[1]);
    key("ArrowRight");
    expect(pane.activeTab).toBe("agents");
    key("ArrowRight");
    expect(pane.activeTab).toBe("mcp");
    key("ArrowRight");
    expect(pane.activeTab).toBe("sources");
    key("ArrowRight");
    expect(pane.activeTab).toBe("security");
    key("ArrowRight");
    expect(pane.activeTab).toBe("credentials");
    key("ArrowRight");
    key("ArrowRight");
    key("ArrowRight"); // wraps
    expect(pane.activeTab).toBe("terminal");
    key("ArrowLeft"); // wraps the other way
    expect(pane.activeTab).toBe("about");
    key("Home");
    expect(pane.activeTab).toBe("terminal");
    key("End");
    expect(pane.activeTab).toBe("about");
    pane.dispose();
  });

  it("remembers the last tab across panes, and a bogus stored value falls back to Terminal", async () => {
    localStorage.removeItem(TAB_KEY);
    const first = await makePane();
    tabs(first.pane)[7].click();
    expect(localStorage.getItem(TAB_KEY)).toBe("timers");
    first.pane.dispose();
    const second = await makePane();
    expect(second.pane.activeTab).toBe("timers");
    second.pane.dispose();
    localStorage.setItem(TAB_KEY, "account");
    const third = await makePane();
    expect(third.pane.activeTab).toBe("terminal");
    third.pane.dispose();
    localStorage.removeItem(TAB_KEY);
  });

  it("open(tab) deep-links to that tab", async () => {
    localStorage.removeItem(TAB_KEY);
    const harness = stubSettings();
    await harness.store.load();
    const pane = new SettingsPane({ store: harness.store });
    pane.open("agents");
    expect(pane.isOpen()).toBe(true);
    expect(pane.activeTab).toBe("agents");
    expect(visiblePanels(pane)).toEqual(["agents"]);
    // The back arrow (the only way out besides Escape) leads the header,
    // then the title; where it returns is its tooltip, not text.
    const back = pane.element.querySelector<HTMLButtonElement>(".chappa-settings-close")!;
    expect(back.parentElement?.firstElementChild).toBe(back);
    expect(back.classList.contains("chappa-back-arrow")).toBe(true);
    expect(back.textContent).toBe("←");
    expect(back.getAttribute("aria-label")).toBe("Back to the workspace");
    expect(back.nextElementSibling?.textContent).toBe("Settings");
    back.click();
    expect(pane.isOpen()).toBe(false);
    pane.dispose();
    localStorage.removeItem(TAB_KEY);
  });
});

describe("SettingsPane — Projects tab", () => {
  const TAB_KEY = "chappa.settings.tab";
  const adapter = () => ({
    list: () => [
      { id: 1, name: "chappa-ai", path: "/p/chappa-ai", initials: null, color: null, open: true, secretScan: null },
      { id: 2, name: "notes", path: "/p/notes", initials: "NT", color: "pink", open: false, secretScan: false },
    ],
    rename: async () => {},
    setIdentity: async () => {},
    setSecretScan: async () => {},
    remove: async () => {},
    add: async () => {},
  });

  it("renders only when the app lends its project adapter, between Appearance and Agents", async () => {
    localStorage.removeItem(TAB_KEY);
    const bare = await makePane();
    expect([...bare.pane.element.querySelectorAll('[role="tab"]')].map((t) => t.textContent)).toEqual([
      "Terminal", "Appearance", "Agents", "MCP", "Sources", "Security", "Credentials", "Timers", "About",
    ]);
    bare.pane.dispose();

    const harness = stubSettings();
    await harness.store.load();
    const pane = new SettingsPane({ store: harness.store, projects: adapter() });
    pane.open("projects");
    expect([...pane.element.querySelectorAll('[role="tab"]')].map((t) => t.textContent)).toEqual([
      "Terminal", "Appearance", "Projects", "Agents", "MCP", "Sources", "Security", "Credentials", "Timers", "About",
    ]);
    expect(pane.activeTab).toBe("projects");
    const rows = [...pane.element.querySelectorAll<HTMLElement>('[data-tab="projects"] .chappa-projects-row')];
    expect(rows.map((r) => r.dataset.projectId)).toEqual(["1", "2"]);
    expect(rows[1].querySelector('[data-role="badge"]')?.textContent).toBe("NT");
    pane.dispose();

    // A remembered "projects" tab on a pane WITHOUT the adapter falls back.
    localStorage.setItem(TAB_KEY, "projects");
    const again = await makePane();
    expect(again.pane.activeTab).toBe("terminal");
    again.pane.dispose();
    localStorage.removeItem(TAB_KEY);
  });
});

describe("SettingsPane — Appearance tab", () => {
  it("offers Dark, Light and Follow system, and Comfortable and Compact, and saves each choice", async () => {
    const { pane, harness } = await makePane({ theme: "dark", density: "comfortable" });
    pane.open("appearance");
    const theme = control<HTMLElement>(pane, "theme");
    const density = control<HTMLElement>(pane, "density");
    expect(theme.closest('[data-tab="appearance"]')).not.toBeNull();
    const options = (el: HTMLElement) => [...el.querySelectorAll<HTMLButtonElement>("button")];
    expect(options(theme).map((b) => b.textContent)).toEqual(["Dark", "Light", "Follow system"]);
    expect(options(density).map((b) => b.textContent)).toEqual(["Comfortable", "Compact"]);
    expect(options(theme)[0].getAttribute("aria-checked")).toBe("true");
    options(theme)[2].click();
    await new Promise((r) => setTimeout(r, 0));
    expect(harness.saved()?.theme).toBe("system");
    options(density)[1].click();
    await new Promise((r) => setTimeout(r, 0));
    expect(harness.saved()?.density).toBe("compact");
    expect(options(density)[1].getAttribute("aria-checked")).toBe("true");
    pane.dispose();
  });

  it("shows a stored choice and snaps an unknown one back to Dark", async () => {
    const { pane } = await makePane({ theme: "light", density: "compact" });
    pane.open("appearance");
    const checked = (setting: string) =>
      control<HTMLElement>(pane, setting).querySelector('[aria-checked="true"]')?.textContent;
    expect(checked("theme")).toBe("Light");
    expect(checked("density")).toBe("Compact");
    pane.dispose();
    const odd = await makePane({ theme: "neon" as never });
    odd.pane.open("appearance");
    expect(control<HTMLElement>(odd.pane, "theme").querySelector('[aria-checked="true"]')?.textContent).toBe("Dark");
    odd.pane.dispose();
  });
});

describe("SettingsPane — theme files", () => {
  const ANSI = Array.from({ length: 16 }, (_, i) => `#${(i * 16).toString(16).padStart(2, "0")}8080`);
  function catalogApi(over: Partial<AppearanceApi> = {}): AppearanceApi {
    return {
      getAppearance: async () => ({
        branding: { name: "Acme Terminal", accent: null, logo: "data:image/png;base64,iVBORw0KGgo=" },
        appTheme: JSON.stringify({ version: 1, name: "Acme", base: "light" }),
        userThemes: [
          {
            id: "user:Harbour",
            file: "Harbour.json",
            text: JSON.stringify({
              version: 1,
              name: "Harbour",
              base: "dark",
              density: "compact",
              fonts: { terminal: "JetBrains Mono", terminalSize: 13 },
              terminal: { foreground: "#e0e0e0", background: "#101418", ansi: ANSI },
            }),
            error: null,
          },
          { id: "user:Broken", file: "Broken.json", text: '{"version":1,"name":"B","base":"dark","tokens":{"bg":"url(x)"}}', error: null },
        ],
        themesDir: "/cfg/themes",
      }),
      saveTheme: async () => "user:x",
      pickColorScheme: async () => null,
      openThemesFolder: async () => {},
      onThemesChanged: async () => () => {},
      ...over,
    };
  }

  async function paneWith(seed: Partial<Settings>, api = catalogApi()) {
    const harness = stubSettings(seed);
    await harness.store.load();
    const themeCatalog = new ThemeCatalogStore(api);
    const pane = new SettingsPane({ store: harness.store, themeCatalog });
    pane.open("appearance");
    await new Promise((r) => setTimeout(r, 0));
    return { pane, harness, themeCatalog };
  }

  it("lists the built-in, the build's default and the person's themes, and says why one is not offered", async () => {
    const { pane } = await paneWith({ themeName: "" });
    const select = control<HTMLSelectElement>(pane, "themeName");
    expect([...select.options].map((o) => [o.value, o.textContent, o.disabled])).toEqual([
      ["builtin", "Built-in", false],
      ["app", "Acme (default)", false],
      ["user:Harbour", "Harbour", false],
      ["user:Broken", "Broken.json (not valid)", true],
    ]);
    expect(select.value).toBe("app");
    const errors = pane.element.querySelector<HTMLElement>('[data-role="themeErrors"]')!;
    expect(errors.textContent).toContain("Broken.json: bg: \"url(x)\" is not a colour");
    expect(pane.element.querySelector('[data-role="themesDir"]')!.textContent).toBe("Theme files live in /cfg/themes");
    pane.dispose();
  });

  it("picking a theme saves it with the density and terminal font it brings, and previews its palette", async () => {
    const { pane, harness } = await paneWith({ themeName: "" });
    const select = control<HTMLSelectElement>(pane, "themeName");
    select.value = "user:Harbour";
    select.dispatchEvent(new Event("change"));
    await new Promise((r) => setTimeout(r, 0));
    expect(harness.saved()).toMatchObject({ themeName: "user:Harbour", density: "compact", fontFamily: "JetBrains Mono", fontSize: 13 });
    const term = pane.element.querySelector<HTMLElement>('[data-role="terminalPreview"]')!;
    expect(term.style.background).toBe("rgb(16, 20, 24)");
    expect(term.querySelectorAll("[data-ansi]")).toHaveLength(16);
    // A built-in choice above switches back to the built-in theme.
    const theme = control<HTMLElement>(pane, "theme");
    theme.querySelectorAll<HTMLButtonElement>("button")[1].click();
    await new Promise((r) => setTimeout(r, 0));
    expect(harness.saved()).toMatchObject({ theme: "light", themeName: "builtin" });
    pane.dispose();
  });

  describe("picking a theme over changed settings", () => {
    const flush = async (): Promise<void> => {
      for (let i = 0; i < 4; i++) await new Promise((r) => setTimeout(r, 0));
    };
    const pickHarbour = (pane: SettingsPane): void => {
      const select = control<HTMLSelectElement>(pane, "themeName");
      select.value = "user:Harbour";
      select.dispatchEvent(new Event("change"));
    };
    const dialog = (): HTMLElement | null => document.querySelector<HTMLElement>(".chappa-dialog");

    it("asks first, and Cancel changes nothing", async () => {
      const { pane, harness } = await paneWith({ themeName: "builtin", fontSize: 16 });
      pickHarbour(pane);
      expect(dialog()!.querySelector(".chappa-dialog-message")!.textContent).toBe(
        "You've changed terminal font size since picking Built-in.",
      );
      expect([...dialog()!.querySelectorAll("button")].map((b) => b.textContent)).toEqual([
        "Cancel",
        "Discard",
        "Save as theme file…",
      ]);
      dialog()!.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
      await flush();
      expect(harness.saved()).toBeNull();
      expect(control<HTMLSelectElement>(pane, "themeName").value).toBe("builtin");
      pane.dispose();
    });

    it("Discard switches and takes the theme's values", async () => {
      const { pane, harness } = await paneWith({ themeName: "builtin", fontSize: 16 });
      pickHarbour(pane);
      dialog()!.querySelector<HTMLButtonElement>(".chappa-dialog-choice")!.click();
      await flush();
      expect(dialog()).toBeNull();
      expect(harness.saved()).toMatchObject({ themeName: "user:Harbour", fontSize: 13, density: "compact" });
      pane.dispose();
    });

    it("Save writes the active theme with the changes as a new file under a free name, then switches", async () => {
      const saves: Array<[string, string]> = [];
      const { pane, harness } = await paneWith(
        { themeName: "builtin", fontSize: 16 },
        catalogApi({
          saveTheme: async (name, text) => {
            saves.push([name, text]);
            return `user:${name}`;
          },
        }),
      );
      pickHarbour(pane);
      dialog()!.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
      await flush();
      const input = dialog()!.querySelector<HTMLInputElement>(".chappa-dialog-input")!;
      expect(input.value).toBe("Built-in (mine)");
      input.value = "Harbour";
      dialog()!.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
      await flush();
      expect(saves.map(([n]) => n)).toEqual(["Harbour 2"]);
      expect(JSON.parse(saves[0][1])).toEqual({ version: 1, name: "Harbour 2", base: "dark", fonts: { terminalSize: 16 } });
      expect(harness.saved()).toMatchObject({ themeName: "user:Harbour", fontSize: 13 });
      expect(pane.element.querySelector('[data-role="themeNote"]')!.textContent).toBe("Saved as Harbour 2.");
      pane.dispose();
    });

    it("a save that fails, or a name prompt that is cancelled, keeps everything as it was", async () => {
      const { pane, harness } = await paneWith(
        { themeName: "builtin", fontSize: 16 },
        catalogApi({
          saveTheme: async () => {
            throw new Error("disk full");
          },
        }),
      );
      pickHarbour(pane);
      dialog()!.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
      await flush();
      dialog()!.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
      await flush();
      expect(harness.saved()).toBeNull();
      expect(pane.element.querySelector('[data-role="themeNote"]')!.textContent).toBe("Not saved: disk full");
      pickHarbour(pane);
      dialog()!.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
      await flush();
      dialog()!.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
      await flush();
      expect(harness.saved()).toBeNull();
      expect(control<HTMLSelectElement>(pane, "themeName").value).toBe("builtin");
      pane.dispose();
    });

    it("does not ask when nothing changed or nothing would be overwritten", async () => {
      const { pane, harness } = await paneWith({ themeName: "user:Harbour", density: "compact", fontFamily: "JetBrains Mono", fontSize: 13 });
      const select = control<HTMLSelectElement>(pane, "themeName");
      select.value = "app";
      select.dispatchEvent(new Event("change"));
      await flush();
      expect(dialog()).toBeNull();
      expect(harness.saved()).toMatchObject({ themeName: "app", fontSize: 13 });
      pane.dispose();
      // Changed since Harbour, but the build's theme sets none of it.
      const second = await paneWith({ themeName: "user:Harbour", density: "comfortable", fontSize: 15 });
      const sel = control<HTMLSelectElement>(second.pane, "themeName");
      sel.value = "app";
      sel.dispatchEvent(new Event("change"));
      await flush();
      expect(dialog()).toBeNull();
      expect(second.harness.saved()).toMatchObject({ themeName: "app", density: "comfortable", fontSize: 15 });
      second.pane.dispose();
    });
  });

  it("a stored theme that does not validate shows Dark and says so", async () => {
    const { pane } = await paneWith({ themeName: "user:Broken" });
    const errors = pane.element.querySelector<HTMLElement>('[data-role="themeErrors"]')!;
    expect(errors.textContent).toContain("Not applied, showing Dark: Broken.json:");
    pane.dispose();
  });

  it("imports a scheme and picks it; a failed import says why", async () => {
    const saves: string[] = [];
    const scheme = {
      name: "Night",
      background: "#000000",
      foreground: "#d0d0d0",
      ...Object.fromEntries(
        ["black", "red", "green", "yellow", "blue", "purple", "cyan", "white", "brightBlack", "brightRed",
          "brightGreen", "brightYellow", "brightBlue", "brightPurple", "brightCyan", "brightWhite"].map((k, i) => [k, ANSI[i]]),
      ),
    };
    let pick: ipc.SchemeFileDto | null = { name: "night.json", text: JSON.stringify(scheme) };
    const { pane, harness } = await paneWith(
      { themeName: "" },
      catalogApi({
        pickColorScheme: async () => pick,
        saveTheme: async (name) => {
          saves.push(name);
          return `user:${name}`;
        },
      }),
    );
    pane.element.querySelector<HTMLButtonElement>('[data-action="importScheme"]')!.click();
    await new Promise((r) => setTimeout(r, 0));
    await new Promise((r) => setTimeout(r, 0));
    expect(saves).toEqual(["Night"]);
    expect(harness.saved()?.themeName).toBe("user:Night");
    const note = pane.element.querySelector<HTMLElement>('[data-role="themeNote"]')!;
    expect(note.textContent).toBe("Imported 1 theme.");
    pick = { name: "bad.itermcolors", text: "<plist><dict/></plist>" };
    pane.element.querySelector<HTMLButtonElement>('[data-action="importScheme"]')!.click();
    await new Promise((r) => setTimeout(r, 0));
    expect(note.textContent).toContain("bad.itermcolors:");
    pane.dispose();
  });

  it("the About tab shows a branded build's name and logo, and nothing for the app's own", async () => {
    const { pane, themeCatalog } = await paneWith({});
    pane.open("about");
    await themeCatalog.reload();
    const card = pane.element.querySelector<HTMLElement>('[data-tab="about"] [data-role="branding"]')!;
    expect(card.style.display).toBe("");
    expect(card.querySelector('[data-role="brandName"]')!.textContent).toBe("Acme Terminal");
    expect(card.querySelector<HTMLImageElement>('[data-role="brandLogo"]')!.src).toBe("data:image/png;base64,iVBORw0KGgo=");
    pane.dispose();
    const plain = await makePane();
    plain.pane.open("about");
    expect(plain.pane.element.querySelector<HTMLElement>('[data-role="branding"]')!.style.display).toBe("none");
    plain.pane.dispose();
  });
});

describe("SettingsPane — sidebar parts", () => {
  const flush = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
  const options = (el: HTMLElement): HTMLButtonElement[] => [...el.querySelectorAll<HTMLButtonElement>("button")];

  it("Sidebar shows and Sidebar order save their words; the order row goes away while one part shows", async () => {
    const { pane, harness } = await makePane();
    const shows = control<HTMLElement>(pane, "sidebarShows");
    const order = control<HTMLElement>(pane, "sidebarOrder");
    expect(options(shows).map((b) => b.textContent)).toEqual([
      "Projects and Workspace",
      "Projects only",
      "Workspace only",
    ]);
    expect(options(order).map((b) => b.textContent)).toEqual(["Projects on top", "Workspace on top"]);
    const orderRow = order.closest<HTMLElement>(".chappa-settings-row")!;
    expect(orderRow.style.display).toBe("flex");

    options(order)[1].click();
    await flush();
    expect(harness.store.get().sidebarOrder).toBe("workspace-first");
    expect(harness.api.setSettings).toHaveBeenLastCalledWith(expect.objectContaining({ sidebarOrder: "workspace-first" }));

    options(shows)[1].click();
    await flush();
    expect(harness.store.get().sidebarShows).toBe("projects");
    expect(orderRow.style.display).toBe("none");
    options(shows)[2].click();
    await flush();
    expect(harness.store.get().sidebarShows).toBe("workspace");
    expect(orderRow.style.display).toBe("none");
    options(shows)[0].click();
    await flush();
    expect(harness.store.get().sidebarShows).toBe("both");
    expect(orderRow.style.display).toBe("flex");
    pane.dispose();
  });

  it("a stored value shows on open", async () => {
    const { pane } = await makePane({ sidebarShows: "workspace", sidebarOrder: "workspace-first" });
    const active = (el: HTMLElement): string | undefined =>
      options(el).find((b) => b.classList.contains("active"))?.textContent ?? undefined;
    expect(active(control(pane, "sidebarShows"))).toBe("Workspace only");
    expect(active(control(pane, "sidebarOrder"))).toBe("Workspace on top");
    expect(control(pane, "sidebarOrder").closest<HTMLElement>(".chappa-settings-row")!.style.display).toBe("none");
    pane.dispose();
  });
});

describe("SettingsPane — layout", () => {
  const flush = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
  const options = (el: HTMLElement): HTMLButtonElement[] => [...el.querySelectorAll<HTMLButtonElement>("button")];
  const active = (el: HTMLElement): string | undefined =>
    options(el).find((b) => b.classList.contains("active"))?.textContent ?? undefined;

  it("saves the icon bar's edge and the sidebar's side", async () => {
    const { pane, harness } = await makePane();
    const bar = control<HTMLElement>(pane, "navBarPosition");
    const side = control<HTMLElement>(pane, "sidebarSide");
    expect(bar.closest('[data-tab="appearance"]')).not.toBeNull();
    expect(options(bar).map((b) => b.textContent)).toEqual(["Left", "Right", "Top", "Bottom"]);
    expect(options(side).map((b) => b.textContent)).toEqual(["Left", "Right"]);
    expect(active(bar)).toBe("Left");
    expect(active(side)).toBe("Left");
    options(bar)[2].click();
    await flush();
    expect(harness.store.get().navBarPosition).toBe("top");
    expect(harness.api.setSettings).toHaveBeenLastCalledWith(expect.objectContaining({ navBarPosition: "top" }));
    options(side)[1].click();
    await flush();
    expect(harness.store.get().sidebarSide).toBe("right");
    expect(active(side)).toBe("Right");
    pane.dispose();
  });

  it("Reset layout puts every layout setting back and leaves the rest", async () => {
    const { pane, harness } = await makePane({
      navBarPosition: "bottom",
      sidebarSide: "right",
      sidebarWidth: 420,
      sidebarSectionOrder: ["project.agents"],
      activeRows: 8,
    });
    expect(active(control(pane, "navBarPosition"))).toBe("Bottom");
    expect(active(control(pane, "sidebarSide"))).toBe("Right");
    pane.element.querySelector<HTMLButtonElement>('[data-action="resetLayout"]')!.click();
    await flush();
    const s = harness.store.get();
    expect([s.navBarPosition, s.sidebarSide, s.sidebarWidth, s.sidebarSectionOrder]).toEqual(["left", "left", 260, []]);
    expect(s.activeRows).toBe(8);
    expect(active(control(pane, "navBarPosition"))).toBe("Left");
    pane.dispose();
  });
});

describe("SettingsPane — the folder for work item projects", () => {
  it("is typed or picked with Browse…, and shows what is stored", async () => {
    const harness = stubSettings();
    await harness.store.load();
    const picks: Array<[string, string | undefined]> = [];
    let answer: string | null = "/work/items";
    const pane = new SettingsPane({
      store: harness.store,
      pickDirectory: async (title, start) => {
        picks.push([title, start]);
        return answer;
      },
    });
    pane.open("sources");
    const field = control<HTMLInputElement>(pane, "workItemFolder");
    expect(field.value).toBe("");
    const browse = pane.element.querySelector<HTMLButtonElement>('[data-tab="sources"] [data-action="browseWorkItemFolder"]')!;
    expect(browse.textContent).toBe("Browse…");
    browse.click();
    await new Promise((r) => setTimeout(r, 0));
    expect(picks).toEqual([["Choose the folder for work item projects", undefined]]);
    expect(harness.store.get().workItemFolder).toBe("/work/items");
    expect(field.value).toBe("/work/items");
    // Cancelled: nothing changes; the picker starts at the stored folder.
    answer = null;
    browse.click();
    await new Promise((r) => setTimeout(r, 0));
    expect(picks[1]).toEqual(["Choose the folder for work item projects", "/work/items"]);
    expect(harness.store.get().workItemFolder).toBe("/work/items");
    field.value = "  /elsewhere ";
    field.dispatchEvent(new Event("change"));
    await new Promise((r) => setTimeout(r, 0));
    expect(harness.store.get().workItemFolder).toBe("/elsewhere");
    pane.dispose();
    localStorage.removeItem("chappa.settings.tab");
  });

  it("offers no Browse… where there is no picker", async () => {
    const harness = stubSettings();
    await harness.store.load();
    const pane = new SettingsPane({ store: harness.store, pickDirectory: null });
    expect(pane.element.querySelector('[data-action="browseWorkItemFolder"]')).toBeNull();
    expect(control<HTMLInputElement>(pane, "workItemFolder")).not.toBeNull();
    pane.dispose();
  });
});
