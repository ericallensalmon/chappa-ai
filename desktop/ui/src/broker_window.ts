// The credential broker's approval window: one call waiting for the person.
//
// It has to be readable by someone who is not a command-line expert, because
// with the broker in front of every outside service it is the one place a
// person decides what an agent may do. In order it shows: the plain sentence
// (the rule's own words, the app's catalog, or a reading marked as a guess)
// with the call's kind; which service, transport and policy layer; who asked;
// what the agent says about why, marked unverified; the exact call, folded
// unless the description is a guess; then Deny, Approve once, Approve for N
// minutes, Always allow… and Always deny….
//
// Rules the window keeps:
// - It opens only when the person acts on a waiting call (a notification or
//   the waiting list) in the focused window. A call that starts waiting
//   never opens it, and `openBrokerAsk` refuses while the window is not
//   focused: an approval appearing from nowhere is easy to accept by
//   accident.
// - Everything the broker or the agent sends is drawn as text, never markup.
//   The exact call shows control and formatting characters as glyphs.
// - The description comes only from rule text, the app's catalog or a
//   reading of the call itself. The agent's reason is never the description.
// - Under the administrator's Unprotected policy the window itself is the
//   confirmation: it says nothing about a key.
// - "Always…" asks for the scope (this exact call, or calls of its shape)
//   and shows the resulting rule in plain words before anything is saved;
//   always-allow is a loosening and says so.
//
// The fixed security palette: no theme reaches this window.

import type { BrokerApi } from "./broker_api";
import type * as ipc from "./ipc";
import { SECURE_BROKER, SECURE_GATE } from "./security_palette";
import { visibleText } from "./visible";

/** What the person sees for each kind of call. */
export const KIND_LABELS: Record<ipc.BrokerKind, string> = {
  read: "read",
  change: "change",
  delete: "delete",
};

/** Which policy layer put the call in front of the person, in words. */
export const LAYER_TEXT: Record<ipc.BrokerCallLayer, string> = {
  builtin: "the app's built-in rules",
  baseline: "the project's shared policy",
  override: "your personal override",
  unknown: "not in your policy",
};

/** The guess marker for a call the policy does not know. */
export const GUESS_TEXT = "Not in your policy — this description is a guess from the call itself.";

/** The label above an agent's own reason. */
export const AGENT_SAYS = "The agent says (unverified):";

/** The line that says approving needs the key; absent under the
 *  administrator's Unprotected policy. */
export const KEY_HINT = "Approving asks for your security key.";

/** The warning before an "always allow" is saved. */
export const LOOSEN_WARNING =
  "This allows more than the project's shared policy: matching calls will run without asking you. It stays " +
  "marked as your override in Settings ▸ Credentials and in the audit log until you revoke it.";

/** Who asked, in words. Pure. */
export function actorText(actor: ipc.BrokerActorDto): string {
  const who = actor.kind === "person" ? `you (${actor.label})` : actor.label;
  return actor.project ? `${who} · project ${actor.project}` : who;
}

/** One argv word as shown: control and formatting characters as glyphs,
 *  quoted when it is empty or holds a space or a quote, so the word
 *  boundaries read exactly. Pure. */
