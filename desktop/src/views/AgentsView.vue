<script setup lang="ts">
import { computed, nextTick, onActivated, ref, shallowRef, watch } from "vue";
import { confirmBox, showToast } from "../stores/ui";
import { call, callWithProgress } from "../transport";
import { cfg } from "../stores/config";
import { canBind, type AgentAccount } from "../stores/officialAgent";
import { bounds, presets, rankAgentUsage, rankModels, summarize, timeline, tokenBreakdown, usageComparison, type LocalAgent } from "../stores/agentTimeline";
import { fmtActivity, fmtNum, fmtPct } from "../format";
import SelectBox from "../components/SelectBox.vue";
import CalendarHeat from "../components/CalendarHeat.vue";
import Icon from "../components/Icon.vue";

import AgentMark, { agentColor } from "../components/AgentMark.vue";
import AgentTrend from "../components/AgentTrend.vue";
import AgentInsights from "../components/AgentInsights.vue";
import AgentSources from "../components/AgentSources.vue";

const sources = shallowRef<LocalAgent[]>([]);
const manage = ref(false);
const visibility = ref<Record<string, string>>({});
const visibilityKey = (kind: string) => "o2a.agent.visible." + kind;
const visible = computed(() => sources.value.filter(a => {
  const mode = visibility.value[a.kind];
  return mode === "show" || (mode !== "hide" && (Object.keys(a.days).length > 0 || a.detected || a.stale));
}));
const sourceFilter = ref("");
const selectedAgent = computed(() => visible.value.find(a => a.kind === sourceFilter.value));
const agents = computed(() => selectedAgent.value ? [selectedAgent.value] : visible.value);
watch(visible, () => { if (!selectedAgent.value) sourceFilter.value = ""; }, { flush: "sync" });
function setVisibility(kind: string, mode: string) {
  visibility.value[kind] = mode;
  localStorage.setItem(visibilityKey(kind), mode);
  if (!models.value.some(m => m.value === filter.value)) filter.value = "";
}
const settingsButton = ref<HTMLButtonElement>();
let scrollBeforeManage = 0;
watch(manage, async open => {
  if (open) scrollBeforeManage = root.value?.parentElement?.scrollTop || 0;
  await nextTick();
  root.value?.parentElement?.scrollTo({ top: open ? 0 : scrollBeforeManage });
  const target = open ? root.value?.querySelector<HTMLButtonElement>(".done") : settingsButton.value;
  target?.focus({ preventScroll: true });
});
const loading = ref(false);
const error = ref("");
const updated = ref("");
const scanProgress = ref({ completed: 0, total: 0 });
const partial = ref(false);
let generation = 0;
type ScanProgress = { completed: number; total: number; row?: LocalAgent };
let lastRequestAt = 0;
const SNAPSHOT_TTL_MS = 20_000;
const PROGRESS_BATCH_MS = 65;
const LIST_LIMIT = 6;
const showMore = ref(false);
const warningsExpanded = ref(false);
const key = (kind: string) => "o2a.agent.account." + kind;
const bindings = ref<Record<string, string>>({});
const configured = computed<AgentAccount[]>(() => cfg.accounts || []);
const calendar = ref(false);
const filtersOpen = ref(false);
const quickPeriods = [{ id: "today", label: "今日" }, { id: "7d", label: "7 天" }, { id: "30d", label: "30 天" }];
const sourceOptions = computed(() => [
  { value: "", label: "全部 Agent" },
  ...visible.value.map(a => ({ value: a.kind, label: a.name })),
]);
function toggleFilters() {
  filtersOpen.value = !filtersOpen.value;
  if (filtersOpen.value) {
    calendar.value = false;
    toTop();
  }
}
function chooseSource(kind: string) {
  sourceFilter.value = kind;
  if (!models.value.some(m => m.value === filter.value)) filter.value = "";
}

const root = ref<HTMLElement>();
function toTop() { root.value?.parentElement?.scrollTo({top: 0}); }
watch(calendar, open => { if (open) { filtersOpen.value = false; toTop(); } });
const filter = ref("");
watch(filter, toTop);
const expanded = ref("");
const listHeading = ref<HTMLElement>();
const now = ref(new Date());
const custom = ref(bounds("today", now.value));
const stored = localStorage.getItem("o2a.agent.period");
const period = ref(presets.find(p => p.value === stored)?.value || "today");
const axis = computed(() => timeline(period.value === "custom" ? custom.value : bounds(period.value, now.value)));
const quickActive = computed(() => quickPeriods.some(item => item.id === period.value));
const options = computed(() => period.value === "custom"
  ? [...presets, {value: "custom", label: axis.value.start.slice(5) + " – " + axis.value.end.slice(5)}] : presets);
function choose(value: string) {
  toTop();
  period.value = value;
  calendar.value = false;
  comparisonOpen.value = cacheOpen.value = false;
  now.value = new Date();
  if (value !== "custom") localStorage.setItem("o2a.agent.period", value);
}
function selectDays(start: string, end: string) {
  custom.value = {start, end};
  choose("custom");
}
const draftRange = ref(bounds("today", now.value));
watch(calendar, open => {
  if (open) draftRange.value = { start: axis.value.start, end: axis.value.end };
});
const validRange = computed(() => draftRange.value.start && draftRange.value.start <= draftRange.value.end
  && draftRange.value.end <= bounds("today", new Date()).end);
