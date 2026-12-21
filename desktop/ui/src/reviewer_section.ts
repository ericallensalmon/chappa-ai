// Settings > Security > CHANGE REVIEWER: an optional model that reads the
// changes the person is asked to approve and adds a summary and concerns
// beside the app's own checks.
//
// Off by default. The endpoint is any OpenAI-compatible chat server: a
// local one over plain http, a hosted one over https. Setting or changing
// the address or the model (and turning the reviewer on) asks for the
// security key, since the diffs leave the computer for it; an endpoint the
// key has not approved reviews nothing. The API key goes to the OS keychain
// for that address only and never comes back to this window. The policy is
// the person's own text, with a reset to the default. "Test endpoint" sends
// a tiny canned change and shows what came back, and a failure is always
// shown as "not reviewed", never as clean.

import type { HelpText } from "./field_help";
import * as ipc from "./ipc";
import { INPUT_CSS, SELECT_CSS, SMALL_BTN_CSS, helpNote, settingsBlock, settingsRow, settingsSection } from "./settings_widgets";

/** What the section calls. Defaults to the app's commands; tests inject a
 *  fake. */
export interface ReviewerApi {
  get(): Promise<ipc.ChangeReviewerDto>;
  set(enabled: boolean, baseUrl: string, model: string): Promise<ipc.ChangeReviewerDto>;
  setKey(key: string): Promise<ipc.ChangeReviewerDto>;
  clearKey(): Promise<ipc.ChangeReviewerDto>;
  setPolicy(policy: string | null): Promise<ipc.ChangeReviewerDto>;
  test(): Promise<ipc.ReviewOutcomeDto>;
}

const tauriReviewer: ReviewerApi = {
  get: ipc.changeReviewer,
  set: ipc.setChangeReviewer,
  setKey: ipc.setChangeReviewerKey,
  clearKey: ipc.clearChangeReviewerKey,
  setPolicy: ipc.setChangeReviewerPolicy,
  test: ipc.testChangeReviewer,
};

export const REVIEWER_HELP: HelpText = {
  line: "A model you choose reads changes you are asked to approve and adds its concerns.",
  details:
    "The changes are an agent's push, a trust prompt or a dependency change. It adds a summary and concerns " +
    "beside the app's own checks. It has no tools, it can only add concerns, and it never clears a finding or " +
    "approves anything. Off by default.",
};

const REASON_WORDS: Record<ipc.NotReviewedReason, string> = {
  off: "the reviewer is off",
  "not-approved": "the endpoint is not approved with your key",
  "not-configured": "the endpoint settings cannot be used",
  timeout: "the endpoint did not answer in time",
  unreachable: "the endpoint could not be reached",
  "http-error": "the endpoint answered with an error",
  refusal: "the model declined to review",
  "invalid-output": "the answer was not a usable verdict",
};

const OVERALL_WORDS: Record<"no-concerns" | "concerns" | "serious", string> = {
  "no-concerns": "no concerns of its own (the app's own findings still stand)",
  concerns: "concerns",
  serious: "serious concerns",
};

/** The endpoint's state in one line. Pure. */
export function endpointNote(d: ipc.ChangeReviewerDto): string {
  if (!d.baseUrl) return "No endpoint set.";
  const parts: string[] = [];
  parts.push(
    d.approved
      ? "Approved with your key."
      : "Not approved with your key: nothing is sent and nothing is reviewed until you save it and approve.",
  );
  if (d.plainHttp) parts.push("Plain http: not encrypted. Allowed only for this computer and your local network.");
  if (d.enabled && d.approved) parts.push("On.");
  else if (!d.enabled) parts.push("Off.");
  return parts.join(" ");
}

/** Which policy reviews use, in one line. A policy of the person's own
 *  counts only once their key approved exactly its text. Pure. */
export function policyNote(d: ipc.ChangeReviewerDto): string {
  if (d.policyIsDefault) return "The default policy.";
  return d.policyApproved
    ? "Your own policy, approved with your key."
    : "Your own policy is not approved with your key, so reviews use the default policy.";
}

/** The lines a review outcome is shown as. A missing review always reads
 *  "Not reviewed"; nothing here ever says the change is clean. Pure. */
export function outcomeLines(o: ipc.ReviewOutcomeDto): string[] {
  const lines: string[] = [];
  if (o.status === "not-reviewed") {
    lines.push(`Not reviewed: ${REASON_WORDS[o.reason] ?? o.reason}.`);
    if (o.detail) lines.push(o.detail);
  } else {
    lines.push(`Reviewed: ${OVERALL_WORDS[o.overall] ?? o.overall}.`);
    lines.push(o.summary);
    for (const c of o.concerns) {
      const where = c.file ? ` ${c.file}${c.line !== null ? ` line ${c.line}` : ""}` : "";
      lines.push(`[${c.severity}]${where}: ${c.why}`);
    }
    if (o.droppedReferences > 0)
      lines.push(`${o.droppedReferences} file or line references named nothing in the change and were dropped.`);
    if (o.droppedConcerns > 0) lines.push(`${o.droppedConcerns} more concerns were left out.`);
  }
  const t = o.truncation;
  if (t)
    lines.push(
      `The reviewer saw only part of the change: ${t.shownLines} of ${t.totalLines} diff lines` +
        (t.omittedFiles > 0 ? `, ${t.omittedFiles} files left out of the list` : "") +
        ".",
    );
  return lines;
}

