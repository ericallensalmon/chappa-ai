// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { StackJobsPage, defMeta, jobState, type StackJobsApi } from "./stack_jobs_page";
import type { StackJobDto, StackJobsListDto } from "../ipc";

const FLUSH = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

function job(over: Partial<StackJobDto> = {}): StackJobDto {
  return {
    id: "j1",
    projectId: 3,
    stack: "app",
    slot: 0,
    instance: "app-0",
    component: "api",
    job: "build",
    requester: { kind: "agent", processId: 7, label: "worker" },
    status: "queued",
    queuedUtc: "2026-12-03T10:00:00Z",
    snapshot: { head: "0123456789abcdef", patchHash: "h", added: 1, changed: 2, deleted: 0, files: 9, bytes: 100 },
    image: { name: "sdk:8", pinned: false, digests: ["sha256:abcdef0123456789abcdef"] },
    engine: "podman",
    os: "linux",
    network: "none",
    caps: { memoryMb: 2048, cpus: 2, pidsLimit: 4096, stepTimeoutsSecs: [1800] },
    steps: [],
    reports: [],
    artifacts: [],
    position: 2,
    ...over,
  };
}

function listing(over: Partial<StackJobsListDto> = {}): StackJobsListDto {
  return {
    project: 3,
    definitions: [
      { stack: "app", component: "api", job: "build", engine: "podman", os: "linux", image: "sdk:8", pinned: false, network: "none", memoryMb: 2048, cpus: 2, steps: 2 },
      {
        stack: "app",
        component: "web",
        job: "test",
        engine: "podman",
        os: "linux",
        image: "node:22",
        pinned: false,
        network: "none",
        memoryMb: null,
        cpus: null,
        steps: 1,
        refused: ["`source.readOnly: false` is refused: the source is always mounted read-only"],
      },
    ],
    jobs: [job(), job({ id: "j0", status: "done", position: undefined, steps: [{ argv: ["make"], exit: 0, timedOut: false, cancelled: false, millis: 1500 }], reports: [{ path: "test/r.trx", bytes: 9 }] })],
    refusal: null,
    ...over,
  };
}

function fakeApi(list: StackJobsListDto): StackJobsApi & { [k: string]: ReturnType<typeof vi.fn> } {
  return {
    list: vi.fn(async () => list),
    run: vi.fn(async () => ({ id: "j9", position: 1 })),
    log: vi.fn(async (_id: string, offset: number) => ({ text: offset === 0 ? "== step 1/1\nbuilding\n" : "", offset: 21, done: true })),
    cancel: vi.fn(async () => job({ status: "cancelled" })),
    folder: vi.fn(async () => "/app/stack-jobs/j0/out"),
    openFolder: vi.fn(async () => {}),
  };
}

const pages: StackJobsPage[] = [];
function page(api: StackJobsApi, say = vi.fn()): StackJobsPage {
  const p = new StackJobsPage(api, 3, "src1", "app", () => {}, say);
  document.body.appendChild(p.el);
  pages.push(p);
  return p;
}

afterEach(() => {
  for (const p of pages.splice(0)) p.dispose();
});

