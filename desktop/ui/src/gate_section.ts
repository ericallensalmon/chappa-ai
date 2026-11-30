// Settings ▸ Security ▸ SECURITY KEY: the physical-confirmation gate.
//
// Shows whether the gate is on (and since when it is off), the registered
// keys (add and remove each need a touch of a registered key), the touch
// window, "Require a security key", and what the gate does not cover.
// Every change here goes through Rust, which asks the system dialog itself;
// disabling, removing a key and changing the security-key requirement also
// wait out a short countdown after the touch, with Cancel.

import * as ipc from "./ipc";
import { withHold } from "./touch_gate";
import { CHECKBOX_CSS, SELECT_CSS, SMALL_BTN_CSS, hint, settingsBlock, settingsRow, settingsSection } from "./settings_widgets";

/** The touch window choices (minutes; 0 = off). */
export const WINDOW_CHOICES = [0, 1, 5, 10, 15] as const;

/** What the gate does not cover, said plainly. */
export const RESIDUAL_TEXT =
  "What this does not stop: anything running as you can replace a per-user install of the app (install it " +
  "for all users to prevent that) or inject into the running app; and an agent that can click for you can " +
  "press Approve, after which Windows Hello face recognition approves without a deliberate act — require a " +
  "security key to close that. On Linux (when supported) a passphrase-derived key is a weaker fallback than a " +
  "security key.";

/** The window's copy. */
export const WINDOW_TEXT =
  "After a touch, further one-off actions you start in the app go through without another touch for this " +
  "long. An agent running as you can use an open window too. Never covers trusting content or changing this gate.";

/** The security-key requirement's copy. */
export const REQUIRE_TEXT =
  "Windows Hello face recognition needs no deliberate act: a glance approves whatever dialog is open. A " +
  "security key needs a touch, so it is the stronger choice. When on, Windows Hello approves nothing.";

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
export function keyLine(k: ipc.GateKeyDto): string {
  const kind = k.kind === "platform" ? "Windows Hello" : "security key";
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
  private readonly addKey: HTMLButtonElement;
  private readonly disable: HTMLButtonElement;
  private readonly controls: HTMLDivElement;
  private current: ipc.GateStatusDto | null = null;

  constructor() {
    this.element = document.createElement("div");
    this.element.className = "chappa-gate-section";
    const section = settingsSection(
      "SECURITY KEY",
      "Trusting a project, stack or source, acknowledging findings, removing data or restoring over it, and " +
        "letting agents pass a tool more arguments each need a touch of a registered security key or Windows Hello.",
    );
    this.status = hint("");
    this.status.dataset.role = "gateStatus";
    this.error = hint("");
    this.error.style.color = "#f0883e";
    this.keys = document.createElement("div");
    this.keys.dataset.role = "gateKeys";
    this.setUp = this.button("Set up", "gateSetUp", () => this.run(() => ipc.gateSetup("This computer or security key", "any")));
    this.addKey = this.button("Add a key", "gateAddKey", () =>
      this.run(() => ipc.gateAddKey("Spare key", "any")),
    );
    this.disable = this.button("Turn off", "gateDisable", () =>
      this.run(() => withHold("Turning the gate off", () => ipc.gateDisable())),
    );
    const buttons = document.createElement("div");
    buttons.style.cssText = "display:flex;gap:8px;flex-wrap:wrap;";
    buttons.append(this.setUp, this.addKey, this.disable);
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
    this.controls.appendChild(
      settingsRow("Require a security key (Windows Hello not accepted)", this.requireBox, REQUIRE_TEXT),
    );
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
    this.error.textContent = "Touch your security key or confirm with Windows Hello.";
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
        ? withHold(require ? "Requiring a security key" : "Accepting Windows Hello again", op)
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
    this.setUp.style.display = s.state === "setup-required" || s.state === "off" ? "" : "none";
    this.setUp.textContent = s.state === "off" ? "Turn on again" : "Set up";
    this.addKey.style.display = on ? "" : "none";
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
      text.textContent = keyLine(k);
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
