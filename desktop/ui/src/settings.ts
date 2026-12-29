// Settings store. One tiny observable box around `get_settings` /
// `set_settings`, plus the pure helpers the UI and the panels share.
//
// House style: exported pure functions + a plain class (cf. railReducer /
// GlLru in app.ts). There is NO Save button anywhere — every control change
// calls `update()` immediately, and the value that lands in the store is the
// one Rust RETURNED (it clamps; the optimistic patch is never authoritative).
//
// Units, stated once:
//   scrollWheelSpeed  dimensionless multiplier, 1..=6 (TUI wheel only)
//   fontSize          CSS px, 10..=18
//   lineHeight        dimensionless multiplier, 1.0..=1.8 in 0.1 steps
//                     (cell height in CSS px = fontSize × lineHeight)
//   fontFamily        a BARE face name, never a stack — see terminalFontStack
//   minimumContrast   a WCAG contrast ratio, 1..=21 (1 = off, default 4.5)

import { cssFontFamily } from "./term/atlas";
import type { TextStyle } from "./term/renderer";
import * as ipc from "./ipc";
import { clampDensity, clampThemeChoice } from "./theme";
import { clampSidebarOrder, clampSidebarShows } from "./rail_split";
import {
  DEFAULT_SIDEBAR_WIDTH,
  clampNavBarPosition,
  clampSectionOrder,
  clampSidebarSide,
  clampSidebarWidth,
} from "./layout";

export type ShellProfile = ipc.ShellProfileDto;
export type Settings = ipc.SettingsDto;

/** The two faces we bundle (OFL). No system-font enumeration, ever: a face we
 *  don't ship can't be rasterized into the atlas. Head of the list is the
 *  default. */
export const BUNDLED_FONTS = ["Geist Mono", "JetBrains Mono"] as const;

/** CSS px. */
export const FONT_SIZE_MIN = 10;
export const FONT_SIZE_MAX = 18;

/** Dimensionless multiplier, TUI wheel only. */
export const WHEEL_SPEED_MIN = 1;
export const WHEEL_SPEED_MAX = 6;

/** The 1.0…1.8 line-height ladder (0.1 steps) the segmented picker offers.
 *  Built by hand rather than by float accumulation so every entry is an exact
 *  one-decimal value. */
export const LINE_HEIGHTS = [1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8] as const;

/** The glyph-sharpening steps, weakest first, and the coverage exponent
 *  each one applies in the GPU renderer's glyph shader. `strong` is the
 *  sharpest step; `medium` is the default, thinning light-on-dark text
 *  without washing out thin faces. */
export const TEXT_CONTRASTS = ["none", "light", "medium", "strong"] as const;
export const TEXT_CONTRAST_EXPONENT: Readonly<Record<ipc.TextContrast, number>> = Object.freeze({
  none: 1.0,
  light: 1.15,
  medium: 1.3,
  strong: 1.45,
});

/** The default sharpening step; must match `project_model`. */
export const DEFAULT_TEXT_CONTRAST: ipc.TextContrast = "medium";

/** A saved step loads as saved; anything else (an unreadable stored value)
 *  is the default, `medium`. */
export function clampTextContrast(v: unknown): ipc.TextContrast {
  return (TEXT_CONTRASTS as readonly unknown[]).includes(v) ? (v as ipc.TextContrast) : DEFAULT_TEXT_CONTRAST;
}

/** The minimum-contrast steps the picker offers: off, then the two WCAG
 *  thresholds for text (large, normal) and the enhanced one. */
export const MINIMUM_CONTRASTS = [1, 3, 4.5, 7] as const;
export const MINIMUM_CONTRAST_MIN = 1;
export const MINIMUM_CONTRAST_MAX = 21;
/** The default ratio: the WCAG AA threshold for body text, so dim program
 *  colours stay readable out of the box. Must match `project_model`. */
export const DEFAULT_MINIMUM_CONTRAST = 4.5;

/** Range-clamp a minimum contrast; a saved 1 stays off, anything
 *  non-numeric (an unreadable stored value) is the default. Off-step
 *  values in range round-trip, like the line height. */
