// The settings view. A FULL-WINDOW view above the terminal stack —
// deliberately NOT a second window: a window brings its own chrome, its own
// webview and a whole focus-restoration problem for one screen of controls.
//
// Layout: a pinned header (the shared back arrow and "Settings", then the
// tab row) and,
// beneath it, ONE tab's sections in a column that scrolls on its own. The
// header never scrolls away, so the way out is always on screen — with a
// scrolling page the close control disappeared as soon as a long tab was
// scrolled, and reaching for it closed the window instead.
//
// Tabs: Terminal (behavior, stopping programs, opening files, appearance, shell profiles),
// Appearance (the app's theme, theme files and density), Agents (the tool
// registry and the agent knobs), MCP (the app's MCP server), Credentials (the credential broker's
// services, overrides and audit log), Timers (the idle-timer knobs), About (the
// log folder). Only tabs
// with content exist; the last tab used is remembered.
//
// No Save button: every control change calls `store.update()` immediately and
// the store adopts whatever Rust returns (it clamps). The pane then re-syncs
// from that canonical value, so a rejected/clamped edit visibly snaps back.
//
// Dismiss is the back control or Escape only. There is deliberately NO
// outside-click dismiss: a full-window view has no outside.
//
// Deliberately NOT exposed here: letter spacing — it became the
// cell-quantization delta, so a user multiplier would fight the shared-grid
// invariant every consumer (PTY resize, mouse mapping, GL quads) depends on —
// and font-weight pickers.

import { isBackKey, mountPageHeader } from "./page_header";
import { Segmented } from "./segmented";
import { isMac } from "./platform";
import { AgentsSection } from "./agents_section";
import type { AddSourceDeps } from "./add_source_page";
import { SourcesSection } from "./sources_section";
import { SecuritySection } from "./security_section";
import { CredentialsSection } from "./credentials_section";
import { ForgesSection, type ForgesApi } from "./forges_section";
import type { BrokerApi } from "./broker_api";
import { TimersSection } from "./timers_section";
import { AutomationLimitsSection } from "./automation_limits_section";
import { McpSection, type McpApi } from "./mcp_section";
import { ProjectsSection, type ProjectsSettingsApi } from "./projects_section";
import { WorkspaceSection, type WorkspaceSettingsApi } from "./workspace_section";
import { agentToolsStore, type AgentToolsStore } from "./agent_tools";
import { sourcesStore, type Source, type SourcesStore } from "./sources_store";
import { StopGraceSection } from "./stop_grace_section";
import type {
  ActivityNotice,
  AtLaunchMode,
  ClipboardWritesMode,
  Density,
  SidebarOrder,
  SidebarShows,
  TextContrast,
  ThemeChoice,
} from "./ipc";
import { SIDEBAR_ORDERS, SIDEBAR_SHOWS } from "./rail_split";
import { NAV_BAR_POSITIONS, SIDEBAR_SIDES, resetLayoutPatch, type NavBarPosition, type SidebarSide } from "./layout";
import { TermPreview } from "./term/preview";
import { DENSITIES, THEME_CHOICES } from "./theme";
import { BrandingCard, ThemeSection } from "./theme_section";
import { AutomationSetupSection, type AutomationSetupApi } from "./automation/setup_section";
import type { ApprovalTarget } from "./automation/approval";
import type { ThemeCatalogStore } from "./appearance";
import { buildInfo, inTauri, openLogFolder, pickDirectory, type BuildInfo } from "./ipc";
import {
  ACTIVE_ROW_CHOICES,
  ACTIVITY_NOTICES,
  AT_LAUNCH_MODES,
  BUILTIN_EXEC_PROFILES,
  CLIPBOARD_WRITES_MODES,
  BUNDLED_FONTS,
  DEFAULT_MINIMUM_CONTRAST,
  DEFAULT_TEXT_CONTRAST,
  EDITOR_PRESETS,
  FONT_SIZE_MAX,
  FONT_SIZE_MIN,
  LINE_HEIGHTS,
  MINIMUM_CONTRASTS,
  TEXT_CONTRASTS,
  WHEEL_SPEEDS,
  nearestLineHeight,
  nearestMinimumContrast,
  clampTextContrast,
  type Settings,
  type SettingsStore,
  type ShellProfile,
} from "./settings";
import {
  CHECKBOX_CSS,
  INPUT_CSS,
  SELECT_CSS,
  SMALL_BTN_CSS,
  injectSettingsStyles,
  settingsBlock,
  settingsRow,
  settingsSection,
} from "./settings_widgets";

/** The text-contrast steps as the picker names them. */
const TEXT_CONTRAST_LABELS: Readonly<Record<TextContrast, string>> = {
  none: "None",
  light: "Light",
  medium: "Medium",
  strong: "Strong",
};

export type SettingsTab =
  | "terminal"
  | "appearance"
  | "projects"
  | "workspace"
  | "agents"
  | "mcp"
  | "sources"
  | "security"
  | "credentials"
  | "timers"
  | "about";

/** Every tab in display order. Projects and Workspace only render when the
 *  app lends the pane their adapters (a bare pane has nothing to show). */
const TABS: ReadonlyArray<{ id: SettingsTab; label: string }> = [
  { id: "terminal", label: "Terminal" },
  { id: "appearance", label: "Appearance" },
  { id: "projects", label: "Projects" },
  { id: "workspace", label: "Workspace" },
  { id: "agents", label: "Agents" },
  { id: "mcp", label: "MCP" },
  { id: "sources", label: "Sources" },
  { id: "security", label: "Security" },
  { id: "credentials", label: "Credentials" },
  { id: "timers", label: "Timers" },
  { id: "about", label: "About" },
];
const DEFAULT_TAB: SettingsTab = "terminal";
/** Where the last-used tab is remembered. localStorage: pure UI convenience,
 *  nothing Rust needs to know. */
const TAB_KEY = "chappa.settings.tab";

// Full-window, not a drawer: top/right/bottom/left rather than `inset` so the
// inline style round-trips through every engine (and jsdom) unshortened. The
// pane itself never scrolls — the column below the header does.
const PANE_CSS =
  "position:fixed;top:0;right:0;bottom:0;left:0;z-index:60;display:none;" +
  "flex-direction:column;overflow:hidden;background:var(--ui-bg);" +
  "color:var(--ui-text);font:var(--ui-size-body) var(--ui-font-sans);";
const HEADER_CSS = "flex:none;padding:12px 32px 0;border-bottom:1px solid var(--ui-border-subtle);";
/** The header's first row: back arrow, then the title. */
const TITLE_ROW_CSS = "display:flex;align-items:center;gap:8px;margin-left:-6px;padding:0 0 8px;";
const TABS_CSS = "display:flex;gap:4px;padding:0 0 10px;overflow-x:auto;";
const TAB_CSS =
  "flex:none;border:0;font:var(--ui-size-body) var(--ui-font-sans);" +
  "padding:6px 12px;border-radius:var(--ui-radius-md);cursor:pointer;";
/** Full-width content: no centred max-width column, so the header spans the
 *  window and the sections use the whole screen. */
const COLUMN_CSS =
  "flex:1 1 auto;min-height:0;overflow-y:auto;width:100%;padding:6px 32px 64px;box-sizing:border-box;";
const STEP_BTN_CSS =
  "width:22px;height:22px;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);" +
  "color:var(--ui-text);font:var(--ui-size-small) var(--ui-font-mono);cursor:pointer;padding:0;";
const STEP_VALUE_CSS =
  "min-width:46px;text-align:center;font:var(--ui-size-small) var(--ui-font-mono);color:var(--ui-text);";
const PROFILE_ROW_CSS = "display:flex;flex-wrap:wrap;align-items:center;gap:6px;padding:4px 0;";
/** Editor picker option values: the empty template, `preset:<index>` into
 *  EDITOR_PRESETS, and Custom. */
const EDITOR_DEFAULT = "default";
const EDITOR_PRESET = "preset:";
const EDITOR_CUSTOM = "custom";

/** localStorage, or null where there is none or where touching it throws. */
function safeStorage(): Storage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage ?? null;
  } catch {
    return null;
  }
}

/** The picker choice closest to a stored row count (a hand-edited value
 *  shows as its neighbour; the store keeps the exact number). */
