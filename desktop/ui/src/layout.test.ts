// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import {
  DEFAULT_SIDEBAR_WIDTH,
  SIDEBAR_KEY_STEP_PX,
  SIDEBAR_SECTIONS,
  SIDEBAR_WIDTH_MAX,
  SIDEBAR_WIDTH_MIN,
  SIDEBAR_WIDTH_VAR,
  SidebarResizer,
  applySectionOrder,
  applyWindowLayout,
  canMoveSection,
  clampNavBarPosition,
  clampSectionOrder,
  clampSidebarSide,
  clampSidebarWidth,
  dragSidebarWidth,
  fitSidebarWidth,
  layoutPrefs,
  moveSection,
  moveSectionBefore,
  normalizeSectionOrder,
  resetLayoutPatch,
  sectionGroup,
  setSidebarWidth,
  type SidebarSide,
} from "./layout";
import { clampSettings, defaultSettings } from "./settings";

const DEFAULT_ORDER = [...SIDEBAR_SECTIONS];

function pointer(target: EventTarget, type: string, clientX: number): void {
  target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX }));
}

function key(target: HTMLElement, k: string): KeyboardEvent {
  const e = new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true });
  target.dispatchEvent(e);
  return e;
}

const widthOf = (el: HTMLElement): string => el.style.getPropertyValue(SIDEBAR_WIDTH_VAR);

describe("layout prefs", () => {
  it("defaults to the bar and sidebar on the left at the built-in width and order", () => {
    const p = layoutPrefs(defaultSettings());
    expect(p).toEqual({
      navBarPosition: "left",
      sidebarSide: "left",
      sidebarWidth: DEFAULT_SIDEBAR_WIDTH,
      sectionOrder: DEFAULT_ORDER,
    });
    expect(resetLayoutPatch()).toEqual({
      navBarPosition: "left",
      sidebarSide: "left",
      sidebarWidth: 260,
      sidebarSectionOrder: [],
    });
  });

  it("keeps known words and turns anything else into the default", () => {
    for (const v of ["left", "right", "top", "bottom"] as const) expect(clampNavBarPosition(v)).toBe(v);
    expect(clampNavBarPosition("diagonal")).toBe("left");
    expect(clampNavBarPosition(3)).toBe("left");
    expect(clampSidebarSide("right")).toBe("right");
    expect(clampSidebarSide("top")).toBe("left");
    expect(clampSidebarSide(undefined)).toBe("left");
  });

  it("keeps a stored width in range, whole, and a non-number at the default", () => {
    expect(clampSidebarWidth(321.6)).toBe(322);
    expect(clampSidebarWidth(10)).toBe(SIDEBAR_WIDTH_MIN);
    expect(clampSidebarWidth(99999)).toBe(SIDEBAR_WIDTH_MAX);
    expect(clampSidebarWidth("wide")).toBe(DEFAULT_SIDEBAR_WIDTH);
    expect(clampSidebarWidth(Number.NaN)).toBe(DEFAULT_SIDEBAR_WIDTH);
  });

  it("round-trips through the settings clamp, dropping junk from the section order", () => {
    const s = clampSettings({
      ...defaultSettings(),
      navBarPosition: "bottom",
      sidebarSide: "right",
      sidebarWidth: 410,
      sidebarSectionOrder: ["project.agents", 7, "", "project.agents", "later.section"] as unknown as string[],
    });
    expect(s.navBarPosition).toBe("bottom");
    expect(s.sidebarSide).toBe("right");
    expect(s.sidebarWidth).toBe(410);
    // An id this build does not know is kept in the stored list (a newer
    // build may know it) and left out of what is drawn.
    expect(s.sidebarSectionOrder).toEqual(["project.agents", "later.section"]);
    expect(layoutPrefs(s).sectionOrder).not.toContain("later.section");
    const junk = clampSettings({ ...defaultSettings(), navBarPosition: "up", sidebarWidth: "x", sidebarSectionOrder: "a" } as unknown as Partial<ReturnType<typeof defaultSettings>>);
    expect(junk.navBarPosition).toBe("left");
    expect(junk.sidebarWidth).toBe(DEFAULT_SIDEBAR_WIDTH);
    expect(junk.sidebarSectionOrder).toEqual([]);
  });

  it("caps the stored section order's length and id size", () => {
    const many = Array.from({ length: 100 }, (_, i) => `s.${i}`);
    expect(clampSectionOrder(many)).toHaveLength(64);
    expect(clampSectionOrder(["x".repeat(65), "ok.id"])).toEqual(["ok.id"]);
  });
});