export function clampMinimumContrast(v: unknown): number {
  const n = typeof v === "number" && Number.isFinite(v) ? v : NaN;
  if (Number.isNaN(n)) return DEFAULT_MINIMUM_CONTRAST;
  return n < MINIMUM_CONTRAST_MIN ? MINIMUM_CONTRAST_MIN : n > MINIMUM_CONTRAST_MAX ? MINIMUM_CONTRAST_MAX : n;
}

/** The picker step closest to `v` (display only; the store keeps `v`). */
export function nearestMinimumContrast(v: number): number {
  let best = MINIMUM_CONTRASTS[0] as number;
  for (const c of MINIMUM_CONTRASTS) {
    if (Math.abs(c - v) < Math.abs(best - v)) best = c;
  }
  return best;
}

/** What the renderers need from the text-contrast settings. */
export function textStyleOf(s: Pick<Settings, "textContrast" | "minimumContrast">): TextStyle {
  return {
    coverageExponent: TEXT_CONTRAST_EXPONENT[clampTextContrast(s.textContrast)],
    minimumContrast: clampMinimumContrast(s.minimumContrast),
  };
}

/** The 1x…6x ladder the scroll-speed picker offers. */
export const WHEEL_SPEEDS = [1, 2, 3, 4, 5, 6] as const;

/** Builtin execution profiles (the runner): the shell that runs a
 *  chappa.yml `command` line when no shell profile is named. Both are offered
 *  regardless of platform — the webview can't read the OS reliably and Rust
 *  owns the platform default anyway. */
export const BUILTIN_EXEC_PROFILES = ["cmd", "sh"] as const;

/** The agent ready-gate quiet window (ms) and the bridge stale
 *  threshold (s). Ranges mirror `project_model::settings`. */
export const AGENT_READY_QUIET_MIN = 250;
export const AGENT_READY_QUIET_MAX = 5000;
export const AGENT_READY_MAX_WAIT_MIN = 1000;
export const AGENT_READY_MAX_WAIT_MAX = 20000;
export const AGENT_STALE_AFTER_MIN = 30;
export const AGENT_STALE_AFTER_MAX = 86400;

/** The timer knobs. Ranges mirror `project_model::settings` exactly —
 *  Rust is still the authority; these exist so the pane clamps visibly and so
 *  the store behaves outside Tauri. */
export const IDLE_THRESHOLD_MIN = 1000;
export const IDLE_THRESHOLD_MAX = 3600000;
export const TIMER_CONFIRM_MIN = 0;
export const TIMER_CONFIRM_MAX = 600000;
export const TIMER_DELIVERY_TIMEOUT_MIN = 1000;
export const TIMER_DELIVERY_TIMEOUT_MAX = 300000;
export const TIMER_DEDUPE_MIN = 0;
export const TIMER_DEDUPE_MAX = 600000;
export const TIMER_RETENTION_HOURS_MIN = 1;
export const TIMER_RETENTION_HOURS_MAX = 720;

/** The stop grace periods (whole seconds). Range mirrors
 *  `project_model::settings::STOP_GRACE_S_RANGE`. */
export const STOP_GRACE_MIN = 0;
export const STOP_GRACE_MAX = 60;

/** How many rows the ACTIVE list has room for. Range mirrors
 *  `project_model::settings::ACTIVE_ROWS_RANGE`. */
export const ACTIVE_ROWS_MIN = 2;
export const ACTIVE_ROWS_MAX = 20;
/** The row counts the Appearance picker offers. */
export const ACTIVE_ROW_CHOICES = [3, 5, 8, 12] as const;

/** The automation limits: ranges and defaults mirror
 *  `project_model::automation_limits`. Rust clamps; these keep the pane and
 *  the store honest outside Tauri. */
export const AUTOMATION_LIMIT_RANGES: Readonly<Record<Exclude<keyof ipc.AutomationLimitsDto, "keepAwake">, readonly [number, number]>> = Object.freeze({
  maxAgents: [1, 16],
  minFreeMemoryMb: [0, 262144],
  visitMinutes: [1, 1440],
  runMinutes: [1, 10080],
  runSpendCents: [1, 10000000],
  daySpendCents: [1, 10000000],
  requestsPerHour: [1, 10000],
});

