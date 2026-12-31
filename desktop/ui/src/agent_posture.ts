// The agent setup card: what an agent started with one tool could do if its
// instructions were hijacked, in plain words, fact by fact.
//
// The facts come from the app (`agent_posture`): the tool as the app
// launches it, its folder's settings as the folder's trust read them at the
// tool's last start, and the app's own state. The card only draws them. A
// fact the app does not know reads "unknown" and is marked unsafe, like an
// unsafe answer: nobody should read silence as safety.
//
// Text from a folder's settings (server names, files) is shown as text,
// with invisible characters made visible.
//
// The card is drawn on an agent tool's settings page (theme colours) and on
// the automation approval screen (the fixed security palette, which no
// theme may calm down).

import * as ipc from "./ipc";
import { SECURITY } from "./security_palette";
import type { NeedsYouSection } from "./sources/needs_you";
import { visibleText } from "./visible";

/** How a fact reads: fine, unsafe, or not known (counted unsafe). */
export type FactTone = "ok" | "unsafe" | "unknown";

export interface CardLine {
  /** Stable: `runs-as`, `network`, `writes`, `commands`, `tools`,
   *  `account`, `on-its-own`, `credentials`. */
  key: string;
  label: string;
  tone: FactTone;
  /** The fact in plain words. */
  text: string;
  /** Items under it (servers, reasons, hosts), each as plain text. */
  items: string[];
}

const UNKNOWN = "unknown";

function unknownLine(key: string, label: string, why: string): CardLine {
  return { key, label, tone: "unknown", text: `${UNKNOWN}: ${why}`, items: [] };
}

function runsAsLine(r: ipc.PostureRunsAs): CardLine {
  const label = "Runs as";
  switch (r.kind) {
    case "you":
      return { key: "runs-as", label, tone: "unsafe", text: "runs as you: can use anything your account can (its sign-ins, the network, your files)", items: [] };
    case "account":
      return { key: "runs-as", label, tone: "unsafe", text: `runs as the account ${visibleText(r.name)}: can use anything that account can`, items: [] };
    case "container":
      return {
        key: "runs-as",
        label,
        tone: "unknown",
        text: `in the container ${visibleText(r.name)}, which the app does not make or watch: what it can use there is ${UNKNOWN}`,
        items: [],
      };
    case "contained":
      return {
        key: "runs-as",
        label,
        tone: "ok",
        text: r.readOnly ? "contained: it sees only its worktree, read-only" : "contained: it sees only its worktree",
        items: [],
      };
  }
}

function networkLine(f: ipc.PostureFact<ipc.PostureNetwork>): CardLine {
  const label = "Network";
  if (f.state === "unknown") return unknownLine("network", label, f.why);
  if (f.value.kind === "anywhere") return { key: "network", label, tone: "unsafe", text: "anywhere", items: [] };
  const hosts = f.value.hosts.map((t) => visibleText(t));
  return {
    key: "network",
    label,
    tone: "ok",
    text: hosts.length ? "only these hosts:" : "nowhere outside its container",
    items: hosts,
  };
}

function writesLine(f: ipc.PostureFact<ipc.PostureWrites>): CardLine {
  const label = "Writes";
  if (f.state === "unknown") return unknownLine("writes", label, f.why);
  switch (f.value.kind) {
    case "anywhere":
      return { key: "writes", label, tone: "unsafe", text: "anywhere your account can", items: [] };
    case "account":
      return { key: "writes", label, tone: "unsafe", text: `anywhere the account ${visibleText(f.value.name)} can`, items: [] };
    case "worktree":
      return { key: "writes", label, tone: "ok", text: "its worktree only", items: [] };
    case "nothing":
      return { key: "writes", label, tone: "ok", text: "nothing on this computer", items: [] };
  }
}

function commandsLine(f: ipc.AgentPostureDto["commands"]): CardLine {
  const label = "Runs commands without asking";
  if (f.state === "unknown") return unknownLine("commands", label, f.why);
  if (!f.value.withoutAsking) return { key: "commands", label, tone: "ok", text: "no: it asks you first", items: [] };
  return { key: "commands", label, tone: "unsafe", text: "yes:", items: f.value.because.map((t) => visibleText(t)) };
}

function serverText(s: ipc.PostureServer): string {
  const what = s.kind === "plugin" ? "plugin" : "server";
  const watched = s.watched ? "watched" : "not watched";
  const pinned =
    s.pinned.state === "unknown" ? `pinned: ${UNKNOWN}` : s.pinned.value ? "pinned to one version" : "not pinned: what it runs can change";
  return `${visibleText(s.name)} (${what} in ${visibleText(s.file)}; ${watched}; ${pinned})`;
}

