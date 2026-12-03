// The credential broker as the window sees it: one seam over the Tauri
// commands, so the approval window, the waiting list and Settings ▸
// Credentials run against a fake in tests (broker_fake.ts).

import * as ipc from "./ipc";

export interface BrokerApi {
  state(): Promise<ipc.BrokerStateDto>;
  pending(): Promise<ipc.BrokerPendingDto[]>;
  previewAlways(id: string, scope: ipc.BrokerScope): Promise<ipc.BrokerPreviewDto>;
  decide(id: string, decision: ipc.BrokerDecision, scope?: ipc.BrokerScope): Promise<ipc.BrokerDecideResult>;
  setToken(service: string, token: string): Promise<void>;
  clearToken(service: string): Promise<void>;
  /** Resolves with the id of the terminal running the login. */
  login(service: string): Promise<number>;
  addService(def: ipc.BrokerServiceDef): Promise<void>;
  removeService(name: string): Promise<void>;
  removeOverride(id: string): Promise<void>;
  setOption<K extends ipc.BrokerOptionName>(name: K, value: ipc.BrokerOptions[K]): Promise<void>;
  audit(query: ipc.BrokerAuditQuery): Promise<ipc.BrokerAuditEntryDto[]>;
  onPendingChanged(handler: () => void): Promise<() => void>;
  /** The gate's approval window in minutes (0: none), for "Approve for N
   *  minutes". */
  windowMinutes(): Promise<number>;
}

export const realBrokerApi: BrokerApi = {
  state: ipc.brokerState,
  pending: ipc.brokerPending,
  previewAlways: ipc.brokerPreviewAlways,
  decide: ipc.brokerDecide,
  setToken: ipc.brokerSetToken,
  clearToken: ipc.brokerClearToken,
  login: ipc.brokerLogin,
  addService: ipc.brokerAddService,
  removeService: ipc.brokerRemoveService,
  removeOverride: ipc.brokerRemoveOverride,
  setOption: ipc.brokerSetOption,
  audit: ipc.brokerAudit,
  onPendingChanged: ipc.onBrokerPendingChanged,
  windowMinutes: async () => (await ipc.gateStatus()).touchWindowMinutes,
};
