// The window layout: which edge the icon bar sits on, which side of the
// terminals the sidebar is on, how wide the sidebar is, and the order of the
// sidebar's sections.
//
// Everything here is either a pure function of the settings or an apply
// function handed the elements to change. Nothing holds on to one window:
// a second window showing terminals can lay itself out from the same
// settings by calling the same functions on its own elements.

import type { NavBarPosition, SettingsDto, SidebarSide } from "./ipc";

export type { NavBarPosition, SidebarSide };

/** The icon bar's edges, in picker order. */
export const NAV_BAR_POSITIONS: readonly NavBarPosition[] = ["left", "right", "top", "bottom"];
/** The sidebar's sides, in picker order. */
export const SIDEBAR_SIDES: readonly SidebarSide[] = ["left", "right"];

/** The sidebar's width before anyone drags its edge (CSS px). */
export const DEFAULT_SIDEBAR_WIDTH = 260;
/** Narrower than this and the rows' names and counts no longer fit. */
export const SIDEBAR_WIDTH_MIN = 200;
/** What the stored width may be at most (mirrors `project_model`); the
 *  window share below is what bounds it in practice. */
export const SIDEBAR_WIDTH_MAX = 2000;
/** The sidebar never takes more than this share of the window, so the
 *  terminals keep room however the window is sized. */
export const SIDEBAR_MAX_WINDOW_SHARE = 0.5;
/** How far one arrow-key press on the edge moves it. */
export const SIDEBAR_KEY_STEP_PX = 16;

/** The CSS variable the sidebar's width is drawn from. */
export const SIDEBAR_WIDTH_VAR = "--chappa-sidebar-width";

/** Anything but a known edge is the default, the left. */
export function clampNavBarPosition(v: unknown): NavBarPosition {
  return (NAV_BAR_POSITIONS as readonly unknown[]).includes(v) ? (v as NavBarPosition) : "left";
}

/** Anything but a known side is the default, the left. */
export function clampSidebarSide(v: unknown): SidebarSide {
  return (SIDEBAR_SIDES as readonly unknown[]).includes(v) ? (v as SidebarSide) : "left";
}

/** A stored width: a whole number of px within the stored range; anything
 *  that is not a number is the default. */
export function clampSidebarWidth(v: unknown): number {
  if (typeof v !== "number" || !Number.isFinite(v)) return DEFAULT_SIDEBAR_WIDTH;
  return Math.min(SIDEBAR_WIDTH_MAX, Math.max(SIDEBAR_WIDTH_MIN, Math.round(v)));
}

/** The width the sidebar is drawn at in a window `windowWidth` px wide: the
 *  stored width, kept between the minimum and half the window. A window
 *  too narrow for both keeps the minimum. Without a window width (no
 *  layout yet) only the stored range applies. */
export function fitSidebarWidth(width: number, windowWidth: number): number {
  const w = clampSidebarWidth(width);
  if (!(windowWidth > 0)) return w;
  const max = Math.max(SIDEBAR_WIDTH_MIN, Math.floor(windowWidth * SIDEBAR_MAX_WINDOW_SHARE));
  return Math.min(max, Math.max(SIDEBAR_WIDTH_MIN, w));
}

/** The width a drag that moved the pointer `dx` px from where it started
 *  asks for. The edge being dragged is the sidebar's inner one, so moving
 *  toward the terminals widens it whichever side it is on. */
export function dragSidebarWidth(startWidth: number, dx: number, side: SidebarSide, windowWidth: number): number {
  return fitSidebarWidth(side === "left" ? startWidth + dx : startWidth - dx, windowWidth);
}

// --- sidebar sections -------------------------------------------------------

/** Every sidebar section, in the built-in order. An id is `<group>.<name>`:
 *  the group is the block of the sidebar the section lives in (the
 *  Workspace part, or the expanded project), and a section only ever moves
 *  among its own group. The ids double as the sections' fold-state keys. */
export const SIDEBAR_SECTIONS = [
  "workspace.active",
  "workspace.commands",
  "workspace.terminals",
  "workspace.agents",
  "project.terminals",
  "project.commands",
  "project.agents",
  "project.scratchpads",
] as const;
export type SidebarSectionId = (typeof SIDEBAR_SECTIONS)[number];

