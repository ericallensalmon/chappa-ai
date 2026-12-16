// The webview side of the agent settings trust: a spawn refused because what
// the folder's agent settings run on their own is not trusted (a session
// hook, a server, an editor task, a rules file) becomes the trust prompt for
// that folder, and on Trust (through the security key gate, for exactly the
// hash the prompt showed) the same launch is tried once more. An agent's
// refused spawn waits in Needs you, where Review opens the same prompt.

import * as ipc from "./ipc";
import type { NeedsYouSection } from "./sources/needs_you";
import { visibleText } from "./visible";

/** The refusal behind a spawn error, or null when the error is something else. */
export function parseAgentFilesRefusal(err: unknown): ipc.AgentFilesRefusalDto | null {
  const text = String(err instanceof Error ? err.message : err);
  const at = text.indexOf(ipc.AGENT_FILES_REFUSAL);
  if (at < 0) return null;
  try {
    const v = JSON.parse(text.slice(at + ipc.AGENT_FILES_REFUSAL.length)) as Partial<ipc.AgentFilesRefusalDto>;
    if (!v || typeof v.folder !== "string" || typeof v.hash !== "string") return null;
    return {
      folder: v.folder,
      hash: v.hash,
      agentStarted: v.agentStarted === true,
      message: typeof v.message === "string" ? v.message : "",
    };
  } catch {
    return null;
  }
}

/** The question above the prompt for `folder`. */
export function trustQuestion(folder: string): string {
  return (
    `Trust what agents started in ${visibleText(folder)} run on their own? ` +
    "Its agent and editor settings run the commands below without asking whenever an agent starts there, " +
    "and its rules files are instructions the agent follows. Trusting covers exactly what is listed; a change to any of it asks again."
  );
}

/** What the window needs to ask about one folder. */
export interface AgentFilesFlow {
  prompt(folder: string): Promise<ipc.AgentFilesPromptDto>;
  /** Shows the prompt; true only on Trust. */
  confirm(question: string, prompt: ipc.TrustPromptData): Promise<boolean>;
  trust(folder: string, hash: string): Promise<void>;
}

export const tauriAgentFiles: Pick<AgentFilesFlow, "prompt" | "trust"> = {
  prompt: ipc.agentFilesPrompt,
  trust: ipc.confirmAgentFilesTrust,
};

/** Ask the person about `folder`: the prompt as the folder is now, and on
 *  Trust exactly the hash it showed. Resolves true when the folder is now
 *  trusted. A folder that changed while the prompt was open is not
 *  trusted (the backend refuses the stale hash). */
export async function askAgentFilesTrust(folder: string, flow: AgentFilesFlow): Promise<boolean> {
  const p = await flow.prompt(folder);
  const yes = await flow.confirm(trustQuestion(p.folder), p.prompt);
  if (!yes) return false;
  await flow.trust(p.folder, p.hash);
  return true;
}

/** One waiting folder as Needs you lists it. */
export interface AgentFilesRow {
  ask: ipc.AgentFilesAskDto;
  /** The agent whose spawn was refused, as the rail names it. */
  agent: string;
  review: () => void;
}

/** The section for folders whose agent settings refused an agent's spawn:
 *  one counted row each, with Review (the trust prompt). Nothing starts
 *  there until the person trusts it. */
export function agentFilesSection(rows: readonly AgentFilesRow[]): NeedsYouSection | null {
  if (!rows.length) return null;
  return {
    id: "agent-files",
    title: "Agent settings to review",
    rows: rows.map((r) => ({
      id: `agent-files:${r.ask.id}`,
      kind: "agentFiles",
      title: visibleText(r.ask.folder),
      detail: `${visibleText(r.agent)} could not start an agent here: its agent settings run commands on their own that you have not trusted`,
      badge: { text: "not trusted", tone: "bad" },
      tone: "bad",
      folded: false,
      counted: true,
      sourceId: null,
      sourceLabel: null,
      actions: [],
      opens: null,
      local: { label: "Review", run: r.review },
    })),
  };
}
