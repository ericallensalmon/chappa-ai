// The sidebar's two parts: the projects part (picker bar, the open projects'
// summary rows, the expanded project's sections) and the Workspace part (the
// Workspace title, ACTIVE, COMMANDS, TERMINALS, AGENTS). Each part scrolls on
// its own, so a project with many commands no longer pushes the Workspace
// block off the bottom of the rail. A divider between them sets the split;
// either part can be hidden in Settings, and their order can be swapped.
//
// Kept out of app.ts: the layout rule is a pure function with its own tests,
// and the divider's drag/keyboard handling has no business in the rail build.

import type { SidebarOrder, SidebarShows } from "./ipc";

export type { SidebarOrder, SidebarShows };

/** Which parts of the sidebar show (never neither), in picker order. */
export const SIDEBAR_SHOWS: readonly SidebarShows[] = ["both", "projects", "workspace"];
/** Which part sits on top while both show, in picker order. */
export const SIDEBAR_ORDERS: readonly SidebarOrder[] = ["projects-first", "workspace-first"];

/** Anything but a known value is the default, both parts (mirrors Rust). */
export function clampSidebarShows(v: unknown): SidebarShows {
  return (SIDEBAR_SHOWS as readonly unknown[]).includes(v) ? (v as SidebarShows) : "both";
}

/** Anything but a known value is the default, projects on top. */
export function clampSidebarOrder(v: unknown): SidebarOrder {
  return (SIDEBAR_ORDERS as readonly unknown[]).includes(v) ? (v as SidebarOrder) : "projects-first";
}

/** The projects part's share of the rail before anyone moves the divider. */
export const RAIL_SPLIT_DEFAULT_SHARE = 0.5;
/** No part is squeezed below this many pixels by the divider (a part whose
 *  content is shorter keeps just its content). */
export const RAIL_PART_MIN_PX = 80;
/** How far one arrow-key press moves the divider. */
export const RAIL_SPLIT_KEY_STEP_PX = 24;

/** The saved split is the PROJECTS part's share of the room, whichever part
 *  is on top: swapping the order keeps each part the size it was. */
const SHARE_KEY = "chappa-ai.rail-split.projects-share";

/** localStorage, or null where there is none or where touching it throws
 *  (storage disabled, jsdom). The split is layout memory: best-effort. */
function safeStorage(): Storage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage ?? null;
  } catch {
    return null;
  }
}

/** The remembered projects share, or the default when none (or garbage) is
 *  stored. Always within 0..1. */
export function readProjectsShare(): number {
  try {
    const raw = safeStorage()?.getItem(SHARE_KEY);
    if (raw === null || raw === undefined) return RAIL_SPLIT_DEFAULT_SHARE;
    const n = Number(raw);
    return Number.isFinite(n) && n >= 0 && n <= 1 ? n : RAIL_SPLIT_DEFAULT_SHARE;
  } catch {
    return RAIL_SPLIT_DEFAULT_SHARE;
  }
}

/** Remember the projects share; null forgets it (back to the default). */
export function writeProjectsShare(share: number | null): void {
  try {
    const storage = safeStorage();
    if (!storage) return;
    if (share === null) storage.removeItem(SHARE_KEY);
    else storage.setItem(SHARE_KEY, String(Math.round(share * 1000) / 1000));
  } catch {
    // Storage full or disabled: the split still works this session.
  }
}

export interface RailSplitInput {
  /** Room for both parts (the divider already taken off). */
  available: number;
  /** Natural height of the top part's content. */
  topContent: number;
  /** Natural height of the bottom part's content. */
  bottomContent: number;
  /** The top part's wanted share of `available`, 0..1. */
  topShare: number;
  /** The smallest height the divider may squeeze a part to. */
  minPart: number;
}

/**
 * Heights for the two parts. The share decides only while both parts have
 * more content than their share holds; a part whose content is shorter
 * keeps just its content and gives the spare room to the other, so the
 * divider sits where that content ends and there is no gap between them.
 * When both fit, the top part keeps its content height and the bottom part
 * takes the rest.
 */
export function allocateRailSplit(i: RailSplitInput): { top: number; bottom: number } {
  const avail = Math.max(0, Math.floor(i.available));
  const topContent = Math.max(0, Math.ceil(i.topContent));
  const bottomContent = Math.max(0, Math.ceil(i.bottomContent));
  const share = Number.isFinite(i.topShare) ? Math.min(1, Math.max(0, i.topShare)) : RAIL_SPLIT_DEFAULT_SHARE;
  const minTop = Math.min(i.minPart, topContent);
  const minBottom = Math.min(i.minPart, bottomContent);
  let want = Math.round(share * avail);
  want = Math.max(minTop, Math.min(want, avail - minBottom));
  want = Math.min(avail, Math.max(0, want));
  if (topContent + bottomContent <= avail || topContent <= want) {
    const top = Math.min(topContent, avail);
    return { top, bottom: avail - top };
  }
  if (bottomContent <= avail - want) {
    return { top: avail - bottomContent, bottom: bottomContent };
  }
  return { top: want, bottom: avail - want };
}