function toolsLine(f: ipc.PostureFact<ipc.PostureServer[]>): CardLine {
  const label = "Tools";
  if (f.state === "unknown") return unknownLine("tools", label, f.why);
  if (!f.value.length) return { key: "tools", label, tone: "ok", text: "no servers or plugins in its folder's settings", items: [] };
  const loose = f.value.some((s) => !s.watched || s.pinned.state === "unknown" || !s.pinned.value);
  return {
    key: "tools",
    label,
    tone: loose ? "unsafe" : "ok",
    text: "servers and plugins from its folder's settings:",
    items: f.value.map(serverText),
  };
}

function accountLine(f: ipc.PostureFact<ipc.PostureServer[]>): CardLine {
  const label = "Your account's own settings";
  if (f.state === "unknown") return unknownLine("account", label, f.why);
  return { key: "account", label, tone: "unsafe", text: "servers and plugins:", items: f.value.map(serverText) };
}

function onItsOwnLine(f: ipc.PostureFact<string[]>): CardLine {
  const label = "Runs on its own when it starts";
  if (f.state === "unknown") return unknownLine("on-its-own", label, f.why);
  if (!f.value.length) return { key: "on-its-own", label, tone: "ok", text: "nothing from its folder's settings", items: [] };
  return {
    key: "on-its-own",
    label,
    tone: "unsafe",
    text: "from its folder's settings (trusted for that folder):",
    items: f.value.map((t) => visibleText(t)),
  };
}

function credentialsLine(c: ipc.AgentPostureDto["credentials"]): CardLine {
  const label = "Credentials";
  const items: string[] = [];
  if (c.wholeEnvironment) items.push("everything in your own environment");
  if (c.env.length) items.push(`the variables ${c.env.map((t) => visibleText(t)).join(", ")}`);
  if (c.broker.state === "unknown") items.push(`the credential broker's services: ${UNKNOWN} (${c.broker.why})`);
  else if (c.broker.value.length) items.push(`through the credential broker: ${c.broker.value.map((t) => visibleText(t)).join(", ")}`);
  const tone: FactTone = c.broker.state === "unknown" ? "unknown" : c.wholeEnvironment ? "unsafe" : "ok";
  return {
    key: "credentials",
    label,
    tone,
    text: items.length ? "it is handed:" : "nothing to sign in with",
    items,
  };
}

/** The card's lines, in reading order. */
export function cardLines(p: ipc.AgentPostureDto): CardLine[] {
  return [
    runsAsLine(p.runsAs),
    networkLine(p.network),
    writesLine(p.writes),
    commandsLine(p.commands),
    toolsLine(p.tools),
    accountLine(p.accountSettings),
    onItsOwnLine(p.onItsOwn),
    credentialsLine(p.credentials),
  ];
}

const REASON_WORDS: Record<ipc.PostureUnsafe, string> = {
  "runs-as-you": "runs as you",
  "network-anywhere": "can reach the network anywhere",
  "commands-without-asking": "can run commands without asking",
};

/** The card's headline: the unsafe reasons, or that none is known. */
export function headline(card: ipc.AgentPostureCardDto): string {
  if (!card.unsafeReasons.length) return "Nothing known makes this setup unsafe.";
  const words = card.unsafeReasons.map((r) => REASON_WORDS[r] ?? r);
  return `Unsafe if hijacked: it ${words.join(", ")} (or the app cannot tell).`;
}

/** Where the folder facts come from. */
export function basisLine(card: ipc.AgentPostureCardDto): string {
  if (card.folder === null) return "It has not started yet, so what its folder's settings allow is unknown until it does.";
  return `Its folder's settings as read for its last start, in ${visibleText(card.folder)}.`;
}

interface Palette {
  box: string;
  title: string;
  muted: string;
  text: string;
  ok: string;
  unsafe: string;
  unknown: string;
}

const THEME: Palette = {
  box: "margin:0 0 12px;padding:8px 10px;border:1px solid var(--ui-border-subtle);border-radius:var(--ui-radius-md);background:var(--ui-bg-raised);font:var(--ui-size-small) var(--ui-font-sans);",
  title: "color:var(--ui-text-strong);font-weight:600;",
  muted: "color:var(--ui-text-muted);",
  text: "color:var(--ui-text);",
  ok: "color:var(--ui-ok);",
  unsafe: "color:var(--ui-danger);",
  unknown: "color:var(--ui-warn);",
};

const SECURE: Palette = {
  box: `margin:0 0 12px;padding:8px 10px;border:1px solid ${SECURITY.border};border-radius:6px;background:${SECURITY.card};font:12px system-ui,sans-serif;color:${SECURITY.text};`,
  title: `color:${SECURITY.title};font-weight:600;`,
  muted: `color:${SECURITY.muted};`,
  text: `color:${SECURITY.text};`,
  ok: `color:${SECURITY.ok};`,
  unsafe: `color:${SECURITY.notice};`,
  unknown: `color:${SECURITY.warn};`,
};

