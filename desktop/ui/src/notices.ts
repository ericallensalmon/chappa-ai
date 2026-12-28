// Notices: app-level messages that belong to no one view. A trusted source
// raises them for a problem that is not about one row (a refused API key, an
// expired sign-in, a server it depends on being down); the app posts its own
// the same way. Rust reads, cleans, caps and rate-limits them and lists the
// active ones (`list_notices`); this module decides what to toast and keeps
// the tray.
//
// - A notice is toasted once per revision (its content); the same notice
//   again is not news. A changed one replaces its toast. One that Rust held
//   back (its source was over its toast rate) goes to the tray only.
// - A withdrawn notice's toast and tray entry go at once; if it comes back
//   later it is news again.
// - The tray (at the top of the notifications drawer) lists every active
//   notice, so a dismissed toast can still be found while it is active.
// - A source's warnings and errors also stand in the notification center
//   (counted by the bell) while they hold, and one that asks the person to
//   act (its action, or the settings page it points to) is a Needs you row
//   while it holds. Info notices stay in the toasts and the tray.
//
// Source text is drawn as text, never markup, and every toast and tray row
// starts with who raised it. A notice is ordinary themed UI with a status
// role: never a dialog, never the fixed look of the app's security prompts,
// so a source cannot make one pass for a trust question.

import type * as ipc from "./ipc";
import type { CenterEntryInput, NotifyCenter } from "./notify_center";

export type Notice = ipc.NoticeDto;

/** A settings page a notice may point to (Rust keeps only these). */
export type NoticeSettingsPage = NonNullable<Notice["settings"]>;

/** The app's own words for the way to a page a notice points to: the
 *  source names the page, never the button. */
export const SETTINGS_PAGE_LABEL: Record<NoticeSettingsPage, string> = {
  credentials: "Open Settings ▸ Credentials",
  sources: "Open Settings ▸ Sources",
};

/** The page a notice points to, when it is one the app knows. */
export function noticeSettings(n: Pick<Notice, "settings">): NoticeSettingsPage | null {
  const page = n.settings;
  return page && Object.prototype.hasOwnProperty.call(SETTINGS_PAGE_LABEL, page) ? page : null;
}

/** A source's warning or error: the bell counts it while it holds. Info
 *  notices, and the app's own (it says those itself), stay out. */
export function inBell(n: Notice): boolean {
  return n.origin === "source" && (n.level === "warn" || n.level === "error");
}

/** A source's notice that asks the person to act: it carries an action or
 *  points to a settings page. Needs you lists it while it holds. */
export function asksToAct(n: Notice): boolean {
  return n.origin === "source" && !!n.sourceId && (!!n.action || noticeSettings(n) !== null);
}

/** The center keys of notices start with this. */
export const NOTICE_KEY = "notice\u001f";

/** The center entry that stands for one notice: under the source's name
 *  (said the same way as on its toast), its title and detail as text. */
export function noticeCenterInput(n: Notice): CenterEntryInput {
  return {
    termId: 0,
    projectId: null,
    processName: noticeFrom(n),
    kind: "notify",
    title: n.title,
    body: n.detail ?? "",
    notice: n.uid,
  };
}

/** Keep the center in step with the active notices: one standing entry per
 *  source warning or error (the same notice on the next poll is not news;
 *  a changed one is, once), and an entry whose notice was withdrawn goes. */
export function syncNoticeBell(center: NotifyCenter, list: readonly Notice[]): void {
  const shown = new Map<string, Notice>();
  for (const n of list) if (inBell(n) && !shown.has(n.uid)) shown.set(n.uid, n);
  center.drop((e) => (e.key ?? "").startsWith(NOTICE_KEY) && !shown.has(e.key!.slice(NOTICE_KEY.length)));
  for (const [uid, n] of shown) center.standing(`${NOTICE_KEY}${uid}`, noticeCenterInput(n));
}

/** What one snapshot asks of the surfaces. */
export interface NoticeChanges {
  /** Toast these now: new, or changed since last seen, and allowed one. */
  show: Notice[];
  /** Withdrawn: their toast and tray entry go. */
  gone: string[];
  /** Changed content (an older toast of theirs is out of date). */
  changed: string[];
}

/** The de-duplication: which revision of each notice was last seen. Pure. */
export class NoticeTracker {
  private held = new Map<string, Notice>();
  private seen = new Map<string, string>();

  /** Take the active list as Rust has it now. */
  adopt(list: readonly Notice[]): NoticeChanges {
    const out: NoticeChanges = { show: [], gone: [], changed: [] };
    const next = new Map<string, Notice>();
    for (const n of list) {
      if (next.has(n.uid)) continue;
      next.set(n.uid, n);
      const before = this.seen.get(n.uid);
      if (before === n.revision) continue;
      if (before !== undefined) out.changed.push(n.uid);
      this.seen.set(n.uid, n.revision);
      if (n.toast) out.show.push(n);
    }
    for (const uid of this.held.keys()) {
      if (next.has(uid)) continue;
      out.gone.push(uid);
      // Back later is news again.
      this.seen.delete(uid);
    }
    this.held = next;
    return out;
  }

