// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { AddSourcePage, customPlan, forgejoPlan, githubPlan, type AddSourceDeps } from "./add_source_page";

const FLUSH = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));
// Built here so no line looks like a real key.
const TOKEN = ["tok", "en", "-value-", "4c1d"].join("");

function fakeDeps(over: Partial<AddSourceDeps> = {}) {
  const calls: Array<{ cmd: string; args: unknown[] }> = [];
  const log =
    (cmd: string) =>
    async (...args: unknown[]) => {
      calls.push({ cmd, args });
      return undefined;
    };
  const deps: AddSourceDeps = {
    addService: log("addService") as AddSourceDeps["addService"],
    setToken: log("setToken") as AddSourceDeps["setToken"],
    allowPlainHttp: log("allowPlainHttp") as AddSourceDeps["allowPlainHttp"],
    serviceNames: async () => ["github"],
    projects: async () => [{ id: 7, name: "app" }],
    saveProcess: log("saveProcess") as AddSourceDeps["saveProcess"],
    test: vi.fn(async (kind: string, service: string, repos: string[]) => {
      calls.push({ cmd: "test", args: [kind, service, repos] });
      return { ok: true, user: "me", lines: ["The token belongs to me.", "owner/app: can be read."] };
    }),
    confirm: vi.fn(async () => true),
    nodeCheck: async () => "v22.15.0",
    ...over,
  };
  return { deps, calls, called: (cmd: string) => calls.filter((c) => c.cmd === cmd) };
}

async function open(deps: AddSourceDeps, kind: string) {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const onClose = vi.fn();
  const onAttach = vi.fn();
  const page = new AddSourcePage({ deps, container, onClose, onAttach });
  const choice = container.querySelector<HTMLButtonElement>(`[data-choice="${kind}"]`);
  choice?.click();
  await FLUSH();
  const field = (name: string) => container.querySelector<HTMLInputElement>(`[data-field="${name}"]`)!;
  const set = (name: string, value: string) => {
    const i = field(name);
    i.value = value;
    i.dispatchEvent(new Event("input"));
  };
  const click = async (action: string) => {
    container.querySelector<HTMLButtonElement>(`[data-action="${action}"]`)!.click();
    for (let i = 0; i < 5; i++) await FLUSH();
  };
  const text = (role: string) => container.querySelector(`[data-role="${role}"]`)?.textContent ?? "";
  return { page, container, field, set, click, text, onClose, onAttach };
}