export function defaultAutomationLimits(): ipc.AutomationLimitsDto {
  return {
    maxAgents: 2,
    minFreeMemoryMb: 1024,
    visitMinutes: 60,
    runMinutes: 240,
    runSpendCents: 500,
    daySpendCents: 2000,
    requestsPerHour: 60,
    keepAwake: false,
  };
}

/** Each limit inside its range, each on its own: one bad value falls back
 *  to its default without touching the others. Keep-awake is on only when
 *  it is exactly `true`. */
export function clampAutomationLimits(v: unknown): ipc.AutomationLimitsDto {
  const d = defaultAutomationLimits();
  const raw = (v && typeof v === "object" ? v : {}) as Partial<Record<keyof ipc.AutomationLimitsDto, unknown>>;
  const out = { ...d, keepAwake: raw.keepAwake === true };
  for (const key of Object.keys(AUTOMATION_LIMIT_RANGES) as (keyof typeof AUTOMATION_LIMIT_RANGES)[]) {
    const [lo, hi] = AUTOMATION_LIMIT_RANGES[key];
    out[key] = clampInt(raw[key], lo, hi, d[key]);
  }
  return out;
}

/** The two command activity notices, in picker order. */
export const ACTIVITY_NOTICES = ["prompts", "output"] as const;

/** Anything but "output" is the default, "prompts" (mirrors Rust). */
export function clampActivityNotice(v: unknown): ipc.ActivityNotice {
  return v === "output" ? "output" : "prompts";
}

/** The frontend's mirror of the Rust defaults. Used before `load()` resolves
 *  and outside Tauri (dev in a plain browser, vitest). Shell profiles start
 *  EMPTY here: their platform defaults are resolved Rust-side (PowerShell /
 *  Command Prompt / Git Bash on Windows, `$SHELL` on unix) and the webview
 *  must not invent shell command lines it cannot verify. */
export function defaultSettings(): Settings {
  return {
    copyOnSelect: false,
    // Both TRUE on purpose — the same deliberate upgrade behavior
    // Rust ships (a settings.json that never mentions the field must gain
    // paste-on-^V / copy-only-^C, not keep the legacy passthrough).
    ctrlVPastes: true,
    ctrlCCopyOnly: true,
    optionAsMeta: false,
    closeSuccessfulJobPanes: true,
    scrollWheelSpeed: 3,
    fontSize: 14,
    fontFamily: BUNDLED_FONTS[0],
    lineHeight: 1.2,
    // The middle sharpening step and the WCAG AA text ratio (matches
    // `project_model`).
    textContrast: DEFAULT_TEXT_CONTRAST,
    minimumContrast: DEFAULT_MINIMUM_CONTRAST,
    syntheticPromptMarks: false,
    shellProfiles: [],
    defaultExecProfile: "cmd",
    agentReadyQuietMs: 750,
    agentReadyMaxWaitMs: 5000,
    agentStaleAfterS: 900,
    idleThresholdMs: 120000,
    timerConfirmMs: 5000,
    timerDeliveryTimeoutMs: 30000,
    timerDedupeMs: 5000,
    timerRetentionHours: 24,
    // On by default — orphans of a hard restart / mid-close docker
    // hiccup are exactly the leak this reaps (matches `project_model`).
    agentReapOrphans: true,
    agentMcp: true,
    mcpGroupsOff: [],
    // Ask by default: terminal output must not replace the clipboard
    // unseen, but tools that use OSC 52 on purpose keep working after one
    // confirmation (matches `project_model`).
    clipboardWrites: "ask",
    // Starting the app opens nothing on its own (matches `project_model`).
    atLaunch: "nothing",
    // Empty = the OS default handler (matches `project_model`).
    editorCommand: "",
    // Automatic: on when gitleaks is installed (matches `project_model`).
    secretScanBeforeAgents: null,
    secretScanPolicy: "block-agents",
    secretScanProgram: "",
    secretScanConfig: "",
    // Not chosen yet: the first Create project asks (matches `project_model`).
    workItemFolder: "",
    // Today's look (matches `project_model`).
    theme: "dark",
    density: "comfortable",
    // The build's default theme if it has one, else `theme`.
    themeName: "",
    // A command 3 s, a job's pane 10 s, a restart 1 s (matches
    // `project_model`).
    commandStopGraceS: 3,
    jobStopGraceS: 10,
    restartStopGraceS: 1,
    // Five rows, and commands notice prompts rather than every line of
    // output (matches `project_model`).
    activeRows: 5,
    commandActivityNotice: "prompts",
    // Both sidebar parts, projects on top (matches `project_model`).
    sidebarShows: "both",
    sidebarOrder: "projects-first",
    sidebarHideIdleProjects: true,
    // Icon bar and sidebar on the left, the sidebar at its built-in width
    // and section order (matches `project_model`).
    navBarPosition: "left",
    sidebarSide: "left",
    sidebarWidth: DEFAULT_SIDEBAR_WIDTH,
    sidebarSectionOrder: [],
    // Two agents at once, a 1 GB memory floor, an hour a step, four hours
    // a run, $5 a run and $20 a day; keep-awake off (matches
    // `project_model`).
    automation: defaultAutomationLimits(),
  };
}

