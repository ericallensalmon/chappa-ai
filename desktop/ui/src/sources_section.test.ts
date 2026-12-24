// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { SettingsPane } from "./settings_pane";
import { SourcesSection, startingLabel } from "./sources_section";
import { SourcesStore, type Source, type SourcesApi, type SourcesListing } from "./sources_store";
import { stubSettings } from "./term/test-utils";

const FLUSH = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

function source(id: string, over: Partial<Source> = {}): Source {
  return {
    id,
    label: id,
    origin: { kind: "launched", project_id: 1, project_path: "/code/app", command: `${id}-cmd` },
    status: "up",
    lastError: null,
    trusted: true,
    trust: { id, label: id, linkHosts: ["github.com"], roots: ["/srv/x"], views: ["work", "prs"], hash: "c0ffee".padEnd(64, "0") },
    manifestId: id,
    version: "1.2.3",
    views: [
      { name: "work", pollSeconds: 60, asOf: "2026-01-02T03:04:05.000Z", nextUtc: null, refreshing: false, lastError: null, hasPayload: true },
      { name: "prs", pollSeconds: 300, asOf: null, nextUtc: null, refreshing: true, lastError: "the source answered 500", hasPayload: false },
    ],
    warning: null,
    promptPolicy: "first_time",
    promptsShown: [],
    jobs: [],
    ...over,
  };
}

function fakeApi(initial: SourcesListing) {
  let listing = initial;
  const api: SourcesApi & { set: (l: SourcesListing) => void } = {
    set: (l) => {
      listing = l;
    },
    listSources: vi.fn(async () => listing),
    setSourcePromptPolicy: vi.fn(async (id: string, policy: "first_time" | "always") => {
      listing = { ...listing, sources: listing.sources.map((s) => (s.id === id ? { ...s, promptPolicy: policy } : s)) };
      return listing;
    }),
    sourceTrustAnswer: vi.fn(async (id: string, trust: boolean) => {
      listing = {
        ...listing,
        sources: listing.sources.map((s) => (s.id === id && trust ? { ...s, trusted: true, status: "up" as const } : s)),
      };
      return listing;
    }),
    sourceView: vi.fn(async () => ({ payload: null, freshness: { asOf: null } })),
    setSourceViewHidden: vi.fn(async (view: string, hidden: boolean) => {
      const hiddenViews = listing.hiddenViews.filter((v) => v !== view);
      if (hidden) hiddenViews.push(view);
      listing = { ...listing, hiddenViews };
      return listing;
    }),
    attachSource: vi.fn(async (addr: string) => {
      if (!addr.startsWith("127.")) throw new Error(`\`${addr}\` is not a loopback address`);
      listing = {
        ...listing,
        sources: [...listing.sources, source("att", { origin: { kind: "attached", addr, token_file: "/t" }, status: "starting", trusted: false, trust: null })],
      };
      return listing;
    }),
    detachSource: vi.fn(async (id: string) => {
      listing = { ...listing, sources: listing.sources.filter((s) => s.id !== id) };
      return listing;
    }),
    setSourceKeyMatch: vi.fn(async (id: string, enabled: boolean, pattern: string | null) => {
      listing = { ...listing, sources: listing.sources.map((s) => (s.id === id ? { ...s, keyMatch: { enabled, pattern } } : s)) };
      return listing;
    }),
  };
  return api;
}

async function mount(initial: SourcesListing) {
  const api = fakeApi(initial);
  const store = new SourcesStore(api);
  const section = new SourcesSection({ store });
  document.body.appendChild(section.element);
  section.activate();
  await FLUSH();
  return { api, store, section };
}

function rows(section: SourcesSection): HTMLDivElement[] {
  return [...section.element.querySelectorAll<HTMLDivElement>(".chappa-source-row")];
}

