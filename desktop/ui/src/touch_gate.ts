// The security key gate in the window: the touch prompt, the waiting list,
// the touch-window countdown, the first-launch setup and the hold before a
// high-impact change of the gate.
//
// The system dialog (Windows Hello, Touch ID, "touch your security key") is
// opened by Rust only through `gate_approve`, and this module calls that only:
// - right after showing the in-app text naming the action, for an action the
//   person just started in this window (a gated command answered
//   `touch-required:`), or
// - when the person presses Approve on an entry of the waiting list, for a
//   request that came from anywhere else. Such a request never opens the
//   dialog by itself: Windows Hello face recognition needs no deliberate
//   act, so a dialog nobody expected could be approved by a glance.
// There is no fallback to a click: Cancel cancels.
//
// A passphrase (the weaker fallback on Linux) and a security key's PIN have
// no system dialog: Rust asks for them through `gate://secret` and this
// module shows the field, saying plainly that typing in the app is weaker
// than a touch.

import * as ipc from "./ipc";

const BACKDROP_CSS =
  "position:fixed;top:0;right:0;bottom:0;left:0;z-index:300;display:flex;align-items:center;" +
  "justify-content:center;padding:24px;box-sizing:border-box;background:rgba(0,0,0,.6);";
const BOX_CSS =
  "min-width:320px;max-width:520px;width:100%;box-sizing:border-box;background:#1b1d21;" +
  "border:1px solid #2a2c31;border-radius:8px;box-shadow:0 8px 32px rgba(0,0,0,.6);" +
  "padding:18px 20px 14px;color:#d6d8dc;font:13px system-ui,sans-serif;line-height:1.5;";
const TITLE_CSS = "margin:0 0 6px;font:600 14px system-ui,sans-serif;color:#e6e8ec;";
const LINE_CSS = "margin:0 0 10px;word-break:break-word;";
const MUTED_CSS = "margin:0 0 10px;color:#8b949e;font-size:12px;";
const ROW_CSS = "display:flex;justify-content:flex-end;gap:8px;";
const BTN_CSS =
  "border:1px solid #262a31;border-radius:6px;background:#16181d;color:#8b949e;" +
  "font:13px system-ui,sans-serif;cursor:pointer;padding:5px 14px;";
const OK_CSS =
  "border:1px solid #2f5c8f;border-radius:6px;background:#1d232b;color:#5ea6ff;" +
  "font:13px system-ui,sans-serif;cursor:pointer;padding:5px 14px;";
const PILL_CSS =
  "position:fixed;z-index:250;border:1px solid #2f5c8f;border-radius:14px;background:#1d232b;" +
  "color:#5ea6ff;font:12px system-ui,sans-serif;padding:4px 12px;cursor:pointer;";

/** The in-app text while the system dialog is open (Windows' wording; the
 *  status names each platform's own, see `setPromptText`). */
export const TOUCH_PROMPT = "Touch your security key or confirm with Windows Hello";
/** What a locked gated action says. */
export const LOCKED_TEXT = "Set up confirmation of protected actions to trust projects";
/** The shortest passphrase Rust accepts. */
export const MIN_PASSPHRASE = 12;
/** What a typed secret is worth, said where it is typed. */
export const TYPED_SECRET_TEXT =
  "Typed here, in the app: a program running as you that reads the app's memory or types for you can defeat " +
  "a passphrase. A security key's touch cannot be faked that way.";

let promptText = TOUCH_PROMPT;

/** This platform's in-app prompt (from the gate's status). */
export function setPromptText(text: string | undefined): void {
  if (text) promptText = text;
}

/** One way to set up the gate (or add a key) on a platform. */
export interface SetupChoice {
  label: string;
  attachment: ipc.GateAttachment;
  /** The documented weaker option: said on the button. */
  weaker: boolean;
}

