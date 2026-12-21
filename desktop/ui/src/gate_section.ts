// Settings ▸ Security ▸ SECURITY KEY: the physical-confirmation gate.
//
// Shows whether the gate is on (and since when it is off), the registered
// keys (add and remove each need a touch of a registered key), the touch
// window, "Require a security key", when to ask for the key's PIN, and
// what the gate does not cover.
// Every change here goes through Rust, which asks the system dialog itself;
// disabling, removing a key and changing the security-key requirement also
// wait out a short countdown after the touch, with Cancel.

import { FieldHelp, type HelpText } from "./field_help";
import * as ipc from "./ipc";
import { secureStatusCss } from "./security_palette";
import {
  TOUCH_PROMPT,
  UNATTESTED_TEXT,
  UNPROTECTED_TEXT,
  adminHelp,
  changePromptOf,
  choiceLabel,
  setupChoices,
  withHold,
} from "./touch_gate";
import type { SetupChoice } from "./touch_gate";
import { CHECKBOX_CSS, SELECT_CSS, SMALL_BTN_CSS, hint, settingsBlock, settingsGroup, settingsRow, settingsSection } from "./settings_widgets";

/** The touch window choices (minutes; 0 = off). */
export const WINDOW_CHOICES = [0, 1, 5, 10, 15] as const;

/** What the gate does not cover, said plainly. */
export const RESIDUAL_TEXT =
  "What this does not stop: anything running as you can replace a per-user install of the app (install it " +
  "for all users to prevent that) or inject into the running app; and an agent that can click for you can " +
  "press Approve, after which Windows Hello face recognition approves without a deliberate act — require a " +
  "security key to close that. On macOS, Touch ID keys have no vendor attestation: the app checks on this Mac " +
  "that the key is in the Secure Enclave and needs you to sign, but a program running as you can write a " +
  "fresh gate state around a Secure Enclave key of its own; the status above then shows a new date. The app " +
  "never takes a typed secret in its own window (no passphrase): a security key's PIN goes only into the " +
  "system's dialog, and the touch is the proof.";

/** The PIN setting's choices. */
export const PIN_CHOICES = [
  { value: "security-changes", label: "Only for security changes" },
  { value: "always", label: "Always" },
] as const;

/** What the PIN setting does, said for this platform. Pure. */
export function pinText(platform: ipc.GateStatusDto["platform"] | undefined): string {
  const base =
    "Everyday approvals (trusting a project, source, stack or a folder's agent files, acknowledging findings, " +
    "approving a push, a call, a job, a stack action or a move) take a touch of the security key.\n\n" +
    "Security changes (letting agents or jobs reach further: outside services and their credentials, tool " +
    "arguments, host jobs and folders, registries, model servers; the agent files settings; the reviewer's " +
    "endpoint and policy; and changing this gate) also ask for the key's PIN, in the system's dialog.\n\n" +
    "\"Always\" asks for the PIN every time; decisions approved with a touch only are then asked again. Going " +
    "back to \"Only for security changes\" is itself a security change.";
  if (platform === "windows") return `${base}\n\nWindows Hello always verifies you, whichever is chosen.`;
  if (platform === "macos") return `${base}\n\nTouch ID always verifies you, whichever is chosen.`;
  if (platform === "linux")
    return `${base}\n\nOn Linux the app asks security keys for a touch only, so this setting does not change what you are asked.`;
  return base;
}

/** The PIN row's help. On Linux the visible line says the setting changes
 *  nothing there. Pure. */
export function pinHelp(platform: ipc.GateStatusDto["platform"] | undefined): HelpText {
  return {
    line:
      platform === "linux"
        ? "Has no effect on Linux: security keys are asked for a touch only."
        : "Without the PIN, whoever holds the key can approve everyday actions with a touch.",
    details: pinText(platform),
  };
}

/** The window's copy. */
export const WINDOW_HELP: HelpText = {
  line: "After one touch, more actions go through without one. An agent running as you can use that.",
  details:
    "Covers further destructive stack actions and person-only workflow moves you start in the app, on stacks the " +
    "app launched, for this long. Never covers acknowledgements, trusting content or changing this gate.",
};

/** The security-key requirement's copy. */
export const REQUIRE_TEXT =
  "Windows Hello face recognition needs no deliberate act: a glance approves whatever dialog is open. A " +
  "security key needs a touch, so it is the stronger choice. When on, only security keys approve.";
