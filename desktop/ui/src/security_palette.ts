// The fixed look of the security surfaces: the security-key prompt, its
// waiting list and countdown, trust prompts and every confirmation dialog,
// the Unprotected banner and the gate status in Settings, and the
// agent-boundary status lines (the separate-user check, the launch
// protection of each agent tool, held deliveries).
//
// These never read a theme token. A theme decides how the rest of the app
// looks; it must not be able to make a question about trust or deletion
// unreadable, recolour a warning into something calm, or draw ordinary UI
// that passes for one of these. So the colours, sizes and families here are
// literal, every surface sets its own font, colour and background instead of
// inheriting them, and the text/background pairs keep a contrast the tests
// check.

/** The palette. */
export const SECURITY = Object.freeze({
  backdrop: "rgba(0,0,0,.55)",
  backdropStrong: "rgba(0,0,0,.6)",
  shadow: "rgba(0,0,0,.6)",
  surface: "#1b1d21",
  sunken: "#0d0e10",
  control: "#16181d",
  border: "#2a2c31",
  controlBorder: "#262a31",
  divider: "#22252a",
  text: "#d6d8dc",
  title: "#e6e8ec",
  muted: "#8b949e",
  accent: "#5ea6ff",
  accentBg: "#1d232b",
  accentBorder: "#2f5c8f",
  ok: "#3fb950",
  warn: "#f0b429",
  notice: "#f0883e",
  unprotectedBg: "#3b2300",
  unprotectedFg: "#f0b35e",
  heldFg: "#f5b3ae",
  heldBorder: "#5c1f1c",
  /** Behind the "added" and "removed" tags of a trust prompt's changes
   *  (the "changed" tag sits on `unprotectedBg`). */
  addedBg: "#0f2417",
  removedBg: "#2e1a0c",
  /** What the status lines sit on in Settings (the card behind them). */
  card: "#101216",
});

const S = SECURITY;
const SANS = "system-ui,sans-serif";
const MONO = "ui-monospace,monospace";

/** Confirmation and trust dialogs. */
export const SECURE_DIALOG = Object.freeze({
  backdrop:
    "position:fixed;top:0;right:0;bottom:0;left:0;z-index:200;display:flex;align-items:center;" +
    `justify-content:center;padding:24px;box-sizing:border-box;background:${S.backdrop};`,
  box:
    "min-width:320px;max-width:560px;width:100%;max-height:80vh;overflow-y:auto;box-sizing:border-box;" +
    `background:${S.surface};border:1px solid ${S.border};border-radius:8px;` +
    `box-shadow:0 8px 32px ${S.shadow};padding:18px 20px 14px;color:${S.text};` +
    `font:13px ${SANS};`,
  // `pre-wrap`: the trust gate passes a multi-line command list and every
  // line break in it is meaningful. Monospace, because those lines are
  // command lines.
  message:
    `margin:0 0 14px;white-space:pre-wrap;line-height:1.5;font:13px ${MONO};` +
    `color:${S.text};word-break:break-word;`,
  cancel:
    `border:1px solid ${S.controlBorder};border-radius:6px;background:${S.control};color:${S.muted};` +
    `font:13px ${SANS};cursor:pointer;padding:5px 14px;`,
  ok:
    `border:1px solid ${S.accentBorder};border-radius:6px;background:${S.accentBg};color:${S.accent};` +
    `font:13px ${SANS};cursor:pointer;padding:5px 14px;`,
  // The approval box: a column whose list is the only part that scrolls, so
  // the question and the buttons stay in view however long the list is.
  approvalBox:
    "min-width:320px;max-width:640px;width:100%;max-height:80vh;display:flex;flex-direction:column;" +
    `box-sizing:border-box;background:${S.surface};border:1px solid ${S.border};border-radius:8px;` +
    `box-shadow:0 8px 32px ${S.shadow};padding:18px 20px 14px;color:${S.text};` +
    `font:13px ${SANS};`,
  approvalList:
    `flex:1 1 auto;min-height:0;overflow-y:auto;margin:0 0 10px;border:1px solid ${S.border};` +
    `border-radius:4px;background:${S.sunken};outline:none;`,
  approvalEntry:
    `padding:6px 8px;border-bottom:1px solid ${S.divider};white-space:pre-wrap;word-break:break-all;` +
    `font:12px ${MONO};line-height:1.5;color:${S.text};`,
  approvalCount: `margin:0 0 6px;font:11px ${MONO};color:${S.muted};`,
  approvalHint: `margin:0 0 10px;font:11px ${SANS};color:${S.muted};`,
  more:
    `border:none;background:none;padding:0;margin:0 0 0 2px;color:${S.accent};cursor:pointer;` +
    `font:12px ${MONO};`,
});