export function shownWord(word: string): string {
  const v = visibleText(word);
  return v === "" || /[\s"'\\]/.test(v) ? JSON.stringify(v) : v;
}

/** The exact command or request, one line. Pure. */
export function exactText(exact: ipc.BrokerExactDto): string {
  if ("argv" in exact) return exact.argv.map(shownWord).join(" ");
  return `${visibleText(exact.method)} ${visibleText(exact.path)}`;
}

/** `m:ss`. Pure. */
export function countdown(secs: number): string {
  const s = Math.max(0, Math.ceil(secs));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** The service · transport · layer line. Pure. */
export function metaText(ask: ipc.BrokerPendingDto): string {
  return `${ask.service} · ${ask.transport === "http" ? "HTTP" : "command line"} · ${LAYER_TEXT[ask.layer]}`;
}

export interface BrokerAskOptions {
  api: BrokerApi;
  /** The administrator turned the security-key gate off: plain confirm. */
  gateOff: boolean;
  /** The gate's approval window in minutes; 0 hides "Approve for N minutes". */
  windowMinutes: number;
  /** Whether the app's window has focus. Defaults to the document's. */
  focused?: () => boolean;
  container?: HTMLElement;
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

function button(label: string, role: string, ok = false): HTMLButtonElement {
  const b = el("button", ok ? SECURE_GATE.ok : SECURE_GATE.button, label);
  b.type = "button";
  b.dataset.role = role;
  return b;
}

function focusedDefault(): boolean {
  try {
    return document.hasFocus();
  } catch {
    return false;
  }
}

/**
 * Show one waiting call and let the person decide. Resolves with the
 * decision that the broker accepted, or null when the window was closed
 * without one (the call keeps waiting) — and null at once, drawing nothing,
 * when the app's window is not focused.
 */
export function openBrokerAsk(ask: ipc.BrokerPendingDto, opts: BrokerAskOptions): Promise<ipc.BrokerDecision | null> {
  if (!(opts.focused ?? focusedDefault)()) return Promise.resolve(null);
  return new Promise((resolve) => new AskWindow(ask, opts, resolve).show());
}

class AskWindow {
  private readonly root: HTMLDivElement;
  private readonly box: HTMLDivElement;
  private busy = false;
  private done = false;
  private readonly onKey = (e: KeyboardEvent): void => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      this.finish(null);
    }
  };

  constructor(
    private readonly ask: ipc.BrokerPendingDto,
    private readonly opts: BrokerAskOptions,
    private readonly resolve: (d: ipc.BrokerDecision | null) => void,
  ) {
    this.root = el("div", SECURE_GATE.backdrop);
    this.root.className = "chappa-broker-ask";
    this.box = el("div", SECURE_BROKER.box);
    this.box.dataset.role = "brokerAsk";
    this.box.setAttribute("role", "dialog");
    this.box.setAttribute("aria-modal", "true");
    // Focus sits on the box, not a button: a keystroke already in flight
    // answers nothing.
    this.box.tabIndex = -1;
    this.root.appendChild(this.box);
  }

  show(): void {
    this.renderMain();
    (this.opts.container ?? document.body).appendChild(this.root);
    document.addEventListener("keydown", this.onKey, true);
    this.box.focus();
  }

  private finish(decision: ipc.BrokerDecision | null): void {
    if (this.done) return;
    this.done = true;
    document.removeEventListener("keydown", this.onKey, true);
    this.root.remove();
    this.resolve(decision);
  }

  /** The ask itself and the five choices. */
  private renderMain(): void {
    const { ask, opts } = this;
    this.box.replaceChildren();
    const say = el("p", ask.highlight ? SECURE_BROKER.sayWarn : SECURE_BROKER.say);
    say.dataset.role = "brokerSay";
    const tag = el("span", ask.highlight ? SECURE_BROKER.tagWarn : SECURE_BROKER.tag, KIND_LABELS[ask.kind]);
    tag.dataset.role = "brokerKind";
    if (ask.highlight) {
      tag.dataset.highlight = "true";
      say.dataset.highlight = "true";
    }
    say.append(tag, document.createTextNode(ask.say));
    this.box.appendChild(say);
    if (ask.guess) {
      const g = el("p", SECURE_BROKER.guess, GUESS_TEXT);
      g.dataset.role = "brokerGuess";
      this.box.appendChild(g);
    }
    const meta = el("p", SECURE_BROKER.meta, metaText(ask));
    meta.dataset.role = "brokerMeta";
    this.box.appendChild(meta);
    const actor = el("p", SECURE_BROKER.meta, `Asked by ${actorText(ask.actor)}`);
    actor.dataset.role = "brokerActor";
    this.box.appendChild(actor);
    if (ask.agentReason !== undefined && ask.agentReason !== "") {
      const wrap = el("div", "");
      wrap.dataset.role = "brokerAgentSays";
      wrap.append(el("p", SECURE_BROKER.agentLabel, AGENT_SAYS), el("p", SECURE_BROKER.agentText, ask.agentReason));
      this.box.appendChild(wrap);
    }
    const details = el("details", SECURE_BROKER.details);
    details.dataset.role = "brokerExact";
    // A guessed description is only as good as the reading behind it: the
    // exact call is the thing being approved, so it shows unfolded.
    details.open = ask.guess;
    const summary = el("summary", SECURE_BROKER.summary, ask.transport === "http" ? "Exact request" : "Exact command");
    const exact = el("pre", SECURE_BROKER.exact, exactText(ask.exact));
    exact.dataset.role = "brokerExactText";
    details.append(summary, exact);
    this.box.appendChild(details);
    const expires = el("p", SECURE_BROKER.meta, `Refused automatically in ${countdown(ask.expiresSecs)}.`);
    expires.dataset.role = "brokerExpires";
    this.box.appendChild(expires);
    if (!opts.gateOff) {
      const h = el("p", SECURE_BROKER.hint, KEY_HINT);
      h.dataset.role = "brokerKeyHint";
      this.box.appendChild(h);
    }
    const error = el("p", SECURE_BROKER.error);
    error.dataset.role = "brokerError";
    this.box.appendChild(error);

    const row = el("div", SECURE_BROKER.row);
    const deny = button("Deny", "brokerDeny");
    const once = button("Approve once", "brokerOnce", true);
    const buttons = [deny, once];
    let windowBtn: HTMLButtonElement | null = null;
    if (opts.windowMinutes > 0) {
      windowBtn = button(`Approve for ${opts.windowMinutes} min`, "brokerWindow", true);
      windowBtn.title = "Calls of this rule go through without asking until the approval window runs out.";
      buttons.push(windowBtn);
    }
    const always = button("Always allow…", "brokerAlwaysAllow");
    const never = button("Always deny…", "brokerAlwaysDeny");
    buttons.push(always, never);
    const close = button("Later", "brokerLater");
    close.title = "Close this window; the call keeps waiting until it times out.";
    row.append(close, never, always, deny, ...(windowBtn ? [windowBtn] : []), once);
    this.box.appendChild(row);

    const decide = (decision: ipc.BrokerDecision): void => {
      if (this.busy) return;
      this.busy = true;
      for (const b of buttons) b.disabled = true;
      error.textContent = "";
      this.opts.api.decide(ask.id, decision).then(
        (r) => {
          this.busy = false;
          if ("ok" in r && r.ok) return this.finish(decision);
          for (const b of buttons) b.disabled = false;
          error.textContent = "error" in r ? r.error : "Not decided.";
        },
        (err: unknown) => {
          this.busy = false;
          for (const b of buttons) b.disabled = false;
          error.textContent = String(err instanceof Error ? err.message : err).includes("cancelled")
            ? "Not approved: the key prompt was cancelled."
            : String(err instanceof Error ? err.message : err);
        },
      );
    };
    deny.addEventListener("click", () => decide("deny"));
    once.addEventListener("click", () => decide("once"));
    windowBtn?.addEventListener("click", () => decide("window"));
    always.addEventListener("click", () => this.renderScope("always-allow"));
    never.addEventListener("click", () => this.renderScope("always-deny"));
    close.addEventListener("click", () => this.finish(null));
  }

  /** The scope step of "Always…": exact call or its shape, the resulting
   *  rule in plain words, then confirm. */
  private renderScope(decision: "always-allow" | "always-deny"): void {
    const { ask, opts } = this;
    const allow = decision === "always-allow";
    this.box.replaceChildren();
    this.box.dataset.step = "scope";
    const header = el("div", SECURE_BROKER.header);
    const back = el("button", SECURE_BROKER.back);
    back.type = "button";
    back.dataset.role = "brokerScopeBack";
    back.setAttribute("aria-label", "Back to the request");
    back.title = "Back to the request";
    back.textContent = "←";
    header.append(back, el("span", SECURE_BROKER.title, allow ? "Always allow…" : "Always deny…"));
    this.box.appendChild(header);
    this.box.appendChild(el("p", SECURE_BROKER.line, "Which calls should this cover?"));

    const name = `broker-scope-${ask.id}`;
    const options: Array<{ scope: ipc.BrokerScope; label: string }> = [
      { scope: "exact", label: "Only this exact call" },
      { scope: "shape", label: "Calls of this shape (the same rule, any values)" },
    ];
    const radios = new Map<ipc.BrokerScope, HTMLInputElement>();
    for (const o of options) {
      const label = el("label", SECURE_BROKER.choice);
      const r = document.createElement("input");
      r.type = "radio";
      r.name = name;
      r.value = o.scope;
      r.dataset.role = `brokerScope-${o.scope}`;
      label.append(r, document.createTextNode(o.label));
      this.box.appendChild(label);
      radios.set(o.scope, r);
    }
    const preview = el("div", SECURE_BROKER.preview);
    preview.dataset.role = "brokerPreview";
    this.box.appendChild(preview);
    if (allow) {
      const w = el("p", SECURE_BROKER.warning, LOOSEN_WARNING);
      w.dataset.role = "brokerLoosenWarning";
      this.box.appendChild(w);
      if (!opts.gateOff) {
        const h = el("p", SECURE_BROKER.hint, "Saving it asks for your security key.");
        h.dataset.role = "brokerKeyHint";
        this.box.appendChild(h);
      }
    }
    const error = el("p", SECURE_BROKER.error);
    error.dataset.role = "brokerError";
    this.box.appendChild(error);
    const row = el("div", SECURE_BROKER.row);
    const confirm = button(allow ? "Always allow" : "Always deny", "brokerScopeConfirm", true);
    confirm.disabled = true;
    row.append(confirm);
    this.box.appendChild(row);

    let scope: ipc.BrokerScope | null = null;
    let seq = 0;
    const pick = (s: ipc.BrokerScope): void => {
      scope = s;
      radios.get(s)!.checked = true;
      confirm.disabled = true;
      error.textContent = "";
      preview.replaceChildren(document.createTextNode("Reading the rule…"));
      const mine = ++seq;
      opts.api.previewAlways(ask.id, s).then(
        (p) => {
          // A slower answer for the other choice must not land under this one.
          if (mine !== seq || this.done) return;
          const sayLine = el("div", "", p.say);
          sayLine.dataset.role = "brokerPreviewSay";
          const ruleLine = el("div", SECURE_BROKER.previewRule, visibleText(p.rule));
          ruleLine.dataset.role = "brokerPreviewRule";
          preview.replaceChildren(sayLine, ruleLine);
          confirm.disabled = false;
        },
        (err: unknown) => {
          if (mine !== seq) return;
          preview.replaceChildren();
          error.textContent = String(err instanceof Error ? err.message : err);
        },
      );
    };
    for (const [s, r] of radios) r.addEventListener("change", () => pick(s));
    pick("exact");

    back.addEventListener("click", () => {
      seq += 1;
      delete this.box.dataset.step;
      this.renderMain();
    });
    confirm.addEventListener("click", () => {
      if (this.busy || scope === null || confirm.disabled) return;
      this.busy = true;
      confirm.disabled = true;
      const chosen = scope;
      opts.api.decide(ask.id, decision, chosen).then(
        (r) => {
          this.busy = false;
          if ("ok" in r && r.ok) return this.finish(decision);
          confirm.disabled = false;
          error.textContent = "error" in r ? r.error : "Not saved.";
        },
        (err: unknown) => {
          this.busy = false;
          confirm.disabled = false;
          const text = String(err instanceof Error ? err.message : err);
          error.textContent = text.includes("cancelled") ? "Not saved: the key prompt was cancelled." : text;
        },
      );
    });
  }
}
