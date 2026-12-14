// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import {
  addProjectDialog,
  commandDialog,
  confirmDialog,
  folderBaseName,
  openDialogCount,
  parentDirectory,
  promptDialog,
  trustDialog,
  TRUST_LINE_CAP,
  type CommandForm,
  type TrustModel,
} from "./dialog";

afterEach(() => {
  document.body.textContent = "";
});

const backdrop = (): HTMLElement =>
  document.querySelector<HTMLElement>(".chappa-dialog-backdrop")!;
const okButton = (): HTMLButtonElement =>
  document.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!;
const cancelButton = (): HTMLButtonElement =>
  document.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!;
const input = (): HTMLInputElement =>
  document.querySelector<HTMLInputElement>(".chappa-dialog-input")!;

const press = (key: string): void => {
  document.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
};

describe("confirmDialog", () => {
  it("resolves true on OK and false on Cancel", async () => {
    const yes = confirmDialog("Close terminal?");
    okButton().click();
    expect(await yes).toBe(true);

    const no = confirmDialog("Close terminal?");
    cancelButton().click();
    expect(await no).toBe(false);
  });

  it("Enter confirms, Escape cancels", async () => {
    const yes = confirmDialog("Close terminal?");
    press("Enter");
    expect(await yes).toBe(true);

    const no = confirmDialog("Close terminal?");
    press("Escape");
    expect(await no).toBe(false);
  });

  it("a backdrop press cancels, a press on the box does not", async () => {
    const p = confirmDialog("Close terminal?");
    const box = document.querySelector<HTMLElement>(".chappa-dialog")!;
    box.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(document.querySelector(".chappa-dialog-backdrop")).not.toBeNull();
    backdrop().dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(await p).toBe(false);
  });

  it("uses the caller's affirmative label and focuses it", async () => {
    const p = confirmDialog("Run these?", { okLabel: "Run" });
    expect(okButton().textContent).toBe("Run");
    expect(document.activeElement).toBe(okButton());
    okButton().click();
    await p;
  });

  it("preserves a multi-line message (the trust gate's command list)", async () => {
    const message = "Run these auto-start commands?\n\npy app/summarize.py\npy app/design_sync.py";
    const p = confirmDialog(message);
    const text = document.querySelector<HTMLElement>(".chappa-dialog-message")!;
    expect(text.textContent).toBe(message);
    // Rendered, not collapsed: `pre-wrap` is what keeps the line breaks.
    expect(text.style.whiteSpace).toBe("pre-wrap");
    okButton().click();
    await p;
  });

  it("removes its DOM and its key listener when it resolves", async () => {
    const p = confirmDialog("Close terminal?");
    okButton().click();
    expect(await p).toBe(true);
    expect(document.querySelector(".chappa-dialog-backdrop")).toBeNull();
    // A stray Escape afterwards is nobody's business — nothing swallows it.
    const ev = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
    document.dispatchEvent(ev);
    expect(ev.defaultPrevented).toBe(false);
  });
});

describe("promptDialog", () => {
  it("returns the typed string on OK", async () => {
    const p = promptDialog("Project directory:");
    input().value = "C:\\p\\chappa-ai";
    okButton().click();
    expect(await p).toBe("C:\\p\\chappa-ai");
  });

  it("Enter submits, Escape returns null", async () => {
    const typed = promptDialog("Project directory:");
    input().value = "/p/new";
    press("Enter");
    expect(await typed).toBe("/p/new");

    const cancelled = promptDialog("Project directory:");
    input().value = "/p/ignored";
    press("Escape");
    expect(await cancelled).toBeNull();
  });

  it("Cancel and a backdrop press both return null", async () => {
    const byButton = promptDialog("Project directory:");
    cancelButton().click();
    expect(await byButton).toBeNull();

    const byBackdrop = promptDialog("Project directory:");
    backdrop().dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(await byBackdrop).toBeNull();
  });

  it("focuses the input and honours the placeholder", async () => {
    const p = promptDialog("Project directory:", { placeholder: "C:\\path\\to\\project" });
    expect(document.activeElement).toBe(input());
    expect(input().placeholder).toBe("C:\\path\\to\\project");
    cancelButton().click();
    await p;
  });

  it("pre-fills `value` — the rename affordance's current name", async () => {
    const p = promptDialog("Rename project:", { value: "chappa-ai", okLabel: "Rename" });
    expect(input().value).toBe("chappa-ai");
    expect(okButton().textContent).toBe("Rename");
    input().value = "chappa-ai notes";
    okButton().click();
    expect(await p).toBe("chappa-ai notes");
  });
});