  /** The active notices, in Rust's order. */
  get active(): Notice[] {
    return [...this.held.values()];
  }

  get(uid: string): Notice | undefined {
    return this.held.get(uid);
  }
}

/** Who raised a notice, as every toast and tray row names it. A source's
 *  always says it is a source before its name, so no name it picks reads
 *  as the app's own line. */
export function noticeFrom(n: Pick<Notice, "origin" | "sourceLabel">): string {
  if (n.origin === "app") return "From the app";
  const label = n.sourceLabel.trim();
  return label ? `From the source ${label}` : "From a source";
}

const LEVEL_WORDS: Record<Notice["level"], string> = { info: "notice", warn: "warning", error: "error" };

export const NOTICE_CSS = `
.chappa-notice-stack{display:flex;flex-direction:column;gap:6px;}
.chappa-notice-stack:empty{display:none;}
.chappa-notice{box-sizing:border-box;background:var(--ui-bg-menu);border:1px solid var(--ui-border-subtle);border-left:3px solid var(--ui-accent);border-radius:var(--ui-radius-md);padding:7px 10px;color:var(--ui-text);font:var(--ui-size-small) var(--ui-font-sans);box-shadow:0 4px 16px var(--ui-shadow);}
.chappa-notice[data-level="warn"]{border-left-color:var(--ui-warn);}
.chappa-notice[data-level="error"]{border-left-color:var(--ui-danger);}
.chappa-notice-from{font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}
.chappa-notice-title{font-weight:600;margin-top:2px;overflow-wrap:anywhere;}
.chappa-notice-detail{color:var(--ui-text-muted);margin-top:2px;white-space:pre-line;overflow-wrap:anywhere;}
.chappa-notice-buttons{display:flex;gap:6px;justify-content:flex-end;margin-top:6px;}
.chappa-notice-buttons button{border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text);font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;padding:2px 8px;}
.chappa-notice-buttons button:hover{background:var(--ui-bg-control-hover);}
.chappa-notice-buttons button:disabled{cursor:default;color:var(--ui-text-faint);}
.chappa-notice-tray{flex:none;border-bottom:1px solid var(--ui-border-subtle);padding:6px;display:flex;flex-direction:column;gap:6px;max-height:45%;overflow-y:auto;}
.chappa-notice-tray-title{font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);letter-spacing:.06em;padding:2px 2px 0;}
.chappa-notice-tray .chappa-notice{box-shadow:none;}
`;

let stylesInjected = false;

function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = NOTICE_CSS;
  document.head.appendChild(el);
}

export interface NoticeElementOptions {
  /** The notice's action button was pressed. */
  onAction?: (n: Notice) => void;
  /** The way to the settings page the notice points to was pressed. */
  onSettings?: (page: NoticeSettingsPage) => void;
  /** Dismiss (a toast's close; absent on a tray row). */
  onDismiss?: () => void;
}

/** One notice drawn as text: who raised it, the title, the detail, and its
 *  buttons. Nothing from the notice is read as markup. */
export function noticeElement(n: Notice, opts: NoticeElementOptions = {}): HTMLElement {
  injectStyles();
  const el = document.createElement("div");
  el.className = "chappa-notice";
  el.setAttribute("role", "status");
  el.dataset.level = n.level;
  el.dataset.origin = n.origin;
  el.dataset.uid = n.uid;
  const from = document.createElement("div");
  from.className = "chappa-notice-from";
  from.textContent = `${noticeFrom(n)} · ${LEVEL_WORDS[n.level] ?? "notice"}`;
  const title = document.createElement("div");
  title.className = "chappa-notice-title";
  title.textContent = n.title;
  el.append(from, title);
  if (n.detail) {
    const detail = document.createElement("div");
    detail.className = "chappa-notice-detail";
    detail.textContent = n.detail;
    el.appendChild(detail);
  }
  const buttons = document.createElement("div");
  buttons.className = "chappa-notice-buttons";
  if (n.action && n.origin === "source" && opts.onAction) {
    const action = n.action;
    const b = document.createElement("button");
    b.type = "button";
    b.className = "chappa-notice-action";
    b.textContent = action.label;
    b.title = action.kind === "link" ? "Open the source's link" : "Ask the source to do this";
    b.addEventListener("click", () => opts.onAction?.(n));
    buttons.appendChild(b);
  }
  const page = n.origin === "source" ? noticeSettings(n) : null;
  if (page && opts.onSettings) {
    const s = document.createElement("button");
    s.type = "button";
    s.className = "chappa-notice-settings";
    s.textContent = SETTINGS_PAGE_LABEL[page];
    s.title = "Open the app's settings page this notice points to";
    s.addEventListener("click", () => opts.onSettings?.(page));
    buttons.appendChild(s);
  }
  if (opts.onDismiss) {
    const d = document.createElement("button");
    d.type = "button";
    d.className = "chappa-notice-dismiss";
    d.textContent = "Dismiss";
    d.title = "Hide this toast; the notice stays in the notifications drawer while it is active";
    d.addEventListener("click", () => opts.onDismiss?.());
    buttons.appendChild(d);
  }
  if (buttons.childElementCount > 0) el.appendChild(buttons);
  return el;
}

