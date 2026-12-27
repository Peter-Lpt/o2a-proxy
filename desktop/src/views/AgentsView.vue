<script setup lang="ts">
import { computed, nextTick, onActivated, ref, shallowRef, watch } from "vue";
import { callWithProgress } from "../transport";
import { cfg } from "../stores/config";
import { canBind, type AgentAccount } from "../stores/officialAgent";
import { agentChartMax, bounds, groupAgentSeries, presets, rankAgentUsage, summarize, timeline, type LocalAgent } from "../stores/agentTimeline";
import { fmtActivity, fmtNum } from "../format";
import SelectBox from "../components/SelectBox.vue";
import CalendarHeat from "../components/CalendarHeat.vue";
import Icon from "../components/Icon.vue";

import AgentMark, { agentColor } from "../components/AgentMark.vue";
import AgentSources from "../components/AgentSources.vue";

const sources = shallowRef<LocalAgent[]>([]);
const manage = ref(false);
const visibility = ref<Record<string, string>>({});
const visibilityKey = (kind: string) => "o2a.agent.visible." + kind;
const agents = computed(() => sources.value.filter(a => {
  const mode = visibility.value[a.kind];
  return mode === "show" || (mode !== "hide" && (Object.keys(a.days).length > 0 || a.detected || a.stale));
}));
function setVisibility(kind: string, mode: string) {
  visibility.value[kind] = mode;
  localStorage.setItem(visibilityKey(kind), mode);
  if (!models.value.some(m => m.value === filter.value)) filter.value = "";
}
watch(manage, toTop);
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
const root = ref<HTMLElement>();
function toTop() { root.value?.parentElement?.scrollTo({top: 0}); }
watch(calendar, open => { if (open) toTop(); });
const filter = ref("");
watch(filter, toTop);
const expanded = ref("");
const listHeading = ref<HTMLElement>();
const now = ref(new Date());
const custom = ref(bounds("today", now.value));
const stored = localStorage.getItem("o2a.agent.period");
const period = ref(presets.find(p => p.value === stored)?.value || "today");
const axis = computed(() => timeline(period.value === "custom" ? custom.value : bounds(period.value, now.value)));
const options = computed(() => period.value === "custom"
  ? [...presets, {value: "custom", label: axis.value.start.slice(5) + " – " + axis.value.end.slice(5)}] : presets);
function choose(value: string) {
  toTop();
  period.value = value;
  calendar.value = false;
  now.value = new Date();
  if (value !== "custom") localStorage.setItem("o2a.agent.period", value);
}
function selectDays(start: string, end: string) {
  custom.value = {start, end};
  choose("custom");
}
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
const rows = computed(() => agents.value.map(a => {
  const accounts = configured.value.filter(acc => canBind(a.kind, acc));
  const bound = accounts.find(acc => acc.id === bindings.value[a.kind]);
  return { ...summarize(a, axis.value, filter.value), accounts, bound };
}).sort((a, b) => b.tokens - a.tokens));
const total = computed(() => rows.value.reduce((n, row) => n + row.tokens, 0));
const sessions = computed(() => rows.value.reduce((n, row) => n + row.sessions, 0));
const activeCount = computed(() => rows.value.filter(a => a.tokens > 0).length);
const warnings = computed(() => rows.value.filter(row => row.warning || row.stale));
const staleCount = computed(() => rows.value.filter(row => row.stale).length);
const sums = computed(() => axis.value.labels.map((_, i) => rows.value.reduce((n, r) => n + r.series[i], 0)));
const chartRows = computed(() => groupAgentSeries(rows.value).map(a => ({
  ...a, color: a.grouped ? "var(--txt-3)" : agentColor(a.kind),
})));
const peak = computed(() => Math.max(1, ...sums.value));
const cursor = ref(-1);
const pinned = ref(-1);
// A preview only changes the chart readout. The ranked ledger changes
// only on explicit pinning, so moving across bars cannot reorder click targets.
const chartFocus = computed(() => pinned.value >= 0 ? pinned.value : cursor.value);
const chartValue = computed(() => chartFocus.value < 0 ? total.value : sums.value[chartFocus.value] ?? 0);
const pinnedTotal = computed(() => pinned.value < 0 ? total.value : sums.value[pinned.value] ?? 0);
const chartMax = computed(() => agentChartMax(peak.value));
const chartTicks = computed(() => [chartMax.value, chartMax.value / 2, 0]);
const eligible = computed(() => rows.value.filter(a => !filter.value || a.tokens > 0));
const list = computed(() => rankAgentUsage(eligible.value, pinned.value, pinnedTotal.value,
  showMore.value ? Number.MAX_SAFE_INTEGER : LIST_LIMIT));
