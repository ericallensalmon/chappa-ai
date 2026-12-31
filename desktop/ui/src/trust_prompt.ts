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

/** What happened to an item since the last trust. */
export type ChangeAction = "added" | "removed" | "changed";

/**
 * One row under a changed item: a named value (`image` | `node:22`), a
 * value that changed (`step limit` | `45m → 30m`), or a line of its own
 * (`name` empty). `prose` marks a sentence, drawn as text rather than as a
 * value.
 */
export interface ChangeRow {
  name: string;
  value?: string;
  old?: string;
  now?: string;
  /** Muted words after the value (`added`, `removed`). */
  note?: string;
  prose?: boolean;
}

/** One item of the "what changed" list: what happened, the item's path
 *  (outermost first), how it runs, and its rows. */
export interface ChangeItem {
  action: ChangeAction;
  path: string[];
  qualifier?: string;
  rows: ChangeRow[];
}

/** One row as one line of text (`step limit: 45m → 30m`). */
export function rowText(r: ChangeRow): string {
  const value = r.old !== undefined || r.now !== undefined ? `${r.old ?? ""} → ${r.now ?? ""}` : (r.value ?? "");
  const text = r.note ? `${value} ${r.note}` : value;
  return r.name ? `${r.name}: ${text}` : text;
}

/** An item as one line of text: its action, its path, its rows. */
export function changeText(item: ChangeItem): string {
  const head = `${item.action} ${item.path.join(" › ")}`;
  return item.rows.length ? `${head}: ${item.rows.map(rowText).join("; ")}` : head;
}

