// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { NOT_LOADED, ProblemNotices, fileName, noticeText, problemBlock, problemMarker, whereText } from "./file_problems";
import type * as ipc from "./ipc";
import { buildNeedsYou, fileProblemsSection } from "./sources/needs_you";

const PROBLEM: ipc.FileProblemDto = {
  kind: "workspace",
  file: "C:\\w\\team.yml",
  message: "team.yml: a workspace file holds only name, processes, secretScan, stacks; `icon` is not allowed here",
  hint: "`icon` belongs in a project's chappa.yml, not in a workspace file: move it there or remove it.",
  key: "icon",
  line: 5,
  contentHash: "c1",
};

describe("a file that is not loaded", () => {
  it("is named by its file and line, with the fix the app knows", () => {
    expect(fileName("C:\\w\\team.yml")).toBe("team.yml");
    expect(fileName("/p/chappa.yml")).toBe("chappa.yml");
    expect(whereText(PROBLEM)).toBe("team.yml, line 5");
    expect(whereText({ ...PROBLEM, line: null })).toBe("team.yml");
    const n = noticeText("The workspace file", PROBLEM);
    expect(n.title).toBe("The workspace file is not loaded");
    expect(n.body).toBe(`team.yml, line 5: ${PROBLEM.hint} ${NOT_LOADED}`);
    expect(noticeText("x", { ...PROBLEM, hint: null }).body).toContain("`icon` is not allowed here");
  });

  it("is announced once per file and content, and again after it loaded and broke", () => {
    const seen = new ProblemNotices();
    expect(seen.take("workspace", PROBLEM)).toBe(true);
    expect(seen.take("workspace", PROBLEM)).toBe(false);
    expect(seen.take("project:1", PROBLEM)).toBe(true);
    expect(seen.take("workspace", { ...PROBLEM, contentHash: "c2" })).toBe(true);
    expect(seen.take("workspace", null)).toBe(false);
    expect(seen.take("workspace", { ...PROBLEM, contentHash: "c2" })).toBe(true);
    // Unreadable: keyed by what was said.
    const gone = { ...PROBLEM, contentHash: null, message: "not found" };
    expect(seen.take("workspace", gone)).toBe(true);
    expect(seen.take("workspace", gone)).toBe(false);
  });

  it("is shown as an error block with its meaning, fix, place and Open file", () => {
    const open = vi.fn();
    const block = problemBlock(PROBLEM, { open, stillRunning: true });
    expect(block.getAttribute("role")).toBe("alert");
    expect(block.style.cssText).toContain("var(--ui-danger-border)");
    expect(block.querySelector('[data-role="problemTitle"]')!.textContent).toBe(NOT_LOADED);
    expect(block.textContent).toContain("Commands already running from it keep running");
    expect(block.querySelector('[data-role="problemWhere"]')!.textContent).toBe(`C:\\w\\team.yml:5\n${PROBLEM.message}`);
    const button = block.querySelector<HTMLButtonElement>('[data-action="openProblemFile"]')!;
    expect(button.title).toBe("Open team.yml at line 5");
    button.click();
    expect(open).toHaveBeenCalledWith(PROBLEM);
    const bare = problemBlock({ ...PROBLEM, hint: null, line: null });
    expect(bare.querySelector('[data-role="problemHint"]')).toBeNull();
    expect(bare.querySelector('[data-action="openProblemFile"]')).toBeNull();
    expect(bare.textContent).not.toContain("keep running");
  });

  it("marks its rail row with a warning that says why", () => {
    const m = problemMarker(PROBLEM);
    expect(m.textContent).toBe("⚠");
    expect(m.title).toBe(`team.yml is not loaded: ${PROBLEM.hint}`);
    expect(m.getAttribute("aria-label")).toBe(m.title);
  });

  it("is one counted Needs you row each, first, with Open file", () => {
    const open = vi.fn();
    expect(fileProblemsSection([])).toBeNull();
    const model = buildNeedsYou({
      terminals: [],
      work: [],
      prs: null,
      attention: [],
      fileProblems: [
        { key: "workspace", label: "The workspace file", problem: PROBLEM, open },
        { key: "project:2", label: "chappa.yml of web", problem: { ...PROBLEM, kind: "project", hint: null, line: null } },
      ],
    });
    const section = model.sections[0];
    expect(section.id).toBe("file-problems");
    expect(section.title).toBe("Files not loaded");
    expect(section.rows.map((r) => [r.id, r.title, r.tone, r.counted, r.badge?.text])).toEqual([
      ["file:workspace", "The workspace file", "bad", true, "not loaded"],
      ["file:project:2", "chappa.yml of web", "bad", true, "not loaded"],
    ]);
    expect(section.rows[0].detail).toBe(`team.yml, line 5: ${PROBLEM.hint}`);
    expect(section.rows[1].detail).toContain("`icon` is not allowed here");
    expect(model.count).toBe(2);
    section.rows[0].local!.run();
    expect(open).toHaveBeenCalled();
    expect(section.rows[1].local).toBeUndefined();
  });
});