describe("Add source planners", () => {
  it("a Forgejo source is written as the shipped source with its service; the address lives in the service only", () => {
    const p = forgejoPlan({ name: "forgejo", address: "https://forge.example.test/git/", repos: "owner/app, owner/lib", user: "me" }, []);
    if ("error" in p) throw new Error(p.error);
    expect(p.service).toEqual({
      name: "forgejo",
      http: { base: "https://forge.example.test/git", auth: "token" },
      rules: [{ allow: "GET /api/v1/*", say: "read issues and pull requests" }],
    });
    expect(p.plainHttpHost).toBeNull();
    expect(p.def.command).toBe("node");
    expect(p.def.source).toEqual({ shipped: "forgejo", needs: ["service:forgejo"] });
    expect(p.def.env).toEqual([
      ["CHAPPA_FORGEJO_REPOS", "owner/app owner/lib"],
      ["CHAPPA_FORGEJO_USER", "me"],
    ]);
    expect(JSON.stringify(p.def)).not.toContain("forge.example.test");
  });

  it("a supported source cannot be pointed at a public plain-http address, and a private one needs the allowance", () => {
    for (const address of ["http://8.8.8.8:3000", "http://203.0.113.9", "ftp://forge.example.test", "https://user:pw@forge.example.test"]) {
      expect("error" in forgejoPlan({ name: "forgejo", address, repos: "", user: "" }, []), address).toBe(true);
    }
    const lan = forgejoPlan({ name: "forgejo", address: "http://192.168.1.20:3000", repos: "", user: "" }, []);
    expect("error" in lan ? lan.error : lan.plainHttpHost).toBe("192.168.1.20:3000");
    const local = forgejoPlan({ name: "forgejo", address: "http://127.0.0.1:3000", repos: "", user: "" }, []);
    expect("error" in local ? local.error : local.plainHttpHost).toBeNull();
  });

  it("names, repositories and user names are checked before anything is made", () => {
    expect("error" in forgejoPlan({ name: "Forgejo!", address: "https://f.example.test", repos: "", user: "" }, [])).toBe(true);
    expect("error" in forgejoPlan({ name: "forgejo", address: "https://f.example.test", repos: "../x", user: "" }, [])).toBe(true);
    expect("error" in forgejoPlan({ name: "forgejo", address: "https://f.example.test", repos: "", user: "a b" }, [])).toBe(true);
    expect("error" in forgejoPlan({ name: "github", address: "https://f.example.test", repos: "", user: "" }, ["github"])).toBe(true);
    const gh = githubPlan({ name: "github", ciRepos: "owner/app" });
    expect("error" in gh ? gh.error : gh.def.source).toEqual({ shipped: "github", needs: ["child_process"] });
    const custom = customPlan({ name: "mine", command: "node tools/mine.mjs", needs: "worker, fs_write:.cache" });
    expect("error" in custom ? custom.error : custom.def.source).toEqual({ needs: ["worker", "fs_write:.cache"] });
    expect("error" in customPlan({ name: "mine", command: " ", needs: "" })).toBe(true);
  });
});

