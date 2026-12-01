// An internal error's reference in a message the person sees.
//
// The app answers an internal failure with "internal error (ref 1a2b3c4d);
// details are in the app log" and keeps the detail behind it. Wherever such
// a message is shown, "Copy details" puts that detail on the clipboard, so
// the person can read or report it without opening the log file.

const REF = /\(ref ([0-9a-f]{8})\)/;

/** The reference in `text`, or null. */
export function errorRefOf(text: string): string | null {
  return REF.exec(text)?.[1] ?? null;
}

export interface CopyDetailsDeps {
  /** The remembered detail, or null once it has been dropped from memory. */
  detail: (reference: string) => Promise<string | null>;
  write: (text: string) => Promise<void>;
}

/** A "Copy details" button for `reference`. Its click never reaches the
 *  surface it sits on (a toast dismisses on click). */
export function copyDetailsButton(reference: string, deps: CopyDetailsDeps): HTMLButtonElement {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chappa-copy-details";
  btn.dataset.ref = reference;
  btn.textContent = "Copy details";
  btn.style.cssText =
    "margin-left:8px;border:1px solid var(--ui-border-emphasis);border-radius:var(--ui-radius-sm);background:var(--ui-bg-control);color:var(--ui-text);" +
    "font:var(--ui-size-caption) var(--ui-font-sans);padding:1px 6px;cursor:pointer;";
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    void (async () => {
      try {
        const detail = await deps.detail(reference);
        if (detail === null) {
          btn.textContent = "Only in the log file now";
          return;
        }
        await deps.write(detail);
        btn.textContent = "Copied";
      } catch (err) {
        btn.textContent = `Not copied: ${err instanceof Error ? err.message : String(err)}`;
      }
    })();
  });
  return btn;
}
