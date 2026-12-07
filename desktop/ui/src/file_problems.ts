// A project's chappa.yml or the linked workspace file that is not loaded.
//
// A file that does not load is refused whole: its commands and stacks seem
// to be missing, and nothing new from it runs. That must be impossible to
// miss, so the app says it everywhere the file is seen:
//  - where the file is listed (the project page, Settings ▸ Workspace): an
//    error block saying what it means, what is wrong, how to fix it when the
//    app knows, the file and line, and an Open file button;
//  - on the project's or the workspace's row in the rail: a warning marker;
//  - in Needs you: one row per file, counted;
//  - one notification when it first happens, not repeated until the file
//    changes (the content hash of the bytes that failed is the key).
// All of it clears as soon as a fixed version of the file loads.
//
// Pure except for the small DOM builders; the app owns the state.

import type * as ipc from "./ipc";

/** What a file that is not loaded means, said the same way everywhere. */
export const NOT_LOADED = "This file is not loaded: nothing from it runs until it is fixed.";
/** What still runs: commands started before the file broke keep the
 *  definition they were started with. */
export const STILL_RUNNING = "Commands already running from it keep running as they were started.";

/** The file's name, from its full path (either separator). */
export function fileName(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

/** `team.yml, line 5` (or just the name when the line is unknown). */
export function whereText(p: ipc.FileProblemDto): string {
  return p.line ? `${fileName(p.file)}, line ${p.line}` : fileName(p.file);
}

/** The one-line notification / Needs you detail: the hint when the app has
 *  one, else what the loader said. */
export function shortReason(p: ipc.FileProblemDto): string {
  return p.hint ?? p.message;
}

/** The notification for a file that just stopped loading. */
export function noticeText(label: string, p: ipc.FileProblemDto): { title: string; body: string } {
  return {
    title: `${label} is not loaded`,
    body: `${whereText(p)}: ${shortReason(p)} ${NOT_LOADED}`,
  };
}

/**
 * Which problems were announced, per file: a problem is news the first time
 * it is seen for its file and content; the same content again is not, and a
 * file that loads forgets it (so breaking it again is news).
 */
export class ProblemNotices {
  private readonly seen = new Map<string, string>();

  /** Whether `problem` is news for `key`, recording it. `null` = the file
   *  loads now. */
  take(key: string, problem: ipc.FileProblemDto | null | undefined): boolean {
    if (!problem) {
      this.seen.delete(key);
      return false;
    }
    const signature = problem.contentHash ?? `unreadable:${problem.message}`;
    if (this.seen.get(key) === signature) return false;
    this.seen.set(key, signature);
    return true;
  }
}

const BLOCK_CSS =
  "margin:0 0 8px;padding:8px 10px;border:1px solid var(--ui-danger-border);border-radius:var(--ui-radius-md);" +
  "background:var(--ui-danger-bg);color:var(--ui-danger-fg);font:var(--ui-size-small) var(--ui-font-sans);line-height:1.45;" +
  "display:flex;flex-direction:column;gap:4px;word-break:break-word;";
const MONO_CSS = "font:var(--ui-size-small) var(--ui-font-mono);white-space:pre-wrap;";
const BUTTON_CSS =
  "align-self:flex-start;border:1px solid var(--ui-danger-border);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);" +
  "color:var(--ui-text);font:var(--ui-size-caption) var(--ui-font-sans);cursor:pointer;padding:3px 8px;";

export interface ProblemBlockOptions {
  /** Opens the file at its line; absent: no button. */
  open?: (p: ipc.FileProblemDto) => void;
  /** Add the line about commands already running (a file that loaded
   *  before and broke since). */
  stillRunning?: boolean;
}

/** The error block shown where the file is listed. */
export function problemBlock(p: ipc.FileProblemDto, opts: ProblemBlockOptions = {}): HTMLDivElement {
  const block = document.createElement("div");
  block.className = "chappa-file-problem";
  block.setAttribute("role", "alert");
  block.style.cssText = BLOCK_CSS;
  const title = document.createElement("strong");
  title.dataset.role = "problemTitle";
  title.textContent = NOT_LOADED;
  block.appendChild(title);
  if (opts.stillRunning) {
    const still = document.createElement("div");
    still.textContent = STILL_RUNNING;
    block.appendChild(still);
  }
  if (p.hint) {
    const hint = document.createElement("div");
    hint.dataset.role = "problemHint";
    hint.textContent = p.hint;
    block.appendChild(hint);
  }
  const where = document.createElement("div");
  where.dataset.role = "problemWhere";
  where.style.cssText = MONO_CSS;
  where.textContent = `${p.line ? `${p.file}:${p.line}` : p.file}\n${p.message}`;
  block.appendChild(where);
  if (opts.open) {
    const open = opts.open;
    const button = document.createElement("button");
    button.type = "button";
    button.dataset.action = "openProblemFile";
    button.textContent = "Open file";
    button.title = p.line ? `Open ${fileName(p.file)} at line ${p.line}` : `Open ${fileName(p.file)}`;
    button.style.cssText = BUTTON_CSS;
    button.addEventListener("mousedown", (e) => e.preventDefault());
    button.addEventListener("click", () => open(p));
    block.appendChild(button);
  }
  return block;
}

/** The rail's warning marker for a row whose file is not loaded. */
export function problemMarker(p: ipc.FileProblemDto): HTMLSpanElement {
  const marker = document.createElement("span");
  marker.className = "chappa-file-problem-marker";
  marker.dataset.role = "fileProblem";
  marker.textContent = "⚠";
  marker.title = `${fileName(p.file)} is not loaded: ${shortReason(p)}`;
  marker.setAttribute("aria-label", marker.title);
  marker.style.cssText = "flex:none;color:var(--ui-danger);font:600 var(--ui-size-small) var(--ui-font-sans);";
  return marker;
}
