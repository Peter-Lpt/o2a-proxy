/**
 * 统计页「服务行」归因的**纯逻辑**：不依赖 Vue / Tauri，便于 Node 单测。
 *
 * 一条 `service` 名字可能是三种东西，显示方式不同（搞错会把历史服务标成"账号直达"）：
 * - 当前配置/运行态里的服务（或聚合入口本身）→ 显示监听端口；
 * - 参与账号（账号直达流量按账号名记账）→ 显示"账号直达"；
 * - 已从配置移除的历史服务名 → 显示"历史（已不在配置中）"。
 *
 * 判定顺序固定为「服务 → 账号 → 历史」：服务优先，避免服务 comment 与账号名撞车时误判。
 */

export type AttributionKind = "service" | "account" | "history";

export interface Attribution {
  kind: AttributionKind;
  /** 服务的监听端口；非服务态为 null（页面据此决定是否显示 `:端口`）。 */
  port: number | string | null;
  /** 悬停提示文案。 */
  tip: string;
}

/** 运行态行里的一条服务（引擎 /status 的 services[]）。 */
export interface RuntimeService {
  name?: string;
  port?: number | string;
  isEntry?: boolean;
}

export interface AttributionInput {
  /** 页面上可见的服务列表（已排除入口服务，入口由 entryName 单独认）。 */
  services?: any[];
  /** 运行态服务行（含派生的聚合行，其 isEntry=true）。 */
  runtime?: RuntimeService[];
  /** 账号列表（id / name）。 */
  accounts?: any[];
  /** 聚合入口的显示名（默认「聚合」）。 */
  entryName?: string;
  /** 聚合入口的运行中端口。 */
  entryPort?: number | string;
}

/** 这个名字是不是"当前存在"的服务（含聚合入口本身）。 */
export function isKnownService(name: string, input: AttributionInput): boolean {
  const n = String(name || "");
  if (!n) return false;
  // 聚合是配置里的一条服务（kind=entry），但它不在普通服务列表里，所以显式认它
  if (n === String(input.entryName || "").trim()) return true;
  if ((input.services || []).some((x) => String(x?.comment || "") === n)) return true;
  return (input.runtime || []).some(
    (x) => !x?.isEntry && String(x?.name || "") === n
  );
}

/** 这个名字是不是参与账号（引擎的账号直达流量记在账号显示名下，历史记录里也可能是账号 id）。 */
export function isAccountName(name: string, input: AttributionInput): boolean {
  const n = String(name || "");
  if (!n) return false;
  return (input.accounts || []).some((a: any) => {
    const id = String(a?.id || "");
    const display = String(a?.name || a?.id || "");
    return n === id || (!!display && n === display);
  });
}

/** 服务行的监听端口：聚合用运行中端口，普通服务用配置端口，运行态可兜底。 */
export function servicePort(name: string, input: AttributionInput): number | string {
  const n = String(name || "");
  if (n && n === String(input.entryName || "").trim()) {
    return input.entryPort ?? "?";
  }
  const s = (input.services || []).find((x) => String(x?.comment) === n);
  if (s) return s.listen_address ?? "?";
  const st = (input.runtime || []).find((x) => String(x?.name) === n);
  return st?.port ?? "?";
}

/** 归因：服务（带端口）→ 账号直达 → 历史。 */
export function attributeService(name: string, input: AttributionInput): Attribution {
  const n = String(name || "");
  if (isKnownService(n, input)) {
    return { kind: "service", port: servicePort(n, input), tip: `${n} · 监听端口` };
  }
  if (isAccountName(n, input)) {
    return {
      kind: "account",
      port: null,
      tip: "账号直达：没有独立监听端口，经聚合入口直转",
    };
  }
  return {
    kind: "history",
    port: null,
    tip: `「${n}」已从配置中移除，历史记录保留原名（当前没有同名服务或账号）`,
  };
}
