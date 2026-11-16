<template>
  <div class="quota-card">
    <!-- 头部就是账目行的第一格：账号名 + 来源 tag，不再额外写「额度」两个字
         （外层 slab 标题已经说了这是订阅额度）。 -->
    <div class="quota-head">
      <span class="quota-title">{{ name || "额度" }}</span>
      <span class="quota-adapter">{{ snap.adapterId }}</span>
      <span v-if="snap.stale" class="quota-stale">额度数据可能滞后</span>
    </div>

    <!-- 纯订阅：有 plan 无 windows → 「已包含在你的套餐内」 -->
    <div v-if="!windows.length" class="quota-included">
      {{ snap.plan ? "已包含在你的套餐内" : "暂无额度数据" }}
    </div>

    <!-- 一个窗口 = 一行：左=窗口名，右上=已用/上限（真正要看的数字），
         下面是 4px 进度条，脚注再补百分比与重置时间。 -->
    <div v-for="(w, i) in windows" :key="i" class="quota-window">
      <div class="quota-row">
        <span class="quota-kind">{{ kindLabel(w) }}</span>
        <span class="quota-val">{{ usedText(w) }}</span>
      </div>
      <div
        class="quota-bar"
        role="progressbar"
        :aria-label="kindLabel(w) + ' 用量'"
        aria-valuemin="0"
        aria-valuemax="100"
        :aria-valuenow="w.pct == null ? undefined : Math.round(Math.min(100, Math.max(0, w.pct)))"
        :aria-valuetext="usedText(w)"
      >
        <div class="quota-bar-in" :class="pctClass(w)" :style="{ width: barWidth(w) }"></div>
      </div>
      <div class="quota-row quota-sub">
        <!-- 脚注不再重复窗口名（上一行刚写过），只留百分比 + 重置时间 -->
        <span class="quota-pct" :class="pctClass(w)">{{ pctText(w) }}</span>
        <span v-if="w.reset_at" :title="w.reset_at">重置 {{ shortTime(w.reset_at) }}</span>
      </div>
    </div>

    <div v-if="snap.plan" class="quota-plan">
      {{ snap.plan.name || "套餐" }}
      <template v-if="snap.plan.included">
        · 包含 {{ fmtN(snap.plan.included.amount) }} {{ unitLabel(snap.plan.included.unit) }}
      </template>
    </div>
  </div>
</template>

<script setup lang="ts">
//  前端隔离：本组件只认 QuotaSnapshot，不知道任何供应商细节。
// 多窗口时进度条并列展示；每个窗口按自身 pct 上色（>90% crit 红、>80% warn 琥珀）。
import { computed } from "vue";

interface QuotaWindow {
  kind: string;
  unit: string;
  used: number;
  limit: number | null;
  reset_at: string | null;
  pct: number | null;
  value_label?: string;
}
interface QuotaSnapshot {
  adapterId: string;
  scope: string;
  source: string;
  fetched_at: string;
  stale: boolean;
  windows: QuotaWindow[];
  plan: { name?: string; included?: { unit: string; amount: number } } | null;
}

const props = defineProps<{ snapshot: QuotaSnapshot | null; name?: string }>();

const snap = computed<QuotaSnapshot>(() =>
  props.snapshot || {
    adapterId: "", scope: "account", source: "", fetched_at: "",
    stale: false, windows: [], plan: null,
  }
);
const windows = computed(() => snap.value.windows);

