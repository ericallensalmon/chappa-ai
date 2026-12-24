// Settings ▸ Security ▸ Links on your network: the servers on the person's
// own network whose plain http links open from a source. Links are https, or
// plain http to this computer; each host and port here is one exception,
// added with the security key and taken back without it. A host stored
// without the key's approval opens nothing, and says so.

import * as ipc from "./ipc";
import { SECURITY, secureStatusCss } from "./security_palette";
import { INPUT_CSS, SMALL_BTN_CSS, rowNote, settingsRow, settingsSection } from "./settings_widgets";

export interface LanLinksApi {
  get(): Promise<ipc.LanLinkDto[]>;
  allow(host: string): Promise<ipc.LanLinkDto[]>;
  remove(host: string): Promise<ipc.LanLinkDto[]>;
}

const tauriApi: LanLinksApi = { get: ipc.lanLinks, allow: ipc.allowLanLink, remove: ipc.removeLanLink };

export class LanLinksSettings {
  readonly element: HTMLDivElement;
  private readonly api: LanLinksApi;
  private readonly card: HTMLDivElement;
  private readonly host: HTMLInputElement;
  private readonly add: HTMLButtonElement;
  private readonly note: HTMLDivElement;
  private rows: HTMLElement[] = [];

  constructor(api: LanLinksApi = tauriApi) {
    this.api = api;
    const section = settingsSection(
      "LINKS ON YOUR NETWORK",
      {
        line: "Plain http links to a server on your own network open only if it is listed here.",
        details:
          "Links from a source open over https, or over plain http to this computer. A server on your own network " +
          "that has only plain http can be allowed, one exact host and port at a time. Only private addresses are " +
          "accepted, checked again each time a link opens.",
      },
    );
    this.element = section.element;
    this.element.dataset.role = "lanLinks";
    this.card = section.card;

    this.host = document.createElement("input");
    this.host.type = "text";
    this.host.spellcheck = false;
    this.host.placeholder = "192.168.1.20:3000";
    this.host.dataset.role = "lanLinkHost";
    this.host.style.cssText = `${INPUT_CSS}width:200px;`;
    this.host.addEventListener("keydown", (e) => {
      if (e.key === "Enter") void this.allow();
    });
    const row = settingsRow(
      "Allow plain http links to",
      this.host,
      "Anyone on that network can read or change what is shown. Needs your security key.",
    );
    this.add = document.createElement("button");
    this.add.type = "button";
    this.add.textContent = "Allow";
    this.add.dataset.action = "allowLanLink";
    this.add.style.cssText = `${SMALL_BTN_CSS}margin-left:6px;`;
    this.add.addEventListener("click", () => void this.allow());
    this.host.after(this.add);
    this.note = rowNote();
    this.note.dataset.role = "lanLinksNote";
    this.note.style.color = SECURITY.notice;
    row.appendChild(this.note);
    this.card.appendChild(row);
  }

  async refresh(): Promise<void> {
    try {
      this.show(await this.api.get());
    } catch {
      // Outside Tauri there is nothing to read.
      this.show([]);
    }
  }

  private show(hosts: ipc.LanLinkDto[] | null | undefined): void {
    for (const row of this.rows) row.remove();
    this.rows = (hosts ?? []).map((h) => {
      const remove = document.createElement("button");
      remove.type = "button";
      remove.textContent = "Remove";
      remove.dataset.action = "removeLanLink";
      remove.setAttribute("aria-label", `Remove ${h.host}`);
      remove.style.cssText = SMALL_BTN_CSS;
      remove.addEventListener("click", () => void this.run(() => this.api.remove(h.host)));
      const row = settingsRow(h.host, remove);
      row.dataset.host = h.host;
      const state = document.createElement("div");
      state.dataset.role = "lanLinkState";
      state.style.cssText = secureStatusCss(h.effective ? "warn" : "notice");
      state.textContent = h.effective
        ? "Plain http links open, unencrypted."
        : "Not approved with your security key, so its links do not open.";
      row.firstElementChild!.appendChild(state);
      this.card.appendChild(row);
      return row;
    });
  }

  private async allow(): Promise<void> {
    const host = this.host.value.trim();
    if (host === "") return;
    if (await this.run(() => this.api.allow(host))) this.host.value = "";
  }

  /** Make a change and show what counts after it, or why it was refused. */
  private async run(change: () => Promise<ipc.LanLinkDto[]>): Promise<boolean> {
    this.add.disabled = true;
    try {
      this.show(await change());
      this.note.textContent = "";
      return true;
    } catch (e) {
      await this.refresh();
      this.note.textContent = e instanceof Error ? e.message : String(e);
      return false;
    } finally {
      this.add.disabled = false;
    }
  }
}