export interface RailSplitOptions {
  /** Pinned at the top of the projects part (the project picker bar): it
   *  does not scroll, so its dropdown is never clipped by the scroller. More
   *  pinned rows can be put before it later (`part("projects").prepend`). */
  projectsHead: HTMLElement;
  /** The projects part's scrolling content, in order. */
  projects: HTMLElement[];
  /** The Workspace part's scrolling content, in order. */
  workspace: HTMLElement[];
}

/** One part: a column of pinned rows (if any) and a scroll container
 *  whose single body child holds the content (the body's height is the
 *  content's natural height, which the scroller's own never is). */
interface Part {
  el: HTMLElement;
  scroll: HTMLElement;
  body: HTMLElement;
}

function buildPart(kind: "projects" | "workspace", head: HTMLElement | null, content: HTMLElement[]): Part {
  const el = document.createElement("div");
  el.className = `chappa-rail-part chappa-rail-${kind}-part`;
  el.dataset.part = kind;
  const scroll = document.createElement("div");
  scroll.className = "chappa-rail-scroll";
  const body = document.createElement("div");
  body.className = "chappa-rail-part-body";
  body.append(...content);
  scroll.appendChild(body);
  if (head) el.appendChild(head);
  el.appendChild(scroll);
  return { el, scroll, body };
}

/**
 * The split container. Owns both parts, the divider and the remembered
 * share; the app hands it the elements it builds and calls `configure` when
 * the sidebar settings change. A hidden part is detached, not destroyed: the
 * app keeps rendering into it, and nothing in it stops or closes.
 */
export class RailSplit {
  readonly el: HTMLElement;
  readonly divider: HTMLElement;
  private readonly projects: Part;
  private readonly workspace: Part;
  private shows: SidebarShows = "both";
  private order: SidebarOrder = "projects-first";
  /** The projects part's share (see SHARE_KEY for why not the top part's). */
  private projectsShare = readProjectsShare();
  /** The last layout's measurements, so a drag or a key press moves the
   *  divider from where it is drawn, not from where the share says. */
  private lastTop = 0;
  private lastAvailable = 0;
  private observer: ResizeObserver | null = null;
  private frame: number | null = null;
  private dragUnbind: (() => void) | null = null;

  constructor(opts: RailSplitOptions) {
    this.el = document.createElement("div");
    this.el.className = "chappa-rail-split";
    this.projects = buildPart("projects", opts.projectsHead, opts.projects);
    this.workspace = buildPart("workspace", null, opts.workspace);

    const divider = document.createElement("div");
    divider.className = "chappa-rail-divider";
    divider.tabIndex = 0;
    divider.setAttribute("role", "separator");
    divider.setAttribute("aria-orientation", "horizontal");
    divider.setAttribute("aria-label", "Resize the sidebar parts");
    divider.setAttribute("aria-valuemin", "0");
    divider.setAttribute("aria-valuemax", "100");
    divider.title = "Drag to resize; double-click to reset";
    divider.addEventListener("pointerdown", (e) => this.onPointerDown(e));
    divider.addEventListener("dblclick", () => this.reset());
    divider.addEventListener("keydown", (e) => this.onKeydown(e));
    this.divider = divider;

    if (typeof ResizeObserver !== "undefined") {
      this.observer = new ResizeObserver(() => this.scheduleLayout());
      // The parts themselves too: a pinned row that changes height (the
      // tiles wrapping) resizes its part before anything else notices.
      for (const target of [this.el, this.projects.el, this.workspace.el, this.projects.body, this.workspace.body]) {
        this.observer.observe(target);
      }
    }
    this.arrange();
  }

  /** The part element for `kind` (tests, and the app's own lookups). */
  part(kind: "projects" | "workspace"): HTMLElement {
    return (kind === "projects" ? this.projects : this.workspace).el;
  }

  /** Apply the sidebar settings. Idempotent; cheap when nothing changed. */
  configure(shows: SidebarShows, order: SidebarOrder): void {
    if (shows === this.shows && order === this.order) return;
    this.shows = shows;
    this.order = order;
    this.arrange();
  }

  /** The current share of the top part, 0..1. */
  topShare(): number {
    return this.order === "projects-first" ? this.projectsShare : 1 - this.projectsShare;
  }

  /** Measure and size the parts. A no-op while the rail has no height
   *  (hidden behind a view, or no layout engine), so nothing is written
   *  from a zero measurement. */
  layout(): void {
    const [top, bottom] = this.visibleParts();
    if (!bottom) {
      this.clearSize(top);
      return;
    }
    const available = this.el.clientHeight - this.divider.offsetHeight;
    if (available <= 0) return;
    const { top: topH, bottom: bottomH } = allocateRailSplit({
      available,
      topContent: contentHeight(top),
      bottomContent: contentHeight(bottom),
      topShare: this.topShare(),
      minPart: RAIL_PART_MIN_PX,
    });
    this.lastAvailable = available;
    this.lastTop = topH;
    setSize(top, topH);
    setSize(bottom, bottomH);
    this.divider.setAttribute("aria-valuenow", String(Math.round(this.topShare() * 100)));
  }

