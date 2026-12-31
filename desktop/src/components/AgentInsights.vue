<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from "vue";
import { fmtNum } from "../format";
import { showToast } from "../stores/ui";
import type { LocalAgent } from "../stores/agentTimeline";
import { exportUsageCsv, usageDetails } from "../stores/agentExport";
import { agentColor } from "./AgentMark.vue";
import Icon from "./Icon.vue";

const props = defineProps<{
  sources: LocalAgent[];
  start: string;
  end: string;
  model: string;
  partial: boolean;
}>();

const wide = globalThis.matchMedia?.("(min-width: 670px)");
const open = ref(wide?.matches ?? false);
const details = ref<HTMLDetailsElement>();
const costHeading = ref<HTMLElement>();
const exporting = ref(false);
const initialSessions = 4;
const initialCosts = 3;
const step = 12;
const sessionLimit = ref(initialSessions);
const costLimit = ref(initialCosts);
const range = computed(() => [props.start, props.end] as const);

// 暂计数据会分批到达。等完整结果且明细可见时才按会话汇总，重复开合复用上次计算。
const stats = computed(() => usageDetails(props.sources, range.value, props.model));
const scope = computed(() => props.sources.map(a => a.kind).sort().join(","));
watch([scope, range, () => props.model], () => {
  sessionLimit.value = initialSessions;
  costLimit.value = initialCosts;
});

function adaptLayout(event: MediaQueryListEvent) {
  open.value = event.matches;
}
wide?.addEventListener("change", adaptLayout);
onBeforeUnmount(() => wide?.removeEventListener("change", adaptLayout));

function setOpen(value: boolean) {
  if (open.value === value) return;
  // 手动展开或收起后，调整窗口大小不再覆盖用户的选择。
  wide?.removeEventListener("change", adaptLayout);
  open.value = value;
}

async function showSessions() {
  setOpen(true);
  await nextTick();
  details.value?.querySelector("summary")?.focus({ preventScroll: true });
  details.value?.scrollIntoView({ block: "start", inline: "nearest" });
}
defineExpose({ showSessions });

async function collapseCosts() {
  costLimit.value = initialCosts;
  await nextTick();
  costHeading.value?.focus({ preventScroll: true });
  costHeading.value?.scrollIntoView({ block: "start", inline: "nearest" });
}

function money(amount: number | null, currency: string) {
  if (amount === null) return "未知";
  return currency + " " + (amount > 0 && amount < 0.0001
    ? "<0.0001" : amount.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 4 }));
}

async function download() {
  if (exporting.value || props.partial) return;
  exporting.value = true;
  try {
    if (await exportUsageCsv(props.sources, range.value, props.model)) {
      showToast("已导出所选日期、Agent 和模型的每日用量", "success");
    }
  } catch {
    showToast("CSV 保存失败，请检查目标目录权限和可用空间", "error");
  } finally {
    exporting.value = false;
  }
}
</script>