/** How long a toast stays on its own, by level (null: until dismissed or
 *  withdrawn). */
export const TOAST_MS: Record<Notice["level"], number | null> = { info: 10_000, warn: 20_000, error: null };
/** The most notice toasts on screen; an older one makes room (it stays in
 *  the tray). */
export const TOASTS_SHOWN = 3;

export interface NoticesDeps {
  list(): Promise<Notice[]>;
  /** Run a notice's action through the source-action path (its confirm, its
   *  checks). */
  runAction(n: Notice): Promise<void>;
  /** Open the settings page a notice points to. */
  openSettings?: (page: NoticeSettingsPage) => void;
  /** The toast stack the notice toasts join. */
  container: HTMLElement;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

/** The toasts and the tray, fed from `list_notices`. */
export class NoticesController {
  private readonly tracker = new NoticeTracker();
  private readonly stack: HTMLElement;
  readonly tray: HTMLElement;
  private readonly trayList: HTMLElement;
  private readonly toasts = new Map<string, { el: HTMLElement; timer: unknown }>();
  private inFlight: Promise<void> | null = null;
  private again = false;
  private readonly listeners = new Set<() => void>();

  constructor(private readonly deps: NoticesDeps) {
    injectStyles();
    this.stack = document.createElement("div");
    this.stack.className = "chappa-notice-stack";
    deps.container.appendChild(this.stack);
    this.tray = document.createElement("div");
    this.tray.className = "chappa-notice-tray";
    this.tray.hidden = true;
    const head = document.createElement("div");
    head.className = "chappa-notice-tray-title";
    head.textContent = "ACTIVE NOTICES";
    this.trayList = document.createElement("div");
    this.trayList.style.cssText = "display:flex;flex-direction:column;gap:6px;";
    this.tray.append(head, this.trayList);
  }

  /** The active notices. */
  get active(): Notice[] {
    return this.tracker.active;
  }

  /** Called after every change of the active list. */
  subscribe(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** Read the list again. Calls while one runs are folded into one more. */
  refresh(): Promise<void> {
    if (this.inFlight) {
      this.again = true;
      return this.inFlight;
    }
    this.inFlight = (async () => {
      try {
        do {
          this.again = false;
          let list: Notice[];
          try {
            list = await this.deps.list();
          } catch {
            return;
          }
          if (!Array.isArray(list)) return;
          this.adopt(list);
        } while (this.again);
      } finally {
        this.inFlight = null;
      }
    })();
    return this.inFlight;
  }

  /** Apply one snapshot (exposed for tests and callers that already hold it). */
  adopt(list: readonly Notice[]): void {
    const changes = this.tracker.adopt(list);
    for (const uid of [...changes.gone, ...changes.changed]) this.closeToast(uid);
    for (const n of changes.show) this.openToast(n);
    this.renderTray();
    for (const fn of [...this.listeners]) fn();
  }

  dispose(): void {
    for (const uid of [...this.toasts.keys()]) this.closeToast(uid);
    this.stack.remove();
    this.tray.remove();
    this.listeners.clear();
  }

  private openToast(n: Notice): void {
    this.closeToast(n.uid);
    while (this.toasts.size >= TOASTS_SHOWN) {
      const oldest = this.toasts.keys().next().value;
      if (oldest === undefined) break;
      this.closeToast(oldest);
    }
    const el = noticeElement(n, {
      onAction: (x) => void this.deps.runAction(x),
      ...(this.deps.openSettings ? { onSettings: this.deps.openSettings } : {}),
      onDismiss: () => this.closeToast(n.uid),
    });
    el.classList.add("chappa-notice-toast");
    const ms = TOAST_MS[n.level];
    const setTimer = this.deps.setTimer ?? ((fn: () => void, t: number): unknown => setTimeout(fn, t));
    const timer = ms === null ? null : setTimer(() => this.closeToast(n.uid), ms);
    this.toasts.set(n.uid, { el, timer });
    this.stack.appendChild(el);
  }

  private closeToast(uid: string): void {
    const held = this.toasts.get(uid);
    if (!held) return;
    this.toasts.delete(uid);
    if (held.timer !== null) {
      const clear = this.deps.clearTimer ?? ((h: unknown) => clearTimeout(h as ReturnType<typeof setTimeout>));
      clear(held.timer);
    }
    held.el.remove();
  }

  private renderTray(): void {
    this.trayList.textContent = "";
    const active = this.tracker.active;
    this.tray.hidden = active.length === 0;
    for (const n of active) {
      const row = noticeElement(n, {
        onAction: (x) => void this.deps.runAction(x),
        ...(this.deps.openSettings ? { onSettings: this.deps.openSettings } : {}),
      });
      row.classList.add("chappa-notice-row");
      this.trayList.appendChild(row);
    }
  }
}
