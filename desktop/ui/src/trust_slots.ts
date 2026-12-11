// One live trust prompt per thing being trusted (a project's file, the
// workspace file, a source's manifest).
//
// A file can change again while its prompt is open. The open prompt then
// describes content that is no longer on disk, and answering it can only
// fail. So a prompt for newer content REPLACES the open one: the open one
// closes, its caller gets "superseded" and must not send any answer, and the
// new prompt says that the file changed again. The decision that counts is
// the one made on the newest content, and it is sent with the hash of exactly
// that content.
//
// A prompt for the content that is already on screen does not open twice:
// the second caller gets null ("no decision was taken here"), as the open
// prompt owns the answer.

/** What a trust prompt answered: Run/Trust, Cancel, or replaced by a prompt
 *  for newer content (send nothing). */
export type TrustAnswer = boolean | "superseded";

/** What the prompt needs to know about its slot. */
export interface TrustShow {
  /** Aborted when a prompt for newer content replaces this one. */
  signal: AbortSignal;
  /** True when this prompt replaces an open one: the file changed again. */
  changedAgain: boolean;
}

/** The line a replacing prompt shows. */
export const CHANGED_AGAIN_TEXT =
  "The file changed again while the previous prompt was open. This shows its newest content.";

/** The words every "the content changed after the prompt was shown" refusal
 *  from the backend carries (project file, workspace file, source manifest). */
export const STALE_TRUST_TEXT = "changed after the prompt was shown";

/** Whether `err` is the backend refusing a trust answer because the content
 *  changed after its prompt was shown (nothing was trusted). */
export function isStaleTrust(err: unknown): boolean {
  return errorText(err).includes(STALE_TRUST_TEXT);
}

export function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

interface Live {
  content: string;
  ctl: AbortController;
}

export class TrustSlots {
  private readonly live = new Map<string, Live>();
  /** Per target: the content the newest prompt (or settle) was about. */
  private readonly latest = new Map<string, string>();

  /**
   * Show a prompt for `content` (its hash) under `key`. A prompt open for
   * other content under the same key is replaced; one open for the same
   * content keeps the decision and this call resolves null.
   */
  async ask(key: string, content: string, show: (s: TrustShow) => Promise<boolean>): Promise<TrustAnswer | null> {
    const open = this.live.get(key);
    if (open && open.content === content) return null;
    const changedAgain = open !== undefined;
    open?.ctl.abort();
    const me: Live = { content, ctl: new AbortController() };
    this.live.set(key, me);
    this.latest.set(key, content);
    // The replaced prompt answers "superseded" at once, whatever its dialog
    // does with the signal: a late click on it can never become an answer.
    const superseded = new Promise<"superseded">((resolve) =>
      me.ctl.signal.addEventListener("abort", () => resolve("superseded"), { once: true }),
    );
    try {
      const answer = await Promise.race([show({ signal: me.ctl.signal, changedAgain }), superseded]);
      return me.ctl.signal.aborted ? "superseded" : answer;
    } finally {
      if (this.live.get(key) === me) this.live.delete(key);
    }
  }

  /**
   * The target's content is now `content` and needs no prompt (it is
   * trusted, or nothing in it runs unasked): an open prompt for other
   * content closes as superseded.
   */
  settle(key: string, content: string): void {
    const open = this.live.get(key);
    if (open && open.content !== content) {
      this.live.delete(key);
      open.ctl.abort();
    }
    this.latest.set(key, content);
  }

  /** Close the target's open prompt, if any (the target went away). */
  close(key: string): void {
    const open = this.live.get(key);
    if (!open) return;
    this.live.delete(key);
    open.ctl.abort();
  }

  /** Whether newer content than `content` was asked about (or settled) for
   *  `key` since: a refusal of `content` then needs no message, as the newer
   *  prompt already asks again. */
  hasNewer(key: string, content: string): boolean {
    const latest = this.latest.get(key);
    return latest !== undefined && latest !== content;
  }

  /** The keys with a prompt open. */
  openKeys(): string[] {
    return [...this.live.keys()];
  }

  /** The content of the prompt open under `key`, or null. */
  openContent(key: string): string | null {
    return this.live.get(key)?.content ?? null;
  }
}