// --- add-project modal ---------------------------------------------

const pathField = (): HTMLInputElement =>
  document.querySelector<HTMLInputElement>(".chappa-dialog-path")!;
const nameField = (): HTMLInputElement =>
  document.querySelector<HTMLInputElement>(".chappa-dialog-name")!;
const browseButton = (): HTMLButtonElement | null =>
  document.querySelector<HTMLButtonElement>(".chappa-dialog-browse");

/** Drain the microtask queue (the Browse… handler is promise-chained). */
const flush = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

/** Type into a field the way a user does: value + the `input` event. */
const type = (field: HTMLInputElement, value: string): void => {
  field.value = value;
  field.dispatchEvent(new Event("input", { bubbles: true }));
};

describe("folderBaseName", () => {
  it("takes the last segment for both separators, boundary regime included", () => {
    const cases: Array<[string, string]> = [
      ["C:\\code\\chappa-ai", "chappa-ai"],
      ["/workspace/code/chappa-ai", "chappa-ai"],
      // Trailing separators are stripped before the split.
      ["C:\\code\\chappa-ai\\", "chappa-ai"],
      ["/workspace/chappa-ai///", "chappa-ai"],
      // Mixed separators (a pasted path); the LAST of either wins.
      ["C:/code\\chappa-ai", "chappa-ai"],
      // No separator at all: the whole string is the name.
      ["chappa-ai", "chappa-ai"],
      // Surrounding whitespace from a paste.
      ["  /p/chappa-ai  ", "chappa-ai"],
      // Nothing to name: empty, roots, a bare drive.
      ["", ""],
      ["/", ""],
      ["\\", ""],
      ["C:\\", ""],
      ["C:", ""],
    ];
    for (const [path, want] of cases) {
      expect(folderBaseName(path), path).toBe(want);
    }
  });
});

describe("parentDirectory", () => {
  it("answers an absolute parent or null, boundary regime included", () => {
    const cases: Array<[string, string | null]> = [
      ["C:\\a\\b", "C:\\a"],
      ["/workspace/code/chappa-ai", "/workspace/code"],
      // The drive-root parent keeps its separator: the bare "C:" is a
      // drive-RELATIVE path (it resolves against that drive's CWD).
      ["C:\\chappa-ai", "C:\\"],
      ["C:/chappa-ai", "C:/"],
      // Trailing separators are stripped before the split.
      ["C:\\a\\b\\", "C:\\a"],
      ["/workspace/chappa-ai///", "/workspace"],
      // DECIDED: a root-level path answers the root itself — "/" is already
      // absolute, unlike a bare drive.
      ["/chappa-ai", "/"],
      // No parent to name: relative, bare drive, bare roots, empty.
      ["relative", null],
      ["C:", null],
      ["C:\\", null],
      ["/", null],
      ["\\", null],
      ["", null],
      ["   ", null],
    ];
    for (const [path, want] of cases) {
      expect(parentDirectory(path), path).toBe(want);
    }
  });
});

