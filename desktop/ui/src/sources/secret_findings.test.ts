// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import type * as ipc from "../ipc";
import { FILES_SHOWN, hitsText, readSecretFindings, secretFindingsEl, type SecretFindings } from "./secret_findings";
import { bannerEl, readBanners, type SectionsContext } from "./sections";
import type { SourceViewDeps } from "./view_common";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const ok: ipc.ActionVerdictDto = { enabled: true, reason: null, hidden: false, cwd: null, tool: null };
const WT = ".work/ABC-1/src/api-1a2b3c4d";

function deps(over: Partial<SourceViewDeps> = {}): SourceViewDeps {
  return {
    actions: vi.fn(async () => []),
    run: vi.fn(async () => ({ kind: "done", message: "" }) as ipc.ActionOutcomeDto),
    openLink: vi.fn(async () => {}),
    onClose: vi.fn(),
    say: vi.fn(),
    now: () => Date.parse("2026-01-15T10:03:00Z"),
    ...over,
  };
}

const target = { sourceId: "stack", sourceLabel: "Stack", view: "environment", key: null };
const ctx = (over: Partial<SectionsContext> = {}): SectionsContext => ({ sourceId: "stack", target, version: "stack:1", ...over });

const ack = (file: string) => ({
  kind: "endpoint",
  id: `secret-scan-ack:${file.length.toString(16).padStart(16, "0")}`,
  label: "Acknowledge this file",
  mutates: true,
  confirm: `Acknowledge the findings in ${file}`,
  note: "required",
  params: { fingerprint: "f", file },
});

/** As the stack sends it: one worktree, five files, seven findings. */
function wire(): Record<string, unknown> {
  const file = (path: string, hits: unknown[], testData = false) => ({
    path,
    file: `${WT}/${path}`,
    open: `/srv/example/${WT}/${path}`,
    testData,
    hits,
    actions: [ack(`${WT}/${path}`)],
  });
  return {
    summary: "7 possible secrets in api (ABC-1's worktree) · agents are blocked until fixed or acknowledged",
    total: 7,
    groups: [
      {
        title: "api (ABC-1's worktree)",
        root: WT,
        count: 7,
        files: [
          file(".env", [
            { line: 1, rule: "generic-api-key", ruleText: "API key" },
            { line: 2, rule: "generic-api-key", ruleText: "API key" },
            { line: 4, rule: "inline-credential-assignment", ruleText: "credential in a setting" },
          ]),
          file("config/settings.json", [{ line: 9, rule: "github-pat", ruleText: "GitHub token", commit: "1a2b3c4d" }]),
          file("test/sample.txt", [{ line: 3, rule: "generic-api-key", ruleText: "API key" }], true),
          file("docs/setup.md", [{ line: 12, rule: "jwt", ruleText: "JSON web token" }]),
          file("scripts/deploy.sh", [{ rule: "private-key", ruleText: "private key" }]),
        ],
      },
    ],
  };
}

const read = (v: unknown = wire()): SecretFindings => readSecretFindings(v, (a) => (Array.isArray(a) ? (a as never) : []))!;

function draw(f: SecretFindings, over: { open?: boolean; openFile?: (p: string, l?: number) => void } = {}) {
  const setOpen = vi.fn();
  const actionsCell = vi.fn(() => document.createElement("span"));
  const el = secretFindingsEl(f, { open: over.open ?? false, setOpen, actionsCell, ...(over.openFile ? { openFile: over.openFile } : {}) });
  return { el, setOpen, actionsCell };
}

const texts = (root: HTMLElement, sel: string): string[] => [...root.querySelectorAll<HTMLElement>(sel)].map((e) => e.textContent ?? "");

