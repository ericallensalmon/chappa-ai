// A credential broker in memory, for tests: it answers the same calls as
// the app's broker, keeps what it was asked in `calls`, and lets a test
// raise `broker-pending-changed` by hand. Never imported by the app.

import type { BrokerApi } from "./broker_api";
import type * as ipc from "./ipc";

export interface FakeCall {
  cmd: string;
  args: unknown[];
}

export function fakeAsk(over: Partial<ipc.BrokerPendingDto> = {}): ipc.BrokerPendingDto {
  return {
    id: "ask-1",
    service: "forge",
    transport: "http",
    kind: "change",
    say: "Merge pull request #12",
    guess: false,
    highlight: true,
    layer: "baseline",
    actor: { kind: "agent", label: "agent 3 (claude)", project: "shop" },
    agentReason: "The checks passed, so I am merging it.",
    exact: { method: "PUT", path: "/repos/shop/pulls/12/merge" },
    ageSecs: 4,
    expiresSecs: 596,
    ...over,
  };
}

export function fakeState(over: Partial<ipc.BrokerStateDto> = {}): ipc.BrokerStateDto {
  return {
    services: [
      {
        name: "forge",
        layer: "baseline",
        http: { base: "https://forge.example.test/api", tokenSet: true },
        projects: ["shop"],
      },
      { name: "boards", layer: "baseline", cli: { program: "boards", loggedIn: false }, projects: ["shop"] },
    ],
    overrides: [],
    options: { oneTimeUnknown: false, waitMinutes: 10 },
    gateOff: false,
    ...over,
  };
}

export class FakeBroker implements BrokerApi {
  calls: FakeCall[] = [];
  stateValue: ipc.BrokerStateDto;
  pendingValue: ipc.BrokerPendingDto[];
  auditValue: ipc.BrokerAuditEntryDto[] = [];
  minutes = 5;
  /** What `decide` answers; a refusal throws, as the command rejects. */
  decideAnswer: (id: string) => ipc.BrokerDecideResult = () => ({ ok: true });
  /** The terminal id `login` resolves with. */
  loginTerminal = 41;
  previews: Record<ipc.BrokerScope, ipc.BrokerPreviewDto> = {
    exact: { rule: "PUT /repos/shop/pulls/12/merge", say: "Merge pull request #12" },
    shape: { rule: "PUT /repos/shop/pulls/{id:number}/merge", say: "Merge any pull request in shop" },
  };
  private handlers = new Set<() => void>();

  constructor(state: ipc.BrokerStateDto = fakeState(), pending: ipc.BrokerPendingDto[] = []) {
    this.stateValue = state;
    this.pendingValue = pending;
  }

  /** Raise the pending-changed event, as the broker does when a call
   *  starts or stops waiting. */
  emitPendingChanged(): void {
    for (const h of [...this.handlers]) h();
  }

  called(cmd: string): FakeCall[] {
    return this.calls.filter((c) => c.cmd === cmd);
  }

  private log(cmd: string, ...args: unknown[]): void {
    this.calls.push({ cmd, args });
  }

  async state(): Promise<ipc.BrokerStateDto> {
    this.log("state");
    return structuredClone(this.stateValue);
  }

  async pending(): Promise<ipc.BrokerPendingDto[]> {
    this.log("pending");
    return structuredClone(this.pendingValue);
  }

  async previewAlways(id: string, scope: ipc.BrokerScope): Promise<ipc.BrokerPreviewDto> {
    this.log("previewAlways", id, scope);
    return { ...this.previews[scope] };
  }

  async decide(id: string, decision: ipc.BrokerDecision, scope?: ipc.BrokerScope): Promise<ipc.BrokerDecideResult> {
    this.log("decide", id, decision, scope);
    const answer = this.decideAnswer(id);
    this.pendingValue = this.pendingValue.filter((p) => p.id !== id);
    return answer;
  }

  async setToken(service: string, token: string): Promise<void> {
    this.log("setToken", service, token);
    const s = this.stateValue.services.find((x) => x.name === service);
    if (s?.http) s.http.tokenSet = true;
  }