describe("sidebar width", () => {
  it("keeps the drawn width between the minimum and half the window", () => {
    expect(fitSidebarWidth(260, 1200)).toBe(260);
    expect(fitSidebarWidth(900, 1200)).toBe(600);
    expect(fitSidebarWidth(150, 1200)).toBe(SIDEBAR_WIDTH_MIN);
    // A window too narrow for both keeps the minimum.
    expect(fitSidebarWidth(300, 300)).toBe(SIDEBAR_WIDTH_MIN);
    // No window width yet: only the stored range applies.
    expect(fitSidebarWidth(900, 0)).toBe(900);
  });

  it("widens when the inner edge moves toward the terminals, on either side", () => {
    expect(dragSidebarWidth(260, 40, "left", 1200)).toBe(300);
    expect(dragSidebarWidth(260, -40, "left", 1200)).toBe(220);
    expect(dragSidebarWidth(260, -40, "right", 1200)).toBe(300);
    expect(dragSidebarWidth(260, 40, "right", 1200)).toBe(220);
    expect(dragSidebarWidth(260, 5000, "left", 1200)).toBe(600);
    expect(dragSidebarWidth(260, -5000, "left", 1200)).toBe(SIDEBAR_WIDTH_MIN);
  });

  it("leaves no inline width at the default", () => {
    const el = document.createElement("aside");
    setSidebarWidth(el, 333);
    expect(widthOf(el)).toBe("333px");
    setSidebarWidth(el, DEFAULT_SIDEBAR_WIDTH);
    expect(widthOf(el)).toBe("");
  });
});

describe("applyWindowLayout", () => {
  it("marks the root with the bar's edge and the sidebar's side, tells the bar, and fits the width", () => {
    const root = document.createElement("div");
    const sidebar = document.createElement("aside");
    const navBar = { setPosition: vi.fn() };
    const prefs = layoutPrefs({ ...defaultSettings(), navBarPosition: "top", sidebarSide: "right", sidebarWidth: 900 });
    applyWindowLayout({ root, sidebar, navBar }, prefs, 1000);
    expect(root.dataset.nav).toBe("top");
    expect(root.dataset.sidebar).toBe("right");
    expect(navBar.setPosition).toHaveBeenCalledWith("top");
    expect(widthOf(sidebar)).toBe("500px");
    for (const pos of ["left", "right", "bottom"] as const) {
      applyWindowLayout({ root, sidebar, navBar }, { ...prefs, navBarPosition: pos, sidebarSide: "left", sidebarWidth: 260 }, 1000);
      expect(root.dataset.nav).toBe(pos);
      expect(root.dataset.sidebar).toBe("left");
    }
    expect(widthOf(sidebar)).toBe("");
  });
});