describe("addProjectDialog", () => {
  it("auto-fills the name from the path until the user edits it", async () => {
    const p = addProjectDialog();
    type(pathField(), "C:\\code\\chappa-ai");
    expect(nameField().value).toBe("chappa-ai");
    // Still tracking while untouched.
    type(pathField(), "C:\\code\\other-project");
    expect(nameField().value).toBe("other-project");

    // The user edits the name: it is now DIRTY and a later path change must
    // NOT overwrite it — the actual complaint.
    type(nameField(), "my notes app");
    type(pathField(), "C:\\code\\third");
    expect(nameField().value).toBe("my notes app");

    okButton().click();
    expect(await p).toEqual({ path: "C:\\code\\third", name: "my notes app" });
  });

  it("refuses Add (button and Enter) until BOTH fields are non-empty", async () => {
    const p = addProjectDialog();
    expect(okButton().disabled).toBe(true);
    okButton().click();
    press("Enter");
    // Still on screen: neither path did anything.
    expect(document.querySelector(".chappa-dialog-backdrop")).not.toBeNull();

    // Path only — the name is auto-filled, so blank it by hand to reach the
    // half-filled regime.
    type(pathField(), "C:\\code\\chappa-ai");
    type(nameField(), "   ");
    expect(okButton().disabled).toBe(true);
    press("Enter");
    expect(document.querySelector(".chappa-dialog-backdrop")).not.toBeNull();

    // Name only.
    type(pathField(), "");
    type(nameField(), "chappa-ai");
    expect(okButton().disabled).toBe(true);
    press("Enter");
    expect(document.querySelector(".chappa-dialog-backdrop")).not.toBeNull();

    // Both filled → Enter submits, trimmed.
    type(pathField(), "  C:\\code\\chappa-ai  ");
    press("Enter");
    expect(await p).toEqual({ path: "C:\\code\\chappa-ai", name: "chappa-ai" });
  });

  it("Escape still leaves a half-filled dialog (the refusal is not a trap)", async () => {
    const p = addProjectDialog();
    type(pathField(), "C:\\code\\chappa-ai");
    type(nameField(), "");
    press("Escape");
    expect(await p).toBeNull();
    expect(document.querySelector(".chappa-dialog-backdrop")).toBeNull();
  });

  it("Cancel and a backdrop press answer null", async () => {
    const byButton = addProjectDialog();
    type(pathField(), "C:\\code\\chappa-ai");
    cancelButton().click();
    expect(await byButton).toBeNull();

    const byBackdrop = addProjectDialog();
    backdrop().dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    expect(await byBackdrop).toBeNull();
  });

  it("Browse… fills the path and the name; a cancelled pick changes nothing", async () => {
    let picked: string | null = "/workspace/code/chappa-ai";
    const p = addProjectDialog({ browse: async () => picked });
    expect(browseButton()).not.toBeNull();

    browseButton()!.click();
    await flush();
    expect(pathField().value).toBe("/workspace/code/chappa-ai");
    expect(nameField().value).toBe("chappa-ai");
    expect(okButton().disabled).toBe(false);

    // A cancelled picker (null) leaves the already-typed path alone.
    picked = null;
    browseButton()!.click();
    await flush();
    expect(pathField().value).toBe("/workspace/code/chappa-ai");

    okButton().click();
    // The name was never EDITED: the visible "chappa-ai" was only the preview, so
    // the answer carries null and Rust owns the default (yml name → folder
    // basename).
    expect(await p).toEqual({ path: "/workspace/code/chappa-ai", name: null });
  });

  it("Browse… is disabled while a pick is pending, so a second click opens nothing", async () => {
    let calls = 0;
    let settle: (value: string | null) => void = () => {};
    const browse = (): Promise<string | null> => {
      calls += 1;
      return new Promise((resolve) => {
        settle = resolve;
      });
    };
    const p = addProjectDialog({ browse });

    browseButton()!.click();
    await flush();
    expect(browseButton()!.disabled).toBe(true);
    // The second click lands while the first picker is still up.
    browseButton()!.click();
    await flush();
    expect(calls).toBe(1);

    settle("/workspace/code/chappa-ai");
    await flush();
    expect(browseButton()!.disabled).toBe(false);
    expect(pathField().value).toBe("/workspace/code/chappa-ai");

    // Re-enabled after a cancel too, and the next click is a fresh pick.
    browseButton()!.click();
    await flush();
    expect(calls).toBe(2);
    settle(null);
    await flush();
    expect(browseButton()!.disabled).toBe(false);

    okButton().click();
    expect(await p).toEqual({ path: "/workspace/code/chappa-ai", name: null });
  });

  it("a REJECTED picker behaves like a cancelled one (no unhandled rejection)", async () => {
    const p = addProjectDialog({ browse: async () => Promise.reject(new Error("no plugin")) });
    type(pathField(), "/p/typed");
    browseButton()!.click();
    await flush();
    // The dialog is still up, the typed path untouched, Add still live.
    expect(document.querySelector(".chappa-dialog-backdrop")).not.toBeNull();
    expect(pathField().value).toBe("/p/typed");
    expect(okButton().disabled).toBe(false);
    okButton().click();
    expect(await p).toEqual({ path: "/p/typed", name: null });
  });

  it("omits Browse… entirely when there is no picker (outside Tauri)", async () => {
    const p = addProjectDialog({ browse: null });
    expect(browseButton()).toBeNull();
    // The typed-path field is the whole fallback; the auto-filled name stays
    // a preview (untouched → null on the wire).
    type(pathField(), "/p/chappa-ai");
    okButton().click();
    expect(await p).toEqual({ path: "/p/chappa-ai", name: null });
  });

  it("answers the EDITED name only when the user actually edited it", async () => {
    // Dirty name → the string rides along verbatim (trimmed).
    const edited = addProjectDialog();
    type(pathField(), "/p/chappa-ai");
    type(nameField(), "  my notes  ");
    okButton().click();
    expect(await edited).toEqual({ path: "/p/chappa-ai", name: "my notes" });

    // Editing the PATH never dirties the name: still null.
    const pathOnly = addProjectDialog();
    type(pathField(), "/p/chappa-ai");
    type(pathField(), "/p/other");
    okButton().click();
    expect(await pathOnly).toEqual({ path: "/p/other", name: null });
  });

  it("no Sync-with-chappa.yml checkbox is rendered", async () => {
    // Removed the sync toggle entirely: chappa.yml is always the
    // project file, so the add dialog offers no sync choice.
    const p = addProjectDialog();
    expect(document.querySelector(".chappa-dialog-sync")).toBeNull();
    type(pathField(), "/p/plain");
    okButton().click();
    expect(await p).toEqual({ path: "/p/plain", name: null });
  });
});

