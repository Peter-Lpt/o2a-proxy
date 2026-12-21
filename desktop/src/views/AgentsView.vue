<script setup lang="ts">
import { computed, nextTick, onMounted, ref, shallowRef, watch } from "vue";
import { call } from "../transport";
import { cfg } from "../stores/config";
import { canBind, type AgentAccount } from "../stores/officialAgent";
import { bounds, presets, summarize, timeline, type LocalAgent } from "../stores/agentTimeline";
import { fmtActivity, fmtNum } from "../format";
import SelectBox from "../components/SelectBox.vue";
import CalendarHeat from "../components/CalendarHeat.vue";
import Icon from "../components/Icon.vue";

import AgentSources from "../components/AgentSources.vue";

const sources = shallowRef<LocalAgent[]>([]);
const manage = ref(false);
const visibility = ref<Record<string, string>>({});
const visibilityKey = (kind: string) => "o2a.agent.visible." + kind;
const agents = computed(() => sources.value.filter(a => {
  const mode = visibility.value[a.kind];
  return mode === "show" || (mode !== "hide" && Object.keys(a.days).length > 0);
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
const key = (kind: string) => "o2a.agent.account." + kind;
const bindings = ref<Record<string, string>>({});
const colors: Record<string, string> = {
  antigravity: "#6296ed", zcode: "#a580e9", workbuddy: "#19b5bc", doubaowork: "#628be9",
  omp: "#eb846b", opencode: "#87a5bc", openclaw: "#e56778", kimi: "#8293ec", qwen: "#9e83ed", gemini: "#458ee4",
  codex: "#27bba4", claude: "#ee885a", dsh: "#608eff", pi: "#ae86f7", hermes: "#d6aa44",
};
const configured = computed<AgentAccount[]>(() => cfg.accounts || []);
const calendar = ref(false);
const root = ref<HTMLElement>();
function toTop() { root.value?.parentElement?.scrollTo({top: 0}); }
watch(calendar, open => { if (open) toTop(); });
const filter = ref("");
watch(filter, toTop);
const expanded = ref("");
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
const sums = computed(() => axis.value.labels.map((_, i) => rows.value.reduce((n, r) => n + r.series[i], 0)));
const peak = computed(() => Math.max(1, ...sums.value));
const cursor = ref(-1);
const pinned = ref(-1);
const focus = computed(() => pinned.value >= 0 ? pinned.value : cursor.value);
const value = computed(() => focus.value < 0 ? total.value : sums.value[focus.value]);
const displayRows = computed(() => rows.value.filter(a => !filter.value || a.tokens > 0).map(a => {
  const amount = focus.value < 0 ? a.tokens : a.series[focus.value];
  return { ...a, amount, share: value.value ? amount / value.value * 100 : 0 };
}));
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
watch([axis, filter, agents], clearFocus, { flush: "sync" });
function reset() { filter.value = ""; choose("today"); clearFocus(); }
async function toggle(kind: string, event: MouseEvent) {
  const button = event.currentTarget as HTMLElement;
  expanded.value = expanded.value === kind ? "" : kind;
  if (!expanded.value) return;
  await nextTick();
  button.parentElement?.scrollIntoView({ block: "nearest" });
}
async function refresh() {
  loading.value = true;
  error.value = "";
  try {
    sources.value = await call<LocalAgent[]>("local_agent_usage");
    for (const a of sources.value) visibility.value[a.kind] = localStorage.getItem(visibilityKey(a.kind)) || "auto";
    now.value = new Date();
    if (!models.value.some(m => m.value === filter.value)) filter.value = "";
    updated.value = new Date().toLocaleTimeString("zh-CN", { hour12: false });
    for (const a of sources.value) bindings.value[a.kind] = localStorage.getItem(key(a.kind)) || "";
  } catch (e) {
    error.value = String(e);
  } finally {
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
onMounted(refresh);
</script>

<template>
  <section ref="root" class="agents" :class="{dense:displayRows.length >= 5}" @keydown.esc="manage = false; calendar = false; clearFocus()">
    <AgentSources v-if="manage" :sources="sources" :visibility="visibility" @change="setVisibility" @close="manage = false" />
    <template v-else>
    <div class="tools">
      <SelectBox :model-value="period" :options="options" size="sm" title="时间范围" @update:model-value="choose" />
      <button class="date" :class="{active:calendar}" :aria-expanded="calendar" @click="calendar = !calendar">
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4">
          <rect x="1.5" y="3" width="13" height="11.5" rx="2"/><path d="M2 6.5H14M5 1V5M11 1V5M5 10H7M9 10H11"/>
        </svg>{{ calendar ? '收起' : '日历' }}
      </button>
      <SelectBox v-model="filter" :options="models" size="sm" title="按模型筛选本地用量" />
      <button v-if="period !== 'today' || filter" class="reset" @click="reset">重置</button>
      <button class="settings" :disabled="!updated" @click="manage = true">来源与额度</button>
      <button class="icon-btn" :disabled="loading" :class="{spinning:loading}" title="重新扫描" @click="refresh"><Icon name="refresh" :size="14"/></button>
    </div>
    <CalendarHeat v-if="calendar" service="" :local-tokens="heat" :show-cost="false"
      :sel-start="axis.start" :sel-end="axis.end" @quick="choose" @reset="choose('today')" @select="selectDays" />
    <p v-if="error" class="warning">{{ error }}</p>
    <div v-if="!updated && loading" class="waiting">正在索引本地会话…<i v-for="i in 4" :key="i"></i></div>
    <p v-else-if="updated && !rows.length">暂无可显示的用量。可在「来源与额度」查看扫描状态或选择常显来源。</p>
    <template v-if="rows.length">
      <div class="hero">
        <div>
          <div class="caption">{{ axis.start }}{{ axis.start !== axis.end ? ' – ' + axis.end : '' }}</div>
          <strong :title="total.toLocaleString()">{{ fmtNum(total) }}</strong> Token
        </div>
        <div class="count"><b>{{ sessions.toLocaleString() }}</b>会话</div>
        <div class="count"><b>{{ rows.filter(a => a.tokens).length }}<small> / {{ rows.length }}</small></b>活跃 Agent</div>
      </div>
      <div v-if="total" class="chart">
        <div class="line readout">
          <template v-if="focus >= 0">
            <span>{{ axis.labels[focus] }} · <b>{{ value.toLocaleString() }} Token</b></span>
            <button v-if="pinned >= 0" @click="clearFocus">取消固定 ×</button>
          </template>
          <template v-else>
            <span>{{ axis.hourly ? '每小时' : axis.step === 1 ? '每日' : '每 ' + axis.step + ' 天' }}用量 · 峰值 {{ fmtNum(peak) }}</span>
            <span>点击柱形固定时段</span>
          </template>
        </div>
        <div class="bars" :key="axis.start + axis.end + filter" @mouseleave="cursor = -1">
          <button v-for="(label, i) in axis.labels" :key="label" :aria-label="label + ' ' + sums[i] + ' Token'"
            :aria-pressed="pinned === i" :class="{dim:focus >= 0 && focus !== i}"
            @keydown.left.prevent="move($event,-1)" @keydown.right.prevent="move($event,1)"
            :tabindex="i === Math.max(0, focus) ? 0 : -1" @mouseenter="cursor = i" @focus="cursor = i" @blur="cursor = -1"
            @click="pinned === i ? clearFocus() : pinned = i">
            <span :style="{height: sums[i] ? Math.max(2, sums[i] / peak * 100) + '%' : '0', animationDelay: i * 7 + 'ms'}">
              <i v-for="a in rows" :key="a.kind" :style="{flex:a.series[i], backgroundColor:colors[a.kind]}"></i>
            </span>
          </button>
        </div>
        <div class="line ticks"><span v-for="(tick, i) in ticks" :key="i" :style="{left:tick.left + '%'}">{{ tick.text }}</span></div>
      </div>
      <div v-else class="empty">该时段暂无{{ filter ? '此模型的' : '' }}用量 <button @click="calendar = true">查看有记录的日期 →</button></div>
      <div v-if="displayRows.length" class="line heading"><b>Agent 用量</b><span>{{ focus >= 0 ? '图中时段' : '所选区间' }} · Token 占比</span></div>
      <article v-for="a in displayRows" :key="a.kind" :style="{ '--agent': colors[a.kind] }" :class="{open:expanded === a.kind}">
        <button class="row" :aria-expanded="expanded === a.kind" @click="toggle(a.kind, $event)">
          <svg class="mark" viewBox="0 0 32 32" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
            <path v-if="a.kind === 'codex'" d="M8 10L14 16L8 22M16 22H24"/>
            <g v-else-if="a.kind === 'claude'"><path v-for="i in 12" :key="i" :transform="'rotate('+i*30+' 16 16)'" d="M16 12L15 6"/></g>
            <path v-else-if="a.kind === 'pi'" d="M7 12Q8 9 12 10H25M13 10L11 23M20 10V20Q20 25 24 21"/>
            <path v-else-if="a.kind === 'hermes'" d="M6 9L12 23L16 14L20 23L26 9M9 16H23"/>
            <text v-else-if="a.kind !== 'dsh'" x="16" y="21" text-anchor="middle" fill="currentColor" stroke="none" font-size="15" font-weight="600">{{ a.name[0] }}</text>
            <path v-else d="M6 14Q14 8 18 15T26 12M6 19Q14 13 18 20T26 17"/>
          </svg>
          <div class="identity">
            <b>{{ a.name }}</b>
            <div :title="a.bound?.name">{{ a.bound ? (a.bound.name || a.bound.id) + ' · ' : '' }}{{ a.sessions }} 会话 · {{ a.last ? fmtActivity(a.last) : '暂无活动' }}</div>
          </div>
          <div class="meter"><i :style="{width: a.share + '%'}"></i></div>
          <div class="amount">
            <b :title="a.amount.toLocaleString()">{{ fmtNum(a.amount) }}</b>
            <div>{{ a.share.toFixed(1) }}%</div>
          </div>
          <Icon name="chevron-down" :size="12"/>
        </button>
        <div v-if="expanded === a.kind" class="detail">
          <div class="line"><span>区间合计 · {{ a.tokens.toLocaleString() }} Token</span><span>{{ a.models.length }} 个模型</span></div>
          <div class="line parts">
            <div v-for="(label,i) in ['输入','输出','缓存读','缓存写']" :key="label">
              {{ label }}<br><b v-if="a.kind === 'doubaowork' && i > 0" title="未提供">—</b><b v-else :title="a.parts[i].toLocaleString()">{{ fmtNum(a.parts[i]) }}</b>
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
      <p v-for="a in rows.filter(row => row.warning)" :key="a.kind" class="warning">{{ a.name }} · {{ a.warning }}</p>
      <div class="line foot"><span>本地会话 · 含缓存读写</span><span>{{ loading ? '正在扫描…' : updated + ' 更新' }}</span></div>
    </template>
    </template>
  </section>
</template>

<style scoped>
.agents { color: var(--txt-2); font-size: var(--fs-label); font-variant-numeric: tabular-nums; }
.line, .tools, .hero, .row, .date { display:flex; align-items:center; justify-content:space-between; gap:8px; }
.settings { white-space:nowrap; color:var(--acc); }
.tools { gap:5px; position:sticky; top:-12px; z-index:5; background:var(--ink-0); margin:-12px 0 -6px; padding:12px 0 6px; }
.tools :deep(.sb) { width:96px; min-width:0; }
.tools :deep(.sb:nth-of-type(2)) { flex:1; max-width:260px; }
.date { gap:4px; padding:4px; }
button { color:inherit; cursor:pointer; }
button:hover,.active,.reset,.empty button,.readout button { color:var(--acc); }
.agents :deep(.cal-cell) { font-size:10px; color:var(--txt); }
.agents :deep(.cal-grid),.agents :deep(.cal-dow) { grid-template-columns:repeat(7,21px); }
.agents :deep(.cal-cell) { width:21px; height:21px; }
.agents :deep(.cal-top),.agents :deep(.cal-body) { grid-template-columns:74px 1fr 84px; gap:4px; }
.hero { padding:clamp(12px,2.7vh,28px) 0 12px; align-items:end; gap:22px; }
.hero > :first-child { flex:1; }
strong,b { color:var(--txt); }
strong { display:inline-block; font-size:clamp(27px,4.6vh,40px); letter-spacing:-1.3px; line-height:1.12; margin:4px 3px 0 0; }
.count { text-align:right; padding-bottom:2px; }
.count b { display:block; font-size:18px; margin-bottom:2px; }
small { color:var(--txt-2); font-size:12px; font-weight:400; }
.chart { padding:10px 12px 7px; border-radius:12px; border:1px solid var(--line); background:linear-gradient(165deg,color-mix(in srgb,var(--acc) 9%,transparent),var(--ink-1)); }
.readout { min-height:17px; }
.bars { display:flex; align-items:stretch; height:clamp(52px,calc(37vh - 160px),215px); margin:8px 0 4px; background:repeating-linear-gradient(to top,var(--line) 0 1px,transparent 1px 33.33%); }
.bars button { flex:1; display:flex; justify-content:center; align-items:end; min-width:0; transition:opacity .16s; border-radius:4px; padding:0; }
.bars button:hover,.bars button[aria-pressed=true] { background:var(--hover-strong); }
.bars span { width:80%; max-width:40px; display:flex; flex-direction:column-reverse; border-radius:4px 4px 1px 1px; overflow:hidden; animation:grow .34s backwards; transform-origin:bottom; }

.bars i { background-image:linear-gradient(180deg,#ffffff18,transparent); }
.dim { opacity:.32; }
.ticks { position:relative; height:14px; font-size:var(--fs-fine); }
.ticks span { position:absolute; transform:translateX(-50%); white-space:nowrap; }
.heading { margin:clamp(12px,2.4vh,24px) 0 6px; }
.heading b { font-size:var(--fs-title); }
article { border-top:1px solid var(--line); }
.row { width:100%; padding:clamp(6px,calc(3vh - 11px),16px) 1px; text-align:left; line-height:1.55; transition:background .18s; }
.row:hover,.open { background:color-mix(in srgb,var(--agent) 5%,transparent); color:var(--txt-2); }
.mark { width:32px; height:32px; border-radius:10px; color:var(--agent); background:color-mix(in srgb,var(--agent) 13%,transparent); transition:transform .2s; }
[data-theme="light"] .mark { color:color-mix(in srgb,var(--agent) 60%,#172034); }
.row:hover .mark { transform:translateY(-2px); }
.row > svg:last-child { transition:transform .2s; }
.open .row > svg:last-child { transform:rotate(180deg); }
.identity { flex:1; min-width:0; }
.identity div,.identity b { display:block; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
.identity b { font-size:var(--fs-title); }
.meter { width:22%; height:5px; border-radius:5px; background:var(--line); overflow:hidden; }
.meter i { display:block; height:100%; background:var(--agent); border-radius:5px; transition:width .28s ease-out; }
.amount { text-align:right; min-width:60px; }
.amount b { font-size:14px; }
.detail { padding:6px 12px 12px; animation:reveal .2s ease-out; }
.parts { padding:8px 0; line-height:1.7; }
.parts b { font-size:12px; }
.models { max-height:22vh; overflow:auto; }
.model { width:100%; padding:5px 0; border-top:1px solid var(--line); text-align:left; }
.model span { overflow-wrap:anywhere; }
label { padding-top:8px; }
select { appearance:auto; max-width:58%; min-width:110px; padding:4px; border-radius:5px; background:var(--ink-2); color:var(--txt); border:1px solid var(--line-2); }
.foot { border-top:1px solid var(--line); padding:10px 0; }
.warning { color:var(--warn); margin:6px 0; line-height:1.55; }
.empty,.waiting { padding:20px 0; text-align:center; }
.waiting i { display:block; height:42px; margin:10px 0; border-radius:9px; background:var(--line); animation:pulse 1s ease-in-out infinite alternate; }
@keyframes pulse { to { opacity:.32; } }
@keyframes grow { from { transform:scaleY(0); } }
@keyframes reveal { from { opacity:0; transform:translateY(-5px); } }
@media (max-height:860px) {
  .dense .row { padding:clamp(4px,calc(3vh - 16px),10px) 1px; line-height:1.4; }
  .dense .bars { height:clamp(45px,calc(40vh - 218px),126px); }
  .dense .hero { padding:12px 0 8px; }
  .dense .heading { margin:11px 0 5px; }
}
@media (max-height:700px) {
  .hero,.dense .hero { padding:7px 0; }
  .chart { padding:4px 9px; }
  .bars, .dense .bars { margin:4px 0; height:clamp(39px,calc(27vh - 112px),72px); }
  .heading,.dense .heading { margin:8px 0 4px; }
  .row,.dense .row { padding:3px 1px; line-height:1.3; }
  .mark { width:27px; height:27px; }
}
@media (max-height:590px) {
  .dense .hero { padding:6px 0; }
  .dense .foot { padding:4px 0; }
  .dense .count b { font-size:15px; }
  .dense .heading { margin:6px 0 3px; }
}
@media (prefers-reduced-motion:reduce) {
  .agents * { animation:none !important; transition:none !important; }
}
</style>
