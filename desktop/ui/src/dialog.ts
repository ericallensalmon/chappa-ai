// In-app modal dialogs. Replaces `window.confirm` / `window.prompt`
// at the three App seams: closing a running terminal, the project trust gate,
// and "Add project…".
//
// Why: a webview's native dialog is chrome we do not own — it renders the
// origin ("localhost:5173 says"), it ignores the app palette, and on the Tauri
// build it is a platform box bolted onto a frameless window. the
// host verification named it exactly: "we still get the ugly message".
//
// House conventions, same as search.ts / settings_pane.ts: module-level CSS
// string consts applied via `style.cssText`, the class owns its DOM, and every
// listener it installs comes back off when it resolves. Each call builds a
// fresh overlay and tears it down on resolve — there is no retained instance,
// so a dialog can never leak a stale listener into the next one.
//
// Keyboard contract: Enter = OK/submit, Escape = cancel, backdrop press =
// cancel. The confirm focuses its OK button, the prompt focuses (and selects)
// its input, so the very first keystroke lands where it should.

import { SECURE_DIALOG } from "./security_palette";
import { TRUST_LINE_CAP, renderTrustPrompt, type TrustModel } from "./trust_prompt";

const BACKDROP_CSS =
  "position:fixed;top:0;right:0;bottom:0;left:0;z-index:200;display:flex;align-items:center;" +
  "justify-content:center;padding:24px;box-sizing:border-box;background:var(--ui-backdrop);";
const BOX_CSS =
  "min-width:320px;max-width:560px;width:100%;max-height:80vh;overflow-y:auto;box-sizing:border-box;" +
  "background:var(--ui-bg-menu);border:1px solid var(--ui-border);border-radius:var(--ui-radius-lg);" +
  "box-shadow:0 8px 32px var(--ui-shadow-strong);padding:18px 20px 14px;color:var(--ui-text);" +
  "font:var(--ui-size-body) var(--ui-font-sans);";
// `pre-wrap`: the trust gate passes a multi-line command list and every line
// break in it is meaningful. Monospace, because those lines are command lines.
const MESSAGE_CSS =
  "margin:0 0 14px;white-space:pre-wrap;line-height:1.5;font:var(--ui-size-body) var(--ui-font-mono);" +
  "color:var(--ui-text);word-break:break-word;";
const INPUT_CSS =
  "width:100%;box-sizing:border-box;margin:0 0 14px;background:var(--ui-bg);color:var(--ui-text);" +
  "border:1px solid var(--ui-border);border-radius:var(--ui-radius-sm);padding:5px 8px;font:var(--ui-size-body) var(--ui-font-mono);" +
  "outline:none;";
const BUTTON_ROW_CSS = "display:flex;justify-content:flex-end;gap:8px;";
// Form rows (the add-project dialog). Same palette/type as the prompt;
// the label is the only new element type.
const FIELD_LABEL_CSS =
  "display:block;margin:0 0 4px;font:var(--ui-size-caption) var(--ui-font-mono);color:var(--ui-text-faint);letter-spacing:.06em;";
const FIELD_ROW_CSS = "display:flex;align-items:center;gap:8px;margin:0 0 14px;";
const BROWSE_BTN_CSS =
  "flex:none;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text-muted);" +
  "font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;padding:5px 12px;";
const CANCEL_BTN_CSS =
  "border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-md);background:var(--ui-bg-control);color:var(--ui-text-muted);" +
  "font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;padding:5px 14px;";
const OK_BTN_CSS =
  "border:1px solid var(--ui-accent-border);border-radius:var(--ui-radius-md);background:var(--ui-bg-selected);color:var(--ui-accent);" +
  "font:var(--ui-size-body) var(--ui-font-sans);cursor:pointer;padding:5px 14px;";

export interface ConfirmDialogOptions {
  /** Label on the affirmative button. Defaults to "OK". */
  okLabel?: string;
  /** Label on the negative button. Defaults to "Cancel". */
  cancelLabel?: string;
  /** For a prompt the user did not ask for (one that can pop up while they
   *  are typing into a terminal): the negative button takes focus and Enter
   *  only confirms when the affirmative button itself is focused, so a
   *  keystroke already in flight answers "no", never "yes". */
  safeDefault?: boolean;
  /** Where the overlay attaches. Defaults to document.body. */
  container?: HTMLElement;
}

export interface PromptDialogOptions {
  /** Placeholder text for the input. */
  placeholder?: string;
  /** Pre-filled value. */
  value?: string;
  /** Label on the affirmative button. Defaults to "OK". */
  okLabel?: string;
  /** Where the overlay attaches. Defaults to document.body. */
  container?: HTMLElement;
}

/** The pieces every dialog shares: backdrop, box, message, button row. */
interface Shell {
  wrap: HTMLDivElement;
  box: HTMLDivElement;
  buttons: HTMLDivElement;
  ok: HTMLButtonElement;
  cancel: HTMLButtonElement;
}

/**
 * `secure`: the dialog asks for trust or confirms something that cannot be
 * taken back (every confirm, trust and choice dialog), so it draws with the
 * fixed security palette that no theme reaches. Forms and prompts follow the
 * theme.
 */