describe("SourcesSection", () => {
  it("lists every source with its origin, status, last error and views", async () => {
    const { section } = await mount({
      sources: [
        source("github", { label: "GitHub" }),
        source("broken", { status: "down", lastError: "the source process exited with code 1", trusted: true }),
        source("att", {
          origin: { kind: "attached", addr: "127.0.0.1:7000", token_file: "/t" },
          warning: "the permissions of /t were not checked on this platform; keep it in a folder only your account can read",
        }),
      ],
      hiddenViews: [],
    });
    const [gh, broken, att] = rows(section);
    expect(gh.querySelector('[data-role="label"]')?.textContent).toBe("GitHub 1.2.3");
    expect(gh.querySelector('[data-role="status"]')?.textContent).toBe("Up");
    expect(gh.querySelector('[data-role="origin"]')?.textContent).toBe("github-cmd · app");
    const views = gh.querySelector('[data-role="views"]')?.textContent ?? "";
    expect(views).toContain("Work: as of 2026-01-02T03:04:05.000Z");
    expect(views).toContain("PRs: refreshing (the source answered 500)");
    expect(broken.querySelector('[data-role="status"]')?.textContent).toBe("Down");
    expect(broken.querySelector('[data-role="lastError"]')?.textContent).toBe("the source process exited with code 1");
    expect(att.querySelector('[data-role="origin"]')?.textContent).toBe("attached · 127.0.0.1:7000");
    expect(att.querySelector('[data-role="warning"]')?.textContent).toMatch(/not checked/);
    expect(att.querySelector('[data-action="detachSource"]')).not.toBeNull();
    expect(gh.querySelector('[data-action="detachSource"]')).toBeNull();
    section.dispose();
  });

  it("shows a failed start with its output and offers Restart through the command's restart", async () => {
    const lastError =
      "the source process exited with code 3 before answering the identity check (it was retried once, 2 s after it first exited)\nLast output:\nError: listen EADDRINUSE";
    const api = fakeApi({
      sources: [
        source("feed", { status: "down", lastError, trusted: false, trust: null, manifestId: null, views: [] }),
        source("ws", {
          status: "down",
          lastError: "the source process exited with code 1",
          origin: { kind: "launched", project_id: null, project_path: "/code/chappa.workspace.yml", command: "ws-cmd" },
        }),
        source("starting", { status: "starting", lastError: "the source process exited with code 3 before answering the identity check; starting it once more in 2 s" }),
        source("att", { status: "down", lastError: "not reachable", origin: { kind: "attached", addr: "127.0.0.1:7000", token_file: "/t" } }),
        source("fine", {}),
      ],
      hiddenViews: [],
    });
    const store = new SourcesStore(api);
    const restart = vi.fn(async (_s: Source) => {});
    const section = new SourcesSection({ store, restartSource: restart });
    document.body.appendChild(section.element);
    section.activate();
    await FLUSH();
    const [feed, ws, starting, att, fine] = rows(section);
    expect(feed.querySelector('[data-role="lastError"]')?.textContent).toBe(lastError);
    expect(feed.querySelector('[data-role="lastError"]')?.textContent).toContain("retried once");
    expect(feed.querySelector('[data-role="lastError"]')?.textContent).toContain("Error: listen EADDRINUSE");
    // Only a launched source that is down offers it: one starting again
    // already restarts, an attached one runs elsewhere, a running one has
    // no error.
    expect(starting.querySelector('[data-action="restartSource"]')).toBeNull();
    expect(att.querySelector('[data-action="restartSource"]')).toBeNull();
    expect(fine.querySelector('[data-action="restartSource"]')).toBeNull();
    // One Restart per row, whether or not the row shows an error.
    expect(feed.querySelectorAll('[data-action="restartSource"]')).toHaveLength(1);
    expect(ws.querySelectorAll('[data-action="restartSource"]')).toHaveLength(1);
    feed.querySelector<HTMLButtonElement>('[data-action="restartSource"]')!.click();
    ws.querySelector<HTMLButtonElement>('[data-action="restartSource"]')!.click();
    await FLUSH();
    expect(restart).toHaveBeenCalledTimes(2);
    expect(restart.mock.calls[0][0].id).toBe("feed");
    expect(restart.mock.calls[1][0].origin).toEqual({ kind: "launched", project_id: null, project_path: "/code/chappa.workspace.yml", command: "ws-cmd" });
    // A restart that fails says why, inline.
    restart.mockRejectedValueOnce(new Error("the project is not open"));
    feed.querySelector<HTMLButtonElement>('[data-action="restartSource"]')!.click();
    await FLUSH();
    await FLUSH();
    expect(section.element.querySelector('[data-role="sourcesError"]')?.textContent).toBe("the project is not open");
    section.dispose();
  });

  it("offers no Restart when the pane has no way to restart", async () => {
    const { section } = await mount({ sources: [source("broken", { status: "down", lastError: "the source process exited with code 1" })], hiddenViews: [] });
    expect(rows(section)[0].querySelector('[data-action="restartSource"]')).toBeNull();
    section.dispose();
  });

  it("names the folder a source's trust covers on its row", async () => {
    const { section } = await mount({
      sources: [source("narrow", { trustFolder: "Trusted by the folder tools/status" }), source("plain")],
      hiddenViews: [],
    });
    const [narrow, plain] = rows(section);
    expect(narrow.querySelector('[data-role="trustFolder"]')?.textContent).toBe("Trusted by the folder tools/status");
    expect(plain.querySelector('[data-role="trustFolder"]')).toBeNull();
    section.dispose();
  });

  it("says how to add one when there are none", async () => {
    const { section } = await mount({ sources: [], hiddenViews: [] });
    expect(section.element.textContent).toContain("source: {}");
    section.dispose();
  });

  it("states the rule a launched source is held to", async () => {
    const { section } = await mount({ sources: [], hiddenViews: [] });
    const text = section.element.textContent ?? "";
    expect(text).toContain("can only read and load what you trusted");
    expect(text).toContain("the installed packages it reaches included, so an install that changes one asks again");
    expect(text).toContain("trusted by its whole folder, or by the smaller folder its source: root names, so any change there asks again");
    section.dispose();
  });

  it("offers Trust only for a source awaiting review, and the dialog shows what the hash covers", async () => {
    const { api, section } = await mount({
      sources: [source("a", { trusted: false, status: "needs_review" }), source("b")],
      hiddenViews: [],
    });
    const [a, b] = rows(section);
    expect(a.querySelector('[data-action="trustSource"]')).not.toBeNull();
    expect(b.querySelector('[data-action="trustSource"]')).toBeNull();
    a.querySelector<HTMLButtonElement>('[data-action="trustSource"]')!.click();
    await FLUSH();
    const dialog = document.querySelector(".chappa-dialog")!;
    expect(dialog.querySelector(".chappa-dialog-message")!.textContent).toContain('Trust the source "a"?');
    // The structured prompt: who it is first, then each list.
    const text = dialog.querySelector(".chappa-trust-list")!.textContent ?? "";
    expect(text).toContain("a (a)");
    expect(text).toContain("github.com");
    expect(text).toContain("/srv/x");
    expect(text).toContain("Work");
    expect(text).toContain("PRs");
    expect(text).toContain("c0ffee0000000000…");
    expect(dialog.querySelector(".chappa-dialog-ok")?.textContent).toBe("Trust");
    dialog.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await FLUSH();
    await FLUSH();
    expect(api.sourceTrustAnswer).toHaveBeenCalledWith("a", true, "c0ffee".padEnd(64, "0"));
    // The repaint dropped the button: the source is trusted now.
    expect(rows(section)[0].querySelector('[data-action="trustSource"]')).toBeNull();
    expect(rows(section)[0].querySelector('[data-role="status"]')?.textContent).toBe("Up");
    section.dispose();
  });

  it("sends a declined review as trust=false with the same hash", async () => {
    const { api, section } = await mount({
      sources: [source("a", { trusted: false, status: "needs_review" })],
      hiddenViews: [],
    });
    rows(section)[0].querySelector<HTMLButtonElement>('[data-action="trustSource"]')!.click();
    await FLUSH();
    document.querySelector<HTMLButtonElement>(".chappa-dialog-cancel")!.click();
    await FLUSH();
    await FLUSH();
    expect(api.sourceTrustAnswer).toHaveBeenCalledWith("a", false, "c0ffee".padEnd(64, "0"));
    expect(rows(section)[0].querySelector('[data-action="trustSource"]')).not.toBeNull();
    section.dispose();
  });

  it("shows Rust's refusal inline when the manifest moved on under the dialog", async () => {
    const { api, section } = await mount({
      sources: [source("a", { trusted: false, status: "needs_review" })],
      hiddenViews: [],
    });
    api.sourceTrustAnswer = vi.fn(async () => {
      throw new Error("the source's manifest changed after the prompt was shown; nothing was trusted");
    });
    rows(section)[0].querySelector<HTMLButtonElement>('[data-action="trustSource"]')!.click();
    await FLUSH();
    document.querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await FLUSH();
    await FLUSH();
    const err = section.element.querySelector<HTMLDivElement>('[data-role="sourcesError"]')!;
    expect(err.style.display).not.toBe("none");
    expect(err.textContent).toMatch(/nothing was trusted/);
    section.dispose();
  });

  it("a manifest that changes under the open prompt replaces it, and only the newer hash is answered", async () => {
    const before = "c0ffee".padEnd(64, "0");
    const after = "beef".padEnd(64, "0");
    const { api, store, section } = await mount({
      sources: [source("a", { trusted: false, status: "needs_review" })],
      hiddenViews: [],
    });
    for (const b of document.querySelectorAll<HTMLButtonElement>(".chappa-dialog-cancel")) b.click();
    rows(section)[0].querySelector<HTMLButtonElement>('[data-action="trustSource"]')!.click();
    await FLUSH();
    expect(document.querySelectorAll(".chappa-trust-dialog").length).toBe(1);
    const base = source("a", { trusted: false, status: "needs_review" });
    api.set({ sources: [{ ...base, trust: { ...base.trust!, hash: after } }], hiddenViews: [] });
    await store.load();
    await FLUSH();
    const dialogs = document.querySelectorAll<HTMLElement>(".chappa-trust-dialog");
    expect(dialogs.length).toBe(1);
    expect(dialogs[0].querySelector(".chappa-trust-notice")?.textContent).toContain("changed again");
    expect(api.sourceTrustAnswer).not.toHaveBeenCalled();
    dialogs[0].querySelector<HTMLButtonElement>(".chappa-dialog-ok")!.click();
    await FLUSH();
    await FLUSH();
    expect(api.sourceTrustAnswer).toHaveBeenCalledTimes(1);
    expect(api.sourceTrustAnswer).toHaveBeenCalledWith("a", true, after);
    expect(api.sourceTrustAnswer).not.toHaveBeenCalledWith("a", expect.anything(), before);
    section.dispose();
  });

  it("hide switches are per view, default on, and persist through the store", async () => {
    const { api, section, store } = await mount({ sources: [source("a")], hiddenViews: ["prs"] });
    const toggle = (view: string) => section.element.querySelector<HTMLInputElement>(`input[data-view="${view}"]`)!;
    expect(toggle("work").checked).toBe(true);
    expect(toggle("prs").checked).toBe(false);
    expect(toggle("attention").checked).toBe(true);
    expect(toggle("environment").checked).toBe(true);
    toggle("work").checked = false;
    toggle("work").dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.setSourceViewHidden).toHaveBeenCalledWith("work", true);
    expect(store.get().hiddenViews.sort()).toEqual(["prs", "work"]);
    toggle("prs").checked = true;
    toggle("prs").dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.setSourceViewHidden).toHaveBeenCalledWith("prs", false);
    // The row and its data are untouched by hiding.
    expect(rows(section)).toHaveLength(1);
    section.dispose();
  });

  it("a trusted source serving Work has a key-match line: on by default, a pattern checked before it is kept", async () => {
    const { api, section, store } = await mount({ sources: [source("a"), source("b", { views: [], trust: null }), source("c", { trusted: false })], hiddenViews: [] });
    const line = (id: string) => rows(section).find((r) => r.dataset.sourceId === id)!.querySelector<HTMLElement>('[data-role="keyMatch"]');
    expect(line("b")).toBeNull();
    expect(line("c")).toBeNull();
    const toggle = line("a")!.querySelector<HTMLInputElement>('[data-action="keyMatch"]')!;
    const pattern = line("a")!.querySelector<HTMLInputElement>('[data-action="keyPattern"]')!;
    expect([toggle.checked, pattern.value, pattern.placeholder, pattern.disabled]).toEqual([true, "", "[A-Z][A-Z0-9]+-\\d+", false]);
    pattern.value = "([";
    pattern.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.setSourceKeyMatch).not.toHaveBeenCalled();
    expect(line("a")!.querySelector('[data-role="keyPatternError"]')?.textContent).toMatch(/^not a usable pattern/);
    pattern.value = "  [A-Z]+-\\d+ ";
    pattern.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.setSourceKeyMatch).toHaveBeenLastCalledWith("a", true, "[A-Z]+-\\d+");
    expect(store.byId("a")?.keyMatch).toEqual({ enabled: true, pattern: "[A-Z]+-\\d+" });
    // The list repainted with the stored choice; switching off keeps the pattern.
    const again = line("a")!.querySelector<HTMLInputElement>('[data-action="keyMatch"]')!;
    expect(line("a")!.querySelector<HTMLInputElement>('[data-action="keyPattern"]')!.value).toBe("[A-Z]+-\\d+");
    again.checked = false;
    again.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.setSourceKeyMatch).toHaveBeenLastCalledWith("a", false, "[A-Z]+-\\d+");
    expect(line("a")!.querySelector<HTMLInputElement>('[data-action="keyPattern"]')!.disabled).toBe(true);
    section.dispose();
  });

  it("attaches with both fields, reports Rust's refusal, and detaches", async () => {
    const { api, section } = await mount({ sources: [], hiddenViews: [] });
    const addr = section.element.querySelector<HTMLInputElement>('[data-field="attachAddr"]')!;
    const file = section.element.querySelector<HTMLInputElement>('[data-field="attachTokenFile"]')!;
    const attach = section.element.querySelector<HTMLButtonElement>('[data-action="attachSource"]')!;
    const err = section.element.querySelector<HTMLDivElement>('[data-role="attachError"]')!;
    attach.click();
    await FLUSH();
    expect(api.attachSource).not.toHaveBeenCalled();
    expect(err.textContent).toMatch(/Both/);
    addr.value = "10.0.0.5:7000";
    file.value = "/tmp/token";
    attach.click();
    await FLUSH();
    expect(api.attachSource).toHaveBeenCalledWith("10.0.0.5:7000", "/tmp/token");
    expect(err.textContent).toMatch(/not a loopback address/);
    addr.value = "127.0.0.1:7000";
    attach.click();
    await FLUSH();
    await FLUSH();
    expect(err.style.display).toBe("none");
    expect(addr.value).toBe("");
    expect(rows(section)).toHaveLength(1);
    rows(section)[0].querySelector<HTMLButtonElement>('[data-action="detachSource"]')!.click();
    await FLUSH();
    await FLUSH();
    expect(api.detachSource).toHaveBeenCalledWith("att");
    expect(rows(section)).toHaveLength(0);
    section.dispose();
  });
});

