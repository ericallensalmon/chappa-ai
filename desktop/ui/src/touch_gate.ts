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
// There is no fallback to a click: Cancel cancels. The app never takes a
// secret typed into its own window (no passphrase, no security-key PIN): a
// machine without an authenticator stays locked unless an administrator
// turns the gate off for it, and then a banner says so.

import * as ipc from "./ipc";
import { SECURE_GATE } from "./security_palette";
import { brokerAsks, type BrokerAsks } from "./broker_asks";
import { actorText } from "./broker_window";

// Fixed palette: this module draws security surfaces only (see
// security_palette.ts for why no theme reaches them).
const BACKDROP_CSS = SECURE_GATE.backdrop;
const BOX_CSS = SECURE_GATE.box;
const TITLE_CSS = SECURE_GATE.title;
const LINE_CSS = "margin:0 0 10px;word-break:break-word;";
const MUTED_CSS = SECURE_GATE.muted;
const ROW_CSS = "display:flex;justify-content:flex-end;gap:8px;";
const BTN_CSS = SECURE_GATE.button;
const OK_CSS = SECURE_GATE.ok;
const PILL_CSS = SECURE_GATE.pill;

/** The in-app text while the system dialog is open, only until the gate
 *  says better: the backend words it by what can answer (only security
 *  keys, only Windows Hello, both; the PIN when asked) and each platform's
 *  own (see `setPromptText`, `promptFor`). */
export const TOUCH_PROMPT =
  "Wait for the Windows Security prompt, then touch your security key or confirm with Windows Hello";
/** What a locked gated action says. */
export const LOCKED_TEXT = "Set up confirmation of protected actions to trust projects";
/** The banner while an administrator's policy turns the gate off. */
export const UNPROTECTED_TEXT = "Unprotected — an administrator turned off the security-key gate on this machine";
/** The permanent line while a Windows Hello key without hardware proof
 *  counts because an administrator allows it (the status carries the same
 *  words from Rust). */
export const UNATTESTED_TEXT =
  "A Windows Hello key without hardware proof is allowed by an administrator on this machine";

/** What the window's permanent security banner says, or null for none:
 *  the gate turned off for the machine, or a key without hardware proof
 *  allowed by an administrator. Pure. */
export function bannerText(status: ipc.GateStatusDto): string | null {
  if (status.state === "unprotected") return UNPROTECTED_TEXT;
  if ((status.state === "on" || status.state === "off") && status.unattestedNotice) return UNATTESTED_TEXT;
  return null;
}

/** Where the window remembers that the person dismissed the line about
 *  keys without hardware proof. Per machine and browser profile, like the
 *  other window conveniences; Settings ▸ Security keeps showing it. */
export const UNATTESTED_DISMISSED_KEY = "chappa.gate.unattestedDismissed";

/** Which keys a dismissal covers: the ids of the keys without hardware
 *  proof, so a newly allowed key brings the line back. Pure. */
export function unattestedFingerprint(status: ipc.GateStatusDto): string {
  const ids = status.keys.filter((k) => k.unattested).map((k) => k.id).sort();
  return ids.length ? ids.join(",") : "notice";
}

function storage(): Storage | null {
  try {
    return window.localStorage ?? null;
  } catch {
    return null;
  }
}

/** What setup says when this machine has no authenticator. */
export const NO_AUTHENTICATOR_TEXT =
  "No security key or built-in authenticator? Gated actions stay locked. An administrator can turn the gate " +
  "off for this machine by running this once (the app never does it):";

let promptText = TOUCH_PROMPT;

/** This platform's in-app prompt (from the gate's status). */
export function setPromptText(text: string | undefined): void {
  if (text) promptText = text;
}

/** What the window says while the system dialog for `request` is open: the
 *  request's own words from the backend, else the status's, else the
 *  general wording. Pure apart from the remembered status prompt. */
export function promptFor(request: Pick<ipc.GatePendingDto, "prompt">): string {
  return request.prompt || promptText;
}

/** What the window says while the system dialog for a change of the gate is
 *  open: the status's words for it, else its everyday ones, else the
 *  general wording. Pure. */
export function changePromptOf(status: ipc.GateStatusDto | null | undefined): string {
  return status?.changePrompt || status?.prompt || TOUCH_PROMPT;
}

/** One way to set up the gate (or add a key) on a platform. */
export interface SetupChoice {
  label: string;
  attachment: ipc.GateAttachment;
}

/** The setup choices a platform offers, the first the main one. Pure.
 *  Linux has no built-in authenticator: a security key, touch only. macOS:
 *  Touch ID (a Secure Enclave key). Windows: Windows Hello (made where
 *  Windows can prove the key stays in the TPM) or a security key, each its
 *  own system prompt. Never a typed secret. */
