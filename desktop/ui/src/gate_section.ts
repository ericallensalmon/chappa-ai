// Settings ▸ Security ▸ SECURITY KEY: the physical-confirmation gate.
//
// Shows whether the gate is on (and since when it is off), the registered
// keys (add and remove each need a touch of a registered key), the touch
// window, "Require a security key", and what the gate does not cover.
// Every change here goes through Rust, which asks the system dialog itself;
// disabling, removing a key and changing the security-key requirement also
// wait out a short countdown after the touch, with Cancel.

import * as ipc from "./ipc";
import { choiceLabel, setupChoices, withHold } from "./touch_gate";
import { CHECKBOX_CSS, SELECT_CSS, SMALL_BTN_CSS, hint, settingsBlock, settingsRow, settingsSection } from "./settings_widgets";

/** The touch window choices (minutes; 0 = off). */
export const WINDOW_CHOICES = [0, 1, 5, 10, 15] as const;

/** What the gate does not cover, said plainly. */
export const RESIDUAL_TEXT =
  "What this does not stop: anything running as you can replace a per-user install of the app (install it " +
  "for all users to prevent that) or inject into the running app; and an agent that can click for you can " +
  "press Approve, after which Windows Hello face recognition approves without a deliberate act — require a " +
  "security key to close that. On Linux a passphrase is the weaker fallback: typed in the app, so a program " +
  "running as you that reads the app's memory or types for you defeats it. On macOS, Touch ID keys have no " +
  "vendor attestation: the app checks on this Mac that the key is in the Secure Enclave and needs you to sign. " +
  "Without a vendor attestation (Touch ID, a passphrase) a program running as you can write a fresh gate state " +
  "around a key of its own; the status above then shows a new date.";

/** The window's copy. */
export const WINDOW_TEXT =
  "After a touch, further one-off actions you start in the app go through without another touch for this " +
  "long. An agent running as you can use an open window too. Never covers trusting content or changing this gate.";

/** The security-key requirement's copy. */
export const REQUIRE_TEXT =
  "Windows Hello face recognition needs no deliberate act: a glance approves whatever dialog is open, and a " +
  "passphrase can be typed by a program running as you. A security key needs a touch, so it is the stronger " +
  "choice. When on, only security keys approve.";

/** The platform's built-in authenticator, as people know it. Pure. */
export function builtInName(platform: ipc.GateStatusDto["platform"] | undefined): string {
  return platform === "macos" ? "Touch ID" : "Windows Hello";
}

/** What "Require a security key" turns away on this platform. Pure. */
export function requireLabel(platform: ipc.GateStatusDto["platform"] | undefined): string {
  if (platform === "linux") return "Require a security key (passphrase not accepted)";
  return `Require a security key (${builtInName(platform)} not accepted)`;
}

/** The status line. Pure. */
export function statusLine(s: ipc.GateStatusDto): string {
  const date = (secs: number | null) => (secs ? new Date(secs * 1000).toLocaleString() : "");
  switch (s.state) {
    case "unavailable":
      return s.detail ?? "Not available on this platform yet.";
    case "setup-required":
      return `Not set up: trusting projects and the other gated actions are locked. ${s.detail ?? ""}`.trim();
    case "on":
      return `On since ${date(s.since)}. ${s.keys.length} key${s.keys.length === 1 ? "" : "s"} registered.`;
    case "off":
      return `Gate off since ${date(s.since)}. Turning it on again registers a fresh key.`;
  }
}

/** A key's line. Pure. */
export function keyLine(k: ipc.GateKeyDto, platform?: ipc.GateStatusDto["platform"]): string {
  const kind =
    k.kind === "platform" ? builtInName(platform) : k.kind === "passphrase" ? "passphrase (weaker)" : "security key";
  return `${k.label} — ${kind}, added ${new Date(k.added * 1000).toLocaleDateString()}`;
}

export class GateSection {
  readonly element: HTMLDivElement;
  private readonly status: HTMLDivElement;
  private readonly keys: HTMLDivElement;
  private readonly error: HTMLDivElement;
  private readonly windowSelect: HTMLSelectElement;
  private readonly requireBox: HTMLInputElement;
  private readonly setUp: HTMLButtonElement;
  private readonly setUpWeaker: HTMLButtonElement;
  private readonly addKey: HTMLButtonElement;
  private readonly addWeaker: HTMLButtonElement;
  private readonly requireLabel: HTMLElement | null;
  private readonly disable: HTMLButtonElement;
  private readonly controls: HTMLDivElement;
  private current: ipc.GateStatusDto | null = null;