export const REQUIRE_HELP: HelpText = {
  line: "Off: a glance at Windows Hello can approve whatever dialog is open. On: only a key's touch.",
  details: REQUIRE_TEXT,
};

/** The platform's built-in authenticator, as people know it. Pure. */
export function builtInName(platform: ipc.GateStatusDto["platform"] | undefined): string {
  return platform === "macos" ? "Touch ID" : "Windows Hello";
}

/** What "Require a security key" turns away on this platform. Pure. */
export function requireLabel(platform: ipc.GateStatusDto["platform"] | undefined): string {
  if (platform === "linux") return "Require a security key";
  return `Require a security key (${builtInName(platform)} not accepted)`;
}

/** The status line. Pure. */
export function statusLine(s: ipc.GateStatusDto): string {
  const date = (secs: number | null) => (secs ? new Date(secs * 1000).toLocaleString() : "");
  switch (s.state) {
    case "unprotected":
      return `${UNPROTECTED_TEXT} (${s.policyPath ?? "machine-wide policy"}). Gated actions run without a touch.`;
    case "setup-required":
      return `Not set up: trusting projects and the other gated actions are locked. ${s.detail ?? ""}`.trim();
    case "on":
      return `On since ${date(s.since)}. ${s.keys.length} key${s.keys.length === 1 ? "" : "s"} registered.`;
    case "off":
      return `Gate off since ${date(s.since)}. Turning it on again registers a fresh key.`;
  }
}

/** The "Add" button's text for a setup choice. Pure. */
export function addKeyText(choice: SetupChoice, platform: ipc.GateStatusDto["platform"] | undefined): string {
  if (platform === "linux") return "Add a security key";
  if (platform === "windows") return choice.attachment === "platform" ? "Add Windows Hello" : "Add a security key";
  return "Add a key";
}

/** The label a key added by a setup choice gets. Pure. */
export function addKeyLabel(choice: SetupChoice, platform: ipc.GateStatusDto["platform"] | undefined): string {
  return choice.attachment === "platform" ? choiceLabel(choice, platform) : "Spare key";
}

/** A key's line. Pure. */
export function keyLine(k: ipc.GateKeyDto, platform?: ipc.GateStatusDto["platform"]): string {
  const kind =
    k.kind === "platform" ? builtInName(platform) : "security key";
  const proof = k.unattested ? " (no hardware proof)" : "";
  return `${k.label} — ${kind}${proof}, added ${new Date(k.added * 1000).toLocaleDateString()}`;
}

/** The line about a key without hardware proof: allowed by an
 *  administrator while it counts, or which keys stopped counting once that
 *  policy went away. Null when neither applies. Pure. */
export function unattestedLine(s: ipc.GateStatusDto): string | null {
  if (s.state !== "on" && s.state !== "off") return null;
  if (s.unattestedNotice) return `${UNATTESTED_TEXT}.`;
  const out = s.uncountedKeys ?? [];
  if (!out.length) return null;
  return (
    `Not counted: ${out.join(", ")} — a Windows Hello key without hardware proof counts only while an ` +
    "administrator's policy on this machine allows it."
  );
}

export class GateSection {
  readonly element: HTMLDivElement;
  private readonly status: HTMLDivElement;
  private readonly keys: HTMLDivElement;
  private readonly error: HTMLDivElement;
  private readonly unattested: HTMLDivElement;
  private readonly windowSelect: HTMLSelectElement;
  private readonly requireBox: HTMLInputElement;
  private readonly pinSelect: HTMLSelectElement;
  private readonly pinHelp: FieldHelp;
  private readonly setUp: HTMLButtonElement;
  private readonly setUpAlt: HTMLButtonElement;
  private readonly addKey: HTMLButtonElement;
  private readonly addKeyAlt: HTMLButtonElement;
  private readonly adminSlot: HTMLDivElement;
  private readonly requireLabel: HTMLElement | null;
  private readonly disable: HTMLButtonElement;
  private readonly controls: HTMLDivElement;
  private current: ipc.GateStatusDto | null = null;