/** The two secret-scan policies, in picker order. */
export const SECRET_SCAN_POLICIES = ["warn", "block-agents"] as const;

/** Anything but a known policy is the default: a hand-edited or newer value
 *  must never fall through to `warn`. */
export function clampSecretScanPolicy(v: unknown): ipc.SecretScanPolicy {
  return (SECRET_SCAN_POLICIES as readonly unknown[]).includes(v) ? (v as ipc.SecretScanPolicy) : "block-agents";
}

/** `true` / `false` stay; anything else (null, a string) is automatic. */
export function clampTristate(v: unknown): boolean | null {
  return typeof v === "boolean" ? v : null;
}

/** The editor picker's presets. A UI convenience only: choosing one fills
 *  the template field, and the stored value is always the template string.
 *  Each command-line launcher accepts `path:line:col`. */
export const EDITOR_PRESETS: ReadonlyArray<{ label: string; template: string }> = [
  { label: "VS Code", template: "code --goto {path}:{line}:{col}" },
  { label: "Cursor", template: "cursor --goto {path}:{line}:{col}" },
  { label: "Zed", template: "zed {path}:{line}:{col}" },
  { label: "Sublime Text", template: "subl {path}:{line}:{col}" },
];

/** A template as stored: trimmed, and anything but a string is empty (the
 *  OS default). */
export function clampEditorCommand(v: unknown): string {
  return typeof v === "string" ? v.trim() : "";
}

/** Longest config path kept (matches `project_model`): a longer one is
 *  dropped, never cut short into another path. */
export const SECRET_SCAN_CONFIG_MAX_CHARS = 4096;

/** A config path: trimmed text, or empty when it is not text or too long. */
export function clampConfigPath(v: unknown): string {
  const t = typeof v === "string" ? v.trim() : "";
  return [...t].length > SECRET_SCAN_CONFIG_MAX_CHARS ? "" : t;
}

/** The three clipboard-write modes, in picker order. */
export const CLIPBOARD_WRITES_MODES = ["off", "ask", "allow"] as const;

/** Anything but a known mode is the default — a hand-edited or newer
 *  value must never fall through to "allow". */
export function clampClipboardWrites(v: unknown): ipc.ClipboardWritesMode {
  return (CLIPBOARD_WRITES_MODES as readonly unknown[]).includes(v)
    ? (v as ipc.ClipboardWritesMode)
    : "ask";
}

/** The three launch behaviours, in picker order. */
export const AT_LAUNCH_MODES = ["nothing", "select-last", "reopen-last"] as const;

/** Anything but a known mode is "nothing": a hand-edited or newer value must
 *  never start a project on its own. */
export function clampAtLaunch(v: unknown): ipc.AtLaunchMode {
  return (AT_LAUNCH_MODES as readonly unknown[]).includes(v) ? (v as ipc.AtLaunchMode) : "nothing";
}

function clampInt(v: unknown, lo: number, hi: number, fallback: number): number {
  const n = typeof v === "number" && Number.isFinite(v) ? Math.round(v) : NaN;
  if (Number.isNaN(n)) return fallback;
  return n < lo ? lo : n > hi ? hi : n;
}

