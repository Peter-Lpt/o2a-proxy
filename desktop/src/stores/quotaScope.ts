/**
 * 额度取数范围（纯函数，无 vue / tauri 依赖，便于 node 直接跑用例）。
 *
 * 账号级转发默认值（`accounts[].max_tokens` / `context_1m` / `thinking_mode` / `pricing`）
 * 落地后，引擎的 `quota_snapshot` 改成账号优先：只要 `config.json` 的 `accounts[]` 里有
 * 这个 id 就能查额度（以前必须存在引用它的服务）。于是「没有服务的账号」也有额度卡，
 * 前端取数范围必须跟上：
 *
 *   枚举口径 = 参与聚合的账号 ∪ 有订阅制/免费计价服务的账号，
 *   再按「看起来需要额度」过滤（账号声明 quota_source / pricing，或名下服务声明不计费计价），
 *   纯按量账号不会被平白多打一次额度请求。
 */

/** `quota_source` 是否声明了额度来源（非空且不是 auto / none）。 */
export function isQuotaSourceDeclared(src: unknown): boolean {
  const q = String(src ?? "").trim();
  return !!q && q !== "auto" && q !== "none";
}

/** 计价声明是否属于「不计费」（字符串 "none" 兼容别名，或对象 mode = subscription / free）。 */
export function isNonTokenPricing(p: unknown): boolean {
  if (p === "none") return true;
  if (!p || typeof p !== "object" || Array.isArray(p)) return false;
  const mode = (p as any).mode;
  return mode === "subscription" || mode === "free";
}

/** 该账号是否需要取额度：账号自身声明，或其名下（已限定作用域的）服务声明不计费计价。 */
export function accountNeedsQuota(acc: any, services: any[]): boolean {
  if (isQuotaSourceDeclared(acc?.quota_source)) return true;
  if (isNonTokenPricing(acc?.pricing)) return true;
  return (services || []).some((s) => isNonTokenPricing(s?.pricing));
}

function accountIndex(all: any[]) {
  const byId = new Map<string, any>();
  const byName = new Map<string, any>();
  for (const a of all) {
    const id = String(a?.id ?? "").trim();
    const name = String(a?.name ?? "").trim();
    if (id && !byId.has(id)) byId.set(id, a);
    if (name && !byName.has(name)) byName.set(name, a);
  }
  // 服务的 account 字段历史上允许写账号显示名（id 优先）；折算成 id 再去查额度，
  // 否则引擎账号优先查不到会回 "account not found"。
  const canonical = (v: unknown): string => {
    const raw = String(v ?? "").trim();
    if (!raw || byId.has(raw)) return raw;
    const a = byName.get(raw);
    return a ? String(a.id ?? "").trim() : raw;
  };
  return { byId, canonical };
}

/**
 * 需要取额度的账号 id（保序去重）。
 *
 * - `participants === null` = 「参与聚合的账号」退化为全部账号（不限运行状态；`entry.accounts`
 *   留空同样 = 全部账号参与）；传数组 = 只取这些参与账号（聚合视图，`entryParticipantAccounts`）。
 * - 再并上「有订阅制/免费计价服务」的账号（兜底服务引用了一个配置里没有的账号 id）。
 * - 最后过滤掉看起来不需要额度的纯按量账号。
 */
export function quotaAccountIds(
  accounts: any[],
  services: any[],
  participants: any[] | null
): string[] {
  const all = accounts || [];
  const svcs = services || [];
  const { byId, canonical } = accountIndex(all);
  const ids: string[] = [];
  const push = (v: unknown) => {
    const id = String(v ?? "").trim();
    if (id && !ids.includes(id)) ids.push(id);
  };
  for (const a of participants === null ? all : participants || []) push(a?.id);
  for (const s of svcs) {
    if (isNonTokenPricing(s?.pricing)) push(canonical(s?.account));
  }
  return ids.filter((id) =>
    accountNeedsQuota(
      byId.get(id),
      svcs.filter((s) => canonical(s?.account) === id)
    )
  );
}

/**
 * 统计页的跨服务范围。聚合只包含参与账号；全部另纳入正在监听的独立服务。
 * 参与账号可以没有独立服务，且其订阅声明可能仍在已停止的服务上。
 */
export function statsQuotaAccountIds(
  accounts: any[],
  services: any[],
  participants: any[],
  running: Record<string, boolean> = {},
): string[] {
  const { canonical } = accountIndex(accounts);
  const selected = new Set(participants.map(a => canonical(a.id)));
  const standalone = services.filter(s => s.kind !== "entry" && s.account);
  for (const s of standalone) {
    if (running[s.id || s.comment] === true) selected.add(canonical(s.account));
  }
  return quotaAccountIds(
    accounts,
    standalone.filter(s => selected.has(canonical(s.account))),
    accounts.filter(a => selected.has(canonical(a.id))),
  );
}