  constructor() {
    this.element = document.createElement("div");
    this.element.className = "chappa-gate-section";
    const section = settingsSection(
      "SECURITY KEY",
      {
        line: "Actions that matter need a touch of your security key, Windows Hello or Touch ID.",
        details:
          "Among them: trusting a project, stack, source or a folder's agent files, acknowledging findings, " +
          "approving a push, removing data or restoring over it, and letting agents or jobs reach further (more " +
          "arguments, services, folders or hosts).",
      },
    );
    // The gate's state (on, off, Unprotected) and its errors are security
    // status lines: fixed palette, whatever the theme.
    this.status = hint("");
    this.status.style.cssText = secureStatusCss("plain");
    this.status.dataset.role = "gateStatus";
    this.error = hint("");
    this.error.style.cssText = secureStatusCss("notice");
    this.unattested = hint("");
    this.unattested.style.cssText = secureStatusCss("warn");
    this.unattested.dataset.role = "gateUnattested";
    this.unattested.style.display = "none";
    this.keys = document.createElement("div");
    this.keys.dataset.role = "gateKeys";
    // The platform's choices: the main one, and on Windows a security key
    // as the second (each its own system prompt).
    const choice = (i: number) => setupChoices(this.current?.platform)[i];
    const platform = () => this.current?.platform;
    const setUpWith = (i: number) => () =>
      this.run(() => ipc.gateSetup(choiceLabel(choice(i), platform()), choice(i).attachment));
    const addWith = (i: number) => () =>
      this.run(() => ipc.gateAddKey(addKeyLabel(choice(i), platform()), choice(i).attachment), this.changePrompt());
    this.setUp = this.button("Set up", "gateSetUp", setUpWith(0));
    this.setUpAlt = this.button("Use a security key", "gateSetUpAlt", setUpWith(1));
    this.addKey = this.button("Add a key", "gateAddKey", addWith(0));
    this.addKeyAlt = this.button("Add a security key", "gateAddKeyAlt", addWith(1));
    this.adminSlot = document.createElement("div");
    this.disable = this.button("Turn off", "gateDisable", () => {
      const prompt = this.changePrompt();
      void this.run(() => withHold("Turning the gate off", () => ipc.gateDisable(), undefined, prompt), prompt);
    });
    const buttons = document.createElement("div");
    buttons.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;";
    buttons.append(this.setUp, this.setUpAlt, this.addKey, this.addKeyAlt, this.disable);
    section.card.appendChild(settingsBlock(this.status, this.unattested, this.keys, buttons, this.error, this.adminSlot));

    this.windowSelect = document.createElement("select");
    this.windowSelect.style.cssText = SELECT_CSS;
    this.windowSelect.dataset.role = "gateWindow";
    for (const m of WINDOW_CHOICES) {
      const o = document.createElement("option");
      o.value = String(m);
      o.textContent = m === 0 ? "Off" : `${m} minute${m === 1 ? "" : "s"}`;
      this.windowSelect.appendChild(o);
    }
    this.windowSelect.addEventListener("change", () => this.saveSettings(false));
    const windowRow = settingsRow("Don't ask again for", this.windowSelect, WINDOW_HELP);
    this.requireBox = document.createElement("input");
    this.requireBox.type = "checkbox";
    this.requireBox.style.cssText = CHECKBOX_CSS;
    this.requireBox.dataset.role = "gateRequireKey";
    this.requireBox.addEventListener("change", () => this.saveSettings(true));
    const requireRow = settingsRow(requireLabel(undefined), this.requireBox, REQUIRE_HELP);
    this.requireLabel = requireRow.querySelector("label");
    this.pinSelect = document.createElement("select");
    this.pinSelect.style.cssText = SELECT_CSS;
    this.pinSelect.dataset.role = "gatePin";
    for (const c of PIN_CHOICES) {
      const o = document.createElement("option");
      o.value = c.value;
      o.textContent = c.label;
      this.pinSelect.appendChild(o);
    }
    this.pinSelect.addEventListener("change", () => this.saveSettings(false));
    // Its text follows the platform once known.
    this.pinHelp = new FieldHelp("Ask for the PIN", pinHelp(undefined));
    this.pinHelp.element.dataset.pinText = "";
    const pinRow = settingsRow("Ask for the PIN", this.pinSelect, this.pinHelp);
    this.controls = settingsGroup(windowRow, requireRow, pinRow);
    section.card.appendChild(this.controls);
    section.card.appendChild(settingsBlock(hint(RESIDUAL_TEXT)));
    this.element.appendChild(section.element);
  }

  private button(label: string, role: string, onClick: () => void): HTMLButtonElement {
    const b = document.createElement("button");
    b.style.cssText = SMALL_BTN_CSS;
    b.textContent = label;
    b.dataset.role = role;
    b.addEventListener("click", onClick);
    return b;
  }

  /** What to say while the system dialog for a change of the gate is open. */
  private changePrompt(): string {
    return changePromptOf(this.current);
  }