function nearestActiveRows(n: number): number {
  let best: number = ACTIVE_ROW_CHOICES[0];
  for (const c of ACTIVE_ROW_CHOICES) if (Math.abs(c - n) < Math.abs(best - n)) best = c;
  return best;
}

function isTab(value: unknown): value is SettingsTab {
  return TABS.some((t) => t.id === value);
}

/** The remembered tab, or null when unknown or missing. */
function readStoredTab(): SettingsTab | null {
  try {
    const stored = safeStorage()?.getItem(TAB_KEY);
    return isTab(stored) ? stored : null;
  } catch {
    return null;
  }
}

function writeTab(tab: SettingsTab): void {
  try {
    safeStorage()?.setItem(TAB_KEY, tab);
  } catch {
    // Storage full or disabled: the tab still switches, it just is not
    // remembered. Not worth surfacing.
  }
}

export interface SettingsPaneOptions {
  store: SettingsStore;
  /** The agent-tool registry behind the Agents tab. Defaults to the app-wide
   *  store; tests inject one over a fake api. */
  agentTools?: AgentToolsStore;
  /** The sources listing behind the Sources tab. Same default and seam. */
  sources?: SourcesStore;
  /** Restarts the command that runs a launched source that is down (the
   *  Sources tab's Restart). Absent: no Restart there. */
  restartSource?: (source: Source) => Promise<void>;
  /** What the Sources tab's Add source uses. Absent: no Add source. */
  addSource?: AddSourceDeps;
  /** Where the pane attaches. Defaults to document.body. */
  container?: HTMLElement;
  /** Fired after a close so the caller can hand focus back to the terminal. */
  onClose?: () => void;
  /** The app's project list + mutations, behind the Projects tab. Absent =
   *  no Projects tab. */
  projects?: ProjectsSettingsApi;
  /** The workspace file and commands, behind the Workspace tab. Absent = no
   *  Workspace tab. */
  workspace?: WorkspaceSettingsApi;
  /** Opens the app's log folder (About tab). Defaults to the app's command;
   *  tests inject one. */
  openLogFolder?: () => Promise<void>;
  /** The app's version and build commit (About tab). Defaults to the app's
   *  command; tests inject one. */
  buildInfo?: () => Promise<BuildInfo>;
  /** The theme files and branding behind the Appearance and About tabs.
   *  Defaults to the app-wide catalogue; tests inject one. */
  themeCatalog?: ThemeCatalogStore;
  /** The credential broker behind the Credentials tab. Defaults to the
   *  app's commands; tests inject a fake. */
  broker?: BrokerApi;
  /** The app's MCP server behind the MCP tab. Defaults to the app's
   *  commands; tests inject a fake. */
  mcp?: McpApi;
  /** The forge hosts behind Credentials ▸ Forges. Defaults to the app's
   *  commands; tests inject a fake. */
  forges?: ForgesApi;
  /** Shows a terminal the app just started (a CLI login from the
   *  Credentials tab). */
  showTerminal?: (id: number) => void;
  /** The folder picker behind Sources ▸ Work items' Browse…. Defaults to
   *  the app's picker inside the app and to none outside it (the field is
   *  typed then); tests inject one. */
  pickDirectory?: ((title: string, start?: string) => Promise<string | null>) | null;
  /** The automation roles and templates behind Agents ▸ Automation.
   *  Defaults to the app's commands inside the app; tests inject a fake. */
  automationSetup?: AutomationSetupApi;
  /** Opens an automation's (or a proposed version's) approval page. */
  openAutomationApproval?: (target: ApprovalTarget) => void;
}

interface ProfileRowRefs {
  el: HTMLDivElement;
  toggle: HTMLInputElement;
  name: HTMLInputElement;
  command: HTMLInputElement;
}

export class SettingsPane {
  private readonly opts: SettingsPaneOptions;
  private readonly store: SettingsStore;
  private readonly wrap: HTMLDivElement;
  /** The tabs this pane renders (TABS minus Projects when no adapter). */
  private readonly tabs: ReadonlyArray<{ id: SettingsTab; label: string }>;
  private readonly tabButtons = new Map<SettingsTab, HTMLButtonElement>();
  private readonly panels = new Map<SettingsTab, HTMLDivElement>();
  private tab: SettingsTab = DEFAULT_TAB;

  private readonly copyToggle: HTMLInputElement;
  /** The clipboard-key toggles (both default ON). */
  private readonly ctrlVToggle: HTMLInputElement;
  private readonly ctrlCToggle: HTMLInputElement;
  private readonly optionMetaToggle: HTMLInputElement;
  private readonly marksToggle: HTMLInputElement;
  private readonly jobPanesToggle: HTMLInputElement;
  /** Terminal ▸ Stopping programs: the three grace periods. */
  private readonly stopGrace: StopGraceSection;
  private readonly wheelPicker: Segmented<number>;
  /** OSC 52 clipboard writes from terminal output: Off | Ask | Allow. */
  private readonly clipboardWritesPicker: Segmented<ClipboardWritesMode>;
  private readonly themePicker: Segmented<ThemeChoice>;
  private readonly densityPicker: Segmented<Density>;
  /** Appearance ▸ Sidebar: how many rows the ACTIVE list has room for. */
  private readonly activeRowsPicker: Segmented<number>;
  /** Appearance ▸ Sidebar: which parts show, and which is on top. */
  private readonly sidebarShowsPicker: Segmented<SidebarShows>;
  private readonly sidebarOrderPicker: Segmented<SidebarOrder>;
  /** The order row: hidden while only one part shows (no order to pick). */
  private readonly sidebarOrderRow: HTMLElement;
  private readonly hideIdleToggle: HTMLInputElement;
  /** Appearance ▸ Layout: the icon bar's edge and the sidebar's side. */
  private readonly navBarPicker: Segmented<NavBarPosition>;
  private readonly sidebarSidePicker: Segmented<SidebarSide>;
  /** Terminal ▸ Notifications: what hidden command output earns a notice. */
  private readonly commandNoticePicker: Segmented<ActivityNotice>;
  /** Appearance ▸ Theme file: the theme files, preview, errors, import. */
  private readonly themeSection: ThemeSection;
  private readonly brandingCard: BrandingCard;
  private readonly atLaunchPicker: Segmented<AtLaunchMode>;
  private readonly lineHeightPicker: Segmented<number>;
  private readonly textContrastPicker: Segmented<TextContrast>;
  private readonly minimumContrastPicker: Segmented<number>;
  /** Where the live terminal preview mounts, and the preview while the
   *  Terminal tab shows in an open pane (null otherwise: no renderer, no GL
   *  context, no subscriptions while it cannot be seen). */
  private readonly previewSlot: HTMLDivElement;
  private preview: TermPreview | null = null;
  private readonly fontSizeValue: HTMLSpanElement;
  private readonly fontSizeDown: HTMLButtonElement;
  private readonly fontSizeUp: HTMLButtonElement;
  private readonly familySelect: HTMLSelectElement;
  /** The editor picker (System default / a preset / Custom) and the one
   *  template field it fills. */
  private readonly editorSelect: HTMLSelectElement;
  private readonly editorTemplate: HTMLInputElement;
  /** Custom was picked: the picker keeps showing it even while the field
   *  still holds a preset's template (the user is about to edit it). */
  private editorCustom = false;
  private readonly execSelect: HTMLSelectElement;
  private readonly profileList: HTMLDivElement;
  private readonly addName: HTMLInputElement;
  private readonly addCommand: HTMLInputElement;
  private readonly addButton: HTMLButtonElement;
  /** Sources ▸ Work items: where a work item's own project is created. */
  private readonly workItemFolder: HTMLInputElement;

