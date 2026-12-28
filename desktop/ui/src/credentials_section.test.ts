// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: async () => undefined, Channel: class {} }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import { FakeBroker, fakeState } from "./broker_fake";
import {
  CredentialsSection,
  OVERRIDE_MARK,
  PLAIN_HTTP_WARNING,
  SERVICE_WARNING,
  allowedByOverride,
  serviceProblem,
} from "./credentials_section";
import type * as ipc from "./ipc";
import { SettingsPane } from "./settings_pane";
import { stubSettings } from "./term/test-utils";

const FLUSH = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
const NOW = Date.parse("2026-03-01T12:00:00Z");

async function mounted(
  api: FakeBroker,
  confirm: (message: string, okLabel: string) => Promise<boolean> = async () => true,
): Promise<CredentialsSection> {
  const section = new CredentialsSection({ api, confirm, now: () => NOW });
  document.body.appendChild(section.element);
  section.activate();
  await FLUSH();
  await FLUSH();
  return section;
}

function within<T extends HTMLElement = HTMLElement>(root: ParentNode, sel: string): T {
  return root.querySelector<T>(sel)!;
}

function service(name: string): HTMLElement {
  return within(document, `[data-role=brokerService][data-service="${name}"]`);
}

function override(over: Partial<ipc.BrokerOverrideDto> = {}): ipc.BrokerOverrideDto {
  return {
    id: "o1",
    service: "forge",
    effect: "allow",
    rule: "PUT /repos/shop/pulls/{id:number}/merge",
    say: "Merge any pull request in shop",
    scope: "shape",
    createdUtc: "2026-02-28T09:30:00Z",
    fromAsk: "Merge pull request #12",
    active: true,
    ...over,
  };
}

afterEach(() => {
  document.body.replaceChildren();
});

