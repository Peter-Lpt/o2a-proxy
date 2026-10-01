/**
 * 账号级转发默认值（`accounts[].max_tokens` / `context_1m` / `thinking_mode` / `pricing`）
 * 的纯逻辑：表单草稿读取、写回、保存前归一化、卡片文案。
 *
 * 无 vue / tauri 依赖，便于 node 直接跑用例。口径与引擎
 * `crates/o2a-config/src/load.rs::parse_account_defaults` / `parse_thinking_mode`
 * 以及 `model.rs::normalize_pricing_value` 对齐：
 * - `max_tokens`：数字或数字字符串；<= 0 / 非数字 = 未声明（引擎同样按未声明处理）
 * - `context_1m`：真值才算声明（引擎 `truthy`）
 * - `thinking_mode`：auto / none / passthrough / effort / enable_thinking；auto 缺省同义
 * - `pricing`：对象（mode = token / subscription / free，可带 plan 等附加键）或字符串 "none"
 */

/** thinking_mode 下拉（"自动（未声明）"与引擎缺省 auto 同义，不落字段）。 */
export const ACC_THINKING_OPTIONS = [
  { value: "", label: "自动（未声明）" },
  { value: "passthrough", label: "passthrough（thinking 对象原样透传）" },
  { value: "effort", label: "effort（reasoning_effort 档位）" },
  { value: "enable_thinking", label: "enable_thinking（布尔开关）" },
  { value: "none", label: "none（不透传）" },
];

/** pricing.mode 下拉（"无（未声明）"= 删除 pricing 字段）。 */
export const ACC_PRICING_MODES = [
  { value: "", label: "无（未声明）" },
  { value: "subscription", label: "subscription（订阅制，不计费）" },
  { value: "free", label: "free（免费，不计费）" },
  { value: "token", label: "token（按量计价）" },
];

/** 表单值：未声明 / auto 都显示为「自动（未声明）」。 */
export function accThinkingMode(acc: any): string {
  const v = String(acc?.thinking_mode ?? "").trim();
  return v === "auto" ? "" : v;
}

/** 写回 thinking_mode；未声明（""）不落字段，避免把未声明写成显式默认值。 */
export function setAccThinkingMode(acc: any, v: string): void {
  const next = String(v ?? "").trim();
  if (accThinkingMode(acc) === next) return;
  if (!next) delete acc.thinking_mode;
  else acc.thinking_mode = next;
}

/** 表单值：pricing.mode（字符串 "none" 是引擎认的 subscription 兼容别名）。 */
export function accPricingMode(acc: any): string {
  const p = acc?.pricing;
  if (p === "none") return "subscription";
  if (p && typeof p === "object" && !Array.isArray(p) && typeof p.mode === "string") {
    return p.mode.trim();
  }
  return "";
}

/** 表单值：pricing.plan（其它附加键不在这里暴露，但写回时原样保留）。 */
export function accPricingPlan(acc: any): string {
  const p = acc?.pricing;
  if (p && typeof p === "object" && !Array.isArray(p) && typeof p.plan === "string") {
    return p.plan;
  }
  return "";
}

/** 写回计价模式；""（无）= 删除整个 pricing 字段，其余键（batch 等）原样保留。 */
export function setAccPricingMode(acc: any, mode: string): void {
  const next = String(mode ?? "").trim();
  if (accPricingMode(acc) === next) return;
  if (!next) {
    delete acc.pricing;
    return;
  }
  const cur = acc?.pricing;
  const obj: any = cur && typeof cur === "object" && !Array.isArray(cur) ? { ...cur } : {};
  obj.mode = next;
  acc.pricing = obj;
}

/** 写回 plan；空 = 删除 plan。字符串别名（"none"）落到对象时补回 mode，避免退化成 token。 */
export function setAccPricingPlan(acc: any, plan: string): void {
  const next = String(plan ?? "").trim();
  if (accPricingPlan(acc) === next) return;
  const mode = accPricingMode(acc);
  const cur = acc?.pricing;
  const obj: any = cur && typeof cur === "object" && !Array.isArray(cur) ? { ...cur } : {};
  if (!obj.mode && mode) obj.mode = mode;
  if (next) obj.plan = next;
  else delete obj.plan;
  if (!obj.mode) {
    delete acc.pricing; // 没有 mode 的 pricing 对象无意义（引擎会按 token 解析）
    return;
  }
  acc.pricing = obj;
}

/**
 * 保存前归一化账号级转发默认值：留空 / 未勾选 / 非法一律不落配置。
 *
 * 只清理这四个字段，`quota_source` / `quota` / `api` 等其它账号字段原样保留。
 */
export function normalizeAccountDefaults(a: any): void {
  if (!a || typeof a !== "object") return;
  // max_tokens：留空 = 未声明；非正 / 非整数（含手写 "abc"）= 未声明（与引擎 parse_account_defaults 同口径）
  if (a.max_tokens === "" || a.max_tokens === undefined || a.max_tokens === null) {
    delete a.max_tokens;
  } else {
    const mt = Number(a.max_tokens);
    if (Number.isInteger(mt) && mt > 0) a.max_tokens = mt;
    else delete a.max_tokens;
  }
  // context_1m：未勾选 = 不写
  if (a.context_1m) a.context_1m = true;
  else delete a.context_1m;
  // thinking_mode：留空 / auto = 未声明（auto 与缺省同义，写进配置只是噪音）
  const tm = String(a.thinking_mode ?? "").trim();
  if (!tm || tm === "auto") delete a.thinking_mode;
  else a.thinking_mode = tm;
  // pricing：字符串原样保留（"none" = subscription 别名，"" = 显式 token，删了会变成按 quota_source 推断）；
  // 对象清掉空的 mode / plan；其它类型（数字 / 数组 / 布尔）按未声明丢弃。
  const p = a.pricing;
  if (typeof p === "string") {
    // 保留原值
  } else if (p && typeof p === "object" && !Array.isArray(p)) {
    if (typeof p.mode !== "string" || !p.mode.trim()) delete p.mode;
    if (typeof p.plan === "string" && !p.plan.trim()) delete p.plan;
    if (!Object.keys(p).length) delete a.pricing;
  } else if (p !== undefined && p !== null) {
    delete a.pricing;
  }
}

/** 上限文案：1000000 → 1M，128000 → 128k，4096 → 4k。 */
function fmtLimit(v: any): string {
  const n = Number(v);
  if (n >= 1_000_000) return `${Number((n / 1_000_000).toFixed(1))}M`;
  if (n >= 1000) return `${Math.round(n / 1000)}k`;
  return String(n);
}

/** 账号卡片上展示已声明的转发默认值（未声明不显示，返回空串）。 */
export function accDefaultsText(acc: any): string {
  const parts: string[] = [];
  const tm = accThinkingMode(acc);
  if (tm) parts.push(`思考 ${tm}`);
  const mode = accPricingMode(acc);
  if (mode) {
    const plan = accPricingPlan(acc);
    parts.push(plan ? `计价 ${mode} · ${plan}` : `计价 ${mode}`);
  }
  const mt = Number(acc?.max_tokens);
  if (Number.isInteger(mt) && mt > 0) parts.push(`上限 ${fmtLimit(mt)}`);
  if (acc?.context_1m) parts.push("1M 上下文");
  return parts.join(" · ");
}
