// Reordering a column of sections: drag a section by its header (a line
// shows where it will land), or use the header's menu (Move up / Move down)
// or Alt+Up / Alt+Down on a focused header. The helper only reports the
// move; the owner decides the new order, applies and remembers it.

import { registerDismiss } from "./dismiss";

/** One section the sorter can move. */
export interface SortableSection {
  id: string;
  /** The header that is dragged and that carries the menu. */
  header: HTMLElement;
  /** The section's elements, top to bottom (the header among them). */
  els: readonly HTMLElement[];
}

export interface SortableOptions {
  /** The group's sections, in any order: the sorter reads their order from
   *  the document on every gesture (so a reorder in between is seen) and
   *  skips the ones not showing. */
  sections: () => readonly SortableSection[];
  /** Move `id` in front of `beforeId`, or last when that is null. */
  onMove: (id: string, beforeId: string | null) => void;
  /** Where the header menu is put (the app root, so it goes with the app). */
  menuHost: HTMLElement;
}

/** How far the pointer must travel before a press on a header becomes a
 *  drag; a shorter press stays a click (the header folds its section). */
export const DRAG_THRESHOLD_PX = 4;

/** The slot a pointer at `y` drops into, given the vertical middles of the
 *  sections in order: before the first section whose middle is below it. */
export function dropSlot(mids: readonly number[], y: number): number {
  let i = 0;
  while (i < mids.length && y > mids[i]) i++;
  return i;
}

/** Whether dropping the section at `from` into `slot` changes anything
 *  (the slots right above and right below it are where it already is). */
export function isRealMove(from: number, slot: number): boolean {
  return slot !== from && slot !== from + 1;
}

/** Whether a section is showing at all (a hidden one is no drop target and
 *  is skipped by Move up / Move down). */
export function isShown(s: SortableSection): boolean {
  return s.els.some((el) => !el.hidden && el.style.display !== "none");
}

/** `sections` in document order. */
export function inDocumentOrder<T extends SortableSection>(sections: readonly T[]): T[] {
  return [...sections].sort((a, b) => {
    const x = a.els[0];
    const y = b.els[0];
    if (!x || !y || x === y) return 0;
    return x.compareDocumentPosition(y) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1;
  });
}

const DROP_BEFORE = "chappa-drop-before";
const DROP_AFTER = "chappa-drop-after";
const DRAGGING = "chappa-section-dragging";

/** A control inside a header keeps its own press (an add button, a menu). */
function onControl(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  return !!el?.closest?.("button, input, select, textarea, a");
}

function middle(s: SortableSection): number {
  const top = s.els[0]?.getBoundingClientRect().top ?? 0;
  const last = s.els[s.els.length - 1];
  const bottom = last ? last.getBoundingClientRect().bottom : top;
  return (top + bottom) / 2;
}

/**
 * Make one group of sections reorderable. Headers already in the group are
 * wired once, when the sorter is built; `sections()` must keep returning
 * the same headers.
 */
export class SectionSorter {
  private drag: {
    id: string;
    startY: number;
    started: boolean;
    slot: number;
  } | null = null;
  /** A drag just ended on this header: the click that follows is not a fold. */
  private swallowClick = false;
  private menu: HTMLElement | null = null;
  private menuFor: string | null = null;
  private readonly unbinds: (() => void)[] = [];
  /** The showing sections, top to bottom. */
  private readonly sections: () => SortableSection[];

