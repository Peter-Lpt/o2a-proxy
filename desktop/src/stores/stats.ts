/**
 * 统计域状态与轮询逻辑（ stores 拆分）。
 * stats / liveRecords 为引擎统计的响应式镜像；区间（range）与偏好持久化、
 * 模型过滤、额度卡可见性在此集中，PanelApp 心跳只负责触发。
 */
import { computed, reactive, ref } from "vue";
import { api } from "../api";
import { ALL, cfg, selected } from "./config";
import { activeSvc, entryParticipantAccounts, entryServiceId } from "./services";
import { isNonTokenPricing, quotaAccountIds } from "./quotaScope";

export const stats = reactive<any>({});
// 统计查询用显示名（comment）而不是内存里的 id：
// config 被外部修正/恢复 id 后，面板内存可能还持有旧 id（如 svc-0783f757），
// 直接传 id 会导致后端按 id 查不到数据；comment 能命中 JSONL 的 service 字段，
// 后端读取层还会按当前 config 把 service_id 归一化为 comment，改名也不丢。
/** 「全部」或「聚合」都属于"跨服务"作用域（选中具体服务时才收窄）。 */
export const isAllScope = (s: string) => s === ALL || s === "__entry__";

/// 聚合按入口实体查询：读取端把入口 id 归一为入口维度过滤（等价于旧的 via=entry），
/// 「全部」视图才查全量。这样聚合与普通服务共用同一条取数路径。
export const statsService = computed(() => {
  if (selected.value === "__entry__") return entryServiceId.value;
  if (isAllScope(selected.value)) return "";
  return activeSvc.value?.comment || selected.value;
});
/** 当前作用域的入站维度标记：聚合视图 = 只统计经入口转发的流量（记录层 via=entry），
 *  其余作用域不过滤。"全部"视图要全量，所以不能用 isAllScope（它含聚合）。
 *  主统计、日历热力图、实时列表共用这一处判定，避免三处各写一遍导致口径打架。 */
export const statsVia = computed(() => (selected.value === "__entry__" ? "entry" : undefined));
// 当前所选服务集合是否展示费用（订阅制如 opencode token/code plan 不计价）
export const showCost = computed(() => stats.showCost !== false);
export const liveRecords = ref<any[]>([]);