  /** The Agents tab: its own store, its own list/modal. */
  private readonly agents: AgentsSection;
  /** Agents ▸ Automation roles and templates. */
  private readonly automationSetup: AutomationSetupSection;
  /** The MCP tab: the app's MCP server, who gets it, its tool groups. */
  private readonly mcp: McpSection;
  /** The Sources tab: the source list, trust, hide switches, attach. */
  private readonly sources: SourcesSection;
  /** The Security tab: the pre-launch secret scan. */
  private readonly security: SecuritySection;
  /** The Credentials tab: the credential broker. */
  private readonly credentials: CredentialsSection;
  /** Credentials ▸ Forges: the hosts pull request pages read from. */
  private readonly forges: ForgesSection;
  /** The Timers tab. */
  private readonly timers: TimersSection;
  /** Agents ▸ Automation: the automation limits and keep-awake. */
  private readonly automationLimits: AutomationLimitsSection;
  /** The Projects tab, when the app lent its adapter. */
  private readonly projectsSection: ProjectsSection | null;
  /** The Workspace tab, when the app lent its adapter. */
  private readonly workspaceSection: WorkspaceSection | null;

  private profileRows: ProfileRowRefs[] = [];
  /** The profile-name list the current rows were built from; rebuilding on
   *  every store notify would drop focus mid-edit, so a rebuild only happens
   *  when the set of profiles actually changes. */
  private profileSig = "\u0000never-rendered";
  private opened = false;
  private unsubscribe: (() => void) | null = null;

  constructor(opts: SettingsPaneOptions) {
    this.opts = opts;
    this.store = opts.store;
    this.tabs = TABS.filter(
      (t) =>
        (t.id !== "projects" || opts.projects !== undefined) &&
        (t.id !== "workspace" || opts.workspace !== undefined),
    );
    injectSettingsStyles();

    this.wrap = document.createElement("div");
    this.wrap.className = "chappa-settings-pane";
    this.wrap.style.cssText = PANE_CSS;
    this.wrap.setAttribute("role", "dialog");
    this.wrap.setAttribute("aria-label", "Settings");

    // --- pinned header: back control + tab row --------------------------------
    const header = document.createElement("div");
    header.className = "chappa-settings-header";
    header.style.cssText = HEADER_CSS;
    const titleRow = document.createElement("div");
    titleRow.className = "chappa-settings-title-row";
    titleRow.style.cssText = TITLE_ROW_CSS;
    mountPageHeader(titleRow, { title: "Settings", backTo: "the workspace", onBack: () => this.close(), arrowClass: "chappa-settings-close" });

    const tabs = document.createElement("div");
    tabs.className = "chappa-settings-tabs";
    tabs.style.cssText = TABS_CSS;
    tabs.setAttribute("role", "tablist");
    tabs.setAttribute("aria-label", "Settings sections");
    for (const { id, label } of this.tabs) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-settings-tab";
      btn.style.cssText = TAB_CSS;
      btn.id = `chappa-settings-tab-${id}`;
      btn.dataset.tab = id;
      btn.setAttribute("role", "tab");
      btn.setAttribute("aria-controls", `chappa-settings-panel-${id}`);
      btn.textContent = label;
      btn.addEventListener("click", () => this.selectTab(id));
      tabs.appendChild(btn);
      this.tabButtons.set(id, btn);

      const panel = document.createElement("div");
      panel.className = "chappa-settings-panel";
      panel.id = `chappa-settings-panel-${id}`;
      panel.dataset.tab = id;
      panel.setAttribute("role", "tabpanel");
      panel.setAttribute("aria-labelledby", btn.id);
      this.panels.set(id, panel);
    }
    // ←/→ (and Home/End) move between tabs — the tablist convention — and the
    // moved-to tab takes focus so a keyboard user can keep going.
    tabs.addEventListener("keydown", (e) => {
      const order = this.tabs;
      const idx = order.findIndex((t) => t.id === this.tab);
      let next: number;
      if (e.key === "ArrowRight") next = (idx + 1) % order.length;
      else if (e.key === "ArrowLeft") next = (idx - 1 + order.length) % order.length;
      else if (e.key === "Home") next = 0;
      else if (e.key === "End") next = order.length - 1;
      else return;
      e.preventDefault();
      this.selectTab(order[next].id);
      this.tabButtons.get(order[next].id)?.focus();
    });
    header.append(titleRow, tabs);

    // --- Terminal tab --------------------------------------------------------
    const terminal = this.panels.get("terminal")!;

    // The app's own start-up, ahead of the terminal behaviour.
    const startup = settingsSection("Start-up");
    this.atLaunchPicker = new Segmented<AtLaunchMode>({
      label: "At launch",
      options: AT_LAUNCH_MODES.map((m) => ({
        value: m,
        label: m === "nothing" ? "Nothing" : m === "select-last" ? "Select the last project" : "Re-open the last project",
      })),
      value: "nothing",
      onChange: (m) => void this.store.update({ atLaunch: m }),
    });
    this.atLaunchPicker.element.dataset.setting = "atLaunch";
    startup.card.appendChild(
      settingsRow(
        "At launch",
        this.atLaunchPicker.element,
        {
          line: "What happens to the project you last had selected when the app starts.",
          details:
            "Nothing: no project is opened or selected.\n\n" +
            "Select: its tile and sections show; nothing starts and no trust question is asked until you open it.\n\n" +
            "Re-open: it opens as a click on its tile would, starting its auto-start commands once its chappa.yml " +
            "is trusted.",
        },
      ),
    );

    const behavior = settingsSection("Behavior");
    this.copyToggle = this.toggle("copyOnSelect");
    behavior.card.appendChild(settingsRow("Copy on select", this.copyToggle));
    // The two clipboard keys, next to their clipboard sibling. Both default ON
    // and are frontend-only consumers — the terminal input layer reads the
    // live store. macOS has no use for them (Cmd copies and pastes, every
    // Ctrl chord reaches the terminal), so they are hidden there.
    const ctrlKeyRow = (row: HTMLElement): HTMLElement => {
      row.hidden = isMac();
      return row;
    };
    this.ctrlVToggle = this.toggle("ctrlVPastes");
    behavior.card.appendChild(
      ctrlKeyRow(settingsRow(
        "Ctrl+V pastes",
        this.ctrlVToggle,
        {
          line: "Ctrl+V pastes the clipboard instead of reaching the program.",
          details:
            "Without Alt or Shift. Off: Ctrl+V sends the raw 0x16 character (vim's literal insert). On by default: " +
            "while on, ^V never reaches a TUI — deliberate.",
        },
      )),
    );
    this.ctrlCToggle = this.toggle("ctrlCCopyOnly");
    behavior.card.appendChild(
      ctrlKeyRow(settingsRow(
        "Ctrl+C is copy-only",
        this.ctrlCToggle,
        {
          line: "Ctrl+C never reaches the terminal; stop a process from its rail row.",
          details:
            "With a selection it copies; without one it does nothing. On by default, deliberately: a reflexive ^C " +
            "must not kill a long agent run. Escape and the rail stop are the remaining ways to cancel.",
        },
      )),
    );
    // macOS only, the counterpart of the rows above: there Option types
    // characters unless this is on.
    this.optionMetaToggle = this.toggle("optionAsMeta");
    const optionRow = settingsRow(
      "Option is Meta",
      this.optionMetaToggle,
      {
        line: "Option works as Alt does on other systems instead of typing special characters.",
        details:
          "Option+<key> sends Esc and the key (Option+B and Option+F move by word in a shell). Off by default: " +
          "Option types the characters of your keyboard layout.",
      },
    );
    optionRow.hidden = !isMac();
    behavior.card.appendChild(optionRow);
    this.clipboardWritesPicker = new Segmented<ClipboardWritesMode>({
      label: "Programs can set the clipboard",
      options: CLIPBOARD_WRITES_MODES.map((m) => ({
        value: m,
        label: m === "off" ? "Off" : m === "ask" ? "Ask" : "Allow",
      })),
      value: "ask",
      onChange: (m) => void this.store.update({ clipboardWrites: m }),
    });
    this.clipboardWritesPicker.element.dataset.setting = "clipboardWrites";
    behavior.card.appendChild(
      settingsRow(
        "Programs can set the clipboard",
        this.clipboardWritesPicker.element,
        {
          line: "Allow lets any terminal output replace your clipboard, even a file you print.",
          details:
            "Terminal output can ask to replace the clipboard (OSC 52, used by tmux and vim over ssh). Any output " +
            "can carry that request, including a file you cat or text an agent echoes, so Ask confirms the first " +
            "one from each terminal and remembers your answer for it.\n\n" +
            "Every write that lands shows a notice. Programs can never read the clipboard.",
        },
      ),
    );
    this.wheelPicker = new Segmented<number>({
      label: "Scroll wheel speed",
      options: WHEEL_SPEEDS.map((n) => ({ value: n, label: `${n}x` })),
      value: 3,
      onChange: (n) => void this.store.update({ scrollWheelSpeed: n }),
    });
    this.wheelPicker.element.dataset.setting = "scrollWheelSpeed";
    behavior.card.appendChild(
      settingsRow(
        "Scroll wheel speed",
        this.wheelPicker.element,
        {
          line: "Only for programs that take the mouse (vim, htop); history scrolls at system speed.",
          details:
            "Without a wheel: Shift+PgUp/PgDn scroll the history a page, Shift+↑/↓ a line, Shift+Home/End to the " +
            "top or bottom.",
        },
      ),
    );
    this.marksToggle = this.toggle("syntheticPromptMarks");
    behavior.card.appendChild(
      settingsRow(
        "Synthetic prompt marks",
        this.marksToggle,
        {
          line: "Guesses where prompts are: each plain Enter plants a mark you can jump to.",
          details:
            "Every plain Enter outside a full-screen app plants one, including an Enter that only cancels a dialog " +
            "or answers a y/n. Off by default; turn it on for agent CLIs that emit no real OSC 133 marks.\n\n" +
            "Full-screen (alt-screen) apps plant nothing: Claude Code needs " +
            "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1 to stay in normal scrollback.",
        },
      ),
    );
    this.jobPanesToggle = this.toggle("closeSuccessfulJobPanes");
    behavior.card.appendChild(
      settingsRow(
        "Close successful job panes",
        this.jobPanesToggle,
        {
          line: "A stack job's pane closes about five seconds after the job succeeds.",
          details:
            "A toast names the job, and the Environment view keeps its last-job line and log. A job that fails or " +
            "is cancelled keeps its pane, and so does a pane you typed or scrolled in or are looking at.",
        },
      ),
    );