describe("the stack's jobs page", () => {
  it("lists the declared jobs with where they run, and a refused one cannot run", async () => {
    const api = fakeApi(listing());
    const p = page(api);
    await FLUSH();
    const build = p.el.querySelector<HTMLElement>('[data-def="app/api/build"]')!;
    expect(build.textContent).toContain("podman linux · sdk:8 (digest recorded per run) · network none · 2048 MB · 2 CPU · 2 steps");
    const refused = p.el.querySelector<HTMLElement>('[data-def="app/web/test"]')!;
    expect(refused.querySelector<HTMLButtonElement>('[data-action="run"]')!.disabled).toBe(true);
    expect(refused.textContent).toContain("always mounted read-only");
    build.querySelector<HTMLButtonElement>('[data-action="run"]')!.click();
    await FLUSH();
    expect(api.run).toHaveBeenCalledWith({ project: 3, stack: "app", slot: null, component: "api", job: "build", path: null });
  });

  it("shows each run's queue position, who asked, what it ran from, and cancels a waiting one", async () => {
    const api = fakeApi(listing());
    const p = page(api);
    await FLUSH();
    const waiting = p.el.querySelector<HTMLElement>('[data-job="j1"]')!;
    expect(waiting.textContent).toContain("waiting, #2 in the queue");
    expect(waiting.textContent).toContain("01234567 +1 ~2 -0");
    expect(waiting.textContent).toContain("agent worker");
    waiting.querySelector<HTMLButtonElement>('[data-action="cancel"]')!.click();
    await FLUSH();
    expect(api.cancel).toHaveBeenCalledWith("j1");
    const done = p.el.querySelector<HTMLElement>('[data-job="j0"]')!;
    expect(done.querySelector('[data-action="cancel"]')).toBeNull();
    expect(done.textContent).toContain("step 1: exit 0 in 1.5s");
    expect(done.textContent).toContain("report test/r.trx");
  });

  it("opens a run's log and reads it as text", async () => {
    const api = fakeApi(listing());
    const p = page(api);
    await FLUSH();
    p.el.querySelector<HTMLElement>('[data-job="j0"]')!.querySelector<HTMLButtonElement>('[data-action="log"]')!.click();
    await FLUSH();
    expect(api.log).toHaveBeenCalledWith("j0", 0);
    const pre = p.el.querySelector<HTMLElement>('[data-log="j0"]')!;
    expect(pre.textContent).toBe("== step 1/1\nbuilding\n");
    expect(pre.querySelector("*")).toBeNull();
  });

  it("an untrusted definition runs nothing and says why", async () => {
    const api = fakeApi(listing({ refusal: "the project's stack definition is not the one you trusted" }));
    const p = page(api);
    await FLUSH();
    expect(p.el.textContent).toContain("not the one you trusted");
    expect(p.el.querySelector<HTMLButtonElement>('[data-def="app/api/build"] [data-action="run"]')!.disabled).toBe(true);
  });

  it("opens a run's results folder and shows its restore and the hosts its network reached", async () => {
    const restored = job({
      id: "j5",
      status: "done",
      position: undefined,
      os: "windows",
      engine: "docker",
      artifacts: [{ path: "bin/app.exe", bytes: 9 }],
      restore: {
        image: { name: "sdk-linux:8", pinned: false },
        network: "registries",
        feeds: ["corp"],
        packagesAt: "C:\\packages",
        status: "done",
        steps: [],
        files: 12,
        bytes: 2 * 1024 * 1024,
        networkLog: { reached: ["api.nuget.org:443 (4)"], feeds: ["GET corp /v3/index.json: 200 (900 bytes)"], refused: ["evil.example is not on the egress list"] },
      },
    });
    const api = fakeApi(listing({ jobs: [restored] }));
    const p = page(api);
    await FLUSH();
    const row = p.el.querySelector<HTMLElement>('[data-job="j5"]')!;
    expect(row.textContent).toContain("restore done: sdk-linux:8 · network registries · feeds corp · 12 files (2.0 MB) at C:\\packages, read-only");
    const net = [...row.querySelectorAll<HTMLElement>("[data-network]")].map((e) => e.textContent);
    expect(net).toEqual([
      "restore reached api.nuget.org:443 (4)",
      "restore feeds: GET corp /v3/index.json: 200 (900 bytes)",
      "restore refused: evil.example is not on the egress list",
    ]);
    row.querySelector<HTMLButtonElement>('[data-action="openFolder"]')!.click();
    await FLUSH();
    expect(api.openFolder).toHaveBeenCalledWith("j5");
  });

  it("words its lines", () => {
    expect(jobState(job({ status: "running" }))).toBe("running");
    expect(jobState(job({ status: "failed", position: undefined }))).toBe("failed");
    expect(defMeta(listing().definitions[0]!)).toContain("network none");
  });
});