function kindLabel(w: QuotaWindow): string {
  return {
    rolling: "5h 滚动",
    weekly: "本周",
    monthly: "本月",
    day: "今日",
    week: "本周",
    month: "本月",
    credits: "余额",
  }[w.kind] || w.kind;
}
function unitLabel(unit: string): string {
  return { requests: "次", tokens: "tokens", percent: "%", usd: "USD" }[unit] || unit;
}
function pctText(w: QuotaWindow): string {
  if (w.pct == null) return w.value_label || "";
  return Math.round(w.pct) + "%";
}
function usedText(w: QuotaWindow): string {
  if (w.value_label) return w.unit === "usd" && w.kind === "credits" ? `${w.value_label} 可用` : w.value_label;
  const used = fmtN(w.used);
  if (w.unit === "percent") {
    if (w.limit != null) return `${fmtN(w.used)}% / ${fmtN(w.limit)}%`;
    return `已用 ${used}%`;
  }
  if (w.limit != null) return `${used} / ${fmtN(w.limit)} ${unitLabel(w.unit)}`;
  return `已用 ${used} ${unitLabel(w.unit)}`;
}
function fmtN(n: number): string {
  return n >= 1_000_000 ? (n / 1_000_000).toFixed(1) + "M" : n >= 1000 ? (n / 1000).toFixed(1) + "K" : String(Math.round(n));
}
function shortTime(ts: string): string {
  return ts ? ts.slice(5, 16).replace("T", " ") : "";
}
function barWidth(w: QuotaWindow): string {
  if (w.pct == null) return w.used > 0 ? "8%" : "0%";
  return Math.min(100, Math.max(2, w.pct)) + "%";
}
function pctClass(w: QuotaWindow): string {
  if (w.pct == null) return "";
  if (w.pct > 90) return "crit";
  if (w.pct > 80) return "warn";
  return "";
}
</script>

<style scoped>
/* 一个窗口 = 一组「名称行 / 4px 进度条 / 等宽脚注」，
   不套卡片边框——外层 slab 已经是板块，再套一层框就是 README 说的「卡片汤」。
   进度条只 4px：额度是「还剩多少」的粗细参考，不是要抢戏的主角。 */
.quota-card {
  display: flex;
  flex-direction: column;
  gap: 9px;
  padding: 2px 0 0;
}
.quota-head {
  display: flex;
  align-items: center;
  gap: 6px;
}
.quota-title {
  font-weight: 600;
  font-size: var(--fs-body);
  color: var(--txt);
}
.quota-adapter {
  font-size: var(--fs-fine);
  font-family: var(--font-mono);
  color: var(--txt-3);
  background: var(--ink-3);
  border-radius: var(--r-xs);
  padding: 0 5px;
  line-height: 15px;
}
.quota-stale {
  font-size: var(--fs-fine);
  color: var(--warn);
}
.quota-included {
  font-size: var(--fs-label);
  color: var(--txt-3);
}
.quota-window {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.quota-row {
  display: flex;
  justify-content: space-between;
  align-items: baseline;
  gap: 8px;
  font-size: var(--fs-label);
}
.quota-kind {
  color: var(--txt-2);
}
.quota-val {
  font-family: var(--font-mono);
  font-variant-numeric: tabular-nums;
  font-size: var(--fs-body);
  color: var(--txt);
  font-weight: 600;
}
.quota-pct {
  font-family: var(--font-mono);
  font-variant-numeric: tabular-nums;
  color: var(--txt-3);
}
.quota-pct.warn {
  color: var(--warn);
}
.quota-pct.crit {
  color: var(--err);
}
.quota-bar {
  height: 4px;
  border-radius: 2px;
  background: var(--ink-3);
  overflow: hidden;
}
.quota-bar-in {
  height: 100%;
  border-radius: 2px;
  background: var(--acc);
  transition: width 0.4s ease;
}
.quota-bar-in.warn {
  background: var(--warn);
}
.quota-bar-in.crit {
  background: var(--err);
}
/* 脚注：已用/重置这条是等宽小字，和统计页其他角注保持同一档 */
.quota-sub {
  font-size: var(--fs-fine);
  font-family: var(--font-mono);
  color: var(--txt-3);
  font-variant-numeric: tabular-nums;
}
.quota-plan {
  font-size: var(--fs-fine);
  color: var(--txt-3);
  border-top: 1px solid var(--line);
  padding-top: 6px;
}
</style>