/** The setup choices a platform offers. Pure. Linux has no built-in
 *  authenticator: a security key, or a passphrase labelled weaker. macOS:
 *  Touch ID (a Secure Enclave key). Windows: whatever the system dialog
 *  offers (Windows Hello or a security key). */
export function setupChoices(platform: ipc.GateStatusDto["platform"] | undefined): SetupChoice[] {
  switch (platform) {
    case "linux":
      return [
        { label: "Use a security key", attachment: "cross-platform", weaker: false },
        { label: "Use a passphrase instead (weaker)", attachment: "passphrase", weaker: true },
      ];
    case "macos":
      return [{ label: "Set up Touch ID", attachment: "platform", weaker: false }];
    default:
      return [{ label: "Set up", attachment: "any", weaker: false }];
  }
}

/** The setup dialog's title. Pure. */
export function setupTitle(platform: ipc.GateStatusDto["platform"] | undefined): string {
  switch (platform) {
    case "linux":
      return "Set up a security key";
    case "macos":
      return "Set up Touch ID";
    default:
      return "Set up a security key or Windows Hello";
  }
}

/** A setup choice's key label. Pure. */
export function choiceLabel(choice: SetupChoice): string {
  if (choice.attachment === "passphrase") return "Passphrase";
  if (choice.attachment === "platform") return "This Mac";
  if (choice.attachment === "cross-platform") return "Security key";
  return "This computer or security key";
}