  /** `prompt`: what to say while the system dialog is open (by default the
   *  status's words for an everyday approval). */
  private async run(op: () => Promise<ipc.GateStatusDto>, prompt?: string): Promise<void> {
    this.error.textContent = `${prompt || this.current?.prompt || TOUCH_PROMPT}.`;
    try {
      this.render(await op());
      this.error.textContent = "";
    } catch (err) {
      this.error.textContent = String(err) === "cancelled" ? "Cancelled." : String(err);
      await this.refresh();
    }
  }

  private saveSettings(requireChanged: boolean): void {
    const minutes = Number(this.windowSelect.value);
    const require = this.requireBox.checked;
    const pinAlways = this.pinSelect.value === "always";
    const op = () => ipc.gateSetSettings(minutes, require, pinAlways);
    // Every change of the gate asks a security key for its PIN, except one
    // that only turns "ask for the PIN always" on: that takes a touch.
    const cur = this.current;
    const onlyTightens =
      !!cur &&
      pinAlways &&
      !cur.pinAlways &&
      minutes === cur.touchWindowMinutes &&
      require === cur.requireSecurityKey;
    const prompt = cur && onlyTightens ? cur.prompt || TOUCH_PROMPT : this.changePrompt();
    void this.run(
      () =>
        requireChanged
          ? withHold(
              require ? "Requiring a security key" : "Accepting every registered key again",
              op,
              undefined,
              prompt,
            )
          : op(),
      prompt,
    );
  }

  async refresh(): Promise<void> {
    try {
      this.render(await ipc.gateStatus());
    } catch {
      // Outside Tauri there is no gate to show.
    }
  }

  render(s: ipc.GateStatusDto): void {
    this.current = s;
    this.status.textContent = statusLine(s);
    const unattested = unattestedLine(s);
    this.unattested.textContent = unattested ?? "";
    this.unattested.style.display = unattested ? "" : "none";
    const on = s.state === "on";
    const settingUp = s.state === "setup-required" || s.state === "off";
    const choices = setupChoices(s.platform);
    const alt = choices[1];
    this.setUp.style.display = settingUp ? "" : "none";
    this.setUp.disabled = !s.authenticator;
    this.setUp.textContent =
      s.state === "off" ? `Turn on again${alt ? ` with ${choiceLabel(choices[0], s.platform)}` : ""}` : choices[0].label;
    this.setUpAlt.style.display = settingUp && alt ? "" : "none";
    this.setUpAlt.disabled = !s.authenticator;
    this.setUpAlt.textContent = alt ? (s.state === "off" ? "Turn on again with a security key" : alt.label) : "";
    this.addKey.style.display = on ? "" : "none";
    this.addKey.textContent = addKeyText(choices[0], s.platform);
    this.addKeyAlt.style.display = on && alt ? "" : "none";
    this.addKeyAlt.textContent = alt ? addKeyText(alt, s.platform) : "";
    this.adminSlot.replaceChildren();
    if (s.state === "setup-required" && s.adminCommand) this.adminSlot.appendChild(adminHelp(s));
    if (this.requireLabel) this.requireLabel.textContent = requireLabel(s.platform);
    this.disable.style.display = on ? "" : "none";
    this.controls.style.display = on ? "" : "none";
    this.windowSelect.value = String(s.touchWindowMinutes);
    this.requireBox.checked = s.requireSecurityKey;
    this.pinSelect.value = s.pinAlways ? "always" : "security-changes";
    this.pinHelp.set(pinHelp(s.platform));
    this.keys.replaceChildren();
    for (const k of s.keys) {
      const row = document.createElement("div");
      row.style.cssText = "display:flex;flex-wrap:wrap;align-items:center;gap:8px;padding:2px 0;";
      row.dataset.role = "gateKey";
      const text = document.createElement("span");
      text.style.cssText = "flex:1;";
      text.textContent = keyLine(k, s.platform);
      row.appendChild(text);
      if (on && s.keys.length > 1) {
        row.appendChild(
          this.button("Remove", "gateRemoveKey", () => {
            const prompt = this.changePrompt();
            void this.run(() => withHold(`Removing ${k.label}`, () => ipc.gateRemoveKey(k.id), undefined, prompt), prompt);
          }),
        );
      }
      this.keys.appendChild(row);
    }
  }

  /** The last status shown (tests read it). */
  get shown(): ipc.GateStatusDto | null {
    return this.current;
  }
}
