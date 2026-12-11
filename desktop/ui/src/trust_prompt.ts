// The one renderer every trust prompt draws through: a project's chappa.yml,
// the workspace file, a source's manifest, and an agent a source launches.
//
// Rust sends what the trust covers as data (commands with their argv,
// environment and working folder; covered files; the stack runners; for a
// source its views, links, actions and how it is held). This module turns
// that into something a person can read before agreeing to it: what changed
// since they last trusted, a one-line summary, cards grouped by when they
// run, each command with its script in front and the interpreter's
// boilerplate muted, and a short flag on anything worth a second look. The
// exact form stays one click away on every card.
//
// It only presents. What is trusted is the hash Rust computed over all of
// it, folded parts included, and the prompt says so. Every value is the
// definition's own text: it is set with `textContent` (never parsed as
// markup) and its control characters, line breaks and bidi marks are shown
// as glyphs, so a value cannot fake a line, a heading or a card of its own.

import type * as ipc from "./ipc";
import { SECURE_DIALOG, SECURE_TRUST } from "./security_palette";
import { VIEW_LABELS, isRailView, linkHostText, originLabel } from "./sources_store";
import { mixedScripts, visibleText } from "./visible";

/** How many characters one line of a trust entry shows before the rest
 *  folds behind a "…(N more characters)" toggle. */
export const TRUST_LINE_CAP = 300;

/** What a trust prompt draws: a file's content, a source, or an agent a
 *  source asks to launch. */
export type TrustModel =
  | { kind: "file"; data: ipc.TrustPromptData }
  | { kind: "source"; source: ipc.SourceDto; trust: ipc.SourceTrustDto }
  | { kind: "launch"; launch: LaunchModel };

/** An agent launch as it is approved: who asks, what runs where, with
 *  which env, and the whole prompt the agent is handed. */
export interface LaunchModel {
  /** The asking source, by the name it is shown by. */
  source: string;
  tool: string;
  cwd: string;
  env: [string, string][];
  prompt: string;
}

/** What the renderer needs from the dialog around it. */
export interface RenderContext {
  /** Characters a line shows before it folds. */
  cap: number;
  /** Called after anything unfolds (the list may now be longer). */
  onExpand: () => void;
}

// --- reading a command ---------------------------------------------------

/** A command as a person reads it: what kind of thing runs, the script or
 *  program in front, its arguments after it, the interpreter's options as
 *  muted boilerplate, and code written inline when there is no file. */
export interface ReadableCommand {
  /** "PowerShell script", "Node script", … ; null for a program the table
   *  does not know (shown as its command line). */
  kind: string | null;
  /** The script, module, package or program: the part to read first. */
  main: string | null;
  args: string[];
  /** The interpreter and its options, before `main`. */
  boilerplate: string[];
  /** Code passed on the command line instead of a file (`sh -c …`). */
  inline: string | null;
}

/** A program's name without its folder and Windows extension, lowercased. */
function programName(word: string): string {
  const base = word.split(/[\\/]/).pop() ?? word;
  return base.toLowerCase().replace(/\.(exe|cmd|bat|com)$/, "");
}

/** Shell operators: a line holding one is interpreted by the shell, not
 *  read as plain words. */
