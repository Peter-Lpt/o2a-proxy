/**
 * 统计域状态与轮询逻辑（stores 拆分）。
 * stats / liveRecords 为引擎统计的响应式镜像；区间（range）与偏好持久化、
 * 模型过滤、额度卡可见性在此集中，PanelApp 心跳只负责触发。
 */
import { computed, reactive, ref } from "vue";
import { api } from "../api";
import { ALL, cfg, page, selected } from "./config";
import { activeSvc, entryParticipantAccounts, entryRunning, entryServiceId, runningMap } from "./services";
import { isNonTokenPricing, statsQuotaAccountIds } from "./quotaScope";
import { errText } from "./ui";

export const stats = reactive<any>({});
/** 「全部」或「聚合」都属于"跨服务"作用域（选中具体服务时才收窄）。 */
export const isAllScope = (s: string) => s === ALL || s === "__entry__";

/**
 * 统计查询的取数口径：普通服务传显示名（comment），后端按 JSONL 的 `service` 名匹配 ——
 * config 被外部修正/恢复 id 后，面板内存可能还持有旧 id（如 svc-0783f757），传 id 会查不到数据；
 * 聚合传稳定 id（`svc-entry` 不在配置的服务名表里），后端按 id 命中入口服务那一行
 * （service=聚合 / service_id=svc-entry）；「全部」传空串查全量。
 * 两者共用同一条取数路径，只有这里取值不同。
 */
export const statsService = computed(() => {
  if (selected.value === "__entry__") return entryServiceId.value;
  if (isAllScope(selected.value)) return "";
  return activeSvc.value?.comment || selected.value;
});
// 当前所选服务集合是否展示费用（订阅制如 opencode token/code plan 不计价）
export const showCost = computed(() => stats.showCost !== false);
const liveSnapshot = ref<{ key: string; records: any[] }>({ key: "", records: [] });
export const liveRecords = computed(() =>
  liveSnapshot.value.key === liveKey.value ? liveSnapshot.value.records : []
);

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
// 持久化偏好：下拉全集 today/yesterday/week/month/7d/30d 都可记忆，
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


// 实时列表始终查询最近记录，只有统计查询依赖日期。
const liveKey = computed(() => JSON.stringify([selected.value, statsService.value, modelFilter.value]));
const statsKey = computed(() => JSON.stringify([
  liveKey.value, range.value, range.value === "custom" ? customRange.value : null,
]));
let displayedStatsKey = "";
let pendingStats: { key: string } | undefined;
let pendingLive: { key: string } | undefined;

export async function loadStats() {
  // 同范围心跳复用在途查询，避免慢查询一直被下一次轮询淘汰。
  const key = statsKey.value;
  if (pendingStats?.key === key) return;
  const request = { key };
  pendingStats = request;
  if (key !== displayedStatsKey) statsError.value = "";
  statsLoading.value = true;
  try {
    const c = range.value === "custom" ? customRange.value : null;
    const s = await api.getStats(statsService.value, range.value, c?.start, c?.end, modelFilter.value || undefined);
    if (pendingStats !== request || key !== statsKey.value) return;
    Object.keys(stats).forEach((k) => delete (stats as any)[k]);
    Object.assign(stats, s || {});
    displayedStatsKey = key;
    statsError.value = "";
  } catch (e) {
    if (pendingStats !== request || key !== statsKey.value) return;
    // 切换失败时不能把原范围的数据留在新筛选条件下。
    if (key !== displayedStatsKey) Object.keys(stats).forEach(k => delete stats[k]);
    // 统计目录缺失/未启用统计时给出可操作提示，不再静默
    // （只落状态，由 StatsView 的红条展示，不弹 toast）
    statsError.value = `统计读取失败：${errText(e)}。请确认 config.json 已启用 cache_stats_enabled 且统计目录存在`;
  } finally {
    if (pendingStats === request) {
      pendingStats = undefined;
      statsLoading.value = false;
    }
  }
  // 面板隐藏的统计标签不主动查询额度，尤其不能在编辑参与账号时探测临时勾选项。
  if (page.value === "stats" && quotaVisible.value) loadQuota();
  return !statsError.value;
}