const TONE_WORD: Record<FactTone, string> = { ok: "ok", unsafe: "unsafe", unknown: "unknown, so unsafe" };

function el(tag: string, css: string, text?: string): HTMLElement {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

/** The card for `card`. `secure`: drawn in the fixed security palette. */
export function renderPostureCard(card: ipc.AgentPostureCardDto, opts: { secure?: boolean } = {}): HTMLElement {
  const pal = opts.secure ? SECURE : THEME;
  const box = el("section", pal.box);
  box.className = "chappa-posture-card";
  box.dataset.role = "posture";
  box.dataset.unsafe = String(card.unsafeReasons.length > 0);
  box.setAttribute("aria-label", `What ${card.toolName} could do if hijacked`);
  box.appendChild(el("div", pal.title, `If ${visibleText(card.toolName)} were hijacked, it could:`));
  const head = el("div", `margin:2px 0 6px;${card.unsafeReasons.length ? pal.unsafe : pal.ok}`, headline(card));
  head.dataset.role = "headline";
  box.appendChild(head);
  for (const line of cardLines(card.posture)) {
    const row = el("div", "margin:3px 0;line-height:1.45;overflow-wrap:anywhere;");
    row.dataset.fact = line.key;
    row.dataset.tone = line.tone;
    // Not known reads like unsafe: it is counted as unsafe.
    row.dataset.unsafe = String(line.tone !== "ok");
    const mark = el("span", `${line.tone === "ok" ? pal.ok : line.tone === "unsafe" ? pal.unsafe : pal.unknown}font-weight:600;`, `[${TONE_WORD[line.tone]}] `);
    mark.dataset.role = "tone";
    row.append(mark, el("span", pal.title, `${line.label}: `), el("span", pal.text, line.text));
    if (line.items.length) {
      const list = el("ul", `margin:2px 0 0 18px;padding:0;${pal.text}`);
      for (const item of line.items) list.appendChild(el("li", "", item));
      row.appendChild(list);
    }
    box.appendChild(row);
  }
  const basis = el("div", `margin:6px 0 0;${pal.muted}`, basisLine(card));
  basis.dataset.role = "basis";
  box.appendChild(basis);
  return box;
}

/** Where the card's facts come from; tests pass a fake. */
export interface PostureApi {
  card(toolId: number): Promise<ipc.AgentPostureCardDto | null>;
}

export const tauriPosture: PostureApi = {
  card: (toolId) => (ipc.inTauri() ? ipc.agentPosture(toolId) : Promise.resolve(null)),
};

/** A box that fills with the card of `toolId` once the app answers (a
 *  failed read says so in place). */
export function postureSlot(api: PostureApi, toolId: number, opts: { secure?: boolean } = {}): HTMLElement {
  const slot = document.createElement("div");
  slot.dataset.role = "posture-slot";
  void api.card(toolId).then(
    (card) => {
      if (card) slot.replaceChildren(renderPostureCard(card, opts));
    },
    (err: unknown) => {
      const pal = opts.secure ? SECURE : THEME;
      slot.replaceChildren(el("div", `${pal.box}${pal.unknown}`, `What this setup could do if hijacked is unknown: ${String(err)}`));
    },
  );
  return slot;
}

/** One changed setup as Needs you lists it. */
export interface PostureWarningRow {
  warning: ipc.AgentPostureWarningDto;
  dismiss: () => void;
}

/** The section for setups whose posture changed between two starts: one
 *  counted row each, saying what changed, until the person dismisses it. */
export function postureWarningsSection(rows: readonly PostureWarningRow[]): NeedsYouSection | null {
  if (!rows.length) return null;
  return {
    id: "agent-posture",
    title: "Agent setups that changed",
    rows: rows.map((r) => ({
      id: `agent-posture:${r.warning.id}`,
      kind: "posture",
      title: `${visibleText(r.warning.toolName)} in ${visibleText(r.warning.folder)}`,
      detail: `What it could do if hijacked changed since its last start: ${r.warning.changes.map((t) => visibleText(t)).join("; ")}`,
      badge: { text: "setup changed", tone: "warn" },
      tone: "warn",
      folded: false,
      counted: true,
      sourceId: null,
      sourceLabel: null,
      actions: [],
      opens: null,
      local: { label: "Dismiss", run: r.dismiss },
    })),
  };
}

/** The toast for a start whose setup changed. */
export function warningToast(w: ipc.AgentPostureWarningDto): string {
  return `${visibleText(w.toolName)} in ${visibleText(w.folder)}: what it could do if hijacked changed since its last start (${w.changes.map((t) => visibleText(t)).join("; ")}). It is listed in Needs you.`;
}
