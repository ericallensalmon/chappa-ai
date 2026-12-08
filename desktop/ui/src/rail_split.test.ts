// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  RAIL_PART_MIN_PX,
  RAIL_SPLIT_DEFAULT_SHARE,
  RAIL_SPLIT_KEY_STEP_PX,
  RailSplit,
  allocateRailSplit,
  clampSidebarOrder,
  clampSidebarShows,
  readProjectsShare,
  writeProjectsShare,
} from "./rail_split";

const SHARE_KEY = "chappa-ai.rail-split.projects-share";

/** jsdom lays nothing out: give an element the height a browser would. */
function setHeight(el: Element, prop: "clientHeight" | "offsetHeight", px: number): void {
  Object.defineProperty(el, prop, { configurable: true, get: () => px });
}

interface Sized {
  split: RailSplit;
  head: HTMLElement;
  projectsBody: HTMLElement;
  workspaceBody: HTMLElement;
}

/** A split whose rail is `rail` px tall (divider 5 px), with the given
 *  content heights: the projects part's pinned head plus its body, and the
 *  Workspace part's body. */
function sized(rail: number, head: number, projects: number, workspace: number): Sized {
  const headEl = document.createElement("div");
  headEl.className = "chappa-project-bar";
  const p = document.createElement("div");
  p.className = "p-content";
  const w = document.createElement("div");
  w.className = "w-content";
  const split = new RailSplit({ projectsHead: headEl, projects: [p], workspace: [w] });
  setHeight(split.el, "clientHeight", rail);
  setHeight(split.divider, "offsetHeight", 5);
  setHeight(headEl, "offsetHeight", head);
  const projectsBody = split.part("projects").querySelector<HTMLElement>(".chappa-rail-part-body")!;
  const workspaceBody = split.part("workspace").querySelector<HTMLElement>(".chappa-rail-part-body")!;
  setHeight(projectsBody, "offsetHeight", projects);
  setHeight(workspaceBody, "offsetHeight", workspace);
  split.layout();
  return { split, head: headEl, projectsBody, workspaceBody };
}

const heightOf = (el: HTMLElement): number => parseInt(el.style.height, 10);

function pointer(target: EventTarget, type: string, clientY: number): void {
  target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientY }));
}

function key(target: HTMLElement, k: string): KeyboardEvent {
  const e = new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true });
  target.dispatchEvent(e);
  return e;
}

beforeEach(() => localStorage.clear());
afterEach(() => localStorage.clear());

describe("allocateRailSplit", () => {
  const base = { available: 600, topShare: 0.5, minPart: RAIL_PART_MIN_PX };

  it("splits by the share while both parts have more content than their share", () => {
    expect(allocateRailSplit({ ...base, topContent: 1000, bottomContent: 1000 })).toEqual({ top: 300, bottom: 300 });
    expect(allocateRailSplit({ ...base, topShare: 0.25, topContent: 1000, bottomContent: 1000 })).toEqual({
      top: 150,
      bottom: 450,
    });
  });

  it("gives a short top part's spare room to the bottom part: the divider sits where its content ends", () => {
    expect(allocateRailSplit({ ...base, topContent: 120, bottomContent: 1000 })).toEqual({ top: 120, bottom: 480 });
  });

  it("gives a short bottom part's spare room to the top part", () => {
    expect(allocateRailSplit({ ...base, topContent: 1000, bottomContent: 90 })).toEqual({ top: 510, bottom: 90 });
  });

  it("when both fit, the top part keeps its content height and the bottom takes the rest", () => {
    expect(allocateRailSplit({ ...base, topContent: 100, bottomContent: 200 })).toEqual({ top: 100, bottom: 500 });
  });

  it("never squeezes a part below the minimum, nor past the room there is", () => {
    expect(allocateRailSplit({ ...base, topShare: 0, topContent: 1000, bottomContent: 1000 })).toEqual({
      top: RAIL_PART_MIN_PX,
      bottom: 600 - RAIL_PART_MIN_PX,
    });
    expect(allocateRailSplit({ ...base, topShare: 1, topContent: 1000, bottomContent: 1000 })).toEqual({
      top: 600 - RAIL_PART_MIN_PX,
      bottom: RAIL_PART_MIN_PX,
    });
    expect(allocateRailSplit({ ...base, available: 0, topContent: 10, bottomContent: 10 })).toEqual({ top: 0, bottom: 0 });
    expect(allocateRailSplit({ ...base, topShare: Number.NaN, topContent: 1000, bottomContent: 1000 })).toEqual({
      top: 300,
      bottom: 300,
    });
  });
});