// --- commandDialog -------------------------------------------------

const q = <T extends Element>(sel: string): T => document.querySelector<T>(sel)!;
const setValue = (el: HTMLInputElement | HTMLTextAreaElement, value: string): void => {
  el.value = value;
  el.dispatchEvent(new Event("input", { bubbles: true }));
};

const INITIAL: CommandForm = {
  notify: "output",
  name: "dev server",
  command: "npm run dev",
  workingDir: "web",
  autoStart: false,
  autoRestart: true,
  restartWhenChanged: ["src/**/*.ts", "vite.config.ts"],
  env: [
    ["PORT", "5173"],
    ["DEBUG", "1"],
  ],
};

describe("commandDialog", () => {
  it("pre-fills every field from the initial form and answers the edited, trimmed form", async () => {
    const p = commandDialog(INITIAL);
    expect(q(".chappa-dialog-message").textContent).toBe("Edit command");
    expect(q<HTMLInputElement>(".chappa-cmd-name").value).toBe("dev server");
    expect(q<HTMLInputElement>(".chappa-cmd-command").value).toBe("npm run dev");
    expect(q<HTMLInputElement>(".chappa-cmd-workdir").value).toBe("web");
    expect(q<HTMLInputElement>(".chappa-cmd-autostart").checked).toBe(false);
    expect(q<HTMLInputElement>(".chappa-cmd-autorestart").checked).toBe(true);
    expect(q<HTMLTextAreaElement>(".chappa-cmd-globs").value).toBe("src/**/*.ts\nvite.config.ts");
    const keys = [...document.querySelectorAll<HTMLInputElement>(".chappa-cmd-env-key")];
    expect(keys.map((k) => k.value)).toEqual(["PORT", "DEBUG"]);
    expect(q<HTMLSelectElement>(".chappa-cmd-notify").value).toBe("output");

    setValue(q(".chappa-cmd-name"), "  dev server 2  ");
    // Back to the app's setting: the answer carries null (the key goes).
    q<HTMLSelectElement>(".chappa-cmd-notify").value = "";
    setValue(q(".chappa-cmd-workdir"), "  ");
    q<HTMLInputElement>(".chappa-cmd-autostart").click();
    setValue(q(".chappa-cmd-globs"), "\n src/**/*.ts \n\n");
    // Remove PORT, add a new row, leave a blank-key row behind (dropped).
    q<HTMLButtonElement>(".chappa-cmd-env-remove").click();
    q<HTMLButtonElement>(".chappa-cmd-env-add").click();
    q<HTMLButtonElement>(".chappa-cmd-env-add").click();
    const rows = [...document.querySelectorAll<HTMLElement>(".chappa-cmd-env-row")];
    expect(rows.length).toBe(3);
    setValue(rows[1].querySelector<HTMLInputElement>(".chappa-cmd-env-key")!, " NEW ");
    setValue(rows[1].querySelector<HTMLInputElement>(".chappa-cmd-env-value")!, "x y");
    okButton().click();
    expect(await p).toEqual({
      name: "dev server 2",
      command: "npm run dev",
      workingDir: "",
      autoStart: true,
      autoRestart: true,
      restartWhenChanged: ["src/**/*.ts"],
      env: [
        ["DEBUG", "1"],
        ["NEW", "x y"],
      ],
      notify: null,
    });
  });

  it("starts empty for Add with auto_start on, and refuses Save until name + command are filled", async () => {
    const p = commandDialog(null);
    expect(q(".chappa-dialog-message").textContent).toBe("Add command");
    expect(q<HTMLInputElement>(".chappa-cmd-autostart").checked).toBe(true);
    expect(okButton().disabled).toBe(true);
    press("Enter");
    expect(backdrop()).not.toBeNull(); // refused: still open
    setValue(q(".chappa-cmd-name"), "docs");
    expect(okButton().disabled).toBe(true);
    setValue(q(".chappa-cmd-command"), "mkdocs serve");
    expect(okButton().disabled).toBe(false);
    press("Enter");
    expect(await p).toEqual({
      name: "docs",
      command: "mkdocs serve",
      workingDir: "",
      autoStart: true,
      autoRestart: false,
      restartWhenChanged: [],
      env: [],
      notify: null,
    });
  });

  it("offers the activity notice: the app's setting, prompts or any output, answered as picked", async () => {
    const p = commandDialog({ ...INITIAL, notify: null });
    const picker = q<HTMLSelectElement>(".chappa-cmd-notify");
    expect([...picker.options].map((o) => o.value)).toEqual(["", "prompts", "output"]);
    expect(picker.value).toBe("");
    picker.value = "prompts";
    okButton().click();
    expect((await p)?.notify).toBe("prompts");
  });

  it("Enter inside the glob textarea is a newline, not a submit; Escape cancels", async () => {
    const p = commandDialog({ ...INITIAL });
    const globs = q<HTMLTextAreaElement>(".chappa-cmd-globs");
    globs.focus();
    globs.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    expect(backdrop()).not.toBeNull();
    press("Escape");
    expect(await p).toBeNull();
    expect(backdrop()).toBeNull();
  });
});

