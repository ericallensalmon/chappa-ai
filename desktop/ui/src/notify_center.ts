// The notification center store. Session-only, in-memory.
//
// One entry per thing worth knowing, not one per event. An event is
// RECORDED iff `decide()` produced any output (badge or toast) —
// focused-suppressed events do NOT enter the center ("a focused terminal's
// [OSC 9] produces nothing at all, center included"). The recording
// decision itself lives at the app layer's ONE routing point; this store
// never re-decides anything.
//
// What keeps the list short and true:
//  - a repeat (same source, same message) updates the entry it repeats:
//    newer time, count + 1 (the drawer shows ×N), unread again, back on top;
//  - an entry with an explicit `key` stands for one fact (a stack's drift):
//    `standing` adds, rewrites or removes it as the fact changes;
//  - "waiting for input" entries are marked read when the person goes to
//    that terminal and removed once it stops waiting or closes;
//  - read entries older than a day are dropped, and the list holds at most
//    {@link DEFAULT_CAP} entries.
//
// Session-only in v1 — persisting the center across restarts is a known
// gap. Restart ⇒ empty center.
//
// No DOM, no ipc: pure state + subscribe, so the drawer/banner/badge surfaces
// and the tests all read one store.

import { stripStatusSymbols } from "./attention_merge";

/** How many entries the center holds. */
export const DEFAULT_CAP = 50;
/** How long a read entry stays. */
export const READ_TTL_MS = 24 * 60 * 60 * 1000;

/** What arrived (the wire vocabulary). */
export type CenterKind = "bell" | "notify";

/** What the caller knows at record time. */
export interface CenterEntryInput {
  termId: number;
  /** Owning project (process + project-shell entries), or null. */
  projectId: number | null;
  /** Attribution name: the process name for process terminals; the terminal's
   *  display label for project-bound and plain shells (the field name is
   *  historical — it is really "source name", so a plain shell can attribute
   *  by name without a second field). */
  processName: string | null;
  kind: CenterKind;
  title: string;
  body: string;
  /** A rail view the entry belongs to (a source's news has no terminal):
   *  clicking the entry opens that view. */
  view?: string;
  /** A credential broker call waiting for the person: clicking the entry
   *  opens its approval window. */
  brokerAsk?: string;
  /** A source's notice, by its uid, while it holds: clicking the entry
   *  opens what the notice points to. */
  notice?: string;
  /** The terminal is waiting for the person to answer it: read once they go
   *  to it, gone once it stops waiting or closes. */
  waiting?: boolean;
  /** What makes two events "the same entry". Absent: the source (terminal
   *  or view) and the message. */
  key?: string;
}

/** One recorded event. */
export interface CenterEntry extends CenterEntryInput {
  /** Milliseconds since epoch, from the injected clock. */
  ts: number;
  read: boolean;
  /** How many events this entry stands for (×N when over one). */
  count: number;
}

export interface NotifyCenterOptions {
  /** Capacity; read entries fall off first, then the oldest. */
  cap?: number;
  /** Clock injection (Date.now is defaulted at the APP layer — the app
   *  passes its own; tests pass a fake). */
  now?: () => number;
}

export class NotifyCenter {
  private readonly cap: number;
  private readonly now: () => number;
  /** Newest FIRST — the order every surface renders. */
  private ring: CenterEntry[] = [];
  private listeners = new Set<() => void>();

  constructor(opts: NotifyCenterOptions = {}) {
    this.cap = opts.cap ?? DEFAULT_CAP;
    this.now = opts.now ?? Date.now;
  }

  /** Record one non-suppressed event. A repeat of an entry already held
   *  updates that entry (time, count, unread, back on top) instead of adding
   *  one. Returns the stored entry (the banner layer carries it as its click
   *  payload). */
  record(input: CenterEntryInput): CenterEntry {
    const key = collapseKey(input);
    const at = this.ring.findIndex((e) => collapseKey(e) === key);
    let entry: CenterEntry;
    if (at >= 0) {
      entry = this.ring[at];
      this.ring.splice(at, 1);
      Object.assign(entry, input, { ts: this.now(), read: false, count: entry.count + 1 });
    } else {
      entry = { ...input, ts: this.now(), read: false, count: 1 };
    }
    this.ring.unshift(entry);
    this.trim();
    this.notify();
    return entry;
  }

  /** Keep the entry for one standing fact in step with it: `input` null
   *  removes the entry; the same message again changes nothing (a fact that
   *  is still true is not news); a new message records it as a repeat. */
  standing(key: string, input: CenterEntryInput | null): CenterEntry | null {
    const held = this.ring.find((e) => e.key === key);
    if (input === null) {
      if (held) this.drop((e) => e === held);
      return null;
    }
    if (held && sameMessage(held, input)) return held;
    return this.record({ ...input, key });
  }

  /** Newest-first snapshot view. */
  get entries(): readonly CenterEntry[] {
    return this.ring;
  }