function buildShell(message: string, okLabel: string, secure = false): Shell {
  const wrap = document.createElement("div");
  wrap.className = "chappa-dialog-backdrop";
  wrap.style.cssText = secure ? SECURE_DIALOG.backdrop : BACKDROP_CSS;

  const box = document.createElement("div");
  box.className = "chappa-dialog";
  box.style.cssText = secure ? SECURE_DIALOG.box : BOX_CSS;
  box.setAttribute("role", "dialog");
  box.setAttribute("aria-modal", "true");

  const text = document.createElement("div");
  text.className = "chappa-dialog-message";
  text.style.cssText = secure ? SECURE_DIALOG.message : MESSAGE_CSS;
  text.textContent = message;

  const buttons = document.createElement("div");
  buttons.style.cssText = BUTTON_ROW_CSS;
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.className = "chappa-dialog-cancel";
  cancel.textContent = "Cancel";
  cancel.style.cssText = secure ? SECURE_DIALOG.cancel : CANCEL_BTN_CSS;
  const ok = document.createElement("button");
  ok.type = "button";
  ok.className = "chappa-dialog-ok";
  ok.textContent = okLabel;
  ok.style.cssText = secure ? SECURE_DIALOG.ok : OK_BTN_CSS;
  buttons.append(cancel, ok);

  box.append(text, buttons);
  wrap.appendChild(box);
  return { wrap, box, buttons, ok, cancel };
}

/** An open dialog, in the order they opened (the last one is on top). */
interface OpenDialog {
  box: HTMLElement;
  /** The dialog this one was opened from, if any: it closes with it. */
  parent: OpenDialog | null;
  /** Close it with its cancel answer. */
  dismiss: () => void;
}

const openDialogs: OpenDialog[] = [];
/** The base layer of every dialog; each open one above it sits one higher,
 *  so the newest is always on top whatever order things resolve in. Kept
 *  below the security-key gate's own layer. */
const DIALOG_LAYER = 200;
const DIALOG_LAYER_MAX = 239;

/** Forget dialogs whose overlay was taken out without being answered. */
function pruneDetached(): void {
  for (let i = openDialogs.length - 1; i >= 0; i--) {
    if (!openDialogs[i].box.parentNode?.parentNode) openDialogs.splice(i, 1);
  }
}

/** The newest dialog on screen. One whose container left the page does
 *  not count: it must not keep the keyboard from the ones still shown. */
function topOnScreen(): OpenDialog | undefined {
  for (let i = openDialogs.length - 1; i >= 0; i--) {
    if (openDialogs[i].box.isConnected) return openDialogs[i];
  }
  return undefined;
}

/** How many in-app dialogs are on screen. */
export function openDialogCount(): number {
  pruneDetached();
  return openDialogs.filter((d) => d.box.isConnected).length;
}

/**
 * Mount `shell`, wire the shared dismissal (OK/Cancel buttons, Enter/Escape,
 * backdrop press) and hand back a `settle` that resolves exactly once, removes
 * the overlay and every listener, and restores the previously focused element.
 *
 * Dialogs stack: the newest is drawn on top and only the top one answers the
 * keyboard. A dialog opened by an action inside another (focus was in it)
 * is its child: drawn above it, and closed when it closes.
 */
function mount<T>(
  shell: Shell,
  container: HTMLElement,
  resolve: (value: T) => void,
  onEnter: () => T,
  cancelled: T,
  /** Gate on the affirmative action only. `false` makes OK/Enter a
   *  no-op — the dialog STAYS open. Escape and the backdrop still cancel: a
   *  dialog you cannot leave would be worse than the empty value it refuses. */
  canSubmit: () => boolean = () => true,
  /** Whether a document-level Enter submits (true) or cancels (false). */
  enterSubmits: () => boolean = () => true,
  /** Aborting it closes the dialog with its cancel answer (a newer prompt
   *  replaced it). */
  signal?: AbortSignal,
): (value: T) => void {
  const previous = document.activeElement as HTMLElement | null;
  let done = false;
  const parent =
    [...openDialogs].reverse().find((d) => previous instanceof Node && d.box.contains(previous)) ?? null;
  const me: OpenDialog = { box: shell.box, parent, dismiss: () => settle(cancelled) };

  const settle = (value: T): void => {
    if (done) return;
    done = true;
    document.removeEventListener("keydown", onKeydown, true);
    signal?.removeEventListener("abort", onAbort);
    const at = openDialogs.indexOf(me);
    if (at >= 0) openDialogs.splice(at, 1);
    // What this dialog opened goes with it.
    for (const child of openDialogs.filter((d) => d.parent === me)) child.dismiss();
    shell.wrap.remove();
    if (previous && previous.isConnected) previous.focus();
    resolve(value);
  };
  function onAbort(): void {
    settle(cancelled);
  }

  const enterActivates = (): boolean => {
    const el = document.activeElement;
    return el instanceof HTMLElement && el.dataset.enterClicks === "true" && shell.box.contains(el);
  };

  function onKeydown(e: KeyboardEvent): void {
    // Only the dialog on top answers keys: an Escape meant for it must not
    // also cancel the one under it.
    if (shell.box.isConnected && topOnScreen() !== me) return;
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      settle(cancelled);
    } else if (e.key === "Enter" && e.target instanceof HTMLTextAreaElement) {
      // The command editor's glob list is a textarea — Enter there
      // is a newline, not a submit (the OK button still submits).
      return;
    } else if (e.key === "Enter" && enterActivates()) {
      // A control inside the dialog that Enter works like a click on (the
      // trust list's fold toggles): it acts, the dialog stays open.
      e.preventDefault();
      e.stopPropagation();
      (document.activeElement as HTMLElement).click();
    } else if (e.key === "Enter") {
      e.preventDefault();
      e.stopPropagation();
      if (!enterSubmits()) settle(cancelled);
      else if (canSubmit()) settle(onEnter());
    }
  }

  shell.ok.addEventListener("click", () => {
    if (canSubmit()) settle(onEnter());
  });
  shell.cancel.addEventListener("click", () => settle(cancelled));
  // Backdrop press only — a press that starts on the box (a drag across the
  // message text that ends outside) must not cancel.
  shell.wrap.addEventListener("mousedown", (e) => {
    if (e.target === shell.wrap) settle(cancelled);
  });
  // Capture phase, on the document: Escape must reach this before the settings
  // pane's own capture-phase Escape handler closes the view under the dialog.
  document.addEventListener("keydown", onKeydown, true);
  if (signal?.aborted) {
    // Replaced before it could show: it never opens.
    done = true;
    document.removeEventListener("keydown", onKeydown, true);
    resolve(cancelled);
    return settle;
  }
  signal?.addEventListener("abort", onAbort, { once: true });
  pruneDetached();
  openDialogs.push(me);
  container.appendChild(shell.wrap);
  const below = openDialogs.filter((d) => d !== me && d.box.isConnected).length;
  shell.wrap.style.zIndex = String(Math.min(DIALOG_LAYER + below, DIALOG_LAYER_MAX));
  return settle;
}

