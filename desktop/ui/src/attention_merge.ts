// One attention event per terminal, not two.
//
// Many programs ask for attention twice at once: a text notification
// (OSC 9 / 777 / 99, "waiting for your input") and a plain bell right
// before or after it. Handled one by one, that is two center entries, two
// unread counts and, at level All, two toasts for a single moment. This
// module decides, per terminal, whether a new bell or text notification is
// news or the other half of the one just shown:
//
//  - text after a bell (inside the window): the text REPLACES the bell's
//    entry where it sits — same place, same read state, no second toast;
//  - a bell after text: adds nothing (the text already said more);
//  - a bell after a bell: collapses into the first;
//  - text after text: two real messages, both kept.
//
// The window slides: every event of a burst restarts it, so a bell, a text
// and another bell a second apart each stay one event. Different terminals
// never merge. Pure and clock-injected, so the rule is testable without the
// app.

/** How close two signals from one terminal must be to count as one. */
export const ATTENTION_MERGE_WINDOW_MS = 2000;

export type AttentionKind = "bell" | "notify";

/** What to do with a new event. `replace` carries the earlier event's entry
 *  and whether it already reached the user as a toast or banner. */
export type MergeVerdict<E> =
  | { action: "route" }
  | { action: "drop" }
  | { action: "replace"; entry: E; alerted: boolean };

interface Last<E> {
  kind: AttentionKind;
  at: number;
  entry: E;
  alerted: boolean;
}

export class AttentionMerge<E> {
  private readonly last = new Map<number, Last<E>>();

  constructor(
    private readonly now: () => number,
    private readonly windowMs: number = ATTENTION_MERGE_WINDOW_MS,
  ) {}

  /** The verdict for a new `kind` event on `termId`. A dropped bell restarts
   *  the window (it is still part of the burst). */
  check(termId: number, kind: AttentionKind): MergeVerdict<E> {
    const prev = this.last.get(termId);
    const t = this.now();
    if (!prev || t - prev.at >= this.windowMs || t < prev.at) return { action: "route" };
    if (kind === "bell") {
      prev.at = t;
      return { action: "drop" };
    }
    if (prev.kind === "bell") return { action: "replace", entry: prev.entry, alerted: prev.alerted };
    return { action: "route" };
  }

  /** Remember what `termId`'s event became: the entry it recorded (or
   *  updated) and whether the user has been alerted to it by now. */
  remember(termId: number, kind: AttentionKind, entry: E, alerted: boolean): void {
    this.last.set(termId, { kind, at: this.now(), entry, alerted });
  }

  /** The terminal is gone (or its entry was cleared): nothing to merge into. */
  forget(termId: number): void {
    this.last.delete(termId);
  }

  clear(): void {
    this.last.clear();
  }
}

/** Status symbols agent CLIs put in front of a title (spinner frames, idle
 *  and attention marks). Kept in step with the list the backend strips from
 *  row titles, so a notification titled by the program reads like its row. */
const STATUS_SYMBOLS = new Set([
  "·", "•", "✢", "✣", "✤", "✥", "✦", "✧", "✱", "✲", "✳", "✴", "✵", "✶", "✷", "✸", "✹", "✺", "✻",
  "✼", "✽", "✾", "✿", "❀", "◇", "◆", "◐", "◑", "◒", "◓", "○", "●", "✋", "⏳", "⌛",
]);

function isStatusSymbol(ch: string): boolean {
  const cp = ch.codePointAt(0)!;
  return STATUS_SYMBOLS.has(ch) || (cp >= 0x2800 && cp <= 0x28ff);
}

/** `title` without its leading status symbols and the space after each. A
 *  symbol counts only when whitespace (or the end) follows it, so a word that
 *  starts with one of these characters keeps it; other emoji stay. */
export function stripStatusSymbols(title: string): string {
  let rest = title;
  for (;;) {
    const first = String.fromCodePoint(rest.codePointAt(0) ?? 0);
    if (rest === "" || !isStatusSymbol(first)) return rest;
    let after = rest.slice(first.length);
    if (after.startsWith("️")) after = after.slice(1);
    if (!(after === "" || /^\s/.test(after))) return rest;
    rest = after.trimStart();
  }
}

/** Whether a text notification says its program is waiting for the person
 *  to answer it ("… is waiting for your input", "waiting for input").
 *  Such a message stops being true once the program moves on, so the center
 *  treats it as a waiting entry rather than a plain message. */
export function isWaitingMessage(title: string, body: string): boolean {
  return WAITING.test(body) || WAITING.test(title);
}

const WAITING = /\bwaiting for (?:your )?input\b/i;