/** The most ids a stored order keeps, and the longest id (mirror
 *  `project_model`). */
export const SECTION_ORDER_MAX = 64;
export const SECTION_ID_MAX_CHARS = 64;

/** The group a section id belongs to. */
export function sectionGroup(id: string): string {
  const dot = id.indexOf(".");
  return dot < 0 ? id : id.slice(0, dot);
}

/** A stored order as the settings carry it: strings only, no blanks, no
 *  repeats, within the stored limits. Ids this build does not know are
 *  kept here (a newer build may know them) and dropped when the order is
 *  applied. */
export function clampSectionOrder(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  const out: string[] = [];
  for (const id of v) {
    if (typeof id !== "string" || id === "" || [...id].length > SECTION_ID_MAX_CHARS) continue;
    if (out.includes(id)) continue;
    out.push(id);
    if (out.length >= SECTION_ORDER_MAX) break;
  }
  return out;
}

/**
 * The full order to draw: the stored ids this build knows, in their stored
 * order, then every known section the stored list lacks (one added since the
 * order was saved, or a list that names only some) at its built-in place:
 * right after the nearest section of its own group that precedes it in the
 * built-in order, or in front of its group when none does.
 */
export function normalizeSectionOrder(
  stored: readonly string[],
  known: readonly string[] = SIDEBAR_SECTIONS,
): string[] {
  const knownSet = new Set(known);
  const out: string[] = [];
  for (const id of stored) if (knownSet.has(id) && !out.includes(id)) out.push(id);
  known.forEach((id, i) => {
    if (out.includes(id)) return;
    const group = sectionGroup(id);
    let at = -1;
    for (let j = i - 1; j >= 0 && at < 0; j--) {
      if (sectionGroup(known[j]) !== group) continue;
      const k = out.indexOf(known[j]);
      if (k >= 0) at = k + 1;
    }
    if (at < 0) {
      const first = out.findIndex((x) => sectionGroup(x) === group);
      at = first < 0 ? out.length : first;
    }
    out.splice(at, 0, id);
  });
  return out;
}

/** The ids of one group, in `order`. */
export function groupOrder(order: readonly string[], group: string): string[] {
  return order.filter((id) => sectionGroup(id) === group);
}

/** Put `groupIds` (a permutation of the group's ids) back into the slots
 *  that group holds in `order`; the other groups stay where they are. */
function placeGroup(order: readonly string[], group: string, groupIds: readonly string[]): string[] {
  let k = 0;
  return order.map((id) => (sectionGroup(id) === group ? groupIds[k++] : id));
}

/** Whether `id` can move one place up (-1) or down (+1) in its group. */
export function canMoveSection(order: readonly string[], id: string, delta: -1 | 1): boolean {
  const ids = groupOrder(order, sectionGroup(id));
  const i = ids.indexOf(id);
  return i >= 0 && i + delta >= 0 && i + delta < ids.length;
}

/** `order` with `id` moved one place up (-1) or down (+1) among its own
 *  group; unchanged when it is already at that end. */
export function moveSection(order: readonly string[], id: string, delta: -1 | 1): string[] {
  if (!canMoveSection(order, id, delta)) return [...order];
  const group = sectionGroup(id);
  const ids = groupOrder(order, group);
  const i = ids.indexOf(id);
  [ids[i], ids[i + delta]] = [ids[i + delta], ids[i]];
  return placeGroup(order, group, ids);
}

/** `order` with `id` moved in front of `beforeId` (another section of its
 *  group), or to the end of its group when `beforeId` is null. Unchanged
 *  when either is not in the group. */
export function moveSectionBefore(order: readonly string[], id: string, beforeId: string | null): string[] {
  const group = sectionGroup(id);
  const ids = groupOrder(order, group);
  if (!ids.includes(id) || id === beforeId) return [...order];
  const rest = ids.filter((x) => x !== id);
  const at = beforeId === null ? rest.length : rest.indexOf(beforeId);
  if (at < 0) return [...order];
  rest.splice(at, 0, id);
  return placeGroup(order, group, rest);
}

/** One section as the sidebar draws it: its id and its elements, top to
 *  bottom (they are kept together and in this order when it moves). */
export interface SectionBlock {
  id: string;
  els: readonly HTMLElement[];
}