describe("SourcesSection — Refresh", () => {
  it("refreshes one trusted source, or all of them, saying nothing when nothing needed it", async () => {
    const api = fakeApi({
      sources: [
        source("gh", { views: [{ name: "work", pollSeconds: 60, asOf: null, nextUtc: null, refreshing: false, lastError: null, hasPayload: true }] }),
        source("busy"),
        source("new", { status: "needs_review", trusted: false }),
        source("old", { status: "needs_update" }),
      ],
      hiddenViews: [],
    });
    const refreshSource = vi.fn(async (sourceId: string, view: string | null) => ({
      views: [{ sourceId, view: view ?? "work", outcome: "queued" as const }],
    }));
    const refreshSourceViews = vi.fn(async () => ({
      views: [{ sourceId: "gh", view: "work", outcome: "just_refreshed" as const }],
    }));
    const store = new SourcesStore({ ...api, refreshSource, refreshSourceViews });
    const section = new SourcesSection({ store });
    document.body.appendChild(section.element);
    section.activate();
    await FLUSH();
    const [gh, busy, fresh, old] = rows(section);
    // Only trusted sources that can be polled get one; a view polling now
    // reads as such on its source's button.
    expect(fresh.querySelector('[data-action="refreshSource"]')).toBeNull();
    expect(old.querySelector('[data-action="refreshSource"]')).toBeNull();
    expect(busy.querySelector('[data-action="refreshSource"]')?.textContent).toBe("Refreshing…");
    const one = gh.querySelector<HTMLButtonElement>('[data-action="refreshSource"]')!;
    expect(one.textContent).toBe("Refresh");
    one.click();
    await FLUSH();
    expect(refreshSource).toHaveBeenCalledWith("gh", null);
    expect(one.textContent).toBe("Refresh");

    const all = section.element.querySelector<HTMLButtonElement>('[data-action="refreshAllSources"]')!;
    all.click();
    await FLUSH();
    expect(refreshSourceViews).toHaveBeenCalledWith(null, null);
    expect(all.textContent).toBe("Refresh all");
    expect(section.element.querySelector('[data-role="sourcesError"]')?.textContent).toBe("");
    section.dispose();
  });

  it("shows Rust's refusal of a refresh inline", async () => {
    const api = fakeApi({ sources: [source("gh")], hiddenViews: [] });
    const refreshSource = vi.fn(async () => {
      throw new Error("gh is not polling now: it is down");
    });
    const store = new SourcesStore({ ...api, refreshSource });
    const section = new SourcesSection({ store });
    document.body.appendChild(section.element);
    section.activate();
    await FLUSH();
    rows(section)[0].querySelector<HTMLButtonElement>('[data-action="refreshSource"]')!.click();
    await FLUSH();
    expect(section.element.querySelector('[data-role="sourcesError"]')?.textContent).toBe("gh is not polling now: it is down");
    section.dispose();
  });
});