  async clearToken(service: string): Promise<void> {
    this.log("clearToken", service);
    const s = this.stateValue.services.find((x) => x.name === service);
    if (s?.http) s.http.tokenSet = false;
  }

  async allowPlainHttp(service: string, host: string): Promise<void> {
    this.log("allowPlainHttp", service, host);
    const s = this.stateValue.services.find((x) => x.name === service);
    if (s?.http && s.http.networkHost === host) s.http.networkAllowed = true;
  }

  async removePlainHttp(service: string): Promise<void> {
    this.log("removePlainHttp", service);
    const s = this.stateValue.services.find((x) => x.name === service);
    if (s?.http) s.http.networkAllowed = false;
  }

  /** What `testGithubApp` answers; a refusal throws. */
  appReport: (service: string) => ipc.BrokerGithubAppReport = () => ({
    appId: 42,
    appName: "Test Bot",
    appSlug: "test-bot",
    accounts: ["octo"],
    installation: 7,
    testedUtc: 1_800_000_000,
  });

  async setGithubApp(service: string, appId: number, key: string): Promise<void> {
    this.log("setGithubApp", service, appId, key);
    const s = this.stateValue.services.find((x) => x.name === service);
    if (s?.githubApp) {
      s.githubApp.keySet = true;
      s.githubApp.appId = appId;
      s.githubApp.keyFingerprint = "0011223344556677";
      delete s.githubApp.tested;
    }
  }

  async clearGithubApp(service: string): Promise<void> {
    this.log("clearGithubApp", service);
    const s = this.stateValue.services.find((x) => x.name === service);
    if (s?.githubApp) {
      s.githubApp.keySet = false;
      delete s.githubApp.appId;
      delete s.githubApp.keyFingerprint;
      delete s.githubApp.tested;
    }
  }

  async testGithubApp(service: string): Promise<ipc.BrokerGithubAppReport> {
    this.log("testGithubApp", service);
    const r = this.appReport(service);
    const s = this.stateValue.services.find((x) => x.name === service);
    if (s?.githubApp) {
      s.githubApp.tested = {
        appName: r.appName,
        accounts: r.accounts,
        installation: r.installation,
        testedUtc: "2027-01-15T08:00:00Z",
      };
    }
    return r;
  }

  async login(service: string): Promise<number> {
    this.log("login", service);
    return this.loginTerminal;
  }

  async addService(def: ipc.BrokerServiceDef): Promise<void> {
    this.log("addService", def);
    this.stateValue.services.push({
      name: def.name,
      layer: "personal",
      ...(def.http ? { http: { base: def.http.base, tokenSet: false } } : {}),
      ...(def.cli ? { cli: { program: def.cli.program, loggedIn: null } } : {}),
      ...(def.git ? { git: { host: def.git.host } } : {}),
      projects: [],
    });
  }

  async removeService(name: string): Promise<void> {
    this.log("removeService", name);
    this.stateValue.services = this.stateValue.services.filter((s) => s.name !== name);
  }

  async removeOverride(id: string): Promise<void> {
    this.log("removeOverride", id);
    this.stateValue.overrides = this.stateValue.overrides.filter((o) => o.id !== id);
  }

  async setOption<K extends ipc.BrokerOptionName>(name: K, value: ipc.BrokerOptions[K]): Promise<void> {
    this.log("setOption", name, value);
    this.stateValue.options[name] = value;
  }

  async audit(query: ipc.BrokerAuditQuery): Promise<ipc.BrokerAuditEntryDto[]> {
    this.log("audit", query);
    return this.auditValue
      .filter((e) => (query.service ? e.service === query.service : true))
      .filter((e) => (query.since ? e.utc >= query.since : true))
      .slice(0, query.limit);
  }

  async onPendingChanged(handler: () => void): Promise<() => void> {
    this.handlers.add(handler);
    return () => this.handlers.delete(handler);
  }

  async windowMinutes(): Promise<number> {
    return this.minutes;
  }
}
