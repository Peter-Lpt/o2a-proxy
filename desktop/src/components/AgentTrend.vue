<script setup lang="ts">
import { computed, ref, watch, onDeactivated } from "vue";
import { agentChartMax, groupAgentSeries, type timeline } from "../stores/agentTimeline";
import { fmtNum } from "../format";
import { agentColor } from "./AgentMark.vue";
import Icon from "./Icon.vue";

const props = defineProps<{
  axis: ReturnType<typeof timeline>;
  rows: { kind: string; name: string; tokens: number; series: number[] }[];
  sums: number[];
  metric: string;
}>();
const pinned = defineModel<number>({ required: true });
const cursor = ref(-1);
const peak = computed(() => Math.max(0, ...props.sums));
const ceiling = computed(() => agentChartMax(peak.value));
const focus = computed(() => cursor.value >= 0 ? cursor.value : pinned.value);
const title = computed(() => props.axis.hourly ? "小时趋势"
  : props.axis.step === 1 ? "每日趋势" : `每 ${props.axis.step} 天`);
const series = computed(() => {
  const names = new Map(props.rows.map(a => [a.kind, a.name]));
  return groupAgentSeries(props.rows).map(a => ({
    ...a, name: a.grouped ? "其他" : names.get(a.kind),
    color: a.grouped ? "var(--txt-3)" : agentColor(a.kind),
  }));
});
const preview = computed(() => series.value.filter(a => a.series[cursor.value] > 0)
  .sort((a,b) => b.series[cursor.value] - a.series[cursor.value]));
const below = ref(false);
function inspect(event: Event, i: number) {
  const bar = event.currentTarget as HTMLElement;
  const main = bar.closest("main");
  if (main) {
    const plot = bar.getBoundingClientRect();
    const top = main.querySelector(".agents .tools")?.getBoundingClientRect().bottom ?? 0;
    below.value = main.getBoundingClientRect().bottom - plot.bottom > plot.top - top;
  }
  cursor.value = i;
}
onDeactivated(() => { cursor.value = -1; });
const ticks = computed(() => {
  const { labels, hourly, end } = props.axis;
  const count = labels.length <= 7 ? labels.length : 5;
  return Array.from({ length: count }, (_, i) => {
    const at = Math.round((labels.length - 1) * i / Math.max(1, count - 1));
    const label = labels[at];
    const text = hourly ? label : (i === count - 1 ? end : label).slice(5, 10);
    return { text, left: (at + .5) / labels.length * 100 };
  });
});
// Only an explicit selection changes the rankings. Keyboard and pointer previews are local.
const position = computed(() => (cursor.value + .5) / props.sums.length * 100);
function move(event: KeyboardEvent, step: number) {
  const button = event.currentTarget as HTMLElement;
  const next = step > 0 ? button.nextElementSibling : button.previousElementSibling;
  if (next instanceof HTMLButtonElement) next.focus({ preventScroll: true });
}
function pin(i: number) {
  pinned.value = pinned.value === i ? -1 : i;
  cursor.value = -1;
}
watch(() => props.axis, () => { cursor.value = -1; });
</script>

