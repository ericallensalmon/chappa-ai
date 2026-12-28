// The webview side of the agent files trust: a spawn refused because what
// the folder's agent files hold is not trusted (a session hook, a server, a
// plugin, an editor task, an instruction or rules file, a command or skill,
// for every agent tool the app launches, or a git hook or git config) becomes the
// trust prompt for that folder, and on Trust (through the security key gate,
// for exactly the hash the prompt showed) the same launch is tried once
// more. Every launch the person starts goes through it: a new agent, a
// resumed or restarted record, a drafted reply, a source's agent action.
// An agent's refused spawn waits in Needs you, where Review opens the same
// prompt.

import * as ipc from "./ipc";
import type { NeedsYouSection } from "./sources/needs_you";
import { visibleText } from "./visible";

/** The refusal behind a spawn error, or null when the error is something else. */
export function parseAgentFilesRefusal(err: unknown): ipc.AgentFilesRefusalDto | null {
  // An Error, a string, or a failure object with a message (a resume's).
  const message =
    err instanceof Error
      ? err.message
      : typeof err === "object" && err !== null && typeof (err as { message?: unknown }).message === "string"
        ? (err as { message: string }).message
        : err;
  const text = String(message);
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
      contained: v.contained === true,
    };
  } catch {
    return null;
  }
}

/** The question above the prompt for `folder`. */
export function trustQuestion(folder: string): string {
  return (
    `Trust what agents started in ${visibleText(folder)} run and follow? ` +
    "Its agent and editor settings run the commands below without asking whenever an agent starts there, " +
    "its plugins run as code when the agent starts, " +
    "its git hooks and the commands its git config names run when an agent uses git, " +
    "and its instruction, rules, command and skill files are instructions the agent follows. " +
    "Trusting covers exactly what is listed; a change to any of it asks again."
  );
}

/** What the window needs to ask about one folder. */
export interface AgentFilesFlow {
  /** `contained`: as a contained agent's container sees the folder. */
  prompt(folder: string, contained: boolean): Promise<ipc.AgentFilesPromptDto>;
  /** Shows the prompt; true only on Trust. */
  confirm(question: string, prompt: ipc.TrustPromptData): Promise<boolean>;
  trust(folder: string, hash: string, contained: boolean): Promise<void>;
}

export const tauriAgentFiles: Pick<AgentFilesFlow, "prompt" | "trust"> = {
  prompt: ipc.agentFilesPrompt,
  trust: ipc.confirmAgentFilesTrust,
};

/** Ask the person about `folder`: the prompt as the folder is now, and on
 *  Trust exactly the hash it showed. Resolves true when the folder is now
 *  trusted. A folder that changed while the prompt was open is not
 *  trusted (the backend refuses the stale hash). `contained`: the refused
 *  launch was a contained agent's, so the prompt and the trust read the
 *  folder as its container sees it. */
export async function askAgentFilesTrust(folder: string, flow: AgentFilesFlow, contained = false): Promise<boolean> {
  const p = await flow.prompt(folder, contained);
  const yes = await flow.confirm(trustQuestion(p.folder), p.prompt);
  if (!yes) return false;
  await flow.trust(p.folder, p.hash, contained);
  return true;
}

/** How the window asks about a folder (as a contained agent's container
 *  sees it when `contained`): true once it is trusted as it is now. */
export type AgentFilesAsker = (folder: string, contained: boolean) => Promise<boolean>;

/** Set once by the window; until then a refusal is passed on as is. */
let asker: AgentFilesAsker | null = null;

export function setAgentFilesAsker(ask: AgentFilesAsker | null): void {
  asker = ask;
}

/** Run a launch the person started; when it is refused because the folder's
 *  agent files are not trusted, show that folder's trust prompt and, on
 *  Trust, run the same launch once more. Cancel, a second refusal or any
 *  other error is passed on as is. An agent's own spawn is never retried
 *  here (its refusal waits in Needs you). */
export async function withAgentFilesTrust<T>(
  run: () => Promise<T>,
  ask: AgentFilesAsker | null = asker,
): Promise<T> {
  try {
    return await run();
  } catch (err) {
    const refusal = parseAgentFilesRefusal(err);
    if (!refusal || refusal.agentStarted || !ask) throw err;
    if (!(await ask(refusal.folder, refusal.contained))) throw err;
    return run();
  }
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