export interface CommandChange {
  before: ipc.PromptCommandDto;
  after: ipc.PromptCommandDto;
  /** What differs, by row. */
  rows: ChangeRow[];
  /** The same, one short line each. */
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

/** Rows that differ between two lists of rows: a named row by its name
 *  (`old → now` when both have it), a line of its own by its text. */
function diffRows(before: ChangeRow[], after: ChangeRow[]): ChangeRow[] {
  const out: ChangeRow[] = [];
  const named = (rows: ChangeRow[]) => new Map(rows.filter((r) => r.name).map((r) => [r.name, r.value ?? ""]));
  const lines = (rows: ChangeRow[]) => rows.filter((r) => !r.name).map((r) => r.value ?? "");
  const a = named(before);
  const b = named(after);
  for (const [name, value] of b) {
    if (!a.has(name)) out.push({ name, value, note: "added" });
    else if (a.get(name) !== value) out.push({ name, old: a.get(name), now: value });
  }
  for (const [name, value] of a) if (!b.has(name)) out.push({ name, value, note: "removed" });
  const la = new Set(lines(before));
  const lb = new Set(lines(after));
  for (const l of lb) if (!la.has(l)) out.push({ name: "added", value: l });
  for (const l of la) if (!lb.has(l)) out.push({ name: "removed", value: l });
  return out;
}

/** What differs between two versions of one card, by row. */
function cardChanges(a: ipc.PromptCommandDto, b: ipc.PromptCommandDto): ChangeRow[] {
  const rows: ChangeRow[] = [];
  const la = exactLine(a);
  const lb = exactLine(b);
  if (la !== lb || Boolean(a.argv) !== Boolean(b.argv)) rows.push({ name: "command", old: la, now: lb });
  const ra = runsInFile(a);
  const rb = runsInFile(b);
  if (ra !== rb) {
    const text =
      rb === "auto" ? "now runs automatically at every launch" : ra === "auto" ? "no longer runs automatically" : `now ${runsWords(rb)}`;
    rows.push({ name: "", value: text, prose: true });
  }
  if ((a.workingDir ?? "") !== (b.workingDir ?? "")) {
    rows.push({ name: "working folder", old: a.workingDir || "(the project folder)", now: b.workingDir || "(the project folder)" });
  }
  // Variables by name only: a value may be a secret, and the card below
  // shows it in full.
  const ea = envMap(a);
  const eb = envMap(b);
  for (const [k, v] of eb) {
    if (!ea.has(k)) rows.push({ name: "environment", value: k, note: "added" });
    else if (ea.get(k) !== v) rows.push({ name: "environment", value: k, note: "changed" });
  }
  for (const k of ea.keys()) if (!eb.has(k)) rows.push({ name: "environment", value: k, note: "removed" });
  if ((a.description ?? "") !== (b.description ?? "")) {
    rows.push({ name: "", value: "the author's description changed", prose: true });
  }
  rows.push(...diffRows(fieldRows(a), fieldRows(b)));
  const da = new Set(a.details ?? []);
  const db = new Set(b.details ?? []);
  for (const d of db) if (!da.has(d)) rows.push({ name: "added", value: d });
  for (const d of da) if (!db.has(d)) rows.push({ name: "removed", value: d });
  if (Boolean(a.source) !== Boolean(b.source)) {
    rows.push({ name: "", value: b.source ? "is now a source" : "is no longer a source", prose: true });
  }
  if ((a.hold ?? "") !== (b.hold ?? "")) rows.push({ name: "how it is held", old: a.hold || "(not held)", now: b.hold || "(not held)" });
  return rows;
}

/** A card's settings by name. */
function fieldRows(card: ipc.PromptCommandDto): ChangeRow[] {
  return (card.fields ?? []).map((f) => ({ name: f.name, value: f.value }));
}

/** Where a card sits, outermost first: the path it carries, else its group
 *  and name. */
export function cardPath(card: ipc.PromptCommandDto): string[] {
  if (card.path?.length) return card.path;
  return card.group ? [card.group, card.name] : [card.name];
}

/** A card added or removed, in full: its command, folder, settings and
 *  further facts. */
function cardRows(card: ipc.PromptCommandDto): ChangeRow[] {
  const rows: ChangeRow[] = [];
  const line = exactLine(card);
  if (line) rows.push({ name: "command", value: line });
  if (card.workingDir) rows.push({ name: "working folder", value: card.workingDir });
  rows.push(...fieldRows(card));
  for (const d of card.details ?? []) rows.push({ name: "", value: d });
  return rows;
}

/** How a card runs, in a few words beside its path. */
function cardQualifier(card: ipc.PromptCommandDto): string | undefined {
  if (card.qualifier) return card.qualifier;
  return card.group || card.runs === "setting" ? undefined : runsWords(card.runs);
}

/** An added and a removed item at the same path are one item that changed:
 *  one "changed" item naming only the rows that differ, in the added one's
 *  place. The rest stay as they are. */
export function pairItems(items: ChangeItem[]): ChangeItem[] {
  const at = (it: ChangeItem) => it.path.join("\u0000");
  const removed = new Map<string, number>();
  items.forEach((it, i) => {
    if (it.action === "removed" && !removed.has(at(it))) removed.set(at(it), i);
  });
  const partner = new Map<number, number>();
  const used = new Set<number>();
  items.forEach((it, i) => {
    if (it.action !== "added") return;
    const j = removed.get(at(it));
    if (j === undefined || used.has(j)) return;
    used.add(j);
    partner.set(i, j);
  });
  const out: ChangeItem[] = [];
  items.forEach((it, i) => {
    if (used.has(i)) return;
    const j = partner.get(i);
    if (j === undefined) {
      out.push(it);
      return;
    }
    const was = items[j];
    const rows = diffRows(was.rows, it.rows);
    if ((was.qualifier ?? "") !== (it.qualifier ?? "")) {
      rows.unshift({ name: "how it runs", old: was.qualifier ?? "", now: it.qualifier ?? "" });
    }
    // Removed and added back the same: nothing changed.
    if (rows.length) out.push({ action: "changed", path: it.path, qualifier: it.qualifier, rows });
  });
  return out;
}

/** A stack runner's rows: what it serves and what its definition is. */
function runnerRows(s: ipc.StackRunnerDto): ChangeRow[] {
  const rows: ChangeRow[] = [{ name: "serves", value: s.folder }];
  if (s.file) rows.push({ name: "definition file", value: s.file });
  rows.push({ name: "its definition", value: s.state });
  return rows;
}

/** A stack runner as one line: what it serves and what its definition is
 *  (the inventory's form). */
function runnerLine(s: ipc.StackRunnerDto): string {
  if (s.state === "loaded") return `${s.name} runs the stack definition in ${s.file ?? s.folder}`;
  if (s.state === "none") return `${s.name} serves ${s.folder}, which defines no stack`;
  return `${s.name} serves ${s.folder}, whose stack definition does not load`;
}

/** What changed in the stack runners since `before`, by name. */
export function diffStacks(before: ipc.StackRunnerDto[], after: ipc.StackRunnerDto[]): ChangeItem[] {
  const items: ChangeItem[] = [];
  const old = new Map(before.map((s) => [s.name, s]));
  const now = new Set(after.map((s) => s.name));
  for (const s of after) {
    const was = old.get(s.name);
    const path = ["stack runner", s.name];
    if (!was) {
      items.push({ action: "added", path, rows: runnerRows(s) });
      continue;
    }
    const rows = diffRows(runnerRows(was), runnerRows(s));
    if (rows.length) items.push({ action: "changed", path, rows });
  }
  for (const s of before) {
    if (!now.has(s.name)) items.push({ action: "removed", path: ["stack runner", s.name], rows: runnerRows(s) });
  }
  return items;
}

/** Whether `line` (a row of a file list: a path, then maybe ` (missing)`
 *  or another note) lists `path`. */
function listsPath(line: string, path: string): boolean {
  return line === path || line.startsWith(`${path} (`);
}

/** What changed in the listed files since `before`, by group: files added
 *  to or dropped from a group, a group gained or lost, and a group moving
 *  into or out of the trust. A file the group's own change rows name
 *  (changed, new, removed, no longer named) is left to them, so it is
 *  listed once. */
export function diffListedFiles(
  before: { what: string; partOfTrust: boolean; files: string[] }[],
  after: ipc.FilesSummaryDto[],
): ChangeItem[] {
  const items: ChangeItem[] = [];
  const old = new Map(before.map((f) => [f.what, f]));
  const now = new Set(after.map((f) => f.what));
  for (const f of after) {
    const was = old.get(f.what);
    const files = f.files ?? [];
    if (!was) {
      items.push({
        action: "added",
        path: [f.what],
        rows: files.length ? files.map((x) => ({ name: "", value: x })) : [{ name: "", value: count(f.total, "file"), prose: true }],
      });
      continue;
    }
    if (was.partOfTrust !== f.partOfTrust) {
      items.push({
        action: "changed",
        path: [f.what],
        rows: [{ name: "", value: f.partOfTrust ? "now part of the trust" : "no longer part of the trust", prose: true }],
      });
    }
    const reported = (f.changes ?? []).flatMap((c) => (c.change ? [c.change.path] : []));
    const told = (x: string) => reported.some((p) => listsPath(x, p));
    const a = new Set(was.files);
    const b = new Set(files);
    for (const x of files) if (!a.has(x) && !told(x)) items.push({ action: "added", path: [f.what, x], rows: [] });
    for (const x of was.files) if (!b.has(x) && !told(x)) items.push({ action: "removed", path: [f.what, x], rows: [] });
  }
  for (const f of before) {
    if (!now.has(f.what)) {
      items.push({
        action: "removed",
        path: [f.what],
        rows: f.files.length ? f.files.map((x) => ({ name: "", value: x })) : [{ name: "", value: "(no files)", prose: true }],
      });
    }
  }
  return items;
}

/** The cards added, removed and changed since `before`, by key; the rest
 *  unchanged. */
export function diffCommands(before: ipc.PromptCommandDto[], after: ipc.PromptCommandDto[]): CommandDiff {
  const old = new Map(before.map((c) => [c.key, withFields(c)]));
  const now = new Set(after.map((c) => c.key));
  const out: CommandDiff = { added: [], removed: [], changed: [], unchanged: [] };
  for (const card of after) {
    const prev = old.get(card.key);
    if (!prev) {
      out.added.push(card);
      continue;
    }
    const rows = cardChanges(prev, card);
    if (rows.length > 0) out.changed.push({ before: prev, after: card, rows, what: rows.map(rowText) });
    else out.unchanged.push(card);
  }
  for (const card of before) if (!now.has(card.key)) out.removed.push(withFields(card));
  return out;
}

/** A card from a record kept before cards carried their settings by name
 *  (a stack job's settings line, a component's compose file, images and
 *  builds as lines): those lines read back as fields, so comparing it with
 *  a card of today names only the settings that differ. Any other card,
 *  and a line of another shape, is left as it is. */
function withFields(card: ipc.PromptCommandDto): ipc.PromptCommandDto {
  const details = card.details ?? [];
  if (card.fields !== undefined || details.length === 0 || card.argv || card.shell) return card;
  if (/\/jobs\/[^/]+$/.test(card.key)) {
    const m = /^(\S+) (\S+) image (.*); network (.*); memory (.*); cpus (.*); step limit (.*)$/.exec(details[0]);
    if (!m) return card;
    const names = ["engine", "system", "image", "network", "memory", "cpus", "step limit"];
    return { ...card, fields: names.map((name, i) => ({ name, value: m[i + 1] })), details: details.slice(1) };
  }
  if (card.runs !== "setting" || card.name !== "what it brings up") return card;
  const fields: ipc.PromptFieldDto[] = [];
  const rest: string[] = [];
  for (const d of details) {
    const m = /^(compose file|terraform in) (.*)$/.exec(d) ?? /^(.+?: (?:image|builds)) (.*)$/.exec(d);
    if (m) fields.push({ name: m[1], value: m[2] });
    else rest.push(d);
  }
  return { ...card, fields, details: rest };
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
  const when = data.kind === "agentFiles" ? "whenever an agent starts here" : "at every launch";
  if (auto) rows.push({ tier: "unasked", text: `${count(auto, "command")} ${when}`, section: "auto" });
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
  const shipped = trust.hold?.shipped;
  const own = shipped
    ? [
        `Its code is the app's own: the ${SHIPPED_LABELS[shipped] ?? shipped} source shipped with this app, checked file by file before each start. What you trust here is its settings: what it reaches, what it may call and the views it feeds.`,
      ]
    : [];
  return [...own, ...holdSentencesOf(source, trust)];
}

/** The shipped sources by their `shipped:` name, as the prompt names them. */
const SHIPPED_LABELS: Record<string, string> = { forgejo: "Forgejo / Gitea", github: "GitHub" };

function holdSentencesOf(source: ipc.SourceDto, trust: ipc.SourceTrustDto): string[] {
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
    if (h.readFiles?.length) out.push(`It can also read this outside its folder: ${joinNames(h.readFiles)}.`);
    out.push(h.writes.length ? `It can write only in ${joinNames(h.writes)}.` : "It cannot write files.");
    out.push("It cannot start programs or load native add-ons.");
    if (h.workers) out.push("It can start worker threads; each loads only the files listed below.");
    out.push(...serviceSentences(h));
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
  out.push(...serviceSentences(h));
  return out;
}

/** The credential broker services a source declares (`service:<name>`),
 *  as the sentence that says what that lets it do. */
function serviceSentences(h: ipc.SourceHoldDto): string[] {
  const services = h.needs.filter((n) => n.startsWith("service:")).map((n) => n.slice("service:".length));
  if (!services.length) return [];
  const plain = (h.plainHttp ?? []).map((entry) => {
    const [service, host] = entry.split(" ");
    return `The service ${service} reaches ${host} over plain http: its token travels unencrypted, and anyone on that network can read it and change the replies. The right setup is https on the server, with a certificate this computer trusts; until plain http is allowed for the service in Settings ▸ Credentials, nothing is sent there.`;
  });
  return [
    `It can call ${joinNames(services.map((s) => `the service ${s}`))} through the app's credential broker, under that service's rules: the app adds the token, which the source never receives.`,
    ...plain,
  ];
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

/** How a declared item field reads (`stage: text`): as the fact
 *  automations name it, and a spend field by what it does. */
export function fieldText(field: string): string {
  const at = field.indexOf(": ");
  if (at < 0) return field;
  const name = field.slice(0, at);
  const type = field.slice(at + 2);
  if (type === "spend") return `${name}: what its work elsewhere cost, counted against your daily automation spend`;
  return `source.${name} (${type === "list" ? "list of text" : type === "flag" ? "true/false" : type})`;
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

/** What changed in a source since it was last trusted, one item each, and
 *  which of its declared items did not change. */
export function diffSource(
  before: ipc.SourceContentDto,
  trust: ipc.SourceTrustDto,
): { items: ChangeItem[]; unchanged: string[] } {
  const items: ChangeItem[] = [];
  const unchanged: string[] = [];
  const list = (what: string, a: string[], b: string[], show: (x: string) => string = (x) => x): void => {
    const sa = new Set(a);
    const sb = new Set(b);
    for (const x of b) {
      if (sa.has(x)) unchanged.push(`${what}: ${show(x)}`);
      else items.push({ action: "added", path: [what, show(x)], rows: [] });
    }
    for (const x of a) if (!sb.has(x)) items.push({ action: "removed", path: [what, show(x)], rows: [] });
  };
  if (before.label !== trust.label) {
    items.push({ action: "changed", path: ["name"], rows: [{ name: "", old: before.label, now: trust.label }] });
  }
  list("view", before.views, trust.views, viewName);
  list("link site", before.linkHosts, trust.linkHosts, linkHostText);
  list("folder", before.roots, trust.roots);
  list("automation field", before.fields ?? [], trust.fields ?? [], fieldText);
  const acts = (xs: { id: string; label: string; mutates: boolean; confirm?: string | null }[] | undefined) =>
    new Map((xs ?? []).map((a) => [a.id, a]));
  const changesThings = (mutates: boolean): ChangeRow[] =>
    mutates ? [{ name: "", value: "changes things", prose: true }] : [];
  for (const [kind, a, b] of [
    ["action", acts(before.actions), acts(trust.actions)],
    ["action on other sources' rows", acts(before.itemActions), acts(trust.itemActions)],
  ] as const) {
    for (const [id, now] of b) {
      const was = a.get(id);
      if (!was) items.push({ action: "added", path: [kind, now.label], rows: changesThings(now.mutates) });
      else if (was.label !== now.label || was.mutates !== now.mutates || (was.confirm ?? null) !== (now.confirm ?? null)) {
        const rows: ChangeRow[] = [];
        if (was.label !== now.label) rows.push({ name: "label", old: was.label, now: now.label });
        if (was.mutates !== now.mutates) {
          rows.push({ name: "", value: now.mutates ? "now changes things" : "no longer changes things", prose: true });
        }
        if ((was.confirm ?? null) !== (now.confirm ?? null)) rows.push({ name: "", value: "its confirm text changed", prose: true });
        items.push({ action: "changed", path: [kind, now.label], rows });
      } else unchanged.push(`${kind}: ${now.label}`);
    }
    for (const [id, was] of a) if (!b.has(id)) items.push({ action: "removed", path: [kind, was.label], rows: [] });
  }
  if (Boolean(before.ownerUpdates) !== Boolean(trust.ownerUpdates)) {
    items.push({
      action: trust.ownerUpdates ? "added" : "removed",
      path: ["rows it is sent"],
      rows: [
        {
          name: "",
          value: trust.ownerUpdates
            ? "it is now sent the rows of other sources' items it adds to"
            : "it is no longer sent other sources' rows",
          prose: true,
        },
      ],
    });
  }
  if (Boolean(before.notices) !== Boolean(trust.notices)) {
    items.push({
      action: trust.notices ? "added" : "removed",
      path: ["notices"],
      rows: [
        {
          name: "",
          value: trust.notices ? "it may now raise notices: toasts under its name" : "it no longer raises notices",
          prose: true,
        },
      ],
    });
  }
  const ka = before.issueKeys ?? null;
  const kb = trust.issueKeys ?? null;
  const keyRows = (k: { pattern: string; host: string }): ChangeRow[] => [
    { name: "pattern", value: k.pattern },
    { name: "links to", value: k.host },
  ];
  if (!ka && kb) items.push({ action: "added", path: ["issue keys"], rows: keyRows(kb) });
  else if (ka && !kb) items.push({ action: "removed", path: ["issue keys"], rows: keyRows(ka) });
  else if (ka && kb && (ka.host !== kb.host || ka.pattern !== kb.pattern || ka.url !== kb.url)) {
    const rows = diffRows(
      [...keyRows(ka), { name: "address", value: ka.url }],
      [...keyRows(kb), { name: "address", value: kb.url }],
    );
    items.push({ action: "changed", path: ["issue keys"], rows });
  }
  const ha = before.hold ?? null;
  const hb = trust.hold?.tag ?? null;
  if (ha !== hb) {
    items.push({
      action: "changed",
      path: ["how it is held"],
      rows: [{ name: "", old: ha ?? "(not recorded)", now: hb ?? "(not held)" }],
    });
  }
  return { items, unchanged };
}

// --- drawing --------------------------------------------------------------

/** Text shown up to `cap` characters, the rest behind a toggle that says
 *  how much is hidden. Nothing is ever dropped silently. */
function cappedText(text: string, ctx: RenderContext, tag: string, cls: string, css: string): HTMLElement {
  const row = document.createElement(tag);
  row.className = cls;
  if (css) row.style.cssText = css;
  const chars = [...visibleText(text)];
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

/** One line of text, capped ({@link cappedText}). */
export function approvalLine(line: string, ctx: RenderContext, css = ""): HTMLElement {
  return cappedText(line, ctx, "div", "chappa-trust-line", css);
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

/** A file shown whole (every line added) longer than this many lines is
 *  folded after its first `FILE_TEXT_LEAD` lines. */
export const FILE_TEXT_FOLD_LINES = 40;
export const FILE_TEXT_LEAD = 12;

/** Each settings, instruction or rules file as written: in full at a first
 *  trust (or when it cannot be read for what it runs, so every byte is what
 *  is trusted), else its changed lines. A changed file's lines are never
 *  folded: they are what the person approves. A long file shown whole shows
 *  its first lines and folds the rest behind an expand, so a prompt with
 *  many long instruction files stays readable. */
export function fileTextsSection(
  texts: { file: string; diff: ipc.FileDiffDto; group?: string }[],
  previous: ipc.PreviousDto<unknown> | undefined,
  ctx: RenderContext,
): HTMLElement[] {
  if (!texts.length) return [];
  const out: HTMLElement[] = [
    heading(
      "Agent files, as written",
      previous?.state === "recorded"
        ? "The lines changed since you last trusted them; a new file or one read raw is shown in full."
        : "Each file in full (a long one folded after its first lines). Instructions and rules are what the agent follows.",
      true,
    ),
  ];
  let group: string | undefined;
  for (const t of texts) {
    // A nested repository's files come after the folder's own, under its
    // path, so it is clear where each instruction comes from.
    if (t.group && t.group !== group) {
      const h = heading(
        `From the nested repository ${t.group}`,
        "A repository inside this folder: its instruction files load when an agent works in it.",
      );
      h.classList.add("chappa-trust-file-group");
      h.dataset.group = t.group;
      out.push(h);
    }
    group = t.group;
    const box = entry();
    box.classList.add("chappa-trust-file-text");
    box.appendChild(pathSpan(t.file, "chappa-trust-title", SECURE_TRUST.title));
    for (const n of t.diff.notes ?? []) box.appendChild(approvalLine(n, ctx, SECURE_TRUST.note));
    const hunks = t.diff.hunks ?? [];
    let top = 0;
    for (const h of hunks) for (const l of h.lines) top = Math.max(top, l.old ?? 0, l.new ?? 0);
    const width = String(top).length;
    const rows: HTMLElement[] = [];
    hunks.forEach((h, i) => {
      if (i > 0) rows.push(approvalLine("⋯", ctx, SECURE_TRUST.note));
      for (const l of h.lines) rows.push(diffLine(l, width, ctx));
    });
    const whole = hunks.length > 0 && hunks.every((h) => h.lines.every((l) => l.kind === "added"));
    if (whole && rows.length > FILE_TEXT_FOLD_LINES) {
      const rest = rows.slice(FILE_TEXT_LEAD);
      box.append(...rows.slice(0, FILE_TEXT_LEAD));
      const folded = fold(`Show the other ${count(rest.length, "line")}`, rest, ctx);
      folded.classList.add("chappa-trust-file-text-rest");
      box.appendChild(folded);
    } else {
      box.append(...rows);
    }
    if (t.diff.hidden) box.appendChild(approvalLine(`… ${count(t.diff.hidden, "more line")} not shown`, ctx, SECURE_TRUST.note));
    out.push(box);
  }
  return out;
}

/** What a covered file's text is next to what was trusted, as its tag. */
const NOTE_FILE_TAG: Record<NonNullable<ipc.PromptNoteDto["file"]>["kind"], [string, string]> = {
  new: ["new — not trusted before", SECURE_TRUST.tagAdded],
  changed: ["changed since it was last trusted", SECURE_TRUST.tagChanged],
  same: ["unchanged since it was last trusted", SECURE_TRUST.muted],
};

/** A note: its explanation as prose, then the file's text (when it carries
 *  one) set apart as code, so the file cannot read as part of the
 *  explanation, nor the explanation as part of the file. A new file's
 *  lines are all additions; a changed one shows its diff. The lines past
 *  the caps are counted below the box. */
function noteEntry(n: ipc.PromptNoteDto, ctx: RenderContext): HTMLElement {
  const box = textEntry(n.text.split("\n"), ctx, n.warn);
  const f = n.file;
  if (!f) return box;
  const [label, css] = NOTE_FILE_TAG[f.kind] ?? NOTE_FILE_TAG.changed;
  const tag = el("div", "chappa-trust-note-file-head", "margin:4px 0 2px;");
  tag.appendChild(el("span", `chappa-trust-note-file-tag chappa-trust-note-file-tag--${f.kind}`, css, label));
  box.appendChild(tag);
  for (const note of f.diff.notes ?? []) box.appendChild(approvalLine(note, ctx, SECURE_TRUST.note));
  const hunks = f.diff.hunks ?? [];
  let top = 0;
  for (const h of hunks) for (const l of h.lines) top = Math.max(top, l.old ?? 0, l.new ?? 0);
  const width = String(top).length;
  const block = el("div", "chappa-trust-text-block", SECURE_TRUST.textBlock);
  hunks.forEach((h, i) => {
    if (i > 0) block.appendChild(approvalLine("⋯", ctx, SECURE_TRUST.note));
    for (const l of h.lines) block.appendChild(diffLine(l, width, ctx));
  });
  if (!hunks.length && !(f.diff.notes ?? []).length) block.appendChild(approvalLine("(empty file)", ctx, SECURE_TRUST.note));
  const rest: HTMLElement[] = [];
  if (block.childElementCount) rest.push(block);
  if (f.diff.hidden) {
    const more = approvalLine(`… ${count(f.diff.hidden, "more line")} not shown`, ctx, SECURE_TRUST.note);
    more.classList.add("chappa-trust-more-lines");
    rest.push(more);
  }
  // A lockfile's lines (or a long text) behind an expand: the note above
  // already says what matters in them.
  if (f.collapsed && rest.length) {
    const lines = hunks.reduce((n, h) => n + h.lines.length, 0);
    const what = f.kind === "changed" ? "Show what changed" : "Show the file";
    box.appendChild(fold(lines ? `${what} (${count(lines, "line")})` : what, rest, ctx));
  } else {
    box.append(...rest);
  }
  return box;
}

/** A piece of a change drawn as code: monospace on a subtle background,
 *  capped like a line. */
function codeSpan(text: string, ctx: RenderContext, cls = "chappa-trust-change-code"): HTMLElement {
  return cappedText(text, ctx, "span", cls, SECURE_TRUST.changeCode);
}

/** The tag that says what happened, in its own colour. */
function actionTag(action: ChangeAction): HTMLElement {
  const css = action === "added" ? SECURE_TRUST.tagAdded : action === "removed" ? SECURE_TRUST.tagRemoved : SECURE_TRUST.tagChanged;
  const tag = el("span", "chappa-trust-tag", css, action);
  tag.dataset.action = action;
  return tag;
}

/** One value of a row: as code, or `old → now` for one that changed, then
 *  any muted note. */
function rowValue(r: ChangeRow, ctx: RenderContext): HTMLElement {
  const cell = el("span", "chappa-trust-change-value", SECURE_TRUST.changeValue);
  if (r.prose) {
    cell.appendChild(cappedText(r.value ?? "", ctx, "span", "chappa-trust-change-prose", SECURE_TRUST.changeProse));
  } else if (r.old !== undefined || r.now !== undefined) {
    cell.append(
      codeSpan(r.old ?? "", ctx, "chappa-trust-change-code chappa-trust-change-old"),
      el("span", "chappa-trust-change-arrow", SECURE_TRUST.muted, " → "),
      codeSpan(r.now ?? "", ctx, "chappa-trust-change-code chappa-trust-change-new"),
    );
  } else {
    cell.appendChild(codeSpan(r.value ?? "", ctx));
  }
  if (r.note) cell.appendChild(el("span", "chappa-trust-change-note", SECURE_TRUST.muted, ` ${r.note}`));
  return cell;
}

/**
 * One item of what changed, laid out to scan: a heading with the action's
 * tag and the item's path as breadcrumbs, how it runs muted under it, then
 * its rows as a two-column list (name, value as code). A changed item's
 * rows are only the ones that differ, each `old → new`.
 */
export function changeItem(item: ChangeItem, ctx: RenderContext): HTMLElement {
  const box = el("div", "chappa-trust-change", SECURE_TRUST.change);
  box.dataset.action = item.action;
  const head = el("div", "chappa-trust-change-head", SECURE_TRUST.changeHead);
  head.append(actionTag(item.action), " ");
  item.path.forEach((p, i) => {
    if (i > 0) head.appendChild(el("span", "chappa-trust-crumb-sep", SECURE_TRUST.muted, " › "));
    head.appendChild(codeSpan(p, ctx, "chappa-trust-change-code chappa-trust-crumb"));
  });
  box.appendChild(head);
  if (item.qualifier) {
    box.appendChild(cappedText(item.qualifier, ctx, "div", "chappa-trust-change-qualifier", SECURE_TRUST.changeQualifier));
  }
  if (item.rows.length) {
    const grid = el("div", "chappa-trust-change-rows", SECURE_TRUST.changeRows);
    for (const r of item.rows) {
      const row = el("div", "chappa-trust-change-row", "display:contents;");
      if (r.name) {
        row.append(el("span", "chappa-trust-change-name", SECURE_TRUST.changeName, r.name), rowValue(r, ctx));
      } else {
        const whole = rowValue(r, ctx);
        whole.style.gridColumn = "1 / -1";
        row.appendChild(whole);
      }
      grid.appendChild(row);
    }
    box.appendChild(grid);
  }
  return box;
}

/** What a covered path's change is, as an action and a few words. */
function fileChangeItem(
  what: string,
  c: { text: string; files?: string[]; change?: { path: string; kind: ipc.FileChangeKind; added?: number; removed?: number } },
): ChangeItem {
  const ch = c.change;
  if (!ch) {
    // A package's row: its changed files under it.
    return { action: "changed", path: [what, c.text], rows: (c.files ?? []).map((f) => ({ name: "", value: f })) };
  }
  const action: ChangeAction =
    ch.kind === "added" || ch.kind === "newlyNamed" ? "added" : ch.kind === "removed" || ch.kind === "noLongerNamed" ? "removed" : "changed";
  const words: Record<ipc.FileChangeKind, string> = {
    changed: "its content changed",
    added: "new",
    removed: "the file is gone",
    newlyNamed: "newly named",
    noLongerNamed: "no longer named",
  };
  const lines = ch.added !== undefined && ch.removed !== undefined ? ` (+${ch.added} −${ch.removed} lines)` : "";
  return { action, path: [what, ch.path], qualifier: `${words[ch.kind]}${lines}`, rows: [] };
}

/** The section of what changed since the last trust: the file's own line
 *  changes first (`fileText`), then each item that changed. */
function changesSection(
  previous: ipc.PreviousDto<unknown> | undefined,
  items: ChangeItem[],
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
    const item = changeItem(
      { action: "changed", path: [fileText.file], qualifier: shown ? "its text changed" : undefined, rows: [] },
      ctx,
    );
    item.append(...diffEntry(fileText.diff, ctx));
    box.appendChild(item);
  }
  for (const it of items) box.appendChild(changeItem(it, ctx));
  for (const f of fileChanges) {
    for (const c of f.changes ?? []) {
      const item = changeItem(fileChangeItem(f.what, c), ctx);
      if (c.diff) item.append(...diffEntry(c.diff, ctx));
      box.appendChild(item);
    }
  }
  if (previous?.state === "recorded" && items.length === 0 && fileChanges.length === 0) {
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

/** A card added or removed, as an item. */
function cardItem(action: "added" | "removed", card: ipc.PromptCommandDto): ChangeItem {
  return { action, path: cardPath(card), qualifier: cardQualifier(card), rows: cardRows(card) };
}

/** What changed in a file prompt since the recorded previous content: the
 *  commands (with the stacks' cards and the sources), the stack runners and
 *  the listed files, one item each (an item removed and added back at the
 *  same place is one changed item); the unchanged cards; and the keys of
 *  the cards that are new or changed. */
export function fileChangeLines(data: ipc.TrustPromptData): {
  items: ChangeItem[];
  unchanged: string[];
  fresh: Set<string>;
} {
  if (data.previous.state !== "recorded") return { items: [], unchanged: [], fresh: new Set() };
  const before = data.previous.content;
  const d = diffCommands(before.commands, data.commands);
  const items: ChangeItem[] = [];
  for (const c of d.added) items.push(cardItem("added", c));
  for (const c of d.removed) items.push(cardItem("removed", c));
  for (const c of d.changed) {
    items.push({ action: "changed", path: cardPath(c.after), qualifier: cardQualifier(c.after), rows: c.rows });
  }
  // A record kept before runners and files were kept says nothing about
  // them: compared, every one would read as added.
  if (before.stacks) items.push(...diffStacks(before.stacks, data.stacks ?? []));
  if (before.files) items.push(...diffListedFiles(before.files, data.files ?? []));
  const fresh = new Set([...d.added.map((c) => c.key), ...d.changed.map((c) => c.after.key)]);
  return { items: pairItems(items), unchanged: d.unchanged.map(oneLiner), fresh };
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
  for (const n of notes.filter((n) => n.warn)) out.push(noteEntry(n, ctx));
  const changes = fileChangeLines(data);
  const files = data.files ?? [];
  out.push(...changesSection(data.previous, changes.items, changes.unchanged, files, ctx, data.fileText));
  out.push(...fileTextsSection(data.fileTexts ?? [], data.previous, ctx));
  const changed =
    changes.items.length > 0 ||
    files.some((f) => (f.changes ?? []).length > 0) ||
    data.fileText !== undefined ||
    (data.fileTexts ?? []).length > 0;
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
  const agentFiles = data.kind === "agentFiles";
  const groups: [FileSection | null, string, string | undefined, ipc.PromptCommandDto[], boolean][] = [
    [
      "auto",
      agentFiles ? "Runs on its own whenever an agent starts here" : "Runs automatically at every launch",
      agentFiles
        ? "The agent's own tools run these without asking once you trust this, every time an agent starts in this folder."
        : "These start without a click once you trust this, and every time after.",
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
    for (const n of plain) inventory.push(noteEntry(n, ctx));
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
  let items: ChangeItem[] = [];
  let unchanged: string[] = [];
  if (previous?.state === "recorded") {
    const d = diffSource(previous.content, trust);
    items = pairItems(d.items);
    unchanged = d.unchanged;
  }
  out.push(...changesSection(previous, items, unchanged, trust.files ?? [], ctx));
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
  if (trust.notices) {
    out.push(...listEntry("Notices", ["It may raise notices: a toast under its name, kept in the notifications drawer while active."], ctx));
  }
  if (trust.fields?.length) {
    out.push(...listEntry("Fields automations may route on", trust.fields.map(fieldText), ctx));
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
  if (trust.fields?.length) exact.push(`fields: ${trust.fields.join(", ")}`);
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