/** Long text wraps at spaces, and inside a word only when the word alone
 *  is wider than the line (an image name, a long path). */
const WRAP = "white-space:pre-wrap;word-break:normal;overflow-wrap:anywhere;";
/** The small tag that names what happened to a changed item. */
const TAG =
  "display:inline-block;margin:0 2px 0 0;padding:0 5px;border-radius:3px;" +
  `font:600 11px ${SANS};line-height:16px;vertical-align:baseline;white-space:nowrap;`;

/** The parts of a trust prompt's list: section headings, the summary line,
 *  command cards (a warning edge on one worth a second look), the command
 *  read for a person (script prominent, interpreter boilerplate muted,
 *  placeholders as chips), flags, folds and the "what changed" items (a
 *  coloured tag for the action, the item's path and values as code, its
 *  rows as a name/value list). Long values wrap rather than widen the
 *  dialog. */
export const SECURE_TRUST = Object.freeze({
  heading: `margin:10px 8px 4px;font:600 12px ${SANS};color:${S.title};`,
  headingWarn: `margin:10px 8px 4px;font:600 12px ${SANS};color:${S.warn};`,
  note: `margin:0 8px 4px;font:11px ${SANS};color:${S.muted};line-height:1.45;white-space:normal;`,
  entry:
    `padding:6px 8px;border-bottom:1px solid ${S.divider};border-left:3px solid transparent;` +
    `white-space:normal;overflow-wrap:anywhere;font:12px ${SANS};line-height:1.5;color:${S.text};`,
  entryWarn:
    `padding:6px 8px;border-bottom:1px solid ${S.divider};border-left:3px solid ${S.warn};` +
    `white-space:normal;overflow-wrap:anywhere;font:12px ${SANS};line-height:1.5;color:${S.text};`,
  summary: `font:600 12px ${SANS};color:${S.title};line-height:1.5;`,
  summaryTier: `margin:4px 0 0;font:600 11px ${SANS};color:${S.muted};`,
  summaryRow:
    `display:block;border:none;background:none;padding:1px 0 1px 8px;margin:0;color:${S.title};cursor:pointer;` +
    `font:12px ${SANS};text-align:left;`,
  title: `font:12px ${SANS};color:${S.text};margin:0 0 2px;`,
  name: `font:600 12px ${MONO};color:${S.title};`,
  muted: `font:11px ${SANS};color:${S.muted};`,
  description: `font:italic 11px ${SANS};color:${S.muted};white-space:pre-wrap;`,
  command: `font:12px ${MONO};color:${S.text};overflow-wrap:anywhere;line-height:1.6;`,
  kind: `font:11px ${SANS};color:${S.muted};`,
  main: `font:600 12px ${MONO};color:${S.accent};`,
  boilerplate: `font:11px ${MONO};color:${S.muted};${WRAP}`,
  code: `font:11px ${MONO};color:${S.text};${WRAP}`,
  detail: `font:11px ${SANS};color:${S.text};white-space:pre-wrap;overflow-wrap:anywhere;`,
  chip:
    `display:inline-block;padding:0 4px;margin:0 1px;border:1px solid ${S.accentBorder};border-radius:3px;` +
    `background:${S.accentBg};color:${S.accent};font:11px ${MONO};line-height:16px;`,
  flag: `font:11px ${SANS};color:${S.warn};white-space:pre-wrap;overflow-wrap:anywhere;`,
  added: `font:11px ${MONO};color:${S.ok};${WRAP}`,
  removed: `font:11px ${MONO};color:${S.notice};${WRAP}`,
  changed: `font:11px ${MONO};color:${S.warn};${WRAP}`,
  /** A covered file's text, set apart from the prose around it: a code box
   *  of its own that scrolls past a height rather than growing the list. */
  textBlock:
    `margin:2px 0 4px;padding:4px 6px;border:1px solid ${S.border};border-radius:4px;background:${S.control};` +
    `max-height:240px;overflow-y:auto;font:11px ${MONO};`,
  /** One item of what changed, its heading, its qualifier and its rows. */
  change: "margin:0 0 6px;",
  changeHead: `font:12px ${SANS};color:${S.text};line-height:1.6;${WRAP}`,
  changeQualifier: `margin:0 0 0 2px;font:11px ${SANS};color:${S.muted};${WRAP}`,
  changeRows:
    "display:grid;grid-template-columns:max-content minmax(0,1fr);gap:2px 10px;margin:2px 0 0 2px;" +
    "align-items:baseline;",
  changeName: `font:11px ${SANS};color:${S.muted};white-space:nowrap;`,
  changeValue: `min-width:0;font:11px ${SANS};color:${S.text};line-height:1.6;${WRAP}`,
  changeProse: `font:11px ${SANS};color:${S.text};${WRAP}`,
  changeCode:
    `padding:0 3px;border-radius:3px;background:${S.control};font:11px ${MONO};color:${S.title};` +
    `box-decoration-break:clone;-webkit-box-decoration-break:clone;${WRAP}`,
  tagAdded: `${TAG}border:1px solid ${S.ok};background:${S.addedBg};color:${S.ok};`,
  tagRemoved: `${TAG}border:1px solid ${S.notice};background:${S.removedBg};color:${S.notice};`,
  tagChanged: `${TAG}border:1px solid ${S.warn};background:${S.unprotectedBg};color:${S.warn};`,
  foldToggle:
    `display:block;border:none;background:none;padding:2px 0;margin:2px 0 0;color:${S.accent};cursor:pointer;` +
    `font:11px ${SANS};text-align:left;`,
  foldBody: `margin:2px 0 0 12px;`,
});

