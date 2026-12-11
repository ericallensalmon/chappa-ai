import { describe, expect, it, vi } from "vitest";
import {
  DEFAULT_CAP,
  NotifyCenter,
  READ_TTL_MS,
  attributionText,
  relativeTime,
  type CenterEntryInput,
} from "./notify_center";

function input(over: Partial<CenterEntryInput> = {}): CenterEntryInput {
  return {
    termId: 1,
    projectId: null,
    processName: "shell",
    kind: "notify",
    title: "t",
    body: "b",
    ...over,
  };
}

describe("NotifyCenter", () => {
  it("records newest-first with the injected clock", () => {
    let t = 100;
    const center = new NotifyCenter({ now: () => t });
    center.record(input({ title: "first" }));
    t = 200;
    center.record(input({ title: "second" }));
    expect(center.entries.map((e) => e.title)).toEqual(["second", "first"]);
    expect(center.entries.map((e) => e.ts)).toEqual([200, 100]);
    expect(center.entries.every((e) => !e.read)).toBe(true);
  });

  it("replaces an entry in place: same position, same read state, one change", () => {
    let t = 100;
    const center = new NotifyCenter({ now: () => t });
    const bell = center.record(input({ kind: "bell", title: "shell", body: "Bell" }));
    center.record(input({ termId: 2, title: "other" }));
    const fn = vi.fn();
    center.subscribe(fn);
    t = 150;
    expect(center.replace(bell, input({ title: "cargo", body: "done" }))).toBe(true);
    expect(center.entries.map((e) => e.title)).toEqual(["other", "cargo"]);
    expect(center.entries[1]).toBe(bell);
    expect(bell).toMatchObject({ kind: "notify", body: "done", ts: 150, read: false });
    expect(center.unread).toBe(2);
    expect(fn).toHaveBeenCalledTimes(1);

    center.markRead(bell);
    center.replace(bell, input({ title: "again" }));
    expect(bell.read).toBe(true);
    expect(center.unread).toBe(1);

    center.clear();
    expect(center.replace(bell, input())).toBe(false);
    expect(center.entries.length).toBe(0);
  });

  it("caps the ring, dropping the OLDEST", () => {
    const center = new NotifyCenter({ cap: 3, now: () => 0 });
    for (let i = 1; i <= 5; i++) center.record(input({ title: `n${i}` }));
    expect(center.entries.map((e) => e.title)).toEqual(["n5", "n4", "n3"]);
    expect(center.unread).toBe(3);
  });

  it("tracks unread through markRead / markAllRead / clear", () => {
    const center = new NotifyCenter({ now: () => 0 });
    const a = center.record(input({ title: "a" }));
    center.record(input({ title: "b" }));
    expect(center.unread).toBe(2);
    center.markRead(a);
    expect(center.unread).toBe(1);
    expect(a.read).toBe(true);
    center.markAllRead();
    expect(center.unread).toBe(0);
    center.clear();
    expect(center.entries.length).toBe(0);
  });

  it("notifies subscribers on record/markRead/markAllRead/clear, not on no-ops", () => {
    const center = new NotifyCenter({ now: () => 0 });
    const fn = vi.fn();
    const unsub = center.subscribe(fn);
    const e = center.record(input());
    expect(fn).toHaveBeenCalledTimes(1);
    center.markRead(e);
    expect(fn).toHaveBeenCalledTimes(2);
    center.markRead(e); // already read: silent
    center.markAllRead(); // nothing unread: silent
    expect(fn).toHaveBeenCalledTimes(2);
    center.clear();
    expect(fn).toHaveBeenCalledTimes(3);
    center.clear(); // already empty: silent
    expect(fn).toHaveBeenCalledTimes(3);
    unsub();
    center.record(input());
    expect(fn).toHaveBeenCalledTimes(3);
  });
});