describe("Add source page", () => {
  it("the access token goes only to the keychain: never into the service, the command, its environment or the test", async () => {
    const f = fakeDeps();
    const p = await open(f.deps, "forgejo");
    p.set("address", "https://forge.example.test");
    p.set("repos", "owner/app");
    p.set("user", "me");
    p.set("token", TOKEN);
    await p.click("addSourceTest");
    expect(f.called("setToken")).toEqual([{ cmd: "setToken", args: ["forgejo", TOKEN] }]);
    expect(p.field("token").value).toBe("");
    expect(p.text("addSourceReport")).toContain("The token belongs to me.");
    await p.click("addSourceSave");
    expect(f.called("addService")).toHaveLength(1);
    expect(f.called("saveProcess")).toHaveLength(1);
    expect(f.called("saveProcess")[0].args[0]).toBe(7);
    const elsewhere = f.calls.filter((c) => c.cmd !== "setToken");
    expect(JSON.stringify(elsewhere)).not.toContain(TOKEN);
    expect(p.onClose).toHaveBeenCalled();
  });

  it("plain http to the network is warned about and goes only through the key-approved allowance, after a confirmation", async () => {
    const f = fakeDeps();
    const p = await open(f.deps, "forgejo");
    p.set("address", "http://192.168.1.20:3000");
    expect(p.text("plainHttpWarning")).toMatch(/plain http/);
    expect(p.text("plainHttpWarning")).toMatch(/https/);
    // Not ticked: nothing is allowed.
    await p.click("addSourceTest");
    expect(f.called("allowPlainHttp")).toEqual([]);
    p.field("allowPlainHttp").checked = true;
    await p.click("addSourceTest");
    expect(f.called("allowPlainHttp")).toEqual([{ cmd: "allowPlainHttp", args: ["forgejo", "192.168.1.20:3000"] }]);
  });

  it("declining an Add source confirmation sends nothing", async () => {
    const f = fakeDeps({ confirm: vi.fn(async () => false) });
    const p = await open(f.deps, "forgejo");
    p.set("address", "https://forge.example.test");
    p.set("token", TOKEN);
    await p.click("addSourceSave");
    expect(f.calls).toEqual([]);
    expect(p.field("token").value).toBe(TOKEN);
  });

  it("a public plain-http address is refused in the form, and nothing is made", async () => {
    const f = fakeDeps();
    const p = await open(f.deps, "forgejo");
    p.set("address", "http://8.8.8.8:3000");
    p.set("token", TOKEN);
    await p.click("addSourceSave");
    expect(f.calls).toEqual([]);
    expect(p.text("addSourceError")).toMatch(/https/);
  });

  it("without a Node that can run shipped sources, the form says what to install and makes nothing", async () => {
    const missing = "This source needs Node.js 22.15 or later, and no `node` was found on PATH. Install the current Node.js LTS";
    const f = fakeDeps({ nodeCheck: async () => Promise.reject(new Error(missing)) });
    const p = await open(f.deps, "forgejo");
    p.set("address", "https://forge.example.test");
    p.set("token", TOKEN);
    await p.click("addSourceTest");
    await p.click("addSourceSave");
    expect(f.calls).toEqual([]);
    expect(p.text("addSourceError")).toBe(missing);
    expect(p.onClose).not.toHaveBeenCalled();
    const gh = await open(f.deps, "github");
    await gh.click("addSourceSave");
    expect(f.calls).toEqual([]);
    expect(gh.text("addSourceError")).toContain("Node.js 22.15");
  });

  it("the form says it writes to the project's chappa.yml before anything is saved", async () => {
    const f = fakeDeps();
    for (const kind of ["forgejo", "github", "custom"]) {
      const p = await open(f.deps, kind);
      expect(p.container.textContent).toContain("writes this to the project's chappa.yml");
    }
    expect(f.calls).toEqual([]);
  });

  it("the server's user name wins over the one typed, and the test says so", async () => {
    const f = fakeDeps();
    const p = await open(f.deps, "forgejo");
    p.set("address", "https://forge.example.test");
    p.set("user", "someone-else");
    await p.click("addSourceTest");
    expect(p.text("addSourceReport")).toContain("belongs to me; that is used, not someone-else");
  });

  it("lists the shipped sources and the custom ones; the back arrow leaves a form for the list, then the page", async () => {
    const f = fakeDeps();
    const container = document.createElement("div");
    const onClose = vi.fn();
    const onAttach = vi.fn();
    new AddSourcePage({ deps: f.deps, container, onClose, onAttach });
    const choices = [...container.querySelectorAll<HTMLButtonElement>("[data-choice]")];
    expect(choices.map((c) => c.dataset.choice)).toEqual(["forgejo", "github", "ado", "custom", "attach"]);
    expect(choices.find((c) => c.dataset.choice === "ado")!.disabled).toBe(true);
    choices[0].click();
    await FLUSH();
    const arrow = container.querySelector<HTMLButtonElement>("[data-back]")!;
    arrow.click();
    expect(container.querySelector("[data-choice]")).not.toBeNull();
    arrow.click();
    expect(onClose).toHaveBeenCalled();

    const again = document.createElement("div");
    new AddSourcePage({ deps: f.deps, container: again, onClose, onAttach });
    again.querySelector<HTMLButtonElement>('[data-choice="attach"]')!.click();
    expect(onAttach).toHaveBeenCalled();
  });

  it("GitHub and a custom command write their source entries to the chosen project", async () => {
    const f = fakeDeps();
    const gh = await open(f.deps, "github");
    gh.set("ciRepos", "owner/app");
    await gh.click("addSourceSave");
    const custom = await open(f.deps, "custom");
    custom.set("name", "mine");
    custom.set("command", "node tools/mine.mjs");
    await custom.click("addSourceSave");
    const saved = f.called("saveProcess").map((c) => c.args as [number, { name: string; source: unknown }]);
    expect(saved.map(([id, def]) => [id, def.name, def.source])).toEqual([
      [7, "github", { shipped: "github", needs: ["child_process"] }],
      [7, "mine", { needs: [] }],
    ]);
    expect(f.called("addService")).toEqual([]);
  });
});