/** The security-key prompt, waiting list, countdown pill and banner. */
export const SECURE_GATE = Object.freeze({
  backdrop:
    "position:fixed;top:0;right:0;bottom:0;left:0;z-index:300;display:flex;align-items:center;" +
    `justify-content:center;padding:24px;box-sizing:border-box;background:${S.backdropStrong};`,
  box:
    `min-width:320px;max-width:520px;width:100%;box-sizing:border-box;background:${S.surface};` +
    `border:1px solid ${S.border};border-radius:8px;box-shadow:0 8px 32px ${S.shadow};` +
    `padding:18px 20px 14px;color:${S.text};font:13px ${SANS};line-height:1.5;`,
  title: `margin:0 0 6px;font:600 14px ${SANS};color:${S.title};`,
  muted: `margin:0 0 10px;color:${S.muted};font-size:12px;`,
  button:
    `border:1px solid ${S.controlBorder};border-radius:6px;background:${S.control};color:${S.muted};` +
    `font:13px ${SANS};cursor:pointer;padding:5px 14px;`,
  ok:
    `border:1px solid ${S.accentBorder};border-radius:6px;background:${S.accentBg};color:${S.accent};` +
    `font:13px ${SANS};cursor:pointer;padding:5px 14px;`,
  pill:
    `position:fixed;z-index:250;border:1px solid ${S.accentBorder};border-radius:14px;background:${S.accentBg};` +
    `color:${S.accent};font:12px ${SANS};padding:4px 12px;cursor:pointer;`,
  command:
    `margin:0 0 6px;padding:6px 8px;white-space:pre-wrap;word-break:break-all;background:${S.control};` +
    `border:1px solid ${S.border};border-radius:6px;font:12px ${MONO};user-select:all;`,
  banner:
    "position:fixed;z-index:240;left:0;right:0;bottom:0;padding:4px 12px;text-align:center;" +
    `background:${S.unprotectedBg};color:${S.unprotectedFg};font:12px ${SANS};display:none;`,
  bannerDismiss:
    `margin-left:10px;padding:0 4px;border:none;background:transparent;color:${S.unprotectedFg};font:12px ${SANS};cursor:pointer;`,
  item: `border-top:1px solid ${S.border};padding:8px 0;`,
  error: `margin:0 0 10px;color:${S.notice};`,
});

