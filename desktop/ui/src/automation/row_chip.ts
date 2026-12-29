// The chip a Work or pull request row carries while an automation run is
// working its item: the run's current step ("Review (round 2)"), a click
// opening the run's page in the Automation tab.

import type { RunLink } from "./runs_model";

/** What a Work or PRs view needs to draw the chip: the run a row links to
 *  (by the (source, key) pairs the row is known under), and opening it. */
export interface AutomationRowLinks {
  find(view: "work" | "prs", refs: readonly { sourceId: string; key: string }[]): RunLink | null;
  open(runId: string): void;
  /** The row menu's "Start automation" entries for the row `key` of the
   *  source `sourceId`: one per automation that can start on it (none
   *  while the engine offers none). */
  starts?(view: "work" | "prs", sourceId: string, key: string): Promise<{ label: string; title?: string; run(): void }[]>;
}

export const AUTOMATION_CHIP_CLASS = "chappa-auto-chip";

const CSS = `
.${AUTOMATION_CHIP_CLASS}{background:none;cursor:pointer;line-height:inherit;}
.${AUTOMATION_CHIP_CLASS}:hover{background:var(--ui-bg-selected);}
.${AUTOMATION_CHIP_CLASS}:focus-visible{outline:1px solid var(--ui-accent);outline-offset:1px;}
`;

let stylesInjected = false;

/** Injected with the first chip, so a view that never shows one draws
 *  exactly as before. */
function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = CSS;
  document.head.appendChild(el);
}

/** The chip as a button: a chip's look, its own click (the row's click is
 *  not also an open: `rowClickOpens` leaves buttons alone). */
export function automationChipEl(link: RunLink, open: (runId: string) => void): HTMLButtonElement {
  injectStyles();
  const b = document.createElement("button");
  b.type = "button";
  b.className = `chappa-sv-chip ${AUTOMATION_CHIP_CLASS}`;
  b.dataset.tone = link.tone;
  b.dataset.run = link.runId;
  b.textContent = `⟳ ${link.text}`;
  b.title = link.title;
  b.setAttribute("aria-label", link.title);
  b.addEventListener("mousedown", (e) => e.preventDefault());
  b.addEventListener("click", (e) => {
    e.stopPropagation();
    open(link.runId);
  });
  return b;
}