describe("sidebar setting words", () => {
  it("anything unknown is the default", () => {
    expect(clampSidebarShows("projects")).toBe("projects");
    expect(clampSidebarShows("workspace")).toBe("workspace");
    expect(clampSidebarShows("neither")).toBe("both");
    expect(clampSidebarShows(undefined)).toBe("both");
    expect(clampSidebarOrder("workspace-first")).toBe("workspace-first");
    expect(clampSidebarOrder("upside-down")).toBe("projects-first");
  });
});

describe("the remembered split", () => {
  it("defaults, round-trips, and ignores garbage", () => {
    expect(readProjectsShare()).toBe(RAIL_SPLIT_DEFAULT_SHARE);
    writeProjectsShare(0.3);
    expect(readProjectsShare()).toBe(0.3);
    localStorage.setItem(SHARE_KEY, "7");
    expect(readProjectsShare()).toBe(RAIL_SPLIT_DEFAULT_SHARE);
    localStorage.setItem(SHARE_KEY, "nope");
    expect(readProjectsShare()).toBe(RAIL_SPLIT_DEFAULT_SHARE);
    writeProjectsShare(null);
    expect(localStorage.getItem(SHARE_KEY)).toBeNull();
  });
});

describe("RailSplit", () => {
  it("builds two parts, each its own scroll container, with the divider between them", () => {
    const { split } = sized(605, 40, 1000, 1000);
    const kids = [...split.el.children];
    expect(kids.map((k) => k.className)).toEqual([
      "chappa-rail-part chappa-rail-projects-part",
      "chappa-rail-divider",
      "chappa-rail-part chappa-rail-workspace-part",
    ]);
    const projScroll = split.part("projects").querySelector(".chappa-rail-scroll")!;
    const wsScroll = split.part("workspace").querySelector(".chappa-rail-scroll")!;
    expect(projScroll).not.toBe(wsScroll);
    expect(projScroll.querySelector(".p-content")).not.toBeNull();
    expect(wsScroll.querySelector(".w-content")).not.toBeNull();
    // The picker bar is pinned above the projects scroller, not inside it.
    expect(split.part("projects").firstElementChild?.className).toBe("chappa-project-bar");
    expect(projScroll.querySelector(".chappa-project-bar")).toBeNull();
    // The divider is a focusable separator.
    expect(split.divider.getAttribute("role")).toBe("separator");
    expect(split.divider.tabIndex).toBe(0);
  });

  it("sizes the parts by the share, counting the pinned head in the projects part", () => {
    const { split } = sized(605, 40, 1000, 1000);
    expect(heightOf(split.part("projects"))).toBe(300);
    expect(heightOf(split.part("workspace"))).toBe(300);
    expect(split.divider.getAttribute("aria-valuenow")).toBe("50");
  });

  it("a short part gives its room to the other, so there is no gap and the divider sits under its content", () => {
    const short = sized(605, 40, 60, 1000);
    expect(heightOf(short.split.part("projects"))).toBe(100);
    expect(heightOf(short.split.part("workspace"))).toBe(500);
    const shortWs = sized(605, 40, 1000, 90);
    expect(heightOf(shortWs.split.part("projects"))).toBe(510);
    expect(heightOf(shortWs.split.part("workspace"))).toBe(90);
  });

  it("writes nothing while the rail has no height (hidden, or no layout yet)", () => {
    const { split } = sized(0, 40, 1000, 1000);
    expect(split.part("projects").style.height).toBe("");
    expect(split.part("workspace").style.height).toBe("");
  });

  it("dragging the divider moves the split and remembers it on release", () => {
    const { split } = sized(605, 40, 1000, 1000);
    pointer(split.divider, "pointerdown", 300);
    pointer(window, "pointermove", 360);
    expect(heightOf(split.part("projects"))).toBe(360);
    expect(heightOf(split.part("workspace"))).toBe(240);
    expect(localStorage.getItem(SHARE_KEY)).toBeNull();
    pointer(window, "pointerup", 360);
    expect(Number(localStorage.getItem(SHARE_KEY))).toBeCloseTo(0.6, 3);
    // Released: later moves do nothing.
    pointer(window, "pointermove", 100);
    expect(heightOf(split.part("projects"))).toBe(360);
    // A fresh split (a restart) starts from the remembered share.
    const again = sized(605, 40, 1000, 1000);
    expect(heightOf(again.split.part("projects"))).toBe(360);
  });

  it("a drag stops at each part's minimum height", () => {
    const { split } = sized(605, 40, 1000, 1000);
    pointer(split.divider, "pointerdown", 300);
    pointer(window, "pointermove", -500);
    expect(heightOf(split.part("projects"))).toBe(RAIL_PART_MIN_PX);
    pointer(window, "pointermove", 5000);
    expect(heightOf(split.part("workspace"))).toBe(RAIL_PART_MIN_PX);
    pointer(window, "pointerup", 5000);
  });

  it("the keyboard moves the divider: arrows step, Home and End go to the ends, Enter resets", () => {
    const { split } = sized(605, 40, 1000, 1000);
    expect(key(split.divider, "ArrowDown").defaultPrevented).toBe(true);
    expect(heightOf(split.part("projects"))).toBe(300 + RAIL_SPLIT_KEY_STEP_PX);
    expect(Number(localStorage.getItem(SHARE_KEY))).toBeCloseTo((300 + RAIL_SPLIT_KEY_STEP_PX) / 600, 3);
    key(split.divider, "ArrowUp");
    key(split.divider, "ArrowUp");
    expect(heightOf(split.part("projects"))).toBe(300 - RAIL_SPLIT_KEY_STEP_PX);
    key(split.divider, "Home");
    expect(heightOf(split.part("projects"))).toBe(RAIL_PART_MIN_PX);
    key(split.divider, "End");
    expect(heightOf(split.part("workspace"))).toBe(RAIL_PART_MIN_PX);
    key(split.divider, "Enter");
    expect(heightOf(split.part("projects"))).toBe(300);
    expect(localStorage.getItem(SHARE_KEY)).toBeNull();
    // Other keys are left alone.
    expect(key(split.divider, "a").defaultPrevented).toBe(false);
  });

  it("double-click resets to the default share and forgets the saved one", () => {
    const { split } = sized(605, 40, 1000, 1000);
    key(split.divider, "Home");
    expect(localStorage.getItem(SHARE_KEY)).not.toBeNull();
    split.divider.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    expect(heightOf(split.part("projects"))).toBe(300);
    expect(localStorage.getItem(SHARE_KEY)).toBeNull();
  });

  it("each 'shows' value: the hidden part is absent, no divider, the other takes the full height", () => {
    const { split } = sized(605, 40, 1000, 1000);
    split.configure("projects", "projects-first");
    expect([...split.el.children]).toEqual([split.part("projects")]);
    expect(split.part("workspace").isConnected).toBe(false);
    expect(split.part("projects").style.height).toBe("");
    split.configure("workspace", "projects-first");
    expect([...split.el.children]).toEqual([split.part("workspace")]);
    expect(split.part("workspace").style.height).toBe("");
    // Hidden parts keep their content: the app renders into them meanwhile.
    expect(split.part("projects").querySelector(".p-content")).not.toBeNull();
    split.configure("both", "projects-first");
    expect([...split.el.children]).toEqual([split.part("projects"), split.divider, split.part("workspace")]);
    expect(heightOf(split.part("projects"))).toBe(300);
  });

  describe("with the Workspace part on top", () => {
    it("puts the Workspace part first, the divider between, the projects part last", () => {
      const { split } = sized(605, 40, 1000, 1000);
      split.configure("both", "workspace-first");
      expect([...split.el.children]).toEqual([split.part("workspace"), split.divider, split.part("projects")]);
      expect(split.el.dataset.order).toBe("workspace-first");
    });

    it("keeps each part's size across the swap: the saved share is the projects part's", () => {
      const { split } = sized(605, 40, 1000, 1000);
      key(split.divider, "Home"); // projects on top, squeezed to the minimum
      expect(heightOf(split.part("projects"))).toBe(RAIL_PART_MIN_PX);
      split.configure("both", "workspace-first");
      expect(heightOf(split.part("projects"))).toBe(RAIL_PART_MIN_PX);
      expect(heightOf(split.part("workspace"))).toBe(600 - RAIL_PART_MIN_PX);
    });

    it("drag and keys move the divider the same way: down grows the top (Workspace) part", () => {
      const { split } = sized(605, 40, 1000, 1000);
      split.configure("both", "workspace-first");
      pointer(split.divider, "pointerdown", 300);
      pointer(window, "pointermove", 350);
      pointer(window, "pointerup", 350);
      expect(heightOf(split.part("workspace"))).toBe(350);
      expect(heightOf(split.part("projects"))).toBe(250);
      expect(Number(localStorage.getItem(SHARE_KEY))).toBeCloseTo(250 / 600, 3);
      key(split.divider, "ArrowUp");
      expect(heightOf(split.part("workspace"))).toBe(350 - RAIL_SPLIT_KEY_STEP_PX);
    });

    it("applies the slack rule to whichever part is short", () => {
      const shortProjects = sized(605, 40, 30, 1000);
      shortProjects.split.configure("both", "workspace-first");
      expect(heightOf(shortProjects.split.part("projects"))).toBe(70);
      expect(heightOf(shortProjects.split.part("workspace"))).toBe(530);
      const shortWs = sized(605, 40, 1000, 90);
      shortWs.split.configure("both", "workspace-first");
      // The top part is short: the divider sits right under its content.
      expect(heightOf(shortWs.split.part("workspace"))).toBe(90);
      expect(heightOf(shortWs.split.part("projects"))).toBe(510);
    });
  });
});