/**
 * Modal yes/no. Resolves true on OK (click or Enter), false on Cancel,
 * Escape or a backdrop press. `message` renders with its line breaks intact.
 */
export function confirmDialog(
  message: string,
  opts: ConfirmDialogOptions = {},
): Promise<boolean> {
  return new Promise<boolean>((resolve) => {
    const shell = buildShell(message, opts.okLabel ?? "OK", true);
    if (opts.cancelLabel) shell.cancel.textContent = opts.cancelLabel;
    const enterSubmits = opts.safeDefault
      ? () => document.activeElement === shell.ok
      : () => true;
    mount<boolean>(
      shell,
      opts.container ?? document.body,
      resolve,
      () => true,
      false,
      () => true,
      enterSubmits,
    );
    if (opts.safeDefault) shell.cancel.focus();
    else shell.ok.focus();
  });
}

// --- approval dialogs ------------------------------------------------

export { TRUST_LINE_CAP };
export type { TrustModel };

export interface TrustDialogOptions {
  /** Label on the affirmative button. Defaults to "Run". */
  okLabel?: string;
  /** Label on the negative button. Defaults to "Cancel". */
  cancelLabel?: string;
  /** Characters a line shows before it folds. Defaults to {@link TRUST_LINE_CAP}. */
  lineCap?: number;
  /** Where the overlay attaches. Defaults to document.body. */
  container?: HTMLElement;
  /** Aborted when a prompt for newer content replaces this one: the dialog
   *  closes and answers false. */
  signal?: AbortSignal;
  /** A line above the list, e.g. that the file changed again while the
   *  previous prompt was open. */
  notice?: string;
}

/**
 * The trust prompt: a question, then what the trust covers, drawn by the
 * one trust renderer ({@link renderTrustPrompt}). Resolves true only on an
 * explicit affirmative answer.
 *
 * It is built so the list cannot hide anything from the person approving
 * it: Cancel has focus and a stray Enter cancels (the prompt opens on its
 * own, possibly mid-typing); every value is text, with control characters
 * and line breaks shown as glyphs, so a value cannot pad the next entry out
 * of view; an over-long line shows how many characters it folds and
 * unfolds on a click; the buttons sit outside the scrolling list; and the
 * affirmative button stays disabled until the list has been scrolled to its
 * end (at once when it fits).
 */
export function trustDialog(message: string, model: TrustModel, opts: TrustDialogOptions = {}): Promise<boolean> {
  return new Promise<boolean>((resolve) => {
    const shell = buildShell(message, opts.okLabel ?? "Run", true);
    shell.box.style.cssText = SECURE_DIALOG.approvalBox;
    shell.box.classList.add("chappa-trust-dialog");
    if (opts.cancelLabel) shell.cancel.textContent = opts.cancelLabel;

    const list = document.createElement("div");
    list.className = "chappa-trust-list";
    list.style.cssText = SECURE_DIALOG.approvalList;
    // Focusable, so the list scrolls from the keyboard too.
    list.tabIndex = 0;
    const hint = document.createElement("div");
    hint.className = "chappa-trust-hint";
    hint.style.cssText = SECURE_DIALOG.approvalHint;
    hint.textContent = `Scroll to the end of the list to enable ${opts.okLabel ?? "Run"}.`;

    let seenEnd = false;
    const check = (): void => {
      if (!seenEnd && list.scrollTop + list.clientHeight >= list.scrollHeight - 2) seenEnd = true;
      shell.ok.disabled = !seenEnd;
      // Show the lock, not just enforce it: a button that looks live but
      // ignores clicks reads as broken.
      shell.ok.style.opacity = seenEnd ? "" : "0.45";
      shell.ok.style.cursor = seenEnd ? "pointer" : "not-allowed";
      hint.style.display = seenEnd ? "none" : "";
    };
    list.append(...renderTrustPrompt(model, { cap: opts.lineCap ?? TRUST_LINE_CAP, onExpand: check }));
    list.addEventListener("scroll", check);
    if (opts.notice) {
      const notice = document.createElement("div");
      notice.className = "chappa-trust-notice";
      notice.setAttribute("role", "status");
      notice.style.cssText = SECURE_DIALOG.approvalHint;
      notice.textContent = opts.notice;
      shell.box.insertBefore(notice, shell.buttons);
    }
    shell.box.insertBefore(list, shell.buttons);
    shell.box.insertBefore(hint, shell.buttons);
    shell.ok.disabled = true;
    shell.ok.style.opacity = "0.45";
    shell.ok.style.cursor = "not-allowed";

    mount<boolean>(
      shell,
      opts.container ?? document.body,
      resolve,
      () => true,
      false,
      () => !shell.ok.disabled,
      () => document.activeElement === shell.ok,
      opts.signal,
    );
    shell.cancel.focus();
    // Measured once the box is laid out in its container.
    queueMicrotask(check);
  });
}

