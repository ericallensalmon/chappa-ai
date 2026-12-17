// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { NOTICE_CSS, NoticeTracker, NoticesController, TOASTS_SHOWN, noticeElement, noticeFrom, type Notice } from "./notices";
import { NotifyCenter } from "./notify_center";
import { NotifyDrawer } from "./notify_drawer";
import { SECURITY } from "./security_palette";

function notice(over: Partial<Notice> = {}): Notice {
  const id = over.id ?? "keys";
  return {
    uid: `source:s1:${id}`,
    origin: "source",
    sourceId: "s1",
    sourceLabel: "Keyring",
    id,
    level: "warn",
    title: "The API key was refused",
    detail: null,
    action: null,
    revision: "r1",
    toast: true,
    sinceMs: 1,
    ...over,
  };
}

function controller(runAction = vi.fn(async () => {})) {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const timers: (() => void)[] = [];
  const c = new NoticesController({
    list: async () => [],
    runAction,
    container,
    setTimer: (fn) => timers.push(fn),
    clearTimer: () => {},
  });
  const toasts = () => [...container.querySelectorAll<HTMLElement>(".chappa-notice-toast")];
  const rows = () => [...c.tray.querySelectorAll<HTMLElement>(".chappa-notice-row")];
  return { c, container, toasts, rows, timers, runAction };
}

describe("notice de-duplication", () => {
  it("shows a notice once per revision and again when its content changes", () => {
    const t = new NoticeTracker();
    expect(t.adopt([notice()]).show.map((n) => n.uid)).toEqual(["source:s1:keys"]);
    // The same revision again (a poll, a listing reload): not news.
    expect(t.adopt([notice()])).toEqual({ show: [], gone: [], changed: [] });
    // New content: shown again, and its old toast is out of date.
    const changed = t.adopt([notice({ revision: "r2", title: "Refused again" })]);
    expect(changed.show.map((n) => n.title)).toEqual(["Refused again"]);
    expect(changed.changed).toEqual(["source:s1:keys"]);
    // A repeated uid in one list is one notice.
    expect(t.adopt([notice({ revision: "r2" }), notice({ revision: "r3" })]).show).toEqual([]);
    expect(t.active).toHaveLength(1);
  });

  it("withdraws what is no longer listed, and a notice that comes back is news again", () => {
    const t = new NoticeTracker();
    t.adopt([notice(), notice({ id: "web", uid: "source:s1:web" })]);
    const gone = t.adopt([notice()]);
    expect(gone.gone).toEqual(["source:s1:web"]);
    expect(t.active.map((n) => n.id)).toEqual(["keys"]);
    expect(t.adopt([notice(), notice({ id: "web", uid: "source:s1:web" })]).show.map((n) => n.id)).toEqual(["web"]);
  });

  it("a revision held back by the rate goes to the tray without a toast", () => {
    const t = new NoticeTracker();
    const r = t.adopt([notice({ toast: false })]);
    expect(r.show).toEqual([]);
    expect(t.active).toHaveLength(1);
    // Seen: the same revision allowed later does not toast late either.
    expect(t.adopt([notice({ toast: true })]).show).toEqual([]);
  });
});

