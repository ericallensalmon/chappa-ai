// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { copyDetailsButton, errorRefOf } from "./error_ref";

const flush = () => new Promise((r) => setTimeout(r, 0));

describe("error references", () => {
  it("finds the reference in the app's internal-error message and nothing else", () => {
    expect(errorRefOf("internal error (ref 0a1b2c3d); details are in the app log")).toBe("0a1b2c3d");
    expect(errorRefOf("chappa-ai answered 500: internal: internal error (ref deadbeef); details are in the app log")).toBe("deadbeef");
    expect(errorRefOf("no such project: 9")).toBeNull();
    expect(errorRefOf("(ref XYZ)")).toBeNull();
  });

  it("Copy details copies the remembered detail and never lets the click through", async () => {
    const written: string[] = [];
    const btn = copyDetailsButton("0a1b2c3d", {
      detail: async (r) => (r === "0a1b2c3d" ? "ref 0a1b2c3d (answered 500): sqlite: disk I/O error" : null),
      write: async (t) => void written.push(t),
    });
    const host = document.createElement("div");
    let dismissed = 0;
    host.addEventListener("click", () => (dismissed += 1));
    host.appendChild(btn);
    btn.click();
    await flush();
    expect(written).toEqual(["ref 0a1b2c3d (answered 500): sqlite: disk I/O error"]);
    expect(btn.textContent).toBe("Copied");
    expect(dismissed).toBe(0);
  });

  it("says the detail is only in the log once the app no longer remembers it", async () => {
    const written: string[] = [];
    const btn = copyDetailsButton("0a1b2c3d", { detail: async () => null, write: async (t) => void written.push(t) });
    btn.click();
    await flush();
    expect(written).toEqual([]);
    expect(btn.textContent).toBe("Only in the log file now");
  });
});