/**
 * Range-clamp a line height to [1.0, 1.8]. The 0.1 step is a UI affordance,
 * NOT a validation rule (Rust: "arbitrary in-range floats round-trip
 * untouched") — snapping here would silently rewrite a hand-edited 1.25 the
 * next time any other setting changed, since every write sends the full
 * struct. {@link nearestLineHeight} is what the picker uses for display.
 */
function clampLineHeight(v: unknown, fallback: number): number {
  const n = typeof v === "number" && Number.isFinite(v) ? v : NaN;
  if (Number.isNaN(n)) return fallback;
  return n < 1.0 ? 1.0 : n > 1.8 ? 1.8 : n;
}

/** The ladder entry closest to `v` — the segmented picker can only show one of
 *  its own options, so an off-step stored value displays as its neighbour
 *  while the store keeps the exact number. */
export function nearestLineHeight(v: number): number {
  let best = LINE_HEIGHTS[0] as number;
  for (const h of LINE_HEIGHTS) {
    if (Math.abs(h - v) < Math.abs(best - v)) best = h;
  }
  return best;
}

/**
 * Range/shape guard for a settings value of unknown provenance. Rust is the
 * authority — this exists so the store still behaves outside Tauri and so a
 * malformed payload can never poison the font pipeline (a NaN font size
 * silently zeroes the grid). Boundary regime: values ON the limits pass
 * through untouched, values outside snap to the nearest limit, and anything
 * non-numeric falls back per field.
 */