/**
 * Put one group's blocks in `order`. The blocks share a parent and sit
 * together in it; they are put back where the group was, so a pinned row
 * above them (a title, a project header) stays first. A no-op when the
 * elements are already in order, so focus and scroll positions survive the
 * settings notices that change nothing here.
 */
export function applySectionOrder(blocks: readonly SectionBlock[], order: readonly string[]): void {
  const first = blocks.find((b) => b.els.length > 0)?.els[0];
  const parent = first?.parentElement;
  if (!parent) return;
  const rank = (id: string): number => {
    const i = order.indexOf(id);
    return i < 0 ? Number.MAX_SAFE_INTEGER : i;
  };
  const want = [...blocks].sort((a, b) => rank(a.id) - rank(b.id)).flatMap((b) => [...b.els]);
  const owned = new Set(want);
  const have = [...parent.children].filter((c) => owned.has(c as HTMLElement));
  if (have.length === want.length && have.every((el, i) => el === want[i])) return;
  // The node right after the group's last element: everything goes back
  // in front of it.
  let after: ChildNode | null = have.length > 0 ? have[have.length - 1].nextSibling : null;
  while (after && owned.has(after as HTMLElement)) after = after.nextSibling;
  for (const el of want) parent.insertBefore(el, after);
}

// --- prefs and apply --------------------------------------------------------

/** The layout part of the settings. */
export interface LayoutPrefs {
  navBarPosition: NavBarPosition;
  sidebarSide: SidebarSide;
  sidebarWidth: number;
  /** The full order to draw (normalized). */
  sectionOrder: string[];
}

type LayoutSettings = Pick<SettingsDto, "navBarPosition" | "sidebarSide" | "sidebarWidth" | "sidebarSectionOrder">;

/** The layout prefs a settings value asks for. */
export function layoutPrefs(s: LayoutSettings): LayoutPrefs {
  return {
    navBarPosition: clampNavBarPosition(s.navBarPosition),
    sidebarSide: clampSidebarSide(s.sidebarSide),
    sidebarWidth: clampSidebarWidth(s.sidebarWidth),
    sectionOrder: normalizeSectionOrder(clampSectionOrder(s.sidebarSectionOrder)),
  };
}

/** The settings patch "Reset layout" writes: every layout setting back to
 *  its default (an empty section order is the built-in one). */
export function resetLayoutPatch(): LayoutSettings {
  return {
    navBarPosition: "left",
    sidebarSide: "left",
    sidebarWidth: DEFAULT_SIDEBAR_WIDTH,
    sidebarSectionOrder: [],
  };
}

/** What one window's layout is applied to. */
export interface LayoutTargets {
  /** The window's app root (the grid the bar, sidebar and terminals sit in). */
  root: HTMLElement;
  /** The sidebar. */
  sidebar: HTMLElement;
  /** The icon bar, told its edge (it lays its tabs out to match). */
  navBar?: { setPosition(position: NavBarPosition): void };
}

/** Draw the sidebar `px` wide. The default width leaves no inline style
 *  behind, so an untouched sidebar looks exactly as the stylesheet says. */
export function setSidebarWidth(sidebar: HTMLElement, px: number): void {
  if (px === DEFAULT_SIDEBAR_WIDTH) sidebar.style.removeProperty(SIDEBAR_WIDTH_VAR);
  else sidebar.style.setProperty(SIDEBAR_WIDTH_VAR, `${px}px`);
}

/** Apply the bar's edge, the sidebar's side and its width (fitted to a
 *  window `windowWidth` px wide). The section order is applied separately,
 *  by whoever owns the section elements (`applySectionOrder`). */
export function applyWindowLayout(t: LayoutTargets, p: LayoutPrefs, windowWidth: number): void {
  t.root.dataset.nav = p.navBarPosition;
  t.root.dataset.sidebar = p.sidebarSide;
  t.navBar?.setPosition(p.navBarPosition);
  setSidebarWidth(t.sidebar, fitSidebarWidth(p.sidebarWidth, windowWidth));
}

// --- the drag handle --------------------------------------------------------

export interface SidebarResizerOptions {
  /** The sidebar the handle resizes. */
  sidebar: HTMLElement;
  /** Which side the sidebar is on now. */
  side: () => SidebarSide;
  /** The stored width. */
  width: () => number;
  /** Remember a new width (called once a drag ends, on a key press, and
   *  on the double-click reset). */
  commit: (px: number) => void;
  /** The window's width; `window.innerWidth` by default. */
  windowWidth?: () => number;
}

