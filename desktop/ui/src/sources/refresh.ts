// Refreshing a source page now instead of waiting for its next poll: which
// views feed each page, the header's Refresh button, the keys that ask for
// it, and what to say when there was nothing to do. Rust decides what is
// actually polled (and debounces it); this only asks.

import type * as ipc from "../ipc";
import { hasAppMod, shortcutLabel } from "../platform";
import type { RailView } from "../sources_store";

/** The source views each page is drawn from: a page's Refresh polls these
 *  and no others. Needs you gathers Work, PRs and the sources' own
 *  attention rows. */
export const PAGE_FEEDS: Record<RailView, readonly string[]> = {
  work: ["work"],
  prs: ["prs"],
  attention: ["work", "prs", "attention"],
  environment: ["environment"],
};

/**
 * Whether a key press asks to refresh: F5 (with any modifier), or the app
 * modifier + R (with or without Shift). These are also the webview's own
 * reload keys, which must never run: a reload would drop every pane.
 */
export function isRefreshKey(e: Pick<KeyboardEvent, "key" | "code" | "ctrlKey" | "metaKey" | "altKey">): boolean {
  if (e.key === "F5" || e.code === "F5") return true;
  if (e.altKey || !hasAppMod(e)) return false;
  return e.code === "KeyR" || e.key.toLowerCase() === "r";
}

/** Whether the refresh got a poll running (queued now, or joined one). */
export function refreshStarted(report: ipc.RefreshReportDto): boolean {
  return report.views.some((v) => v.outcome !== "just_refreshed");
}

/** The line to say after a refresh, or null when its result speaks for
 *  itself (the spinner, then the new "as of"). */
export function refreshText(report: ipc.RefreshReportDto): string | null {
  if (report.views.length > 0 && !refreshStarted(report)) return "Just refreshed: this is already the latest.";
  return null;
}

export const REFRESH_BUTTON_CLASS = "chappa-sv-refresh";

export const REFRESH_CSS = `
.${REFRESH_BUTTON_CLASS}{flex:none;display:inline-flex;align-items:center;justify-content:center;width:26px;height:26px;margin:0;padding:0;border:0;border-radius:var(--ui-radius-md);background:none;color:var(--ui-text-muted);font:600 15px var(--ui-font-sans);line-height:1;cursor:pointer;}
.${REFRESH_BUTTON_CLASS}:hover{background:var(--ui-bg-selected);color:var(--ui-text-strong);}
.${REFRESH_BUTTON_CLASS}:focus-visible{outline:1px solid var(--ui-accent);outline-offset:1px;}
.${REFRESH_BUTTON_CLASS} > span{display:inline-block;}
.${REFRESH_BUTTON_CLASS}.spinning > span{animation:chappa-sv-spin 0.9s linear infinite;}
@keyframes chappa-sv-spin{to{transform:rotate(360deg);}}
@media (prefers-reduced-motion: reduce){.${REFRESH_BUTTON_CLASS}.spinning > span{animation:none;opacity:.5;}}
`;

let stylesInjected = false;

/** The button's styles, added with the first button (a page with no
 *  Refresh draws exactly what it drew before). */
function injectStyles(): void {
  if (stylesInjected || typeof document === "undefined") return;
  stylesInjected = true;
  const el = document.createElement("style");
  el.textContent = REFRESH_CSS;
  document.head.appendChild(el);
}

/** A header's Refresh button: an icon with a tooltip naming its keys. */
export interface RefreshButton {
  readonly el: HTMLButtonElement;
  setSpinning(on: boolean): void;
}

export function refreshButton(onClick: () => void): RefreshButton {
  injectStyles();
  const el = document.createElement("button");
  el.type = "button";
  el.className = REFRESH_BUTTON_CLASS;
  el.dataset.action = "refresh";
  el.title = `Refresh now (F5 or ${shortcutLabel("Mod+R")})`;
  el.setAttribute("aria-label", "Refresh now");
  const glyph = document.createElement("span");
  glyph.setAttribute("aria-hidden", "true");
  glyph.textContent = "↻";
  el.appendChild(glyph);
  el.addEventListener("click", () => onClick());
  return {
    el,
    setSpinning(on: boolean) {
      el.classList.toggle("spinning", on);
      el.setAttribute("aria-busy", on ? "true" : "false");
    },
  };
}