export function clampSettings(raw: Partial<Settings> | null | undefined): Settings {
  const d = defaultSettings();
  const s = raw ?? {};
  const profiles = Array.isArray(s.shellProfiles)
    ? s.shellProfiles
        .filter((p) => p && typeof p.name === "string" && p.name.trim() !== "")
        .map((p) => ({
          name: p.name,
          command: typeof p.command === "string" ? p.command : "",
          enabled: p.enabled !== false,
        }))
    : d.shellProfiles;
  const family =
    typeof s.fontFamily === "string" && (BUNDLED_FONTS as readonly string[]).includes(s.fontFamily)
      ? s.fontFamily
      : d.fontFamily;
  return {
    copyOnSelect: s.copyOnSelect === true,
    // Defaults TRUE, so the per-field fallback is "treat everything
    // but an explicit false as the default" — the mirror image of
    // `copyOnSelect === true` above. A missing key or a garbage value
    // (hand-edited file) lands on the TRUE default, never on the legacy
    // passthrough.
    ctrlVPastes: s.ctrlVPastes !== false,
    ctrlCCopyOnly: s.ctrlCCopyOnly !== false,
    // Off unless explicitly on: Option keeps typing characters.
    optionAsMeta: s.optionAsMeta === true,
    // On unless explicitly off, like Rust's default.
    closeSuccessfulJobPanes: s.closeSuccessfulJobPanes !== false,
    scrollWheelSpeed: clampInt(s.scrollWheelSpeed, WHEEL_SPEED_MIN, WHEEL_SPEED_MAX, d.scrollWheelSpeed),
    fontSize: clampInt(s.fontSize, FONT_SIZE_MIN, FONT_SIZE_MAX, d.fontSize),
    fontFamily: family,
    lineHeight: clampLineHeight(s.lineHeight, d.lineHeight),
    textContrast: clampTextContrast(s.textContrast),
    minimumContrast: clampMinimumContrast(s.minimumContrast),
    syntheticPromptMarks: s.syntheticPromptMarks === true,
    shellProfiles: profiles,
    defaultExecProfile:
      typeof s.defaultExecProfile === "string" && s.defaultExecProfile !== ""
        ? s.defaultExecProfile
        : d.defaultExecProfile,
    agentReadyQuietMs: clampInt(
      s.agentReadyQuietMs,
      AGENT_READY_QUIET_MIN,
      AGENT_READY_QUIET_MAX,
      d.agentReadyQuietMs,
    ),
    agentReadyMaxWaitMs: clampInt(
      s.agentReadyMaxWaitMs,
      AGENT_READY_MAX_WAIT_MIN,
      AGENT_READY_MAX_WAIT_MAX,
      d.agentReadyMaxWaitMs,
    ),
    agentStaleAfterS: clampInt(
      s.agentStaleAfterS,
      AGENT_STALE_AFTER_MIN,
      AGENT_STALE_AFTER_MAX,
      d.agentStaleAfterS,
    ),
    idleThresholdMs: clampInt(s.idleThresholdMs, IDLE_THRESHOLD_MIN, IDLE_THRESHOLD_MAX, d.idleThresholdMs),
    timerConfirmMs: clampInt(s.timerConfirmMs, TIMER_CONFIRM_MIN, TIMER_CONFIRM_MAX, d.timerConfirmMs),
    timerDeliveryTimeoutMs: clampInt(
      s.timerDeliveryTimeoutMs,
      TIMER_DELIVERY_TIMEOUT_MIN,
      TIMER_DELIVERY_TIMEOUT_MAX,
      d.timerDeliveryTimeoutMs,
    ),
    timerDedupeMs: clampInt(s.timerDedupeMs, TIMER_DEDUPE_MIN, TIMER_DEDUPE_MAX, d.timerDedupeMs),
    timerRetentionHours: clampInt(
      s.timerRetentionHours,
      TIMER_RETENTION_HOURS_MIN,
      TIMER_RETENTION_HOURS_MAX,
      d.timerRetentionHours,
    ),
    // Default TRUE — a missing/garbage value lands on the ON
    // default, mirroring the ctrl-v/ctrl-c deliberate-upgrade shape.
    agentReapOrphans: s.agentReapOrphans !== false,
    agentMcp: s.agentMcp !== false,
    mcpGroupsOff: Array.isArray(s.mcpGroupsOff) ? s.mcpGroupsOff.filter((g) => typeof g === "string") : [],
    clipboardWrites: clampClipboardWrites(s.clipboardWrites),
    atLaunch: clampAtLaunch(s.atLaunch),
    editorCommand: clampEditorCommand(s.editorCommand),
    secretScanBeforeAgents: clampTristate(s.secretScanBeforeAgents),
    secretScanPolicy: clampSecretScanPolicy(s.secretScanPolicy),
    secretScanProgram: clampEditorCommand(s.secretScanProgram),
    secretScanConfig: clampConfigPath(s.secretScanConfig),
    workItemFolder: clampConfigPath(s.workItemFolder),
    theme: clampThemeChoice(s.theme),
    density: clampDensity(s.density),
    themeName: clampThemeName(s.themeName),
    commandStopGraceS: clampInt(s.commandStopGraceS, STOP_GRACE_MIN, STOP_GRACE_MAX, d.commandStopGraceS),
    jobStopGraceS: clampInt(s.jobStopGraceS, STOP_GRACE_MIN, STOP_GRACE_MAX, d.jobStopGraceS),
    restartStopGraceS: clampInt(s.restartStopGraceS, STOP_GRACE_MIN, STOP_GRACE_MAX, d.restartStopGraceS),
    activeRows: clampInt(s.activeRows, ACTIVE_ROWS_MIN, ACTIVE_ROWS_MAX, d.activeRows),
    commandActivityNotice: clampActivityNotice(s.commandActivityNotice),
    sidebarShows: clampSidebarShows(s.sidebarShows),
    sidebarOrder: clampSidebarOrder(s.sidebarOrder),
    // Default TRUE: only an explicit false brings the idle rows back.
    sidebarHideIdleProjects: s.sidebarHideIdleProjects !== false,
    navBarPosition: clampNavBarPosition(s.navBarPosition),
    sidebarSide: clampSidebarSide(s.sidebarSide),
    sidebarWidth: clampSidebarWidth(s.sidebarWidth),
    sidebarSectionOrder: clampSectionOrder(s.sidebarSectionOrder),
    automation: clampAutomationLimits(s.automation),
  };
}

/** A `themeName` the app can mean (mirrors `project_model`); anything else
 *  is "", the default. */
export function clampThemeName(v: unknown): string {
  if (typeof v !== "string") return "";
  if (v === "" || v === "builtin" || v === "app") return v;
  const name = v.startsWith("user:") ? v.slice(5) : null;
  if (name === null || name === "" || [...name].length > 64 || name.startsWith(".")) return "";
  if ([...name].some((c) => c.charCodeAt(0) < 0x20 || c.charCodeAt(0) === 0x7f || "/\\:".includes(c))) return "";
  return v;
}

