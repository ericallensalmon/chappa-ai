// Keyboard flow through a list of entries (the gates in Needs you, the runs
// in the Automation tab): Down / j and Up / k move to the next and previous
// entry, Home and End to the first and last, Enter on an entry opens it.
// Only plain keys count (no Ctrl, Alt or Cmd), and never while typing in a
// field, so terminal and menu shortcuts keep working.

/** What a key press asks of the list, or null when it is not the list's. */
export type ListMove = "next" | "prev" | "first" | "last" | "open";

export function listMove(e: Pick<KeyboardEvent, "key" | "ctrlKey" | "altKey" | "metaKey" | "isComposing">): ListMove | null {
  if (e.ctrlKey || e.altKey || e.metaKey || e.isComposing) return null;
  switch (e.key) {
    case "ArrowDown":
    case "j":
      return "next";
    case "ArrowUp":
    case "k":
      return "prev";
    case "Home":
      return "first";
    case "End":
      return "last";
    case "Enter":
      return "open";
    default:
      return null;
  }
}

/** The entry a move lands on, from `at` (-1: none focused yet) among `n`
 *  entries; null when there is nowhere to go. Moves stop at the ends. */
export function moveIndex(move: Exclude<ListMove, "open">, at: number, n: number): number | null {
  if (n === 0) return null;
  if (move === "first") return 0;
  if (move === "last") return n - 1;
  if (at < 0) return move === "next" ? 0 : n - 1;
  const next = move === "next" ? at + 1 : at - 1;
  return next < 0 || next >= n ? null : next;
}

export interface ListKeysOptions {
  /** The entries, in screen order: each is an element that holds focus
   *  (a row's title button). */
  entries(): HTMLElement[];
  /** Enter on an entry. Absent: Enter is left to the focused element (a
   *  button clicks itself). */
  open?(entry: HTMLElement): void;
  /** Whether a press with nothing in the list focused may start the walk
   *  (focus on the page itself). Default: only from inside an entry. */
  fromHost?: boolean;
}

function typing(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return target.isContentEditable || target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement;
}

/** Bind the flow on `host`; answers the unbind. */
export function bindListKeys(host: HTMLElement, opts: ListKeysOptions): () => void {
  const onKey = (e: KeyboardEvent): void => {
    if (e.defaultPrevented || typing(e.target)) return;
    const move = listMove(e);
    if (move === null) return;
    const entries = opts.entries();
    const target = e.target instanceof Node ? e.target : null;
    const at = entries.findIndex((el) => target !== null && (el === target || el.contains(target) || entryRow(el)?.contains(target)));
    if (at < 0 && !(opts.fromHost && target === host)) return;
    if (move === "open") {
      if (at < 0 || !opts.open) return;
      // Enter on another of the row's controls (its menu, its copy button)
      // is that control's own.
      const control = target instanceof Element ? target.closest("button,a") : null;
      if (control && control !== entries[at]) return;
      e.preventDefault();
      opts.open(entries[at]);
      return;
    }
    const to = moveIndex(move, at, entries.length);
    if (to === null) return;
    e.preventDefault();
    entries[to].focus();
    entries[to].scrollIntoView?.({ block: "nearest" });
  };
  host.addEventListener("keydown", onKey);
  return () => host.removeEventListener("keydown", onKey);
}

/** The row an entry sits in (the closest table row), so a press on any of
 *  its controls counts as being on that entry. */
function entryRow(el: HTMLElement): HTMLElement | null {
  return el.closest<HTMLElement>(".chappa-dt-row");
}