<template>
  <div class="chart">
    <div class="chart-head">
      <b>{{ title }}</b><span v-if="metric" class="metric">{{ metric }}</span>
      <span class="chart-value">
        <span>{{ focus >= 0 ? axis.labels[focus] : "峰值" }}</span>
        <b>{{ fmtNum(focus >= 0 ? sums[focus] : peak) }}</b>
      </span>
      <button v-if="pinned >= 0" class="pin-label" @click="pin(pinned)" aria-label="取消时段筛选">已固定 <Icon name="x" :size="11"/></button>
    </div>
    <div class="plot">
      <div class="y-axis" aria-hidden="true">
        <span v-for="tick in [ceiling, ceiling / 2, 0]" :key="tick">{{ fmtNum(tick) }}</span>
      </div>
      <div class="plot-inner">
        <div class="bars" role="group" :aria-label="title + '，左右键预览，回车固定排行'" @mouseleave="cursor = -1">
          <button v-for="(label, i) in axis.labels" :key="label"
            :aria-label="label + ' ' + sums[i] + ' Token'" :aria-pressed="pinned === i"
            :class="{ dim: pinned >= 0 && pinned !== i, preview: cursor === i }"
            @keydown.left.prevent="move($event, -1)" @keydown.right.prevent="move($event, 1)"
            :tabindex="i === Math.max(0,focus) ? 0 : -1"
            @mouseenter="inspect($event,i)" @focus="inspect($event,i)" @blur="cursor = -1" @click="pin(i)">
            <span :style="{height: sums[i] / ceiling * 100 + '%'}">
              <template v-for="a in series" :key="a.kind">
                <i v-if="a.series[i] > 0" :style="{flex: a.series[i], backgroundColor: a.color}"></i>
              </template>
            </span>
          </button>
          <div v-if="cursor >= 0" class="chart-tip" :class="{below}" aria-hidden="true"
            :style="{ left: 'clamp(0px, calc(' + position + '% - 83px), 100% - 166px)' }">
            <div class="tip-title"><b>{{ axis.labels[cursor] }}</b><strong>{{ sums[cursor].toLocaleString() }}</strong></div>
            <div v-for="a in preview" :key="a.kind" class="tip-value">
              <i :style="{backgroundColor:a.color}"></i><span>{{ a.name }}</span><b>{{ fmtNum(a.series[cursor]) }}</b>
            </div>
            <small>{{ pinned === cursor ? '再次点击取消固定' : '点击查看此时段排行' }}</small>
          </div>
        </div>
        <div class="ticks"><span v-for="(tick, i) in ticks" :key="i" :style="{left:'clamp(14px,' + tick.left + '%,100% - 14px)'}">{{ tick.text }}</span></div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.chart { --height:clamp(56px,calc(16vh - 55px),108px); min-width:0; }
.chart-head,.chart-value,.pin-label,.chart-tip div { display:flex; align-items:center; gap:5px; }
.chart-head { color:var(--txt-3); min-height:21px; white-space:nowrap; }
.chart-head b,.chart-tip b { color:var(--txt); }
.chart-head > b { font-size:var(--fs-body); }
.chart-value { overflow:hidden; margin-left:auto; }
.chart-value span,.tip-value span { white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
.metric { color:var(--acc); }
.pin-label { background:var(--acc-2); color:var(--acc); border-radius:5px; padding:2px 5px; }
.plot { display:grid; grid-template-columns:32px minmax(0,1fr); gap:6px; margin-top:4px; }
.y-axis,.ticks { font-size:10px; line-height:1; color:var(--txt-3); }
.y-axis { height:var(--height); display:flex; flex-direction:column; justify-content:space-between; align-items:flex-end; }
.plot-inner { min-width:0; }
.bars { position:relative; display:flex; height:var(--height); border-bottom:1px solid var(--line-2);
  background:linear-gradient(var(--chart-grid) 1px,transparent 1px,transparent calc(50% - .5px),var(--chart-grid) calc(50% - .5px),var(--chart-grid) calc(50% + .5px),transparent calc(50% + .5px)); }
.bars button { display:flex; flex:1; justify-content:center; align-items:end; min-width:0; border-radius:4px 4px 0 0; padding:0; transition:background .12s,opacity .12s; }
.bars button.preview,.bars button[aria-pressed=true] { background:var(--acc-2); opacity:1; }
.bars button:focus-visible { outline-offset:-1px; }
.bars button > span { width:71%; max-width:30px; display:flex; flex-direction:column-reverse; border-radius:3px 3px 0 0; overflow:hidden; }
.bars i { min-height:0; }
.dim { opacity:.32; }
.ticks { position:relative; height:13px; margin-top:5px; }
.ticks span { position:absolute; transform:translateX(-50%); white-space:nowrap; }

.chart-tip { pointer-events:none; position:absolute; z-index:4; bottom:calc(100% + 3px); width:166px; padding:8px 10px;
  background:var(--chart-tooltip-bg); border:1px solid var(--line-2); border-radius:9px; box-shadow:0 5px 24px #08183024; font-size:11px; }
.chart-tip.below { top:calc(100% + 18px); bottom:auto; }
.tip-title { justify-content:space-between; padding-bottom:3px; flex-wrap:wrap; }
.tip-title strong { color:var(--acc); }
.tip-value { padding-top:3px; }
.tip-value span { flex:1; }
.tip-value i { width:7px; height:7px; border-radius:2px; }
.chart-tip small { display:block; color:var(--txt-3); margin-top:5px; font-size:10px; }
@media (min-width:670px) { .chart { --height:clamp(90px,13vh,132px); } }
@media (prefers-reduced-motion:reduce) { .bars button { transition:none; } }
</style>
