import { describe, expect, it } from "vitest";
import { ATTENTION_MERGE_WINDOW_MS, AttentionMerge, isWaitingMessage, stripStatusSymbols } from "./attention_merge";

function clocked() {
  let t = 1_000_000;
  const merge = new AttentionMerge<string>(() => t);
  return {
    merge,
    advance: (ms: number) => {
      t += ms;
    },
  };
}

describe("AttentionMerge", () => {
  it("routes the first event of a terminal", () => {
    const { merge } = clocked();
    expect(merge.check(1, "bell")).toEqual({ action: "route" });
    expect(merge.check(1, "notify")).toEqual({ action: "route" });
  });

  it("text right after a bell replaces the bell's entry and says whether it already alerted", () => {
    const { merge, advance } = clocked();
    merge.remember(1, "bell", "bell-entry", false);
    advance(500);
    expect(merge.check(1, "notify")).toEqual({ action: "replace", entry: "bell-entry", alerted: false });
    merge.remember(1, "bell", "bell-entry", true);
    advance(500);
    expect(merge.check(1, "notify")).toEqual({ action: "replace", entry: "bell-entry", alerted: true });
  });

  it("a bell right after text adds nothing", () => {
    const { merge, advance } = clocked();
    merge.remember(1, "notify", "text", true);
    advance(1500);
    expect(merge.check(1, "bell")).toEqual({ action: "drop" });
  });

  it("a bell right after a bell collapses into it", () => {
    const { merge, advance } = clocked();
    merge.remember(1, "bell", "bell-entry", true);
    advance(100);
    expect(merge.check(1, "bell")).toEqual({ action: "drop" });
  });

  it("two text notifications are two messages", () => {
    const { merge, advance } = clocked();
    merge.remember(1, "notify", "first", true);
    advance(10);
    expect(merge.check(1, "notify")).toEqual({ action: "route" });
  });

  it("the window ends at its edge: just inside merges, at the edge does not", () => {
    const { merge, advance } = clocked();
    merge.remember(1, "bell", "bell-entry", true);
    advance(ATTENTION_MERGE_WINDOW_MS - 1);
    expect(merge.check(1, "notify").action).toBe("replace");

    merge.remember(1, "bell", "bell-entry", true);
    advance(ATTENTION_MERGE_WINDOW_MS);
    expect(merge.check(1, "notify")).toEqual({ action: "route" });
    expect(merge.check(1, "bell")).toEqual({ action: "route" });
  });

  it("a collapsed bell keeps the burst open: bell, bell, then text still merge", () => {
    const { merge, advance } = clocked();
    merge.remember(1, "bell", "bell-entry", true);
    advance(1500);
    expect(merge.check(1, "bell").action).toBe("drop");
    advance(1500); // 3 s after the first bell, 1.5 s after the second
    expect(merge.check(1, "notify")).toEqual({ action: "replace", entry: "bell-entry", alerted: true });
  });

  it("different terminals never merge", () => {
    const { merge, advance } = clocked();
    merge.remember(1, "bell", "one", true);
    merge.remember(2, "notify", "two", true);
    advance(10);
    expect(merge.check(2, "bell")).toEqual({ action: "drop" });
    expect(merge.check(3, "bell")).toEqual({ action: "route" });
    expect(merge.check(3, "notify")).toEqual({ action: "route" });
    expect(merge.check(1, "notify").action).toBe("replace");
  });

  it("a forgotten terminal starts fresh (its id can come back for a new one)", () => {
    const { merge } = clocked();
    merge.remember(1, "notify", "text", true);
    merge.forget(1);
    expect(merge.check(1, "bell")).toEqual({ action: "route" });
    merge.remember(1, "notify", "text", true);
    merge.clear();
    expect(merge.check(1, "bell")).toEqual({ action: "route" });
  });

  it("a clock that went backwards does not merge", () => {
    const { merge, advance } = clocked();
    merge.remember(1, "bell", "bell-entry", true);
    advance(-5);
    expect(merge.check(1, "notify")).toEqual({ action: "route" });
  });
});

describe("stripStatusSymbols", () => {
  it("takes a leading status symbol and its space off", () => {
    expect(stripStatusSymbols("✳ Fixing the parser")).toBe("Fixing the parser");
    expect(stripStatusSymbols("✋️ Action required")).toBe("Action required");
    expect(stripStatusSymbols("⠂ ✳ Running tests")).toBe("Running tests");
    expect(stripStatusSymbols("✳")).toBe("");
  });

  it("keeps a symbol that is part of a word, other emoji, and plain titles", () => {
    expect(stripStatusSymbols("●word")).toBe("●word");
    expect(stripStatusSymbols("🚀 Deploy")).toBe("🚀 Deploy");
    expect(stripStatusSymbols("cargo")).toBe("cargo");
    expect(stripStatusSymbols("")).toBe("");
  });
});

describe("isWaitingMessage", () => {
  it("recognises a program saying it waits for the person's input, in the body or the title", () => {
    expect(isWaitingMessage("", "The agent is waiting for your input")).toBe(true);
    expect(isWaitingMessage("Waiting for input", "")).toBe(true);
    expect(isWaitingMessage("build", "done")).toBe(false);
    expect(isWaitingMessage("", "waiting for inputs to settle")).toBe(false);
    expect(isWaitingMessage("", "blocked, waiting for you")).toBe(false);
  });
});
