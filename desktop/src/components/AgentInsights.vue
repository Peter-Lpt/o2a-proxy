<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { fmtNum } from "../format";
import { showToast } from "../stores/ui";
import type { LocalAgent } from "../stores/agentTimeline";
import { exportUsageCsv, usageDetails } from "../stores/agentExport";
import Icon from "./Icon.vue";

const props = defineProps<{
  sources: LocalAgent[];
  start: string;
  end: string;
  model: string;
  partial: boolean;
}>();
const open = ref(false);
const exporting = ref(false);
const sessionLimit = ref(6);
const costLimit = ref(6);
const range = computed(() => [props.start, props.end] as const);
// Grouping can involve a large number of sessions. Defer it until expanded.
const stats = computed(() => open.value ? usageDetails(props.sources, range.value, props.model) : null);
watch([() => props.sources, range, () => props.model], () => {
  sessionLimit.value = costLimit.value = 6;
});
function money(amount: number, currency: string) {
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
    <button class="export-csv" title="导出当前日期、Agent 和模型的每日用量，包含全部 Token 分项"
      :disabled="exporting || partial" @click="download"><Icon name="download" :size="12"/> {{ exporting ? '导出中…' : '导出 CSV' }}</button>
    <details class="usage-details" @toggle="open = ($event.target as HTMLDetailsElement).open">
      <summary>会话与费用排行</summary>
      <template v-if="stats">
        <p>{{ start }}{{ start === end ? '' : ' – ' + end }} · {{ model || "全部模型" }} · 含全部分项，固定趋势柱仅影响上方排行。</p>
        <h4>会话用量 <span>平均 {{ stats.average === null ? '未知' : fmtNum(Math.round(stats.average)) + ' Token' }}</span></h4>
        <p v-if="stats.unknownSessionTokens">{{ fmtNum(stats.unknownSessionTokens) }} Token 无法归属到会话。</p>
        <p v-if="!stats.sessions.length">缺少可归属的会话用量。</p>
        <div v-for="(row, index) in stats.sessions.slice(0,sessionLimit)" :key="row.kind + ':' + row.id" class="stat">
          <i>{{ index + 1 }}</i><span>{{ row.name }} · 会话 #{{ row.id + 1 }}</span>
          <b :title="row.tokens.toLocaleString() + ' Token'">{{ fmtNum(row.tokens) }}</b>
        </div>
        <button v-if="stats.sessions.length > sessionLimit" @click="sessionLimit += 20">再显示 {{ Math.min(20,stats.sessions.length - sessionLimit) }} 项</button>
        <h4>模型费用 <span>按币种分别排序</span></h4>
        <p>估算按已知单价计算，未折算为实际账单。无单价或计费依据的事件记为未知。</p>
        <p>免费 {{ stats.free }} 次 · 未知 {{ stats.unknown }} 次{{ stats.unknownGroups ? ' · 另有 ' + stats.unknownGroups + ' 组未知' : '' }}</p>
        <p v-if="!stats.costs.length">没有可排序的金额。</p>
        <div v-for="row in stats.costs.slice(0,costLimit)" :key="row.currency + ':' + row.model" class="stat">
          <span>{{ row.model }}</span>
          <b>
            <template v-if="row.estimated !== null">估算 {{ money(row.estimated, row.currency) }}</template>
            <small>实际 {{ row.actual === null ? '未知' : money(row.actual, row.currency) }}</small>
          </b>
        </div>
        <button v-if="stats.costs.length > costLimit" @click="costLimit += 20">查看更多费用</button>
      </template>
    </details>
  </div>
</template>

<style scoped>
.usage-details { scroll-margin-top:50px; }
.insights { border-block:1px solid var(--line); margin:4px 0; }
button,summary { cursor:pointer; color:var(--acc); font-weight:600; }
button { padding:6px 2px; }
button:disabled { cursor:default; opacity:.5; }
.export-csv { float:right; display:flex; align-items:center; gap:4px; padding:9px 2px; }
summary { padding:9px 0; color:var(--txt); }
p { line-height:1.55; margin:3px 0 6px; color:var(--txt-3); overflow-wrap:anywhere; }
h4,.stat { display:flex; align-items:center; justify-content:space-between; gap:8px; padding:6px 0; }
h4 { margin:6px 0 0; font-size:var(--fs-body); color:var(--txt); }
h4 span { font-weight:500; font-size:var(--fs-label); }
.stat { border-top:1px solid var(--line); }
.stat span { flex:1; min-width:0; overflow-wrap:anywhere; }
.stat b { color:var(--txt); text-align:right; max-width:60%; overflow-wrap:anywhere; }
.stat i,small { font-style:normal; font-weight:400; color:var(--txt-3); }
small { display:block; margin-top:3px; }
</style>
