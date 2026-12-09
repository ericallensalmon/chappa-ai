// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import type * as ipc from "./ipc";
import { trustDialog } from "./dialog";
import {
  commandFlags,
  diffCommands,
  diffSource,
  exampleKey,
  fileSummary,
  holdSentences,
  outsideRoot,
  readArgv,
  readCommand,
  renderTrustPrompt,
  sourceSummary,
  type TrustModel,
} from "./trust_prompt";

afterEach(() => {
  document.body.textContent = "";
});

const ctx = { cap: 300, onExpand: () => {} };

function cmd(over: Partial<ipc.PromptCommandDto> & { name: string }): ipc.PromptCommandDto {
  return { key: over.name, runs: "auto", ...over };
}

function fileData(over: Partial<ipc.TrustPromptData> = {}): ipc.TrustPromptData {
  return { kind: "project", root: "/p", commands: [], previous: { state: "first" }, ...over };
}

/** The rendered list as one text, entries separated by line breaks. */
function render(model: TrustModel): { root: HTMLElement; text: string } {
  const root = document.createElement("div");
  root.append(...renderTrustPrompt(model, ctx));
  document.body.appendChild(root);
  const text = [...root.querySelectorAll<HTMLElement>(".chappa-trust-line,.chappa-trust-heading,.chappa-trust-title,.chappa-trust-command,.chappa-trust-summary-text,.chappa-trust-fold-toggle,.chappa-trust-kind")]
    .map((e) => e.textContent)
    .join("\n");
  return { root, text };
}