describe("Settings ▸ Credentials", () => {
  it("a token is write-only: the field is emptied when sent and the tab says only set or not set", async () => {
    const state = fakeState();
    state.services[0].http!.tokenSet = false;
    const api = new FakeBroker(state);
    const section = await mounted(api);
    const row = service("forge");
    expect(within(row, "[data-role=brokerTokenState]").textContent).toBe("Token: not set");
    const field = within<HTMLInputElement>(row, "[data-role=brokerTokenInput]");
    expect(field.type).toBe("password");
    field.value = "s3cr3t-token-value";
    within<HTMLButtonElement>(row, "[data-action=brokerSetToken]").click();
    expect(field.value).toBe("");
    await FLUSH();
    await FLUSH();
    expect(api.called("setToken")).toEqual([{ cmd: "setToken", args: ["forge", "s3cr3t-token-value"] }]);
    const after = service("forge");
    expect(within(after, "[data-role=brokerTokenState]").textContent).toBe("Token: set");
    expect(within<HTMLInputElement>(after, "[data-role=brokerTokenInput]").value).toBe("");
    expect(section.element.outerHTML).not.toContain("s3cr3t-token-value");
    // Clear sends a clear, never a read.
    within<HTMLButtonElement>(after, "[data-action=brokerClearToken]").click();
    await FLUSH();
    await FLUSH();
    expect(api.called("clearToken")).toEqual([{ cmd: "clearToken", args: ["forge"] }]);
    expect(within(service("forge"), "[data-role=brokerTokenState]").textContent).toBe("Token: not set");
  });

  it("plain http to a server on your network is off and warned about; allowing it is confirmed, taking it back is not", async () => {
    const state = fakeState();
    state.services[0].http = { base: "http://192.168.1.20:3000/api", tokenSet: true, networkHost: "192.168.1.20:3000", networkAllowed: false };
    const api = new FakeBroker(state);
    const asked: string[] = [];
    await mounted(api, async (message) => {
      asked.push(message);
      return true;
    });
    const warning = () => within(service("forge"), "[data-role=brokerPlainHttpWarning]").textContent ?? "";
    expect(warning()).toContain("Off: nothing is sent to 192.168.1.20:3000");
    expect(warning()).toContain(PLAIN_HTTP_WARNING);
    expect(PLAIN_HTTP_WARNING).toContain("anyone on that network can read it");
    expect(PLAIN_HTTP_WARNING).toContain("The right setup is https on the server");
    within<HTMLButtonElement>(service("forge"), "[data-action=brokerAllowPlainHttp]").click();
    await FLUSH();
    await FLUSH();
    await FLUSH();
    expect(asked).toHaveLength(1);
    expect(asked[0]).toContain("192.168.1.20:3000");
    expect(asked[0]).toContain(PLAIN_HTTP_WARNING);
    expect(api.called("allowPlainHttp")).toEqual([{ cmd: "allowPlainHttp", args: ["forge", "192.168.1.20:3000"] }]);
    expect(warning()).toContain("Allowed: the token goes to 192.168.1.20:3000 over plain http");
    within<HTMLButtonElement>(service("forge"), "[data-action=brokerRemovePlainHttp]").click();
    await FLUSH();
    await FLUSH();
    expect(asked).toHaveLength(1);
    expect(api.called("removePlainHttp")).toEqual([{ cmd: "removePlainHttp", args: ["forge"] }]);
    expect(warning()).toContain("Off:");
  });

  it("declining the plain http confirmation sends nothing, and https shows no plain http line", async () => {
    const state = fakeState();
    state.services[0].http = { base: "http://forge.lan:3000", tokenSet: true, networkHost: "forge.lan:3000", networkAllowed: false };
    const api = new FakeBroker(state);
    await mounted(api, async () => false);
    within<HTMLButtonElement>(service("forge"), "[data-action=brokerAllowPlainHttp]").click();
    await FLUSH();
    await FLUSH();
    expect(api.called("allowPlainHttp")).toEqual([]);
    document.body.replaceChildren();
    await mounted(new FakeBroker());
    expect(service("forge").querySelector("[data-role=brokerPlainHttp]")).toBeNull();
  });

  it("an empty token field sends nothing", async () => {
    const api = new FakeBroker();
    await mounted(api);
    within<HTMLButtonElement>(service("forge"), "[data-action=brokerSetToken]").click();
    await FLUSH();
    expect(api.called("setToken")).toEqual([]);
  });

  it("Log in asks the broker to open the program's login; the login state is shown", async () => {
    const api = new FakeBroker();
    await mounted(api);
    const row = service("boards");
    expect(within(row, "[data-role=brokerLoginState]").textContent).toBe("Login: not logged in");
    within<HTMLButtonElement>(row, "[data-action=brokerLogin]").click();
    await FLUSH();
    expect(api.called("login")).toEqual([{ cmd: "login", args: ["boards"] }]);
  });

  it("adding a personal service shows the loosening warning, names the key only while the gate is on, and adds nothing when cancelled", async () => {
    for (const gateOff of [false, true]) {
      document.body.replaceChildren();
      const api = new FakeBroker(fakeState({ gateOff }));
      const asked: string[] = [];
      let answer = false;
      const section = await mounted(api, async (message) => {
        asked.push(message);
        return answer;
      });
      const fill = (): void => {
        within<HTMLInputElement>(section.element, "[data-role=brokerAddName]").value = "metrics";
        within<HTMLInputElement>(section.element, "[data-role=brokerAddBase]").value = "https://metrics.example.test/api";
      };
      fill();
      within<HTMLButtonElement>(section.element, "[data-action=brokerAddService]").click();
      await FLUSH();
      expect(asked).toHaveLength(1);
      expect(asked[0]).toContain(SERVICE_WARNING);
      if (gateOff) expect(asked[0]).not.toMatch(/key|touch|Hello/i);
      else expect(asked[0]).toContain("security key");
      expect(api.called("addService")).toEqual([]);
      answer = true;
      within<HTMLButtonElement>(section.element, "[data-action=brokerAddService]").click();
      await FLUSH();
      await FLUSH();
      expect(api.called("addService")).toEqual([
        { cmd: "addService", args: [{ name: "metrics", http: { base: "https://metrics.example.test/api" } }] },
      ]);
      expect(service("metrics")).not.toBeNull();
      expect(service("metrics").textContent).toContain("personal");
    }
  });

  it("a personal service reaches https, plain http only on this computer or a private network, and never carries credentials in its URL", () => {
    const ok = (base: string) => serviceProblem({ name: "svc", http: { base } }, []);
    expect(ok("https://api.example.test")).toBeNull();
    expect(ok("http://localhost:8080")).toBeNull();
    expect(ok("http://127.0.0.1:9000/x")).toBeNull();
    // Plain http off this computer: a name or a private address (sent only
    // once allowed with the key), never a public address.
    expect(ok("http://forge.lan:3000")).toBeNull();
    expect(ok("http://192.168.1.20:3000")).toBeNull();
    expect(ok("http://10.0.0.5")).toBeNull();
    expect(ok("http://[fd00::1]:3000")).toBeNull();
    expect(ok("http://192.0.2.7")).toMatch(/https/);
    expect(ok("http://169.254.169.254")).toMatch(/https/);
    expect(ok("http://100.64.0.1")).toMatch(/https/);
    expect(ok("http://[2001:db8::1]")).toMatch(/https/);
    expect(ok("ftp://api.example.test")).toMatch(/https/);
    expect(ok("https://user:pw@api.example.test")).toMatch(/password/);
    expect(serviceProblem({ name: "svc" }, [])).toMatch(/base URL/);
    expect(serviceProblem({ name: "forge", http: { base: "https://a.test" } }, ["forge"])).toMatch(/already/);
    expect(serviceProblem({ name: "svc", cli: { program: "bin/tool", login: [] } }, [])).toMatch(/path/);
    // A full path is fine, as the broker takes one.
    expect(serviceProblem({ name: "svc", cli: { program: "/usr/bin/tool", login: [] } }, [])).toBeNull();
    expect(serviceProblem({ name: "svc", cli: { program: "C:\Tools\tool.exe", login: [] } }, [])).toBeNull();
    // The broker's own name rule.
    expect(serviceProblem({ name: "Svc", http: { base: "https://a.test" } }, [])).toMatch(/lowercase/);
    expect(serviceProblem({ name: "s.v", http: { base: "https://a.test" } }, [])).toMatch(/lowercase/);
  });

  it("a refused personal service is not sent to the broker", async () => {
    const api = new FakeBroker();
    const confirm = vi.fn(async () => true);
    const section = await mounted(api, confirm);
    within<HTMLInputElement>(section.element, "[data-role=brokerAddName]").value = "svc";
    within<HTMLInputElement>(section.element, "[data-role=brokerAddBase]").value = "http://192.0.2.7";
    within<HTMLButtonElement>(section.element, "[data-action=brokerAddService]").click();
    await FLUSH();
    expect(confirm).not.toHaveBeenCalled();
    expect(api.called("addService")).toEqual([]);
    expect(within(section.element, "[data-role=brokerAddNote]").textContent).toMatch(/https/);
  });

  it("overrides are listed with when and from which ask, loosening ones stay marked, and Revoke removes one in one click", async () => {
    const api = new FakeBroker(
      fakeState({ overrides: [override(), override({ id: "o2", effect: "deny", say: "Delete a repository", scope: "exact" })] }),
    );
    const section = await mounted(api);
    const rows = [...section.element.querySelectorAll<HTMLElement>("[data-role=brokerOverride]")];
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).toContain("Always allow · forge");
    expect(rows[0].textContent).toContain("Merge any pull request in shop");
    expect(rows[0].textContent).toContain("2026-02-28 09:30 UTC");
    expect(rows[0].textContent).toContain("Merge pull request #12");
    expect(rows[0].textContent).toContain("calls of this shape");
    expect(within(rows[0], "[data-role=brokerOverrideMark]").textContent).toContain(OVERRIDE_MARK);
    // A tightening is not marked as a loosening.
    expect(rows[1].querySelector("[data-role=brokerOverrideMark]")).toBeNull();
    within<HTMLButtonElement>(rows[0], "[data-action=brokerRevoke]").click();
    await FLUSH();
    await FLUSH();
    expect(api.called("removeOverride")).toEqual([{ cmd: "removeOverride", args: ["o1"] }]);
    expect(section.element.querySelectorAll("[data-role=brokerOverride]")).toHaveLength(1);
  });

  it("the unknown-call option shows its state and the switch sends it", async () => {
    const api = new FakeBroker();
    const section = await mounted(api);
    const toggle = within<HTMLInputElement>(section.element, "[data-setting=brokerOneTimeUnknown]");
    expect(toggle.checked).toBe(false);
    toggle.checked = true;
    toggle.dispatchEvent(new Event("change"));
    await FLUSH();
    await FLUSH();
    expect(api.called("setOption")).toEqual([{ cmd: "setOption", args: ["oneTimeUnknown", true] }]);
    expect(toggle.checked).toBe(true);
  });

  it("the audit log filters by service and period and marks calls allowed by an override", async () => {
    const api = new FakeBroker();
    const entry = (over: Partial<ipc.BrokerAuditEntryDto>): ipc.BrokerAuditEntryDto => ({
      utc: "2026-03-01T11:30:00Z",
      actor: "agent 3 (claude)",
      service: "forge",
      transport: "http",
      rule: "PUT /repos/shop/pulls/{id:number}/merge",
      layer: "baseline",
      call: "PUT /repos/shop/pulls/12/merge",
      outcome: "allowed",
      status: 200,
      bytes: 512,
      ...over,
    });
    api.auditValue = [
      entry({ layer: "override" }),
      entry({ layer: "override", outcome: "denied", utc: "2026-03-01T11:40:00Z" }),
      entry({ service: "boards", transport: "cli", call: "boards item list", utc: "2026-03-01T11:50:00Z" }),
      entry({ utc: "2026-02-20T10:00:00Z" }),
    ];
    const section = await mounted(api);
    // Default: the last 24 hours, every service.
    expect(api.called("audit").at(-1)!.args[0]).toEqual({ limit: 200, since: "2026-02-28T12:00:00.000Z" });
    let rows = [...section.element.querySelectorAll<HTMLElement>("[data-role=brokerAuditEntry]")];
    expect(rows).toHaveLength(3);
    expect(rows[0].querySelector("[data-role=brokerAuditOverrideMark]")!.textContent).toBe(OVERRIDE_MARK);
    expect(rows[1].querySelector("[data-role=brokerAuditOverrideMark]")).toBeNull();
    expect(rows[2].querySelector("[data-role=brokerAuditOverrideMark]")).toBeNull();
    const svc = within<HTMLSelectElement>(section.element, "[data-role=brokerAuditService]");
    svc.value = "boards";
    svc.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.called("audit").at(-1)!.args[0]).toEqual({ limit: 200, since: "2026-02-28T12:00:00.000Z", service: "boards" });
    rows = [...section.element.querySelectorAll<HTMLElement>("[data-role=brokerAuditEntry]")];
    expect(rows).toHaveLength(1);
    const period = within<HTMLSelectElement>(section.element, "[data-role=brokerAuditPeriod]");
    svc.value = "";
    period.value = "all";
    period.dispatchEvent(new Event("change"));
    await FLUSH();
    expect(api.called("audit").at(-1)!.args[0]).toEqual({ limit: 200 });
    expect(section.element.querySelectorAll("[data-role=brokerAuditEntry]")).toHaveLength(4);
    expect(allowedByOverride(entry({ layer: "baseline" }))).toBe(false);
  });

  it("service names, rules and audit text from the broker are drawn as text", async () => {
    const evil = '<img src=x onerror="alert(1)">';
    const state = fakeState({ overrides: [override({ rule: evil, say: evil, fromAsk: evil, service: evil })] });
    state.services.push({
      name: evil,
      layer: "personal",
      http: { base: evil, tokenSet: false },
      cli: { program: evil, loggedIn: null },
      git: { host: evil },
      projects: [evil],
      problem: evil,
    });
    const api = new FakeBroker(state);
    api.auditValue = [
      {
        utc: evil,
        actor: evil,
        service: evil,
        transport: "http",
        rule: evil,
        layer: "baseline",
        call: evil,
        outcome: evil,
        // Typed a number, but drawn as text whatever arrives.
        status: evil as unknown as number,
        bytes: 0,
      },
    ];
    const section = await mounted(api);
    within<HTMLSelectElement>(section.element, "[data-role=brokerAuditPeriod]").value = "all";
    await section.loadAudit();
    expect(section.element.querySelector("img")).toBeNull();
    expect(section.element.textContent).toContain(evil);
  });

  it("an unavailable broker says so and lists nothing", async () => {
    const api = new FakeBroker();
    api.state = async () => {
      throw new Error("not in the app");
    };
    const section = await mounted(api);
    expect(within(section.element, "[data-role=brokerStatus]").textContent).toBe("The credential broker is not available.");
    expect(section.element.querySelectorAll("[data-role=brokerService]")).toHaveLength(0);
  });

  it("Settings has a Credentials tab after Security", async () => {
    const harness = stubSettings();
    await harness.store.load();
    const pane = new SettingsPane({ store: harness.store, broker: new FakeBroker() });
    const tabs = [...pane.element.querySelectorAll<HTMLElement>(".chappa-settings-tab")].map((t) => t.dataset.tab);
    expect(tabs.indexOf("credentials")).toBe(tabs.indexOf("security") + 1);
    pane.selectTab("credentials", false);
    expect(pane.activeTab).toBe("credentials");
    const panel = pane.credentialsSection.element.parentElement!;
    expect(panel.dataset.tab).toBe("credentials");
    expect(panel.hidden).toBe(false);
    pane.dispose();
  });
});
