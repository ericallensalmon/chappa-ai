// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  EXPOSED_LEAD,
  chooseStartFolder,
  exposedRefusal,
  offerExposedStart,
  rememberFolder,
  rememberedFolder,
} from "./start_folder";

const flush = async (): Promise<void> => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};
const message = () => document.querySelector<HTMLElement>(".chappa-dialog-message")?.textContent ?? "";
const button = (label: string): HTMLButtonElement =>
  [...document.querySelectorAll<HTMLButtonElement>(".chappa-dialog button")].find((b) => b.textContent === label)!;

afterEach(() => {
  document.body.textContent = "";
});

/** An in-memory Storage. */
function memoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (k) => map.get(k) ?? null,
    key: (i) => [...map.keys()][i] ?? null,
    removeItem: (k) => void map.delete(k),
    setItem: (k, v) => void map.set(k, v),
  };
}

describe("exposedRefusal", () => {
  it("reads what the refusal names and ignores other errors", () => {
    const home = `${EXPOSED_LEAD}your home folder (/home/dev) and could reach everything in it; choose a narrower folder for it, or start it from the app and confirm`;
    expect(exposedRefusal(home)).toBe("your home folder (/home/dev)");
    expect(exposedRefusal(new Error(`${EXPOSED_LEAD}the root of C:\\ and could reach everything in it; …`))).toBe("the root of C:\\");
    expect(exposedRefusal("refused: an agent may start processes only in its own project (1), not project 2")).toBeNull();
    expect(exposedRefusal("busy guard: 2 agents are busy")).toBeNull();
  });
});

describe("the remembered folder", () => {
  it("is kept per agent tool", () => {
    const storage = memoryStorage();
    expect(rememberedFolder(3, storage)).toBeNull();
    rememberFolder(3, "/home/dev/scratch", storage);
    expect(rememberedFolder(3, storage)).toBe("/home/dev/scratch");
    expect(rememberedFolder(4, storage)).toBeNull();
    expect(rememberedFolder(3, null)).toBeNull();
  });
});

describe("chooseStartFolder", () => {
  it("offers the remembered folder, else the scratch folder, and starts there", async () => {
    const pick = vi.fn(async () => null);
    const asked = chooseStartFolder("claude", null, "/data/app-agents", pick);
    expect(message()).toContain("Start claude in:");
    expect(message()).toContain("/data/app-agents (its own scratch folder)");
    button("Start").click();
    await expect(asked).resolves.toEqual({ folder: null });

    const again = chooseStartFolder("claude", "/home/dev/notes", "/data/app-agents", pick);
    expect(message()).toContain("/home/dev/notes");
    button("Start").click();
    await expect(again).resolves.toEqual({ folder: "/home/dev/notes" });
    expect(pick).not.toHaveBeenCalled();
  });

  it("picks a folder, goes back to the question when the picker is cancelled, and cancels", async () => {
    const pick = vi.fn<(title: string, start?: string) => Promise<string | null>>();
    pick.mockResolvedValueOnce(null).mockResolvedValueOnce("/home/dev/work");
    const asked = chooseStartFolder("claude", null, "/data/app-agents", pick);
    button("Choose folder…").click();
    await flush();
    expect(pick).toHaveBeenCalledWith("Choose the folder the agent starts in", "/data/app-agents");
    // The picker was cancelled: the question again.
    expect(message()).toContain("Start claude in:");
    button("Choose folder…").click();
    await expect(asked).resolves.toEqual({ folder: "/home/dev/work" });

    const cancelled = chooseStartFolder("claude", null, null, pick);
    button("Cancel").click();
    await expect(cancelled).resolves.toBeNull();
  });
});

describe("offerExposedStart", () => {
  it("warns with Choose folder / Start anyway / Cancel, Cancel first", async () => {
    const pick = vi.fn(async () => "/home/dev/project");
    const asked = offerExposedStart("your home folder (/home/dev)", pick);
    expect(message()).toBe("This agent will start in your home folder (/home/dev) and can reach everything in it.");
    expect(document.activeElement?.textContent).toBe("Cancel");
    button("Start anyway").click();
    await expect(asked).resolves.toEqual({ kind: "anyway" });

    const chosen = offerExposedStart("your home folder (/home/dev)", pick);
    button("Choose folder…").click();
    await expect(chosen).resolves.toEqual({ kind: "choose", folder: "/home/dev/project" });

    const cancelled = offerExposedStart("the root of /", pick);
    button("Cancel").click();
    await expect(cancelled).resolves.toBeNull();
  });
});
