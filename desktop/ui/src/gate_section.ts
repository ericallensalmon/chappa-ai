// Settings ▸ Security ▸ SECURITY KEY: the physical-confirmation gate.
//
// Shows whether the gate is on (and since when it is off), the registered
// keys (add and remove each need a touch of a registered key), the touch
// window, "Require a security key", and what the gate does not cover.
// Every change here goes through Rust, which asks the system dialog itself;
// disabling, removing a key and changing the security-key requirement also
// wait out a short countdown after the touch, with Cancel.

import * as ipc from "./ipc";
import { secureStatusCss } from "./security_palette";
import { UNATTESTED_TEXT, UNPROTECTED_TEXT, adminHelp, choiceLabel, setupChoice, withHold } from "./touch_gate";
import { CHECKBOX_CSS, SELECT_CSS, SMALL_BTN_CSS, hint, settingsBlock, settingsRow, settingsSection } from "./settings_widgets";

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
  "never takes a typed secret (no passphrase, no security-key PIN): the touch is the proof.";

/** The window's copy. */
export const WINDOW_TEXT =
  "After a touch, further destructive stack actions and person-only workflow moves you start in the app go " +
  "through without another touch for this long, on stacks the app launched. An agent running as you can use an " +
  "open window too. Never covers acknowledgements, trusting content or changing this gate.";

/** The security-key requirement's copy. */
export const REQUIRE_TEXT =
  "Windows Hello face recognition needs no deliberate act: a glance approves whatever dialog is open. A " +
  "security key needs a touch, so it is the stronger choice. When on, only security keys approve.";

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
  private readonly setUp: HTMLButtonElement;
  private readonly addKey: HTMLButtonElement;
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
      "Trusting a project, stack or source, acknowledging findings, removing data or restoring over it, and " +
        "letting agents pass a tool more arguments each need a confirmation by a registered security key or the " +
        "system's own (Windows Hello, Touch ID).",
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
    const choice = () => setupChoice(this.current?.platform);
    this.setUp = this.button("Set up", "gateSetUp", () =>
      this.run(() => ipc.gateSetup(choiceLabel(choice()), choice().attachment)),
    );
    this.addKey = this.button("Add a key", "gateAddKey", () =>
      this.run(() => ipc.gateAddKey(choice().attachment === "platform" ? "This Mac" : "Spare key", choice().attachment)),
    );
    this.adminSlot = document.createElement("div");
    this.disable = this.button("Turn off", "gateDisable", () =>
      this.run(() => withHold("Turning the gate off", () => ipc.gateDisable())),
    );
    const buttons = document.createElement("div");
    buttons.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;";
    buttons.append(this.setUp, this.addKey, this.disable);
    section.card.appendChild(settingsBlock(this.status, this.unattested, this.keys, buttons, this.error, this.adminSlot));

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
    const unattested = unattestedLine(s);
    this.unattested.textContent = unattested ?? "";
    this.unattested.style.display = unattested ? "" : "none";
    const on = s.state === "on";
    const settingUp = s.state === "setup-required" || s.state === "off";
    this.setUp.style.display = settingUp ? "" : "none";
    this.setUp.disabled = !s.authenticator;
    this.setUp.textContent = s.state === "off" ? "Turn on again" : setupChoice(s.platform).label;
    this.addKey.style.display = on ? "" : "none";
    this.addKey.textContent = s.platform === "linux" ? "Add a security key" : "Add a key";
    this.adminSlot.replaceChildren();
    if (s.state === "setup-required" && s.adminCommand) this.adminSlot.appendChild(adminHelp(s));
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
