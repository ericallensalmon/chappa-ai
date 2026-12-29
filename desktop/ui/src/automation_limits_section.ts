// Settings ▸ Agents ▸ Automation: the limits automation runs go under, and
// keep-awake.
//
// These are plain settings, like every other on this page: they bound how
// many agents, how much memory, time and money automations the person
// approved may use, and raising one lets those automations do nothing else
// than before. Same house rules as the timer knobs: commit on change, adopt
// the value Rust returns (it clamps), no Save button.

import type { AutomationLimitsDto } from "./ipc";
import { AUTOMATION_LIMIT_RANGES, type Settings, type SettingsStore } from "./settings";
import type { Help } from "./field_help";
import { CHECKBOX_CSS, INPUT_CSS, settingsRow, settingsSection } from "./settings_widgets";

type NumberLimit = Exclude<keyof AutomationLimitsDto, "keepAwake">;

/** What the person types and how it is stored: dollars are typed, cents are
 *  stored. */
interface LimitField {
  label: string;
  key: NumberLimit;
  /** Stored value → shown value, and back. */
  scale: number;
  help: Help;
}

export const AUTOMATION_LIMIT_FIELDS: readonly LimitField[] = [
  {
    label: "Agents at once",
    key: "maxAgents",
    scale: 1,
    help: {
      line: "How many automation agents run at the same time, across every automation.",
      details: "A step that would start another waits until one finishes. Your own agents do not count.",
    },
  },
  {
    label: "Free memory floor (MB)",
    key: "minFreeMemoryMb",
    scale: 1,
    help: {
      line: "No automation step starts while less memory than this is free. 0 = no floor.",
      details: "Steps already running are not stopped; new ones wait until memory is free again.",
    },
  },
  {
    label: "Time per step (minutes)",
    key: "visitMinutes",
    scale: 1,
    help: {
      line: "A step that runs longer is stopped and its run set aside with the reason.",
      details: "Local models report no cost, so for them time is the cap that counts.",
    },
  },
  {
    label: "Time per run (minutes)",
    key: "runMinutes",
    scale: 1,
    help: {
      line: "How long the steps of one automation run may run in all.",
      details: "Time waiting for you or for a run window does not count.",
    },
  },
  {
    label: "Spend per run ($)",
    key: "runSpendCents",
    scale: 100,
    help: {
      line: "What one automation run's agents may cost, where their tool reports cost.",
      details: "A run that reaches it is stopped and set aside. Tools that report no cost are held to the time limits.",
    },
  },
  {
    label: "Spend per day ($)",
    key: "daySpendCents",
    scale: 100,
    help: {
      line: "What every automation run together may spend in one day (local time).",
      details: "Once reached, no new agent step starts until midnight.",
    },
  },
  {
    label: "Requests per service (per hour)",
    key: "requestsPerHour",
    scale: 1,
    help: {
      line: "Calls the app makes for automation steps to one service in an hour.",
      details: "Writes the steps make through a source count; what the sources read is limited by the sources.",
    },
  },
];

export const KEEP_AWAKE_HELP: Help = {
  line: "While automation runs have work, the machine does not fall asleep when idle.",
  details:
    "Held while a run is running, or queued and due in its run window. Released when no run is left, " +
    "when you stop all automations, and when the app exits. The display may still turn off.\n\n" +
    "It does not prevent sleep when you close the lid, choose Sleep yourself, or the battery runs low; nor on Linux " +
    "a desktop that suspends without asking the system. The Automation tab says so when the machine could not be kept awake.",
};

export interface AutomationLimitsSectionOptions {
  settings: SettingsStore;
}

export class AutomationLimitsSection {
  readonly element: HTMLDivElement;
  private readonly settings: SettingsStore;
  private readonly inputs: { input: HTMLInputElement; field: LimitField }[] = [];
  private readonly keepAwake: HTMLInputElement;
  private unsubscribe: (() => void) | null = null;

  constructor(opts: AutomationLimitsSectionOptions) {
    this.settings = opts.settings;
    this.element = document.createElement("div");
    this.element.className = "chappa-automation-limits-section";
    const section = settingsSection("AUTOMATION", {
      line: "Limits on what approved automations may use: agents, memory, time and money.",
      details:
        "They apply to every automation run, however it started. Raising one is an ordinary setting: it lets approved " +
        "automations do more of what they already do, never anything new.",
    });
    for (const field of AUTOMATION_LIMIT_FIELDS) {
      const [lo, hi] = AUTOMATION_LIMIT_RANGES[field.key];
      const input = document.createElement("input");
      input.type = "number";
      input.min = String(lo / field.scale);
      input.max = String(hi / field.scale);
      input.step = field.scale === 1 ? "1" : "0.01";
      input.style.cssText = `${INPUT_CSS}width:100px;`;
      input.dataset.setting = `automation.${field.key}`;
      input.addEventListener("change", () => {
        const n = Number(input.value);
        const current = this.settings.get().automation;
        if (input.value.trim() === "" || !Number.isFinite(n)) {
          input.value = shown(current[field.key], field.scale);
          return;
        }
        void this.settings.update({ automation: { ...current, [field.key]: Math.round(n * field.scale) } } as Partial<Settings>);
      });
      section.card.appendChild(settingsRow(field.label, input, field.help));
      this.inputs.push({ input, field });
    }
    this.keepAwake = document.createElement("input");
    this.keepAwake.type = "checkbox";
    this.keepAwake.dataset.setting = "automation.keepAwake";
    this.keepAwake.style.cssText = CHECKBOX_CSS;
    this.keepAwake.addEventListener("change", () => {
      const current = this.settings.get().automation;
      void this.settings.update({ automation: { ...current, keepAwake: this.keepAwake.checked } });
    });
    section.card.appendChild(settingsRow("Keep the machine awake for automation", this.keepAwake, KEEP_AWAKE_HELP));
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
   *  person is editing. */
  sync(s: Settings): void {
    for (const { input, field } of this.inputs) {
      if (document.activeElement !== input) input.value = shown(s.automation[field.key], field.scale);
    }
    this.keepAwake.checked = s.automation.keepAwake;
  }
}

function shown(stored: number, scale: number): string {
  return scale === 1 ? String(stored) : (stored / scale).toFixed(2);
}