  constructor(private readonly opts: SortableOptions) {
    for (const s of opts.sections()) this.wire(s.header, s.id);
    this.sections = () => inDocumentOrder(opts.sections()).filter(isShown);
    const onMove = (e: Event): void => this.onPointerMove(e as MouseEvent);
    const onUp = (): void => this.onPointerUp();
    const onCancel = (): void => this.endDrag(false);
    const onClick = (e: Event): void => {
      if (!this.swallowClick) return;
      this.swallowClick = false;
      e.stopPropagation();
      e.preventDefault();
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onCancel);
    // Capture on the window runs before the header's own fold listener.
    window.addEventListener("click", onClick, true);
    this.unbinds.push(() => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onCancel);
      window.removeEventListener("click", onClick, true);
    });
  }

  /** The header menu, while open (tests). */
  get openMenu(): HTMLElement | null {
    return this.menu && this.menu.style.display !== "none" ? this.menu : null;
  }

  /** Move `id` one place up (-1) or down (+1); false at that end. Focus
   *  stays on its header, which a move re-inserts. */
  step(id: string, delta: -1 | 1): boolean {
    const sections = this.sections();
    const from = sections.findIndex((s) => s.id === id);
    const to = from + delta;
    if (from < 0 || to < 0 || to >= sections.length) return false;
    const header = sections[from].header;
    const focused = typeof document !== "undefined" && document.activeElement === header;
    this.opts.onMove(id, sections[delta < 0 ? to : to + 1]?.id ?? null);
    if (focused) header.focus();
    return true;
  }

  dispose(): void {
    this.endDrag(false);
    for (const u of this.unbinds.splice(0)) u();
    this.menu?.remove();
    this.menu = null;
  }

  private wire(header: HTMLElement, id: string): void {
    // Focusable, so the menu and the Alt+arrow moves are reachable without
    // a pointer.
    if (header.tabIndex < 0) header.tabIndex = 0;
    header.classList.add("chappa-sortable-header");
    const onDown = (e: Event): void => {
      const m = e as MouseEvent;
      if (m.button !== 0 || onControl(m.target)) return;
      const sections = this.sections();
      const from = sections.findIndex((s) => s.id === id);
      if (from < 0) return;
      this.drag = { id, startY: m.clientY, started: false, slot: from };
    };
    const onMenu = (e: Event): void => {
      const m = e as MouseEvent;
      if (onControl(m.target)) return;
      m.preventDefault();
      m.stopPropagation();
      let x = m.clientX;
      let y = m.clientY;
      // A keyboard-opened menu has no pointer position: put it under the
      // header.
      if (!x && !y) {
        const r = header.getBoundingClientRect();
        x = r.left;
        y = r.bottom;
      }
      this.showMenu(id, x, y);
    };
    const onKey = (e: KeyboardEvent): void => {
      if (e.target !== header) return;
      if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
        e.preventDefault();
        this.step(id, e.key === "ArrowUp" ? -1 : 1);
        return;
      }
      if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) {
        e.preventDefault();
        const r = header.getBoundingClientRect();
        this.showMenu(id, r.left, r.bottom);
      }
    };
    header.addEventListener("pointerdown", onDown);
    header.addEventListener("contextmenu", onMenu);
    header.addEventListener("keydown", onKey);
    this.unbinds.push(() => {
      header.removeEventListener("pointerdown", onDown);
      header.removeEventListener("contextmenu", onMenu);
      header.removeEventListener("keydown", onKey);
      header.classList.remove("chappa-sortable-header");
    });
  }

  private onPointerMove(e: MouseEvent): void {
    const drag = this.drag;
    if (!drag) return;
    if (!drag.started) {
      if (Math.abs(e.clientY - drag.startY) < DRAG_THRESHOLD_PX) return;
      drag.started = true;
      this.hideMenu();
      document.documentElement.classList.add("chappa-section-sorting");
    }
    const sections = this.sections();
    const from = sections.findIndex((s) => s.id === drag.id);
    if (from < 0) {
      this.endDrag(false);
      return;
    }
    drag.slot = dropSlot(sections.map(middle), e.clientY);
    this.paint(sections, from, drag.slot);
  }

  private onPointerUp(): void {
    const drag = this.drag;
    if (!drag) return;
    const moved = drag.started;
    this.endDrag(moved);
    // The click that ends this press lands on the header: it must not fold.
    if (moved) {
      this.swallowClick = true;
      setTimeout(() => {
        this.swallowClick = false;
      }, 0);
    }
  }

  /** Finish a drag; `drop` makes the move if it changes anything. */
  private endDrag(drop: boolean): void {
    const drag = this.drag;
    this.drag = null;
    const sections = this.sections();
    this.paint(sections, -1, -1);
    document.documentElement.classList.remove("chappa-section-sorting");
    if (!drag || !drop) return;
    const from = sections.findIndex((s) => s.id === drag.id);
    if (from >= 0 && isRealMove(from, drag.slot)) this.opts.onMove(drag.id, sections[drag.slot]?.id ?? null);
  }

  /** Dim the dragged section and draw the drop line (none when the drop
   *  would leave it where it is). `from` -1 clears both. */
  private paint(sections: readonly SortableSection[], from: number, slot: number): void {
    sections.forEach((s, i) => {
      for (const el of s.els) {
        el.classList.toggle(DRAGGING, i === from);
        el.classList.remove(DROP_AFTER);
      }
      s.header.classList.toggle(DROP_BEFORE, from >= 0 && i === slot && isRealMove(from, slot));
    });
    if (from >= 0 && slot === sections.length && isRealMove(from, slot)) {
      const last = sections[sections.length - 1];
      last?.els[last.els.length - 1]?.classList.add(DROP_AFTER);
    }
  }

  // --- the header menu -----------------------------------------------------

  private ensureMenu(): HTMLElement {
    if (this.menu) return this.menu;
    const menu = document.createElement("div");
    menu.className = "chappa-row-menu chappa-section-menu";
    menu.setAttribute("role", "menu");
    menu.style.display = "none";
    const item = (label: string, action: string, delta: -1 | 1): void => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-row-menu-item";
      btn.textContent = label;
      btn.dataset.action = action;
      btn.setAttribute("role", "menuitem");
      btn.addEventListener("click", () => {
        const id = this.menuFor;
        this.hideMenu();
        if (id !== null) this.step(id, delta);
      });
      menu.appendChild(btn);
    };
    item("Move up", "move-up", -1);
    item("Move down", "move-down", 1);
    menu.addEventListener("keydown", (e) => {
      const items = [...menu.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")];
      const i = items.indexOf(document.activeElement as HTMLButtonElement);
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const n = items.length;
        if (n > 0) items[(i + (e.key === "ArrowDown" ? 1 : n - 1)) % n].focus();
      } else if (e.key === "Escape" || e.key === "Tab") {
        e.preventDefault();
        this.hideMenu();
      }
    });
    this.opts.menuHost.appendChild(menu);
    this.unbinds.push(
      registerDismiss({
        isOpen: () => this.openMenu !== null,
        dismiss: () => this.hideMenu(),
        inside: [menu],
        escape: true,
      }),
    );
    this.menu = menu;
    return menu;
  }

  private showMenu(id: string, x: number, y: number): void {
    const menu = this.ensureMenu();
    const sections = this.sections();
    const i = sections.findIndex((s) => s.id === id);
    if (i < 0) return;
    this.menuFor = id;
    const up = menu.querySelector<HTMLButtonElement>('[data-action="move-up"]')!;
    const down = menu.querySelector<HTMLButtonElement>('[data-action="move-down"]')!;
    up.disabled = i === 0;
    down.disabled = i === sections.length - 1;
    menu.style.display = "block";
    const rect = menu.getBoundingClientRect();
    menu.style.left = `${Math.max(0, Math.min(x, window.innerWidth - rect.width))}px`;
    menu.style.top = `${Math.max(0, Math.min(y, window.innerHeight - rect.height))}px`;
    (up.disabled ? down : up).focus();
  }

  /** Close the menu; focus that was in it goes back to its header. */
  private hideMenu(): void {
    const id = this.menuFor;
    this.menuFor = null;
    if (!this.menu) return;
    const hadFocus = this.menu.contains(document.activeElement);
    this.menu.style.display = "none";
    if (hadFocus && id !== null) this.sections().find((s) => s.id === id)?.header.focus();
  }
}

/** The sorter's CSS (the drop line and the dimmed section live in the
 *  layout sheet), appended to the app stylesheet by app.ts. */
export const SORTABLE_CSS = `
.chappa-sortable-header:focus-visible{outline:1px solid var(--ui-accent);outline-offset:-1px;}
.chappa-section-sorting,.chappa-section-sorting *{cursor:grabbing !important;user-select:none !important;}
`;