describe("NotifyCenter — one entry per source and message", () => {
  function fake(start = 1_000_000) {
    let t = start;
    return { now: () => t, advance: (ms: number) => (t += ms) };
  }

  it("a repeat bumps the entry it repeats: time, count, unread, back on top", () => {
    const clock = fake();
    const center = new NotifyCenter({ now: clock.now });
    const first = center.record(input({ title: "build", body: "failed" }));
    clock.advance(10);
    center.record(input({ title: "other", body: "x" }));
    center.markAllRead();
    const fn = vi.fn();
    center.subscribe(fn);
    clock.advance(10);
    const again = center.record(input({ title: " build ", body: "failed" }));
    expect(again).toBe(first);
    expect(center.entries.map((e) => [e.title, e.count, e.read])).toEqual([
      [" build ", 2, false],
      ["other", 1, true],
    ]);
    expect(first.ts).toBe(clock.now());
    expect(center.unread).toBe(1);
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it("does not collapse different messages from one source, nor one message from different sources", () => {
    const center = new NotifyCenter({ now: () => 0 });
    center.record(input({ termId: 1, title: "t", body: "a" }));
    center.record(input({ termId: 1, title: "t", body: "b" }));
    center.record(input({ termId: 2, title: "t", body: "a" }));
    center.record(input({ termId: 0, title: "t", body: "a", view: "attention", processName: "one" }));
    center.record(input({ termId: 0, title: "t", body: "a", view: "attention", processName: "two" }));
    center.record(input({ termId: 0, title: "t", body: "a", view: "environment", processName: "one" }));
    expect(center.entries.length).toBe(6);
    expect(center.entries.every((e) => e.count === 1)).toBe(true);
  });

  it("status symbols and spacing do not make a message different", () => {
    const center = new NotifyCenter({ now: () => 0 });
    center.record(input({ title: "✳ agent", body: "waiting  for input " }));
    center.record(input({ title: "agent", body: "waiting for input" }));
    expect(center.entries.length).toBe(1);
    expect(center.entries[0].count).toBe(2);
  });

  it("replace folds a twin the rewritten message now repeats", () => {
    const clock = fake();
    const center = new NotifyCenter({ now: clock.now });
    center.record(input({ title: "cargo", body: "done" }));
    clock.advance(10);
    const bell = center.record(input({ kind: "bell", title: "shell", body: "Bell" }));
    expect(center.replace(bell, input({ title: "cargo", body: "done" }))).toBe(true);
    expect(center.entries).toEqual([bell]);
    expect(bell).toMatchObject({ count: 2, read: false, ts: clock.now() });
  });

  it("waiting entries: read when the person goes to that terminal, dropped when it stops waiting", () => {
    const center = new NotifyCenter({ now: () => 0 });
    const wait = center.record(input({ termId: 1, body: "waiting for your input", waiting: true }));
    const plain = center.record(input({ termId: 1, body: "done" }));
    const otherWait = center.record(input({ termId: 2, body: "waiting for your input", waiting: true }));
    const fromView = center.record(input({ termId: 1, body: "news", waiting: true, view: "attention" }));
    center.markWaitingRead(1);
    expect([wait.read, plain.read, otherWait.read, fromView.read]).toEqual([true, false, false, false]);
    center.dropWaiting(1);
    expect(center.entries).toEqual([fromView, otherWait, plain]);
    const fn = vi.fn();
    center.subscribe(fn);
    center.dropWaiting(1); // nothing left to drop: silent
    center.markWaitingRead(3);
    expect(fn).not.toHaveBeenCalled();
  });

  it("standing: one entry per key, unchanged facts are not news, a change is, null removes it", () => {
    const clock = fake();
    const center = new NotifyCenter({ now: clock.now });
    const fn = vi.fn();
    center.subscribe(fn);
    const a = center.standing("drift/s1", input({ termId: 0, view: "environment", title: "drift", body: "api old" }))!;
    center.markRead(a);
    fn.mockClear();
    clock.advance(10);
    expect(center.standing("drift/s1", input({ termId: 0, view: "environment", title: "drift", body: "api old" }))).toBe(a);
    expect(fn).not.toHaveBeenCalled();
    expect(a).toMatchObject({ count: 1, read: true });
    center.standing("drift/s1", input({ termId: 0, view: "environment", title: "drift", body: "api older" }));
    expect(center.entries).toEqual([a]);
    expect(a).toMatchObject({ count: 2, read: false, body: "api older", ts: clock.now() });
    center.standing("drift/s2", input({ termId: 0, view: "environment", title: "drift", body: "api old" }));
    expect(center.entries.length).toBe(2);
    center.standing("drift/s1", null);
    expect(center.entries.map((e) => e.key)).toEqual(["drift/s2"]);
    center.standing("drift/none", null); // nothing held: silent
    expect(center.entries.length).toBe(1);
  });

  it("drops read entries older than a day, on record and on prune; unread ones stay", () => {
    const clock = fake();
    const center = new NotifyCenter({ now: clock.now });
    const old = center.record(input({ body: "old read" }));
    center.record(input({ body: "old unread" }));
    center.markRead(old);
    clock.advance(READ_TTL_MS);
    center.prune();
    expect(center.entries.length).toBe(2); // exactly a day: still kept
    clock.advance(1);
    center.record(input({ body: "new" }));
    expect(center.entries.map((e) => e.body)).toEqual(["new", "old unread"]);
    const fresh = center.entries[0];
    center.markRead(fresh);
    clock.advance(READ_TTL_MS + 1);
    const fn = vi.fn();
    center.subscribe(fn);
    center.prune();
    expect(center.entries.map((e) => e.body)).toEqual(["old unread"]);
    expect(fn).toHaveBeenCalledTimes(1);
    center.prune(); // nothing to drop: silent
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it("holds 50 by default, dropping read entries before unread ones", () => {
    expect(DEFAULT_CAP).toBe(50);
    const center = new NotifyCenter({ now: () => 0 });
    for (let i = 1; i <= 50; i++) center.record(input({ body: `n${i}` }));
    const n10 = center.entries.find((e) => e.body === "n10")!;
    center.markRead(n10);
    center.record(input({ body: "n51" }));
    expect(center.entries.length).toBe(50);
    expect(center.entries.includes(n10)).toBe(false);
    expect(center.entries.at(-1)!.body).toBe("n1");
    center.record(input({ body: "n52" }));
    expect(center.entries.length).toBe(50);
    expect(center.entries.at(-1)!.body).toBe("n2");
    expect(center.unread).toBe(50);
  });
});

describe("attributionText", () => {
  const label = (id: number): string => (id === 1 ? "chappa-ai" : `project ${id}`);

  it("process/project-shell entries render name · project", () => {
    expect(attributionText({ projectId: 1, processName: "server" }, label)).toBe("server · chappa-ai");
  });

  it("plain shells attribute name only", () => {
    expect(attributionText({ projectId: null, processName: "shell" }, label)).toBe("shell");
  });

  it("a nameless project-scoped entry falls back to the project alone", () => {
    expect(attributionText({ projectId: 1, processName: null }, label)).toBe("chappa-ai");
  });
});

describe("relativeTime", () => {
  it("uses coarse buckets", () => {
    const now = 1_000_000_000;
    expect(relativeTime(now, now)).toBe("just now");
    expect(relativeTime(now - 59_000, now)).toBe("just now");
    expect(relativeTime(now - 120_000, now)).toBe("2m ago");
    expect(relativeTime(now - 59 * 60_000, now)).toBe("59m ago");
    expect(relativeTime(now - 3 * 3_600_000, now)).toBe("3h ago");
    expect(relativeTime(now - 48 * 3_600_000, now)).toBe("2d ago");
    // A clock skew (ts in the future) clamps to "just now", never negative.
    expect(relativeTime(now + 60_000, now)).toBe("just now");
  });
});
