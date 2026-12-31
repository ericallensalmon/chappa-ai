// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { RunPage, quarantinedFate, type RunPageDeps } from "./run_page";
import type { AutomationRunDto, QuarantinedDto } from "./runs_types";
import { NOW, run } from "./runs_fixtures";

function file(path: string, over: Partial<QuarantinedDto> = {}): QuarantinedDto {
  return {
    atUtc: "2026-12-01T00:00:00Z",
    step: "install",
    when: "after-script",
    path,
    package: "node_modules/left",
    size: 36,
    sha256: "ab".repeat(32),
    link: null,
    movedTo: `/data/quarantine/run-a/${path}`,
    kept: false,
    ...over,
  };
}

function page(r: AutomationRunDto): RunPage {
  const deps: RunPageDeps = {
    now: () => NOW,
    act: vi.fn(async () => {}),
    confirm: vi.fn(async () => true),
    openItem: () => true,
    openLink: vi.fn(async () => {}),
    openRecord: vi.fn(),
  };
  const p = new RunPage(deps, r, () => {});
  document.body.appendChild(p.el);
  return p;
}

afterEach(() => document.body.replaceChildren());

describe("instruction files from dependencies on a run's page", () => {
  it("lists each file with its package, size, hash and where it went", () => {
    const p = page(
      run("a", {
        quarantined: [
          file("node_modules/left/AGENTS.md"),
          file("node_modules/right/CLAUDE.md", { step: "work", when: "after-agent", package: "node_modules/right" }),
        ],
      }),
    );
    const box = p.el.querySelector(".chappa-auto-quarantined")!;
    expect(box.textContent).toContain("Agent files moved out of dependencies");
    const rows = [...box.querySelectorAll<HTMLElement>(".chappa-auto-quarantined-file")];
    expect(rows.map((r) => r.dataset.path)).toEqual(["node_modules/left/AGENTS.md", "node_modules/right/CLAUDE.md"]);
    expect(rows[0].textContent).toContain("from node_modules/left");
    expect(rows[0].textContent).toContain("36 bytes");
    expect(rows[0].textContent).toContain("sha256 abababababab");
    expect(rows[0].textContent).toContain("moved to /data/quarantine/run-a/node_modules/left/AGENTS.md");
    expect(rows[1].textContent).toContain("after-agent work");
  });

  it("shows nothing when nothing was found, and says when the project keeps them", () => {
    expect(page(run("a")).el.querySelector(".chappa-auto-quarantined")!.textContent).toBe("");
    const kept = page(run("b", { quarantined: [file("vendor/x/AGENTS.md", { kept: true, movedTo: null })] }));
    expect(kept.el.querySelector(".chappa-auto-quarantined")!.textContent).toContain("Agent files kept in dependencies");
    expect(quarantinedFate(file("x", { link: "/outside/cache/AGENTS.md", movedTo: null }))).toBe(
      "link removed (it pointed to /outside/cache/AGENTS.md)",
    );
  });
});
