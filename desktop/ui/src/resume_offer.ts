// The offer to resume agents after the app quit or crashed with them
// running, and the choice of a session when an agent's own id is missing or
// is not one its tool knows for the folder.
//
// The offer is made once per start and only for agents that can be
// continued exactly: the run was cut off by the app (not stopped or exited
// on purpose), nothing runs for the record now, the run itself captured the
// provider's id, and the tool has a way to continue it. An agent once
// offered is never offered again, whatever the answer was.

import type { RecordRow } from "./app";
import type { AgentSessionsDto, KnownSession } from "./ipc";

/** The shape a session id must have to be passed to an agent: one plain
 *  word, the same rule the app applies when it captures or resumes one (it
 *  becomes a word on the agent's command line). */
const SESSION_ID = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;

export function isPlainSessionId(id: string): boolean {
  return SESSION_ID.test(id);
}

/** One agent the offer lists. */
export interface ResumeCandidate {
  recordId: string;
  name: string;
  runUuid: string;
  sessionId: string;
}

/** The agents a start may offer to resume, in record order. `canResume`
 *  answers whether a record's tool can continue a saved session; `offered`
 *  holds the runs offered before (by run uuid). */
export function resumeCandidates(
  records: Iterable<Pick<RecordRow, "recordId" | "kind" | "name" | "termId" | "lastRun" | "lastTitle" | "agent">>,
  canResume: (recordId: string) => boolean,
  offered: ReadonlySet<string>,
): ResumeCandidate[] {
  const out: ResumeCandidate[] = [];
  for (const rec of records) {
    if (rec.kind !== "agent" || rec.termId !== null) continue;
    const run = rec.lastRun;
    if (!run?.interrupted || !run.run_uuid || offered.has(run.run_uuid)) continue;
    const session = run.session;
    // Exact only: the id this run itself learned. A run started as a resume
    // whose provider never named the session again holds the id it was ASKED
    // to continue, which may not be the conversation it ended in.
    if (!session || session.source === "resume" || !isPlainSessionId(session.session_id)) continue;
    if (!canResume(rec.recordId)) continue;
    const title = rec.lastTitle?.trim();
    out.push({
      recordId: rec.recordId,
      name: title && !rec.agent?.disableAutoRename ? title : rec.name,
      runUuid: run.run_uuid,
      sessionId: session.session_id,
    });
  }
  return out;
}

/** The question the offer asks. */
export function resumeOfferMessage(candidates: ResumeCandidate[]): string {
  const lines = candidates.map((c) => `• ${c.name}`);
  const what = candidates.length === 1 ? "This agent was" : `These ${candidates.length} agents were`;
  return (
    `${what} running when chappa-ai last closed:\n\n${lines.join("\n")}\n\n` +
    "Resume continues each one's own conversation. You will not be asked about these again."
  );
}

const OFFERED_KEY = "chappa-ai.resumeOffered";
/** How many offered runs are remembered: far more than are ever cut off
 *  at once, and the oldest are long gone from the records by then. */
export const OFFERED_CAP = 500;

function storage(): Storage | null {
  try {
    if (typeof window === "undefined") return null;
    return window.localStorage ?? null;
  } catch {
    return null;
  }
}

/** The runs offered before (by run uuid). */
export function readOffered(): Set<string> {
  try {
    const raw = storage()?.getItem(OFFERED_KEY);
    const list: unknown = raw ? JSON.parse(raw) : [];
    return new Set(Array.isArray(list) ? list.filter((v): v is string => typeof v === "string") : []);
  } catch {
    return new Set();
  }
}

/** Remember `runs` as offered (newest last, capped). */
export function rememberOffered(runs: string[]): void {
  const all = [...readOffered()].filter((r) => !runs.includes(r));
  all.push(...runs);
  try {
    storage()?.setItem(OFFERED_KEY, JSON.stringify(all.slice(-OFFERED_CAP)));
  } catch {
    // Storage refused: the offer may come once more; nothing else is lost.
  }
}

/** Whether to ask which session to continue before a resume: the tool's
 *  sessions can be read, there is at least one, and the record's saved id
 *  is missing or is not among them. */
export function needsSessionPicker(dto: AgentSessionsDto): boolean {
  if (!dto.listable || dto.sessions.length === 0) return false;
  return dto.saved === null || !dto.sessions.some((s) => s.session_id === dto.saved);
}

/** The label of one session in the picker: when it was last written, the
 *  end of its id, and its first prompt. */
export function sessionChoiceLabel(s: KnownSession, now: number): string {
  const id = s.session_id.length <= 8 ? s.session_id : `…${s.session_id.slice(-8)}`;
  const preview = s.preview.trim() ? ` · ${s.preview.trim()}` : "";
  return `${ago(now - s.modified_ms)} · ${id}${preview}`;
}

function ago(ms: number): string {
  const min = Math.max(0, Math.round(ms / 60_000));
  if (min < 1) return "just now";
  if (min < 60) return `${min} min ago`;
  const h = Math.round(min / 60);
  if (h < 48) return `${h} h ago`;
  return `${Math.round(h / 24)} days ago`;
}