/** `m:ss`. Pure. */
export function formatCountdown(secs: number): string {
  const s = Math.max(0, Math.ceil(secs));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** "N approval(s) waiting". Pure. */
export function waitingLabel(n: number): string {
  return `${n} approval${n === 1 ? "" : "s"} waiting`;
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, css: string, text?: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.style.cssText = css;
  if (text !== undefined) e.textContent = text;
  return e;
}

function overlay(): { root: HTMLDivElement; box: HTMLDivElement; close: () => void } {
  const root = el("div", BACKDROP_CSS);
  root.className = "chappa-touch-gate";
  const box = el("div", BOX_CSS);
  root.appendChild(box);
  document.body.appendChild(root);
  return { root, box, close: () => root.remove() };
}

export interface TouchGateDeps {
  approve: (id: string) => Promise<void>;
  cancel: () => Promise<void>;
  dismiss: (id: string) => Promise<void>;
}

const realDeps: TouchGateDeps = {
  approve: ipc.gateApprove,
  cancel: ipc.gateCancel,
  dismiss: ipc.gateDismiss,
};

/** Show what is being approved and ask for the touch: resolves when the
 *  person's key approved it, rejects with "cancelled" on Cancel or with the
 *  gate's reason when the touch did not count. */
export function askTouch(request: ipc.GatePendingDto, deps: TouchGateDeps = realDeps): Promise<void> {
  const { box, close } = overlay();
  box.dataset.role = "touchPrompt";
  box.appendChild(el("div", TITLE_CSS, request.verb));
  box.appendChild(el("p", LINE_CSS, request.description));
  if (request.waitsForApprove) box.appendChild(el("p", MUTED_CSS, `Asked by ${request.requester}.`));
  box.appendChild(el("p", LINE_CSS, `${promptText}.`));
  const row = el("div", ROW_CSS);
  const cancel = el("button", BTN_CSS, "Cancel");
  cancel.dataset.role = "touchCancel";
  row.appendChild(cancel);
  box.appendChild(row);
  let cancelled = false;
  cancel.addEventListener("click", () => {
    cancelled = true;
    void deps.cancel();
  });
  return deps.approve(request.id).then(
    () => close(),
    async (err) => {
      close();
      if (cancelled || String(err).includes("cancelled")) {
        await deps.dismiss(request.id).catch(() => undefined);
        throw new Error("cancelled");
      }
      throw err;
    },
  );
}

/** The countdown after the touch before a high-impact change takes effect.
 *  `run` is the command (it returns after the hold); Cancel stops it. */
export async function withHold<T>(what: string, run: () => Promise<T>, holdSecs = 5): Promise<T> {
  const { box, close } = overlay();
  box.dataset.role = "gateHold";
  box.appendChild(el("div", TITLE_CSS, what));
  const line = el("p", LINE_CSS, `${promptText}.`);
  box.appendChild(line);
  const row = el("div", ROW_CSS);
  const cancel = el("button", BTN_CSS, "Cancel");
  cancel.dataset.role = "holdCancel";
  row.appendChild(cancel);
  box.appendChild(row);
  cancel.addEventListener("click", () => void ipc.gateCancel());
  // The touch comes first; the countdown starts when the dialog closes,
  // which this side cannot see, so the line says both.
  let left = holdSecs;
  const timer = setInterval(() => {
    left -= 1;
    if (left >= 0) line.textContent = `${what} in ${left} s unless you cancel (after your touch).`;
  }, 1000);
  try {
    return await run();
  } finally {
    clearInterval(timer);
    close();
  }
}

/** Waiting list pill + touch window countdown, kept current from Rust. */
export class GateIndicators {
  private readonly pill: HTMLButtonElement;
  private readonly windowPill: HTMLButtonElement;
  private status: ipc.GateStatusDto | null = null;
  private tick: ReturnType<typeof setInterval> | null = null;
  private windowLeft = 0;

  constructor(private readonly deps: TouchGateDeps = realDeps) {
    this.pill = el("button", `${PILL_CSS}right:16px;bottom:16px;display:none;`);
    this.pill.dataset.role = "gateWaiting";
    this.pill.addEventListener("click", () => void this.openList());
    this.windowPill = el("button", `${PILL_CSS}left:50%;top:6px;transform:translateX(-50%);display:none;`);
    this.windowPill.dataset.role = "gateWindow";
    this.windowPill.title = "Approvals in the app go through without a touch until this runs out. Click to close it now.";
    this.windowPill.addEventListener("click", () => void ipc.gateCloseWindow().then(() => this.refresh()));
    document.body.append(this.pill, this.windowPill);
  }

  async refresh(): Promise<void> {
    try {
      this.render(await ipc.gateStatus());
    } catch {
      // Outside Tauri: nothing to show.
    }
  }

  render(status: ipc.GateStatusDto): void {
    this.status = status;
    setPromptText(status.prompt);
    const waiting = status.pending.filter((p) => p.waitsForApprove);
    this.pill.style.display = waiting.length ? "" : "none";
    this.pill.textContent = waitingLabel(waiting.length);
    this.windowLeft = status.windowSecsLeft ?? 0;
    this.paintWindow();
    if (this.windowLeft > 0 && !this.tick) {
      this.tick = setInterval(() => {
        this.windowLeft -= 1;
        this.paintWindow();
        if (this.windowLeft <= 0 && this.tick) {
          clearInterval(this.tick);
          this.tick = null;
        }
      }, 1000);
    }
  }

  private paintWindow(): void {
    const open = this.windowLeft > 0;
    this.windowPill.style.display = open ? "" : "none";
    this.windowPill.textContent = `Touch window ${formatCountdown(this.windowLeft)} · close`;
  }

  /** The waiting list: each request with who asked, Approve and Dismiss. */
  async openList(): Promise<void> {
    const waiting = (this.status?.pending ?? []).filter((p) => p.waitsForApprove);
    const { box, close } = overlay();
    box.dataset.role = "gateList";
    box.appendChild(el("div", TITLE_CSS, "Waiting for your approval"));
    box.appendChild(
      el(
        "p",
        MUTED_CSS,
        "These were asked for from outside this window. Nothing happens until you press Approve here and then " +
          "touch your key. Approve only what you expected.",
      ),
    );
    for (const p of waiting) {
      const item = el("div", "border-top:1px solid #2a2c31;padding:8px 0;");
      item.dataset.role = "gatePending";
      item.appendChild(el("div", "font-weight:600;", p.verb));
      item.appendChild(el("div", LINE_CSS, p.description));
      item.appendChild(el("div", MUTED_CSS, `Asked by ${p.requester}`));
      const row = el("div", ROW_CSS);
      const dismiss = el("button", BTN_CSS, "Dismiss");
      dismiss.dataset.role = "gateDismiss";
      const approve = el("button", OK_CSS, "Approve");
      approve.dataset.role = "gateApprove";
      dismiss.addEventListener("click", () => {
        void this.deps.dismiss(p.id).then(() => {
          item.remove();
          void this.refresh();
        });
      });
      approve.addEventListener("click", () => {
        close();
        void askTouch(p, this.deps)
          .catch(() => undefined)
          .then(() => this.refresh());
      });
      row.append(dismiss, approve);
      item.appendChild(row);
      box.appendChild(item);
    }
    const row = el("div", ROW_CSS);
    const done = el("button", BTN_CSS, "Close");
    done.addEventListener("click", close);
    row.appendChild(done);
    box.appendChild(row);
  }
}

/** First launch (or after the gate's state was wiped): one system prompt
 *  sets the gate up; "Not now" leaves every gated action locked. */
export async function offerSetup(status: ipc.GateStatusDto): Promise<boolean> {
  if (status.state !== "setup-required") return false;
  const { box, close } = overlay();
  box.dataset.role = "gateSetup";
  box.appendChild(el("div", TITLE_CSS, setupTitle(status.platform)));
  box.appendChild(
    el(
      "p",
      LINE_CSS,
      "Trusting a project, acknowledging findings, destructive stack actions and widening what agents may " +
        "pass a tool each need a touch of a key you register now — something an agent running on this " +
        "computer cannot do. One system prompt.",
    ),
  );
  const choices = setupChoices(status.platform);
  if (choices.some((c) => c.weaker)) {
    box.appendChild(
      el(
        "p",
        MUTED_CSS,
        "No built-in authenticator exists here. A passphrase is the weaker fallback: a program running as " +
          "you can defeat it. A security key cannot be faked.",
      ),
    );
  }
  if (status.detail) box.appendChild(el("p", MUTED_CSS, status.detail));
  const error = el("p", "margin:0 0 10px;color:#f0883e;");
  box.appendChild(error);
  const row = el("div", ROW_CSS);
  const later = el("button", BTN_CSS, "Not now");
  row.append(later);
  const buttons = choices.map((c) => {
    const b = el("button", c.weaker ? BTN_CSS : OK_CSS, c.label);
    b.dataset.role = c.weaker ? "gateSetUpWeaker" : "gateSetUp";
    row.append(b);
    return { b, c };
  });
  box.appendChild(row);
  return new Promise((resolve) => {
    later.addEventListener("click", () => {
      close();
      resolve(false);
    });
    for (const { b, c } of buttons) {
      b.addEventListener("click", () => {
        for (const x of buttons) x.b.disabled = true;
        error.textContent = c.attachment === "passphrase" ? "" : `${status.prompt || promptText}.`;
        ipc.gateSetup(choiceLabel(c), c.attachment).then(
          () => {
            close();
            resolve(true);
          },
          (err) => {
            for (const x of buttons) x.b.disabled = false;
            error.textContent = String(err);
          },
        );
      });
    }
  });
}

/** The passphrase or PIN prompt: resolves with what to send to Rust
 *  (`secret` / `useKey`), or `null` when cancelled. A new passphrase is
 *  typed twice and must be long enough before anything is sent. */
export function askSecret(
  request: ipc.GateSecretRequest,
): { done: Promise<{ secret: string | null; useKey: boolean }>; close: () => void } {
  const { box, close } = overlay();
  box.dataset.role = "gateSecret";
  const isNew = request.kind === "new-passphrase";
  const isPin = request.kind === "pin";
  box.appendChild(el("div", TITLE_CSS, isPin ? "Security key PIN" : "Passphrase"));
  box.appendChild(el("p", LINE_CSS, request.message));
  if (!isPin) box.appendChild(el("p", MUTED_CSS, TYPED_SECRET_TEXT));
  const field = (role: string, placeholder: string) => {
    const f = document.createElement("input");
    f.type = "password";
    f.autocomplete = "off";
    f.placeholder = placeholder;
    f.dataset.role = role;
    f.style.cssText =
      "width:100%;box-sizing:border-box;margin:0 0 8px;padding:5px 8px;border:1px solid #2a2c31;" +
      "border-radius:6px;background:#16181d;color:#d6d8dc;font:13px system-ui,sans-serif;";
    box.appendChild(f);
    return f;
  };
  const first = field("gateSecretInput", isPin ? "PIN" : "Passphrase");
  const again = isNew ? field("gateSecretAgain", "The same passphrase again") : null;
  const error = el("p", "margin:0 0 10px;color:#f0883e;");
  box.appendChild(error);
  const row = el("div", ROW_CSS);
  const cancel = el("button", BTN_CSS, "Cancel");
  cancel.dataset.role = "gateSecretCancel";
  row.appendChild(cancel);
  let useKey: HTMLButtonElement | null = null;
  if (request.kind === "passphrase-or-key") {
    useKey = el("button", BTN_CSS, "Use my security key");
    useKey.dataset.role = "gateSecretUseKey";
    row.appendChild(useKey);
  }
  const ok = el("button", OK_CSS, "OK");
  ok.dataset.role = "gateSecretOk";
  row.appendChild(ok);
  box.appendChild(row);
  const done = new Promise<{ secret: string | null; useKey: boolean }>((resolve) => {
    cancel.addEventListener("click", () => {
      close();
      resolve({ secret: null, useKey: false });
    });
    useKey?.addEventListener("click", () => {
      close();
      resolve({ secret: null, useKey: true });
    });
    const submit = () => {
      const value = first.value;
      if (isNew && [...value].length < MIN_PASSPHRASE) {
        error.textContent = `At least ${MIN_PASSPHRASE} characters.`;
        return;
      }
      if (again && again.value !== value) {
        error.textContent = "The two passphrases differ.";
        return;
      }
      if (value === "") return;
      close();
      resolve({ secret: value, useKey: false });
    };
    ok.addEventListener("click", submit);
    for (const f of [first, again]) {
      f?.addEventListener("keydown", (e) => {
        if (e.key === "Enter") submit();
      });
    }
  });
  queueMicrotask(() => first.focus());
  return { done, close };
}

/** Show Rust's passphrase / PIN prompts and send the answers back. */
export async function installSecretPrompt(): Promise<void> {
  let open: { id: number; close: () => void } | null = null;
  await ipc.onGateSecret((request) => {
    open?.close();
    open = null;
    if (!request) return;
    const prompt = askSecret(request);
    const mine = { id: request.id, close: prompt.close };
    open = mine;
    void prompt.done.then(({ secret, useKey }) => {
      if (open === mine) open = null;
      return ipc.gateSecret(request.id, secret, useKey).catch(() => undefined);
    });
  });
}

/** Wire the gate into the window: the touch handler for gated commands,
 *  the indicators, and the first-launch setup. */
export async function installTouchGate(): Promise<void> {
  if (!ipc.inTauri()) return;
  const indicators = new GateIndicators();
  ipc.setTouchHandler(async (request) => {
    try {
      await askTouch(request);
    } finally {
      void indicators.refresh();
    }
  });
  await ipc.onGateChanged(() => void indicators.refresh());
  await installSecretPrompt();
  await indicators.refresh();
  try {
    const status = await ipc.gateStatus();
    if (await offerSetup(status)) await indicators.refresh();
  } catch {
    // The gate answers nothing outside the app.
  }
}
