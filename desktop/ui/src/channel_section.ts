// Settings ▸ About ▸ Channel: whether this is the installed app or a test
// build beside it, and, in a test build, "Start test from my settings".
//
// A test build keeps its state apart from the installed app's. The button
// stages a copy of the installed app's settings, projects and trust
// decisions for this test build; it asks for the person's key first (the
// copy carries the control token and every trust decision), and the copy
// replaces this build's state the next time it starts. Nothing is ever
// copied back to the installed app.

import { channelInfo as ipcChannelInfo, splitTestState as ipcSplit, type ChannelInfo, type SplitDone } from "./ipc";
import { SMALL_BTN_CSS, settingsRow, settingsSection } from "./settings_widgets";

export interface ChannelApi {
  info: () => Promise<ChannelInfo>;
  split: () => Promise<SplitDone>;
}

const NOTE_CSS = "margin-left:8px;font-size:var(--ui-size-small);";
const MONO_CSS = "font:var(--ui-size-small) var(--ui-font-mono);user-select:text;word-break:break-all;";

export class ChannelSection {
  readonly element: HTMLDivElement;
  private readonly card: HTMLDivElement;
  private readonly api: ChannelApi;

  /** `place` puts the section on the page once the app has answered; where
   *  it cannot (outside the app) nothing is added. */
  constructor(place: (el: HTMLElement) => void, api: ChannelApi = { info: ipcChannelInfo, split: ipcSplit }) {
    this.api = api;
    const section = settingsSection("Channel");
    this.element = section.element;
    this.card = section.card;
    void Promise.resolve()
      .then(() => this.api.info())
      .then((info) => {
        this.render(info);
        place(this.element);
      })
      .catch(() => undefined);
  }

  private render(info: ChannelInfo): void {
    this.card.replaceChildren();
    const which = document.createElement("span");
    which.dataset.role = "channel";
    which.textContent = info.channel === "test" ? "Test build" : "Installed app";
    this.card.appendChild(settingsRow("This is", which));
    if (info.channel !== "test") return;
    if (info.stateFolder) {
      const folder = document.createElement("span");
      folder.style.cssText = MONO_CSS;
      folder.textContent = info.stateFolder;
      this.card.appendChild(settingsRow("State folder", folder, "Kept apart from the installed app's."));
    }
    if (!info.canSplit) return;
    const wrap = document.createElement("div");
    const button = document.createElement("button");
    button.type = "button";
    button.dataset.action = "splitTestState";
    button.textContent = "Start test from my settings";
    button.style.cssText = SMALL_BTN_CSS;
    const note = document.createElement("span");
    note.dataset.role = "splitNote";
    note.style.cssText = NOTE_CSS;
    if (info.splitPending) note.textContent = "A copy is ready; it is used from the next start.";
    button.addEventListener("click", () => {
      button.disabled = true;
      note.textContent = "Copying…";
      void this.api
        .split()
        .then((done) => {
          const skipped = done.skipped.length ? ` (${done.skipped.length} links left out)` : "";
          note.textContent = `Copied ${done.files} files${skipped}. Restart this test build to use them.`;
        })
        .catch((e: unknown) => {
          note.textContent = e instanceof Error ? e.message : String(e);
        })
        .finally(() => {
          button.disabled = false;
        });
    });
    wrap.append(button, note);
    this.card.appendChild(
      settingsRow(
        "Installed app's settings",
        wrap,
        `Replaces this test build's state with a copy of ${info.installedFolder}: projects, settings and trust decisions. Your key is asked first. Nothing is copied back.`,
      ),
    );
  }
}