/** One status line about the gate or an agent's boundary, in a Settings
 *  card: its own size, family and colour, whatever the card inherits. */
export function secureStatusCss(tone: "plain" | "ok" | "warn" | "notice"): string {
  const color = tone === "ok" ? S.ok : tone === "warn" ? S.warn : tone === "notice" ? S.notice : S.muted;
  return `font:12px ${SANS};color:${color};line-height:1.45;padding:2px 0 6px;`;
}

/** An agent tool's separate-user verdict on its row in Settings ▸ Agents:
 *  green when the account is a real boundary, amber when it is not. */
export function secureAccountCheckCss(passed: boolean | null): string {
  const color = passed === null ? S.muted : passed ? S.ok : S.warn;
  return (
    "flex:1 1 auto;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" +
    `color:${color};font:12px ${MONO};`
  );
}

/** An agent tool's launch protection on its row in Settings ▸ Agents
 *  ("protected by the tool's permissions", "not protected", …). */
export const SECURE_PROTECTION_CSS =
  "flex:1 1 auto;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" +
  `color:${S.muted};font:12px ${MONO};`;

/** The verdict line at the top of the account check report in the agent
 *  tool editor. */
export function secureAccountSummaryCss(passed: boolean): string {
  return `font:11px ${SANS};line-height:1.45;color:${passed ? S.ok : S.warn};`;
}

/** The rail's "held" marker on a pane whose deliveries wait for the person. */
export const SECURE_HELD_CHIP_CSS =
  `flex:none;color:${S.heldFg};font:10px ${MONO};border:1px solid ${S.heldBorder};` +
  "border-radius:3px;padding:0 3px;line-height:14px;white-space:nowrap;";

/** The credential broker's approval window: the readable ask, its kind tag
 *  (the warning tone for delete, force, merge and admin calls), the
 *  unverified reason an agent gave, the folded exact call, the scope step of
 *  "always" and its loosening warning. */
export const SECURE_BROKER = Object.freeze({
  box:
    `min-width:320px;max-width:600px;width:100%;max-height:85vh;overflow-y:auto;box-sizing:border-box;` +
    `background:${S.surface};border:1px solid ${S.border};border-radius:8px;box-shadow:0 8px 32px ${S.shadow};` +
    `padding:18px 20px 14px;color:${S.text};font:13px ${SANS};line-height:1.5;outline:none;`,
  /** The plain sentence, ordinary or highlighted. */
  say: `margin:0 0 8px;font:600 15px ${SANS};color:${S.title};word-break:break-word;`,
  sayWarn: `margin:0 0 8px;font:600 15px ${SANS};color:${S.warn};word-break:break-word;`,
  tag:
    `display:inline-block;margin:0 8px 0 0;padding:0 6px;border:1px solid ${S.accentBorder};border-radius:3px;` +
    `background:${S.accentBg};color:${S.accent};font:11px ${MONO};line-height:16px;vertical-align:middle;`,
  tagWarn:
    `display:inline-block;margin:0 8px 0 0;padding:0 6px;border:1px solid ${S.warn};border-radius:3px;` +
    `background:${S.unprotectedBg};color:${S.warn};font:11px ${MONO};line-height:16px;vertical-align:middle;`,
  meta: `margin:0 0 6px;font:12px ${SANS};color:${S.muted};word-break:break-word;`,
  line: `margin:0 0 8px;font:13px ${SANS};color:${S.text};word-break:break-word;`,
  /** "The agent says (unverified)": its own colour and a border, so it never
   *  reads like the app's own description. */
  agentLabel: `margin:0 0 2px;font:italic 12px ${SANS};color:${S.notice};`,
  agentText:
    `margin:0 0 10px;padding:4px 8px;border-left:2px solid ${S.notice};white-space:pre-wrap;` +
    `word-break:break-word;font:italic 12px ${SANS};color:${S.text};`,
  guess: `margin:0 0 8px;font:12px ${SANS};color:${S.notice};`,
  details: `margin:0 0 12px;font:12px ${SANS};color:${S.muted};`,
  summary: `cursor:pointer;font:12px ${SANS};color:${S.muted};`,
  exact:
    `margin:6px 0 0;padding:6px 8px;white-space:pre-wrap;word-break:break-all;background:${S.sunken};` +
    `border:1px solid ${S.border};border-radius:6px;font:12px ${MONO};color:${S.text};user-select:all;`,
  warning:
    `margin:0 0 10px;padding:6px 8px;border:1px solid ${S.warn};border-radius:6px;background:${S.unprotectedBg};` +
    `font:12px ${SANS};color:${S.unprotectedFg};line-height:1.45;`,
  hint: `margin:0 0 10px;font:12px ${SANS};color:${S.muted};`,
  error: `margin:0 0 10px;font:12px ${SANS};color:${S.notice};word-break:break-word;`,
  row: "display:flex;flex-wrap:wrap;justify-content:flex-end;gap:8px;margin-top:6px;",
  choice: `display:flex;align-items:center;gap:8px;margin:0 0 6px;font:13px ${SANS};color:${S.text};cursor:pointer;`,
  back:
    `flex:none;width:28px;height:28px;margin:0 6px 0 -6px;padding:0;border:0;border-radius:6px;background:none;` +
    `color:${S.muted};font:600 17px ${SANS};line-height:1;cursor:pointer;`,
  header: "display:flex;align-items:center;margin:0 0 8px;",
  title: `font:600 14px ${SANS};color:${S.title};`,
  preview:
    `margin:0 0 10px;padding:6px 8px;border:1px solid ${S.border};border-radius:6px;background:${S.sunken};` +
    `font:13px ${SANS};color:${S.text};word-break:break-word;`,
  previewRule: `margin:4px 0 0;font:12px ${MONO};color:${S.muted};white-space:pre-wrap;word-break:break-all;`,
});

