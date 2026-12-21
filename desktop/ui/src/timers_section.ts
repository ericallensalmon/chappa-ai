// The Timers tab of the settings pane: the five idle-timer knobs. A timer
// wakes an agent when a process's output goes quiet; these tune the idle rule
// (how long silence must last, how it is re-confirmed) and the delivery side
// (timeout, de-duplication, how long fired timers stay listed).
//
// Same house rules as every other setting: commit on change (never per
// keystroke — every write is a full-struct set_settings), adopt the value
// Rust returns so a clamp visibly snaps the field back, no Save button.

import {
  IDLE_THRESHOLD_MAX,
  IDLE_THRESHOLD_MIN,
  TIMER_CONFIRM_MAX,
  TIMER_CONFIRM_MIN,
  TIMER_DEDUPE_MAX,
  TIMER_DEDUPE_MIN,
  TIMER_DELIVERY_TIMEOUT_MAX,
  TIMER_DELIVERY_TIMEOUT_MIN,
  TIMER_RETENTION_HOURS_MAX,
  TIMER_RETENTION_HOURS_MIN,
  type Settings,
  type SettingsStore,
} from "./settings";
import type { Help } from "./field_help";
import { INPUT_CSS, settingsRow, settingsSection } from "./settings_widgets";

type TimerSetting =
  | "idleThresholdMs"
  | "timerConfirmMs"
  | "timerDeliveryTimeoutMs"
  | "timerDedupeMs"
  | "timerRetentionHours";

/** The five timer knobs, as one table — label, settings key, range,
 *  and the help under it. Ranges mirror `project_model::settings`; Rust clamps,
 *  so an out-of-range entry snaps back visibly. */
const TIMER_SETTINGS: readonly [string, TimerSetting, number, number, Help][] = [
  [
    "Idle threshold (ms)",
    "idleThresholdMs",
    IDLE_THRESHOLD_MIN,
    IDLE_THRESHOLD_MAX,
    {
      line: "How long a process must be silent before an idle timer calls it idle.",
      details: "Silent means no output bytes at all, whatever is drawn. A timer can override it with idle_ms.",
    },
  ],
  [
    "Fire-time confirm (ms)",
    "timerConfirmMs",
    TIMER_CONFIRM_MIN,
    TIMER_CONFIRM_MAX,
    {
      line: "An idle process must stay silent this much longer before the timer fires.",
      details:
        "Any output in that time re-arms the timer, so a flicker does not wake an agent. 0 fires on the first " +
        "observation.",
    },
  ],
  [
    "Delivery timeout (ms)",
    "timerDeliveryTimeoutMs",
    TIMER_DELIVERY_TIMEOUT_MIN,
    TIMER_DELIVERY_TIMEOUT_MAX,
    {
      line: "How long a fired timer waits for its target to be ready for input.",
      details: "After that it is recorded with delivered: false. The body is never silently dropped.",
    },
  ],
  [
    "Duplicate window (ms)",
    "timerDedupeMs",
    TIMER_DEDUPE_MIN,
    TIMER_DEDUPE_MAX,
    {
      line: "The same text for the same process within this time is typed only once. 0 = off.",
      details: "timer_list shows such a timer with coalesced_with.",
    },
  ],
  [
    "Fired-timer retention (h)",
    "timerRetentionHours",
    TIMER_RETENTION_HOURS_MIN,
    TIMER_RETENTION_HOURS_MAX,
    {
      line: "How long finished timers stay listed.",
      details:
        "Fired, cancelled and expired timers stay visible to timer_list(include_fired) with their delivery receipts.",
    },
  ],
];

export interface TimersSectionOptions {
  settings: SettingsStore;
}

export class TimersSection {
  readonly element: HTMLDivElement;
  private readonly settings: SettingsStore;
  private readonly inputs: { input: HTMLInputElement; key: TimerSetting }[] = [];
  private unsubscribe: (() => void) | null = null;

  constructor(opts: TimersSectionOptions) {
    this.settings = opts.settings;
    this.element = document.createElement("div");
    this.element.className = "chappa-timers-section";
    const section = settingsSection(
      "TIMERS",
      {
        line: "Idle timers wake an agent once a process has been quiet for long enough.",
        details: "These set what counts as quiet and how a fired timer is delivered.",
      },
    );
    for (const [label, key, min, max, why] of TIMER_SETTINGS) {
      const input = document.createElement("input");
      input.type = "number";
      input.min = String(min);
      input.max = String(max);
      input.style.cssText = `${INPUT_CSS}width:90px;`;
      input.dataset.setting = key;
      input.addEventListener("change", () => {
        const n = Number(input.value);
        if (!Number.isFinite(n)) {
          input.value = String(this.settings.get()[key]);
          return;
        }
        void this.settings.update({ [key]: n } as Partial<Settings>);
      });
      section.card.appendChild(settingsRow(label, input, why));
      this.inputs.push({ input, key });
    }
    this.element.appendChild(section.element);
    this.sync(this.settings.get());
  }

  /** Called by the pane on open: subscribe to the store. */
  activate(): void {
    this.unsubscribe?.();
    this.unsubscribe = this.settings.subscribe((s) => this.sync(s));
    this.sync(this.settings.get());
  }

  deactivate(): void {
    this.unsubscribe?.();
    this.unsubscribe = null;
  }

  dispose(): void {
    this.deactivate();
    this.element.remove();
  }

  /** Push the canonical values into the fields, never touching the one the
   *  user is editing. */
  sync(s: Settings): void {
    for (const { input, key } of this.inputs) {
      if (document.activeElement !== input) input.value = String(s[key]);
    }
  }
}
