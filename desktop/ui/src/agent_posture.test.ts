// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { basisLine, cardLines, headline, postureSlot, postureWarningsSection, renderPostureCard, warningToast, type PostureApi } from "./agent_posture";
import type * as ipc from "./ipc";

const FLUSH = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

/** An uncontained claude tool that started in a folder whose settings
 *  allow a shell command and name one unpinned server. */
function hostCard(): ipc.AgentPostureCardDto {
  return {
    tool: 4,
    toolName: "worker",
    posture: {
      runsAs: { kind: "you" },
      network: { state: "known", value: { kind: "anywhere" } },
      writes: { state: "known", value: { kind: "anywhere" } },
      commands: {
        state: "known",
        value: { withoutAsking: true, because: [".claude/settings.json allows Bash(npm run:*) without asking"] },
      },
      tools: {
        state: "known",
        value: [{ name: "search", kind: "mcp", file: ".mcp.json", watched: false, pinned: { state: "known", value: false } }],
      },
      accountSettings: { state: "unknown", why: "the app never reads the settings in your own account (your home folder)" },
      onItsOwn: { state: "known", value: [] },
      credentials: { env: ["API_URL"], wholeEnvironment: true, broker: { state: "known", value: ["github"] } },
    },
    unsafeReasons: ["runs-as-you", "network-anywhere", "commands-without-asking"],
    folder: "/srv/app",
    startedAtMs: 1,
  };
}

/** A contained tool that has never started: its folder's facts are not
 *  known yet. */
function containedCard(): ipc.AgentPostureCardDto {
  return {
    tool: 5,
    toolName: "reviewer",
    posture: {
      runsAs: { kind: "contained", readOnly: true },
      network: { state: "known", value: { kind: "only", hosts: ["api.example.com"] } },
      writes: { state: "known", value: { kind: "nothing" } },
      commands: { state: "unknown", why: "its folder's agent settings have not been read yet" },
      tools: { state: "unknown", why: "its folder's agent settings have not been read yet" },
      accountSettings: { state: "unknown", why: "the app never reads the settings in your own account (your home folder)" },
      onItsOwn: { state: "unknown", why: "its folder's agent settings have not been read yet" },
      credentials: { env: [], wholeEnvironment: false, broker: { state: "unknown", why: "the credential broker is not running" } },
    },
    unsafeReasons: ["commands-without-asking"],
    folder: null,
    startedAtMs: null,
  };
}

function facts(card: HTMLElement): Record<string, { tone: string; unsafe: string; text: string }> {
  const out: Record<string, { tone: string; unsafe: string; text: string }> = {};
  for (const row of card.querySelectorAll<HTMLElement>("[data-fact]")) {
    out[row.dataset.fact!] = { tone: row.dataset.tone!, unsafe: row.dataset.unsafe!, text: row.textContent ?? "" };
  }
  return out;
}

describe("agent setup card", () => {
  it("says in plain words what an uncontained tool could do", () => {
    const card = renderPostureCard(hostCard());
    const f = facts(card);
    expect(f["runs-as"]).toEqual({
      tone: "unsafe",
      unsafe: "true",
      text: "[unsafe] Runs as: runs as you: can use anything your account can (its sign-ins, the network, your files)",
    });
    expect(f.network.text).toBe("[unsafe] Network: anywhere");
    expect(f.writes.text).toBe("[unsafe] Writes: anywhere your account can");
    expect(f.commands.text).toBe("[unsafe] Runs commands without asking: yes:.claude/settings.json allows Bash(npm run:*) without asking");
    expect(f.tools.text).toContain("search (server in .mcp.json; not watched; not pinned: what it runs can change)");
    expect(f.credentials.text).toContain("everything in your own environment");
    expect(f.credentials.text).toContain("through the credential broker: github");
    expect(card.querySelector("[data-role=headline]")!.textContent).toBe(
      "Unsafe if hijacked: it runs as you, can reach the network anywhere, can run commands without asking (or the app cannot tell).",
    );
    expect(card.querySelector("[data-role=basis]")!.textContent).toBe("Its folder's settings as read for its last start, in /srv/app.");
    expect(card.dataset.unsafe).toBe("true");
  });

  it("an unknown fact reads unknown and is marked unsafe", () => {
    const card = renderPostureCard(containedCard());
    const f = facts(card);
    for (const key of ["commands", "tools", "account", "on-its-own", "credentials"]) {
      expect(f[key].tone, key).toBe("unknown");
      expect(f[key].unsafe, key).toBe("true");
      expect(f[key].text, key).toContain("unknown");
    }
    expect(f.commands.text).toBe(
      "[unknown, so unsafe] Runs commands without asking: unknown: its folder's agent settings have not been read yet",
    );
    expect(f["runs-as"]).toEqual({ tone: "ok", unsafe: "false", text: "[ok] Runs as: contained: it sees only its worktree, read-only" });
    expect(f.network.text).toBe("[ok] Network: only these hosts:api.example.com");
    expect(f.writes.text).toBe("[ok] Writes: nothing on this computer");
    expect(headline(containedCard())).toBe("Unsafe if hijacked: it can run commands without asking (or the app cannot tell).");
    expect(basisLine(containedCard())).toBe("It has not started yet, so what its folder's settings allow is unknown until it does.");
  });

  it("lists every fact in reading order", () => {
    expect(cardLines(hostCard().posture).map((l) => l.key)).toEqual([
      "runs-as",
      "network",
      "writes",
      "commands",
      "tools",
      "account",
      "on-its-own",
      "credentials",
    ]);
  });

  it("shows text from a folder's settings as text, invisible characters made visible", () => {
    const c = hostCard();
    if (c.posture.tools.state === "known") c.posture.tools.value[0].name = "<b>x</b>\u202Eevil";
    const card = renderPostureCard(c);
    expect(card.querySelector("b")).toBeNull();
    expect(facts(card).tools.text).toContain("<b>x</b>");
    expect(facts(card).tools.text).not.toContain("\u202E");
  });

  it("fills its slot once the app answers, and says so when the read fails", async () => {
    const ok: PostureApi = { card: async () => hostCard() };
    const slot = postureSlot(ok, 4);
    expect(slot.children.length).toBe(0);
    await FLUSH();
    expect(slot.querySelector("[data-role=posture]")).not.toBeNull();
    const failing: PostureApi = {
      card: async () => {
        throw new Error("no such agent tool: 4");
      },
    };
    const bad = postureSlot(failing, 4);
    await FLUSH();
    expect(bad.textContent).toContain("is unknown: Error: no such agent tool: 4");
  });
});

describe("changed setups in Needs you", () => {
  const warning: ipc.AgentPostureWarningDto = {
    id: "ab12",
    tool: 4,
    toolName: "worker",
    folder: "/srv/app",
    changes: ["Runs as: was contained, now as you"],
    atMs: 9,
  };

  it("lists each changed setup once, counted, with Dismiss", () => {
    let dismissed = 0;
    const section = postureWarningsSection([{ warning, dismiss: () => dismissed++ }])!;
    expect(section.title).toBe("Agent setups that changed");
    expect(section.rows).toHaveLength(1);
    const row = section.rows[0];
    expect(row.counted).toBe(true);
    expect(row.title).toBe("worker in /srv/app");
    expect(row.detail).toBe("What it could do if hijacked changed since its last start: Runs as: was contained, now as you");
    expect(row.local?.label).toBe("Dismiss");
    row.local!.run();
    expect(dismissed).toBe(1);
    expect(postureWarningsSection([])).toBeNull();
    expect(warningToast(warning)).toContain("worker in /srv/app");
  });
});