  constructor() {
    this.element = document.createElement("div");
    this.element.className = "chappa-gate-section";
    const section = settingsSection(
      "SECURITY KEY",
      "Trusting a project, stack or source, acknowledging findings, removing data or restoring over it, and " +
        "letting agents pass a tool more arguments each need a confirmation by a registered security key or the " +
        "system's own (Windows Hello, Touch ID).",
    );
    this.status = hint("");
    this.status.dataset.role = "gateStatus";
    this.error = hint("");
    this.error.style.color = "#f0883e";
    this.keys = document.createElement("div");
    this.keys.dataset.role = "gateKeys";
    // Per platform: the first choice is the strong one, a second (Linux:
    // passphrase) is the weaker fallback and says so.
    const choice = (i: number) => setupChoices(this.current?.platform)[i];
    this.setUp = this.button("Set up", "gateSetUp", () =>
      this.run(() => ipc.gateSetup(choiceLabel(choice(0)), choice(0).attachment)),
    );
    this.setUpWeaker = this.button("Use a passphrase instead (weaker)", "gateSetUpWeaker", () =>
      this.run(() => ipc.gateSetup("Passphrase", "passphrase")),
    );
    this.addKey = this.button("Add a key", "gateAddKey", () =>
      this.run(() => ipc.gateAddKey(choice(0).attachment === "platform" ? "This Mac" : "Spare key", choice(0).attachment)),
    );
    this.addWeaker = this.button("Add a passphrase (weaker)", "gateAddWeaker", () =>
      this.run(() => ipc.gateAddKey("Passphrase", "passphrase")),
    );
    this.disable = this.button("Turn off", "gateDisable", () =>
      this.run(() => withHold("Turning the gate off", () => ipc.gateDisable())),
    );
    const buttons = document.createElement("div");
    buttons.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;";
    buttons.append(this.setUp, this.setUpWeaker, this.addKey, this.addWeaker, this.disable);
    section.card.appendChild(settingsBlock(this.status, this.keys, buttons, this.error));

    this.controls = document.createElement("div");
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
    this.controls.appendChild(settingsRow("Don't ask again for", this.windowSelect, WINDOW_TEXT));
    this.requireBox = document.createElement("input");
    this.requireBox.type = "checkbox";
    this.requireBox.style.cssText = CHECKBOX_CSS;
    this.requireBox.dataset.role = "gateRequireKey";
    this.requireBox.addEventListener("change", () => this.saveSettings(true));
    const requireRow = settingsRow(requireLabel(undefined), this.requireBox, REQUIRE_TEXT);
    this.requireLabel = requireRow.querySelector("label");
    this.controls.appendChild(requireRow);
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

  private async run(op: () => Promise<ipc.GateStatusDto>): Promise<void> {
    this.error.textContent = `${this.current?.prompt ?? "Touch your security key or confirm with Windows Hello"}.`;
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
    const op = () => ipc.gateSetSettings(minutes, require);
    void this.run(() =>
      requireChanged
        ? withHold(require ? "Requiring a security key" : "Accepting every registered key again", op)
        : op(),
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
    const on = s.state === "on";
    const settingUp = s.state === "setup-required" || s.state === "off";
    const choices = setupChoices(s.platform);
    const weaker = choices.some((c) => c.weaker);
    this.setUp.style.display = settingUp ? "" : "none";
    this.setUp.textContent = s.state === "off" ? "Turn on again" : choices[0].label === "Set up" ? "Set up" : choices[0].label;
    this.setUpWeaker.style.display = settingUp && weaker ? "" : "none";
    this.addKey.style.display = on ? "" : "none";
    this.addKey.textContent = s.platform === "linux" ? "Add a security key" : "Add a key";
    this.addWeaker.style.display = on && weaker && !s.keys.some((k) => k.kind === "passphrase") ? "" : "none";
    if (this.requireLabel) this.requireLabel.textContent = requireLabel(s.platform);
    this.disable.style.display = on ? "" : "none";
    this.controls.style.display = on ? "" : "none";
    this.windowSelect.value = String(s.touchWindowMinutes);
    this.requireBox.checked = s.requireSecurityKey;
    this.keys.replaceChildren();
    for (const k of s.keys) {
      const row = document.createElement("div");
      row.style.cssText = "display:flex;align-items:center;gap:8px;padding:2px 0;";
      row.dataset.role = "gateKey";
      const text = document.createElement("span");
      text.style.cssText = "flex:1;";
      text.textContent = keyLine(k, s.platform);
      row.appendChild(text);
      if (on && s.keys.length > 1) {
        row.appendChild(
          this.button("Remove", "gateRemoveKey", () =>
            this.run(() => withHold(`Removing ${k.label}`, () => ipc.gateRemoveKey(k.id))),
          ),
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