const displayRows = computed(() => list.value.rows);
const hiddenCount = computed(() => list.value.count - displayRows.value.length);
function move(event: KeyboardEvent, step: number) {
  const button = event.currentTarget as HTMLElement;
  const next = step > 0 ? button.nextElementSibling : button.previousElementSibling;
  if (next instanceof HTMLElement) {
    pinned.value = -1;
    next.focus();
  }
}
const ticks = computed(() => {
  const labels = axis.value.labels;
  const n = labels.length <= 7 ? labels.length : 5;
  return Array.from({length:n}, (_,i) => {
    const index = Math.round(i * (labels.length - 1) / (n - 1));
    const label = labels[index];
    const text = axis.value.hourly ? label : (i === n - 1 ? axis.value.end : label).slice(5,10);
    return {text, left: Math.max(5, Math.min(95, (index + .5) / labels.length * 100))};
  });
});
function clearFocus() { cursor.value = pinned.value = -1; }
watch([() => axis.value.start, () => axis.value.end, filter], clearFocus, { flush: "sync" });
function reset() {
  filter.value = "";
  showMore.value = false;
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
async function refresh(force = false) {
  if (loading.value || (!force && updated.value && Date.now() - lastRequestAt < SNAPSHOT_TTL_MS)) return;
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
  } catch (e) {
    if (cold && pending.size) publish();
    error.value = String(e);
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
  <section ref="root" class="agents" @keydown.esc="manage = false; calendar = false; clearFocus()">
    <AgentSources v-if="manage" :sources="sources" :visibility="visibility" @change="setVisibility" @close="manage = false" />
    <template v-else>
    <div class="tools">
      <SelectBox class="period-select" :model-value="period" :options="options" size="sm" title="时间范围" @update:model-value="choose" />
      <button class="date" :aria-label="calendar ? '收起日历' : '日历'" :class="{active:calendar}" :aria-expanded="calendar" @click="calendar = !calendar">
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4">
          <rect x="1.5" y="3" width="13" height="11.5" rx="2"/><path d="M2 6.5H14M5 1V5M11 1V5M5 10H7M9 10H11"/>
        </svg><span>{{ calendar ? '收起' : '日历' }}</span>
      </button>
      <SelectBox class="model-select" v-model="filter" :options="models" size="sm" title="按模型筛选本地用量" />
      <button v-if="period !== 'today' || filter" class="reset" title="重置到今日及全部模型" aria-label="重置筛选" @click="reset"><Icon name="x" :size="13"/></button>
      <button class="settings" :disabled="!updated" @click="manage = true" title="管理本机来源及官方额度">来源与额度</button>
      <button class="icon-btn" :disabled="loading" :class="{spinning:loading}" title="重新扫描本机来源" aria-label="重新扫描本机来源" @click="refresh(true)"><Icon name="refresh" :size="14"/></button>
    </div>
    <CalendarHeat v-if="calendar" service="" :local-tokens="heat" :show-cost="false"
      :sel-start="axis.start" :sel-end="axis.end" @quick="choose" @reset="choose('today')" @select="selectDays" />
    <p v-if="error" class="warning" role="status">{{ updated ? '刷新失败，保留上次用量 · ' : '' }}{{ error }}</p>
    <div v-if="loading || (partial && rows.length)" class="scan-state" role="status">
      <span>{{ partial ? (loading ? '正在读取 · 暂计用量' : '读取未完成 · 暂计用量') : '正在刷新 · 保留上次完整统计' }}</span>
      <span v-if="scanProgress.total">{{ scanProgress.completed }} / {{ scanProgress.total }} 来源</span>
      <div v-if="loading" class="scan-track"><i :style="{width:scanProgress.total ? scanProgress.completed/scanProgress.total*100+'%' : '8%'}"></i></div>
    </div>
    <div v-if="!updated && loading && !rows.length" class="waiting" aria-label="正在索引本地会话"><i v-for="i in 4" :key="i"></i></div>
    <p v-else-if="updated && !rows.length">暂无可显示的用量。可在「来源与额度」查看扫描状态或选择常显来源。</p>
    <template v-if="rows.length">
      <div class="overview">
        <div class="overview-context">
          <span class="overview-label">Token 总用量</span>
          <span class="range-label" :title="axis.start + ' – ' + axis.end">{{ axis.start }}{{ axis.start !== axis.end ? ' – ' + axis.end : '' }}</span>
        </div>
        <div class="hero">
          <div class="total-usage">
            <strong :title="total.toLocaleString()">{{ fmtNum(total) }}</strong><span class="unit">Token</span>
          </div>
          <div class="count" :title="sessions.toLocaleString() + ' 个会话'"><b>{{ sessions < 10000 ? sessions.toLocaleString() : fmtNum(sessions) }}</b><span>会话</span></div>
          <div class="count active-count" title="所选日期有 Token 记录的 Agent 数 / 已显示的来源数，并非运行中的进程"><b>{{ activeCount }}<small> / {{ rows.length }}</small></b><span>有用量 Agent</span></div>
        </div>
        <div v-if="total" class="chart">
          <div class="line readout">
            <div class="chart-title" :title="activeCount > 6 ? '前五来源单独着色，其余合并' : '用量趋势'">
              <b>{{ axis.hourly ? '小时趋势' : axis.step === 1 ? '每日趋势' : '每 ' + axis.step + ' 天' }}</b>
              <span v-if="activeCount > 6" class="group-note" title="图表前五来源单独颜色，其余 Agent 合并显示；列表仍按真实数量统计">前5+其他</span>
            </div>
            <div class="chart-value" aria-live="off">
              <span :title="chartFocus >= 0 ? axis.labels[chartFocus] : '峰值'">{{ chartFocus >= 0 ? axis.labels[chartFocus] : '峰值' }}</span>
              <b>{{ fmtNum(chartFocus >= 0 ? chartValue : peak) }}</b>
            </div>
            <button v-if="pinned >= 0" class="pin-label" @click="clearFocus" title="取消时段筛选">已固定 <Icon name="x" :size="11"/></button>
            <span v-else class="chart-hint" title="点击柱形查看该时段的 Agent 排行">点击固定</span>
          </div>
          <div class="plot">
            <div class="y-axis" aria-hidden="true"><span v-for="tick in chartTicks" :key="tick">{{ fmtNum(tick) }}</span></div>
            <div class="plot-inner">
              <div class="bars" :key="axis.start + axis.end + filter" @mouseleave="cursor = -1">
                <button v-for="(label, i) in axis.labels" :key="label" :aria-label="label + ' ' + sums[i] + ' Token'"
                  :title="label + ' · ' + sums[i].toLocaleString() + ' Token'"
                  :aria-pressed="pinned === i" :class="{dim:pinned >= 0 && pinned !== i,preview:chartFocus === i}"
                  @keydown.left.prevent="move($event,-1)" @keydown.right.prevent="move($event,1)"
                  :tabindex="i === Math.max(0, chartFocus) ? 0 : -1" @mouseenter="cursor = i" @focus="cursor = i" @blur="cursor = -1"
                  @click="pinned === i ? clearFocus() : pinned = i">
                  <span :style="{height: sums[i] ? sums[i] / chartMax * 100 + '%' : '0'}">
                    <template v-for="a in chartRows" :key="a.kind"><i v-if="a.series[i] > 0" :style="{flex:a.series[i], backgroundColor:a.color}"></i></template>
                  </span>
                </button>
              </div>
              <div class="ticks"><span v-for="(tick, i) in ticks" :key="i" :style="{left:tick.left + '%'}">{{ tick.text }}</span></div>
            </div>
          </div>
        </div>
        <div v-else class="empty">该时段暂无{{ filter ? '此模型的' : '' }}用量 <button @click="calendar = true">查看有记录的日期 →</button></div>
      </div>
      <div v-if="eligible.length" ref="listHeading" class="line heading">
        <b>Agent 排行 <small class="list-count">{{ eligible.length }}</small></b>
        <div class="heading-actions"><span class="scope" :title="pinned >= 0 ? axis.labels[pinned] + ' · Token 占比' : '所选日期 · Token 占比'">{{ pinned >= 0 ? axis.labels[pinned] : 'Token 占比' }}</span>
          <button v-if="eligible.length > LIST_LIMIT" class="list-toggle" @click="toggleList" :aria-expanded="showMore" :aria-label="showMore ? '收起 Agent 列表' : '展开所有 Agent'">
            {{ showMore ? '收起' : '全部 ' + eligible.length }} <Icon name="chevron-down" :size="11" :class="{turned:showMore}"/>
          </button>
        </div>
      </div>
      <article v-for="a in displayRows" :key="a.kind" :style="{ '--agent': agentColor(a.kind) }" :class="{open:expanded === a.kind}">
        <button class="agent-row" :aria-expanded="expanded === a.kind" @click="toggle(a.kind, $event)">
          <AgentMark :kind="a.kind" :name="a.name" />
          <div class="identity">
            <b :title="a.name">{{ a.name }} <em v-if="a.stale" class="stale">{{ a.scannedAt ? '过期' : '未读取' }}</em></b>
            <div :title="(a.bound?.name || '') + ' · 所选日期会话数（非单个柱形时段）'">{{ a.bound ? (a.bound.name || a.bound.id) + ' · ' : '' }}{{ a.sessions }} 会话 · {{ a.last ? fmtActivity(a.last) : '暂无活动' }}</div>
          </div>
          <div class="amount">
            <b :title="a.amount.toLocaleString()">{{ fmtNum(a.amount) }}</b>
            <div class="share-line"><span class="share-track" aria-hidden="true"><i :style="{width: a.share + '%'}"></i></span><span>{{ a.share.toFixed(1) }}%</span></div>
          </div>
          <Icon class="row-arrow" name="chevron-down" :size="12"/>
        </button>
        <div v-if="expanded === a.kind" class="detail">
          <div class="line detail-title"><span>所选日期合计 <b>{{ a.tokens.toLocaleString() }}</b> Token</span><span>{{ a.models.length }} 个模型</span></div>
          <div class="parts">
            <div v-for="(label,i) in ['输入','输出','缓存读','缓存写']" :key="label">
              <span><i :style="{background:['var(--c-miss)','var(--c-out)','var(--c-read)','var(--c-write)'][i]}"></i>{{ label }}</span><b v-if="a.kind === 'doubaowork' && i > 0" title="未提供">—</b><b v-else :title="a.parts[i].toLocaleString()">{{ fmtNum(a.parts[i]) }}</b>
            </div>
          </div>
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
      <button v-if="hiddenCount || (showMore && eligible.length > LIST_LIMIT)" class="more-agents" @click="toggleList">
        {{ showMore ? '收起 Agent 列表' : '查看剩余 ' + hiddenCount + ' 个 Agent' }} <Icon name="chevron-down" :size="12" :class="{turned:showMore}"/>
      </button>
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
.agents { color:var(--txt-2); font-size:var(--fs-label); font-variant-numeric:tabular-nums; }
.line,.tools,.date { display:flex; align-items:center; justify-content:space-between; gap:6px; }
button { color:inherit; cursor:pointer; }
button:hover,.active,.reset,.empty button { color:var(--acc); }
button:focus-visible { outline:2px solid var(--acc); outline-offset:1px; }
.tools { gap:5px; position:sticky; top:-12px; z-index:5; background:var(--ink-0); margin:-12px 0 0; padding:10px 0 7px; }
.tools .period-select { flex:0 0 82px; min-width:0; }
.tools .model-select { flex:1 1 100px; min-width:50px; }
.tools :deep(.sb-btn) { min-height:29px; }
.date,.reset { flex:none; height:29px; min-width:25px; border-radius:6px; justify-content:center; gap:4px; padding:0 3px; }
.date.active,.date:hover,.reset:hover { background:var(--acc-2); }
.settings { flex:none; white-space:nowrap; color:var(--acc); background:var(--acc-2); border-radius:var(--r-sm); padding:0 8px; height:29px; font-weight:600; }
.settings:hover { box-shadow:inset 0 0 0 1px var(--acc); }
.tools .icon-btn { flex:none; }
.agents :deep(.cal-cell) { font-size:10px; color:var(--txt); }
.agents :deep(.cal-grid),.agents :deep(.cal-dow) { grid-template-columns:repeat(7,21px); }
.agents :deep(.cal-cell) { width:21px; height:21px; }
.agents :deep(.cal-top),.agents :deep(.cal-body) { grid-template-columns:74px 1fr 84px; gap:4px; }
.overview { margin-top:5px; border:1px solid var(--line); background:var(--ink-1); border-radius:12px; padding:9px 11px 5px; }
.overview-context { display:flex; justify-content:space-between; align-items:center; gap:7px; }
.overview-label { color:var(--txt-3); font-size:11px; font-weight:600; white-space:nowrap; }
.range-label { color:var(--txt-3); font-size:var(--fs-fine); text-align:right; min-width:0; white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
.hero { display:grid; grid-template-columns:minmax(0,1.35fr) minmax(0,.7fr) minmax(0,.8fr); align-items:center; gap:8px; margin:4px 0 8px; }
.total-usage { display:flex; align-items:baseline; gap:4px; min-width:0; flex-wrap:wrap; }
strong,b { color:var(--txt); }
.total-usage strong { font-size:clamp(27px,7.8vw,35px); font-weight:720; letter-spacing:-1.1px; line-height:1; }
.unit { color:var(--txt-3); font-size:10px; }
.count { border-left:1px solid var(--line); text-align:right; padding-left:7px; min-width:0; }
.count b { display:block; font-size:18px; font-weight:650; line-height:1.15; white-space:nowrap; }
.count span { display:block; color:var(--txt-3); margin-top:3px; font-size:10px; white-space:nowrap; }
.count small { color:var(--txt-3); font-size:11px; font-weight:400; }
.chart { border-top:1px solid var(--line); padding-top:6px; }
.readout { min-height:17px; }
.chart-title { display:flex; align-items:center; gap:4px; flex:1; min-width:0; }
.chart-title b { font-size:11px; font-weight:650; white-space:nowrap; }
.group-note { color:var(--txt-3); font-size:9px; white-space:nowrap; }
.chart-hint { color:var(--txt-3); white-space:nowrap; font-size:10px; }
.pin-label { display:flex; align-items:center; gap:4px; color:var(--acc); background:var(--acc-2); padding:2px 5px; border-radius:5px; white-space:nowrap; font-weight:600; }
.chart-value { display:flex; align-items:baseline; gap:4px; min-width:0; color:var(--txt-3); white-space:nowrap; font-size:10px; }
.chart-value span { min-width:0; overflow:hidden; text-overflow:ellipsis; }
.chart-value b { font-size:12px; color:var(--txt); }
.plot { display:grid; grid-template-columns:32px minmax(0,1fr); gap:7px; align-items:start; margin-top:2px; }
.y-axis { height:var(--chart-h); display:flex; flex-direction:column; justify-content:space-between; align-items:flex-end; margin-top:0; color:var(--txt-3); font-size:9px; line-height:1; }
.plot-inner { min-width:0; }
.overview { --chart-h:clamp(60px,calc(23vh - 82px),105px); }
.bars { display:flex; align-items:stretch; position:relative; height:var(--chart-h); border-bottom:1px solid var(--line-2); background:linear-gradient(to bottom,var(--chart-grid) 1px,transparent 1px),linear-gradient(to bottom,transparent calc(50% - .5px),var(--chart-grid) calc(50% - .5px),var(--chart-grid) calc(50% + .5px),transparent calc(50% + .5px)); }
.bars button { display:flex; flex:1; justify-content:center; align-items:end; min-width:0; border-radius:3px 3px 0 0; padding:0; transition:opacity .12s; }
.bars button.preview,.bars button[aria-pressed=true] { background:var(--acc-2); }
.bars button:focus-visible { outline-offset:-1px; }
.bars span { width:76%; max-width:30px; display:flex; flex-direction:column-reverse; border-radius:3px 3px 0 0; overflow:hidden; }
.bars i { min-height:0; }
.dim { opacity:.42; }
.ticks { position:relative; height:15px; margin-top:3px; color:var(--txt-3); font-size:9px; line-height:1.3; }
.ticks span { position:absolute; transform:translateX(-50%); white-space:nowrap; }
.heading { margin:8px 0 4px; scroll-margin-top:43px; min-height:24px; }
.heading b { color:var(--txt); font-size:var(--fs-title); white-space:nowrap; display:flex; align-items:center; gap:6px; }
.list-count { color:var(--txt-2); background:var(--ink-3); border-radius:5px; font-size:10px; padding:1px 5px; font-weight:550; }
.heading-actions { display:flex; align-items:center; justify-content:flex-end; gap:6px; min-width:0; }
.scope { white-space:nowrap; min-width:0; overflow:hidden; text-overflow:ellipsis; color:var(--txt-3); }
.list-toggle { display:flex; flex:none; align-items:center; gap:3px; white-space:nowrap; padding:4px 6px; border-radius:5px; background:var(--acc-2); color:var(--acc); font-weight:600; }
article { border-top:1px solid var(--line); }
.agent-row { display:grid; grid-template-columns:32px minmax(0,1fr) minmax(66px,91px) 12px; align-items:center; gap:8px; width:100%; padding:4px 2px 4px 0; text-align:left; line-height:1.35; min-height:40px; border-radius:5px; }
.agent-row:hover,.open { background:color-mix(in srgb,var(--agent) 5%,transparent); color:var(--txt-2); }
.row-arrow { color:var(--txt-3); transition:transform .15s; }
.open .row-arrow,.turned { transform:rotate(180deg); }
.identity { min-width:0; }
.identity div,.identity b { display:block; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
.identity b { font-size:var(--fs-title); font-weight:650; }
.identity div { color:var(--txt-3); font-size:10.5px; margin-top:2px; }
.amount { text-align:right; min-width:0; }
.amount b { font-size:14px; font-weight:650; display:block; white-space:nowrap; }
.share-line { display:grid; grid-template-columns:minmax(0,1fr) auto; align-items:center; gap:5px; color:var(--txt-3); font-size:10px; margin-top:1px; }
.share-line > span:last-child { min-width:32px; text-align:right; white-space:nowrap; }
.share-track { display:block; margin:0; height:4px; border-radius:3px; background:var(--line); overflow:hidden; }
.share-track i { display:block; height:100%; background:var(--agent); border-radius:3px; }
.stale { color:var(--warn); font-size:10px; font-style:normal; font-weight:500; }
.detail { margin:2px 3px 7px 40px; padding:9px 8px 8px; background:var(--ink-1); border:1px solid var(--line); border-radius:8px; }
.detail-title { gap:6px; font-size:10px; color:var(--txt-3); flex-wrap:wrap; }
.detail-title b { font-weight:650; }
.parts { display:grid; grid-template-columns:repeat(4,minmax(0,1fr)); gap:6px; padding:7px 0; line-height:1.35; }
.parts span { display:flex; align-items:center; gap:3px; color:var(--txt-3); white-space:nowrap; font-size:10px; }
.parts i { flex:none; width:6px; height:6px; border-radius:2px; }
.parts b { display:block; font-size:12px; padding-top:4px; }
.models { max-height:22vh; overflow:auto; }
.model { width:100%; padding:6px 0; border-top:1px solid var(--line); text-align:left; }
.model span { overflow-wrap:anywhere; min-width:0; }
.model b { flex:none; font-size:10px; }
label { padding-top:8px; }
select { appearance:auto; max-width:58%; min-width:90px; padding:4px; border-radius:5px; background:var(--ink-2); color:var(--txt); border:1px solid var(--line-2); }
.more-agents { display:flex; align-items:center; justify-content:center; gap:5px; width:100%; padding:6px 5px; border-top:1px solid var(--line); color:var(--acc); font-weight:600; }
.more-agents:hover { background:var(--acc-2); }
.scan-state { display:flex; flex-wrap:wrap; gap:4px 8px; justify-content:space-between; color:var(--txt-2); padding-top:7px; font-size:var(--fs-fine); }
.scan-track { width:100%; height:3px; border-radius:3px; overflow:hidden; background:var(--line); }
.scan-track i { display:block; height:100%; min-width:3px; background:var(--acc); border-radius:3px; transition:width .15s ease; }
.data-notes { margin:4px 0; }
.warning-toggle { width:100%; padding:5px 0; color:var(--warn); text-align:left; }
.usage-foot { border-top:1px solid var(--line); padding:7px 0; font-size:var(--fs-fine); color:var(--txt-3); }
.warning { color:var(--warn); margin:6px 0; line-height:1.55; }
.empty,.waiting { padding:17px 0; text-align:center; }
.waiting i { display:block; height:42px; margin:10px 0; border-radius:7px; background:var(--line); animation:pulse 1s ease-in-out infinite alternate; }
@keyframes pulse { to { opacity:.32; } }
@media (max-width:400px) {
  .tools .period-select { flex-basis:66px; }
  .tools :deep(.sb-sm .sb-btn) { padding:3px 5px; gap:2px; }
  .date span { display:none; }
  .settings { padding:0 5px; }
  .overview { padding:8px 9px 5px; }
  .hero { gap:5px; }
  .total-usage strong { font-size:27px; }
  .count { padding-left:5px; }
  .count b { font-size:16px; }
  .agent-row { grid-template-columns:30px minmax(0,1fr) minmax(58px,78px) 12px; gap:6px; }
  .agent-row :deep(.mark) { --mark-size:30px; }
  .detail { margin-left:29px; }
}
@media (max-height:690px) {
  .overview { --chart-h:clamp(48px,calc(17vh - 40px),80px); padding-top:8px; padding-bottom:5px; }
  .hero { margin:3px 0 7px; }
  .chart { padding-top:5px; }
  .heading { margin:7px 0 3px; }
  .agent-row { min-height:37px; padding-top:4px; padding-bottom:4px; }
  .usage-foot { padding:4px 0; }
}
@media (max-width:335px) {
  .tools { gap:3px; }
  .tools .period-select { flex-basis:60px; }
  .settings { font-size:9px; padding:0 4px; }
  .total-usage strong { font-size:25px; }
  .count b { font-size:15px; }
  .count small { font-size:10px; }
  .chart-hint { font-size:9px; }
  .agent-row { grid-template-columns:27px minmax(0,1fr) minmax(56px,68px) 10px; gap:5px; }
  .agent-row :deep(.mark) { --mark-size:27px; }
  .detail { margin-left:0; }
}
@media (prefers-reduced-motion:reduce) { .agents * { animation:none !important; transition:none !important; } }
</style>