describe("notice toasts and the tray", () => {
  it("toasts new notices, keeps every active one in the tray, and clears both on withdraw", () => {
    const { c, toasts, rows } = controller();
    c.adopt([notice(), notice({ id: "web", uid: "source:s1:web", level: "error" })]);
    expect(toasts().map((e) => e.dataset.uid)).toEqual(["source:s1:keys", "source:s1:web"]);
    expect(rows()).toHaveLength(2);
    expect(c.tray.hidden).toBe(false);
    // Dismissing a toast leaves the tray entry.
    toasts()[0].querySelector<HTMLButtonElement>(".chappa-notice-dismiss")!.click();
    expect(toasts().map((e) => e.dataset.uid)).toEqual(["source:s1:web"]);
    expect(rows()).toHaveLength(2);
    // Tray rows have no dismiss: they go when the notice does.
    expect(rows()[0].querySelector(".chappa-notice-dismiss")).toBeNull();
    // Withdrawn: toast and row go.
    c.adopt([notice()]);
    expect(toasts()).toHaveLength(0);
    expect(rows().map((e) => e.dataset.uid)).toEqual(["source:s1:keys"]);
    c.adopt([]);
    expect(rows()).toHaveLength(0);
    expect(c.tray.hidden).toBe(true);
  });

  it("a changed notice replaces its toast; an unchanged one never comes back after a dismiss", () => {
    const { c, toasts } = controller();
    c.adopt([notice()]);
    toasts()[0].querySelector<HTMLButtonElement>(".chappa-notice-dismiss")!.click();
    c.adopt([notice()]);
    expect(toasts()).toHaveLength(0);
    c.adopt([notice({ revision: "r2", title: "Refused again" })]);
    expect(toasts().map((e) => e.querySelector(".chappa-notice-title")!.textContent)).toEqual(["Refused again"]);
    c.adopt([notice({ revision: "r3", title: "Third" })]);
    expect(toasts()).toHaveLength(1);
  });

  it("holds at most a few toasts on screen and times out all but errors", () => {
    const { c, toasts, rows, timers } = controller();
    const many = Array.from({ length: TOASTS_SHOWN + 2 }, (_, i) => notice({ id: `n${i}`, uid: `source:s1:n${i}`, level: "info" }));
    c.adopt(many);
    expect(toasts()).toHaveLength(TOASTS_SHOWN);
    expect(toasts()[0].dataset.uid).toBe(`source:s1:n2`);
    expect(rows()).toHaveLength(TOASTS_SHOWN + 2);
    for (const fire of timers) fire();
    expect(toasts()).toHaveLength(0);
    const before = timers.length;
    c.adopt([...many, notice({ id: "err", uid: "source:s1:err", level: "error" })]);
    expect(timers.length).toBe(before);
    expect(toasts().map((e) => e.dataset.uid)).toEqual(["source:s1:err"]);
  });

  it("the action button runs the notice's action; the app's own offers none", () => {
    const run = vi.fn(async () => {});
    const { c, toasts } = controller(run);
    const withAction = notice({ action: { id: "reload-keys", label: "Reload keys", kind: "endpoint" } });
    c.adopt([withAction, notice({ uid: "app:lock", origin: "app", sourceId: null, sourceLabel: "", id: "lock", action: { id: "x", label: "X", kind: "link" } })]);
    const buttons = toasts().map((e) => [...e.querySelectorAll("button")].map((b) => b.textContent));
    expect(buttons).toEqual([["Reload keys", "Dismiss"], ["Dismiss"]]);
    toasts()[0].querySelector<HTMLButtonElement>(".chappa-notice-action")!.click();
    expect(run).toHaveBeenCalledWith(withAction);
  });

  it("refresh reads the list and folds calls made while one runs into one more", async () => {
    let calls = 0;
    const container = document.createElement("div");
    const c = new NoticesController({
      list: async () => {
        calls += 1;
        return [notice({ revision: `r${calls}` })];
      },
      runAction: async () => {},
      container,
    });
    await Promise.all([c.refresh(), c.refresh(), c.refresh()]);
    expect(calls).toBe(2);
    expect(c.active[0].revision).toBe("r2");
    // A failing or empty answer changes nothing.
    const broken = new NoticesController({ list: async () => Promise.reject(new Error("x")), runAction: async () => {}, container });
    await broken.refresh();
    expect(broken.active).toEqual([]);
  });

  it("the drawer carries the tray above its history", () => {
    const { c } = controller();
    const container = document.createElement("div");
    const drawer = new NotifyDrawer({ center: new NotifyCenter(), container, onFocus: () => {}, projectLabel: () => "", now: () => 0, tray: c.tray });
    const kids = [...drawer.element.children].map((e) => e.className);
    expect(kids).toEqual(["chappa-drawer-header", "chappa-notice-tray", "chappa-drawer-list"]);
    // Clearing the history leaves the active notices.
    c.adopt([notice()]);
    drawer.open();
    drawer.element.querySelector<HTMLButtonElement>(".chappa-drawer-clear")!.click();
    expect(c.tray.querySelectorAll(".chappa-notice-row")).toHaveLength(1);
    drawer.dispose();
  });
});