/**
 * The handle on the sidebar's inner edge. Dragging it resizes the sidebar;
 * the width is redrawn at most once per animation frame (the terminals
 * re-fit through their own size observers, so a frame-rate redraw is what
 * bounds their resize calls too) and stored once, when the drag ends.
 * Double-click puts the default width back; the arrow keys move it.
 */
export class SidebarResizer {
  readonly el: HTMLElement;
  private drag: { startX: number; startWidth: number; last: number } | null = null;
  private pending: number | null = null;
  private frame: number | null = null;
  private unbind: (() => void) | null = null;

  constructor(private readonly opts: SidebarResizerOptions) {
    const el = document.createElement("div");
    el.className = "chappa-sidebar-grip";
    el.tabIndex = 0;
    el.setAttribute("role", "separator");
    el.setAttribute("aria-orientation", "vertical");
    el.setAttribute("aria-label", "Resize the sidebar");
    el.title = "Drag to resize the sidebar; double-click to reset";
    el.addEventListener("pointerdown", (e) => this.onPointerDown(e));
    el.addEventListener("dblclick", () => this.reset());
    el.addEventListener("keydown", (e) => this.onKeydown(e));
    this.el = el;
  }

  /** Whether a drag is under way. */
  get dragging(): boolean {
    return this.drag !== null;
  }

  /** Back to the default width. */
  reset(): void {
    this.cancelFrame();
    const px = fitSidebarWidth(DEFAULT_SIDEBAR_WIDTH, this.windowWidth());
    setSidebarWidth(this.opts.sidebar, px);
    this.opts.commit(DEFAULT_SIDEBAR_WIDTH);
  }

  dispose(): void {
    this.unbind?.();
    this.cancelFrame();
  }

  private windowWidth(): number {
    return this.opts.windowWidth ? this.opts.windowWidth() : typeof window === "undefined" ? 0 : window.innerWidth;
  }

  private current(): number {
    return fitSidebarWidth(this.opts.width(), this.windowWidth());
  }

  /** Redraw at `px` on the next frame; later calls in the same frame only
   *  replace the width that frame draws. */
  private preview(px: number): void {
    this.pending = px;
    if (typeof requestAnimationFrame === "undefined") {
      this.flush();
      return;
    }
    if (this.frame !== null) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = null;
      this.flush();
    });
  }

  private flush(): void {
    if (this.pending === null) return;
    setSidebarWidth(this.opts.sidebar, this.pending);
    this.pending = null;
  }

  private cancelFrame(): void {
    if (this.frame !== null && typeof cancelAnimationFrame !== "undefined") cancelAnimationFrame(this.frame);
    this.frame = null;
    this.pending = null;
  }

  private onPointerDown(e: PointerEvent | MouseEvent): void {
    if (e.button !== 0) return;
    e.preventDefault();
    const pointerId = (e as PointerEvent).pointerId;
    if (typeof pointerId === "number") {
      try {
        this.el.setPointerCapture?.(pointerId);
      } catch {
        // A pointer that is already gone cannot be captured; the window
        // listeners below still see the drag.
      }
    }
    const startWidth = this.current();
    this.drag = { startX: e.clientX, startWidth, last: startWidth };
    this.el.classList.add("dragging");
    document.documentElement.classList.add("chappa-sidebar-resizing");
    const move = (ev: Event): void => {
      if (!this.drag) return;
      const px = dragSidebarWidth(this.drag.startWidth, (ev as MouseEvent).clientX - this.drag.startX, this.opts.side(), this.windowWidth());
      this.drag.last = px;
      this.preview(px);
    };
    const up = (): void => {
      const drag = this.drag;
      this.unbind?.();
      if (!drag) return;
      this.flush();
      if (drag.last !== drag.startWidth) this.opts.commit(drag.last);
    };
    const cancel = (): void => {
      const drag = this.drag;
      this.unbind?.();
      this.cancelFrame();
      if (drag) setSidebarWidth(this.opts.sidebar, drag.startWidth);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", cancel);
    this.unbind = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", cancel);
      this.el.classList.remove("dragging");
      document.documentElement.classList.remove("chappa-sidebar-resizing");
      this.drag = null;
      this.unbind = null;
    };
  }

  private onKeydown(e: KeyboardEvent): void {
    const side = this.opts.side();
    // The arrow pointing toward the terminals widens the sidebar.
    const grow = side === "left" ? "ArrowRight" : "ArrowLeft";
    const shrink = side === "left" ? "ArrowLeft" : "ArrowRight";
    let next: number | null = null;
    const now = this.current();
    if (e.key === grow) next = now + SIDEBAR_KEY_STEP_PX;
    else if (e.key === shrink) next = now - SIDEBAR_KEY_STEP_PX;
    else if (e.key === "Home") next = SIDEBAR_WIDTH_MIN;
    else if (e.key === "End") next = SIDEBAR_WIDTH_MAX;
    else if (e.key === "Enter") {
      e.preventDefault();
      this.reset();
      return;
    }
    if (next === null) return;
    e.preventDefault();
    const px = fitSidebarWidth(next, this.windowWidth());
    setSidebarWidth(this.opts.sidebar, px);
    if (px !== now) this.opts.commit(px);
  }
}