const models = computed(() => {
  const names = new Set<string>();
  for (const a of agents.value) for (const day of Object.values(a.days))
    Object.keys(day).forEach(m => names.add(m));
  return [{value: "", label: "全部模型"}, ...[...names].sort().map(value => ({value, label: value}))];
});
const heat = computed(() => {
  const data: Record<string, number> = {};
  for (const a of agents.value) for (const [date, entries] of Object.entries(a.days))
    for (const [model, usage] of Object.entries(entries))
      if (!filter.value || filter.value === model)
        data[date] = (data[date] || 0) + usage.parts.reduce((x, y) => x + y, 0);
  return data;
});
const metric = ref(-1);
const comparison = computed(() => usageComparison(heat.value, axis.value));
const changeText = computed(() => {
  const delta = comparison.value.delta;
  if (delta === null) return "—";
  if (delta > 999) return ">99,900%";
  return (delta > 0 ? "+" : delta < 0 ? "−" : "") + shareText(Math.abs(delta));
});
const comparisonOpen = ref(false);
const cacheOpen = ref(false);
const insights = ref<InstanceType<typeof AgentInsights>>();
function toggleExplanation(cache: boolean) {
  cacheOpen.value = cache && !cacheOpen.value;
  comparisonOpen.value = !cache && !comparisonOpen.value;
}
const rows = computed(() => agents.value.map(a => {
  const accounts = configured.value.filter(acc => canBind(a.kind, acc));
  const bound = accounts.find(acc => acc.id === bindings.value[a.kind]);
  return { ...summarize(a, axis.value, filter.value, metric.value), accounts, bound };
}).sort((a, b) => b.tokens - a.tokens));
const trendTotal = computed(() => rows.value.reduce((n, row) => n + row.tokens, 0));
const breakdown = computed(() => tokenBreakdown(rows.value));
const total = computed(() => breakdown.value.parts.reduce((n, value) => n + value, 0));
const unknownSessions = computed(() => rows.value.some(row => row.unknownSessions));
const incomplete = computed(() => rows.value.filter(row => row.missing.some(Boolean)));
const missing = computed(() => breakdown.value.parts.map((n, i) => !n && incomplete.value.some(a => a.missing[i])));
const metrics = [
  { label: "输入", color: "var(--c-miss)" }, { label: "输出", color: "var(--c-out)" },
  { label: "缓存读", color: "var(--c-read)" }, { label: "缓存写", color: "var(--c-write)" },
];
const cacheHint = computed(() => "缓存读 ÷（输入 + 缓存读 + 缓存写），只统计缓存与输入字段完整的记录" +
  (breakdown.value.inputOnly ? "。豆包工作只提供输入，未计入该比例" : ""));
function shareText(ratio: number) {
  return ratio > 0 && ratio < 0.001 ? "<0.1%" : fmtPct(ratio);
}
const sessions = computed(() => rows.value.reduce((n, row) => n + row.sessions, 0));
const activeCount = computed(() => rows.value.filter(a => a.parts.some(n => n > 0)).length);
const warnings = computed(() => rows.value.filter(row => row.warning || row.stale));
const staleCount = computed(() => rows.value.filter(row => row.stale).length);
const sums = computed(() => axis.value.labels.map((_, i) => rows.value.reduce((n, r) => n + r.series[i], 0)));
const missingHours = computed(() => axis.value.hourly && metric.value >= 0 &&
  Math.abs(sums.value.reduce((n, v) => n + v, 0) - trendTotal.value) > 0.01);
const pinned = ref(-1);
const pinnedTotal = computed(() => pinned.value < 0 ? trendTotal.value : sums.value[pinned.value] ?? 0);
const eligible = computed(() => rows.value.filter(a => {
  if (pinned.value >= 0) return a.series[pinned.value] > 0;
  if (metric.value >= 0) return a.tokens > 0;
  return !filter.value || a.parts.some(n => n > 0);
}));
const byModel = ref(false);
const modelRows = computed(() => rankModels(rows.value, axis.value, pinned.value, filter.value, metric.value));
const searchOpen = ref(false);
const searchBox = ref<HTMLInputElement>();
const searchButton = ref<HTMLButtonElement>();
const query = ref("");
const keyword = computed(() => query.value.trim().toLowerCase());
const matches = (text: string) => !keyword.value || text.toLowerCase().includes(keyword.value);
// Ranking searches are local to the list. Shares always use the full filtered range.
const matchedAgents = computed(() => eligible.value.filter(a => matches(a.name) || matches(a.kind)));
const matchedModels = computed(() => modelRows.value.filter(m => matches(m.model) || m.sources.some(matches)));
const limit = computed(() => showMore.value ? Number.MAX_SAFE_INTEGER : LIST_LIMIT);
const displayRows = computed(() => rankAgentUsage(matchedAgents.value, pinned.value, pinnedTotal.value, limit.value).rows);
const listCount = computed(() => byModel.value ? matchedModels.value.length : matchedAgents.value.length);
const listLabel = computed(() => byModel.value ? "模型" : "Agent");
const hiddenCount = computed(() => Math.max(0, listCount.value - limit.value));
const hasFilters = computed(() => !!(selectedAgent.value || filter.value));
function toggleSearch(open: boolean) {
  searchOpen.value = open;
  if (!open) query.value = "";
  nextTick(() => (open ? searchBox.value : searchButton.value)?.focus({preventScroll: !open}));
}
watch(query, () => { showMore.value = false; expanded.value = ""; });
function escape(event: KeyboardEvent) {
  if (event.defaultPrevented || confirmBox.value) return;
  if (manage.value) manage.value = false;
  else if (calendar.value) calendar.value = false;
  else if (filtersOpen.value) filtersOpen.value = false;
  else if (searchOpen.value) toggleSearch(false);
  else if (expanded.value) expanded.value = "";
  else if (pinned.value >= 0) clearFocus();
  else if (comparisonOpen.value || cacheOpen.value) comparisonOpen.value = cacheOpen.value = false;
  else return;
  event.preventDefault();
}
function selectRanking(models: boolean) {
  searchOpen.value = false;
  query.value = "";
  byModel.value = models;
  expanded.value = "";
  showMore.value = false;
}
function focusModel(model: string) {
  filter.value = filter.value === model ? "" : model;
  selectRanking(false);
}
function focusAgent(kind: string) {
  chooseSource(kind);
  selectRanking(!!kind);
  toTop();
}
function clearFocus() { pinned.value = -1; }
watch(pinned, () => {
  expanded.value = "";
  showMore.value = false;
});
watch([() => axis.value.start, () => axis.value.end, filter, sourceFilter, visibility, metric], () => {
  clearFocus();
  expanded.value = "";
  showMore.value = false;
}, { flush: "sync", deep: true });
watch(missing, value => { if (value[metric.value]) metric.value = -1; });
function reset() {
  metric.value = -1;
  filtersOpen.value = false;
  filter.value = "";
  sourceFilter.value = "";
  selectRanking(false);
  choose("today");
  clearFocus();
}
function toggleList() {
  showMore.value = !showMore.value;
  if (!showMore.value) {
    if (!displayRows.value.some(row => row.kind === expanded.value)) expanded.value = "";
    nextTick(() => listHeading.value?.scrollIntoView({block:"nearest"}));
  }
}
async function toggle(kind: string, event: MouseEvent) {
  const button = event.currentTarget as HTMLElement;
  expanded.value = expanded.value === kind ? "" : kind;
  if (!expanded.value) return;
  await nextTick();
  button.parentElement?.scrollIntoView({ block: "nearest" });
}
function prefs(next: LocalAgent[], sync=false) {
  for (const a of next) {
    if (sync || !(a.kind in visibility.value)) visibility.value[a.kind] = localStorage.getItem(visibilityKey(a.kind)) || "auto";
    if (sync || !(a.kind in bindings.value)) bindings.value[a.kind] = localStorage.getItem(key(a.kind)) || "";
  }
}
const changing = ref(false);
async function collect(kind: string, action: "pause" | "resume" | "clear") {
  if (loading.value || changing.value) return;
  const source = sources.value.find(a => a.kind === kind);
  if (!source || (action === "clear" && !source.paused)) return;
  changing.value = true;
  try {
    const paused = action !== "resume";
    if (action === "clear") await call("clear_agent_index", { kind });
    else await call("set_agent_paused", { kind, paused });
    sources.value = sources.value.map(a => a.kind !== kind ? a : {
      ...a, paused, ...(action === "clear" ? {
        days: {}, detected: false, stale: false, warning: "",
        checkedAt: undefined, scannedAt: undefined, scanMs: undefined,
      } : {}),
    });
    if (!models.value.some(m => m.value === filter.value)) filter.value = "";
    showToast(source.name + ({ pause: " 已停止采集", resume: " 已恢复采集", clear: " 的本地索引已清除" })[action], "success");
  } catch {
    if (action === "clear") {
      showToast("清除未完成，可能仍有部分索引。请检查目录权限后重试。", "error", {
        label: "重试", fn: () => void collect(kind, "clear"),
      });
    } else showToast("来源设置失败，请检查索引目录权限后重试", "error");
    return;
  } finally {
    changing.value = false;
  }
  if (action === "resume") await refresh(true);
}