type RangeKey = "today" | "yesterday" | "week" | "lastweek" | "month" | "lastmonth" | "custom";
// 区间档位（历史档由日历点选自定义区间替代，仅今日/本月暴露为主档）
// 区间档位：下拉可选档 = 主档 + 快捷预设（近7天/近30天）；lastweek/lastmonth
// 仅保留 label 兼容（原 rangeOptions 死代码， 统一取值集合）
const rangeOptions: { value: RangeKey; label: string }[] = [
  { value: "today", label: "今日" },
  { value: "yesterday", label: "昨日" },
  { value: "week", label: "本周" },
  { value: "month", label: "本月" },
];
// 持久化偏好（）：下拉全集 today/yesterday/week/month/7d/30d 都可记忆，
// 重启后按同一语义恢复（7d/30d 重算相对日期）；自定义区间不记忆（原行为）
function readRangePref(): { range: RangeKey; preset: string | null } {
  try {
    const v = localStorage.getItem("o2a-stats-range");
    if (v === "today" || v === "yesterday" || v === "week" || v === "month") {
      return { range: v as RangeKey, preset: null };
    }
    if (v === "7d" || v === "30d") return { range: "custom", preset: v };
  } catch (_) {}
  return { range: "today", preset: null };
}
const _rangePref = readRangePref();
export const range = ref<RangeKey>(_rangePref.range);
export const presetKey = ref<string | null>(_rangePref.preset);
export function persistRangePref() {
  try {
    if (range.value === "custom") {
      if (presetKey.value) localStorage.setItem("o2a-stats-range", presetKey.value);
      else localStorage.removeItem("o2a-stats-range");
    } else {
      localStorage.setItem("o2a-stats-range", range.value);
    }
  } catch (_) {}
}
export const calOpen = ref(false);
export const customRange = ref<{ start: string; end: string } | null>(null);
// 启动时恢复「近7天/近30天」预设：按当天重算区间（不触发 loadStats，由 onMounted 统一拉取）
if (presetKey.value) {
  const now = new Date();
  const p = (n: number) => String(n).padStart(2, "0");
  const iso = (d: Date) => `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  const days = presetKey.value === "7d" ? 6 : 29;
  customRange.value = { start: iso(new Date(now.getTime() - days * 86400000)), end: iso(now) };
}
export const modelFilter = ref<string>("");

export const statsLoading = ref(false);
export const statsError = ref("");
export const chartResetKey = ref(0);

export const rangeLabel = computed(() => {
  if (range.value === "custom") {
    const s = String(stats.rangeStart || "").slice(5);
    const e = String(stats.rangeEnd || "").slice(5);
    return s && e ? `${s} ~ ${e}` : "自定义";
  }
  const r = String(stats.range || range.value);
  return rangeOptions.find((o) => o.value === r)?.label || "今日";
});


/** 聚合（统一入口）端口的流量合计：只含经入口转发的请求（记录层 via=entry）。 */
export const entryAgg = ref<any>(null);

export async function loadStats() {
  statsLoading.value = true;
  try {
    const c = customRange.value;
    const isCustom = range.value === "custom";
    // 聚合选中 = 只看经入口转发的流量（记录层 via=entry 过滤，后端全链路生效）
    const via = statsVia.value;
    const s = await api.getStats(
      statsService.value,
      range.value,
      isCustom && c ? c.start : undefined,
      isCustom && c ? c.end : undefined,
      modelFilter.value || undefined,
      via
    );
    Object.keys(stats).forEach((k) => delete (stats as any)[k]);
    Object.assign(stats, s || {});
    statsError.value = "";
    // 聚合行（仅「全部」视图需要；聚合选中时主数据已是 via=entry，不需要单独拉）
    if (selected.value === ALL) {
      const e = await api.getStats(
        "",
        range.value,
        isCustom && c ? c.start : undefined,
        isCustom && c ? c.end : undefined,
        modelFilter.value || undefined,
        "entry"
      );
      entryAgg.value = e?.rangeAgg || null;
    } else {
      entryAgg.value = null;
    }
  } catch (e: any) {
    // 统计目录缺失/未启用统计时给出可操作提示，不再静默
    statsError.value = "统计读取失败：" + (e || "未知错误") + "。请确认 config.json 已启用 cache_stats_enabled 且统计目录存在";
    entryAgg.value = null;
  } finally {
    statsLoading.value = false;
  }
  if (quotaVisible.value) loadQuota();
}

// ----------  订阅额度展示（订阅制服务：费用卡位置展示额度卡； 对象形式兼容） ----------
/** 不计费计价：字符串 "none"，或对象 mode = subscription / free（free 窗口同样算额度）。 */
function isSubscriptionSvc(s: any): boolean {
  return isNonTokenPricing(s?.pricing);
}
/** 聚合选中时把服务收窄到「参与账号」下的服务（聚合单位 = 账号）；其余视图原样返回。
 *  否则聚合视图会展示未参与账号的额度，与「聚合只聚参与账号」自相矛盾。 */
function scopedServices(svcs: any[]): any[] {
  if (selected.value !== "__entry__") return svcs;
  const keys = new Set<string>();
  for (const a of entryParticipantAccounts.value as any[]) {
    keys.add(String(a.id || ""));
    keys.add(String(a.name || ""));
  }
  return svcs.filter((s) => keys.has(String(s.account || "")));
}

/**
 * 需要取额度的账号 id（保序去重；取数口径见 `stores/quotaScope.ts`）。
 *
 * 引擎的额度查询已改为账号优先（`accounts[]` 里有这个 id 就能查），所以：
 * - 全部视图 = 全部账号 ∪ 有不计费计价服务的账号；
 * - 聚合视图 = 参与聚合的账号 ∪ 这些账号下的不计费计价服务；
 * 两者再按「看起来需要额度」（账号声明 quota_source / pricing，或名下服务声明不计费计价）
 * 过滤——「没有服务的账号直达」靠账号自身声明进入，纯按量账号不会平白多打额度请求。
 */
export const quotaAccounts = computed<string[]>(() => {
  if (!isAllScope(selected.value)) {
    const id = String(activeSvc.value?.account || "").trim();
    return id ? [id] : [];
  }
  const svcs = scopedServices((cfg.services || []) as any[]);
  const participants = selected.value === "__entry__" ? (entryParticipantAccounts.value as any[]) : null;
  return quotaAccountIds((cfg.accounts || []) as any[], svcs, participants);
});

export const quotaVisible = computed(() => {
  if (isAllScope(selected.value)) return quotaAccounts.value.length > 0;
  return isSubscriptionSvc(activeSvc.value);
});
export const quotaSnapshot = ref<any>(null);
// 全部/聚合视图下所有订阅账号的额度快照（“一个位置”集中展示；聚合视图只看参与账号）
export const quotaSnapshots = ref<any[]>([]);

function accountName(id: string): string {
  const acc = (cfg.accounts || []).find((a: any) => a.id === id);
  return acc?.name || acc?.id || id;
}

export async function loadQuota(force = false) {
  if (isAllScope(selected.value)) {
    const accs = quotaAccounts.value;
    if (!accs.length) {
      quotaSnapshot.value = null;
      quotaSnapshots.value = [];
      return;
    }
    const results = await Promise.allSettled(
      accs.map(async (id: string) => {
        try {
          const snap = await api.getQuota(id, force);
          return { account: id, accountName: accountName(id), ...(snap || {}) };
        } catch {
          return null;
        }
      })
    );
    quotaSnapshots.value = results
      .filter((r): r is PromiseFulfilledResult<any> => r.status === "fulfilled" && !!r.value)
      .map((r) => r.value)
      // 失败降级后的快照也保留；完全失败时前端隐藏该项
      .filter((s: any) => !s.error);
    return;
  }

  const acc = activeSvc.value?.account;
  if (!acc) return;
  try {
    quotaSnapshot.value = await api.getQuota(acc, force);
  } catch {
    // 引擎未运行 / 端口不可达：隐藏额度卡，不影响统计页其余渲染（）
    quotaSnapshot.value = null;
  }
}

export async function loadLive() {
  try {
    // 模型过滤与聚合作用域交给后端在「截断最近 80 条之前」完成：
    // 入口流量稀疏时，若前端在截断后的结果里过滤，会整块看不到记录。
    const d = await api.getLive(
      statsService.value,
      modelFilter.value || undefined,
      statsVia.value
    );
    liveRecords.value = d?.records || [];
  } catch (e) {
    liveRecords.value = [];
  }
}

export function setRange(r: RangeKey) {
  range.value = r;
  presetKey.value = null;
  persistRangePref();
  modelFilter.value = "";
  calOpen.value = false;
  loadStats();
}

// 时间区间下拉的当前值（ 修复）：主档直接映射；预设（近7天/近30天）保持
// 预设键显示"近 7 天"而非跳成"自定义"；仅日历手选的区间才显示"自定义"
export const rangeSelectValue = computed(() => {
  if (presetKey.value) return presetKey.value;
  if (["today", "yesterday", "week", "month"].includes(range.value)) return range.value;
  return "custom";
});

// 时间区间下拉选项（与模型过滤等下拉统一用 SelectBox 组件）；自定义区间时追加动态 label
export const rangeSelectOptions = computed(() => {
  const opts = [
    { value: "today", label: "今日" },
    { value: "yesterday", label: "昨日" },
    { value: "week", label: "本周" },
    { value: "month", label: "本月" },
    { value: "7d", label: "近 7 天" },
    { value: "30d", label: "近 30 天" },
  ];
  if (!presetKey.value && range.value === "custom") {
    opts.push({ value: "custom", label: `自定义 ${rangeLabel.value}` });
  }
  return opts;
});

// 时间区间下拉切换（SelectBox 直接传所选 value）
export function onRangeSelect(v: string) {
  if (["today", "yesterday", "week", "month"].includes(v)) {
    setRange(v as RangeKey);
  } else if (v === "7d" || v === "30d") {
    presetKey.value = v;
    onQuickRange(v);
  }
  // v === "custom"：当前已是自定义，无需处理
}

// 自定义区间：起止日期（YYYY-MM-DD）；保持日历展开，便于用户看到选中区间并可微调。
// fromPreset：来自"近7天/近30天"快捷（保持预设键以正确显示下拉文案并持久化）
export function setCustomRange(start: string, end: string, fromPreset = false) {
  customRange.value = { start, end };
  range.value = "custom";
  if (!fromPreset) presetKey.value = null;
  persistRangePref();
  modelFilter.value = "";
  loadStats();
}

export function onCalSelect(start: string, end: string) {
  setCustomRange(start, end);
}

// 日历底部快捷：昨日 / 近7天 / 近30天（今日/本月由外部主档位提供，避免重复）
export function onCalQuick(key: string) {
  const now = new Date();
  const p = (n: number) => String(n).padStart(2, "0");
  const iso = (d: Date) => `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  if (key === "yesterday") {
    const y = new Date(now.getTime() - 86400000);
    const s = iso(y);
    setCustomRange(s, s); // 日历手选性质：清除预设键
    return;
  }
  const days = key === "7d" ? 6 : 29;
  const start = iso(new Date(now.getTime() - days * 86400000));
  setCustomRange(start, iso(now), true);
}

// 图表头部快捷区间：近7天 / 近30天（复用日历快捷逻辑）
function onQuickRange(key: string) {
  onCalQuick(key);
}
