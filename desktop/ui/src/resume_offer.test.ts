// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { agentResumeEntries, recordLabel, type RecordRow } from "./app";
import {
  OFFERED_CAP,
  isPlainSessionId,
  needsSessionPicker,
  readOffered,
  rememberOffered,
  resumeCandidates,
  resumeOfferMessage,
  sessionChoiceLabel,
} from "./resume_offer";

function rec(id: string, over: Partial<RecordRow> = {}, run: Partial<NonNullable<RecordRow["lastRun"]>> = {}): RecordRow {
  return {
    recordId: id,
    kind: "agent",
    name: `agent ${id}`,
    projectId: null,
    status: "stopped",
    termId: null,
    lastRun: {
      run_uuid: `run-${id}`,
      status: "stopped",
      started_at_ms: 1,
      interrupted: true,
      session: { provider: "claude", session_id: `sess-${id}`, captured_at_ms: 2, source: "json" },
      ...run,
    },
    agent: { toolId: 1, parentRecordId: null, favorite: false, disableAutoRename: false, notificationLevel: null },
    terminal: null,
    job: null,
    starting: false,
    ...over,
  };
}

describe("resume candidates", () => {
  it("lists only agents the app cut off, not running, with their own plain id and a tool that resumes", () => {
    const records = [
      rec("ok"),
      rec("titled", { lastTitle: "Fixing the parser" }),
      rec("renaming-off", { lastTitle: "a title", agent: { toolId: 1, parentRecordId: null, favorite: false, disableAutoRename: true, notificationLevel: null } }),
      rec("on-purpose", {}, { interrupted: false }),
      rec("running", { termId: 4 }),
      rec("no-id", {}, { session: null }),
      rec("asked-id", {}, { session: { provider: "claude", session_id: "sess-x", captured_at_ms: 2, source: "resume" } }),
      rec("flag-id", {}, { session: { provider: "claude", session_id: "--dangerous", captured_at_ms: 2, source: "json" } }),
      rec("no-tool"),
      rec("shell", { kind: "terminal" }),
      rec("offered"),
    ];
    const got = resumeCandidates(records, (id) => id !== "no-tool", new Set(["run-offered"]));
    expect(got.map((c) => c.recordId)).toEqual(["ok", "titled", "renaming-off"]);
    expect(got.map((c) => c.name)).toEqual(["agent ok", "Fixing the parser", "agent renaming-off"]);
    expect(got[0]).toEqual({ recordId: "ok", name: "agent ok", runUuid: "run-ok", sessionId: "sess-ok" });
  });

  it("the question names every agent", () => {
    const one = resumeOfferMessage([{ recordId: "a", name: "alpha", runUuid: "r", sessionId: "s" }]);
    expect(one).toContain("This agent was");
    expect(one).toContain("• alpha");
    const two = resumeOfferMessage([
      { recordId: "a", name: "alpha", runUuid: "r", sessionId: "s" },
      { recordId: "b", name: "beta", runUuid: "q", sessionId: "t" },
    ]);
    expect(two).toContain("These 2 agents were");
    expect(two).toContain("• beta");
  });
});

describe("offered runs", () => {
  beforeEach(() => window.localStorage.removeItem("chappa-ai.resumeOffered"));

  it("are remembered across reads, without duplicates, capped to the newest", () => {
    expect(readOffered().size).toBe(0);
    rememberOffered(["a", "b"]);
    rememberOffered(["b", "c"]);
    expect([...readOffered()]).toEqual(["a", "b", "c"]);
    rememberOffered(Array.from({ length: OFFERED_CAP }, (_, i) => `n${i}`));
    const all = readOffered();
    expect(all.size).toBe(OFFERED_CAP);
    expect(all.has("a")).toBe(false);
    expect(all.has(`n${OFFERED_CAP - 1}`)).toBe(true);
  });

  it("a damaged store reads as nothing offered", () => {
    window.localStorage.setItem("chappa-ai.resumeOffered", "{not json");
    expect(readOffered().size).toBe(0);
  });
});

describe("session picker", () => {
  const sessions = [
    { session_id: "s-new", modified_ms: 10 * 60_000, preview: "write the docs" },
    { session_id: "s-old", modified_ms: 0, preview: "" },
  ];

  it("is asked only when the saved id is missing or unknown and there is something to pick", () => {
    expect(needsSessionPicker({ listable: true, saved: null, sessions })).toBe(true);
    expect(needsSessionPicker({ listable: true, saved: "gone", sessions })).toBe(true);
    expect(needsSessionPicker({ listable: true, saved: "s-old", sessions })).toBe(false);
    expect(needsSessionPicker({ listable: false, saved: null, sessions })).toBe(false);
    expect(needsSessionPicker({ listable: true, saved: null, sessions: [] })).toBe(false);
  });

  it("labels a session by age, the end of its id and its first prompt", () => {
    expect(sessionChoiceLabel(sessions[0], 15 * 60_000)).toBe("5 min ago · s-new · write the docs");
    expect(sessionChoiceLabel({ session_id: "0123456789abcdef", modified_ms: 0, preview: "" }, 3 * 3_600_000)).toBe(
      "3 h ago · …89abcdef",
    );
  });

  it("only plain ids pass the shape check", () => {
    expect(isPlainSessionId("abc-123_x.y:z")).toBe(true);
    for (const bad of ["", "-rf", "--resume", "a b", "a;b", "x".repeat(129)]) expect(isPlainSessionId(bad)).toBe(false);
  });
});

describe("stopped row label and resume entry", () => {
  it("an agent row reads its last title unless renaming is off; other rows read their name", () => {
    expect(recordLabel(rec("a", { lastTitle: "Fixing the parser" }))).toBe("Fixing the parser");
    expect(recordLabel(rec("a", { lastTitle: "  " }))).toBe("agent a");
    expect(recordLabel(rec("a", { lastTitle: "C:\\WINDOWS\\system32\\cmd.exe" }))).toBe("agent a");
    expect(recordLabel(rec("a", { lastTitle: null }))).toBe("agent a");
    expect(
      recordLabel(
        rec("a", {
          lastTitle: "t",
          agent: { toolId: 1, parentRecordId: null, favorite: false, disableAutoRename: true, notificationLevel: null },
        }),
      ),
    ).toBe("agent a");
    expect(recordLabel(rec("a", { kind: "terminal", lastTitle: "C:\\work" }))).toBe("agent a");
  });

  it("a record without a saved id offers to pick a session only when its tool's sessions can be listed", () => {
    const base = { termId: null, name: "a", agent: { favorite: false, disableAutoRename: false }, sessionId: null, canResume: true };
    expect(agentResumeEntries(base, null)).toEqual([]);
    expect(agentResumeEntries({ ...base, canPickSession: true }, null)).toEqual([
      { type: "item", action: "resume", label: "Resume a session…", disabled: false },
    ]);
    expect(agentResumeEntries({ ...base, canPickSession: true, canResume: false }, null)).toEqual([]);
    expect(
      agentResumeEntries({ ...base, canPickSession: true, termId: 3 }, { status: "running", exitCode: null, bell: false }),
    ).toEqual([]);
  });
});
