// The calls waiting for the person, kept current from the broker.
//
// A call that starts waiting is announced (`onNew`: a notification, a banner
// when the window is focused, an OS notification when it is not) and counted
// on the waiting list. It is never opened by itself: the approval window
// appears only from `open`, which the notification and the waiting list call
// when the person acts on them, and `openBrokerAsk` refuses again if the
// app's window is not focused at that moment.

import { realBrokerApi, type BrokerApi } from "./broker_api";
import { openBrokerAsk } from "./broker_window";
import type * as ipc from "./ipc";

export class BrokerAsks {
  private list: ipc.BrokerPendingDto[] = [];
  private readonly seen = new Set<string>();
  private readonly listeners = new Set<() => void>();
  private readonly newListeners = new Set<(ask: ipc.BrokerPendingDto) => void>();
  private unlisten: (() => void) | null = null;
  /** The id whose window is open, so a second click does not stack a
   *  second window over it. */
  private openId: string | null = null;

  constructor(
    readonly api: BrokerApi = realBrokerApi,
    private readonly focused?: () => boolean,
  ) {}

  /** Listen for changes and read the current list. */
  async start(): Promise<void> {
    if (!this.unlisten) this.unlisten = await this.api.onPendingChanged(() => void this.refresh());
    await this.refresh();
  }

  stop(): void {
    this.unlisten?.();
    this.unlisten = null;
  }

  get pending(): readonly ipc.BrokerPendingDto[] {
    return this.list;
  }

  async refresh(): Promise<void> {
    let next: ipc.BrokerPendingDto[];
    try {
      next = (await this.api.pending()) ?? [];
    } catch {
      return;
    }
    this.list = next;
    const fresh = next.filter((a) => !this.seen.has(a.id));
    for (const a of fresh) this.seen.add(a.id);
    for (const fn of [...this.listeners]) fn();
    for (const a of fresh) for (const fn of [...this.newListeners]) fn(a);
  }

  /** The list changed. */
  subscribe(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** A call started waiting. Announce it; never open it from here. */
  onNew(fn: (ask: ipc.BrokerPendingDto) => void): () => void {
    this.newListeners.add(fn);
    return () => this.newListeners.delete(fn);
  }

  /** The person acted on a waiting call (its notification or its row on the
   *  waiting list): show it. Resolves with the decision, or null when there
   *  was none (closed, gone, window not focused). */
  async open(id: string): Promise<ipc.BrokerDecision | null> {
    if (this.openId !== null) return null;
    const ask = this.list.find((a) => a.id === id);
    if (!ask) return null;
    this.openId = id;
    try {
      // Unknown gate state reads as "on": the window then says a key is
      // needed, which is never the less careful wording.
      const [state, minutes] = await Promise.all([
        this.api.state().catch(() => null),
        this.api.windowMinutes().catch(() => 0),
      ]);
      return await openBrokerAsk(ask, {
        api: this.api,
        gateOff: state?.gateOff === true,
        windowMinutes: minutes,
        focused: this.focused,
      });
    } finally {
      this.openId = null;
      void this.refresh();
    }
  }
}

/** The app's one list of waiting broker calls. */
export const brokerAsks = new BrokerAsks();