describe("section order", () => {
  it("is the built-in order when nothing is stored", () => {
    expect(normalizeSectionOrder([])).toEqual(DEFAULT_ORDER);
  });

  it("drops ids it does not know and repeats", () => {
    const stored = ["project.agents", "gone.section", "project.terminals", "project.agents"];
    const out = normalizeSectionOrder(stored);
    expect(out).not.toContain("gone.section");
    expect(out.filter((id) => id === "project.agents")).toHaveLength(1);
    expect(out.indexOf("project.agents")).toBeLessThan(out.indexOf("project.terminals"));
  });

  it("puts a section the stored order lacks at its built-in place", () => {
    // Saved before the scratchpads section existed, with agents moved up.
    const stored = DEFAULT_ORDER.filter((id) => id !== "project.scratchpads");
    const moved = moveSection(stored, "project.agents", -1);
    const out = normalizeSectionOrder(moved);
    expect(out).toHaveLength(DEFAULT_ORDER.length);
    // Its built-in predecessor is project.agents: it lands right after it.
    expect(out.indexOf("project.scratchpads")).toBe(out.indexOf("project.agents") + 1);
    // A section whose built-in predecessors are all missing goes first.
    expect(normalizeSectionOrder(["workspace.agents"], DEFAULT_ORDER)[0]).toBe("workspace.active");
  });

  it("moves a section up or down among its own group only", () => {
    const down = moveSection(DEFAULT_ORDER, "workspace.active", 1);
    expect(down.slice(0, 4)).toEqual(["workspace.commands", "workspace.active", "workspace.terminals", "workspace.agents"]);
    expect(down.slice(4)).toEqual(DEFAULT_ORDER.slice(4));
    const up = moveSection(down, "workspace.active", -1);
    expect(up).toEqual(DEFAULT_ORDER);
    // At its group's ends a section stays, even with another group beyond.
    expect(canMoveSection(DEFAULT_ORDER, "workspace.agents", 1)).toBe(false);
    expect(moveSection(DEFAULT_ORDER, "workspace.agents", 1)).toEqual(DEFAULT_ORDER);
    expect(canMoveSection(DEFAULT_ORDER, "project.terminals", -1)).toBe(false);
    expect(moveSection(DEFAULT_ORDER, "project.terminals", -1)).toEqual(DEFAULT_ORDER);
    expect(canMoveSection(DEFAULT_ORDER, "project.terminals", 1)).toBe(true);
  });

  it("drops a section in front of another, or at its group's end", () => {
    const a = moveSectionBefore(DEFAULT_ORDER, "project.scratchpads", "project.terminals");
    expect(a.filter((id) => sectionGroup(id) === "project")).toEqual([
      "project.scratchpads",
      "project.terminals",
      "project.commands",
      "project.agents",
    ]);
    const b = moveSectionBefore(DEFAULT_ORDER, "workspace.active", null);
    expect(b.slice(0, 4)).toEqual(["workspace.commands", "workspace.terminals", "workspace.agents", "workspace.active"]);
    // Across groups, or onto itself: nothing moves.
    expect(moveSectionBefore(DEFAULT_ORDER, "workspace.active", "project.agents")).toEqual(DEFAULT_ORDER);
    expect(moveSectionBefore(DEFAULT_ORDER, "workspace.active", "workspace.active")).toEqual(DEFAULT_ORDER);
  });

  it("reorders a group's elements in place, keeping what is around them", () => {
    const parent = document.createElement("div");
    const mk = (name: string): HTMLElement => {
      const el = document.createElement("div");
      el.dataset.name = name;
      return el;
    };
    const head = mk("head");
    const [a1, a2, b, c] = [mk("a1"), mk("a2"), mk("b"), mk("c")];
    const tail = mk("tail");
    parent.append(head, a1, a2, b, c, tail);
    const blocks = [
      { id: "g.a", els: [a1, a2] },
      { id: "g.b", els: [b] },
      { id: "g.c", els: [c] },
    ];
    const names = (): string[] => [...parent.children].map((el) => (el as HTMLElement).dataset.name!);
    applySectionOrder(blocks, ["g.c", "g.a", "g.b"]);
    expect(names()).toEqual(["head", "c", "a1", "a2", "b", "tail"]);
    // Already in order: nothing is touched.
    const spy = vi.spyOn(parent, "insertBefore");
    applySectionOrder(blocks, ["g.c", "g.a", "g.b"]);
    expect(spy).not.toHaveBeenCalled();
    spy.mockRestore();
    // An id missing from the order goes last.
    applySectionOrder(blocks, ["g.b"]);
    expect(names()).toEqual(["head", "b", "a1", "a2", "c", "tail"]);
  });
});