export function setupChoices(platform: ipc.GateStatusDto["platform"] | undefined): SetupChoice[] {
  switch (platform) {
    case "linux":
      return [{ label: "Use a security key", attachment: "cross-platform" }];
    case "macos":
      return [{ label: "Set up Touch ID", attachment: "platform" }];
    case "windows":
      return [
        { label: "Set up Windows Hello", attachment: "platform" },
        { label: "Use a security key", attachment: "cross-platform" },
      ];
    default:
      return [{ label: "Set up", attachment: "any" }];
  }
}

/** The main setup choice. Pure. */
export function setupChoice(platform: ipc.GateStatusDto["platform"] | undefined): SetupChoice {
  return setupChoices(platform)[0];
}

/** The administrator's way out, as the window shows it: plain text, the
 *  command to copy, where the policy file goes. Never a button that runs
 *  it. */
export function adminHelp(status: ipc.GateStatusDto): HTMLDivElement {
  const box = el("div", "margin:0 0 10px;");
  box.dataset.role = "gateAdminHelp";
  box.appendChild(el("p", MUTED_CSS, NO_AUTHENTICATOR_TEXT));
  const cmd = el(
    "pre",
    SECURE_GATE.command,
    status.adminCommand,
  );
  cmd.dataset.role = "gateAdminCommand";
  box.appendChild(cmd);
  const where = status.platform === "windows" ? "an elevated PowerShell" : "a terminal (it asks for your password)";
  box.appendChild(
    el(
      "p",
      MUTED_CSS,
      `Run it in ${where}. It writes ${status.policyPath ?? "the policy file"}, which only an administrator can ` +
        "change; the app then shows a permanent “Unprotected” banner. Anyone with administrator rights can do " +
        "anything on this machine anyway.",
    ),
  );
  return box;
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
export function choiceLabel(choice: SetupChoice, platform?: ipc.GateStatusDto["platform"]): string {
  if (choice.attachment === "platform") return platform === "windows" ? "Windows Hello" : "This Mac";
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
  box.appendChild(el("p", LINE_CSS, `${promptFor(request)}.`));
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
 *  `run` is the command (it returns after the hold); Cancel stops it.
 *  `prompt`: what to say while the system dialog is open. */
export async function withHold<T>(
  what: string,
  run: () => Promise<T>,
  holdSecs = 5,
  prompt: string = promptText,
): Promise<T> {
  const { box, close } = overlay();
  box.dataset.role = "gateHold";
  box.appendChild(el("div", TITLE_CSS, what));
  const line = el("p", LINE_CSS, `${prompt}.`);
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
  private readonly banner: HTMLDivElement;
  private status: ipc.GateStatusDto | null = null;
  private tick: ReturnType<typeof setInterval> | null = null;
  private windowLeft = 0;
  /** The dismissed fingerprint where storage is unavailable. */
  private dismissed: string | null = null;

  /** The broker's waiting calls share the pill and the list: each opens
   *  its own approval window when the person picks it. */
  constructor(
    private readonly deps: TouchGateDeps = realDeps,
    private readonly broker: BrokerAsks | null = null,
  ) {
    this.pill = el("button", `${PILL_CSS}right:16px;bottom:16px;display:none;`);
    this.pill.dataset.role = "gateWaiting";
    this.pill.addEventListener("click", () => void this.openList());
    this.windowPill = el("button", `${PILL_CSS}left:50%;top:6px;transform:translateX(-50%);display:none;`);
    this.windowPill.dataset.role = "gateWindow";
    this.windowPill.title = "Approvals in the app go through without a touch until this runs out. Click to close it now.";
    this.windowPill.addEventListener("click", () => void ipc.gateCloseWindow().then(() => this.refresh()));
    this.banner = el(
      "div",
      SECURE_GATE.banner,
      UNPROTECTED_TEXT,
    );
    this.banner.dataset.role = "gateUnprotected";
    document.body.append(this.pill, this.windowPill, this.banner);
    broker?.subscribe(() => this.paintPill());
  }

  /** Gate requests from outside the window plus broker calls. */
  private paintPill(): void {
    const n =
      (this.status?.pending ?? []).filter((p) => p.waitsForApprove).length + (this.broker?.pending.length ?? 0);
    this.pill.style.display = n ? "" : "none";
    this.pill.textContent = waitingLabel(n);
  }

  private readDismissed(): string | null {
    try {
      return storage()?.getItem(UNATTESTED_DISMISSED_KEY) ?? this.dismissed;
    } catch {
      return this.dismissed;
    }
  }

  private writeDismissed(fingerprint: string): void {
    this.dismissed = fingerprint;
    try {
      storage()?.setItem(UNATTESTED_DISMISSED_KEY, fingerprint);
    } catch {
      // Kept for this window only.
    }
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
    const banner = bannerText(status);
    // Only the line about keys without hardware proof can be dismissed:
    // Settings ▸ Security keeps it. The gate turned off for the machine
    // stays on screen.
    const fingerprint = banner === UNATTESTED_TEXT ? unattestedFingerprint(status) : null;
    const hidden = fingerprint !== null && this.readDismissed() === fingerprint;
    this.banner.style.display = banner && !hidden ? "" : "none";
    this.banner.textContent = banner ?? UNPROTECTED_TEXT;
    if (fingerprint !== null && !hidden) {
      const close = el("button", SECURE_GATE.bannerDismiss, "×");
      close.dataset.role = "gateBannerDismiss";
      close.setAttribute("aria-label", "Dismiss");
      close.title = "Dismiss (Settings ▸ Security still shows it)";
      close.addEventListener("click", () => {
        this.writeDismissed(fingerprint);
        this.banner.style.display = "none";
      });
      this.banner.appendChild(close);
    }
    this.paintPill();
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
    if (waiting.length) {
      box.appendChild(
        el(
          "p",
          MUTED_CSS,
          "These were asked for from outside this window. Nothing happens until you press Approve here and then " +
            "confirm with your key as the prompt says. Approve only what you expected.",
        ),
      );
    }
    if (this.broker?.pending.length) {
      box.appendChild(
        el("p", MUTED_CSS, "Calls to outside services, waiting for you. Review shows what each one would do."),
      );
    }
    for (const p of waiting) {
      const item = el("div", SECURE_GATE.item);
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
    const broker = this.broker;
    for (const a of broker?.pending ?? []) {
      const item = el("div", SECURE_GATE.item);
      item.dataset.role = "brokerPending";
      item.appendChild(el("div", "font-weight:600;", a.say));
      item.appendChild(el("div", MUTED_CSS, `${a.service} · ${a.kind} · asked by ${actorText(a.actor)}`));
      const row = el("div", ROW_CSS);
      const review = el("button", OK_CSS, "Review");
      review.dataset.role = "brokerReview";
      review.addEventListener("click", () => {
        close();
        void broker!.open(a.id);
      });
      row.appendChild(review);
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
        "computer cannot do. " +
        (status.platform === "windows"
          ? "Windows Hello may ask twice: once to make the key, once to sign with it."
          : "One system prompt."),
    ),
  );
  if (status.detail) box.appendChild(el("p", MUTED_CSS, status.detail));
  if (status.adminCommand) box.appendChild(adminHelp(status));
  const error = el("p", SECURE_GATE.error);
  box.appendChild(error);
  const row = el("div", ROW_CSS);
  const later = el("button", BTN_CSS, "Not now");
  const choices = setupChoices(status.platform);
  // The main choice last (next to "Not now" it reads as the default).
  const buttons = choices.map((choice, i) => {
    const b = el("button", i === 0 ? OK_CSS : BTN_CSS, choice.label);
    b.dataset.role = i === 0 ? "gateSetUp" : "gateSetUpAlt";
    // No authenticator found at all: nothing to set up with.
    if (!status.authenticator) b.disabled = true;
    return b;
  });
  row.append(later, ...buttons.slice(1), buttons[0]);
  box.appendChild(row);
  return new Promise((resolve) => {
    later.addEventListener("click", () => {
      close();
      resolve(false);
    });
    choices.forEach((choice, i) => {
      buttons[i].addEventListener("click", () => {
        for (const b of buttons) b.disabled = true;
        error.textContent = `${status.prompt || promptText}.`;
        ipc.gateSetup(choiceLabel(choice, status.platform), choice.attachment).then(
          () => {
            close();
            resolve(true);
          },
          (err) => {
            for (const b of buttons) b.disabled = false;
            error.textContent = String(err);
          },
        );
      });
    });
  });
}

/** Wire the gate into the window: the touch handler for gated commands,
 *  the indicators, and the first-launch setup. */
export async function installTouchGate(): Promise<void> {
  if (!ipc.inTauri()) return;
  const indicators = new GateIndicators(realDeps, brokerAsks);
  ipc.setTouchHandler(async (request) => {
    try {
      await askTouch(request);
    } finally {
      void indicators.refresh();
    }
  });
  await ipc.onGateChanged(() => void indicators.refresh());
  await indicators.refresh();
  void brokerAsks.start().catch(() => undefined);
  try {
    const status = await ipc.gateStatus();
    if (await offerSetup(status)) await indicators.refresh();
  } catch {
    // The gate answers nothing outside the app.
  }
}