/**
 * The CSS `font-family` value for a terminal: the chosen face first, then the
 * other bundled face, then the generic `monospace`.
 *
 * The stored setting is a BARE face name; every bare name goes through
 * `cssFontFamily` (which quotes it), while `monospace` stays unquoted — a
 * quoted "monospace" would be a family lookup, not the generic keyword. A
 * value that ALREADY carries a comma or a quote is treated as a complete
 * stack and passed through untouched: re-quoting a stack makes the whole
 * declaration invalid CSS, which the engine silently drops (seen on the host:
 * cells measured in the body's proportional font).
 */
export function terminalFontStack(family: string): string {
  if (/[,"']/.test(family)) return family;
  const rest = BUNDLED_FONTS.filter((f) => f !== family);
  return [family, ...rest].map(cssFontFamily).concat("monospace").join(", ");
}

/** The IPC seam the store talks to; tests inject a fake. */
export interface SettingsApi {
  getSettings(): Promise<Settings>;
  setSettings(settings: Settings): Promise<Settings>;
}

/** The real adapter. Outside Tauri (plain browser, vitest) it degrades to the
 *  frontend defaults + local clamping so the UI is still drivable. */
export const tauriSettingsApi: SettingsApi = {
  getSettings: () => (ipc.inTauri() ? ipc.getSettings() : Promise.resolve(defaultSettings())),
  setSettings: (s) => (ipc.inTauri() ? ipc.setSettings(s) : Promise.resolve(clampSettings(s))),
};

/**
 * The observable box. `load()` once at boot; every control change calls
 * `update(patch)`, which merges, sends the FULL struct, and adopts whatever
 * Rust hands back before notifying subscribers.
 */
export class SettingsStore {
  private current: Settings = defaultSettings();
  /** False until a `load()` has actually succeeded. Guards `update()`: with
   *  only frontend defaults as the merge base, a full-struct write would
   *  overwrite the user's real settings.json with defaults+patch. */
  private loaded = false;
  private readonly subs = new Set<(s: Settings) => void>();

  constructor(private readonly api: SettingsApi = tauriSettingsApi) {}

  /** The current canonical settings (a copy — subscribers must not mutate the
   *  store's own object). */
  get(): Settings {
    return {
      ...this.current,
      shellProfiles: this.current.shellProfiles.map((p) => ({ ...p })),
      sidebarSectionOrder: [...this.current.sidebarSectionOrder],
      automation: { ...this.current.automation },
    };
  }

  /** Boot load. A failure (not in Tauri, config unreadable) is not an error:
   *  the defaults stand and the app runs. */
  async load(): Promise<Settings> {
    try {
      this.current = clampSettings(await this.api.getSettings());
      this.loaded = true;
    } catch {
      this.current = defaultSettings();
    }
    this.notify();
    return this.get();
  }

  /**
   * Merge `patch`, persist the full struct, adopt the RETURNED canonical
   * value, notify. On an IPC failure the store keeps its previous value (a
   * rejected write must not leave the UI showing a setting that isn't stored).
   */
  async update(patch: Partial<Settings>): Promise<Settings> {
    // A failed boot load left the merge base on frontend defaults; re-fetch
    // the stored truth first so this write cannot flatten the user's real
    // settings.json into defaults+patch (review finding).
    if (!this.loaded) await this.load();
    const merged = clampSettings({ ...this.current, ...patch });
    try {
      this.current = clampSettings(await this.api.setSettings(merged));
    } catch {
      // The browser already flipped the control before the write failed —
      // re-broadcast the surviving canonical value so the pane snaps back
      // instead of showing a setting that isn't stored.
      this.notify();
      return this.get();
    }
    this.notify();
    return this.get();
  }

  /** Subscribe to canonical-value changes. Returns the unsubscribe fn. */
  subscribe(fn: (s: Settings) => void): () => void {
    this.subs.add(fn);
    return () => {
      this.subs.delete(fn);
    };
  }

  private notify(): void {
    const snapshot = this.get();
    for (const fn of [...this.subs]) fn(snapshot);
  }
}

/** The app-wide instance. Tests build their own `SettingsStore` with a fake
 *  api; App/TerminalPanel take one via options and default to this. */
export const settingsStore = new SettingsStore();
