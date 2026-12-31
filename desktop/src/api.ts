import { call } from "./transport";
import { fmtCost, fmtNum, fmtPct } from "./format";

export { fmtCost, fmtNum, fmtPct };

// 所有命令经 transport 转发（见 desktop/src/transport.ts）。
export const api = {
  getConfig: () => call<any>("read_config"),
  saveConfig: (cfg: any, expectedRevision: string) =>
    call<string>("save_config", { cfg, expectedRevision }),
  restoreConfigBackup: () => call<void>("restore_config_backup"),
  getStatus: () => call<any>("get_status"),
  isPortOpen: (host: string, port: number) => call<boolean>("is_port_open", { host, port }),
  getQuota: (account: string, force = false) => call<any>("get_quota", { account, force }),
  reloadEngine: () => call<any>("reload_engine"),
  startService: (name: string) => call<void>("start_service", { name }),
  stopService: (name: string) => call<void>("stop_service", { name }),
  toggleService: (name: string) => call<void>("toggle_service", { name }),
  startEntry: () => call<void>("start_entry"),
  stopEntry: () => call<void>("stop_entry"),
  // 让聚合入口重拉上游模型名（引擎 /_refresh_models）：返回 { port, names }
  refreshEntryModels: (expectedRevision: string) => call<{port:number; names:number}>("refresh_entry_models", {expectedRevision}),
  // service = 服务 id 或显示名；聚合（入口）就是普通服务的一种（入口服务 id/显示名）。
  // 入口已不再是独立维度：经入口的流量直接记在入口服务名下。
  getStats: (service: string, range = "today", start?: string, end?: string, model?: string) =>
    call<any>("get_stats", { service, range, start, end, model }),
  // 日历热力图：model 与 getStats 同一口径（跟随模型过滤与服务作用域），
  // 不传 = 该维度不过滤
  getDaily: (service: string, start: string, end: string, model?: string) =>
    call<any>("get_daily", { service, start, end, model }),
  // 实时列表：过滤（服务 + 模型）在 Rust 侧于截断前完成
  getLive: (service: string, model?: string) =>
    call<any>("get_live", { service, model }),
  fetchModels: (baseUrl: string, apiKey: string) =>
    call<any>("fetch_models", { baseUrl, apiKey }),
  openConfigFile: () => call<void>("open_config_file"),
  // 日志视图：name 为空只列 logs/ 目录；传名字则附带该文件尾部文本（默认 256KB 上限）
  readProxyLog: (name?: string, maxBytes?: number) =>
    call<any>("read_proxy_log", { name: name || null, maxBytes: maxBytes ?? null }),
  getConfigLocation: () => call<any>("get_config_location"),
  setConfigLocation: (path: string) => call<any>("set_config_location", { path }),
  toggleFloatFor: (service: string) => call<boolean>("toggle_float_for", { service }),
  togglePanel: () => call<boolean>("toggle_panel"),
  hidePanel: () => call<void>("hide_panel"),
  setFloatSize: (width: number, height: number) =>
    call<void>("set_float_size", { width, height }),
  quitApp: () => call<void>("quit_app"),
};