const SHELL_OPERATORS = /[|&;<>`$\r\n]/;

/** Options that take the next word as their value, per interpreter. */
const PWSH_VALUE = /^-(executionpolicy|ep|ex|workingdirectory|wd|windowstyle|w|outputformat|of|o|inputformat|if|configurationname|version|v|settingsfile|psconsolefile)$/i;
const NODE_VALUE = /^(-r|--require|--import|--loader|--experimental-loader|-C|--conditions|--input-type|--title)$/;
const PYTHON_VALUE = /^-[XW]$/;
const NPX_VALUE = /^(-p|--package|-c|--call)$/;

/** The first word at or after `from` that is not an option (skipping the
 *  values of options that take one). */
function firstPlain(argv: string[], from: number, takesValue: RegExp): number {
  for (let i = from; i < argv.length; i++) {
    const w = argv[i];
    if (!w.startsWith("-")) return i;
    if (takesValue.test(w)) i++;
  }
  return -1;
}

function unknownCommand(argv: string[]): ReadableCommand {
  return { kind: null, main: argv[0] ?? "", args: argv.slice(1), boilerplate: [], inline: null };
}

/**
 * Read an argv with the small table of interpreter forms: PowerShell with
 * `-File` (or `-Command`), node, python, a POSIX shell, `cmd /c`, npx and
 * npm-style runners. Anything else reads as its own command line.
 */
export function readArgv(argv: string[]): ReadableCommand {
  if (argv.length === 0) return { kind: null, main: null, args: [], boilerplate: [], inline: null };
  const prog = programName(argv[0]);
  const script = (kind: string, at: number): ReadableCommand => ({
    kind,
    main: argv[at],
    args: argv.slice(at + 1),
    boilerplate: argv.slice(0, at),
    inline: null,
  });
  const inline = (kind: string, at: number, code: string): ReadableCommand => ({
    kind,
    main: null,
    args: [],
    boilerplate: argv.slice(0, at),
    inline: code,
  });
  if (prog === "pwsh" || prog === "powershell") {
    for (let i = 1; i < argv.length; i++) {
      const w = argv[i];
      if (/^-(file|f)$/i.test(w) && i + 1 < argv.length) return script("PowerShell script", i + 1);
      if (/^-(command|c|encodedcommand|enc|ec|e)$/i.test(w)) {
        return inline("PowerShell command", i + 1, argv.slice(i + 1).join(" "));
      }
      if (PWSH_VALUE.test(w)) {
        i++;
        continue;
      }
      if (!w.startsWith("-")) return script("PowerShell script", i);
    }
    return unknownCommand(argv);
  }
  if (prog === "node" || prog === "nodejs") {
    for (let i = 1; i < argv.length; i++) {
      const w = argv[i];
      if (/^(-e|--eval|-p|--print)$/.test(w)) return inline("Node code", i + 1, argv[i + 1] ?? "");
      if (NODE_VALUE.test(w)) {
        i++;
        continue;
      }
      if (!w.startsWith("-")) return script("Node script", i);
    }
    return unknownCommand(argv);
  }
  if (/^(python[0-9.]*|py)$/.test(prog)) {
    for (let i = 1; i < argv.length; i++) {
      const w = argv[i];
      if (w === "-c") return inline("Python code", i + 1, argv[i + 1] ?? "");
      if (w === "-m" && i + 1 < argv.length) return script("Python module", i + 1);
      if (PYTHON_VALUE.test(w)) {
        i++;
        continue;
      }
      if (!w.startsWith("-")) return script("Python script", i);
    }
    return unknownCommand(argv);
  }
  if (/^(sh|bash|zsh|dash|ksh)$/.test(prog)) {
    for (let i = 1; i < argv.length; i++) {
      const w = argv[i];
      if (/^-[a-z]*c[a-z]*$/.test(w)) return inline("Shell code", i + 1, argv[i + 1] ?? "");
      if (!w.startsWith("-")) return script("Shell script", i);
    }
    return unknownCommand(argv);
  }
  if (prog === "cmd") {
    const at = argv.findIndex((w, i) => i > 0 && /^\/[ck]$/i.test(w));
    if (at < 0) return unknownCommand(argv);
    const rest = argv.slice(at + 1);
    if (rest.length > 0 && /\.(bat|cmd)$/i.test(rest[0]) && !rest.some((w) => SHELL_OPERATORS.test(w))) {
      return script("Batch script", at + 1);
    }
    return inline("cmd command line", at + 1, rest.join(" "));
  }
  if (prog === "npx" || prog === "pnpx" || prog === "bunx") {
    const at = firstPlain(argv, 1, NPX_VALUE);
    return at < 0 ? unknownCommand(argv) : script("npx package", at);
  }
  if (prog === "npm" || prog === "pnpm" || prog === "yarn" || prog === "bun") {
    if ((argv[1] === "run" || argv[1] === "run-script") && argv.length > 2) return script(`${prog} script`, 2);
    if (["start", "test", "stop", "restart"].includes(argv[1] ?? "")) return script(`${prog} script`, 1);
    return unknownCommand(argv);
  }
  return unknownCommand(argv);
}

/** A card's command, read: a list as {@link readArgv}; a shell line the
 *  same way when it holds no shell operators (it then runs as those words),
 *  else as a shell command line, which is inline code. */
export function readCommand(card: ipc.PromptCommandDto): ReadableCommand {
  if (card.argv) return readArgv(card.argv);
  const line = card.shell ?? "";
  if (!line) return { kind: null, main: null, args: [], boilerplate: [], inline: null };
  if (SHELL_OPERATORS.test(line)) {
    return { kind: "Shell command line", main: null, args: [], boilerplate: [], inline: line };
  }
  return readArgv(line.split(/\s+/).filter(Boolean));
}

/** One word as a command line shows it: quoted when it holds whitespace or
 *  a quote, so the words cannot be miscounted. */
function shownWord(w: string): string {
  return w === "" || /[\s"'\\]/.test(w) ? JSON.stringify(w) : w;
}

/** A card's command as one exact line (an argv joined with its words
 *  quoted where needed; a shell line as written). */
export function exactLine(card: ipc.PromptCommandDto): string {
  if (card.argv) return card.argv.map(shownWord).join(" ");
  return card.shell ?? "";
}

// --- what is worth a second look ------------------------------------------

/** A download piped straight into an interpreter, or fetched and run. */
const PIPE_TO_INTERPRETER = [
  /\b(curl|wget|iwr|irm|invoke-webrequest|invoke-restmethod)\b[^|\n]*\|\s*(sudo\s+)?(sh|bash|zsh|dash|python[0-9.]*|node|pwsh|powershell|iex|invoke-expression|cmd|perl|ruby)\b/i,
  /\b(iex|invoke-expression)\b\s*\(*\s*(irm|iwr|invoke-restmethod|invoke-webrequest|new-object)\b/i,
  /\b(sh|bash|zsh)\s+<\(\s*(curl|wget)\b/i,
];

function isAbsolutePath(p: string): boolean {
  return /^([a-zA-Z]:[\\/]|[\\/])/.test(p);
}

/** `p` with `/` separators, `.` and `..` resolved as far as they go (a
 *  leading `..` stays). Lowercased when it is a Windows path. */
function normalPath(p: string): string {
  const windows = /^[a-zA-Z]:/.test(p) || p.includes("\\");
  const parts: string[] = [];
  const text = p.replace(/\\/g, "/");
  const lead = text.startsWith("/") ? "/" : "";
  for (const part of text.split("/")) {
    if (part === "" || part === ".") continue;
    if (part === ".." && parts.length > 0 && parts[parts.length - 1] !== "..") parts.pop();
    else parts.push(part);
  }
  const out = lead + parts.join("/");
  return windows ? out.toLowerCase() : out;
}

function joinPath(base: string, rel: string): string {
  if (!base) return rel;
  if (isAbsolutePath(rel)) return rel;
  return `${base.replace(/[\\/]+$/, "")}/${rel}`;
}

/** Whether `path` (a script or program the command names) lies outside
 *  `root`. A bare name (found on PATH) is not judged. With no root, only a
 *  path that climbs out with `..` or is absolute counts. */
export function outsideRoot(path: string, root: string, workingDir?: string): boolean {
  const named = path.replace(/^["']|["']$/g, "");
  if (!/[\\/]/.test(named) && !named.startsWith("..")) return false;
  const full = isAbsolutePath(named) ? named : joinPath(joinPath(root, workingDir ?? ""), named);
  const n = normalPath(full);
  if (!root) return isAbsolutePath(named) || n.startsWith("..");
  const r = normalPath(root);
  return !(n === r || n.startsWith(`${r}/`));
}

/**
 * Short reasons a card deserves a second look, in a warning tone: code
 * written inline instead of a script file, a download piped into an
 * interpreter, a program or script outside the project, and values that
 * look like credentials written inline. The usual script boilerplate
 * (PowerShell's `-ExecutionPolicy Bypass`, say) is not one of them.
 */
export function commandFlags(card: ipc.PromptCommandDto, root: string): string[] {
  const flags: string[] = [];
  const read = readCommand(card);
  const whole = card.argv ? card.argv.join(" ") : (card.shell ?? "");
  if (PIPE_TO_INTERPRETER.some((re) => re.test(whole))) {
    flags.push("Downloads something and runs it straight away");
  }
  if (read.inline !== null) {
    flags.push(
      card.argv
        ? `Runs code written into the command (${read.kind}) instead of a script file`
        : "Runs a shell command line (with shell operators) instead of a script file",
    );
  }
  // Only the file's own commands: a stack's paths are read against the
  // folder its runner serves, which this prompt does not resolve.
  const rootForPaths = card.group ? "" : root;
  const program = card.argv?.[0] ?? (read.boilerplate[0] ?? read.main ?? "");
  const named = new Set<string>();
  if (program) named.add(program);
  if (read.main && read.kind) named.add(read.main);
  for (const p of named) {
    if (outsideRoot(p, rootForPaths, card.group ? undefined : card.workingDir)) {
      flags.push(`Runs ${p === program ? "a program" : "a file"} outside the project: ${p}`);
    }
  }
  if (card.credential) flags.push(`The command line holds what looks like ${card.credential} written inline`);
  for (const e of card.env ?? []) {
    if (e.credential) flags.push(`${e.name} looks like ${e.credential} written inline`);
  }
  return flags;
}

// --- what changed ---------------------------------------------------------

export interface CommandChange {
  before: ipc.PromptCommandDto;
  after: ipc.PromptCommandDto;
  /** What differs, one short line each. */
  what: string[];
}

export interface CommandDiff {
  added: ipc.PromptCommandDto[];
  removed: ipc.PromptCommandDto[];
  changed: CommandChange[];
  unchanged: ipc.PromptCommandDto[];
}

/** A card's timing for comparing versions: a command that only waits to
 *  start again because it was running is, in the definition, a click one. */
function runsInFile(card: ipc.PromptCommandDto): ipc.RunWhen {
  return card.runs === "wasRunning" ? "click" : card.runs;
}

function envMap(card: ipc.PromptCommandDto): Map<string, string> {
  return new Map((card.env ?? []).map((e) => [e.name, e.value]));
}

/** What differs between two versions of one card. */
function cardChanges(a: ipc.PromptCommandDto, b: ipc.PromptCommandDto): string[] {
  const what: string[] = [];
  const la = exactLine(a);
  const lb = exactLine(b);
  if (la !== lb || Boolean(a.argv) !== Boolean(b.argv)) what.push(`command: ${la} → ${lb}`);
  const ra = runsInFile(a);
  const rb = runsInFile(b);
  if (ra !== rb) {
    if (rb === "auto") what.push("now runs automatically at every launch");
    else if (ra === "auto") what.push("no longer runs automatically");
    else what.push(`now ${runsWords(rb)}`);
  }
  if ((a.workingDir ?? "") !== (b.workingDir ?? "")) {
    what.push(`working folder: ${a.workingDir || "(the project folder)"} → ${b.workingDir || "(the project folder)"}`);
  }
  const ea = envMap(a);
  const eb = envMap(b);
  for (const [k, v] of eb) {
    if (!ea.has(k)) what.push(`environment: ${k} added`);
    else if (ea.get(k) !== v) what.push(`environment: ${k} changed`);
  }
  for (const k of ea.keys()) if (!eb.has(k)) what.push(`environment: ${k} removed`);
  if ((a.description ?? "") !== (b.description ?? "")) what.push("the author's description changed");
  if (JSON.stringify(a.details ?? []) !== JSON.stringify(b.details ?? [])) {
    const da = new Set(a.details ?? []);
    const db = new Set(b.details ?? []);
    for (const d of db) if (!da.has(d)) what.push(`added: ${d}`);
    for (const d of da) if (!db.has(d)) what.push(`removed: ${d}`);
  }
  if (Boolean(a.source) !== Boolean(b.source)) what.push(b.source ? "is now a source" : "is no longer a source");
  if ((a.hold ?? "") !== (b.hold ?? "")) what.push(`how it is held: ${a.hold || "(not held)"} → ${b.hold || "(not held)"}`);
  return what;
}

/** A stack runner as one line: what it serves and what its definition is. */
function runnerLine(s: ipc.StackRunnerDto): string {
  if (s.state === "loaded") return `${s.name} runs the stack definition in ${s.file ?? s.folder}`;
  if (s.state === "none") return `${s.name} serves ${s.folder}, which defines no stack`;
  return `${s.name} serves ${s.folder}, whose stack definition does not load`;
}

/** What changed in the stack runners since `before`, by name, one line
 *  each. */
export function diffStacks(before: ipc.StackRunnerDto[], after: ipc.StackRunnerDto[]): string[] {
  const lines: string[] = [];
  const old = new Map(before.map((s) => [s.name, s]));
  const now = new Set(after.map((s) => s.name));
  for (const s of after) {
    const was = old.get(s.name);
    if (!was) {
      lines.push(`added stack runner: ${runnerLine(s)}`);
      continue;
    }
    const what: string[] = [];
    if (was.folder !== s.folder) what.push(`serves ${was.folder} → ${s.folder}`);
    if ((was.file ?? "") !== (s.file ?? "")) what.push(`definition file: ${was.file || "(none)"} → ${s.file || "(none)"}`);
    if (was.state !== s.state) what.push(`its definition: ${was.state} → ${s.state}`);
    for (const w of what) lines.push(`changed stack runner ${s.name}: ${w}`);
  }
  for (const s of before) if (!now.has(s.name)) lines.push(`removed stack runner: ${runnerLine(s)}`);
  return lines;
}

/** What changed in the listed files since `before`, by group: files added
 *  to or dropped from a group, a group gained or lost, and a group moving
 *  into or out of the trust. A file's content changes are listed by the
 *  group's own rows, not here. */
export function diffListedFiles(
  before: { what: string; partOfTrust: boolean; files: string[] }[],
  after: ipc.FilesSummaryDto[],
): string[] {
  const lines: string[] = [];
  const old = new Map(before.map((f) => [f.what, f]));
  const now = new Set(after.map((f) => f.what));
  for (const f of after) {
    const was = old.get(f.what);
    const files = f.files ?? [];
    if (!was) {
      lines.push(`added ${f.what}: ${files.join(", ") || count(f.total, "file")}`);
      continue;
    }
    if (was.partOfTrust !== f.partOfTrust) {
      lines.push(`changed ${f.what}: ${f.partOfTrust ? "now part of the trust" : "no longer part of the trust"}`);
    }
    const a = new Set(was.files);
    const b = new Set(files);
    for (const x of files) if (!a.has(x)) lines.push(`added to ${f.what}: ${x}`);
    for (const x of was.files) if (!b.has(x)) lines.push(`removed from ${f.what}: ${x}`);
  }
  for (const f of before) if (!now.has(f.what)) lines.push(`removed ${f.what}: ${f.files.join(", ") || "(no files)"}`);
  return lines;
}

/** The cards added, removed and changed since `before`, by key; the rest
 *  unchanged. */
export function diffCommands(before: ipc.PromptCommandDto[], after: ipc.PromptCommandDto[]): CommandDiff {
  const old = new Map(before.map((c) => [c.key, c]));
  const now = new Set(after.map((c) => c.key));
  const out: CommandDiff = { added: [], removed: [], changed: [], unchanged: [] };
  for (const card of after) {
    const prev = old.get(card.key);
    if (!prev) {
      out.added.push(card);
      continue;
    }
    const what = cardChanges(prev, card);
    if (what.length > 0) out.changed.push({ before: prev, after: card, what });
    else out.unchanged.push(card);
  }
  for (const card of before) if (!now.has(card.key)) out.removed.push(card);
  return out;
}

// --- the summary line -----------------------------------------------------

function count(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`;
}