describe("notice text and look", () => {
  it("a notice draws source text as text, never markup", () => {
    const hostile = notice({
      title: `<img src=x onerror="window.pwned=1"><b>Trust</b>`,
      detail: `<script>window.pwned=1</script>\nsecond <a href="https://x.test">line</a>`,
      sourceLabel: `<i>Keyring</i>`,
      action: { id: "a", label: `<u>Reload</u>`, kind: "endpoint" },
    });
    const el = noticeElement(hostile, { onAction: () => {}, onDismiss: () => {} });
    for (const tag of ["img", "b", "script", "a", "i", "u"]) expect(el.querySelector(tag)).toBeNull();
    expect(el.querySelector(".chappa-notice-title")!.textContent).toBe(hostile.title);
    expect(el.querySelector(".chappa-notice-detail")!.textContent).toBe(hostile.detail);
    expect(el.querySelector(".chappa-notice-from")!.textContent).toContain("<i>Keyring</i>");
    expect(el.querySelector(".chappa-notice-action")!.textContent).toBe("<u>Reload</u>");
    expect((window as unknown as { pwned?: number }).pwned).toBeUndefined();
  });

  it("a notice from a source always names it and cannot read as the app's own", () => {
    const app = noticeFrom({ origin: "app", sourceLabel: "" });
    for (const label of ["Keyring", "the app", "From the app", "", "  "]) {
      const line = noticeFrom({ origin: "source", sourceLabel: label });
      expect(line).not.toBe(app);
      expect(line.startsWith("From the source ") || line === "From a source").toBe(true);
      const el = noticeElement(notice({ sourceLabel: label }));
      expect(el.firstElementChild!.className).toBe("chappa-notice-from");
      expect(el.firstElementChild!.textContent!.startsWith(line)).toBe(true);
    }
    // Anything but the app's own origin is drawn as a source's.
    expect(noticeFrom({ origin: "App" as Notice["origin"], sourceLabel: "x" })).toBe("From the source x");
  });

  it("a notice is themed status UI, never a dialog or a security surface", () => {
    const el = noticeElement(notice({ title: "Trust this project?", detail: "Press Trust to continue", level: "error", action: { id: "t", label: "Trust", kind: "endpoint" } }), {
      onAction: () => {},
      onDismiss: () => {},
    });
    document.body.appendChild(el);
    expect(el.getAttribute("role")).toBe("status");
    for (const node of [el, ...el.querySelectorAll("*")]) {
      expect(["dialog", "alertdialog"]).not.toContain(node.getAttribute("role"));
      for (const cls of node.classList) expect(cls).toMatch(/^chappa-notice/);
      expect(node.getAttribute("style") ?? "").toBe("");
    }
    expect(el.closest(".chappa-dialog-backdrop")).toBeNull();
    // Its colours come from the theme: no fixed palette value anywhere in
    // its stylesheet, so it never takes the look of a security prompt.
    for (const value of Object.values(SECURITY)) expect(NOTICE_CSS.toLowerCase()).not.toContain(value.toLowerCase());
    for (const m of NOTICE_CSS.matchAll(/(?:^|[;{])(?:color|background|border(?:-left)?(?:-color)?):([^;}]*)/g)) {
      if (/^(none|0)$/.test(m[1].trim())) continue;
      expect(m[1], m[0]).toContain("var(--ui-");
    }
    el.remove();
  });
});
