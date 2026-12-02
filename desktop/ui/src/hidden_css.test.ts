// The page's base stylesheet makes `hidden` win over any class that sets
// `display`, so an emptied box (a pending-approval note with nothing pending)
// is not drawn as a bare border and background.
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { LOCAL_STATUS_CSS } from "./sources/local_status";

describe("hidden elements stay hidden", () => {
  it("the base stylesheet hides every hidden element whatever its class sets", () => {
    const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
    expect(html).toMatch(/\[hidden\]\s*\{\s*display:\s*none\s*!important;?\s*\}/);
  });

  it("the local status block and its pending note hide on their own too", () => {
    expect(LOCAL_STATUS_CSS).toContain(".chappa-ls[hidden],.chappa-ls-pending[hidden]{display:none;}");
  });
});