const NOTE_CSS = "font:var(--ui-size-small) var(--ui-font-sans);color:var(--ui-text-muted);line-height:1.45;flex:1 1 100%;white-space:pre-wrap;";
const TEXTAREA_CSS = `${INPUT_CSS}width:100%;box-sizing:border-box;min-height:180px;resize:vertical;line-height:1.45;`;

function button(label: string, action: string): HTMLButtonElement {
  const b = document.createElement("button");
  b.type = "button";
  b.textContent = label;
  b.dataset.action = action;
  b.style.cssText = SMALL_BTN_CSS;
  return b;
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

export class ReviewerSection {
  readonly element: HTMLDivElement;
  private readonly api: ReviewerApi;
  private readonly switchSelect: HTMLSelectElement;
  private readonly urlInput: HTMLInputElement;
  private readonly modelInput: HTMLInputElement;
  private readonly saveButton: HTMLButtonElement;
  private readonly endpointNote: HTMLDivElement;
  private readonly keyInput: HTMLInputElement;
  private readonly keyNote: HTMLDivElement;
  private readonly testButton: HTMLButtonElement;
  private readonly testResult: HTMLDivElement;
  private readonly policyInput: HTMLTextAreaElement;
  private readonly policyNote: HTMLDivElement;
  private current: ipc.ChangeReviewerDto | null = null;

  constructor(api: ReviewerApi = tauriReviewer) {
    this.api = api;
    const section = settingsSection("CHANGE REVIEWER", REVIEWER_HELP);
    this.element = section.element;
    this.element.classList.add("chappa-reviewer-section");

    this.switchSelect = document.createElement("select");
    this.switchSelect.style.cssText = SELECT_CSS;
    this.switchSelect.dataset.field = "reviewerEnabled";
    for (const [value, label] of [
      ["off", "Off"],
      ["on", "On"],
    ] as const) {
      const opt = document.createElement("option");
      opt.value = value;
      opt.textContent = label;
      this.switchSelect.appendChild(opt);
    }
    this.switchSelect.addEventListener("change", () => void this.saveEndpoint());
    section.card.appendChild(
      settingsRow(
        "Review changes with a model",
        this.switchSelect,
        {
          line: "On: the changes are sent to the endpoint below, which your security key must approve.",
          details: "Turning it on asks for the key, unless you already approved exactly this endpoint.",
        },
      ),
    );

    this.urlInput = document.createElement("input");
    this.urlInput.type = "text";
    this.urlInput.spellcheck = false;
    this.urlInput.placeholder = "http://192.168.1.20:8000/v1 or https://…/v1";
    this.urlInput.style.cssText = `${INPUT_CSS}width:260px;`;
    this.urlInput.dataset.field = "reviewerUrl";
    section.card.appendChild(
      settingsRow(
        "Endpoint address",
        this.urlInput,
        {
          line: "Any OpenAI-compatible chat endpoint.",
          details: "Plain http only for this computer or your local network; https otherwise.",
        },
      ),
    );

    this.modelInput = document.createElement("input");
    this.modelInput.type = "text";
    this.modelInput.spellcheck = false;
    this.modelInput.placeholder = "model name";
    this.modelInput.style.cssText = `${INPUT_CSS}width:260px;`;
    this.modelInput.dataset.field = "reviewerModel";
    section.card.appendChild(settingsRow("Model", this.modelInput));

    this.saveButton = button("Apply endpoint", "saveReviewerEndpoint");
    this.saveButton.addEventListener("click", () => void this.saveEndpoint());
    const saveRow = settingsRow(
      "Approve the endpoint",
      this.saveButton,
      {
        line: "Changes you are asked to approve are sent there. Asks for your security key.",
        details: "Only a new address or model asks; saving what you already approved does not.",
      },
    );
    this.endpointNote = document.createElement("div");
    this.endpointNote.dataset.role = "reviewerEndpointNote";
    this.endpointNote.style.cssText = NOTE_CSS;
    saveRow.appendChild(this.endpointNote);
    section.card.appendChild(saveRow);

    this.keyInput = document.createElement("input");
    this.keyInput.type = "password";
    this.keyInput.autocomplete = "off";
    this.keyInput.spellcheck = false;
    this.keyInput.placeholder = "API key (optional)";
    this.keyInput.style.cssText = `${INPUT_CSS}width:180px;`;
    this.keyInput.dataset.field = "reviewerKey";
    const keySave = button("Store key", "saveReviewerKey");
    keySave.addEventListener("click", () => void this.saveKey());
    const keyClear = button("Forget key", "clearReviewerKey");
    keyClear.addEventListener("click", () => void this.clearKey());
    const keyBox = document.createElement("div");
    keyBox.style.cssText = "display:flex;flex-wrap:wrap;gap:6px;align-items:center;";
    keyBox.append(this.keyInput, keySave, keyClear);
    const keyRow = settingsRow(
      "API key",
      keyBox,
      {
        line: "Kept in the system keychain and sent to this address only.",
        details: "It is never shown again.",
      },
    );
    this.keyNote = document.createElement("div");
    this.keyNote.dataset.role = "reviewerKeyNote";
    this.keyNote.style.cssText = NOTE_CSS;
    keyRow.appendChild(this.keyNote);
    section.card.appendChild(keyRow);

    this.testButton = button("Test endpoint", "testReviewer");
    this.testButton.addEventListener("click", () => void this.runTest());
    const testRow = settingsRow(
      "Test endpoint",
      this.testButton,
      {
        line: "Sends a tiny made-up change to the approved endpoint and shows the answer.",
        details: "The change has an obvious problem, so a working reviewer finds something.",
      },
    );
    this.testResult = document.createElement("div");
    this.testResult.dataset.role = "reviewerTestResult";
    this.testResult.style.cssText = NOTE_CSS;
    testRow.appendChild(this.testResult);
    section.card.appendChild(testRow);

    this.policyInput = document.createElement("textarea");
    this.policyInput.spellcheck = false;
    this.policyInput.style.cssText = TEXTAREA_CSS;
    this.policyInput.dataset.field = "reviewerPolicy";
    const policySave = button("Apply policy", "saveReviewerPolicy");
    policySave.addEventListener("click", () => void this.savePolicy(this.policyInput.value));
    const policyReset = button("Reset to default", "resetReviewerPolicy");
    policyReset.addEventListener("click", () => void this.savePolicy(null));
    const policyButtons = document.createElement("div");
    policyButtons.style.cssText = "display:flex;flex-wrap:wrap;gap:6px;align-items:center;padding-top:6px;";
    this.policyNote = document.createElement("div");
    this.policyNote.dataset.role = "reviewerPolicyNote";
    this.policyNote.style.cssText = NOTE_CSS;
    policyButtons.append(policySave, policyReset);
    section.card.appendChild(
      settingsBlock(
        helpNote("Policy", {
          line: "What the reviewer looks for. A policy that asks for less makes it flag less.",
          details:
            "Using your own text asks for your security key; Reset to default asks nothing. A repository cannot " +
            "replace it. Rules that keep the change's text as data are always added after it.",
        }),
        this.policyInput,
        policyButtons,
        this.policyNote,
      ),
    );
  }

  /** Read the settings (on opening the tab). Outside the app there is
   *  nothing to read, and the section stays empty. */
  async refresh(): Promise<void> {
    try {
      this.render(await this.api.get());
    } catch {
      // Outside Tauri there are no settings to show.
    }
  }

  /** The settings last shown (tests read it). */
  get shown(): ipc.ChangeReviewerDto | null {
    return this.current;
  }

  render(d: ipc.ChangeReviewerDto): void {
    this.current = d;
    this.switchSelect.value = d.enabled ? "on" : "off";
    if (document.activeElement !== this.urlInput) this.urlInput.value = d.baseUrl;
    if (document.activeElement !== this.modelInput) this.modelInput.value = d.model;
    this.endpointNote.textContent = endpointNote(d);
    this.keyNote.textContent = d.hasKey ? "A key is kept for this address." : "No key kept for this address.";
    if (document.activeElement !== this.policyInput) this.policyInput.value = d.policy;
    this.policyNote.textContent = policyNote(d);
  }

  private async saveEndpoint(): Promise<void> {
    const enabled = this.switchSelect.value === "on";
    this.saveButton.disabled = true;
    try {
      this.render(await this.api.set(enabled, this.urlInput.value, this.modelInput.value));
    } catch (err) {
      // Refused or not approved: the stored settings stand, as shown.
      if (this.current) this.render(this.current);
      this.endpointNote.textContent = `Not saved: ${errorText(err)}`;
    } finally {
      this.saveButton.disabled = false;
    }
  }

  private async saveKey(): Promise<void> {
    const key = this.keyInput.value;
    this.keyInput.value = "";
    try {
      this.render(await this.api.setKey(key));
    } catch (err) {
      this.keyNote.textContent = `Not saved: ${errorText(err)}`;
    }
  }

  private async clearKey(): Promise<void> {
    try {
      this.render(await this.api.clearKey());
    } catch (err) {
      this.keyNote.textContent = `Not cleared: ${errorText(err)}`;
    }
  }

  private async savePolicy(text: string | null): Promise<void> {
    try {
      this.render(await this.api.setPolicy(text));
    } catch (err) {
      this.policyNote.textContent = `Not saved: ${errorText(err)}`;
    }
  }

  private async runTest(): Promise<void> {
    this.testButton.disabled = true;
    this.testResult.textContent = "Asking the endpoint…";
    try {
      this.testResult.textContent = outcomeLines(await this.api.test()).join("\n");
    } catch (err) {
      this.testResult.textContent = `Not reviewed: ${errorText(err)}`;
    } finally {
      this.testButton.disabled = false;
    }
  }
}
