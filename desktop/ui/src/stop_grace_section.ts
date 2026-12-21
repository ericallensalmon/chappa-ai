// The "Stopping programs" section of Settings ▸ Terminal: how long a program
// gets to stop on its own before whatever it started is killed, one field
// per kind of stop. A stop sends Ctrl+C first (so a dev server can remove
// its lock files and let go of its port), and at the end of this period
// kills everything the run started. Force stop always skips what is left.
//
// Same house rules as every other setting: commit on change (never per
// keystroke), adopt the value Rust returns so a clamp visibly snaps the
// field back, no Save button.

import { STOP_GRACE_MAX, STOP_GRACE_MIN, type Settings, type SettingsStore } from "./settings";
import type { Help } from "./field_help";
import { INPUT_CSS, settingsRow, settingsSection } from "./settings_widgets";

export type StopGraceSetting = "commandStopGraceS" | "jobStopGraceS" | "restartStopGraceS";

/** Label, settings key and the help under it. */
const STOP_GRACE_SETTINGS: readonly [string, StopGraceSetting, Help][] = [
  [
    "Commands (s)",
    "commandStopGraceS",
    {
      line: "The time a command gets after Stop.",
      details: "A command's own stop_grace in chappa.yml takes its place for that command.",
    },
  ],
  [
    "Stack job panes (s)",
    "jobStopGraceS",
    {
      line: "The time a job gets when its pane is closed or it is cancelled.",
      details: "A job runner takes Ctrl+C as its cancel and undoes what it half-made, which can take a while.",
    },
  ],
  [
    "Restart on change (s)",
    "restartStopGraceS",
    {
      line: "The time the old run gets when a file change or automatic restart replaces it.",
      details: "Keep it short: you are waiting for the new run.",
    },
  ],
];

export class StopGraceSection {
  readonly element: HTMLElement;
  private readonly inputs: { input: HTMLInputElement; key: StopGraceSetting }[] = [];

  constructor(private readonly store: SettingsStore) {
    const section = settingsSection(
      "Stopping programs",
      {
        line: "The time a program gets to stop on its own before it is killed.",
        details:
          "It gets Ctrl+C, and whatever it started is killed at the end of this time. 0 stops at once, without " +
          `Ctrl+C; at most ${STOP_GRACE_MAX} seconds. Force stop always skips the rest.`,
      },
    );
    for (const [label, key, why] of STOP_GRACE_SETTINGS) {
      const input = document.createElement("input");
      input.type = "number";
      input.min = String(STOP_GRACE_MIN);
      input.max = String(STOP_GRACE_MAX);
      input.step = "1";
      input.style.cssText = `${INPUT_CSS}width:70px;`;
      input.dataset.setting = key;
      input.addEventListener("change", () => {
        const n = Number(input.value);
        if (input.value.trim() === "" || !Number.isFinite(n)) {
          input.value = String(this.store.get()[key]);
          return;
        }
        void this.store.update({ [key]: n } as Partial<Settings>);
      });
      section.card.appendChild(settingsRow(label, input, why));
      this.inputs.push({ input, key });
    }
    this.element = section.element;
  }

  /** Push the canonical values into the fields, never touching the one the
   *  person is editing. */
  sync(s: Settings): void {
    for (const { input, key } of this.inputs) {
      if (document.activeElement !== input) input.value = String(s[key]);
    }
  }
}