/** The review page of agent tools an agent proposed: the page itself, the
 *  callouts that lead it, one card per tool and its fields. */
export const SECURE_PROPOSAL = Object.freeze({
  page:
    "position:fixed;top:0;right:0;bottom:0;left:0;z-index:60;flex-direction:column;overflow:hidden;" +
    `background:${S.surface};color:${S.text};font:13px ${SANS};line-height:1.5;outline:none;`,
  header: `flex:none;display:flex;align-items:center;gap:8px;padding:12px 26px 8px;border-bottom:1px solid ${S.border};`,
  pageTitle: `min-width:0;font:600 15px ${SANS};color:${S.title};`,
  arrow:
    "flex:none;display:inline-flex;align-items:center;justify-content:center;width:28px;height:28px;margin:0;padding:0;" +
    `border:0;border-radius:6px;background:none;color:${S.muted};font:600 17px ${SANS};line-height:1;cursor:pointer;`,
  body: `flex:1;min-height:0;overflow:auto;padding:12px 32px 24px;color:${S.text};font:13px ${SANS};`,
  calloutTitle: `margin:0 0 4px;font:600 13px ${SANS};color:${S.unprotectedFg};overflow-wrap:anywhere;`,
  calloutList: "margin:0;padding:0 0 0 18px;",
  callout: `font:13px ${SANS};color:${S.unprotectedFg};line-height:1.5;overflow-wrap:anywhere;`,
  card: `margin:0 0 12px;padding:10px 12px;border:1px solid ${S.border};border-radius:8px;background:${S.sunken};`,
  cardOut: `margin:0 0 12px;padding:10px 12px;border:1px dashed ${S.border};border-radius:8px;background:${S.surface};`,
  cardHead: "display:flex;flex-wrap:wrap;align-items:center;gap:8px;margin:0 0 8px;",
  values: "display:flex;flex-direction:column;gap:2px;margin:2px 0;",
  value:
    `min-height:16px;padding:0 4px;border-left:2px solid ${S.border};background:${S.control};` +
    `font:12px ${MONO};color:${S.title};${WRAP}`,
  note:
    `display:block;width:100%;box-sizing:border-box;min-height:56px;resize:vertical;margin:0 0 8px;padding:6px 8px;` +
    `border:1px solid ${S.controlBorder};border-radius:6px;background:${S.control};color:${S.text};font:13px ${SANS};`,
  actions: "display:flex;flex-wrap:wrap;gap:8px;margin:0 0 8px;",
});