/** One answer of a {@link choiceDialog}. */
export interface DialogChoice<T> {
  label: string;
  value: T;
}

/**
 * Modal with one negative answer and several affirmative ones, for a prompt
 * the user did not ask for: the negative button has focus, and Enter, Escape
 * and a backdrop press all answer it unless an affirmative button itself is
 * focused. Resolves the chosen value.
 */
export function choiceDialog<T>(
  message: string,
  cancel: DialogChoice<T>,
  choices: DialogChoice<T>[],
  opts: { container?: HTMLElement } = {},
): Promise<T> {
  return new Promise<T>((resolve) => {
    const last = choices[choices.length - 1];
    const shell = buildShell(message, last.label, true);
    shell.cancel.textContent = cancel.label;
    const extra = choices.slice(0, -1).map((c) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "chappa-dialog-choice";
      b.textContent = c.label;
      b.style.cssText = SECURE_DIALOG.ok;
      shell.buttons.insertBefore(b, shell.ok);
      return { button: b, value: c.value };
    });
    const all = [...extra, { button: shell.ok, value: last.value }];
    const focused = (): T | undefined => all.find((c) => c.button === document.activeElement)?.value;
    const settle = mount<T>(
      shell,
      opts.container ?? document.body,
      resolve,
      () => focused() ?? last.value,
      cancel.value,
      () => true,
      () => focused() !== undefined,
    );
    for (const c of extra) c.button.addEventListener("click", () => settle(c.value));
    shell.cancel.focus();
  });
}

/**
 * Modal single-line prompt. Resolves the typed string on OK/Enter (verbatim,
 * exactly like `window.prompt` — the caller decides what an empty string
 * means) and null on Cancel, Escape or a backdrop press.
 */
export function promptDialog(
  message: string,
  opts: PromptDialogOptions = {},
): Promise<string | null> {
  return new Promise<string | null>((resolve) => {
    const shell = buildShell(message, opts.okLabel ?? "OK");
    const input = document.createElement("input");
    input.type = "text";
    input.className = "chappa-dialog-input";
    input.spellcheck = false;
    input.style.cssText = INPUT_CSS;
    if (opts.placeholder) input.placeholder = opts.placeholder;
    input.value = opts.value ?? "";
    shell.box.insertBefore(input, shell.buttons);
    mount<string | null>(
      shell,
      opts.container ?? document.body,
      resolve,
      () => input.value,
      null,
    );
    input.focus();
    input.select();
  });
}

// --- add-project form dialog --------------------------------------

/** The one split discipline for both path helpers: trim, strip trailing
 *  separators, find the LAST separator of either flavor. */
function splitPath(path: string): { trimmed: string; cut: number } {
  const trimmed = path.trim().replace(/[\\/]+$/, "");
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return { trimmed, cut };
}

/**
 * The trailing path segment of `path`, for both separators — the DEFAULT
 * project name. Trailing separators are stripped first so `C:\code\chappa-ai\` and
 * `C:\code\chappa-ai` name the same project; a path that is nothing but separators
 * (or a bare drive root) has no basename to offer and answers "".
 */
export function folderBaseName(path: string): string {
  const { trimmed, cut } = splitPath(path);
  const base = cut >= 0 ? trimmed.slice(cut + 1) : trimmed;
  // A bare Windows drive root ("C:") is a location, not a project name.
  return /^[A-Za-z]:$/.test(base) ? "" : base;
}

/**
 * The parent directory of `path`, or null when there is none to name — the
 * other half of {@link folderBaseName}'s split discipline (App's remembered
 * browse-dir uses it).
 *
 * The boundary regime is where the naive `slice(0, cut)` went wrong:
 * - `C:\chappa-ai` → `C:\`, WITH the separator. The bare `C:` is a drive-RELATIVE
 *   path (it resolves against that drive's per-process CWD), so a picker
 *   seeded with it opens somewhere arbitrary.
 * - `/chappa-ai` → `/` (decided): the filesystem root IS the parent, and unlike
 *   `C:` it is already absolute.
 * - a relative name (`chappa-ai`), a bare drive (`C:`) or a bare root (`/`) has no
 *   parent to name → null.
 */
export function parentDirectory(path: string): string | null {
  const { trimmed, cut } = splitPath(path);
  if (cut < 0) return null; // relative name, bare drive, or a root trimmed to ""
  const sep = trimmed[cut];
  const parent = trimmed.slice(0, cut);
  if (parent === "") return sep; // "/chappa-ai" → "/"
  if (/^[A-Za-z]:$/.test(parent)) return parent + sep; // "C:\chappa-ai" → "C:\"
  return parent;
}

export interface AddProjectDialogOptions {
  /**
   * The native folder picker, or null for none. "The picker must
   * never be reachable outside Tauri (inTauri guard — the plain-browser dev
   * page falls back to the typed-path field only)" — so a null `browse` omits
   * the Browse… button entirely rather than rendering a dead one.
   */
  browse?: (() => Promise<string | null>) | null;
  /** Where the overlay attaches. Defaults to document.body. */
  container?: HTMLElement;
}