/** The layout's CSS, appended to the app stylesheet by app.ts. The app root
 *  is a grid whose areas follow the bar's edge and the sidebar's side; the
 *  handle has a column of its own that takes no width (it overhangs the
 *  sidebar's edge by its negative margins). */
export const LAYOUT_CSS = `
.chappa-app{display:grid;grid-template-columns:auto auto auto minmax(0,1fr);grid-template-rows:minmax(0,1fr);grid-template-areas:"nav side grip main";}
.chappa-app > .chappa-activity-bar{grid-area:nav;min-width:0;min-height:0;}
.chappa-app > .chappa-rail{grid-area:side;min-height:0;}
.chappa-app > .chappa-sidebar-grip{grid-area:grip;}
.chappa-app > .chappa-stack{grid-area:main;min-height:0;}
.chappa-app[data-nav="left"][data-sidebar="right"]{grid-template-columns:auto minmax(0,1fr) auto auto;grid-template-areas:"nav main grip side";}
.chappa-app[data-nav="right"][data-sidebar="left"]{grid-template-columns:auto auto minmax(0,1fr) auto;grid-template-areas:"side grip main nav";}
.chappa-app[data-nav="right"][data-sidebar="right"]{grid-template-columns:minmax(0,1fr) auto auto auto;grid-template-areas:"main grip side nav";}
.chappa-app[data-nav="top"]{grid-template-columns:auto auto minmax(0,1fr);grid-template-rows:auto minmax(0,1fr);grid-template-areas:"nav nav nav" "side grip main";}
.chappa-app[data-nav="top"][data-sidebar="right"]{grid-template-columns:minmax(0,1fr) auto auto;grid-template-areas:"nav nav nav" "main grip side";}
.chappa-app[data-nav="bottom"]{grid-template-columns:auto auto minmax(0,1fr);grid-template-rows:minmax(0,1fr) auto;grid-template-areas:"side grip main" "nav nav nav";}
.chappa-app[data-nav="bottom"][data-sidebar="right"]{grid-template-columns:minmax(0,1fr) auto auto;grid-template-areas:"main grip side" "nav nav nav";}
.chappa-app[data-sidebar="right"] > .chappa-rail{border-right:0;border-left:1px solid var(--ui-divider);}
.chappa-sidebar-grip{position:relative;z-index:6;width:6px;margin:0 -3px;cursor:col-resize;outline:none;touch-action:none;}
.chappa-sidebar-grip::before{content:"";position:absolute;top:0;bottom:0;left:2px;width:2px;background:transparent;}
.chappa-sidebar-grip:hover::before,.chappa-sidebar-grip:focus-visible::before,.chappa-sidebar-grip.dragging::before{background:var(--ui-accent);}
.chappa-rail[hidden] + .chappa-sidebar-grip{display:none;}
.chappa-sidebar-resizing,.chappa-sidebar-resizing *{cursor:col-resize !important;user-select:none !important;}
.chappa-section-dragging{opacity:.55;}
.chappa-drop-before{box-shadow:0 -2px 0 0 var(--ui-accent);}
.chappa-drop-after{box-shadow:0 2px 0 0 var(--ui-accent);}
`;