async function refresh(force = false) {
  if (changing.value || loading.value || (!force && updated.value && Date.now() - lastRequestAt < SNAPSHOT_TTL_MS)) return;
  const request = ++generation;
  const cold = !updated.value;
  const pending = new Map<string, LocalAgent>();
  let flush: ReturnType<typeof setTimeout> | undefined;
  scanProgress.value = { completed: 0, total: 0 };
  loading.value = true;
  error.value = "";
  if (cold) {
    sources.value = [];
    partial.value = true;
  }
  function publish() {
    if (flush !== undefined) clearTimeout(flush);
    flush = undefined;
    if (generation !== request || !loading.value || !cold) return;
    const next = [...pending.values()];
    prefs(next);
    sources.value = next;
  }
  try {
    const next = await callWithProgress<LocalAgent[], ScanProgress>("local_agent_usage", { force, includeRows: cold }, progress => {
      if (generation !== request || !loading.value) return;
      scanProgress.value = { completed: progress.completed, total: progress.total };
      // The first read shows settled sources immediately; refreshes retain the
      // prior complete snapshot until the final result. Coalesce row renders.
      if (cold && progress.row) {
        pending.set(progress.row.kind, progress.row);
        if (flush === undefined) flush = setTimeout(publish, PROGRESS_BATCH_MS);
      }
    });
    prefs(next, true);
    sources.value = next;
    partial.value = false;
    now.value = new Date();
    if (!models.value.some(m => m.value === filter.value)) filter.value = "";
    const checkedAt = Math.max(0, ...next.map(a => a.checkedAt || 0));
    updated.value = new Date(checkedAt ? checkedAt*1000 : Date.now()).toLocaleTimeString("zh-CN", { hour12: false });
    lastRequestAt = Date.now();
  } catch {
    if (cold && pending.size) publish();
    error.value = "读取本地用量失败，请检查索引目录权限后重试";
  } finally {
    if (flush !== undefined) clearTimeout(flush);
    loading.value = false;
  }
}
function bind(kind: string, event: Event) {
  const id = (event.target as HTMLSelectElement).value;
  if (id && !rows.value.find(a => a.kind === kind)?.accounts.some(a => a.id === id)) return;
  if (id) localStorage.setItem(key(kind), id);
  else localStorage.removeItem(key(kind));
  bindings.value[kind] = id;
}
onActivated(() => { void refresh(); });
</script>