<template>
  <div class="insights">
    <button class="export-csv" :title="partial ? '扫描完成后可导出' : '按当前日期、Agent 和模型导出每日用量，包含全部 Token 分项'"
      :disabled="exporting || partial" @click="download">
      <Icon name="download" :size="13"/> {{ exporting ? '导出中…' : '导出 CSV' }}
    </button>
    <details ref="details" class="usage-details" :open="open" @toggle="setOpen(($event.target as HTMLDetailsElement).open)">
      <summary><Icon name="chevron-down" :size="13"/>会话与费用排行</summary>
      <p v-if="partial" role="status">扫描完成后显示会话与费用。</p>
      <template v-else-if="open">
        <p class="context">{{ start }}{{ start === end ? '' : ' – ' + end }} · {{ model || "全部模型" }}</p>
        <h4>会话用量 <span>平均 {{ stats.average === null ? '未知' : fmtNum(Math.round(stats.average)) + ' Token' }}</span></h4>
        <p v-if="stats.unknownSessionTokens">{{ fmtNum(stats.unknownSessionTokens) }} Token 无法归属到会话。</p>
        <p v-if="!stats.sessions.length">没有可归属的会话用量。</p>
        <ol v-else>
          <li v-for="(row, index) in stats.sessions.slice(0, sessionLimit)" :key="row.kind + ':' + row.id" class="stat">
            <i aria-hidden="true">{{ index + 1 }}</i>
            <span><span class="dot" :style="{background: agentColor(row.kind)}"></span>{{ row.name }} · 会话 #{{ row.id + 1 }}</span>
            <b :title="row.tokens.toLocaleString() + ' Token'">{{ fmtNum(row.tokens) }}</b>
          </li>
        </ol>
        <div v-if="stats.sessions.length > initialSessions" class="paging">
          <span>{{ Math.min(sessionLimit, stats.sessions.length) }} / {{ stats.sessions.length }}</span>
          <button v-if="sessionLimit > initialSessions" @click="sessionLimit = initialSessions; showSessions()">收起会话</button>
          <button v-if="sessionLimit < stats.sessions.length" aria-label="显示更多会话" @click="sessionLimit += step">
            再显示 {{ Math.min(step, stats.sessions.length - sessionLimit) }} 项
          </button>
        </div>

        <h4 ref="costHeading" tabindex="-1" class="cost-heading">模型费用 <span>按币种分别排序</span></h4>
        <p>零价 {{ stats.free }} 次 · 价格未知 {{ stats.unknown }} 次{{ stats.unknownGroups ? ' · 另有 ' + stats.unknownGroups + ' 组未知' : '' }}</p>
        <p v-if="!stats.costs.length">暂无已知价格或实际费用。</p>
        <ul v-else>
          <li v-for="row in stats.costs.slice(0, costLimit)" :key="row.currency + ':' + row.model" class="stat cost">
            <span>{{ row.model }}</span>
            <b>估算 {{ money(row.estimated, row.currency) }}
              <small>实际 {{ money(row.actual, row.currency) }}</small>
            </b>
          </li>
        </ul>
        <div v-if="stats.costs.length > initialCosts" class="paging">
          <span>{{ Math.min(costLimit, stats.costs.length) }} / {{ stats.costs.length }}</span>
          <button v-if="costLimit > initialCosts" @click="collapseCosts">收起费用</button>
          <button v-if="costLimit < stats.costs.length" aria-label="显示更多模型费用" @click="costLimit += step">
            再显示 {{ Math.min(step, stats.costs.length - costLimit) }} 项
          </button>
        </div>
        <p class="note">按所选日期统计全部 Token 分项。固定时段仅影响 Agent 和模型排行。估算采用已知单价，实际金额以账单为准。</p>
      </template>
    </details>
  </div>
</template>

<style scoped>
.insights { position:relative; min-width:0; color:var(--txt-2); font-size:11px; border-top:1px solid var(--line); margin-top:5px; }
.usage-details,.cost-heading { scroll-margin-top:60px; }
button,summary { cursor:pointer; color:var(--acc); font-weight:600; }
button { padding:5px 6px; border-radius:6px; }
button:not(:disabled):hover { background:var(--acc-2); }
summary:focus-visible { outline:2px solid var(--acc); outline-offset:-2px; border-radius:6px; }
button:disabled { cursor:default; opacity:.5; }
summary { min-height:36px; list-style:none; color:var(--txt); font-size:12px; margin-right:80px; }
summary::-webkit-details-marker { display:none; }
summary:hover { color:var(--acc); }
summary svg { color:var(--txt-3); transform:rotate(-90deg); }
details[open] summary svg { transform:none; }
summary,.export-csv,h4,.stat,.paging { display:flex; align-items:center; gap:6px; }
.export-csv { position:absolute; top:5px; right:0; line-height:16px; }
p { line-height:1.5; margin:2px 0 6px; color:var(--txt-3); overflow-wrap:anywhere; }
.context { margin-top:0; }
h4 { justify-content:space-between; font-size:var(--fs-body); color:var(--txt); padding:7px 0; }
h4 span { font-size:var(--fs-label); font-weight:500; color:var(--txt-2); }
.cost-heading { margin-top:7px; padding-bottom:3px; }
.stat { min-height:28px; border-top:1px solid var(--line); line-height:1.45; padding:4px 0; }
.stat > span { flex:1; min-width:0; overflow-wrap:anywhere; }
.stat b { font-size:var(--fs-body); color:var(--txt); text-align:right; max-width:60%; overflow-wrap:anywhere; }
.stat i,small,.paging { font-size:var(--fs-label); font-style:normal; font-weight:400; color:var(--txt-3); }
.stat i { min-width:1.6em; text-align:center; }
.dot { display:inline-block; width:6px; height:6px; border-radius:2px; margin:0 6px 1px 0; }
small { display:block; }
.paging { border-top:1px solid var(--line); padding:3px 0; gap:2px; }
.paging span { margin-right:auto; }
.note { padding:8px 0; border-top:1px solid var(--line); margin:5px 0 0; font-size:var(--fs-label); }
@media (min-width:670px) {
  .insights { margin-top:0; border-top:none; }
  .context { border-top:1px solid var(--line); padding-top:7px; }
}
</style>