/** What the add-project modal answers on Add. `path` is non-empty. `name` is
 *  the user's EXPLICIT choice (non-empty) — or null when the field was never
 *  edited: the auto-filled value was only a visual preview, and Rust owns the
 *  default (the project file's `name:`, then the folder basename).
 */
export interface AddProjectAnswer {
  path: string;
  name: string | null;
}

/**
 * The "＋ Add project…" modal: a path field (+ optional Browse…) and a name
 * field. Resolves `{path, name}` on Add and null on Cancel/Escape/backdrop.
 *
 * The name field AUTO-FILLS from the path's folder name and keeps tracking it
 * — until the user types in it. That is the exact complaint: "a NAME
 * field that auto-fills with the folder name once a path is present but stays
 * user-editable (this is the 'uses the folder name' complaint — the default is
 * fine, the inability to change it is not)". Once the user edits the name it is
 * DIRTY and a later path change never overwrites it again.
 *
 * Add is refused (the dialog stays open) while either field is blank.
 */
export function addProjectDialog(
  opts: AddProjectDialogOptions = {},
): Promise<AddProjectAnswer | null> {
  return new Promise<AddProjectAnswer | null>((resolve) => {
    const shell = buildShell("Add project", "Add");

    const pathLabel = document.createElement("label");
    pathLabel.style.cssText = FIELD_LABEL_CSS;
    pathLabel.textContent = "PROJECT DIRECTORY";
    const pathRow = document.createElement("div");
    pathRow.style.cssText = FIELD_ROW_CSS;
    const pathInput = document.createElement("input");
    pathInput.type = "text";
    pathInput.className = "chappa-dialog-path";
    pathInput.spellcheck = false;
    pathInput.placeholder = "C:\\path\\to\\project";
    // The shared INPUT_CSS carries the prompt's bottom margin; the row owns
    // spacing here, so the field itself must not add a second gap.
    pathInput.style.cssText = INPUT_CSS + "margin:0;";
    pathRow.appendChild(pathInput);

    const nameLabel = document.createElement("label");
    nameLabel.style.cssText = FIELD_LABEL_CSS;
    nameLabel.textContent = "NAME";
    const nameInput = document.createElement("input");
    nameInput.type = "text";
    nameInput.className = "chappa-dialog-name";
    nameInput.spellcheck = false;
    nameInput.placeholder = "folder name";
    nameInput.style.cssText = INPUT_CSS;

    /** True once the user typed in the name field: the path stops driving it.
     *  Until then the auto-filled name is a PREVIEW only — the answer carries
     *  `name: null` and Rust owns the default, which may differ (a project
     *  file `name:` beats the folder basename shown here). */
    let nameDirty = false;
    const syncName = (): void => {
      if (nameDirty) return;
      nameInput.value = folderBaseName(pathInput.value);
    };
    pathInput.addEventListener("input", syncName);
    nameInput.addEventListener("input", () => {
      nameDirty = true;
    });

    const answer = (): AddProjectAnswer => ({
      path: pathInput.value.trim(),
      // Untouched field = no explicit choice: null lets the Rust fallback
      // (project file name → folder basename) run instead of shadowing it
      // with the preview text.
      name: nameDirty ? nameInput.value.trim() : null,
    });
    // The gate reads the VISIBLE values (preview included): a dialog whose
    // name box shows text but whose Add stays refused would be inexplicable.
    const filled = (): boolean =>
      pathInput.value.trim() !== "" && nameInput.value.trim() !== "";
    // Disabled is the VISIBLE half of the refusal; `canSubmit` is the real
    // gate (Enter never reaches a disabled button's click handler).
    const refreshOk = (): void => {
      shell.ok.disabled = !filled();
      shell.ok.style.opacity = shell.ok.disabled ? "0.45" : "1";
    };
    // Registered AFTER syncName so the name is already synced when validity is
    // re-read.
    pathInput.addEventListener("input", refreshOk);
    nameInput.addEventListener("input", refreshOk);
    refreshOk();

    if (opts.browse) {
      const browse = opts.browse;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chappa-dialog-browse";
      btn.textContent = "Browse…";
      btn.style.cssText = BROWSE_BTN_CSS;
      btn.addEventListener("click", () => {
        // One picker at a time. The native dialog can take a beat to appear,
        // and a second click in that window would open a second picker on top
        // of the first (the backend refuses it too, but the button should not
        // even offer it). Re-enabled once the pick settles either way.
        if (btn.disabled) return;
        btn.disabled = true;
        void browse()
          .finally(() => {
            btn.disabled = false;
          })
          .then((picked) => {
            // null = the user cancelled the picker (or there is no picker: the
            // ipc wrapper answers null outside Tauri). Leave the typed path.
            if (picked === null || picked === "") return;
            pathInput.value = picked;
            // A programmatic value assignment fires no `input` event, so the
            // listeners it would have run are called by hand — name sync and
            // validity.
            syncName();
            refreshOk();
            pathInput.focus();
          })
          .catch(() => {
            // A rejected pick_directory invoke (plugin missing, transient
            // IPC failure) resolves like a cancelled pick: the typed path
            // stays, the dialog stays, and nothing surfaces as an unhandled
            // rejection.
          });
      });
      pathRow.appendChild(btn);
    }

    shell.box.insertBefore(pathLabel, shell.buttons);
    shell.box.insertBefore(pathRow, shell.buttons);
    shell.box.insertBefore(nameLabel, shell.buttons);
    shell.box.insertBefore(nameInput, shell.buttons);

    mount<AddProjectAnswer | null>(
      shell,
      opts.container ?? document.body,
      resolve,
      answer,
      null,
      filled,
    );
    pathInput.focus();
    pathInput.select();
  });
}