describe("SettingsPane — Sources tab", () => {
  it("renders the Sources tab between Agents and Timers and activates it on open", async () => {
    const harness = stubSettings();
    await harness.store.load();
    const api = fakeApi({ sources: [source("a")], hiddenViews: [] });
    const pane = new SettingsPane({ store: harness.store, sources: new SourcesStore(api) });
    const labels = [...pane.element.querySelectorAll<HTMLButtonElement>(".chappa-settings-tab")].map((b) => b.textContent);
    expect(labels).toEqual(["Terminal", "Appearance", "Agents", "MCP", "Sources", "Security", "Credentials", "Timers", "About"]);
    pane.open("sources");
    await FLUSH();
    expect(pane.activeTab).toBe("sources");
    expect(api.listSources).toHaveBeenCalled();
    expect(pane.sourcesSection.element.querySelectorAll(".chappa-source-row")).toHaveLength(1);
    pane.dispose();
  });
});

describe("a source that is down or still starting", () => {
  async function mountWith(initial: SourcesListing, restartSource?: (s: Source) => Promise<void>) {
    const api = fakeApi(initial);
    const store = new SourcesStore(api);
    const section = new SourcesSection({ store, restartSource });
    document.body.appendChild(section.element);
    section.activate();
    await FLUSH();
    return section;
  }

  it("a launched source that is down gets Restart, which restarts its command", async () => {
    const restart = vi.fn(async (_source: Source) => undefined);
    const section = await mountWith(
      {
        sources: [
          source("stack", { status: "down", lastError: "the source process exited with code 101" }),
          source("ok"),
          source("att", { status: "down", origin: { kind: "attached", addr: "127.0.0.1:7000", token_file: "/t" } }),
          source("ws", {
            status: "down",
            origin: { kind: "launched", project_id: null as unknown as number, project_path: "/w.yml", command: "ws-cmd" },
          }),
        ],
        hiddenViews: [],
      },
      restart,
    );
    const [down, up, attached, ws] = rows(section);
    const btn = down.querySelector<HTMLButtonElement>('[data-action="restartSource"]')!;
    expect(btn.textContent).toBe("Restart");
    expect(up.querySelector('[data-action="restartSource"]')).toBeNull();
    expect(attached.querySelector('[data-action="restartSource"]'), "an attached source runs elsewhere").toBeNull();
    btn.click();
    await FLUSH();
    expect(restart.mock.calls[0][0].origin).toMatchObject({ kind: "launched", project_id: 1, command: "stack-cmd" });
    ws.querySelector<HTMLButtonElement>('[data-action="restartSource"]')!.click();
    await FLUSH();
    expect(restart.mock.lastCall![0].origin).toMatchObject({ kind: "launched", project_id: null, command: "ws-cmd" });
    section.dispose();
  });

  it("a refused restart says why, and without a restart handler there is no button", async () => {
    const section = await mountWith(
      { sources: [source("stack", { status: "down" })], hiddenViews: [] },
      vi.fn(async () => {
        throw new Error('Open its project to restart "stack-cmd".');
      }),
    );
    rows(section)[0].querySelector<HTMLButtonElement>('[data-action="restartSource"]')!.click();
    await FLUSH();
    const error = section.element.querySelector<HTMLElement>('[data-role="sourcesError"]')!;
    expect(error.style.display).toBe("");
    expect(error.textContent).toContain("Open its project");
    section.dispose();
    const plain = await mountWith({ sources: [source("stack", { status: "down" })], hiddenViews: [] });
    expect(rows(plain)[0].querySelector('[data-action="restartSource"]')).toBeNull();
    plain.dispose();
  });

  it("a starting source shows how long it has been waiting, and the count moves", async () => {
    const since = Date.now() - 75_000;
    const section = await mountWith({
      sources: [source("build", { status: "starting", waitingSinceMs: since }), source("quick", { status: "starting" })],
      hiddenViews: [],
    });
    const [build, quick] = rows(section);
    const chip = build.querySelector<HTMLElement>('[data-role="status"]')!;
    expect(chip.textContent).toMatch(/^Starting… 1m 1[5-6]s$/);
    expect(quick.querySelector('[data-role="status"]')?.textContent).toBe("Starting");
    section.tick(since + 130_000);
    expect(chip.textContent).toBe("Starting… 2m 10s");
    expect(startingLabel(since, since + 9_000)).toBe("Starting… 9s");
    expect(startingLabel(null, since)).toBe("Starting");
    section.dispose();
  });
});