    const notifications = settingsSection("Notifications");
    this.commandNoticePicker = new Segmented<ActivityNotice>({
      label: "Command activity notice",
      options: ACTIVITY_NOTICES.map((m) => ({ value: m, label: m === "prompts" ? "Prompts" : "Any output" })),
      value: "prompts",
      onChange: (m) => void this.store.update({ commandActivityNotice: m }),
    });
    this.commandNoticePicker.element.dataset.setting = "commandActivityNotice";
    notifications.card.appendChild(
      settingsRow(
        "Command activity notice",
        this.commandNoticePicker.element,
        {
          line: "What a command you are not looking at must do to be marked in the sidebar.",
          details:
            "Prompts: a bell, a notification, a blocked report or an exit with an error.\n\n" +
            "Any output: every line it prints.\n\n" +
            "A command's own notify: in chappa.yml (or its editor) wins. Agents and terminals always mark output.",
        },
      ),
    );

    const opening = settingsSection(
      "Opening files",
      {
        line: `${isMac() ? "Cmd+click" : "Ctrl+click"} a file path in terminal or agent output to open it.`,
        details: "It opens at the line the output names, when the editor can. A folder opens in the file manager.",
      },
    );
    this.editorSelect = document.createElement("select");
    this.editorSelect.style.cssText = SELECT_CSS;
    this.editorSelect.dataset.setting = "editorPreset";
    const editorOptions: Array<[string, string]> = [
      [EDITOR_DEFAULT, "System default"],
      ...EDITOR_PRESETS.map((p, i): [string, string] => [`${EDITOR_PRESET}${i}`, p.label]),
      [EDITOR_CUSTOM, "Custom…"],
    ];
    for (const [value, label] of editorOptions) {
      const opt = document.createElement("option");
      opt.value = value;
      opt.textContent = label;
      this.editorSelect.appendChild(opt);
    }
    this.editorSelect.addEventListener("change", () => this.pickEditor(this.editorSelect.value));
    opening.card.appendChild(
      settingsRow(
        "Editor",
        this.editorSelect,
        {
          line: "The program that opens a clicked file.",
          details:
            "System default hands the file to the program your OS opens it with, without the line number, and never " +
            "hands it files it would run: on Windows those open with their Edit action when they have one, and are " +
            "otherwise shown in their folder.",
        },
      ),
    );
    this.editorTemplate = document.createElement("input");
    this.editorTemplate.type = "text";
    this.editorTemplate.spellcheck = false;
    this.editorTemplate.placeholder = "System default";
    this.editorTemplate.style.cssText = `${INPUT_CSS}width:280px;`;
    this.editorTemplate.dataset.setting = "editorCommand";
    // Commit on `change` (blur/Enter): one settings write per edit, not per
    // keystroke.
    this.editorTemplate.addEventListener("change", () => {
      void this.store.update({ editorCommand: this.editorTemplate.value.trim() });
    });
    opening.card.appendChild(
      settingsRow(
        "Editor command",
        this.editorTemplate,
        {
          line: "The command that opens the file. {path}, {line} and {col} are filled in per click.",
          details:
            "Empty means System default. {line} and {col} are 1 when the output named no location. The command " +
            "runs directly, not through a shell, and the path is always passed as one argument.",
        },
      ),
    );

    const appearance = settingsSection("Appearance", "How terminal text looks. The rest of the app follows the Appearance tab.");
    this.familySelect = document.createElement("select");
    this.familySelect.style.cssText = SELECT_CSS;
    this.familySelect.dataset.setting = "fontFamily";
    for (const face of BUNDLED_FONTS) {
      const opt = document.createElement("option");
      opt.value = face;
      opt.textContent = face;
      this.familySelect.appendChild(opt);
    }
    this.familySelect.addEventListener("change", () => {
      void this.store.update({ fontFamily: this.familySelect.value });
    });
    appearance.card.appendChild(settingsRow("Font family", this.familySelect));
    // Font size stepper (CSS px). The buttons disable ON the bounds so the
    // limits are visible rather than silently swallowed.
    this.fontSizeDown = this.stepButton("−", "Smaller font", -1);
    this.fontSizeUp = this.stepButton("+", "Larger font", 1);
    this.fontSizeValue = document.createElement("span");
    this.fontSizeValue.style.cssText = STEP_VALUE_CSS;
    this.fontSizeValue.dataset.setting = "fontSize";
    const stepper = document.createElement("div");
    stepper.style.cssText = "display:flex;align-items:center;gap:4px;";
    stepper.append(this.fontSizeDown, this.fontSizeValue, this.fontSizeUp);
    appearance.card.appendChild(settingsRow("Font size", stepper));
    this.lineHeightPicker = new Segmented<number>({
      label: "Line height",
      options: LINE_HEIGHTS.map((h) => ({ value: h, label: h.toFixed(1) })),
      value: 1.2,
      onChange: (h) => void this.store.update({ lineHeight: h }),
    });
    this.lineHeightPicker.element.dataset.setting = "lineHeight";
    appearance.card.appendChild(settingsRow("Line height", this.lineHeightPicker.element));
    this.textContrastPicker = new Segmented<TextContrast>({
      label: "Text contrast",
      options: TEXT_CONTRASTS.map((c) => ({ value: c, label: TEXT_CONTRAST_LABELS[c] })),
      value: DEFAULT_TEXT_CONTRAST,
      onChange: (c) => void this.store.update({ textContrast: c }),
    });
    this.textContrastPicker.element.dataset.setting = "textContrast";
    appearance.card.appendChild(
      settingsRow(
        "Text contrast",
        this.textContrastPicker.element,
        {
          line: "How crisp the edges of letters are.",
          details:
            "Stronger thins light text on dark backgrounds; thin faces at small sizes may read better with less. " +
            "Has no effect where terminals fall back to drawing without the GPU.",
        },
      ),
    );
    this.minimumContrastPicker = new Segmented<number>({
      label: "Minimum contrast",
      options: MINIMUM_CONTRASTS.map((c) => ({ value: c, label: c === 1 ? "Off" : `${c}:1` })),
      value: DEFAULT_MINIMUM_CONTRAST,
      onChange: (c) => void this.store.update({ minimumContrast: c }),
    });
    this.minimumContrastPicker.element.dataset.setting = "minimumContrast";
    appearance.card.appendChild(
      settingsRow(
        "Minimum contrast",
        this.minimumContrastPicker.element,
        {
          line: "Makes text stand out when its colour is too close to its background.",
          details: "Such text is drawn lighter or darker until it reaches this ratio.",
        },
      ),
    );
    // The live preview's slot: the preview itself exists only while this
    // tab is showing (see syncPreview).
    this.previewSlot = document.createElement("div");
    this.previewSlot.className = "chappa-term-preview-slot";
    appearance.card.appendChild(settingsBlock(this.previewSlot));