// ----------  订阅额度展示（订阅制服务：费用卡位置展示额度卡； 对象形式兼容） ----------
/** 不计费计价：字符串 "none"，或对象 mode = subscription / free（free 窗口同样算额度）。 */
function isSubscriptionSvc(s: any): boolean {
  return isNonTokenPricing(s?.pricing);
}
export const quotaAccounts = computed<string[]>(() => {
  if (!isAllScope(selected.value)) {
    const id = String(activeSvc.value?.account || "").trim();
    return id ? [id] : [];
  }
  const all = selected.value === ALL;
  return statsQuotaAccountIds(
    cfg.accounts || [], cfg.services || [],
    !all || entryRunning.value ? entryParticipantAccounts.value : [],
    all ? runningMap.value : undefined,
  );
});

export const quotaVisible = computed(() =>
  quotaAccounts.value.length > 0 && (isAllScope(selected.value) || isSubscriptionSvc(activeSvc.value))
);

// 范围改变即隐藏旧快照，慢请求也不能覆盖后发请求的结果。
const quotaKey = computed(() => JSON.stringify([selected.value, ...quotaAccounts.value]));
const snapshots = ref<{ key: string; rows: any[] }>({ key: "", rows: [] });
export const quotaSnapshots = computed(() =>
  snapshots.value.key === quotaKey.value ? snapshots.value.rows : []
);
export const quotaSnapshot = computed(() => quotaSnapshots.value[0] ?? null);
let pendingQuota: { key: string } | undefined;

export function invalidateQuota() {
  pendingQuota = undefined;
  snapshots.value = { key: "", rows: [] };
}

function accountName(id: string): string {
  const acc = (cfg.accounts || []).find((a: any) => a.id === id);
  return acc?.name || acc?.id || id;
}

export async function loadQuota(force = false) {
  const key = quotaKey.value;
  // 同一范围的心跳不能反复抢占慢查询或用户发起的强制刷新。
  if (!force && pendingQuota?.key === key) return;
  const request = { key };
  pendingQuota = request;
  const multi = isAllScope(selected.value);
  const rows = await Promise.all(quotaAccounts.value.map(async id => {
    try {
      const snap = await api.getQuota(id, force);
      if (!snap || (multi && snap.error)) return null;
      return multi ? { ...snap, account: id, accountName: accountName(id) } : snap;
    } catch {
      return null;
    }
  }));
  if (pendingQuota !== request) return;
  pendingQuota = undefined;
  if (key === quotaKey.value) snapshots.value = { key, rows: rows.filter(Boolean) };
}

export async function loadLive() {
  const key = liveKey.value;
  if (pendingLive?.key === key) return;
  const request = { key };
  pendingLive = request;
  let records: any[] = [];
  try {
    // 模型过滤与服务作用域交给后端在「截断最近 80 条之前」完成：
    // 入口流量稀疏时，若前端在截断后的结果里过滤，会整块看不到记录。
    const d = await api.getLive(statsService.value, modelFilter.value || undefined);
    records = d?.records || [];
  } catch {
    // 当前查询失败时沿用空列表。
  }
  if (pendingLive !== request) return;
  pendingLive = undefined;
  if (key === liveKey.value) liveSnapshot.value = { key, records };
}

export function setRange(r: RangeKey) {
  range.value = r;
  presetKey.value = null;
  persistRangePref();
  modelFilter.value = "";
  calOpen.value = false;
  loadStats();
}

// 时间区间下拉的当前值：主档直接映射；预设（近7天/近30天）保持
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
    // 下拉收起时就 84px 宽，前面再挂「自定义」会把日期挤掉，直接显示日期；
    // 选中态是否手选，看控件行的「重置」按钮即可
    opts.push({ value: "custom", label: rangeLabel.value });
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

// 撤回手选区间：回到今日，日历保持展开（在日历里选错日期想重来时用）
export function resetRange() {
  range.value = "today";
  presetKey.value = null;
  customRange.value = null;
  persistRangePref();
  loadStats();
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