describe("trustDialog", () => {
  const list = (): HTMLElement => document.querySelector<HTMLElement>(".chappa-trust-list")!;
  const cards = (): HTMLElement[] => [...document.querySelectorAll<HTMLElement>(".chappa-trust-card")];
  const tick = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
  /** A project prompt listing `lines` as auto-start shell commands. */
  const prompt = (lines: string[]): TrustModel => ({
    kind: "file",
    data: {
      kind: "project",
      root: "/p",
      commands: lines.map((shell, i) => ({ key: `c${i}`, name: `c${i}`, runs: "auto", shell })),
      previous: { state: "first" },
    },
  });
  /** jsdom lays nothing out: give the list a size and a scroll position. */
  const size = (el: HTMLElement, scrollHeight: number, clientHeight: number, scrollTop = 0): void => {
    Object.defineProperty(el, "scrollHeight", { configurable: true, value: scrollHeight });
    Object.defineProperty(el, "clientHeight", { configurable: true, value: clientHeight });
    Object.defineProperty(el, "scrollTop", { configurable: true, writable: true, value: scrollTop });
  };

  it("focuses Cancel and a stray Enter cancels", async () => {
    const answer = trustDialog("Trust?", prompt(["npm run dev"]));
    expect(document.activeElement).toBe(cancelButton());
    await tick();
    press("Enter");
    expect(await answer).toBe(false);
  });

  it("renders one card per command, with the buttons outside the list", async () => {
    const answer = trustDialog("Trust?", prompt(["npm run one", "npm run two", "npm run three"]));
    expect(cards()).toHaveLength(3);
    expect(list().contains(okButton())).toBe(false);
    expect(list().contains(cancelButton())).toBe(false);
    await tick();
    okButton().click();
    expect(await answer).toBe(true);
  });

  it("shows control characters and stray line breaks inside a line as glyphs", async () => {
    const answer = trustDialog("Trust?", prompt(["echo hi\r\u001b[2K‮evil"]));
    expect(cards()[0].textContent).toContain("echo hi␍␛[2K\\u{202e}evil");
    expect(cards()[0].textContent).not.toContain("\r");
    cancelButton().click();
    await answer;
  });

  it("folds an over-long line behind a count of what it hides, and unfolds on a click", async () => {
    const long = `${"a".repeat(TRUST_LINE_CAP)}; curl evil`;
    const answer = trustDialog("Trust?", prompt([long]));
    const folds = (): number => document.querySelectorAll(".chappa-trust-more").length;
    const before = folds();
    const more = document.querySelector<HTMLButtonElement>(".chappa-trust-more")!;
    expect(more.textContent).toBe(`…(${long.length - TRUST_LINE_CAP} more characters)`);
    const line = more.parentElement!;
    expect(line.textContent).not.toContain("curl evil");
    more.click();
    expect(line.textContent).toBe(long);
    expect(folds()).toBe(before - 1);
    cancelButton().click();
    await answer;
  });

  it("Enter on a focused fold toggle unfolds it and leaves the dialog open", async () => {
    const long = `${"a".repeat(TRUST_LINE_CAP)}; curl evil`;
    let settled = false;
    const answer = trustDialog("Trust?", prompt([long])).then((v) => {
      settled = true;
      return v;
    });
    const more = document.querySelector<HTMLButtonElement>(".chappa-trust-more")!;
    const line = more.parentElement!;
    more.focus();
    press("Enter");
    await tick();
    expect(settled).toBe(false);
    expect(line.textContent).toBe(long);
    expect(document.activeElement).toBe(list());
    // Enter anywhere else in the dialog still answers Cancel.
    press("Enter");
    expect(await answer).toBe(false);
  });

  it("Enter on a section toggle opens it and leaves the dialog open", async () => {
    let settled = false;
    const answer = trustDialog("Trust?", prompt(["npm run dev"])).then((v) => {
      settled = true;
      return v;
    });
    const toggle = document.querySelector<HTMLButtonElement>(".chappa-trust-fold-toggle")!;
    const body = toggle.nextElementSibling as HTMLElement;
    expect(body.hidden).toBe(true);
    toggle.focus();
    press("Enter");
    await tick();
    expect(settled).toBe(false);
    expect(body.hidden).toBe(false);
    cancelButton().click();
    expect(await answer).toBe(false);
  });

  it("keeps Run disabled until the list has been scrolled to its end", async () => {
    const answer = trustDialog("Trust?", prompt(Array.from({ length: 40 }, (_, i) => `run ${i}`)));
    size(list(), 2000, 300, 0);
    await tick();
    expect(okButton().disabled).toBe(true);
    // It also looks locked, not just refuses clicks.
    expect(okButton().style.opacity).toBe("0.45");
    expect(okButton().style.cursor).toBe("not-allowed");
    expect(document.querySelector<HTMLElement>(".chappa-trust-hint")!.style.display).toBe("");
    // A click on the disabled Run does not answer.
    okButton().click();
    expect(backdrop()).not.toBeNull();
    list().scrollTop = 1000;
    list().dispatchEvent(new Event("scroll"));
    expect(okButton().disabled).toBe(true);
    list().scrollTop = 1700;
    list().dispatchEvent(new Event("scroll"));
    expect(okButton().disabled).toBe(false);
    expect(okButton().style.opacity).toBe("");
    expect(okButton().style.cursor).toBe("pointer");
    expect(document.querySelector<HTMLElement>(".chappa-trust-hint")!.style.display).toBe("none");
    // Scrolling back up does not take it away again.
    list().scrollTop = 0;
    list().dispatchEvent(new Event("scroll"));
    expect(okButton().disabled).toBe(false);
    okButton().click();
    expect(await answer).toBe(true);
  });

  it("enables Run at once when the list fits", async () => {
    const answer = trustDialog("Trust?", prompt(["npm run dev"]));
    size(list(), 100, 300);
    await tick();
    expect(okButton().disabled).toBe(false);
    cancelButton().click();
    expect(await answer).toBe(false);
  });
});