// --- command editor dialog ----------------------------------------

/** The `Edit command…` / `+ Add command` form. Field-for-field the chappa.yml
 *  process definition; `env` is an ORDERED list of rows (the file keeps that
 *  order), `restartWhenChanged` one glob per entry. */
export interface CommandForm {
  name: string;
  command: string;
  /** "" = project root. */
  workingDir: string;
  autoStart: boolean;
  autoRestart: boolean;
  restartWhenChanged: string[];
  env: Array<[string, string]>;
  /** What hidden output earns a notice (`notify:`); null = the app's
   *  setting. Absent in a form built without the picker. */
  notify?: "output" | "prompts" | null;
  /** Fields shown masked because they hold what looks like a credential
   *  (`command`, `env.<KEY>`). Each is read-only with a Replace field;
   *  left empty, the answer carries `UNCHANGED` and the stored value stays. */
  masked?: string[];
}

/** Sent for a masked field the person did not replace (matches `ipc.UNCHANGED`). */
export const UNCHANGED = "\u0001chappa:unchanged";

export interface CommandDialogOptions {
  /** Dialog heading. Defaults to "Edit command" when `initial` is set, else
   *  "Add command". */
  title?: string;
  /** Placeholder for the WORKING DIRECTORY field. Defaults to the project rule
   *  ("project root (must stay inside it)"); the workspace-command editor
   * overrides it to "absolute path (or empty for home)". */
  workdirHint?: string;
  /** Where the overlay attaches. Defaults to document.body. */
  container?: HTMLElement;
}

const CHECK_ROW_CSS =
  "display:flex;align-items:center;gap:8px;margin:0 0 10px;font:var(--ui-size-body) var(--ui-font-sans);color:var(--ui-text);";
const TEXTAREA_CSS = INPUT_CSS + "min-height:52px;resize:vertical;";
const ENV_ROW_CSS = "display:flex;align-items:center;gap:6px;margin:0 0 6px;";
const SMALL_BTN_CSS =
  "flex:none;border:1px solid var(--ui-border-control);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text-muted);" +
  "font:var(--ui-size-small) var(--ui-font-sans);cursor:pointer;padding:3px 8px;";

/**
 * The command editor. Resolves the (trimmed) form on Save/Enter and null on
 * Cancel/Escape/backdrop. Save is refused while NAME or COMMAND is blank —
 * everything else is optional. Env rows with a blank KEY are dropped on
 * answer (a half-added row must not fail the save); the Rust side revalidates
 * all of it (name clash, working_dir containment).
 */