  /** Rewrite a recorded entry in place with a newer event that is the same
   *  moment (a text notification right after its bell): it keeps its place
   *  and its read state, so the unread count does not move. When the new
   *  message repeats another entry, that entry folds into this one. False
   *  when the entry is no longer held (cleared, or fallen off the ring). */
  replace(entry: CenterEntry, input: CenterEntryInput): boolean {
    if (!this.ring.includes(entry)) return false;
    Object.assign(entry, input, { ts: this.now(), read: entry.read });
    const key = collapseKey(entry);
    const twin = this.ring.find((e) => e !== entry && collapseKey(e) === key);
    if (twin) {
      entry.count += twin.count;
      entry.read = entry.read && twin.read;
      this.ring.splice(this.ring.indexOf(twin), 1);
    }
    this.notify();
    return true;
  }

  get unread(): number {
    let n = 0;
    for (const e of this.ring) if (!e.read) n += 1;
    return n;
  }

  markRead(entry: CenterEntry): void {
    if (entry.read) return;
    entry.read = true;
    this.notify();
  }

  markAllRead(): void {
    let changed = false;
    for (const e of this.ring) {
      if (!e.read) {
        e.read = true;
        changed = true;
      }
    }
    if (changed) this.notify();
  }

  /** The person went to (or typed into) `termId`: what it was waiting on
   *  them for has been seen. */
  markWaitingRead(termId: number): void {
    let changed = false;
    for (const e of this.ring) {
      if (e.waiting && e.termId === termId && e.view === undefined && !e.read) {
        e.read = true;
        changed = true;
      }
    }
    if (changed) this.notify();
  }

  /** `termId` is no longer waiting for input (it got its answer, moved on,
   *  exited or closed): its waiting entries are no longer true. */
  dropWaiting(termId: number): void {
    this.drop((e) => e.waiting === true && e.termId === termId && e.view === undefined);
  }

  /** Remove the entries `pred` picks. */
  drop(pred: (e: CenterEntry) => boolean): void {
    const next = this.ring.filter((e) => !pred(e));
    if (next.length === this.ring.length) return;
    this.ring = next;
    this.notify();
  }

  /** Drop read entries older than a day (also done on every record). */
  prune(): void {
    if (this.trim()) this.notify();
  }

  clear(): void {
    if (this.ring.length === 0) return;
    this.ring = [];
    this.notify();
  }

  subscribe(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** Age out read entries, then hold the cap: read entries go before unread
   *  ones, oldest first. Whether anything went. */
  private trim(): boolean {
    const t = this.now();
    const before = this.ring.length;
    this.ring = this.ring.filter((e) => !(e.read && t - e.ts > READ_TTL_MS));
    while (this.ring.length > this.cap) {
      let at = -1;
      for (let i = this.ring.length - 1; i >= 0; i--) {
        if (this.ring[i].read) {
          at = i;
          break;
        }
      }
      this.ring.splice(at >= 0 ? at : this.ring.length - 1, 1);
    }
    return this.ring.length !== before;
  }

  private notify(): void {
    for (const fn of [...this.listeners]) fn();
  }
}

/** One line of text, for comparing messages: status symbols and runs of
 *  whitespace do not make a message different. */
function normalize(text: string): string {
  return stripStatusSymbols(text.trim()).replace(/\s+/g, " ");
}

function sameMessage(a: Pick<CenterEntryInput, "title" | "body">, b: Pick<CenterEntryInput, "title" | "body">): boolean {
  return normalize(a.title) === normalize(b.title) && normalize(a.body) === normalize(b.body);
}

/** What two events must share to be one entry: an explicit key, else the
 *  source (a terminal, or a view and who fed it) and the message. */
export function collapseKey(e: CenterEntryInput): string {
  if (e.key !== undefined) return `key\u001f${e.key}`;
  const source = e.view !== undefined ? `view\u001f${e.view}\u001f${e.processName ?? ""}` : `term\u001f${e.termId}`;
  return `${source}\u001f${normalize(e.title)}\u001f${normalize(e.body)}`;
}

/** The "process · project" attribution line, shared by the banner cards and
 *  the drawer rows. Plain shells (no project) attribute name only. */
export function attributionText(
  entry: Pick<CenterEntry, "projectId" | "processName">,
  projectLabel: (id: number) => string,
): string {
  const name = entry.processName ?? "";
  if (entry.projectId === null) return name;
  const project = projectLabel(entry.projectId);
  return name ? `${name} · ${project}` : project;
}

/** Coarse relative timestamp for drawer rows ("2m ago"). Buckets only —
 *  nothing live-ticks, the drawer re-renders on open/change. */
export function relativeTime(ts: number, now: number): string {
  const s = Math.max(0, Math.floor((now - ts) / 1000));
  if (s < 60) return "just now";
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ago`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ago`;
  return `${Math.floor(h / 24)}d ago`;
}
