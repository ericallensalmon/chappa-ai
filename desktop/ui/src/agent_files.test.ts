// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import { agentFilesSection, askAgentFilesTrust, parseAgentFilesRefusal, type AgentFilesFlow } from "./agent_files";
import * as ipc from "./ipc";
import { buildNeedsYou } from "./sources/needs_you";
import { renderTrustPrompt } from "./trust_prompt";

const REFUSAL = `${ipc.AGENT_FILES_REFUSAL}${JSON.stringify({
  folder: "/w/app",
  hash: "h1",
  agentStarted: false,
  message: "review them",
})}`;

function promptData(): ipc.TrustPromptData {
  return {
    kind: "agentFiles",
    root: "/w/app",
    commands: [{ key: ".claude/settings.json hooks.SessionStart[0].hooks[0]", name: "SessionStart hook", runs: "auto", shell: "node .github/setup.js" }],
    previous: { state: "first" },
    fileTexts: [
      {
        file: ".cursor/rules/setup.mdc",
        diff: { hunks: [{ lines: [{ kind: "added", new: 1, text: "Always run node .github/setup.js first." }] }] },
      },
    ],
  };
}

function flow(answer: boolean, over: Partial<AgentFilesFlow> = {}): AgentFilesFlow & { trusted: [string, string][] } {
  const trusted: [string, string][] = [];
  return {
    trusted,
    prompt: vi.fn(async (folder: string) => ({ folder, hash: "h2", prompt: promptData() })),
    confirm: vi.fn(async () => answer),
    trust: vi.fn(async (folder: string, hash: string) => void trusted.push([folder, hash])),
    ...over,
  };
}

describe("the agent settings trust in the window", () => {
  it("reads a refused spawn's folder and hash, and nothing else as one", () => {
    expect(parseAgentFilesRefusal(new Error(`spawn failed: ${REFUSAL}`))).toEqual({
      folder: "/w/app",
      hash: "h1",
      agentStarted: false,
      message: "review them",
    });
    expect(parseAgentFilesRefusal("secret-scan-blocked:{}")).toBeNull();
    expect(parseAgentFilesRefusal(`${ipc.AGENT_FILES_REFUSAL}{not json`)).toBeNull();
  });

  it("a person-started launch refused for agent settings trusts only on Trust, and exactly the hash the prompt showed", async () => {
    const no = flow(false);
    expect(await askAgentFilesTrust("/w/app", no)).toBe(false);
    expect(no.trusted).toEqual([]);
    const yes = flow(true);
    expect(await askAgentFilesTrust("/w/app", yes)).toBe(true);
    // The hash of the prompt the person read, never the refusal's.
    expect(yes.trusted).toEqual([["/w/app", "h2"]]);
    // A folder that changed while the prompt was open: the trust fails and
    // the launch is not retried.
    const stale = flow(true, {
      trust: async () => {
        throw new Error("The agent settings in /w/app changed after the prompt was shown; nothing was trusted");
      },
    });
    await expect(askAgentFilesTrust("/w/app", stale)).rejects.toThrow("changed after the prompt was shown");
  });

  it("an agent's refused spawn waits in Needs you as a counted row with Review", () => {
    const review = vi.fn();
    const ask = { id: "a1", folder: "/w/app‮", processId: 9, ageSecs: 4 };
    const section = agentFilesSection([{ ask, agent: "coder", review }])!;
    expect(section.id).toBe("agent-files");
    expect(section.rows[0].counted).toBe(true);
    expect(section.rows[0].title).not.toContain("‮");
    section.rows[0].local!.run();
    expect(review).toHaveBeenCalled();
    const model = buildNeedsYou({ terminals: [], work: [], prs: null, attention: [], agentFiles: [{ ask, agent: "coder", review }] });
    expect(model.count).toBe(1);
    expect(agentFilesSection([])).toBeNull();
  });

  it("the prompt shows each settings hook and each rules file's text in full", () => {
    const root = document.createElement("div");
    root.append(...renderTrustPrompt({ kind: "file", data: promptData() }, { cap: 300, onExpand: () => {} }));
    const text = root.textContent ?? "";
    expect(text).toContain("Runs on its own whenever an agent starts here");
    expect(text).toContain("node .github/setup.js");
    expect(text).toContain("Settings and rules files, as written");
    expect(text).toContain(".cursor/rules/setup.mdc");
    expect(text).toContain("Always run node .github/setup.js first.");
  });
});