describe("secret-scan findings in a banner", () => {
  it("reads the list as sent and nothing that does not read", () => {
    const f = read();
    expect(f.total).toBe(7);
    expect(f.groups[0].files.map((x) => x.path)).toEqual([".env", "config/settings.json", "test/sample.txt", "docs/setup.md", "scripts/deploy.sh"]);
    expect(f.groups[0].files[1].hits[0]).toEqual({ line: 9, rule: "github-pat", ruleText: "GitHub token", commit: "1a2b3c4d" });
    expect(readSecretFindings(undefined, () => [])).toBeNull();
    expect(readSecretFindings({ summary: "x", groups: [{ files: [{ hits: [] }] }] }, () => [])).toBeNull();
  });

  it("one summary line, then files from the repository root with their lines and rules in words, folded after the first few", () => {
    const { el, setOpen } = draw(read());
    expect(texts(el, ".chappa-sf-summary")).toEqual(["7 possible secrets in api (ABC-1's worktree) · agents are blocked until fixed or acknowledged"]);
    // One group: no group title line.
    expect(el.querySelector(".chappa-sf-group")).toBeNull();
    expect(texts(el, ".chappa-sf-path")).toEqual([".env", "config/settings.json", "test/sample.txt"]);
    expect(FILES_SHOWN).toBe(3);
    expect(texts(el, ".chappa-sf-hits")).toEqual([
      "API key — lines 1, 2 · credential in a setting — line 4",
      "GitHub token — line 9 (commit 1a2b3c4d)",
      "API key — line 3",
    ]);
    const more = el.querySelector<HTMLButtonElement>(".chappa-sf-more")!;
    expect(more.textContent).toBe("Show all 7");
    more.click();
    expect(setOpen).toHaveBeenCalledWith(true);
    const all = draw(read(), { open: true }).el;
    expect(texts(all, ".chappa-sf-path")).toHaveLength(5);
    expect(all.querySelector(".chappa-sf-more")?.textContent).toBe("Show fewer");
    expect(hitsText([{ line: null, rule: "private-key", ruleText: "private key", commit: null }])).toBe("private key — the whole file");
  });

  it("a file under a test folder carries a test-data hint, never anything that passes it", () => {
    const { el, actionsCell } = draw(read());
    const rows = [...el.querySelectorAll<HTMLElement>(".chappa-sf-file")];
    expect(rows.map((r) => r.querySelector(".chappa-sf-test")?.textContent ?? "")).toEqual(["", "", "test data?"]);
    // The hinted file still has its acknowledge, like every other file.
    expect(actionsCell).toHaveBeenCalledTimes(3);
    expect(actionsCell.mock.calls.map((c) => (c as unknown as [{ params: { file: string } }[]])[0][0].params.file)).toEqual([
      `${WT}/.env`,
      `${WT}/config/settings.json`,
      `${WT}/test/sample.txt`,
    ]);
  });

  it("a file opens at its first line; without an opener its name is not a button that does anything", () => {
    const openFile = vi.fn();
    const { el } = draw(read(), { openFile });
    const [first, second] = el.querySelectorAll<HTMLButtonElement>(".chappa-sf-path");
    first.click();
    expect(openFile).toHaveBeenCalledWith(`/srv/example/${WT}/.env`, 1);
    second.click();
    expect(openFile).toHaveBeenLastCalledWith(`/srv/example/${WT}/config/settings.json`, 9);
    const inert = draw(read()).el.querySelector<HTMLButtonElement>(".chappa-sf-path")!;
    expect(inert.disabled).toBe(true);
  });

  it("a file name that hides characters is drawn with them visible", () => {
    const tricky = wire();
    const files = (tricky.groups as { files: { path: string }[] }[])[0].files;
    // A right-to-left override makes `cod.env` read as `vne.doc`.
    files[0].path = "cod‮.env";
    files[1].path = "conf​ig.json";
    const { el } = draw(read(tricky));
    const [a, b] = texts(el, ".chappa-sf-path");
    expect(a).not.toContain("‮");
    expect(a).toContain("\\u{202e}");
    expect(b).not.toContain("​");
  });

  it("drawn in a banner: the list after the lines, each file's acknowledge judged under the view's own target, the banner's own action at the end", async () => {
    const actions = vi.fn(async (): Promise<ipc.SourceActionDto[]> => [
      { action: { kind: "endpoint", id: "secret-scan-ack", label: "Acknowledge all 7 findings", mutates: true, confirm: "c", params: null, note: "required" }, verdict: ok, needsPrompt: false },
      ...[".env", "config/settings.json", "test/sample.txt", "docs/setup.md", "scripts/deploy.sh"].map((p) => {
        const a = ack(`${WT}/${p}`);
        return { action: { ...a, kind: "endpoint" as const, params: a.params }, verdict: ok, needsPrompt: false } as unknown as ipc.SourceActionDto;
      }),
    ]);
    const [banner] = readBanners([
      {
        id: "secret-scan",
        tone: "bad",
        title: "Agents are blocked on app/0: possible secrets in what they would read",
        lines: [],
        findings: wire(),
        actions: [{ kind: "endpoint", id: "secret-scan-ack", label: "Acknowledge all 7 findings", mutates: true, note: "required" }],
      },
    ]);
    const el = bannerEl(deps({ actions }), banner, ctx());
    await FLUSH();
    const files = [...el.querySelectorAll<HTMLElement>(".chappa-sf-file")];
    const label = (b: Element): string => (b.textContent ?? "").replace(/…$/, "");
    expect(files.map((f) => [...f.querySelectorAll<HTMLElement>(".chappa-sv-action")].map(label))).toEqual([
      ["Acknowledge this file"],
      ["Acknowledge this file"],
      ["Acknowledge this file"],
    ]);
    // Each file's button is its own action.
    expect(files.map((f) => f.querySelector<HTMLElement>(".chappa-sv-action")?.dataset.action)).toEqual(
      [".env", "config/settings.json", "test/sample.txt"].map((p) => ack(`${WT}/${p}`).id),
    );
    const own = [...el.children].at(-1) as HTMLElement;
    expect([...own.querySelectorAll(".chappa-sv-action")].map(label)).toEqual(["Acknowledge all 7 findings"]);
    expect(actions).toHaveBeenCalledWith("stack", "environment", null);
    // Unfolding redraws the list in place, with every file.
    el.querySelector<HTMLButtonElement>(".chappa-sf-more")!.click();
    expect(el.querySelectorAll(".chappa-sf-file")).toHaveLength(5);
  });

  it("a banner from a source that sends no list draws its lines as before", () => {
    const [banner] = readBanners([{ id: "secret-scan", tone: "bad", title: "Blocked", lines: ["secret scan: api worktree: 1 possible secret (.env:1 (r)) — agents blocked"] }]);
    expect(banner.findings).toBeUndefined();
    const el = bannerEl(deps(), banner, ctx());
    expect(el.querySelector(".chappa-sf")).toBeNull();
    expect(texts(el, ".chappa-banner-line")).toEqual(["secret scan: api worktree: 1 possible secret (.env:1 (r)) — agents blocked"]);
  });
});
