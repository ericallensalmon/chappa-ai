// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { ProjectIdentityEditor, type ProjectIdentityInfo } from "./project_identity_editor";

const FLUSH = async (): Promise<void> => {
  for (let i = 0; i < 4; i++) await Promise.resolve();
};

function harness(initial: ProjectIdentityInfo) {
  const state: ProjectIdentityInfo = { ...initial };
  const rename = vi.fn(async (name: string) => {
    if (name === "taken") throw new Error("name in use");
    state.name = name;
  });
  const setIdentity = vi.fn(async (initials: string | null, color: string | null) => {
    if (initials === "BAD") throw new Error("refused");
    state.initials = initials;
    state.color = color;
  });
  const editor = new ProjectIdentityEditor({ read: () => ({ ...state }), rename, setIdentity });
  const preview = (): HTMLElement => editor.preview.querySelector<HTMLElement>('[data-role="badge"]')!;
  return { state, rename, setIdentity, editor, preview };
}

describe("ProjectIdentityEditor", () => {
  it("shows the name, the stored initials over the derived placeholder, and the chosen colour", () => {
    const { editor, preview } = harness({ name: "Demo Project 2", initials: null, color: "teal" });
    expect(editor.nameInput.value).toBe("Demo Project 2");
    expect(editor.initialsInput.value).toBe("");
    expect(editor.initialsInput.placeholder).toBe("DP2");
    expect(preview().textContent).toBe("DP2");
    expect(preview().dataset.color).toBe("teal");
    const checked = [...editor.colorField.querySelectorAll<HTMLElement>('[aria-checked="true"]')].map((b) => b.dataset.color);
    expect(checked).toEqual(["teal"]);
    // ∅ first, then the palette.
    expect(editor.colorField.firstElementChild?.getAttribute("data-color")).toBe("auto");
  });

  it("previews typed name and initials live, before anything is saved", () => {
    const { editor, preview, rename, setIdentity } = harness({ name: "chappa-ai", initials: null, color: null });
    editor.nameInput.value = "lab cluster";
    editor.nameInput.dispatchEvent(new Event("input"));
    expect(preview().textContent).toBe("LC");
    expect(editor.initialsInput.placeholder).toBe("LC");
    editor.initialsInput.value = "xy";
    editor.initialsInput.dispatchEvent(new Event("input"));
    expect(preview().textContent).toBe("XY");
    expect(rename).not.toHaveBeenCalled();
    expect(setIdentity).not.toHaveBeenCalled();
  });

  it("commits a rename on change; blank and unchanged write nothing; a refused one snaps back", async () => {
    const { editor, rename, preview } = harness({ name: "chappa-ai", initials: null, color: null });
    editor.nameInput.value = "  ";
    editor.nameInput.dispatchEvent(new Event("change"));
    editor.nameInput.value = "chappa-ai";
    editor.nameInput.dispatchEvent(new Event("change"));
    expect(rename).not.toHaveBeenCalled();
    editor.nameInput.value = "taken";
    editor.nameInput.dispatchEvent(new Event("input"));
    editor.nameInput.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(rename).toHaveBeenCalledWith("taken");
    expect(editor.nameInput.value).toBe("chappa-ai");
    expect(preview().textContent).toBe("CA");
  });

  it("initials and colour write together, each keeping the other half; a refused write snaps back", async () => {
    const { editor, setIdentity, state } = harness({ name: "chappa-ai", initials: null, color: "green" });
    editor.initialsInput.value = "ch";
    editor.initialsInput.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(setIdentity).toHaveBeenLastCalledWith("CH", "green");
    editor.colorField.querySelector<HTMLButtonElement>('[data-color="pink"]')!.click();
    await FLUSH();
    expect(setIdentity).toHaveBeenLastCalledWith("CH", "pink");
    editor.colorField.querySelector<HTMLButtonElement>('[data-color="auto"]')!.click();
    await FLUSH();
    expect(setIdentity).toHaveBeenLastCalledWith("CH", null);
    // Clicking the colour already chosen writes nothing.
    const calls = setIdentity.mock.calls.length;
    editor.colorField.querySelector<HTMLButtonElement>('[data-color="auto"]')!.click();
    await FLUSH();
    expect(setIdentity.mock.calls.length).toBe(calls);
    editor.initialsInput.value = "bad";
    editor.initialsInput.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(state.initials).toBe("CH");
    expect(editor.initialsInput.value).toBe("CH");
  });
});