  /** Forget the moved divider: back to the default share. */
  reset(): void {
    this.projectsShare = RAIL_SPLIT_DEFAULT_SHARE;
    writeProjectsShare(null);
    this.layout();
  }

  dispose(): void {
    this.observer?.disconnect();
    this.observer = null;
    this.dragUnbind?.();
    if (this.frame !== null && typeof cancelAnimationFrame !== "undefined") cancelAnimationFrame(this.frame);
    this.frame = null;
  }

  /** Put the visible parts (and the divider between two) in order. */
  private arrange(): void {
    const parts = this.visibleParts();
    this.clearSize(this.projects);
    this.clearSize(this.workspace);
    this.el.dataset.shows = this.shows;
    this.el.dataset.order = this.order;
    if (parts[1]) this.el.replaceChildren(parts[0].el, this.divider, parts[1].el);
    else this.el.replaceChildren(parts[0].el);
    this.layout();
  }

  private visibleParts(): [Part, Part | null] {
    if (this.shows === "projects") return [this.projects, null];
    if (this.shows === "workspace") return [this.workspace, null];
    return this.order === "projects-first" ? [this.projects, this.workspace] : [this.workspace, this.projects];
  }

  private clearSize(part: Part): void {
    part.el.style.removeProperty("height");
    part.el.style.removeProperty("flex");
  }

  private scheduleLayout(): void {
    if (typeof requestAnimationFrame === "undefined") {
      this.layout();
      return;
    }
    if (this.frame !== null) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = null;
      this.layout();
    });
  }

  /** Move the divider so the top part is `px` tall, then lay out. The
   *  share is kept inside the parts' minimum heights. */
  private setTopPx(px: number, persist: boolean): void {
    const avail = this.lastAvailable;
    if (avail <= 0) return;
    const min = Math.min(RAIL_PART_MIN_PX, avail / 2);
    const clamped = Math.min(avail - min, Math.max(min, px));
    const topShare = clamped / avail;
    this.projectsShare = this.order === "projects-first" ? topShare : 1 - topShare;
    if (persist) writeProjectsShare(this.projectsShare);
    this.layout();
  }

  private onPointerDown(e: PointerEvent | MouseEvent): void {
    if (e.button !== 0) return;
    e.preventDefault();
    this.layout();
    const startY = e.clientY;
    const startTop = this.lastTop;
    this.el.classList.add("chappa-rail-split-dragging");
    const move = (ev: Event): void => {
      this.setTopPx(startTop + (ev as MouseEvent).clientY - startY, false);
    };
    const up = (): void => {
      this.dragUnbind?.();
      writeProjectsShare(this.projectsShare);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
    this.dragUnbind = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      this.el.classList.remove("chappa-rail-split-dragging");
      this.dragUnbind = null;
    };
  }

  private onKeydown(e: KeyboardEvent): void {
    let next: number | null = null;
    if (e.key === "ArrowUp") next = this.lastTop - RAIL_SPLIT_KEY_STEP_PX;
    else if (e.key === "ArrowDown") next = this.lastTop + RAIL_SPLIT_KEY_STEP_PX;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = Number.MAX_SAFE_INTEGER;
    else if (e.key === "Enter") {
      e.preventDefault();
      this.reset();
      return;
    }
    if (next === null) return;
    e.preventDefault();
    this.layout();
    this.setTopPx(next, true);
  }
}

/** The part's natural height: its pinned rows plus its scrolling body. */
function contentHeight(part: Part): number {
  let h = part.body.offsetHeight;
  for (const child of Array.from(part.el.children)) {
    if (child !== part.scroll) h += (child as HTMLElement).offsetHeight;
  }
  return h;
}

function setSize(part: Part, px: number): void {
  part.el.style.flex = "0 0 auto";
  part.el.style.height = `${px}px`;
}

/** The split's CSS, appended to the app stylesheet by app.ts. */
export const RAIL_SPLIT_CSS = `
.chappa-rail-split{flex:1 1 auto;min-height:0;display:flex;flex-direction:column;}
.chappa-rail-part{flex:1 1 0;min-height:0;display:flex;flex-direction:column;}
.chappa-rail-part > :not(.chappa-rail-scroll){flex:none;}
.chappa-rail-part-body{display:flex;flex-direction:column;}
.chappa-rail-divider{flex:none;position:relative;height:5px;margin:0 6px;cursor:row-resize;outline:none;}
.chappa-rail-divider::before{content:"";position:absolute;left:0;right:0;top:2px;height:1px;background:var(--ui-border-subtle);}
.chappa-rail-divider:hover::before,.chappa-rail-divider:focus-visible::before,.chappa-rail-split-dragging > .chappa-rail-divider::before{top:1px;height:3px;background:var(--ui-accent);}
.chappa-rail-split-dragging{user-select:none;cursor:row-resize;}
.chappa-project-menu.chappa-menu-up{top:auto;bottom:100%;}
`;