export function commandDialog(
  initial: CommandForm | null,
  opts: CommandDialogOptions = {},
): Promise<CommandForm | null> {
  return new Promise<CommandForm | null>((resolve) => {
    const shell = buildShell(opts.title ?? (initial ? "Edit command" : "Add command"), "Save");
    const field = (label: string, cls: string, value: string, placeholder = ""): HTMLInputElement => {
      const lab = document.createElement("label");
      lab.style.cssText = FIELD_LABEL_CSS;
      lab.textContent = label;
      const input = document.createElement("input");
      input.type = "text";
      input.className = cls;
      input.spellcheck = false;
      input.placeholder = placeholder;
      input.value = value;
      input.style.cssText = INPUT_CSS;
      shell.box.insertBefore(lab, shell.buttons);
      shell.box.insertBefore(input, shell.buttons);
      return input;
    };
    const check = (label: string, cls: string, value: boolean): HTMLInputElement => {
      const row = document.createElement("label");
      row.style.cssText = CHECK_ROW_CSS;
      const box = document.createElement("input");
      box.type = "checkbox";
      box.className = cls;
      box.checked = value;
      row.append(box, label);
      shell.box.insertBefore(row, shell.buttons);
      return box;
    };

    const masked = new Set(initial?.masked ?? []);
    /** A masked value stays read-only; the field after it replaces it. */
    const lockMasked = (input: HTMLInputElement): void => {
      input.readOnly = true;
      input.classList.add("chappa-cmd-masked");
      input.title = "Looks like a credential written inline; shown masked. Type a new value below to replace it.";
      input.style.opacity = "0.7";
    };
    const nameInput = field("NAME", "chappa-cmd-name", initial?.name ?? "", "e.g. dev server");
    const commandInput = field("COMMAND", "chappa-cmd-command", initial?.command ?? "", "npm run dev");
    const commandMasked = masked.has("command");
    const commandReplace = commandMasked
      ? field("REPLACE COMMAND", "chappa-cmd-command-replace", "", "leave empty to keep the current command")
      : null;
    if (commandMasked) lockMasked(commandInput);
    const workdirInput = field(
      "WORKING DIRECTORY",
      "chappa-cmd-workdir",
      initial?.workingDir ?? "",
      opts.workdirHint ?? "project root (must stay inside it)",
    );
    const autoStart = check("auto_start — run when the project opens", "chappa-cmd-autostart", initial?.autoStart ?? true);
    const autoRestart = check("auto_restart — respawn on exit", "chappa-cmd-autorestart", initial?.autoRestart ?? false);

    // Display only: which hidden output marks the command in the sidebar.
    const notifyLabel = document.createElement("label");
    notifyLabel.style.cssText = FIELD_LABEL_CSS;
    notifyLabel.textContent = "ACTIVITY NOTICE";
    const notify = document.createElement("select");
    notify.className = "chappa-cmd-notify";
    notify.style.cssText = INPUT_CSS;
    for (const [value, label] of [
      ["", "App setting"],
      ["prompts", "Prompts — a bell, a notification, blocked, or an error exit"],
      ["output", "Any output while hidden"],
    ]) {
      const opt = document.createElement("option");
      opt.value = value;
      opt.textContent = label;
      notify.appendChild(opt);
    }
    notify.value = initial?.notify ?? "";
    shell.box.insertBefore(notifyLabel, shell.buttons);
    shell.box.insertBefore(notify, shell.buttons);

    const globLabel = document.createElement("label");
    globLabel.style.cssText = FIELD_LABEL_CSS;
    globLabel.textContent = "RESTART WHEN CHANGED (one glob per line)";
    const globs = document.createElement("textarea");
    globs.className = "chappa-cmd-globs";
    globs.spellcheck = false;
    globs.placeholder = "src/**/*.py";
    globs.style.cssText = TEXTAREA_CSS;
    globs.value = (initial?.restartWhenChanged ?? []).join("\n");
    shell.box.insertBefore(globLabel, shell.buttons);
    shell.box.insertBefore(globs, shell.buttons);

    const envLabel = document.createElement("label");
    envLabel.style.cssText = FIELD_LABEL_CSS;
    envLabel.textContent = "ENV";
    const envRows = document.createElement("div");
    envRows.className = "chappa-cmd-env";
    const addEnvRow = (key: string, value: string, isMasked = false): void => {
      const row = document.createElement("div");
      row.className = "chappa-cmd-env-row";
      row.style.cssText = ENV_ROW_CSS;
      const k = document.createElement("input");
      k.type = "text";
      k.className = "chappa-cmd-env-key";
      k.spellcheck = false;
      k.placeholder = "NAME";
      k.value = key;
      k.style.cssText = INPUT_CSS + "margin:0;flex:1 1 40%;";
      const v = document.createElement("input");
      v.type = "text";
      v.className = "chappa-cmd-env-value";
      v.spellcheck = false;
      v.placeholder = "value";
      v.value = value;
      v.style.cssText = INPUT_CSS + "margin:0;flex:1 1 60%;";
      const rm = document.createElement("button");
      rm.type = "button";
      rm.className = "chappa-cmd-env-remove";
      rm.textContent = "×";
      rm.title = "Remove variable";
      rm.style.cssText = SMALL_BTN_CSS;
      rm.addEventListener("click", () => row.remove());
      row.append(k, v, rm);
      if (isMasked) {
        lockMasked(v);
        k.readOnly = true;
        row.classList.add("chappa-cmd-env-masked");
        const replace = document.createElement("input");
        replace.type = "text";
        replace.className = "chappa-cmd-env-replace";
        replace.spellcheck = false;
        replace.placeholder = "replace";
        replace.style.cssText = INPUT_CSS + "margin:0;flex:1 1 40%;";
        row.insertBefore(replace, rm);
      }
      envRows.appendChild(row);
      return;
    };
    for (const [k, v] of initial?.env ?? []) addEnvRow(k, v, masked.has(`env.${k}`));
    const envAdd = document.createElement("button");
    envAdd.type = "button";
    envAdd.className = "chappa-cmd-env-add";
    envAdd.textContent = "+ Add variable";
    envAdd.style.cssText = SMALL_BTN_CSS + "margin:0 0 14px;";
    envAdd.addEventListener("click", () => {
      addEnvRow("", "");
      const keys = envRows.querySelectorAll<HTMLInputElement>(".chappa-cmd-env-key");
      keys[keys.length - 1]?.focus();
    });
    shell.box.insertBefore(envLabel, shell.buttons);
    shell.box.insertBefore(envRows, shell.buttons);
    shell.box.insertBefore(envAdd, shell.buttons);

    const answer = (): CommandForm => {
      const env: Array<[string, string]> = [];
      for (const row of envRows.querySelectorAll<HTMLElement>(".chappa-cmd-env-row")) {
        const k = row.querySelector<HTMLInputElement>(".chappa-cmd-env-key")!.value.trim();
        const replace = row.querySelector<HTMLInputElement>(".chappa-cmd-env-replace");
        // A masked value never goes back as its mask: kept, or replaced.
        const v = replace
          ? replace.value === ""
            ? UNCHANGED
            : replace.value
          : row.querySelector<HTMLInputElement>(".chappa-cmd-env-value")!.value;
        if (k !== "") env.push([k, v]);
      }
      const command = commandReplace
        ? commandReplace.value.trim() === ""
          ? UNCHANGED
          : commandReplace.value.trim()
        : commandInput.value.trim();
      return {
        name: nameInput.value.trim(),
        command,
        workingDir: workdirInput.value.trim(),
        autoStart: autoStart.checked,
        autoRestart: autoRestart.checked,
        restartWhenChanged: globs.value
          .split("\n")
          .map((g) => g.trim())
          .filter((g) => g !== ""),
        env,
        notify: notify.value === "output" || notify.value === "prompts" ? notify.value : null,
      };
    };
    const filled = (): boolean =>
      nameInput.value.trim() !== "" && commandInput.value.trim() !== "";
    const refreshOk = (): void => {
      shell.ok.disabled = !filled();
      shell.ok.style.opacity = shell.ok.disabled ? "0.45" : "1";
    };
    nameInput.addEventListener("input", refreshOk);
    commandInput.addEventListener("input", refreshOk);
    refreshOk();

    mount<CommandForm | null>(
      shell,
      opts.container ?? document.body,
      resolve,
      answer,
      null,
      filled,
    );
    nameInput.focus();
    nameInput.select();
  });
}