describe("SidebarResizer", () => {
  function make(side: SidebarSide = "left", stored = 260) {
    const sidebar = document.createElement("aside");
    let width = stored;
    let s = side;
    const commit = vi.fn((px: number) => {
      width = px;
    });
    const grip = new SidebarResizer({
      sidebar,
      side: () => s,
      width: () => width,
      commit,
      windowWidth: () => 1000,
    });
    document.body.append(sidebar, grip.el);
    return {
      sidebar,
      grip,
      commit,
      setSide: (v: SidebarSide) => {
        s = v;
      },
      done: () => {
        grip.dispose();
        sidebar.remove();
        grip.el.remove();
      },
    };
  }

  it("is a focusable vertical separator", () => {
    const { grip, done } = make();
    expect(grip.el.getAttribute("role")).toBe("separator");
    expect(grip.el.getAttribute("aria-orientation")).toBe("vertical");
    expect(grip.el.tabIndex).toBe(0);
    done();
  });

  it("follows a drag and stores the width once, when it ends", () => {
    const { sidebar, grip, commit, done } = make();
    pointer(grip.el, "pointerdown", 260);
    expect(grip.dragging).toBe(true);
    pointer(window, "pointermove", 300);
    pointer(window, "pointermove", 340);
    expect(commit).not.toHaveBeenCalled();
    pointer(window, "pointerup", 340);
    expect(grip.dragging).toBe(false);
    expect(widthOf(sidebar)).toBe("340px");
    expect(commit).toHaveBeenCalledTimes(1);
    expect(commit).toHaveBeenCalledWith(340);
    // Moves after the drag ended do nothing.
    pointer(window, "pointermove", 600);
    expect(widthOf(sidebar)).toBe("340px");
    done();
  });

  it("keeps a drag between the minimum and half the window", () => {
    const { sidebar, grip, commit, done } = make();
    pointer(grip.el, "pointerdown", 260);
    pointer(window, "pointermove", 5000);
    pointer(window, "pointerup", 5000);
    expect(commit).toHaveBeenLastCalledWith(500);
    pointer(grip.el, "pointerdown", 500);
    pointer(window, "pointermove", -5000);
    pointer(window, "pointerup", -5000);
    expect(commit).toHaveBeenLastCalledWith(SIDEBAR_WIDTH_MIN);
    expect(widthOf(sidebar)).toBe(`${SIDEBAR_WIDTH_MIN}px`);
    done();
  });

  it("widens a right-hand sidebar when its edge moves left", () => {
    const { grip, commit, done } = make("right");
    pointer(grip.el, "pointerdown", 700);
    pointer(window, "pointermove", 650);
    pointer(window, "pointerup", 650);
    expect(commit).toHaveBeenCalledWith(310);
    done();
  });

  it("stores nothing for a press that does not move, and puts the width back on a cancel", () => {
    const { sidebar, grip, commit, done } = make("left", 300);
    pointer(grip.el, "pointerdown", 300);
    pointer(window, "pointerup", 300);
    expect(commit).not.toHaveBeenCalled();
    pointer(grip.el, "pointerdown", 300);
    pointer(window, "pointermove", 400);
    pointer(window, "pointercancel", 400);
    expect(commit).not.toHaveBeenCalled();
    expect(widthOf(sidebar)).toBe("300px");
    done();
  });

  it("resets to the default on a double-click", () => {
    const { sidebar, grip, commit, done } = make("left", 400);
    grip.el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    expect(commit).toHaveBeenCalledWith(DEFAULT_SIDEBAR_WIDTH);
    expect(widthOf(sidebar)).toBe("");
    done();
  });

  it("moves with the arrow keys, toward the terminals to widen", () => {
    const { grip, commit, setSide, done } = make();
    expect(key(grip.el, "ArrowRight").defaultPrevented).toBe(true);
    expect(commit).toHaveBeenLastCalledWith(260 + SIDEBAR_KEY_STEP_PX);
    key(grip.el, "ArrowLeft");
    expect(commit).toHaveBeenLastCalledWith(260);
    setSide("right");
    key(grip.el, "ArrowLeft");
    expect(commit).toHaveBeenLastCalledWith(260 + SIDEBAR_KEY_STEP_PX);
    key(grip.el, "End");
    expect(commit).toHaveBeenLastCalledWith(500);
    key(grip.el, "Home");
    expect(commit).toHaveBeenLastCalledWith(SIDEBAR_WIDTH_MIN);
    key(grip.el, "Enter");
    expect(commit).toHaveBeenLastCalledWith(DEFAULT_SIDEBAR_WIDTH);
    done();
  });
});
