import { invoke } from "@tauri-apps/api/core";
import { fmtCost, fmtNum, fmtPct } from "./format";

export { fmtCost, fmtNum, fmtPct };

export const api = {
  getConfig: () => invoke<any>("read_config"),
  saveConfig: (cfg: any) => invoke<void>("save_config", { cfg }),
  getStatus: () => invoke<any>("get_status"),
  isPortOpen: (host: string, port: number) => invoke<boolean>("is_port_open", { host, port }),
  getQuota: (account: string, force = false) => invoke<any>("get_quota", { account, force }),
  reloadEngine: () => invoke<any>("reload_engine"),
  startService: (name: string) => invoke<void>("start_service", { name }),
  stopService: (name: string) => invoke<void>("stop_service", { name }),
  toggleService: (name: string) => invoke<void>("toggle_service", { name }),
  startEntry: () => invoke<void>("start_entry"),
  stopEntry: () => invoke<void>("stop_entry"),
  // service = 服务 id 或显示名；聚合（入口）就是普通服务的一种（入口服务 id/显示名）。
  // 入口已不再是独立维度：经入口的流量直接记在入口服务名下。
  getStats: (service: string, range = "today", start?: string, end?: string, model?: string) =>
    invoke<any>("get_stats", { service, range, start, end, model }),
  // 日历热力图：model 与 getStats 同一口径（跟随模型过滤与服务作用域），
  // 不传 = 该维度不过滤
  getDaily: (service: string, start: string, end: string, model?: string) =>
    invoke<any>("get_daily", { service, start, end, model }),
  // 实时列表：过滤（服务 + 模型）在 Rust 侧于截断前完成
  getLive: (service: string, model?: string) =>
    invoke<any>("get_live", { service, model }),
  fetchModels: (baseUrl: string, apiKey: string) =>
    invoke<any>("fetch_models", { baseUrl, apiKey }),
  openConfigFile: () => invoke<void>("open_config_file"),
  getConfigLocation: () => invoke<any>("get_config_location"),
  setConfigLocation: (path: string) => invoke<any>("set_config_location", { path }),
  toggleFloatFor: (service: string) => invoke<boolean>("toggle_float_for", { service }),
  togglePanel: () => invoke<boolean>("toggle_panel"),
  hidePanel: () => invoke<void>("hide_panel"),
  setFloatSize: (width: number, height: number) =>
    invoke<void>("set_float_size", { width, height }),
  quitApp: () => invoke<void>("quit_app"),
};