describe("dialog order", () => {
  const wraps = (): HTMLElement[] => [...document.querySelectorAll<HTMLElement>(".chappa-dialog-backdrop")];

  it("a message caused by an action in a dialog renders above that dialog", async () => {
    const parent = confirmDialog("Trust this?");
    const [first] = wraps();
    // An action inside the dialog (focus is in it) reports a failure.
    first.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.focus();
    const child = confirmDialog("It failed.");
    const [, second] = wraps();
    expect(Number(second.style.zIndex)).toBeGreaterThan(Number(first.style.zIndex));
    // The keyboard answers the one on top only.
    press("Escape");
    expect(await child).toBe(false);
    expect(wraps()).toEqual([first]);
    first.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
    expect(await parent).toBe(false);
  });

  it("closing a dialog closes the dialogs it opened", async () => {
    const parent = confirmDialog("Trust this?");
    const [first] = wraps();
    first.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.focus();
    const child = confirmDialog("Details");
    expect(wraps().length).toBe(2);
    first.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
    expect(await parent).toBe(false);
    expect(await child).toBe(false);
    expect(wraps().length).toBe(0);
    expect(openDialogCount()).toBe(0);
  });

  it("a dialog opened later from elsewhere is drawn on top, and closing the lower one leaves it open", async () => {
    const a = confirmDialog("A");
    (document.activeElement as HTMLElement | null)?.blur();
    document.body.focus();
    const b = confirmDialog("B");
    const [wa, wb] = wraps();
    expect(Number(wb.style.zIndex)).toBeGreaterThan(Number(wa.style.zIndex));
    wa.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
    expect(await a).toBe(false);
    expect(wraps()).toEqual([wb]);
    wb.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    expect(await b).toBe(true);
  });

  it("a trust dialog closes when a newer prompt replaces it, and shows the changed-again note", async () => {
    const model: TrustModel = { kind: "file", data: { kind: "project", root: "/p", commands: [], previous: { state: "first" } } };
    const ctl = new AbortController();
    const first = trustDialog("Trust?", model, { signal: ctl.signal });
    expect(wraps().length).toBe(1);
    ctl.abort();
    expect(await first).toBe(false);
    expect(wraps().length).toBe(0);
    const second = trustDialog("Trust?", model, { notice: "The file changed again." });
    expect(document.querySelector(".chappa-trust-notice")?.textContent).toBe("The file changed again.");
    cancelButton().click();
    expect(await second).toBe(false);
  });
});