function runsWords(runs: ipc.RunWhen): string {
  switch (runs) {
    case "auto":
      return "runs automatically at every launch";
    case "wasRunning":
      return "was running; starts again when trusted";
    case "unattended":
      return "the stack runner runs it on its own";
    case "click":
      return "starts when you click";
    case "setting":
      return "shapes what the stack runs";
  }
}

function capitalize(text: string): string {
  return text ? text[0].toUpperCase() + text.slice(1) : text;
}

/** The sections of a file prompt a summary row leads to. */
export type FileSection = "auto" | "click" | "sources" | "files";

/** How much a summary row matters: what runs without asking, what runs on
 *  a click, what is connected or watched. */
export type SummaryTier = "unasked" | "click" | "connected";

/** One row of a file prompt's summary: a count and what it counts. */
export interface SummaryRow {
  tier: SummaryTier;
  text: string;
  /** The section below that lists them. */
  section: FileSection;
}

/** The headings of the summary's tiers, in the order they are drawn. */
export const SUMMARY_TIERS: [SummaryTier, string][] = [
  ["unasked", "Runs without asking"],
  ["click", "Runs when you click"],
  ["connected", "Connected and watched"],
];

/** A file prompt's summary: one row per kind of thing it runs, count
 *  first, most consequential first; kinds it has none of are left out. */
export function fileSummary(data: ipc.TrustPromptData): SummaryRow[] {
  const cmds = data.commands;
  const auto = cmds.filter((c) => !c.source && !c.group && (c.runs === "auto" || c.runs === "wasRunning")).length;
  const unattended = cmds.filter((c) => c.runs === "unattended").length;
  const buttons = cmds.filter((c) => c.group && c.runs === "click").length;
  const others = cmds.filter((c) => !c.source && !c.group && c.runs === "click").length;
  const sources = cmds.filter((c) => c.source).length;
  const watched = (data.files ?? []).filter((f) => f.partOfTrust).reduce((n, f) => n + f.total, 0);
  const rows: SummaryRow[] = [];
  if (auto) rows.push({ tier: "unasked", text: `${count(auto, "command")} at every launch`, section: "auto" });
  if (unattended) rows.push({ tier: "unasked", text: `${count(unattended, "stack check")} on ${unattended === 1 ? "its" : "their"} own`, section: "auto" });
  if (buttons) rows.push({ tier: "click", text: count(buttons, "stack button"), section: "click" });
  if (others) rows.push({ tier: "click", text: count(others, "command"), section: "click" });
  if (sources) rows.push({ tier: "connected", text: count(sources, "source"), section: "sources" });
  if (watched) rows.push({ tier: "connected", text: `${count(watched, "file")} watched for changes`, section: "files" });
  return rows;
}

/** The names of a source's views as the app shows them. */
function viewName(view: string): string {
  return isRailView(view) ? VIEW_LABELS[view] : view;
}