describe("Add source", () => {
  it("opens the Add source page over the pane, and only when the app gives it what it needs", async () => {
    const api = fakeApi({ sources: [], hiddenViews: [] });
    const plain = new SourcesSection({ store: new SourcesStore(api) });
    expect(plain.element.querySelector('[data-action="addSource"]')).toBeNull();

    const container = document.createElement("div");
    const deps = {
      addService: vi.fn(async () => undefined),
      setToken: vi.fn(async () => undefined),
      allowPlainHttp: vi.fn(async () => undefined),
      serviceNames: async () => [],
      projects: async () => [{ id: 1, name: "app" }],
      saveProcess: vi.fn(async () => undefined),
      test: vi.fn(async () => ({ ok: true, lines: [] })),
      confirm: vi.fn(async () => true),
      nodeCheck: async () => "v22.15.0",
    };
    const section = new SourcesSection({ store: new SourcesStore(api), modalContainer: container, addSource: deps });
    const add = section.element.querySelector<HTMLButtonElement>('[data-action="addSource"]')!;
    add.click();
    expect(container.querySelector(".chappa-add-source-page")).not.toBeNull();
    add.click();
    expect(container.querySelectorAll(".chappa-add-source-page")).toHaveLength(1);
    container.querySelector<HTMLButtonElement>("[data-back]")!.click();
    expect(container.querySelector(".chappa-add-source-page")).toBeNull();
  });
});