    // --- Appearance tab ------------------------------------------------------
    // The app's colours and spacing. Security prompts and banners keep their
    // own fixed colours under every choice, so this never changes how a
    // question about trust or deletion looks.
    const look = settingsSection("Theme", {
      line: "Colours and spacing of the app.",
      details: "The terminal gets a light palette with the Light theme, and a theme file can bring its own.",
    });
    this.themePicker = new Segmented<ThemeChoice>({
      label: "Theme",
      options: THEME_CHOICES.map((t) => ({
        value: t,
        label: t === "dark" ? "Dark" : t === "light" ? "Light" : "Follow system",
      })),
      value: "dark",
      // A built-in choice draws the built-in theme, whatever file was picked.
      onChange: (t) => void this.store.update({ theme: t, themeName: "builtin" }),
    });
    this.themePicker.element.dataset.setting = "theme";
    look.card.appendChild(
      settingsRow("Theme", this.themePicker.element, "Follow system switches with your computer's light or dark setting."),
    );
    this.densityPicker = new Segmented<Density>({
      label: "Density",
      options: DENSITIES.map((d) => ({ value: d, label: d === "comfortable" ? "Comfortable" : "Compact" })),
      value: "comfortable",
      onChange: (d) => void this.store.update({ density: d }),
    });
    this.densityPicker.element.dataset.setting = "density";
    look.card.appendChild(
      settingsRow("Density", this.densityPicker.element, "Compact fits more rows in the sidebar and the tables."),
    );
    this.panels.get("appearance")!.appendChild(look.element);
    const sidebar = settingsSection("Sidebar");
    this.activeRowsPicker = new Segmented<number>({
      label: "Active rows",
      options: ACTIVE_ROW_CHOICES.map((n) => ({ value: n, label: String(n) })),
      value: 5,
      onChange: (n) => void this.store.update({ activeRows: n }),
    });
    this.activeRowsPicker.element.dataset.setting = "activeRows";
    sidebar.card.appendChild(
      settingsRow(
        "Active rows",
        this.activeRowsPicker.element,
        {
          line: "How many rows the ACTIVE list has room for before it scrolls.",
          details: "The room is kept even when fewer run, so the sections under it stay put while things start and stop.",
        },
      ),
    );
    this.sidebarShowsPicker = new Segmented<SidebarShows>({
      label: "Sidebar shows",
      options: SIDEBAR_SHOWS.map((v) => ({
        value: v,
        label: v === "both" ? "Projects and Workspace" : v === "projects" ? "Projects only" : "Workspace only",
      })),
      value: "both",
      onChange: (v) => void this.store.update({ sidebarShows: v }),
    });
    this.sidebarShowsPicker.element.dataset.setting = "sidebarShows";
    sidebar.card.appendChild(
      settingsRow(
        "Sidebar shows",
        this.sidebarShowsPicker.element,
        {
          line: "Which parts the sidebar shows. Hiding one stops and closes nothing.",
          details:
            "The projects part, the Workspace part (ACTIVE, commands, terminals, agents), or both, each scrolling on " +
            "its own. What opens from a hidden part still opens in the main area.",
        },
      ),
    );
    this.sidebarOrderPicker = new Segmented<SidebarOrder>({
      label: "Sidebar order",
      options: SIDEBAR_ORDERS.map((v) => ({
        value: v,
        label: v === "projects-first" ? "Projects on top" : "Workspace on top",
      })),
      value: "projects-first",
      onChange: (v) => void this.store.update({ sidebarOrder: v }),
    });
    this.sidebarOrderPicker.element.dataset.setting = "sidebarOrder";
    this.sidebarOrderRow = settingsRow(
      "Sidebar order",
      this.sidebarOrderPicker.element,
      {
        line: "Which part sits on top while both show.",
        details: "Drag the line between them to share the height; double-click it to reset.",
      },
    );
    sidebar.card.appendChild(this.sidebarOrderRow);
    this.hideIdleToggle = this.toggle("sidebarHideIdleProjects");
    sidebar.card.appendChild(
      settingsRow(
        "Hide projects with nothing running",
        this.hideIdleToggle,
        {
          line: "Lists only projects that are running something or need you, plus the selected one.",
          details:
            "Running means a command, terminal or agent. The other open projects stay in the bar above and behind " +
            "an “idle projects” line at the end of the list; the filter box finds one by name.",
        },
      ),
    );
    this.panels.get("appearance")!.appendChild(sidebar.element);
    const layout = settingsSection("Layout");
    const edgeLabel = (v: string): string => v.charAt(0).toUpperCase() + v.slice(1);
    this.navBarPicker = new Segmented<NavBarPosition>({
      label: "Icon bar",
      options: NAV_BAR_POSITIONS.map((v) => ({ value: v, label: edgeLabel(v) })),
      value: "left",
      onChange: (v) => void this.store.update({ navBarPosition: v }),
    });
    this.navBarPicker.element.dataset.setting = "navBarPosition";
    layout.card.appendChild(
      settingsRow(
        "Icon bar",
        this.navBarPicker.element,
        {
          line: "The window edge with the view tabs, Settings and the bell.",
          details: "At the top or bottom the tabs run in a row.",
        },
      ),
    );
    this.sidebarSidePicker = new Segmented<SidebarSide>({
      label: "Sidebar side",
      options: SIDEBAR_SIDES.map((v) => ({ value: v, label: edgeLabel(v) })),
      value: "left",
      onChange: (v) => void this.store.update({ sidebarSide: v }),
    });
    this.sidebarSidePicker.element.dataset.setting = "sidebarSide";
    layout.card.appendChild(
      settingsRow(
        "Sidebar side",
        this.sidebarSidePicker.element,
        {
          line: "Which side of the terminals the sidebar sits on.",
          details:
            "Drag its inner edge to change its width; double-click the edge to reset it.\n\n" +
            "Drag a section by its header to reorder the sections, or right-click the header for Move up and Move down.",
        },
      ),
    );
    const resetLayout = document.createElement("button");
    resetLayout.type = "button";
    resetLayout.textContent = "Reset layout";
    resetLayout.style.cssText = SMALL_BTN_CSS;
    resetLayout.dataset.action = "resetLayout";
    resetLayout.addEventListener("click", () => void this.store.update(resetLayoutPatch()));
    layout.card.appendChild(
      settingsRow(
        "Reset layout",
        resetLayout,
        {
          line: "Puts the icon bar and sidebar back on the left.",
          details: "The sidebar also gets its usual width back, and its sections their usual order.",
        },
      ),
    );
    this.panels.get("appearance")!.appendChild(layout.element);
    this.themeSection = new ThemeSection({ settings: this.store, catalog: opts.themeCatalog });
    this.panels.get("appearance")!.appendChild(this.themeSection.element);