function joinNames(names: string[]): string {
  if (names.length <= 1) return names.join("");
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

/** Every action a source offers: its views' header actions and the
 *  actions it offers on other sources' rows. */
function sourceActions(trust: ipc.SourceTrustDto): { label: string; mutates: boolean }[] {
  return [
    ...(trust.actions ?? []).map((a) => ({ label: a.label, mutates: a.mutates })),
    ...(trust.itemActions ?? []).map((a) => ({ label: a.label, mutates: a.mutates })),
  ];
}

/** How a source is held, in a few words for the summary. */
function holdPhrase(source: ipc.SourceDto, trust: ipc.SourceTrustDto): string {
  const h = trust.hold;
  if (!h) return source.origin.kind === "attached" ? "runs outside the app (attached)" : "";
  if (h.kind === "node") return "runs a Node script limited to its folder";
  if (h.kind === "runner") return "is the app's stack runner";
  return h.folder ? `is trusted by the folder ${h.folder}` : "is trusted by its whole folder";
}

/** A source prompt in one line: what it shows, where its links go, what
 *  it can do, and how it is held. */
export function sourceSummary(source: ipc.SourceDto, trust: ipc.SourceTrustDto): string {
  const parts: string[] = [];
  parts.push(trust.views.length ? `shows ${joinNames(trust.views.map(viewName))}` : "shows no views");
  const hosts = new Set(trust.linkHosts.map((h) => h.replace(/:[^:]*$/, "").toLowerCase()));
  if (hosts.size) parts.push(`can open links on ${count(hosts.size, "site")}`);
  const actions = sourceActions(trust);
  if (actions.length) {
    const mutating = actions.filter((a) => a.mutates).length;
    parts.push(
      `can run ${count(actions.length, "action")}${mutating ? ` (${mutating} ${mutating === 1 ? "changes" : "change"} things)` : ""}`,
    );
  }
  const hold = holdPhrase(source, trust);
  if (hold) parts.push(hold);
  return capitalize(parts.join(" · "));
}

/** What a source's hold means for the machine, in plain sentences: what it
 *  can read, write and start, and why it is held that way. */
export function holdSentences(source: ipc.SourceDto, trust: ipc.SourceTrustDto): string[] {
  const h = trust.hold;
  if (!h) {
    return source.origin.kind === "attached"
      ? [
          "It runs outside the app, at the address it was attached with. The app only reads what it serves and runs the actions you click; what the program itself does on your machine is not something this trust covers.",
        ]
      : [];
  }
  if (h.kind === "node") {
    const out = [`It can read only ${joinNames(h.reads)}.`];
    out.push(h.writes.length ? `It can write only in ${joinNames(h.writes)}.` : "It cannot write files.");
    out.push("It cannot start programs or load native add-ons.");
    if (h.workers) out.push("It can start worker threads; each loads only the files listed below.");
    out.push(
      `Why: Node${h.nodeVersion ? ` ${h.nodeVersion}` : ""} enforces these limits while it runs, and every module it loads is checked against the files listed below, so a file that is not listed, or changed since, is refused.`,
    );
    return out;
  }
  if (h.kind === "runner") {
    return [
      "It is the app's stack runner. What it runs on its own is covered by its stack definition's trust, which asks separately when the definition changes.",
    ];
  }
  const where = h.folder ? `the folder ${h.folder}` : `its whole folder, ${h.wholeFolder}`;
  const out = [
    `It can do anything you can on this machine: ${plainWhy(h.why)}.`,
    `So it is trusted by every file in ${where}: a change to any of them asks again.`,
  ];
  const skipped = h.skippedBuildOutput ?? [];
  if (skipped.length) {
    out.push(
      `Build output left out of the trust: ${joinNames(skipped)}. It is rebuilt from the files that are covered, so a build does not ask again; a program built there runs as you.`,
    );
  }
  if (h.needs.includes("child_process")) {
    out.push("It can start programs. Programs it starts from outside that folder are not covered by this trust.");
  } else {
    out.push("Programs it starts from outside that folder are not covered by this trust.");
  }
  return out;
}

/** Why a source is trusted by its folder, in plain words (the exact
 *  reason is in the details). */
function plainWhy(why: string | undefined): string {
  const w = why ?? "";
  if (w.startsWith("its program is not Node")) return "it is not a Node program, and only Node can be held to its own files";
  if (w.startsWith("it declares child_process")) return "it starts other programs, and what they do cannot be limited";
  if (w.startsWith("it declares addons")) return "it loads native add-ons, and what they do cannot be limited";
  if (w.startsWith("its command line goes through the shell")) return "its command line runs through the shell";
  if (w.startsWith("the Node at")) return "this machine's Node cannot enforce limits (Node 22.15 or later can)";
  return "the app cannot hold it to its files with Node";
}

/** An example key for an issue-key pattern when the pattern is one of the
 *  plain shapes (`[A-Z]+-\d+`), else null. */
export function exampleKey(pattern: string): string | null {
  let t = pattern.replace(/^\^|\$$/g, "").replace(/\\b/g, "");
  t = t.replace(/\[A-Z\](\[A-Z0-9\])?[+*]|\[A-Z\]\{\d+,?\d*\}|\[A-Z0-9\][+*]/g, "ABC");
  t = t.replace(/\\d[+*]|\\d\{\d+,?\d*\}|\[0-9\][+*]/g, "123");
  t = t.replace(/\\-/g, "-");
  return /[\\[\](){}+*?|^$.]/.test(t) || t === "" ? null : t;
}

/** What changed in a source since it was last trusted, one line each, and
 *  how many of its declared items did not change. */
export function diffSource(
  before: ipc.SourceContentDto,
  trust: ipc.SourceTrustDto,
): { lines: string[]; unchanged: string[] } {
  const lines: string[] = [];
  const unchanged: string[] = [];
  const list = (what: string, a: string[], b: string[], show: (x: string) => string = (x) => x): void => {
    const sa = new Set(a);
    const sb = new Set(b);
    for (const x of b) (sa.has(x) ? unchanged : lines).push(sa.has(x) ? `${what}: ${show(x)}` : `added ${what}: ${show(x)}`);
    for (const x of a) if (!sb.has(x)) lines.push(`removed ${what}: ${show(x)}`);
  };
  if (before.label !== trust.label) lines.push(`changed name: ${before.label} → ${trust.label}`);
  list("view", before.views, trust.views, viewName);
  list("link site", before.linkHosts, trust.linkHosts, linkHostText);
  list("folder", before.roots, trust.roots);
  const acts = (xs: { id: string; label: string; mutates: boolean; confirm?: string | null }[] | undefined) =>
    new Map((xs ?? []).map((a) => [a.id, a]));
  for (const [kind, a, b] of [
    ["action", acts(before.actions), acts(trust.actions)],
    ["action on other sources' rows", acts(before.itemActions), acts(trust.itemActions)],
  ] as const) {
    for (const [id, now] of b) {
      const was = a.get(id);
      if (!was) lines.push(`added ${kind}: ${now.label}${now.mutates ? " (changes things)" : ""}`);
      else if (was.label !== now.label || was.mutates !== now.mutates || (was.confirm ?? null) !== (now.confirm ?? null)) {
        const notes: string[] = [];
        if (was.label !== now.label) notes.push(`${was.label} → ${now.label}`);
        if (was.mutates !== now.mutates) notes.push(now.mutates ? "now changes things" : "no longer changes things");
        if ((was.confirm ?? null) !== (now.confirm ?? null)) notes.push("its confirm text changed");
        lines.push(`changed ${kind}: ${now.label} (${notes.join("; ")})`);
      } else unchanged.push(`${kind}: ${now.label}`);
    }
    for (const [id, was] of a) if (!b.has(id)) lines.push(`removed ${kind}: ${was.label}`);
  }
  if (Boolean(before.ownerUpdates) !== Boolean(trust.ownerUpdates)) {
    lines.push(trust.ownerUpdates ? "it is now sent the rows of other sources' items it adds to" : "it is no longer sent other sources' rows");
  }
  const ka = before.issueKeys ?? null;
  const kb = trust.issueKeys ?? null;
  if (!ka && kb) lines.push(`added issue keys: ${kb.pattern} → ${kb.host}`);
  else if (ka && !kb) lines.push("removed issue keys");
  else if (ka && kb && (ka.host !== kb.host || ka.pattern !== kb.pattern || ka.url !== kb.url)) {
    lines.push(`changed issue keys: ${ka.pattern} → ${ka.host} became ${kb.pattern} → ${kb.host}`);
  }
  const ha = before.hold ?? null;
  const hb = trust.hold?.tag ?? null;
  if (ha !== hb) lines.push(`changed how it is held: ${ha ?? "(not recorded)"} → ${hb ?? "(not held)"}`);
  return { lines, unchanged };
}

// --- drawing --------------------------------------------------------------

/** One line of text: shown up to `cap` characters, the rest behind a
 *  toggle that says how much is hidden. Nothing is ever dropped silently. */
export function approvalLine(line: string, ctx: RenderContext, css = ""): HTMLElement {
  const row = document.createElement("div");
  row.className = "chappa-trust-line";
  if (css) row.style.cssText = css;
  const chars = [...visibleText(line)];
  if (chars.length <= ctx.cap) {
    row.textContent = chars.join("");
    return row;
  }
  const head = document.createElement("span");
  head.textContent = chars.slice(0, ctx.cap).join("");
  const more = document.createElement("button");
  more.type = "button";
  more.className = "chappa-trust-more";
  more.style.cssText = SECURE_DIALOG.more;
  more.textContent = `…(${chars.length - ctx.cap} more characters)`;
  // Enter unfolds, like Space or a click, instead of answering the dialog.
  more.dataset.enterClicks = "true";
  more.addEventListener("click", () => {
    head.textContent = chars.join("");
    // Focus stays in the list rather than falling to the page.
    const list = row.closest<HTMLElement>(".chappa-trust-list");
    more.remove();
    list?.focus();
    ctx.onExpand();
  });
  row.append(head, more);
  return row;
}

function el(tag: string, cls: string, css: string, text?: string): HTMLElement {
  const e = document.createElement(tag);
  e.className = cls;
  e.style.cssText = css;
  if (text !== undefined) e.textContent = visibleText(text);
  return e;
}

/** A path or word that may be long: the text with a break opportunity
 *  after every separator, so it wraps at `/` and `\` rather than mid-name. */
function pathSpan(text: string, cls: string, css: string): HTMLElement {
  const span = el("span", cls, css);
  const parts = visibleText(text).split(/(?<=[\\/])/);
  parts.forEach((part, i) => {
    span.appendChild(document.createTextNode(part));
    if (i < parts.length - 1) span.appendChild(document.createElement("wbr"));
  });
  return span;
}

/** A word with its `{placeholder}`s drawn as chips. */
function wordWithChips(word: string): HTMLElement {
  const span = el("span", "chappa-trust-word", "");
  for (const piece of word.split(/(\{[A-Za-z][\w:.-]*\})/)) {
    if (!piece) continue;
    if (/^\{[A-Za-z][\w:.-]*\}$/.test(piece)) {
      span.appendChild(el("span", "chappa-trust-chip", SECURE_TRUST.chip, piece));
    } else {
      span.appendChild(pathSpan(piece, "", ""));
    }
  }
  return span;
}

/** A fold: a toggle naming what it holds, and the content, hidden until
 *  opened. The content is built at once (it is part of what is trusted). */
function fold(label: string, content: HTMLElement[], ctx: RenderContext): HTMLElement {
  const wrap = el("div", "chappa-trust-fold", "");
  const toggle = document.createElement("button");
  toggle.type = "button";
  toggle.className = "chappa-trust-fold-toggle";
  toggle.style.cssText = SECURE_TRUST.foldToggle;
  toggle.dataset.enterClicks = "true";
  toggle.setAttribute("aria-expanded", "false");
  const body = el("div", "chappa-trust-fold-body", SECURE_TRUST.foldBody);
  body.hidden = true;
  body.append(...content);
  let isOpen = false;
  const set = (open: boolean): void => {
    isOpen = open;
    body.hidden = !open;
    toggle.setAttribute("aria-expanded", String(open));
    toggle.textContent = `${open ? "▾" : "▸"} ${visibleText(label)}`;
  };
  set(false);
  toggle.addEventListener("click", () => {
    set(!isOpen);
    ctx.onExpand();
  });
  wrap.append(toggle, body);
  return wrap;
}

/** A heading over a group of cards, with an optional note under it. */
function heading(text: string, note?: string, warn = false): HTMLElement {
  const h = el("div", "chappa-trust-heading", warn ? SECURE_TRUST.headingWarn : SECURE_TRUST.heading, text);
  if (!note) return h;
  const wrap = el("div", "chappa-trust-heading-wrap", "");
  wrap.append(h, el("div", "chappa-trust-note", SECURE_TRUST.note, note));
  return wrap;
}

/** One entry of the list (a card, a section's text): the unit the dialog
 *  counts and separates. */
function entry(warn = false): HTMLElement {
  const e = el("div", "chappa-trust-entry", warn ? SECURE_TRUST.entryWarn : SECURE_TRUST.entry);
  return e;
}

function flagList(flags: string[], ctx: RenderContext): HTMLElement[] {
  return flags.map((f) => approvalLine(`⚠ ${f}`, ctx, SECURE_TRUST.flag));
}

/** One command as a card: name (and group), the author's description
 *  labelled as theirs, the command read (script first, boilerplate muted,
 *  placeholders as chips), flags, details, then the working folder and
 *  environment folded, and the exact command folded. */
export function commandCard(card: ipc.PromptCommandDto, root: string, ctx: RenderContext): HTMLElement {
  const flags = commandFlags(card, root);
  const box = entry(flags.length > 0);
  box.classList.add("chappa-trust-card");
  box.dataset.key = card.key;
  const title = el("div", "chappa-trust-title", SECURE_TRUST.title);
  title.appendChild(el("span", "chappa-trust-name", SECURE_TRUST.name, card.name));
  if (card.group) title.appendChild(el("span", "chappa-trust-group", SECURE_TRUST.muted, ` · ${card.group}`));
  box.appendChild(title);
  if (card.description) {
    box.appendChild(approvalLine(`The author describes it as: “${card.description}”`, ctx, SECURE_TRUST.description));
  }
  const read = readCommand(card);
  if (read.inline !== null) {
    box.appendChild(el("div", "chappa-trust-kind", SECURE_TRUST.muted, read.kind ?? "Command"));
    box.appendChild(approvalLine(read.inline, ctx, SECURE_TRUST.code));
    if (read.boilerplate.length) {
      box.appendChild(approvalLine(read.boilerplate.join(" "), ctx, SECURE_TRUST.boilerplate));
    }
  } else if (read.main !== null) {
    const line = el("div", "chappa-trust-command", SECURE_TRUST.command);
    if (read.kind) line.appendChild(el("span", "chappa-trust-kind", SECURE_TRUST.kind, `${read.kind} `));
    line.appendChild(pathSpan(read.main, "chappa-trust-main", SECURE_TRUST.main));
    if (read.args.length) {
      line.appendChild(el("span", "chappa-trust-sep", SECURE_TRUST.muted, read.kind ? " · " : " "));
      read.args.forEach((a, i) => {
        if (i > 0) line.appendChild(document.createTextNode(" "));
        line.appendChild(wordWithChips(a));
      });
    }
    box.appendChild(line);
    if (read.boilerplate.length) {
      box.appendChild(approvalLine(read.boilerplate.join(" "), ctx, SECURE_TRUST.boilerplate));
    }
  }
  box.append(...flagList(flags, ctx));
  for (const d of card.details ?? []) box.appendChild(approvalLine(d, ctx, SECURE_TRUST.detail));
  if (card.hold) box.appendChild(approvalLine(`How it is held: ${card.hold}`, ctx, SECURE_TRUST.detail));
  const env = card.env ?? [];
  if (card.workingDir || env.length) {
    const rows: HTMLElement[] = [];
    if (card.workingDir) rows.push(approvalLine(`runs in ${card.workingDir}`, ctx, SECURE_TRUST.code));
    for (const e of env) rows.push(approvalLine(`${e.name}=${e.value}`, ctx, SECURE_TRUST.code));
    const what = [card.workingDir ? "working folder" : "", env.length ? count(env.length, "variable") : ""]
      .filter(Boolean)
      .join(" and ");
    box.appendChild(fold(`Its ${what}`, rows, ctx));
  }
  if (card.argv || card.shell) {
    box.appendChild(fold("Exact command", [approvalLine(exactLine(card), ctx, SECURE_TRUST.code)], ctx));
  }
  return box;
}

/** A group of files: changed ones first, then the covered list folded. */
function filesEntry(f: ipc.FilesSummaryDto, ctx: RenderContext): HTMLElement {
  const box = entry(Boolean(f.refusal));
  const title = f.partOfTrust
    ? `${f.what} — checked for changes (${count(f.total, "file")}; a change asks again)`
    : `${f.what} — not part of the trust; a confirm says when one changed (${count(f.total, "file")})`;
  box.appendChild(el("div", "chappa-trust-title", SECURE_TRUST.title, title));
  for (const c of f.changes ?? []) {
    box.appendChild(approvalLine(c.text, ctx, SECURE_TRUST.changed));
    for (const l of c.files ?? []) box.appendChild(approvalLine(`  ${l}`, ctx, SECURE_TRUST.changed));
  }
  const rows = [...(f.files ?? []), ...(f.packages ?? [])].map((l) => approvalLine(l, ctx, SECURE_TRUST.code));
  if (rows.length) box.appendChild(fold(`The ${count(rows.length, "entry", "entries")}`, rows, ctx));
  if (f.refusal) box.appendChild(approvalLine(`⚠ It cannot be trusted: ${f.refusal}`, ctx, SECURE_TRUST.flag));
  return box;
}

/** One line of a file's diff: `+`/`-`/space, its line number, the text.
 *  Drawn like every other line here (as text, control and invisible
 *  characters shown as glyphs, long lines wrapped or folded). */
function diffLine(l: ipc.DiffLineDto, width: number, ctx: RenderContext): HTMLElement {
  const sign = l.kind === "added" ? "+" : l.kind === "removed" ? "-" : " ";
  const num = String((l.kind === "removed" ? l.old : l.new) ?? "").padStart(width);
  const cut = l.cut ? ` …(${l.cut} more characters not shown)` : "";
  const css = l.kind === "added" ? SECURE_TRUST.added : l.kind === "removed" ? SECURE_TRUST.removed : SECURE_TRUST.code;
  const row = approvalLine(`${sign} ${num} │ ${l.text}${cut}`, ctx, css);
  row.classList.add("chappa-trust-diff-line");
  return row;
}

/** A changed file's line changes, folded behind "Show changes" (the row
 *  above already says what changed). Without lines to show, only why. */
function diffEntry(diff: ipc.FileDiffDto, ctx: RenderContext): HTMLElement[] {
  const notes = (diff.notes ?? []).map((n) => approvalLine(n, ctx, SECURE_TRUST.note));
  const hunks = diff.hunks ?? [];
  if (!hunks.length) return notes;
  let top = 0;
  for (const h of hunks) for (const l of h.lines) top = Math.max(top, l.old ?? 0, l.new ?? 0);
  const width = String(top).length;
  const rows: HTMLElement[] = [...notes];
  hunks.forEach((h, i) => {
    if (i > 0) rows.push(approvalLine("⋯", ctx, SECURE_TRUST.note));
    for (const l of h.lines) rows.push(diffLine(l, width, ctx));
  });
  return [fold(diff.addedOnly ? "Show changes (added lines only)" : "Show changes", rows, ctx)];
}

/** The section of what changed since the last trust: the file's own line
 *  changes first (`fileText`), then each item that changed. */
function changesSection(
  previous: ipc.PreviousDto<unknown> | undefined,
  lines: { text: string; tone: "added" | "removed" | "changed" }[],
  unchanged: string[],
  files: ipc.FilesSummaryDto[],
  ctx: RenderContext,
  fileText?: { file: string; diff: ipc.FileDiffDto },
): HTMLElement[] {
  const fileChanges = files.filter((f) => (f.changes ?? []).length > 0);
  if ((!previous || previous.state === "first") && fileChanges.length === 0 && !fileText) return [];
  const out: HTMLElement[] = [heading("What changed since you last trusted it")];
  const box = entry();
  box.classList.add("chappa-trust-changes");
  if (previous?.state === "unrecorded") {
    box.appendChild(
      approvalLine(
        "The previous version was not recorded, so every item below is listed in full.",
        ctx,
        SECURE_TRUST.note,
      ),
    );
  }
  if (fileText) {
    const shown = (fileText.diff.hunks ?? []).length > 0;
    box.appendChild(
      approvalLine(shown ? `${fileText.file}: its text changed` : fileText.file, ctx, SECURE_TRUST.changed),
    );
    box.append(...diffEntry(fileText.diff, ctx));
  }
  for (const l of lines) {
    const css = l.tone === "added" ? SECURE_TRUST.added : l.tone === "removed" ? SECURE_TRUST.removed : SECURE_TRUST.changed;
    box.appendChild(approvalLine(l.text, ctx, css));
  }
  for (const f of fileChanges) {
    for (const c of f.changes ?? []) {
      box.appendChild(approvalLine(`${f.what}: ${c.text}`, ctx, SECURE_TRUST.changed));
      for (const l of c.files ?? []) box.appendChild(approvalLine(`  ${l}`, ctx, SECURE_TRUST.changed));
      if (c.diff) box.append(...diffEntry(c.diff, ctx));
    }
  }
  if (previous?.state === "recorded" && lines.length === 0 && fileChanges.length === 0) {
    const text = (fileText?.diff.hunks ?? []).length
      ? "No command, stack, source or file listed below changed; the change is in the lines above."
      : "Nothing listed here changed; what changed is outside these items.";
    box.appendChild(approvalLine(text, ctx, SECURE_TRUST.note));
  }
  if (unchanged.length) {
    box.appendChild(
      fold(`Unchanged (${unchanged.length})`, unchanged.map((u) => approvalLine(u, ctx, SECURE_TRUST.code)), ctx),
    );
  }
  out.push(box);
  return out;
}

function oneLiner(card: ipc.PromptCommandDto): string {
  const line = exactLine(card);
  const label = card.group ? `${card.group} · ${card.name}` : card.name;
  return line ? `${label}: ${line}` : label;
}

function toneOf(text: string): "added" | "removed" | "changed" {
  return text.startsWith("added") ? "added" : text.startsWith("removed") ? "removed" : "changed";
}

/** What changed in a file prompt since the recorded previous content: the
 *  commands (with the stacks' cards and the sources), the stack runners and
 *  the listed files, one line each; the unchanged cards; and the keys of
 *  the cards that are new or changed. */
export function fileChangeLines(data: ipc.TrustPromptData): {
  lines: { text: string; tone: "added" | "removed" | "changed" }[];
  unchanged: string[];
  fresh: Set<string>;
} {
  if (data.previous.state !== "recorded") return { lines: [], unchanged: [], fresh: new Set() };
  const before = data.previous.content;
  const d = diffCommands(before.commands, data.commands);
  const lines: { text: string; tone: "added" | "removed" | "changed" }[] = [];
  for (const c of d.added) lines.push({ text: `added ${oneLiner(c)}`, tone: "added" });
  for (const c of d.removed) lines.push({ text: `removed ${oneLiner(c)}`, tone: "removed" });
  for (const c of d.changed) {
    const label = c.after.group ? `${c.after.group} · ${c.after.name}` : c.after.name;
    for (const w of c.what) lines.push({ text: `changed ${label}: ${w}`, tone: "changed" });
  }
  // A record kept before runners and files were kept says nothing about
  // them: compared, every one would read as added.
  if (before.stacks) {
    for (const text of diffStacks(before.stacks, data.stacks ?? [])) lines.push({ text, tone: toneOf(text) });
  }
  if (before.files) {
    for (const text of diffListedFiles(before.files, data.files ?? [])) lines.push({ text, tone: toneOf(text) });
  }
  const fresh = new Set([...d.added.map((c) => c.key), ...d.changed.map((c) => c.after.key)]);
  return { lines, unchanged: d.unchanged.map(oneLiner), fresh };
}

function summaryEntry(text: string): HTMLElement {
  const box = entry();
  box.classList.add("chappa-trust-summary");
  box.appendChild(el("div", "chappa-trust-summary-text", SECURE_TRUST.summary, text));
  return box;
}

/** A file prompt's summary as a short list under its tiers; each row leads
 *  to its section below (`go`). */
function fileSummaryEntry(rows: SummaryRow[], go: (section: FileSection) => void): HTMLElement {
  if (rows.length === 0) return summaryEntry("Nothing here runs without a click.");
  const box = entry();
  box.classList.add("chappa-trust-summary");
  for (const [tier, title] of SUMMARY_TIERS) {
    const mine = rows.filter((r) => r.tier === tier);
    if (mine.length === 0) continue;
    box.appendChild(el("div", "chappa-trust-summary-tier", SECURE_TRUST.summaryTier, title));
    for (const r of mine) {
      const row = document.createElement("button");
      row.type = "button";
      row.className = "chappa-trust-summary-text chappa-trust-summary-row";
      row.style.cssText = SECURE_TRUST.summaryRow;
      row.dataset.section = r.section;
      row.dataset.enterClicks = "true";
      row.textContent = visibleText(r.text);
      row.addEventListener("click", () => go(r.section));
      box.appendChild(row);
    }
  }
  return box;
}

/** Open every fold around `target`, then bring it into view. */
function reveal(target: HTMLElement): void {
  for (let f = target.closest<HTMLElement>(".chappa-trust-fold"); f; f = f.parentElement?.closest<HTMLElement>(".chappa-trust-fold") ?? null) {
    const toggle = Array.from(f.children).find((c) => c.classList.contains("chappa-trust-fold-toggle"));
    if (toggle instanceof HTMLButtonElement && toggle.getAttribute("aria-expanded") === "false") toggle.click();
  }
  target.scrollIntoView?.({ block: "start" });
}

function textEntry(lines: string[], ctx: RenderContext, warn = false, css: string = SECURE_TRUST.detail): HTMLElement {
  const box = entry(warn);
  for (const l of lines) box.appendChild(approvalLine(l, ctx, warn ? SECURE_TRUST.flag : css));
  return box;
}

/**
 * A file prompt. At a first trust, or when the previous version is not on
 * record, everything is listed in full. On a re-trust with something
 * changed it is shorter: what changed first, then the summary, then any
 * command that runs without a click and is new or changed (never folded),
 * then everything else the file runs behind one fold.
 */
function fileModel(data: ipc.TrustPromptData, ctx: RenderContext): HTMLElement[] {
  const out: HTMLElement[] = [];
  const notes = data.notes ?? [];
  for (const n of notes.filter((n) => n.warn)) out.push(textEntry(n.text.split("\n"), ctx, true));
  const changes = fileChangeLines(data);
  const files = data.files ?? [];
  out.push(...changesSection(data.previous, changes.lines, changes.unchanged, files, ctx, data.fileText));
  const changed =
    changes.lines.length > 0 || files.some((f) => (f.changes ?? []).length > 0) || data.fileText !== undefined;
  const short = data.previous.state === "recorded" && changed;

  const cmds = data.commands;
  const runsUnasked = (c: ipc.PromptCommandDto): boolean =>
    !c.source && (c.runs === "auto" || c.runs === "wasRunning" || c.runs === "unattended");
  const upFront = short ? cmds.filter((c) => runsUnasked(c) && changes.fresh.has(c.key)) : [];
  const shownAbove = new Set(upFront.map((c) => c.key));

  const anchors = new Map<FileSection, HTMLElement>();
  const inventory: HTMLElement[] = [];
  if (upFront.length) {
    inventory.push(
      textEntry(["The new and changed commands that run without a click are shown above."], ctx, false, SECURE_TRUST.note),
    );
  }
  const groups: [FileSection | null, string, string | undefined, ipc.PromptCommandDto[], boolean][] = [
    [
      "auto",
      "Runs automatically at every launch",
      "These start without a click once you trust this, and every time after.",
      cmds.filter((c) => runsUnasked(c) && !shownAbove.has(c.key)),
      true,
    ],
    ["click", "Starts when you click", "Stack buttons and the other commands; nothing here runs until you click it.", cmds.filter((c) => !c.source && c.runs === "click"), false],
    ["sources", "Sources it connects", "The app starts these, connects to them and shows what they serve.", cmds.filter((c) => c.source), false],
    [null, "What the stacks bring up", "Settings the stack commands above use.", cmds.filter((c) => !c.source && c.runs === "setting"), false],
  ];
  for (const [section, title, note, list, warn] of groups) {
    if (list.length === 0) continue;
    const h = heading(title, note, warn);
    if (section) anchors.set(section, h);
    inventory.push(h);
    for (const c of list) inventory.push(commandCard(c, data.root, ctx));
  }
  const runners = data.stacks ?? [];
  if (runners.length) {
    inventory.push(heading("Stack definitions", "Each stack runner runs its definition's commands without asking again."));
    inventory.push(
      textEntry(
        runners.map((s) =>
          s.state === "unreadable"
            ? `${s.name} serves ${s.folder}, whose stack definition does not load (${s.error ?? "unknown error"}); nothing in it will run`
            : runnerLine(s),
        ),
        ctx,
      ),
    );
  }
  if (files.length) {
    const h = heading("Files", "Checked files are part of the trust by their contents.");
    anchors.set("files", h);
    inventory.push(h);
    for (const f of files) inventory.push(filesEntry(f, ctx));
  }
  const plain = notes.filter((n) => !n.warn);
  if (plain.length) {
    inventory.push(heading("Also covered"));
    for (const n of plain) inventory.push(textEntry(n.text.split("\n"), ctx));
  }

  let upFrontHeading: HTMLElement | undefined;
  out.push(
    fileSummaryEntry(fileSummary(data), (section) => {
      // A section whose cards were all shown above leads to them instead.
      const target = anchors.get(section) ?? (section === "auto" ? upFrontHeading : undefined);
      if (target) reveal(target);
    }),
  );
  if (upFront.length) {
    upFrontHeading = heading(
      "New or changed, runs without a click",
      "These start without a click once you trust this, and every time after.",
      true,
    );
    out.push(upFrontHeading);
    for (const c of upFront) out.push(commandCard(c, data.root, ctx));
  }
  if (short) {
    const box = entry();
    box.classList.add("chappa-trust-everything");
    box.appendChild(fold("Everything this file runs", inventory, ctx));
    out.push(box);
  } else {
    out.push(...inventory);
  }
  out.push(footer("Trust covers everything above, folded parts included. A change to any of it asks again.", ctx));
  return out;
}

function footer(text: string, ctx: RenderContext): HTMLElement {
  const box = entry();
  box.classList.add("chappa-trust-footer");
  box.appendChild(approvalLine(text, ctx, SECURE_TRUST.note));
  return box;
}

function listEntry(title: string, items: string[], ctx: RenderContext, empty = "(none)"): HTMLElement[] {
  return [heading(title), textEntry(items.length ? items : [empty], ctx)];
}

function sourceModel(source: ipc.SourceDto, trust: ipc.SourceTrustDto, ctx: RenderContext): HTMLElement[] {
  const out: HTMLElement[] = [];
  // Who it is.
  const who = entry();
  who.classList.add("chappa-trust-who");
  who.appendChild(el("div", "chappa-trust-title", SECURE_TRUST.title, `${trust.label} (${trust.id})`));
  who.appendChild(approvalLine(`From: ${originLabel(source)}`, ctx, SECURE_TRUST.detail));
  if (source.version) who.appendChild(approvalLine(`Version ${source.version}`, ctx, SECURE_TRUST.muted));
  out.push(who);
  // A name built from letters of look-alike scripts reads as another name.
  const mixed = mixedScripts(`${trust.label} ${trust.id}`);
  if (mixed.length) {
    out.push(textEntry([`⚠ Its name mixes ${joinNames(mixed)} letters that look alike; it may be posing as another source.`], ctx, true));
  }
  // What changed.
  const previous = trust.previous;
  let lines: { text: string; tone: "added" | "removed" | "changed" }[] = [];
  let unchanged: string[] = [];
  if (previous?.state === "recorded") {
    const d = diffSource(previous.content, trust);
    lines = d.lines.map((text) => ({
      text,
      tone: text.startsWith("added") ? "added" : text.startsWith("removed") ? "removed" : "changed",
    }));
    unchanged = d.unchanged;
  }
  out.push(...changesSection(previous, lines, unchanged, trust.files ?? [], ctx));
  out.push(summaryEntry(sourceSummary(source, trust)));
  // What it can do on the machine.
  const can = holdSentences(source, trust);
  if (can.length) {
    out.push(heading("What it can do on your machine", undefined, trust.hold?.kind === "folder"));
    out.push(textEntry(can, ctx));
  }
  if (trust.hold?.refusal) out.push(textEntry([`It cannot be trusted: ${trust.hold.refusal}.`], ctx, true));
  out.push(...listEntry("What it shows", trust.views.map(viewName), ctx, "(no views)"));
  out.push(...listEntry("Links it may open", trust.linkHosts.map(linkHostText), ctx));
  if (trust.issueKeys) {
    const k = trust.issueKeys;
    const example = exampleKey(k.pattern);
    out.push(
      ...listEntry(
        "Issue keys",
        [
          `In any source's titles, branches and text, keys like ${k.pattern}${example ? ` (for example ${example})` : ""} become links to ${k.host}`,
        ],
        ctx,
      ),
    );
  }
  out.push(...listEntry("Folders it may point agents and terminals at", trust.roots, ctx));
  const actionLines: string[] = [];
  for (const a of trust.actions ?? []) {
    actionLines.push(`${a.label} — on ${viewName(a.view)} · ${actionWords(a.kind, a.mutates, a.confirm ?? null)}`);
  }
  for (const a of trust.itemActions ?? []) {
    const where = a.sources.includes("*") ? "every other source" : a.sources.join(", ");
    actionLines.push(`${a.label} — on ${viewName(a.view)} rows of ${where} · ${actionWords("endpoint", a.mutates, a.confirm)}`);
  }
  if (actionLines.length) out.push(...listEntry("Actions", actionLines, ctx));
  if (trust.ownerUpdates) {
    out.push(...listEntry("Rows it is sent", ["It is sent the rows of other sources' items it adds to, each time one changes."], ctx));
  }
  const files = trust.files ?? [];
  if (files.length) {
    out.push(heading("Files it runs", "Checked files are part of the trust by their contents."));
    for (const f of files) out.push(filesEntry(f, ctx));
  }
  // The exact values, for experts.
  const exact: string[] = [];
  if (trust.hold) exact.push(...trust.hold.exact.split("\n"));
  exact.push(`id: ${trust.id}`);
  exact.push(`views: ${trust.views.join(", ") || "(none)"}`);
  exact.push(`linkHosts: ${trust.linkHosts.join(", ") || "(none)"}`);
  exact.push(`roots: ${trust.roots.join(", ") || "(none)"}`);
  for (const a of trust.actions ?? []) exact.push(`action ${a.id} (${a.kind}) on ${a.view}${a.mutates ? ", mutates" : ""}${a.confirm ? `, confirm: ${a.confirm}` : ""}`);
  for (const a of trust.itemActions ?? []) exact.push(`itemAction ${a.id} on ${a.view} of ${a.sources.join(", ")}${a.mutates ? ", mutates" : ""}${a.confirm ? `, confirm: ${a.confirm}` : ""}`);
  if (trust.issueKeys) exact.push(`issueKeys: ${trust.issueKeys.pattern} → ${trust.issueKeys.url}`);
  if (trust.hold?.needs.length) exact.push(`needs: ${trust.hold.needs.join(", ")}`);
  exact.push(`hash: ${trust.hash}`);
  const details = entry();
  details.appendChild(fold("Exact details", exact.map((l) => approvalLine(l, ctx, SECURE_TRUST.code)), ctx));
  out.push(details);
  out.push(
    footer(`Trust covers exactly this: ${trust.hash.slice(0, 16)}… A change to any of it asks again.`, ctx),
  );
  return out;
}

function actionWords(kind: string, mutates: boolean, confirm: string | null): string {
  if (mutates) return `changes things · asks first${confirm ? `: “${confirm}”` : ""}`;
  switch (kind) {
    case "agent":
      return "starts an agent";
    case "terminal":
      return "opens a terminal";
    case "link":
      return "opens a link";
    case "panel":
      return "opens a page";
    default:
      return "reads only";
  }
}

/** An agent launch: who asks and what runs, the env one exact
 *  `NAME=value` line each, then the prompt line by line. Every line goes
 *  through {@link approvalLine}, so a control, bidi, zero-width or tag
 *  character in any of it shows as a glyph instead of hiding text the agent
 *  would still receive. */
function launchModel(launch: LaunchModel, ctx: RenderContext): HTMLElement[] {
  const out: HTMLElement[] = [];
  const who = entry();
  who.classList.add("chappa-trust-who");
  who.appendChild(el("div", "chappa-trust-title", SECURE_TRUST.title, `${launch.source} wants to launch ${launch.tool}`));
  who.appendChild(approvalLine(`in ${launch.cwd}`, ctx, SECURE_TRUST.detail));
  out.push(who);
  if (launch.env.length) {
    out.push(heading("Environment", "Set for the agent exactly as written."));
    out.push(textEntry(launch.env.map(([k, v]) => `${k}=${v}`), ctx, false, SECURE_TRUST.code));
  }
  out.push(heading("Prompt", "The agent is handed exactly this text."));
  const prompt = entry();
  prompt.classList.add("chappa-launch-prompt");
  // One row per line of the prompt: its own line breaks are layout here,
  // every other control shows as a glyph. An empty line keeps its height.
  for (const line of launch.prompt.split("\n")) {
    prompt.appendChild(approvalLine(line, ctx, line === "" ? `${SECURE_TRUST.code}min-height:1.2em;` : SECURE_TRUST.code));
  }
  out.push(prompt);
  out.push(footer("Launch runs exactly this; a change to any of it asks again.", ctx));
  return out;
}

/** Draw `model` as the dialog's list entries. */
export function renderTrustPrompt(model: TrustModel, ctx: RenderContext): HTMLElement[] {
  switch (model.kind) {
    case "file":
      return fileModel(model.data, ctx);
    case "source":
      return sourceModel(model.source, model.trust, ctx);
    case "launch":
      return launchModel(model.launch, ctx);
  }
}