<template>
  <section ref="root" class="agents" @keydown.esc="escape">
    <AgentSources v-if="manage" :sources="sources" :visibility="visibility" :disabled="loading || changing" @collect="collect" @change="setVisibility" @close="manage = false" />
    <template v-else>
    <div class="tools">
      <div class="periods" role="group" aria-label="常用时间范围">
        <button v-for="item in quickPeriods" :key="item.id" :aria-pressed="period === item.id && !calendar"
          @click="choose(item.id)">{{ item.label }}</button>
        <SelectBox class="period-select" :class="{ compact:quickActive, chosen:!quickActive }"
          :model-value="period" :options="options" size="sm" title="更多时间范围" @update:model-value="choose" />
      </div>
      <button class="date" :aria-label="calendar ? '收起日历' : '日历'" :title="calendar ? '收起日历' : '日历与自定日期'"
        :aria-expanded="calendar" @click="calendar = !calendar">
        <svg width="15" height="15" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4">
          <rect x="1.5" y="3" width="13" height="11.5" rx="2"/><path d="M2 6.5H14M5 1V5M11 1V5M5 10H7M9 10H11"/>
        </svg>
      </button>
      <button class="filters-toggle" :aria-expanded="filtersOpen" :class="{ active:hasFilters }" aria-label="筛选 Agent 和模型"
        @click="toggleFilters" title="筛选 Agent 和模型">
        <svg width="15" height="15" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round">
          <path d="M1.5 2.5h13l-5 6v4L6.5 14V8.5z"/>
        </svg><span>筛选</span>
      </button>
      <button class="settings" ref="settingsButton" :disabled="!updated" @click="manage = true" title="管理本机来源及官方额度">
        来源<span>与额度</span>
      </button>
      <button class="icon-btn" :disabled="loading" :class="{spinning:loading}" title="重新扫描本机来源" aria-label="重新扫描本机来源" @click="refresh(true)"><Icon name="refresh" :size="14"/></button>
    </div>
    <div v-show="filtersOpen" class="filters">
      <div class="filter-field">Agent
        <SelectBox class="agent-select" :model-value="sourceFilter" :options="sourceOptions" size="sm" @update:model-value="chooseSource"/>
      </div>
      <div class="filter-field">模型
        <SelectBox class="model-select" v-model="filter" :options="models" size="sm"/>
      </div>
      <button @click="filtersOpen = false">完成</button>
    </div>
    <div v-if="hasFilters && !filtersOpen" class="trail">
      <button v-if="selectedAgent" class="source-filter" @click="focusAgent('')" title="取消 Agent 筛选">
        <span>仅看 {{ selectedAgent.name }}</span><Icon name="x" :size="12"/>
      </button>
      <button v-if="filter" class="source-filter model-filter" @click="filter = ''" title="取消模型筛选">
        <span>{{ filter }}</span><Icon name="x" :size="12"/>
      </button>
    </div>
    <form v-if="calendar" class="range-editor" @submit.prevent="validRange && selectDays(draftRange.start, draftRange.end)">
      <input type="date" v-model="draftRange.start" aria-label="开始日期" min="1970-01-01" :max="bounds('today', now).end" required>
      <span>至</span>
      <input type="date" v-model="draftRange.end" aria-label="结束日期" :min="draftRange.start" :max="bounds('today', now).end" required>
      <button type="submit" :disabled="!validRange">应用</button>
      <small v-if="!validRange">请选择截至今天且起始不晚于结束的日期。</small>
    </form>
    <CalendarHeat v-if="calendar" service="" :local-tokens="heat" :show-cost="false"
      :sel-start="axis.start" :sel-end="axis.end" @quick="choose" @reset="choose('today')" @select="selectDays" />
    <p v-if="agents.some(a => a.paused)" class="warning">含已停止采集的来源，仅统计其保留的历史用量。</p>
    <p v-if="error" class="warning" role="status">{{ updated ? '刷新失败，保留上次用量 · ' : '' }}{{ error }}</p>
    <div v-if="loading || (partial && rows.length)" class="scan-state" :class="{warm:!partial}" role="status">
      <span>{{ partial ? (loading ? '正在读取 · 暂计用量' : '读取未完成 · 暂计用量') : '正在刷新 · 保留上次完整统计' }}</span>
      <span v-if="scanProgress.total">{{ scanProgress.completed }} / {{ scanProgress.total }} 来源</span>
      <div v-if="loading" class="scan-track"><i :style="{width:scanProgress.total ? scanProgress.completed/scanProgress.total*100+'%' : '8%'}"></i></div>
    </div>
    <div v-if="!updated && loading && !rows.length" class="waiting" aria-label="正在索引本地会话"><i v-for="i in 4" :key="i"></i></div>
    <div v-else-if="updated && !rows.length" class="empty start-empty">
      <Icon name="panel" :size="26"/>
      <b>暂无可显示的本机用量</b>
      <span>在来源管理中检查采集状态和显示设置。</span>
      <button @click="manage = true">管理来源</button>
    </div>
    <div v-if="rows.length" class="report">
      <div class="overview">
        <div class="summary">
          <div class="overview-context">
            <span class="overview-label">Token 总用量</span>
            <button class="comparison" :aria-expanded="comparisonOpen" @click="toggleExplanation(false)"
              :title="comparison.start + ' 至 ' + comparison.end + ' · 查看等长时段对比'">
              <span>{{ period === 'today' ? '较昨日' : '较上期' }}</span><b>{{ changeText }}</b>
              <Icon name="chevron-down" :size="10" :class="{turned:comparisonOpen}"/>
            </button>
            <span class="range-label" :class="{long:axis.start !== axis.end}" :title="axis.start + ' – ' + axis.end"><span class="year">{{ axis.start.slice(0,5) }}</span>{{ axis.start.slice(5) }}<template v-if="axis.start !== axis.end"> – <span class="year">{{ axis.end.slice(0,5) }}</span>{{ axis.end.slice(5) }}</template></span>
            <button v-if="period !== 'today' || hasFilters || metric !== -1" class="reset" title="重置到今日及全部来源、模型" aria-label="重置筛选" @click="reset">重置</button>
          </div>
          <div class="hero">
            <div class="total-usage"><strong :title="total.toLocaleString() + ' Token'">{{ fmtNum(total) }}</strong></div>
            <button class="count sessions" :disabled="!total" :title="sessions.toLocaleString() + ' 个会话 · 查看会话与费用'"
              @click="insights?.showSessions()">
              <b>{{ !sessions && unknownSessions ? '—' : sessions < 10000 ? sessions.toLocaleString() : fmtNum(sessions) }}</b><span>会话</span>
            </button>
            <button class="count active-count" :title="'共 ' + rows.length + ' 个来源，' + activeCount + ' 个有用量记录 · 筛选 Agent'"
              :aria-expanded="filtersOpen" @click="toggleFilters"><b>{{ activeCount }}</b><span>活跃 Agent</span></button>
            <button class="count read-ratio" :title="cacheHint" :aria-expanded="cacheOpen" @click="toggleExplanation(true)">
              <b><i v-if="breakdown.readRatio !== null" class="ratio-ring" :style="{'--ratio': (breakdown.readRatio * 100) + '%'}"></i>{{ breakdown.readRatio === null ? '—' : shareText(breakdown.readRatio) }}</b>
              <span>缓存读取率</span>
            </button>
          </div>
          <div v-if="cacheOpen" class="comparison-info">{{ cacheHint }}。</div>
          <div v-if="comparisonOpen" class="comparison-info">
            <div class="line"><span>上期 {{ comparison.start }}{{ comparison.days > 1 ? ' – ' + comparison.end : '' }}</span><b>{{ comparison.previous === null ? '未知' : comparison.previous.toLocaleString() }}</b></div>
            <div class="line"><span>日均用量 · 活跃 {{ comparison.active }} / {{ comparison.days }} 天</span><b>{{ Math.round(comparison.average).toLocaleString() }}</b></div>
            <div class="line"><span>本期单日峰值</span><b>{{ comparison.peak.toLocaleString() }}</b></div>
            <p>按相邻等长时段比较，日均含无记录日。今日只统计已记录的用量。</p>
            <button @click="selectDays(comparison.start, comparison.end)">查看上期 →</button>
          </div>
        </div>
        <div v-if="total" class="composition">
          <div class="parts trend-mode" role="group" aria-label="趋势与排行指标">
            <button :aria-pressed="metric === -1" @click="metric = -1" title="按总用量显示趋势和排行">全部</button>
            <div v-for="(item,i) in metrics" :key="item.label">
              <button :aria-pressed="metric === i" :disabled="missing[i]" @click="metric = metric === i ? -1 : i"
                :title="missing[i] ? '此来源未提供' : '按' + item.label + '查看趋势与排行'">
                <span>{{ item.label }}</span>
                <b v-if="missing[i]">—</b>
                <b v-else :title="breakdown.parts[i].toLocaleString() + ' Token · ' + shareText(breakdown.parts[i]/total)">{{ fmtNum(breakdown.parts[i]) }}</b>
              </button>
            </div>
          </div>
        </div>
        <p v-if="missingHours" class="warning">缺少小时分项，请刷新重建索引或选择多天查看每日趋势。</p>
        <AgentTrend v-else-if="total" v-model="pinned" :rows="rows" :axis="axis" :sums="sums"
          :metric="metric < 0 ? '' : metrics[metric].label"/>
        <div v-else class="empty">该时段暂无{{ filter ? '此模型的' : '' }}用量 <button @click="calendar = true">查看有记录的日期 →</button></div>
      </div>
      <div class="rankings">
      <div ref="listHeading" class="line heading">
        <div class="rank-switch" role="group" aria-label="排行维度">
          <button :aria-pressed="!byModel" @click="selectRanking(false)"><b>Agent <small class="list-count">{{ eligible.length }}</small></b></button>
          <button :aria-pressed="byModel" @click="selectRanking(true)"><b>模型 <small class="list-count">{{ modelRows.length }}</small></b></button>
        </div>
        <div class="heading-actions"><span class="scope" :title="pinned >= 0 ? axis.labels[pinned] + ' · Token 占比' : '所选日期 · Token 占比'">{{ pinned >= 0 ? axis.labels[pinned] : metric < 0 ? 'Token 占比' : metrics[metric].label + '占比' }}</span>
          <button v-if="searchOpen || (byModel ? modelRows.length : eligible.length) > LIST_LIMIT"
            ref="searchButton" class="search-toggle" :aria-expanded="searchOpen" aria-label="搜索排行" title="搜索排行"
            @click="toggleSearch(!searchOpen)"><Icon name="search" :size="14"/></button>
          <button v-if="listCount > LIST_LIMIT" class="list-toggle" @click="toggleList" :aria-expanded="showMore" :aria-label="(showMore ? '收起' : '展开全部') + listLabel">
            {{ showMore ? '收起' : '全部 ' + listCount }} <Icon name="chevron-down" :size="11" :class="{turned:showMore}"/>
          </button>
        </div>
      </div>
      <div v-if="searchOpen" class="rank-search">
        <Icon name="search" :size="13"/>
        <input ref="searchBox" v-model="query" type="search" :placeholder="byModel ? '搜索模型或来源' : '搜索 Agent'" aria-label="搜索排行内容" spellcheck="false">
        <span>{{ listCount }} 项</span>
        <button @click="toggleSearch(false)">取消</button>
      </div>
      <div v-if="!listCount" class="empty">
        <template v-if="keyword">没有匹配的{{ listLabel }} <button @click="query = ''">清除搜索</button></template>
        <template v-else>此时段暂无{{ metric < 0 ? '' : metrics[metric].label }}用量
          <button v-if="pinned >= 0" @click="clearFocus">取消固定</button>
          <button v-else-if="metric >= 0" @click="metric = -1">查看总量</button>
        </template>
      </div>
      <template v-else-if="byModel">
        <button v-for="(m,index) in matchedModels.slice(0,limit)" :key="m.model" class="agent-row model-rank"
          :title="filter ? '取消模型筛选' : '查看 ' + m.model + ' 的 Agent 分布'" @click="focusModel(m.model)">
          <span class="rank-number">{{ index + 1 }}</span>
          <div class="identity">
            <b :title="m.model">{{ m.model }}</b>
            <div :title="m.sources.join('、')">{{ m.sources.length }} 个 Agent · {{ m.sources.join('、') }}</div>
          </div>
          <div class="amount">
            <b :title="m.amount.toLocaleString()">{{ fmtNum(m.amount) }}</b>
            <div class="share-line"><span class="share-track" aria-hidden="true"><i :style="{width:m.amount / pinnedTotal * 100 + '%'}"></i></span><span>{{ shareText(m.amount / pinnedTotal) }}</span></div>
          </div>
          <Icon class="model-arrow" :name="filter ? 'x' : 'chevron-down'" :size="12"/>
        </button>
      </template>
      <template v-else>
      <article v-for="a in displayRows" :key="a.kind" :style="{ '--agent': agentColor(a.kind) }" :class="{open:expanded === a.kind}">
        <button class="agent-row" :aria-expanded="expanded === a.kind" @click="toggle(a.kind, $event)">
          <AgentMark :kind="a.kind" :name="a.name" />
          <div class="identity">
            <b :title="a.name">{{ a.name }} <em v-if="a.stale" class="stale">{{ a.scannedAt ? '过期' : '未读取' }}</em></b>
            <div :title="(a.bound?.name || '') + ' · 所选日期会话数（非单个柱形时段）'">{{ a.bound ? (a.bound.name || a.bound.id) + ' · ' : '' }}{{ a.unknownSessions && !a.sessions ? '未知' : a.sessions }} 会话 · {{ a.last ? fmtActivity(a.last) : '暂无活动' }}</div>
          </div>
          <div class="amount">
            <b :title="a.amount.toLocaleString()">{{ fmtNum(a.amount) }}</b>
            <div class="share-line"><span class="share-track" aria-hidden="true"><i :style="{width: a.share + '%'}"></i></span><span>{{ shareText(a.share / 100) }}</span></div>
          </div>
          <Icon class="row-arrow" name="chevron-down" :size="12"/>
        </button>
        <div v-if="expanded === a.kind" class="detail">
          <div class="line detail-title"><span>所选日期{{ metric < 0 ? '合计' : metrics[metric].label }} <b>{{ a.tokens.toLocaleString() }}</b> Token</span>
            <button class="focus-source" @click="focusAgent(selectedAgent ? '' : a.kind)">{{ selectedAgent ? '全部 Agent' : '仅看此 Agent' }}</button>
          </div>
          <div class="parts">
            <div v-for="(metric,i) in metrics" :key="metric.label">
              <span><i :style="{background:metric.color}"></i>{{ metric.label }}</span><b v-if="a.missing[i] && !a.parts[i]" title="未提供">—</b><b v-else :title="a.parts[i].toLocaleString()">{{ fmtNum(a.parts[i]) }}</b>
            </div>
          </div>
          <small v-if="a.paused || a.stale || a.scannedAt" class="index-info">
            {{ a.paused ? '已停止采集 · ' : a.stale ? '数据过期 · ' : '' }}最近读取 {{ fmtActivity(a.scannedAt || 0, '未知') }}
          </small>
          <div class="models">
            <button v-for="[model,count] in a.models" :key="model" class="line model"
              :title="filter ? '取消模型筛选' : '按此模型筛选整页'" @click="filter = filter ? '' : model">
              <span>{{ model }} {{ filter ? '×' : '' }}</span><b>{{ count.toLocaleString() }}</b>
            </button>
          </div>
          <label v-if="a.accounts.length" class="line">官方账号 · 仅作标注
            <select :value="a.bound?.id || ''" @change="bind(a.kind, $event)">
              <option value="">不绑定</option>
              <option v-for="acc in a.accounts" :key="acc.id" :value="acc.id">{{ acc.name || acc.id }}</option>
            </select>
          </label>
        </div>
      </article>
      </template>
      <button v-if="listCount > LIST_LIMIT" class="more-agents" @click="toggleList">
        {{ showMore ? '收起' + listLabel + '列表' : '查看剩余 ' + hiddenCount + ' 个 ' + listLabel }} <Icon name="chevron-down" :size="12" :class="{turned:showMore}"/>
      </button>
      </div>
      <AgentInsights v-if="total" ref="insights" :sources="agents" :start="axis.start" :end="axis.end" :model="filter" :partial="partial"/>
    </div>
    <template v-if="rows.length">
      <p v-if="incomplete.length || unknownSessions" class="warning">
        {{ incomplete.length ? incomplete.length + ' 个来源缺少部分 Token 字段。' : '' }}{{ unknownSessions ? '部分用量无法归属到会话。' : '' }}仅汇总已知数据。
      </p>
      <div v-if="warnings.length" class="data-notes">
        <button class="line warning-toggle" :aria-expanded="warningsExpanded" @click="warningsExpanded = !warningsExpanded">
          <span>{{ staleCount ? staleCount + ' 个来源读取异常' : '数据口径与读取状态' }} · {{ warnings.length }} 项</span>
          <Icon name="chevron-down" :size="12" :class="{turned:warningsExpanded}"/>
        </button>
        <template v-if="warningsExpanded"><p v-for="a in warnings" :key="a.kind" class="warning">{{ a.name }} · {{ a.stale ? (a.scannedAt ? '使用上次可用记录。' : '暂无可信用量。') : '' }}{{ a.warning }}</p></template>
      </div>
      <div class="line usage-foot"><span>本地会话 · 含缓存读写</span><span>{{ partial ? '暂计 · 未完成' : loading ? '正在扫描…' : staleCount ? updated + ' 检查 · 来源异常' : updated + ' 更新' }}</span></div>
    </template>
    </template>
  </section>