    const shells = settingsSection(
      "Shell profiles",
      {
        line: "The shells the new-terminal menu offers.",
        details: "A disabled profile is hidden from the menu but stays available as the command runner.",
      },
    );
    this.profileList = document.createElement("div");
    this.profileList.className = "chappa-profile-list";
    this.addName = document.createElement("input");
    this.addName.type = "text";
    this.addName.placeholder = "Name";
    this.addName.spellcheck = false;
    this.addName.style.cssText = `${INPUT_CSS}flex:0 1 160px;`;
    this.addName.dataset.field = "newProfileName";
    this.addCommand = document.createElement("input");
    this.addCommand.type = "text";
    this.addCommand.placeholder = "Command line";
    this.addCommand.spellcheck = false;
    this.addCommand.style.cssText = `${INPUT_CSS}flex:1 1 auto;`;
    this.addCommand.dataset.field = "newProfileCommand";
    this.addButton = document.createElement("button");
    this.addButton.type = "button";
    this.addButton.textContent = "Add";
    this.addButton.style.cssText = SMALL_BTN_CSS;
    this.addButton.dataset.action = "addProfile";
    this.addButton.addEventListener("click", () => void this.addProfile());
    const addRow = document.createElement("div");
    addRow.style.cssText = PROFILE_ROW_CSS;
    addRow.append(this.addName, this.addCommand, this.addButton);
    shells.card.appendChild(settingsBlock(this.profileList, addRow));
    this.execSelect = document.createElement("select");
    this.execSelect.style.cssText = SELECT_CSS;
    this.execSelect.dataset.setting = "defaultExecProfile";
    this.execSelect.addEventListener("change", () => {
      void this.store.update({ defaultExecProfile: this.execSelect.value });
    });
    shells.card.appendChild(
      settingsRow("Default execution profile", this.execSelect, {
        line: "The shell that runs chappa.yml command lines.",
        details: "A command written as a list of words runs directly, without a shell.",
      }),
    );
    this.stopGrace = new StopGraceSection(this.store);
    terminal.append(
      startup.element,
      behavior.element,
      notifications.element,
      this.stopGrace.element,
      opening.element,
      appearance.element,
      shells.element,
    );

    // --- Projects tab ----------------------------------------------------------
    if (opts.projects) {
      this.projectsSection = new ProjectsSection(opts.projects);
      this.panels.get("projects")!.appendChild(this.projectsSection.element);
    } else {
      this.projectsSection = null;
    }

    // --- Workspace tab ---------------------------------------------------------
    if (opts.workspace) {
      this.workspaceSection = new WorkspaceSection(opts.workspace);
      this.panels.get("workspace")!.appendChild(this.workspaceSection.element);
    } else {
      this.workspaceSection = null;
    }

    // --- Agents tab ------------------------------------------------------------
    this.agents = new AgentsSection({
      store: opts.agentTools ?? agentToolsStore,
      settings: this.store,
      modalContainer: opts.container,
    });
    this.panels.get("agents")!.appendChild(this.agents.element);
    this.automationSetup = new AutomationSetupSection({
      api: opts.automationSetup,
      openApproval: opts.openAutomationApproval
        ? (target) => {
            this.close();
            opts.openAutomationApproval?.(target);
          }
        : undefined,
    });
    this.panels.get("agents")!.appendChild(this.automationSetup.element);
    this.automationLimits = new AutomationLimitsSection({ settings: this.store });
    this.panels.get("agents")!.appendChild(this.automationLimits.element);

    // --- MCP tab ---------------------------------------------------------------
    this.mcp = new McpSection({ settings: this.store, tools: opts.agentTools ?? agentToolsStore, api: opts.mcp });
    this.panels.get("mcp")!.appendChild(this.mcp.element);

    // --- Sources tab -----------------------------------------------------------
    this.sources = new SourcesSection({
      store: opts.sources ?? sourcesStore,
      modalContainer: opts.container,
      restartSource: opts.restartSource,
      addSource: opts.addSource,
    });
    this.panels.get("sources")!.appendChild(this.sources.element);
    const workItems = settingsSection(
      "Work items",
      {
        line: "Create project on a work item makes a folder for it and adds it as a project.",
        details:
          "The folder is named after the item's key and made in the folder below; the app switches to the new " +
          "project. Nothing is written into the folder and nothing runs.",
      },
    );
    this.workItemFolder = document.createElement("input");
    this.workItemFolder.type = "text";
    this.workItemFolder.spellcheck = false;
    this.workItemFolder.placeholder = "asked for on first use";
    this.workItemFolder.style.cssText = `${INPUT_CSS}width:280px;`;
    this.workItemFolder.dataset.setting = "workItemFolder";
    this.workItemFolder.addEventListener("change", () => {
      void this.store.update({ workItemFolder: this.workItemFolder.value.trim() });
    });
    const folderControl = document.createElement("div");
    folderControl.style.cssText = "display:flex;flex-wrap:wrap;align-items:center;gap:6px;";
    folderControl.appendChild(this.workItemFolder);
    const pick = opts.pickDirectory === undefined ? (inTauri() ? pickDirectory : null) : opts.pickDirectory;
    if (pick) {
      const browse = document.createElement("button");
      browse.type = "button";
      browse.textContent = "Browse…";
      browse.style.cssText = SMALL_BTN_CSS;
      browse.dataset.action = "browseWorkItemFolder";
      browse.addEventListener("click", () => {
        const start = this.store.get().workItemFolder || undefined;
        void pick("Choose the folder for work item projects", start).then(async (picked) => {
          if (picked) await this.store.update({ workItemFolder: picked });
        });
      });
      folderControl.appendChild(browse);
    }
    workItems.card.appendChild(
      settingsRow(
        "Folder for work item projects",
        folderControl,
        {
          line: "Where those folders go: the full path of a folder that exists.",
          details: "Only the item's own folder is created inside it. Empty: you are asked on first use.",
        },
      ),
    );
    this.panels.get("sources")!.appendChild(workItems.element);

    // --- Security tab ----------------------------------------------------------
    this.security = new SecuritySection({ settings: this.store });
    this.panels.get("security")!.appendChild(this.security.element);

    // --- Credentials tab -------------------------------------------------------
    this.credentials = new CredentialsSection({ api: opts.broker, showTerminal: opts.showTerminal });
    this.panels.get("credentials")!.appendChild(this.credentials.element);
    this.forges = new ForgesSection({ api: opts.forges });
    this.panels.get("credentials")!.appendChild(this.forges.element);

    // --- Timers tab ------------------------------------------------------------
    this.timers = new TimersSection({ settings: this.store });
    this.panels.get("timers")!.appendChild(this.timers.element);

    // --- About tab -------------------------------------------------------------
    const diagnostics = settingsSection(
      "Diagnostics",
      {
        line: "The app keeps a log in a private folder.",
        details: "Its size is capped. An error that says \"ref\" and a code points at a line there.",
      },
    );
    const openLogs = document.createElement("button");
    openLogs.type = "button";
    openLogs.textContent = "Open log folder";
    openLogs.style.cssText = SMALL_BTN_CSS;
    openLogs.dataset.action = "openLogFolder";
    const openLogsNote = document.createElement("span");
    openLogsNote.style.cssText = "margin-left:8px;color:var(--ui-warn);font-size:var(--ui-size-small);";
    openLogs.addEventListener("click", () => {
      openLogsNote.textContent = "";
      void (opts.openLogFolder ?? openLogFolder)().catch((e: unknown) => {
        openLogsNote.textContent = e instanceof Error ? e.message : String(e);
      });
    });
    const openLogsRow = document.createElement("div");
    openLogsRow.append(openLogs, openLogsNote);
    diagnostics.card.appendChild(settingsRow("Log folder", openLogsRow));
    // The version and the commit it was built from, so two installed builds
    // can be told apart (the log's start line carries the same).
    const version = settingsSection("Version");
    const versionText = document.createElement("span");
    versionText.dataset.role = "buildVersion";
    versionText.style.cssText = "font:var(--ui-size-small) var(--ui-font-mono);user-select:text;";
    versionText.textContent = "…";
    version.card.appendChild(settingsRow("Build", versionText));
    // Read through a promise chain so a missing command, an odd answer (or a
    // test that never wired one) only leaves the text unknown.
    void Promise.resolve()
      .then(() => (opts.buildInfo ?? buildInfo)())
      .then((info: Partial<BuildInfo> | null | undefined) => {
        if (typeof info?.version !== "string" || typeof info.commit !== "string") throw new Error("no build info");
        versionText.textContent = `${info.version} (commit ${info.commit})`;
      })
      .catch(() => {
        versionText.textContent = "unknown";
      });
    this.brandingCard = new BrandingCard(opts.themeCatalog);
    this.panels.get("about")!.append(this.brandingCard.element, version.element, diagnostics.element);

    const column = document.createElement("div");
    column.className = "chappa-settings-column";
    column.style.cssText = COLUMN_CSS;
    for (const { id } of this.tabs) column.appendChild(this.panels.get(id)!);
    this.wrap.append(header, column);
    (opts.container ?? document.body).appendChild(this.wrap);