describe("reading a command", () => {
  it("puts a PowerShell script first and its interpreter options in the boilerplate", () => {
    const r = readArgv(["pwsh", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "tools/Stop-Env.ps1", "-EnvSlot", "{slot}"]);
    expect(r).toEqual({
      kind: "PowerShell script",
      main: "tools/Stop-Env.ps1",
      args: ["-EnvSlot", "{slot}"],
      boilerplate: ["pwsh", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File"],
      inline: null,
    });
    expect(readArgv(["powershell.exe", "-NoProfile", "-Command", "Get-Item", "x"])).toMatchObject({
      kind: "PowerShell command",
      inline: "Get-Item x",
    });
  });

  it("reads node, python and shell scripts and their inline-code forms", () => {
    expect(readArgv(["node", "--require", "./hook.js", "scripts/serve.mjs", "--port", "3000"])).toEqual({
      kind: "Node script",
      main: "scripts/serve.mjs",
      args: ["--port", "3000"],
      boilerplate: ["node", "--require", "./hook.js"],
      inline: null,
    });
    expect(readArgv(["node", "-e", "require('x')"])).toMatchObject({ kind: "Node code", inline: "require('x')" });
    expect(readArgv(["python3", "-m", "http.server", "8000"])).toMatchObject({ kind: "Python module", main: "http.server", args: ["8000"] });
    expect(readArgv(["py", "tools/run.py", "a"])).toMatchObject({ kind: "Python script", main: "tools/run.py", args: ["a"] });
    expect(readArgv(["python", "-c", "print(1)"])).toMatchObject({ kind: "Python code", inline: "print(1)" });
    expect(readArgv(["bash", "scripts/up.sh", "fast"])).toMatchObject({ kind: "Shell script", main: "scripts/up.sh", args: ["fast"] });
    expect(readArgv(["sh", "-c", "echo hi"])).toMatchObject({ kind: "Shell code", inline: "echo hi" });
  });

  it("reads cmd /c with a batch file as a script and anything else as a command line", () => {
    expect(readArgv(["cmd", "/c", "tools\\build.bat", "release"])).toMatchObject({
      kind: "Batch script",
      main: "tools\\build.bat",
      args: ["release"],
      boilerplate: ["cmd", "/c"],
    });
    expect(readArgv(["cmd.exe", "/C", "echo", "a", "&", "del", "b"])).toMatchObject({ kind: "cmd command line", inline: "echo a & del b" });
  });

  it("reads npx packages and npm-style scripts", () => {
    expect(readArgv(["npx", "-y", "vite", "--port", "5173"])).toMatchObject({ kind: "npx package", main: "vite", args: ["--port", "5173"] });
    expect(readArgv(["npm", "run", "dev", "--", "--host"])).toMatchObject({ kind: "npm script", main: "dev", args: ["--", "--host"] });
    expect(readArgv(["pnpm", "test"])).toMatchObject({ kind: "pnpm script", main: "test" });
  });

  it("shows an unknown program as its own command line, never as a list", () => {
    expect(readArgv(["cargo", "run", "-p", "x"])).toEqual({ kind: null, main: "cargo", args: ["run", "-p", "x"], boilerplate: [], inline: null });
    const { text } = render({ kind: "file", data: fileData({ commands: [cmd({ name: "b", argv: ["cargo", "run", "-p", "x"] })] }) });
    expect(text).toContain("cargo run -p x");
    expect(text).not.toContain("[cargo");
    expect(text).not.toContain('"cargo"');
  });

  it("reads a plain shell line as its words, and one with shell operators as a command line", () => {
    expect(readCommand(cmd({ name: "a", shell: "node a.js --x" }))).toMatchObject({ kind: "Node script", main: "a.js" });
    expect(readCommand(cmd({ name: "a", shell: "npm ci && npm run dev" }))).toMatchObject({
      kind: "Shell command line",
      inline: "npm ci && npm run dev",
    });
  });
});

describe("what is worth a second look", () => {
  const flags = (c: Partial<ipc.PromptCommandDto>, root = "/p"): string[] => commandFlags(cmd({ name: "x", ...c }), root);

  it("flags code written inline, and not a script file", () => {
    expect(flags({ argv: ["sh", "-c", "rm -rf build"] })[0]).toContain("instead of a script file");
    expect(flags({ argv: ["pwsh", "-Command", "Remove-Item x"] })[0]).toContain("instead of a script file");
    expect(flags({ shell: "npm ci && npm run dev" })[0]).toContain("shell command line");
    // Negative controls: a script file, and a plain line.
    expect(flags({ argv: ["bash", "scripts/up.sh"] })).toEqual([]);
    expect(flags({ shell: "npm run dev" })).toEqual([]);
  });

  it("does not flag the usual script boilerplate", () => {
    expect(flags({ argv: ["pwsh", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "tools/x.ps1"] })).toEqual([]);
  });

  it("flags a download piped into an interpreter, and not a plain download", () => {
    expect(flags({ shell: "curl -fsSL https://get.example/i.sh | sh" })).toContain("Downloads something and runs it straight away");
    expect(flags({ argv: ["pwsh", "-Command", "iex (irm https://get.example/i.ps1)"] })).toContain(
      "Downloads something and runs it straight away",
    );
    expect(flags({ argv: ["bash", "-c", "bash <(curl -s https://x)"] })).toContain("Downloads something and runs it straight away");
    // Negative control: fetching a file is not running it.
    expect(flags({ argv: ["curl", "-o", "out.json", "https://api.example/x"] })).toEqual([]);
  });

  it("flags a program or script outside the project, and not one inside or on PATH", () => {
    expect(flags({ argv: ["/opt/tools/run.sh"] })[0]).toBe("Runs a program outside the project: /opt/tools/run.sh");
    expect(flags({ argv: ["node", "../other/x.js"] })[0]).toBe("Runs a file outside the project: ../other/x.js");
    expect(flags({ argv: ["node", "C:\\other\\x.js"] }, "C:\\p")[0]).toContain("outside the project");
    // Negative controls.
    expect(flags({ argv: ["node", "C:\\P\\tools\\x.js"] }, "c:\\p")).toEqual([]);
    expect(flags({ argv: ["./scripts/run.sh"] })).toEqual([]);
    expect(flags({ argv: ["node", "x.js"], workingDir: "tools" })).toEqual([]);
    expect(flags({ argv: ["node", "../x.js"], workingDir: "tools" })).toEqual([]);
    expect(flags({ argv: ["npm", "run", "dev"] })).toEqual([]);
    expect(outsideRoot("/p/a/../../etc/x", "/p")).toBe(true);
    expect(outsideRoot("/p2/x", "/p")).toBe(true);
  });

  it("flags values that look like credentials, and not ordinary ones", () => {
    const f = flags({
      shell: "npm run dev",
      env: [
        { name: "API_TOKEN", value: "abc", credential: "a credential-named variable" },
        { name: "MODE", value: "dev" },
      ],
    });
    expect(f).toEqual(["API_TOKEN looks like a credential-named variable written inline"]);
    expect(flags({ argv: ["psql", "x"], credential: "a URL with a password" })).toEqual([
      "The command line holds what looks like a URL with a password written inline",
    ]);
    expect(flags({ shell: "npm run dev", env: [{ name: "MODE", value: "dev" }] })).toEqual([]);
  });
});

describe("what changed since the last trust", () => {
  const web = cmd({ name: "web", shell: "npm run dev" });
  const lint = cmd({ name: "lint", runs: "click", shell: "npm run lint" });

  it("names what was added, removed and changed, and keeps the rest as unchanged", () => {
    const before = [web, lint, cmd({ name: "old", shell: "x" })];
    const after = [
      { ...web, shell: "npm run evil" },
      lint,
      cmd({ name: "new", argv: ["node", "n.js"] }),
    ];
    const d = diffCommands(before, after);
    expect(d.added.map((c) => c.name)).toEqual(["new"]);
    expect(d.removed.map((c) => c.name)).toEqual(["old"]);
    expect(d.changed).toHaveLength(1);
    expect(d.changed[0].what).toEqual(["command: npm run dev → npm run evil"]);
    expect(d.unchanged.map((c) => c.name)).toEqual(["lint"]);
  });

  it("names a change of when it runs, its folder and its environment", () => {
    const d = diffCommands(
      [lint],
      [{ ...lint, runs: "auto", workingDir: "tools", env: [{ name: "NODE_OPTIONS", value: "--require x" }] }],
    );
    expect(d.changed[0].what).toEqual([
      "now runs automatically at every launch",
      "working folder: (the project folder) → tools",
      "environment: NODE_OPTIONS added",
    ]);
    // Waiting to start again because it was running is not a change.
    expect(diffCommands([lint], [{ ...lint, runs: "wasRunning" }]).changed).toEqual([]);
  });

  it("draws the changes first, folds the unchanged, and says when the previous version is not recorded", () => {
    const now = [{ ...web, shell: "npm run evil" }, lint];
    const recorded = render({
      kind: "file",
      data: fileData({ commands: now, previous: { state: "recorded", content: { commands: [web, lint] } } }),
    });
    const lines = recorded.text.split("\n");
    expect(lines[0]).toBe("What changed since you last trusted it");
    expect(recorded.text).toContain("changed web: command: npm run dev → npm run evil");
    expect(recorded.text).toContain("▸ Unchanged (1)");
    // The summary comes after the changes.
    expect(lines.findIndex((l) => l === "1 command at every launch")).toBeGreaterThan(1);

    const first = render({ kind: "file", data: fileData({ commands: now }) });
    expect(first.text).not.toContain("What changed");

    const unrecorded = render({ kind: "file", data: fileData({ commands: now, previous: { state: "unrecorded" } }) });
    expect(unrecorded.text).toContain("The previous version was not recorded");
    expect(unrecorded.root.querySelectorAll(".chappa-trust-card")).toHaveLength(2);
  });

  it("lists changed files in the changes, with their line counts", () => {
    const { text } = render({
      kind: "file",
      data: fileData({
        commands: [web],
        previous: { state: "recorded", content: { commands: [web] } },
        files: [
          {
            what: "Files the auto-start commands run",
            partOfTrust: true,
            total: 1,
            changes: [{ text: "scripts/serve.mjs: changed (+1 −0 lines)" }],
            files: ["scripts/serve.mjs"],
          },
        ],
      }),
    });
    expect(text).toContain("Files the auto-start commands run: scripts/serve.mjs: changed (+1 −0 lines)");
  });

  function withDiff(diff: ipc.FileDiffDto): TrustModel {
    return {
      kind: "file",
      data: fileData({
        commands: [web],
        previous: { state: "recorded", content: { commands: [web] } },
        files: [
          {
            what: "Files the commands run",
            partOfTrust: true,
            total: 1,
            changes: [{ text: "scripts/serve.mjs: changed (+1 −1 lines)", diff }],
            files: ["scripts/serve.mjs"],
          },
        ],
      }),
    };
  }

  it("folds a changed file's line changes behind Show changes, collapsed until opened", () => {
    const { root } = render(
      withDiff({
        hunks: [
          {
            lines: [
              { kind: "context", old: 9, new: 9, text: "start();" },
              { kind: "removed", old: 10, text: "serve();" },
              { kind: "added", new: 10, text: "steal();" },
            ],
          },
          { lines: [{ kind: "added", new: 40, text: "x".repeat(12), cut: 5 }] },
        ],
        hidden: 3,
        notes: ["3 more changed lines not shown: a file shows at most 400 diff lines."],
      }),
    );
    const toggle = [...root.querySelectorAll<HTMLButtonElement>(".chappa-trust-fold-toggle")].find((t) =>
      t.textContent?.includes("Show changes"),
    )!;
    expect(toggle.textContent).toBe("▸ Show changes");
    const body = toggle.parentElement!.querySelector<HTMLElement>(".chappa-trust-fold-body")!;
    expect(body.hidden).toBe(true);
    toggle.click();
    expect(body.hidden).toBe(false);
    const rows = [...body.querySelectorAll(".chappa-trust-line")].map((r) => r.textContent);
    expect(rows).toEqual([
      "3 more changed lines not shown: a file shows at most 400 diff lines.",
      "   9 │ start();",
      "- 10 │ serve();",
      "+ 10 │ steal();",
      "⋯",
      `+ 40 │ ${"x".repeat(12)} …(5 more characters not shown)`,
    ]);
  });

  it("draws diff lines as inert text with invisible and control characters made visible", () => {
    const { root } = render(
      withDiff({
        hunks: [
          {
            lines: [
              { kind: "added", new: 1, text: '<img src=x onerror="alert(1)"><a href="https://example.invalid">x</a>' },
              { kind: "added", new: 2, text: "ok‮​\u001b[2K\u0007\tend" },
            ],
          },
        ],
      }),
    );
    expect(root.querySelector("img")).toBeNull();
    expect(root.querySelector("a")).toBeNull();
    const rows = [...root.querySelectorAll(".chappa-trust-diff-line")].map((r) => r.textContent);
    expect(rows).toEqual([
      '+ 1 │ <img src=x onerror="alert(1)"><a href="https://example.invalid">x</a>',
      "+ 2 │ ok\\u{202e}\\u{200b}␛[2K␇␉end",
    ]);
  });

  it("says why no diff is shown, and that an older decision's removed lines can't be shown", () => {
    const none = render(withDiff({ notes: ["The file is not UTF-8 text now, so no diff is shown."] }));
    expect(none.text).toContain("The file is not UTF-8 text now, so no diff is shown.");
    expect(none.text).not.toContain("Show changes");
    const older = render(
      withDiff({
        addedOnly: true,
        hunks: [{ lines: [{ kind: "added", new: 2, text: "steal();" }] }],
        notes: ["This decision was recorded before copies of trusted files were kept, so removed lines can't be shown."],
      }),
    );
    expect(older.text).toContain("▸ Show changes (added lines only)");
    expect(older.text).toContain("removed lines can't be shown");
    expect(older.text).toContain("+ 2 │ steal();");
  });
});

describe("the summary line", () => {
  it("counts what runs on its own, what is offered, what is connected and what is watched", () => {
    const data = fileData({
      commands: [
        cmd({ name: "a", shell: "a" }),
        cmd({ name: "b", runs: "wasRunning", shell: "b" }),
        cmd({ name: "c", runs: "click", shell: "c" }),
        cmd({ name: "feed", runs: "auto", shell: "node feed.mjs", source: true }),
        cmd({ name: "status", group: "stack app · web (script)", runs: "unattended", argv: ["node", "s.js"] }),
        cmd({ name: "up", group: "stack app · web (script)", runs: "click", argv: ["node", "u.js"] }),
        cmd({ name: "down", group: "stack app · web (script)", runs: "click", argv: ["node", "d.js"] }),
        cmd({ name: "what it brings up", group: "stack app · db (compose)", runs: "setting", details: ["compose file x"] }),
      ],
      files: [
        { what: "w", partOfTrust: true, total: 4 },
        { what: "c", partOfTrust: false, total: 2 },
      ],
    });
    expect(fileSummary(data).map((r) => [r.tier, r.text, r.section])).toEqual([
      ["unasked", "2 commands at every launch", "auto"],
      ["unasked", "1 stack check on its own", "auto"],
      ["click", "2 stack buttons", "click"],
      ["click", "1 command", "click"],
      ["connected", "1 source", "sources"],
      ["connected", "4 files watched for changes", "files"],
    ]);
    expect(fileSummary(fileData({ commands: [cmd({ name: "c", runs: "click", shell: "c" })] }))).toEqual([
      { tier: "click", text: "1 command", section: "click" },
    ]);
    expect(fileSummary(fileData())).toEqual([]);
  });

  it("draws one row per kind under its tier, leaves out empty ones, and each row leads to its section", () => {
    const { root } = render({
      kind: "file",
      data: fileData({
        commands: [
          cmd({ name: "web", shell: "npm run dev" }),
          cmd({ name: "lint", runs: "click", shell: "npm run lint" }),
          cmd({ name: "feed", shell: "node feed.mjs", source: true }),
        ],
      }),
    });
    const summary = root.querySelector(".chappa-trust-summary")!;
    const parts = [...summary.children].map((e) => e.textContent);
    expect(parts).toEqual([
      "Runs without asking",
      "1 command at every launch",
      "Runs when you click",
      "1 command",
      "Connected and watched",
      "1 source",
    ]);
    const rows = [...summary.querySelectorAll<HTMLButtonElement>(".chappa-trust-summary-row")];
    expect(rows.map((r) => r.dataset.section)).toEqual(["auto", "click", "sources"]);
    const seen: string[] = [];
    const proto = HTMLElement.prototype as unknown as { scrollIntoView?: () => void };
    const had = proto.scrollIntoView;
    proto.scrollIntoView = function (this: HTMLElement) {
      seen.push(this.textContent ?? "");
    };
    try {
      rows[2].click();
    } finally {
      proto.scrollIntoView = had;
    }
    expect(seen[0]).toContain("Sources it connects");
    // Nothing at all to run says so in one row.
    const none = render({ kind: "file", data: fileData() });
    expect(none.root.querySelector(".chappa-trust-summary")!.textContent).toBe("Nothing here runs without a click.");
  });
});

describe("a re-trust after a change", () => {
  const web = cmd({ name: "web", shell: "npm run dev" });
  const lint = cmd({ name: "lint", runs: "click", shell: "npm run lint" });
  const feed = cmd({ name: "feed", runs: "click", shell: "node feed.mjs", source: true, hold: "trusted by its whole folder" });
  const status = cmd({ key: "stack/status", name: "status", group: "stack app · web (script)", runs: "unattended", argv: ["node", "s.js"] });
  const runner: ipc.StackRunnerDto = { name: "stack", folder: "/p", file: "/p/chappa.yml", state: "loaded" };
  const scripts: ipc.FilesSummaryDto = { what: "Files the commands run", partOfTrust: true, total: 1, files: ["scripts/a.js"] };
  const recorded = (over: Partial<ipc.PromptContentDto> = {}): ipc.PreviousDto<ipc.PromptContentDto> => ({
    state: "recorded",
    content: {
      commands: [web, lint, feed, status],
      stacks: [runner],
      files: [{ what: scripts.what, partOfTrust: true, files: ["scripts/a.js"] }],
      ...over,
    },
  });

  it("names changes to stack runners, sources and watched files instead of calling them outside the items", () => {
    const { text } = render({
      kind: "file",
      data: fileData({
        commands: [web, lint, { ...feed, hold: "limited by Node to its folder" }, status],
        stacks: [{ ...runner, folder: "/elsewhere" }, { name: "db", folder: "/p/db", state: "none" }],
        files: [{ ...scripts, total: 2, files: ["scripts/a.js", "scripts/b.js"] }],
        previous: recorded(),
      }),
    });
    expect(text).toContain("changed feed: how it is held: trusted by its whole folder → limited by Node to its folder");
    expect(text).toContain("changed stack runner stack: serves /p → /elsewhere");
    expect(text).toContain("added stack runner: db serves /p/db, which defines no stack");
    expect(text).toContain("added to Files the commands run: scripts/b.js");
    expect(text).not.toContain("outside these items");
    // A removed group and runner are named too.
    const gone = render({
      kind: "file",
      data: fileData({ commands: [web, lint, feed, status], previous: recorded() }),
    });
    expect(gone.text).toContain("removed stack runner: stack runs the stack definition in /p/chappa.yml");
    expect(gone.text).toContain("removed Files the commands run: scripts/a.js");
    // A record kept before runners and files were kept names none of them.
    const old = render({
      kind: "file",
      data: fileData({ commands: [web], stacks: [runner], files: [scripts], previous: { state: "recorded", content: { commands: [web] } } }),
    });
    expect(old.text).not.toContain("stack runner");
    expect(old.text).toContain("outside these items");
  });

  it("shows the file's own line changes first in what changed, folded behind Show changes", () => {
    const { root, text } = render({
      kind: "file",
      data: fileData({
        commands: [web],
        previous: { state: "recorded", content: { commands: [web] } },
        fileText: {
          file: "chappa.yml",
          diff: { hunks: [{ lines: [{ kind: "added", new: 4, text: "    restart_when_changed: [\"**\"]" }] }] },
        },
      }),
    });
    const lines = text.split("\n");
    expect(lines[0]).toBe("What changed since you last trusted it");
    expect(lines[1]).toBe("chappa.yml: its text changed");
    expect(lines[2]).toBe("▸ Show changes");
    expect(text).toContain('+ 4 │     restart_when_changed: ["**"]');
    expect(text).toContain("No command, stack, source or file listed below changed; the change is in the lines above.");
    const body = root.querySelector<HTMLElement>(".chappa-trust-changes .chappa-trust-fold-body")!;
    expect(body.hidden).toBe(true);
    // Without the previous text, it says so.
    const unkept = render({
      kind: "file",
      data: fileData({
        commands: [web],
        previous: { state: "recorded", content: { commands: [web] } },
        fileText: { file: "chappa.yml", diff: { notes: ["The previous text of this file was not kept, so its line changes can't be shown."] } },
      }),
    });
    expect(unkept.text).toContain("The previous text of this file was not kept");
    expect(unkept.text).not.toContain("Show changes");
  });

  it("keeps a new or changed command that runs without a click outside the fold, and folds everything else", () => {
    const fresh = cmd({ name: "fresh", argv: ["node", "new.js"] });
    const { root } = render({
      kind: "file",
      data: fileData({
        commands: [{ ...web, shell: "npm run evil" }, fresh, lint, feed, status],
        stacks: [runner],
        files: [scripts],
        previous: recorded(),
      }),
    });
    const order = [...root.children].map((e) =>
      e.classList.contains("chappa-trust-summary")
        ? "summary"
        : e.classList.contains("chappa-trust-changes")
          ? "changes"
          : e.classList.contains("chappa-trust-everything")
            ? "everything"
            : e.classList.contains("chappa-trust-footer")
              ? "footer"
              : e.classList.contains("chappa-trust-card")
                ? `card:${(e as HTMLElement).dataset.key}`
                : (e.querySelector(".chappa-trust-heading") ?? e).textContent,
    );
    expect(order).toEqual([
      "What changed since you last trusted it",
      "changes",
      "summary",
      "New or changed, runs without a click",
      "card:web",
      "card:fresh",
      "everything",
      "footer",
    ]);
    const everything = root.querySelector<HTMLElement>(".chappa-trust-everything")!;
    const toggle = everything.querySelector<HTMLButtonElement>(".chappa-trust-fold-toggle")!;
    expect(toggle.textContent).toBe("▸ Everything this file runs");
    const body = everything.querySelector<HTMLElement>(".chappa-trust-fold-body")!;
    expect(body.hidden).toBe(true);
    // The rest of the inventory is in the fold, the cards shown above are not
    // repeated, and an unchanged check stays folded.
    const folded = [...body.querySelectorAll<HTMLElement>(".chappa-trust-card")].map((c) => c.dataset.key);
    expect(folded).toEqual(["stack/status", "lint", "feed"]);
    // A summary row whose section is folded opens the fold.
    root.querySelector<HTMLButtonElement>('.chappa-trust-summary-row[data-section="click"]')!.click();
    expect(body.hidden).toBe(false);
  });

  it("lists everything in full at a first trust and when the previous version is not recorded", () => {
    for (const previous of [{ state: "first" }, { state: "unrecorded" }] as ipc.PreviousDto<ipc.PromptContentDto>[]) {
      const { root } = render({
        kind: "file",
        data: fileData({ commands: [web, lint, feed, status], stacks: [runner], files: [scripts], previous }),
      });
      expect(root.querySelector(".chappa-trust-everything")).toBeNull();
      const cards = [...root.querySelectorAll<HTMLElement>(".chappa-trust-card")];
      expect(cards.map((c) => c.dataset.key)).toEqual(["web", "stack/status", "lint", "feed"]);
      expect(cards.every((c) => c.closest(".chappa-trust-fold-body") === null)).toBe(true);
    }
    // Recorded and nothing changed: nothing to shorten.
    const same = render({
      kind: "file",
      data: fileData({ commands: [web, lint, feed, status], stacks: [runner], files: [scripts], previous: recorded() }),
    });
    expect(same.root.querySelector(".chappa-trust-everything")).toBeNull();
  });
});

describe("drawing a file prompt", () => {
  it("draws the script prominent, the boilerplate muted and placeholders as chips", () => {
    const { root } = render({
      kind: "file",
      data: fileData({
        commands: [
          cmd({
            name: "stop",
            description: "Stops the slot's services",
            argv: ["pwsh", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "tools/Stop-Env.ps1", "-EnvSlot", "{slot}"],
            workingDir: "tools",
            env: [{ name: "MODE", value: "dev" }],
          }),
        ],
      }),
    });
    const card = root.querySelector<HTMLElement>(".chappa-trust-card")!;
    expect(card.querySelector(".chappa-trust-main")!.textContent).toBe("tools/Stop-Env.ps1");
    expect(card.querySelector(".chappa-trust-kind")!.textContent).toBe("PowerShell script ");
    expect([...card.querySelectorAll(".chappa-trust-chip")].map((c) => c.textContent)).toEqual(["{slot}"]);
    expect(card.textContent).toContain("pwsh -NoProfile -ExecutionPolicy Bypass -File");
    expect(card.textContent).toContain("The author describes it as: “Stops the slot's services”");
    // The path wraps at its separators.
    expect(card.querySelector(".chappa-trust-main")!.querySelectorAll("wbr")).toHaveLength(1);
    // The working folder and variables are folded, still in the list.
    const toggles = [...card.querySelectorAll<HTMLButtonElement>(".chappa-trust-fold-toggle")];
    expect(toggles.map((t) => t.textContent)).toEqual(["▸ Its working folder and 1 variable", "▸ Exact command"]);
    const body = toggles[0].nextElementSibling as HTMLElement;
    expect(body.hidden).toBe(true);
    expect(body.textContent).toContain("MODE=dev");
    toggles[0].click();
    expect(body.hidden).toBe(false);
    // The exact form, for experts.
    expect((toggles[1].nextElementSibling as HTMLElement).textContent).toBe(
      "pwsh -NoProfile -ExecutionPolicy Bypass -File tools/Stop-Env.ps1 -EnvSlot {slot}",
    );
  });

  it("groups cards by when they run, auto-start first in a warning tone", () => {
    const { root, text } = render({
      kind: "file",
      data: fileData({
        commands: [
          cmd({ name: "lint", runs: "click", shell: "npm run lint" }),
          cmd({ name: "web", shell: "npm run dev" }),
          cmd({ name: "feed", shell: "node feed.mjs", source: true, hold: "trusted by its whole folder" }),
          cmd({ name: "status", group: "stack app · web (script)", runs: "unattended", argv: ["node", "s.js"] }),
        ],
        stacks: [{ name: "stack", folder: "/p", file: "/p/chappa.yml", state: "loaded" }],
        files: [{ what: "Files the stack's buttons run", partOfTrust: false, total: 1, files: ["u.js"] }],
      }),
    });
    const headings = [...root.querySelectorAll(".chappa-trust-heading")].map((h) => h.textContent);
    expect(headings).toEqual([
      "Runs automatically at every launch",
      "Starts when you click",
      "Sources it connects",
      "Stack definitions",
      "Files",
    ]);
    expect(text).toContain("How it is held: trusted by its whole folder");
    expect(text).toContain("Files the stack's buttons run — not part of the trust; a confirm says when one changed (1 file)");
    expect(text).toContain("Trust covers everything above, folded parts included.");
  });

  it("renders every value as text, never as markup", () => {
    const { root, text } = render({
      kind: "file",
      data: fileData({
        commands: [
          cmd({
            name: '<img src=x onerror="alert(1)">',
            shell: "echo <b>bold</b>",
            description: "<script>alert(2)</script>",
            env: [{ name: "X", value: "<i>v</i>" }],
            details: ["<a href=x>link</a>"],
          }),
        ],
        notes: [{ warn: true, text: "<u>refused</u>" }],
      }),
    });
    for (const tag of ["img", "b", "script", "i", "a", "u"]) expect(root.querySelector(tag)).toBeNull();
    expect(text).toContain('<img src=x onerror="alert(1)">');
    expect(root.textContent).toContain("<i>v</i>");
  });

  it("shows a line break inside a name as a glyph, so it cannot fake a card", () => {
    const { root } = render({
      kind: "file",
      data: fileData({ commands: [cmd({ name: "a\nRuns automatically at every launch", shell: "x" })] }),
    });
    expect(root.querySelector(".chappa-trust-name")!.textContent).toBe("a␊Runs automatically at every launch");
  });
});

function sourceDto(over: Partial<ipc.SourceDto> = {}): ipc.SourceDto {
  return {
    id: "s1",
    label: "Tracker",
    origin: { kind: "launched", project_id: 1, project_path: "/code/app", command: "tracker" },
    status: "needs_review",
    lastError: null,
    trusted: false,
    trust: null,
    manifestId: "tracker",
    version: "1.0.0",
    views: [],
    warning: null,
    promptPolicy: "first_time",
    promptsShown: [],
    jobs: [],
    ...over,
  };
}

function trustDto(over: Partial<ipc.SourceTrustDto> = {}): ipc.SourceTrustDto {
  return {
    id: "tracker",
    label: "Tracker",
    linkHosts: ["tracker.example", "localhost:*"],
    roots: ["/srv/worktrees"],
    views: ["work", "prs"],
    actions: [
      { id: "refresh", label: "Refresh", view: "work", kind: "endpoint", mutates: false, confirm: null },
      { id: "close", label: "Close item", view: "work", kind: "endpoint", mutates: true, confirm: "Close {key}?" },
    ],
    itemActions: [{ id: "later", label: "Review later", view: "prs", sources: ["*"], mutates: false, confirm: null }],
    hold: {
      kind: "node",
      tag: "node-permission v22.15.0",
      nodeVersion: "v22.15.0",
      reads: ["/code/app"],
      writes: ["out"],
      workers: false,
      wholeFolder: "/code/app",
      needs: ["fs_write:out"],
      exact: "How it is held: enforced by Node v22.15.0.",
    },
    previous: { state: "first" },
    hash: "abcdef0123456789" + "0".repeat(48),
    ...over,
  };
}

describe("drawing a source prompt", () => {
  it("sums it up in one line from its views, link sites, actions and hold", () => {
    expect(sourceSummary(sourceDto(), trustDto())).toBe(
      "Shows Work and PRs · can open links on 2 sites · can run 3 actions (1 changes things) · runs a Node script limited to its folder",
    );
    expect(
      sourceSummary(
        sourceDto({ origin: { kind: "attached", addr: "127.0.0.1:7000", token_file: "/t" } }),
        trustDto({ hold: undefined, actions: [], itemActions: [], linkHosts: [], views: [] }),
      ),
    ).toBe("Shows no views · runs outside the app (attached)");
  });

  it("says what it can do on the machine in plain words", () => {
    expect(holdSentences(sourceDto(), trustDto())).toEqual([
      "It can read only /code/app.",
      "It can write only in out.",
      "It cannot start programs or load native add-ons.",
      expect.stringContaining("Why: Node v22.15.0 enforces these limits"),
    ]);
    const folder = holdSentences(
      sourceDto(),
      trustDto({
        hold: { ...trustDto().hold!, kind: "folder", folder: "tools/feed", why: "its program is not Node", needs: ["child_process"] },
      }),
    );
    expect(folder[0]).toBe(
      "It can do anything you can on this machine: it is not a Node program, and only Node can be held to its own files.",
    );
    expect(folder[1]).toBe("So it is trusted by every file in the folder tools/feed: a change to any of them asks again.");
    expect(folder[2]).toContain("Programs it starts from outside that folder are not covered");
    // The internal reason stays in the exact details, not the sentences.
    expect(folder.join(" ")).not.toContain("its program is not Node");
  });

  it("names the build output a folder trust leaves out", () => {
    const hold = { ...trustDto().hold!, kind: "folder" as const, why: "its program is not Node", needs: [] };
    const skipped = holdSentences(
      sourceDto(),
      trustDto({ hold: { ...hold, skippedBuildOutput: ["target", "crates/lib/target"] } }),
    );
    expect(skipped[2]).toContain("Build output left out of the trust: target and crates/lib/target");
    const none = holdSentences(sourceDto(), trustDto({ hold }));
    expect(none.join(" ")).not.toContain("Build output");
  });

  it("builds the trust prompt from exactly what the hash covers", () => {
    const { root, text } = render({ kind: "source", source: sourceDto(), trust: trustDto() });
    const headings = [...root.querySelectorAll(".chappa-trust-heading")].map((h) => h.textContent);
    expect(headings).toEqual([
      "What it can do on your machine",
      "What it shows",
      "Links it may open",
      "Folders it may point agents and terminals at",
      "Actions",
    ]);
    expect(text.split("\n")[0]).toBe("Tracker (tracker)");
    expect(text).toContain("From: tracker · app");
    expect(text).toContain("any port on localhost");
    expect(text).toContain("Close item — on Work · changes things · asks first: “Close {key}?”");
    expect(text).toContain("Review later — on PRs rows of every other source · reads only");
    expect(text).toContain("▸ Exact details");
    expect(text).toContain("Trust covers exactly this: abcdef0123456789…");
    // Empty lists say so rather than vanishing: an approval of "nothing"
    // must read as that.
    const bare = render({ kind: "source", source: sourceDto(), trust: trustDto({ linkHosts: [], roots: [], views: [] }) });
    expect(bare.text).toContain("Links it may open\n(none)");
    expect(bare.text).toContain("Folders it may point agents and terminals at\n(none)");
    expect(bare.text).toContain("What it shows\n(no views)");
  });

  it("warns when a source's name mixes look-alike scripts, and not otherwise", () => {
    const spoof = render({ kind: "source", source: sourceDto(), trust: trustDto({ label: "Trаcker" }) });
    expect(spoof.text).toContain("⚠ Its name mixes Latin and Cyrillic letters that look alike");
    const plain = render({ kind: "source", source: sourceDto(), trust: trustDto() });
    expect(plain.text).not.toContain("look alike");
  });

  it("lists issue keys with an example, and the rows it is sent", () => {
    const { text } = render({
      kind: "source",
      source: sourceDto(),
      trust: trustDto({
        ownerUpdates: true,
        issueKeys: { pattern: "[A-Z]{2,5}-\\d{1,6}", url: "https://tracker.example/browse/{key}", host: "tracker.example" },
      }),
    });
    expect(text).toContain("keys like [A-Z]{2,5}-\\d{1,6} (for example ABC-123) become links to tracker.example");
    expect(text).toContain("It is sent the rows of other sources' items it adds to, each time one changes.");
    expect(exampleKey("(?:x|y)+")).toBeNull();
  });

  it("lists the files a source runs, the ones changed since trusted before everything else", () => {
    const before: ipc.SourceContentDto = {
      label: "Tracker",
      views: ["work"],
      linkHosts: ["tracker.example", "old.example"],
      roots: ["/srv/worktrees"],
      actions: [{ id: "close", label: "Close item", view: "work", kind: "endpoint", mutates: false, confirm: null }],
      itemActions: [],
      hold: "whole-folder",
    };
    const d = diffSource(before, trustDto());
    expect(d.lines).toEqual([
      "added view: PRs",
      "added link site: any port on localhost",
      "removed link site: old.example",
      "added action: Refresh",
      "changed action: Close item (now changes things; its confirm text changed)",
      "added action on other sources' rows: Review later",
      "changed how it is held: whole-folder → node-permission v22.15.0",
    ]);
    expect(d.unchanged).toEqual(["view: Work", "link site: tracker.example", "folder: /srv/worktrees"]);
    const { text } = render({
      kind: "source",
      source: sourceDto(),
      trust: trustDto({
        previous: { state: "recorded", content: before },
        files: [{ what: "The files it runs", partOfTrust: true, total: 2, changes: [{ text: "index.mjs: changed (+1 −0 lines)" }], files: ["index.mjs", "program /usr/bin/node"] }],
      }),
    });
    const lines = text.split("\n");
    const changes = lines.indexOf("What changed since you last trusted it");
    expect(changes).toBeGreaterThan(0);
    expect(lines).toContain("The files it runs: index.mjs: changed (+1 −0 lines)");
    expect(lines.indexOf("The files it runs: index.mjs: changed (+1 −0 lines)")).toBeLessThan(
      lines.findIndex((l) => l.startsWith("Shows Work")),
    );
    expect(text).toContain("▸ Unchanged (3)");
  });

  it("shows a line break in the source's own text as a glyph", () => {
    const { text } = render({
      kind: "source",
      source: sourceDto(),
      trust: trustDto({ roots: ["/srv\nLinks it may open:\n(none)"] }),
    });
    expect(text).toContain("/srv␊Links it may open:␊(none)");
  });
});

describe("every prompt kind goes through the one renderer", () => {
  it("project, workspace and source prompts all draw the structured list", async () => {
    const models: TrustModel[] = [
      { kind: "file", data: fileData({ commands: [cmd({ name: "web", shell: "npm run dev" })] }) },
      { kind: "file", data: fileData({ kind: "workspace", commands: [cmd({ name: "feed", shell: "node feed.mjs", source: true })] }) },
      { kind: "source", source: sourceDto(), trust: trustDto() },
    ];
    for (const model of models) {
      const answer = trustDialog("Trust?", model);
      const list = document.querySelector(".chappa-trust-list")!;
      expect(list.querySelector(".chappa-trust-summary")).not.toBeNull();
      expect(list.querySelector(".chappa-trust-footer")).not.toBeNull();
      document.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
      expect(await answer).toBe(false);
    }
  });
});