</template>

<style scoped>
.agents {
  --toolbar:44px;
  color:var(--txt-2); font-size:11px; font-variant-numeric:tabular-nums;
  --surface:color-mix(in srgb,var(--ink-1) 93%,var(--acc));
}
.line,.tools,.heading-actions,.periods,.trail,.rank-search,.source-filter,.overview-context,.comparison {
  display:flex; align-items:center; gap:6px;
}
.line { justify-content:space-between; }
button { color:inherit; cursor:pointer; font-size:inherit; }
button:hover,.active,.reset,.empty button,.filters button { color:var(--acc); }
button:focus-visible { outline:2px solid var(--acc); outline-offset:1px; }
.tools {
  position:sticky; top:-12px; z-index:8; background:var(--ink-0); margin:-12px 0 0;
  padding:7px 0; font-size:var(--fs-body); gap:4px; min-height:var(--toolbar);
}
.tools > button,.periods > button,.search-toggle,.list-toggle {
  display:inline-flex; align-items:center; justify-content:center; height:29px;
  padding:0 7px; border-radius:7px; white-space:nowrap; flex:none; font-weight:550;
}
.tools > button:not(:disabled):hover,.search-toggle:hover,.search-toggle[aria-expanded=true],
.tools > button[aria-expanded=true],.tools > .active,.list-toggle:hover { background:var(--acc-2); color:var(--acc); }
.periods { background:var(--ink-3); border-radius:9px; gap:1px; padding:3px; min-width:0; }
.periods > button { min-width:41px; height:24px; border-radius:6px; }
.periods button[aria-pressed=true],.period-select.chosen :deep(.sb-btn) {
  background:var(--ink-1); box-shadow:var(--sh-soft); color:var(--acc); font-weight:650;
}
.period-select { min-width:0; max-width:76px; }
.period-select :deep(.sb-btn) {
  padding:0 4px; border:none; gap:2px; height:24px; min-height:0; color:var(--txt-2); background:none; border-radius:6px;
}
.period-select.compact :deep(.sb-label) { position:absolute; width:1px; height:1px; overflow:hidden; clip-path:inset(50%); }
.period-select :deep(.sb-menu) { min-width:124px; max-width:calc(100vw - 36px); }
.period-select.compact :deep(.sb-btn) { justify-content:center; width:24px; }
.tools .date { min-width:28px; padding:0; }
.filters-toggle { margin-left:auto; gap:4px; }
.tools .settings { background:var(--acc-2); color:var(--acc); font-weight:600; }
.tools .icon-btn { width:27px; padding:0; }
.filters { display:grid; grid-template-columns:minmax(0,1fr) minmax(0,1.25fr) auto; align-items:end; gap:7px; padding:0 1px 10px; }
.filter-field { color:var(--txt-3); min-width:0; }
.filter-field > div { margin-top:4px; }
.filters > button { padding:7px 3px; font-weight:600; }
.trail { margin-bottom:7px; }
.source-filter,.focus-source { max-width:100%; min-width:0; border-radius:6px; background:var(--acc-2); color:var(--acc); padding:5px 8px; font-weight:600; }
.source-filter span { white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
.source-filter svg { flex:none; }
.range-editor { display:grid; align-items:center; grid-template-columns:minmax(0,1fr) auto minmax(0,1fr) auto; gap:5px; margin:2px 0; }
.range-editor input,.rank-search { background:var(--ink-1); color:var(--txt); border:1px solid var(--line-2); border-radius:7px; width:100%; min-width:0; padding:6px; font-size:11px; }
.range-editor small { grid-column:1/-1; color:var(--err); }
.range-editor button { padding:6px; border-radius:6px; color:var(--acc); background:var(--acc-2); }
.agents :deep(.cal-cell) { font-size:10px; color:var(--txt); width:21px; height:21px; }
.agents :deep(.cal-grid),.agents :deep(.cal-dow) { grid-template-columns:repeat(7,21px); }
.agents :deep(.cal-top),.agents :deep(.cal-body) { grid-template-columns:74px 1fr 84px; gap:4px; }

.overview {
  min-width:0; padding:9px 12px 7px; border:1px solid var(--line); border-radius:13px;
  background:linear-gradient(146deg,var(--surface),var(--ink-1) 42%);
}
strong,b { color:var(--txt); }
.overview-context { min-height:16px; color:var(--txt-3); gap:8px; }
.overview-label { flex:none; font-weight:650; color:var(--txt-2); font-size:var(--fs-body); }
.range-label { margin-left:auto; white-space:nowrap; overflow:hidden; text-overflow:ellipsis; font-size:var(--fs-label); }
.reset { flex:none; font-size:11px; padding-left:7px; border-left:1px solid var(--line-2); }
.hero { display:grid; grid-template-columns:minmax(0,1.65fr) minmax(0,.76fr) minmax(0,1fr) minmax(0,1.24fr); align-items:center; margin:6px 0 4px; }
.total-usage strong { font-size:clamp(23px,7.65vw,36px); font-weight:720; letter-spacing:-1.15px; line-height:1.12; }
.count { text-align:right; white-space:nowrap; min-width:0; border-radius:6px; }
.count:hover:not(:disabled) b,.count:hover:not(:disabled) span { color:var(--acc); }
.count:disabled { opacity:1; cursor:default; }
.ratio-ring { display:inline-block; width:13px; height:13px; margin-right:5px; vertical-align:-.5px;
  background:conic-gradient(var(--c-hit) var(--ratio),var(--line) 0); border-radius:50%;
  -webkit-mask:radial-gradient(farthest-side,transparent 56%,#000 60%); mask:radial-gradient(farthest-side,transparent 56%,#000 60%); }
.count b { display:block; font-size:17px; font-weight:650; line-height:1.12; }
.count span { display:block; color:var(--txt-3); margin-top:3px; font-size:10.5px; }
.comparison { padding:2px 5px; gap:3px; color:var(--acc); background:var(--acc-2); font-size:10.5px; line-height:1.25; border-radius:5px; white-space:nowrap; }
.comparison:hover { box-shadow:inset 0 0 0 1px var(--acc); }
.comparison b { font-weight:650; color:var(--acc); }

.comparison-info { margin:3px 0 8px; padding:8px 10px; border-radius:8px; background:var(--ink-0); line-height:1.7; }
.comparison-info p { margin:4px 0; color:var(--txt-3); }
.comparison-info button { color:var(--acc); font-weight:600; }
.composition { margin:6px 0; }
.composition .parts { grid-template-columns:auto repeat(4,minmax(0,1fr)); padding:3px; gap:2px; background:var(--ink-0); border-radius:8px; }
.trend-mode button { width:100%; min-width:0; border-radius:6px; padding:3px; }
.trend-mode button:hover { background:var(--hover-strong); }
.trend-mode button[aria-pressed=true] { background:var(--ink-1); box-shadow:var(--sh-soft); color:var(--acc); }
.trend-mode button[aria-pressed=true] b,.trend-mode button[aria-pressed=true] span { color:var(--acc); }
.trend-mode > button:first-child { font-weight:600; padding:2px 6px; }
.composition .parts span { justify-content:center; font-size:10.5px; }
.composition .parts b { padding-top:1px; font-size:13px; line-height:1.15; font-weight:620; white-space:nowrap; }
.rankings { min-width:0; }
.heading { margin:3px 0 0; scroll-margin-top:var(--toolbar); min-height:32px; gap:4px; border-bottom:1px solid var(--line); }
.rank-switch { display:flex; gap:12px; flex:none; }
.rank-switch button { position:relative; padding:8px 1px; color:var(--txt-3); }
.rank-switch button[aria-pressed=true] { color:var(--txt); }
.rank-switch button[aria-pressed=true]::after {
  content:""; position:absolute; bottom:-1px; left:0; right:0; height:2px; border-radius:2px; background:var(--acc);
}
.rank-switch b { color:inherit; font-size:var(--fs-title); font-weight:600; white-space:nowrap; display:flex; align-items:center; gap:4px; }
.list-count { font-size:10px; padding:1px 4px; border-radius:5px; color:var(--txt-3); background:var(--ink-3); }
[aria-pressed=true] .list-count { background:var(--acc-2); color:var(--acc); }
.heading-actions { justify-content:flex-end; gap:4px; min-width:0; }
.scope { white-space:nowrap; min-width:0; overflow:hidden; text-overflow:ellipsis; color:var(--txt-3); font-size:10.5px; }
.list-toggle,.search-toggle { height:25px; gap:3px; padding:0 5px; color:var(--acc); }
.search-toggle { color:var(--txt-2); width:25px; }
.rank-search { padding:2px 8px; margin:5px 0; gap:8px; }
.rank-search:focus-within { border-color:var(--acc); }
.rank-search input { min-width:0; flex:1; border:none; padding:6px 0; outline:none; color:var(--txt); background:none; }
.rank-search span { color:var(--txt-3); }
.rank-search button { padding:5px 2px; color:var(--acc); }
article,.model-rank { border-bottom:1px solid var(--line); }
.agent-row {
  display:grid; grid-template-columns:30px minmax(0,1fr) minmax(86px,28%) 12px; align-items:center; gap:9px;
  width:100%; text-align:left; min-height:39px; padding:3px 2px 3px 0; line-height:1.25; --mark-size:30px;
}
.model-rank { --agent:var(--acc); }
.rank-number { text-align:center; color:var(--txt-3); font-size:12px; }
.model-arrow { transform:rotate(-90deg); color:var(--txt-3); }
.agent-row:hover,.open { background:color-mix(in srgb,var(--agent) 7%,transparent); color:var(--txt-2); }
.row-arrow { color:var(--txt-3); transition:transform .15s; }
.open .row-arrow,.turned { transform:rotate(180deg); }
.identity { min-width:0; }
.identity div,.identity b { display:block; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
.identity b { font-size:13px; font-weight:610; }
.identity div { color:var(--txt-3); font-size:10.5px; margin-top:2px; }
.amount { text-align:right; min-width:0; }
.amount b { font-size:14px; font-weight:650; display:block; white-space:nowrap; }
.share-line { display:grid; grid-template-columns:minmax(0,1fr) auto; align-items:center; gap:6px; color:var(--txt-3); font-size:10.5px; margin-top:1px; }
.share-line > span:last-child { min-width:34px; text-align:right; white-space:nowrap; }
.share-track { display:block; height:4px; border-radius:3px; background:var(--line); overflow:hidden; }
.share-track i { display:block; height:100%; background:var(--agent); border-radius:3px; }
.stale { color:var(--warn); font-size:10px; font-style:normal; font-weight:500; }
.detail { margin:0 9px 5px 40px; padding:4px 0 8px; }
.detail-title { gap:6px; font-size:11px; color:var(--txt-2); flex-wrap:wrap; }
.detail-title b { font-weight:650; }
.parts { display:grid; grid-template-columns:repeat(4,minmax(0,1fr)); gap:6px; padding:7px 0; line-height:1.35; }
.parts span { display:flex; align-items:center; gap:3px; color:var(--txt-3); white-space:nowrap; font-size:10px; }
.parts i { flex:none; width:6px; height:6px; border-radius:2px; }
.parts b { display:block; font-size:12px; padding-top:4px; }
.index-info { display:block; color:var(--txt-3); margin-bottom:5px; }
.models { max-height:22vh; overflow:auto; }
.model { width:100%; padding:6px 0; border-top:1px solid var(--line); text-align:left; }
.model span { overflow-wrap:anywhere; min-width:0; }
.model b { flex:none; font-size:10px; }
label { padding-top:8px; }
select { appearance:auto; max-width:58%; min-width:90px; padding:4px; border-radius:5px; background:var(--ink-2); color:var(--txt); border:1px solid var(--line-2); }
.more-agents { display:flex; align-items:center; justify-content:center; gap:5px; width:100%; padding:4px 5px; border-top:1px solid var(--line); color:var(--acc); font-weight:600; }
.more-agents:hover { background:var(--acc-2); }
.scan-state { display:flex; flex-wrap:wrap; gap:4px 8px; justify-content:space-between; color:var(--txt-2); padding-top:7px; font-size:var(--fs-fine); }
.scan-state.warm { position:sticky; z-index:7; top:calc(var(--toolbar) - 12px); height:0; padding:0; pointer-events:none; }
.scan-state.warm span { position:absolute; clip-path:inset(50%); }
.scan-track { width:100%; height:3px; border-radius:3px; overflow:hidden; background:var(--line); }
.scan-track i { display:block; height:100%; min-width:3px; background:var(--acc); border-radius:3px; transition:width .15s ease; }
.data-notes { margin:4px 0; }
.warning-toggle { width:100%; padding:5px 0; color:var(--warn); text-align:left; }
.usage-foot { border-top:1px solid var(--line); padding:7px 0; font-size:var(--fs-fine); color:var(--txt-3); }
.warning { color:var(--warn); margin:6px 0; line-height:1.55; }
.empty,.waiting { padding:17px 0; text-align:center; }
.waiting i { display:block; height:42px; margin:10px 0; border-radius:7px; background:var(--line); animation:pulse 1s ease-in-out infinite alternate; }
@keyframes pulse { to { opacity:.32; } }

.start-empty { display:grid; justify-items:center; gap:9px; padding:14vh 0; }
.start-empty b { font-size:var(--fs-title); }
.start-empty button { padding:6px 12px; background:var(--acc-2); border-radius:7px; }
@media (min-width:670px) {
  .tools { gap:8px; padding:10px 0 12px; }
  .periods > button { min-width:59px; }
  .report { display:grid; grid-template-columns:minmax(0,1fr) minmax(0,1fr); gap:13px 20px; align-items:start; margin-bottom:10px; }
  .overview { grid-column:1/-1; display:grid; grid-template-columns:minmax(0,1fr) minmax(0,1.06fr); grid-template-rows:auto auto;
    padding:16px; column-gap:20px; align-items:center; }
  .overview .chart,.overview > .empty,.overview > .warning { grid-column:2; grid-row:1/3; }
  .hero { margin:14px 0 8px; }
  .composition { margin:8px 0 0; }
  .overview .parts button { padding-block:7px; }
  .count b { font-size:16px; }
  .rankings:only-child { grid-column:1/-1; }
  .heading { margin-top:0; }
  .agent-row { min-height:51px; }
  .detail { margin-left:8px; }
  .total-usage strong { font-size:clamp(25px,4vw,34px); }
  .tools .settings { padding-inline:11px; }
}
@media (max-width:410px), (min-width:670px) and (max-width:800px) {
  .range-label.long .year { display:none; }
  .ratio-ring { display:none; }
}
@media (max-width:410px) {
  .tools .settings span { display:none; }
  .tools { gap:3px; }
  .periods > button { min-width:34px; padding-inline:5px; }
  .filters-toggle span { display:none; }
  .overview { padding-inline:9px; }
  .composition .parts b { font-size:12px; }
  .trend-mode button { padding-inline:1px; }
  .count b { font-size:15px; }
  .count span,.composition .parts span { font-size:10px; }
  .detail { margin-left:8px; }
  .agent-row { grid-template-columns:28px minmax(0,1fr) 81px 10px; gap:6px; --mark-size:28px; }
  .period-select.chosen { max-width:60px; }
  .list-toggle { padding-inline:2px; }
  .range-editor input { font-size:10px; padding-inline:2px; }
}
@media (max-width:350px) {
  .tools > button { padding-inline:4px; }
  .periods > button { min-width:30px; padding-inline:4px; font-size:11px; }
  .period-select.chosen { max-width:53px; }
  .rank-switch { gap:7px; }
  .heading-actions { gap:1px; }
  .composition .parts b,.parts b { font-size:11px; }
  .total-usage strong { font-size:22px; }
  .count span { font-size:9.5px; }
  .range-label { font-size:10px; }
  .comparison span { display:none; }
  .identity b { font-size:12px; }
  .agent-row { grid-template-columns:26px minmax(0,1fr) 73px 10px; gap:5px; }
}
@media (prefers-reduced-motion:reduce) { .agents * { animation:none !important; transition:none !important; } }
</style>