    this.selectTab(this.rememberedTab(), false);
    this.sync(this.store.get());
  }

  /** The remembered tab when this pane renders it, else Terminal. */
  private rememberedTab(): SettingsTab {
    const stored = readStoredTab();
    return stored !== null && this.tabs.some((t) => t.id === stored) ? stored : DEFAULT_TAB;
  }

  /** Repaint the Projects tab from the app's current list. */
  refreshProjects(): void {
    this.projectsSection?.refresh();
  }

  /** Repaint the Workspace tab (the file changed state, or its rows did). */
  refreshWorkspace(): void {
    void this.workspaceSection?.refresh();
  }

  /** The pane's root element (tests drive the controls through it). */
  get element(): HTMLDivElement {
    return this.wrap;
  }

  isOpen(): boolean {
    return this.opened;
  }

  /** The tab currently shown. */
  get activeTab(): SettingsTab {
    return this.tab;
  }

  /** Show one tab: the others' panels hide, the pill and aria state follow,
   *  and the choice is remembered for the next open. */
  selectTab(tab: SettingsTab, remember = true): void {
    if (!this.tabs.some((t) => t.id === tab)) tab = DEFAULT_TAB;
    this.tab = tab;
    for (const { id } of this.tabs) {
      const selected = id === tab;
      const btn = this.tabButtons.get(id)!;
      btn.setAttribute("aria-selected", String(selected));
      btn.tabIndex = selected ? 0 : -1;
      this.panels.get(id)!.hidden = !selected;
    }
    if (remember) writeTab(tab);
    this.syncPreview();
  }

  /** The live preview exists exactly while the pane is open on the Terminal
   *  tab: built when that starts, disposed (renderer, GL context and
   *  subscriptions released) when the pane closes or another tab shows. */
  private syncPreview(): void {
    const want = this.opened && this.tab === "terminal";
    if (want && !this.preview) {
      this.preview = new TermPreview({ settings: this.store });
      this.previewSlot.appendChild(this.preview.element);
    } else if (!want && this.preview) {
      this.preview.dispose();
      this.preview = null;
    }
  }

  /** The live preview while it exists (tests observe its lifecycle). */
  get termPreview(): TermPreview | null {
    return this.preview;
  }

  /** Open the pane — on `tab` when given (a deep link), else on the tab used
   *  last time. */
  open(tab?: SettingsTab): void {
    if (tab) this.selectTab(tab);
    else if (!this.opened) this.selectTab(this.rememberedTab(), false);
    if (this.opened) return;
    this.opened = true;
    this.sync(this.store.get());
    this.projectsSection?.refresh();
    void this.workspaceSection?.refresh();
    this.unsubscribe = this.store.subscribe((s) => this.sync(s));
    this.agents.activate();
    this.automationSetup.activate();
    this.mcp.activate();
    this.sources.activate();
    this.security.activate();
    this.credentials.activate();
    this.forges.activate();
    this.timers.activate();
    this.automationLimits.activate();
    this.themeSection.activate();
    this.syncPreview();
    this.wrap.style.display = "flex";
    document.addEventListener("keydown", this.escape, true);
  }

  close(): void {
    if (!this.opened) return;
    this.opened = false;
    this.wrap.style.display = "none";
    document.removeEventListener("keydown", this.escape, true);
    this.unsubscribe?.();
    this.unsubscribe = null;
    this.syncPreview();
    this.agents.deactivate();
    this.automationSetup.deactivate();
    this.mcp.deactivate();
    this.sources.deactivate();
    this.security.deactivate();
    this.credentials.deactivate();
    this.timers.deactivate();
    this.automationLimits.deactivate();
    this.themeSection.deactivate();
    this.opts.onClose?.();
  }

  /** The Agents section (tests drive its list and modal through it). */
  get agentsSection(): AgentsSection {
    return this.agents;
  }

  /** The Sources section (tests drive its list and dialog through it). */
  get sourcesSection(): SourcesSection {
    return this.sources;
  }

  /** The Security section (tests drive its controls through it). */
  get securitySection(): SecuritySection {
    return this.security;
  }

  /** The Credentials section (tests drive its controls through it). */
  get credentialsSection(): CredentialsSection {
    return this.credentials;
  }

  toggleOpen(): void {
    if (this.opened) this.close();
    else this.open();
  }

  dispose(): void {
    this.close();
    this.wheelPicker.dispose();
    this.clipboardWritesPicker.dispose();
    this.themePicker.dispose();
    this.densityPicker.dispose();
    this.activeRowsPicker.dispose();
    this.sidebarShowsPicker.dispose();
    this.sidebarOrderPicker.dispose();
    this.navBarPicker.dispose();
    this.sidebarSidePicker.dispose();
    this.commandNoticePicker.dispose();
    this.atLaunchPicker.dispose();
    this.lineHeightPicker.dispose();
    this.textContrastPicker.dispose();
    this.minimumContrastPicker.dispose();
    this.agents.dispose();
    this.automationSetup.dispose();
    this.mcp.dispose();
    this.sources.dispose();
    this.security.dispose();
    this.timers.dispose();
    this.automationLimits.dispose();
    this.themeSection.dispose();
    this.brandingCard.dispose();
    this.projectsSection?.dispose();
    this.workspaceSection?.dispose();
    this.wrap.remove();
  }

  /** Push a canonical settings value into every control. Called on open and
   *  on every store notification — including the ones this pane's own edits
   *  cause, which is how a Rust-side clamp visibly snaps a control back. */
  sync(s: Settings): void {
    this.copyToggle.checked = s.copyOnSelect;
    this.ctrlVToggle.checked = s.ctrlVPastes;
    this.ctrlCToggle.checked = s.ctrlCCopyOnly;
    this.optionMetaToggle.checked = s.optionAsMeta;
    this.marksToggle.checked = s.syntheticPromptMarks;
    this.jobPanesToggle.checked = s.closeSuccessfulJobPanes;
    this.stopGrace.sync(s);
    this.wheelPicker.setValue(s.scrollWheelSpeed);
    this.clipboardWritesPicker.setValue(s.clipboardWrites);
    this.themePicker.setValue(s.theme);
    this.densityPicker.setValue(s.density);
    this.activeRowsPicker.setValue(nearestActiveRows(s.activeRows));
    this.sidebarShowsPicker.setValue(s.sidebarShows);
    this.sidebarOrderPicker.setValue(s.sidebarOrder);
    this.hideIdleToggle.checked = s.sidebarHideIdleProjects;
    this.navBarPicker.setValue(s.navBarPosition);
    this.sidebarSidePicker.setValue(s.sidebarSide);
    // The row's own inline display is flex; only while one part shows does
    // it go away (an order of one part means nothing).
    this.sidebarOrderRow.style.display = s.sidebarShows === "both" ? "flex" : "none";
    this.commandNoticePicker.setValue(s.commandActivityNotice);
    this.themeSection.sync(s);
    this.atLaunchPicker.setValue(s.atLaunch);
    // An off-ladder stored value (hand-edited config; Rust round-trips those)
    // displays as its nearest step — the store keeps the exact number.
    this.lineHeightPicker.setValue(nearestLineHeight(s.lineHeight));
    this.textContrastPicker.setValue(clampTextContrast(s.textContrast));
    this.minimumContrastPicker.setValue(nearestMinimumContrast(s.minimumContrast));
    this.fontSizeValue.textContent = `${s.fontSize} px`;
    this.fontSizeDown.disabled = s.fontSize <= FONT_SIZE_MIN;
    this.fontSizeUp.disabled = s.fontSize >= FONT_SIZE_MAX;
    this.familySelect.value = s.fontFamily;
    this.syncEditor(s.editorCommand);
    this.syncProfiles(s.shellProfiles);
    this.syncExecProfiles(s);
    if (document.activeElement !== this.workItemFolder) this.workItemFolder.value = s.workItemFolder;
  }

  // --- dismissal -----------------------------------------------------------

  private readonly escape = (e: KeyboardEvent): void => {
    if (!isBackKey(e)) return;
    // The agent edit modal owns Escape while it is up (its own capture
    // listener closes it and stops propagation before this one runs).
    if (this.agents.modalElement) return;
    e.preventDefault();
    e.stopPropagation();
    this.close();
  };

  // --- builders ------------------------------------------------------------

  private toggle(
    setting:
      | "copyOnSelect"
      | "ctrlVPastes"
      | "ctrlCCopyOnly"
      | "optionAsMeta"
      | "syntheticPromptMarks"
      | "closeSuccessfulJobPanes"
      | "sidebarHideIdleProjects",
  ): HTMLInputElement {
    const input = document.createElement("input");
    input.type = "checkbox";
    input.dataset.setting = setting;
    input.style.cssText = CHECKBOX_CSS;
    input.addEventListener("change", () => {
      void this.store.update({ [setting]: input.checked } as Partial<Settings>);
    });
    return input;
  }

  private stepButton(label: string, title: string, delta: number): HTMLButtonElement {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.textContent = label;
    btn.title = title;
    btn.style.cssText = STEP_BTN_CSS;
    btn.dataset.action = delta < 0 ? "fontSizeDown" : "fontSizeUp";
    btn.addEventListener("click", () => {
      // The store clamps too; clamping here keeps the pane from firing a
      // pointless write at the bound.
      const next = this.store.get().fontSize + delta;
      if (next < FONT_SIZE_MIN || next > FONT_SIZE_MAX) return;
      void this.store.update({ fontSize: next });
    });
    return btn;
  }

  // --- opening files -------------------------------------------------------

  /** The picker shows the preset whose template is stored, System default
   *  for an empty template, and Custom for anything else (or once Custom was
   *  picked). The field is left alone while it is being edited. */
  private syncEditor(template: string): void {
    if (document.activeElement !== this.editorTemplate) this.editorTemplate.value = template;
    const preset = EDITOR_PRESETS.findIndex((p) => p.template === template);
    if (this.editorCustom) this.editorSelect.value = EDITOR_CUSTOM;
    else if (template === "") this.editorSelect.value = EDITOR_DEFAULT;
    else if (preset >= 0) this.editorSelect.value = `${EDITOR_PRESET}${preset}`;
    else this.editorSelect.value = EDITOR_CUSTOM;
  }

  /** A picker choice: System default and the presets store their template
   *  at once; Custom keeps the current template and hands focus to the field. */
  private pickEditor(choice: string): void {
    if (choice === EDITOR_CUSTOM) {
      this.editorCustom = true;
      this.editorTemplate.focus();
      return;
    }
    this.editorCustom = false;
    const template =
      choice === EDITOR_DEFAULT ? "" : (EDITOR_PRESETS[Number(choice.slice(EDITOR_PRESET.length))]?.template ?? "");
    this.editorTemplate.value = template;
    void this.store.update({ editorCommand: template });
  }

  // --- shell profiles ------------------------------------------------------

  private syncProfiles(profiles: ShellProfile[]): void {
    const sig = profiles.map((p) => p.name).join("\u0000");
    if (sig !== this.profileSig) {
      this.profileSig = sig;
      this.buildProfileRows(profiles);
      return;
    }
    // Same profiles: refresh values in place, never touching the control the
    // user is currently editing.
    profiles.forEach((p, i) => {
      const refs = this.profileRows[i];
      if (!refs) return;
      if (document.activeElement !== refs.toggle) refs.toggle.checked = p.enabled;
      if (document.activeElement !== refs.name) refs.name.value = p.name;
      if (document.activeElement !== refs.command) refs.command.value = p.command;
    });
  }

  private buildProfileRows(profiles: ShellProfile[]): void {
    this.profileList.textContent = "";
    this.profileRows = [];
    profiles.forEach((p, index) => {
      const el = document.createElement("div");
      el.style.cssText = PROFILE_ROW_CSS;
      el.dataset.profile = p.name;

      const toggle = document.createElement("input");
      toggle.type = "checkbox";
      toggle.checked = p.enabled;
      toggle.title = "Offer this profile in the new-terminal menu";
      toggle.style.cssText = CHECKBOX_CSS;
      toggle.dataset.field = "enabled";
      toggle.addEventListener("change", () => {
        void this.patchProfile(index, { enabled: toggle.checked });
      });

      const name = document.createElement("input");
      name.type = "text";
      name.value = p.name;
      name.spellcheck = false;
      name.style.cssText = `${INPUT_CSS}flex:0 1 160px;`;
      name.dataset.field = "name";
      // Commit on `change` (blur/Enter), not on every keystroke: a per-
      // keystroke set_settings would write the config file once per character
      // and broadcast to every actor.
      name.addEventListener("change", () => {
        const value = name.value.trim();
        if (value === "") {
          name.value = this.store.get().shellProfiles[index]?.name ?? "";
          return;
        }
        void this.patchProfile(index, { name: value });
      });

      const command = document.createElement("input");
      command.type = "text";
      command.value = p.command;
      command.spellcheck = false;
      command.style.cssText = `${INPUT_CSS}flex:1 1 auto;`;
      command.dataset.field = "command";
      command.addEventListener("change", () => {
        const value = command.value.trim();
        if (value === "") {
          command.value = this.store.get().shellProfiles[index]?.command ?? "";
          return;
        }
        void this.patchProfile(index, { command: value });
      });

      const remove = document.createElement("button");
      remove.type = "button";
      remove.textContent = "×";
      remove.title = `Remove ${p.name}`;
      remove.style.cssText = SMALL_BTN_CSS;
      remove.dataset.action = "removeProfile";
      remove.addEventListener("click", () => void this.removeProfile(index));

      el.append(toggle, name, command, remove);
      this.profileList.appendChild(el);
      this.profileRows.push({ el, toggle, name, command });
    });
  }

  private patchProfile(index: number, patch: Partial<ShellProfile>): Promise<Settings> {
    const s = this.store.get();
    const profiles = s.shellProfiles;
    const prev = profiles[index];
    if (!prev) return Promise.resolve(s);
    profiles[index] = { ...prev, ...patch };
    const update: Partial<Settings> = { shellProfiles: profiles };
    // A rename must follow the exec-profile reference, or the runner silently
    // falls back to the builtin while the dropdown shows "(missing)".
    if (patch.name !== undefined && patch.name !== prev.name && s.defaultExecProfile === prev.name) {
      update.defaultExecProfile = patch.name;
    }
    return this.store.update(update);
  }

  /** Add the typed profile. Validation is exactly "both fields non-empty"
   *  — the command line itself is Rust's problem to resolve. */
  private async addProfile(): Promise<void> {
    const name = this.addName.value.trim();
    const command = this.addCommand.value.trim();
    if (name === "" || command === "") return;
    const profiles = this.store.get().shellProfiles;
    profiles.push({ name, command, enabled: true });
    this.addName.value = "";
    this.addCommand.value = "";
    await this.store.update({ shellProfiles: profiles });
  }

  private async removeProfile(index: number): Promise<void> {
    const profiles = this.store.get().shellProfiles;
    if (!profiles[index]) return;
    profiles.splice(index, 1);
    await this.store.update({ shellProfiles: profiles });
  }

  /** The execution-profile dropdown: the builtins plus every profile NAME
   *  (enabled or not — disabling a profile hides it from the new-terminal
   *  menu, it does not retire it as the chappa.yml runner). */
  private syncExecProfiles(s: Settings): void {
    const wanted: string[] = [...BUILTIN_EXEC_PROFILES, ...s.shellProfiles.map((p) => p.name)];
    // A stored value that names nothing we offer (a deleted profile) stays
    // visible as its own "(missing)" option — INSIDE the signature compare:
    // appended after it, the guard was permanently unequal and every store
    // notification tore down and rebuilt the select.
    const missing = !wanted.includes(s.defaultExecProfile);
    if (missing) wanted.push(s.defaultExecProfile);
    const current = [...this.execSelect.options].map((o) => o.value);
    if (current.join("\u0000") !== wanted.join("\u0000")) {
      this.execSelect.textContent = "";
      wanted.forEach((value, i) => {
        const opt = document.createElement("option");
        opt.value = value;
        opt.textContent = missing && i === wanted.length - 1 ? `${value} (missing)` : value;
        this.execSelect.appendChild(opt);
      });
    }
    this.execSelect.value = s.defaultExecProfile;
  }
}