// --- fields dialog (an action that asks for values) ----------------

/** One field of {@link fieldsDialog}. */
export interface DialogField {
  name: string;
  label: string;
  /** choice: one of `options` (a select); multi: any of them (checkboxes);
   *  text: one line, at most `max` characters; number: at most `max`. */
  kind: "choice" | "multi" | "text" | "number";
  options?: { value: string; label: string }[];
  required?: boolean;
  /** What it starts with. */
  value?: unknown;
  max?: number | null;
}

export interface FieldsDialogOptions {
  okLabel?: string;
  /** Ask for a note too (refused empty when required). */
  note?: "optional" | "required" | null;
  /** Judges the values on OK: a message keeps the dialog open and is shown. */
  check?: (values: Record<string, unknown>) => string | null;
  container?: HTMLElement;
}

export interface FieldsAnswer {
  /** Per field: the chosen value, the chosen values, the text, the number
   *  (NaN when what was typed is not one), or null when left empty. */
  values: Record<string, unknown>;
  note: string | null;
}

const ERROR_CSS = "margin:-6px 0 12px;font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-danger);";

/**
 * Modal form: `message`, then one control per field, then the note when
 * asked. Resolves the values on OK (only once `check` passes and a required
 * note is given) and null on Cancel, Escape or a backdrop press.
 */
export function fieldsDialog(message: string, fields: DialogField[], opts: FieldsDialogOptions = {}): Promise<FieldsAnswer | null> {
  return new Promise<FieldsAnswer | null>((resolve) => {
    const shell = buildShell(message, opts.okLabel ?? "OK");
    const readers: Array<[string, () => unknown]> = [];
    const place = (el: HTMLElement): void => {
      shell.box.insertBefore(el, shell.buttons);
    };
    const label = (text: string): void => {
      const lab = document.createElement("label");
      lab.style.cssText = FIELD_LABEL_CSS;
      lab.textContent = text;
      place(lab);
    };
    let first: HTMLElement | null = null;
    for (const f of fields) {
      label(f.required ? `${f.label} *` : f.label);
      if (f.kind === "choice") {
        const select = document.createElement("select");
        select.className = "chappa-dialog-field";
        select.dataset.name = f.name;
        select.style.cssText = INPUT_CSS;
        const blank = document.createElement("option");
        blank.value = "";
        blank.textContent = f.required ? "(choose one)" : "(none)";
        select.appendChild(blank);
        for (const o of f.options ?? []) {
          const opt = document.createElement("option");
          opt.value = o.value;
          opt.textContent = o.label;
          select.appendChild(opt);
        }
        select.value = typeof f.value === "string" ? f.value : "";
        place(select);
        readers.push([f.name, () => (select.value === "" ? null : select.value)]);
        first ??= select;
      } else if (f.kind === "multi") {
        const box = document.createElement("div");
        box.className = "chappa-dialog-field chappa-dialog-multi";
        box.dataset.name = f.name;
        const chosen = Array.isArray(f.value) ? f.value : [];
        for (const o of f.options ?? []) {
          const row = document.createElement("label");
          row.style.cssText = CHECK_ROW_CSS;
          const check = document.createElement("input");
          check.type = "checkbox";
          check.value = o.value;
          check.checked = chosen.includes(o.value);
          row.append(check, o.label);
          box.appendChild(row);
          first ??= check;
        }
        place(box);
        readers.push([f.name, () => [...box.querySelectorAll<HTMLInputElement>("input[type=checkbox]")].filter((c) => c.checked).map((c) => c.value)]);
      } else {
        const input = document.createElement("input");
        input.type = f.kind === "number" ? "number" : "text";
        input.className = "chappa-dialog-field";
        input.dataset.name = f.name;
        input.spellcheck = false;
        input.style.cssText = INPUT_CSS;
        if (f.kind === "text") input.maxLength = f.max ?? 200;
        if (f.kind === "number" && f.max !== null && f.max !== undefined) input.max = String(f.max);
        input.value = f.value === null || f.value === undefined ? "" : String(f.value);
        place(input);
        readers.push([
          f.name,
          () => {
            if (input.value.trim() === "") return null;
            return f.kind === "number" ? Number(input.value) : input.value;
          },
        ]);
        first ??= input;
      }
    }
    let note: HTMLInputElement | null = null;
    if (opts.note) {
      label(opts.note === "required" ? "NOTE (required)" : "NOTE (optional)");
      note = document.createElement("input");
      note.type = "text";
      note.className = "chappa-dialog-input";
      note.spellcheck = false;
      note.placeholder = "note";
      note.style.cssText = INPUT_CSS;
      place(note);
      first ??= note;
    }
    const error = document.createElement("div");
    error.className = "chappa-dialog-error";
    error.style.cssText = ERROR_CSS;
    error.hidden = true;
    place(error);
    const answer = (): FieldsAnswer => ({
      values: Object.fromEntries(readers.map(([name, read]) => [name, read()])),
      note: note && note.value.trim() !== "" ? note.value.trim() : null,
    });
    const canSubmit = (): boolean => {
      const a = answer();
      const why = opts.check?.(a.values) ?? (opts.note === "required" && a.note === null ? "A note is required." : null);
      error.hidden = why === null;
      error.textContent = why ?? "";
      return why === null;
    };
    mount<FieldsAnswer | null>(
      shell,
      opts.container ?? document.body,
      resolve,
      answer,
      null,
      canSubmit,
      () => document.activeElement !== shell.cancel,
    );
    (first ?? shell.ok).focus();
  });
}
