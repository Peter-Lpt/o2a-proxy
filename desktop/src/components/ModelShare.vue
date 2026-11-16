<template>
  <div v-if="slices.length > 1" class="ms">
    <div class="ms-ring-wrap">
      <svg :width="SIZE" :height="SIZE" :viewBox="`0 0 ${SIZE} ${SIZE}`" role="img" :aria-label="ariaLabel">
        <!-- 底环：占比不足/总数极小时仍能看到环的轮廓 -->
        <circle class="ms-track" :cx="CENTER" :cy="CENTER" :r="RADIUS" :stroke-width="STROKE" fill="none" />
        <g :transform="`rotate(-90 ${CENTER} ${CENTER})`">
          <circle
            v-for="s in slices"
            :key="s.key"
            class="ms-seg"
            :class="[s.cls, { dim: hover !== null && hover !== s, on: hover === s }]"
            :cx="CENTER"
            :cy="CENTER"
            :r="RADIUS"
            fill="none"
            :stroke-width="STROKE"
            :stroke-dasharray="s.dash"
            :stroke-dashoffset="s.offset"
            @mouseenter="hoverKey = s.key"
            @mouseleave="hoverKey = null"
          />
        </g>
      </svg>
      <!-- 环心：常态是区间总量，悬浮某段时切成该模型自己的数值与占比 -->
      <div class="ms-center">
        <b>{{ hover ? hover.valueText : totalText }}</b>
        <span>{{ hover ? hover.pctText + "%" : metricLabel }}</span>
      </div>
    </div>
    <!-- 只留占比最大的那个：颜色与环上第一段一致，一眼对上谁是大头 -->
    <div class="ms-top">
      <i class="ms-dot" :class="top.cls"></i>
      <span class="ms-name">{{ top.name }}</span>
      <span class="ms-pct">{{ top.pctText }}%</span>
    </div>
    <!-- 悬浮明细：每个模型各自的消耗与占比（口径同环），悬浮哪一行就高亮哪一段 -->
    <div class="ms-tip">
      <div class="ms-tip-card">
        <div class="ms-tip-head">
          <span>按模型 {{ metricLabel }}</span>
          <span>命中 {{ hitText }}</span>
        </div>
        <div
          v-for="s in slices"
          :key="s.key"
          class="ms-tip-row"
          :class="{ on: hover === s }"
          @mouseenter="hoverKey = s.key"
          @mouseleave="hoverKey = null"
        >
          <i class="ms-dot" :class="s.cls"></i>
          <span class="ms-tip-name">{{ s.name }}</span>
          <span class="ms-tip-val">{{ s.valueText }}</span>
          <span class="ms-tip-pct">{{ s.pctText }}%</span>
        </div>
        <div class="ms-tip-foot">
          <span>合计 {{ totalText }}<template v-if="dim !== 'cost'"> tok</template></span>
          <span v-if="dim === 'cost'">{{ fmtNum(totalTokens) }} tok</span>
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
// 范围卡片右侧的模型占比图例：按当前区间 + 服务 + 模型过滤后的 byModel 聚合，
// 画一个环形图，只标出占比最大的模型（其余只体现在环的分段上），
// 悬浮时展开每个模型各自的消耗明细，并高亮对应的扇区/图例行，常态不占额外高度。
// 口径跟随日历头部的「请求 / 费用」维度切换（dim 由 CalendarHeat 通过插槽传入），
// 与热力图同源，用户切一次两处同时变。
// 只有 1 个模型时不渲染（占比恒 100%，无信息量），日历自动回到居中。
import { computed, ref } from "vue";
import { fmtCost, fmtNum } from "../format";

const SIZE = 56;
const STROKE = 8;
const CENTER = SIZE / 2;
const RADIUS = CENTER - STROKE / 2;
const CIRC = 2 * Math.PI * RADIUS;
const GAP = 1.5; // 相邻扇区间隙（弧长像素），避免同色段粘连
const TOP_N = 4; // 前 N 个模型单独成段，其余合并为「其他」
const CLS = ["c0", "c1", "c2", "c3"];

const props = withDefaults(defineProps<{ models?: any[]; dim?: "tokens" | "cost" }>(), {
  models: () => [],
  dim: "tokens",
});

interface Slice {
  key: string;
  name: string;
  cls: string;
  pctText: string;
  valueText: string;
  dash: string;
  offset: string;
}

// 悬浮定位用 key 而不是下标：切换请求/费用维度会让分段数量变化，下标会错位
const hoverKey = ref<string | null>(null);

// token 口径与顶部 KPI 一致：input + cache_read + output（不含 cache_write）
function tokensOf(m: any): number {
  return Number(m?.input || 0) + Number(m?.read || 0) + Number(m?.output || 0);
}
function valueOf(m: any): number {
  return props.dim === "cost" ? Number(m?.cost || 0) : tokensOf(m);
}
function valueText(v: number): string {
  return props.dim === "cost" ? "¥" + fmtCost(v) : fmtNum(v);
}
// 占比文案：不足 1% 保留一位小数（否则尾部小模型会一律显示 0%，等于没信息）
function pctText(frac: number): string {
  const p = frac * 100;
  return p < 1 ? p.toFixed(1) : String(Math.round(p));
}

const rows = computed(() =>
  (props.models || [])
    .map((m: any) => ({ model: String(m?.model || "unknown"), value: valueOf(m), raw: m }))
    .filter((x) => x.value > 0)
    .sort((a, b) => b.value - a.value)
);

const total = computed(() => rows.value.reduce((a, x) => a + x.value, 0));
const totalText = computed(() => valueText(total.value));
const metricLabel = computed(() => (props.dim === "cost" ? "费用" : "Token"));

const slices = computed<Slice[]>(() => {
  const list = rows.value;
  const tot = total.value;
  if (!tot || list.length < 2) return [];
  const items = list
    .slice(0, TOP_N)
    .map((x) => ({ name: x.model, value: x.value, other: false }));
  const rest = list.slice(TOP_N);
  if (rest.length) {
    items.push({
      name: `其他（${rest.length} 个）`,
      value: rest.reduce((a, x) => a + x.value, 0),
      other: true,
    });
  }
  let acc = 0;
  return items.map((it, i) => {
    const frac = it.value / tot;
    const len = Math.max(frac * CIRC - GAP, 0.8);
    const s: Slice = {
      key: `slice-${i}`,
      name: it.name,
      cls: it.other ? "other" : CLS[i % CLS.length],
      pctText: pctText(frac),
      valueText: valueText(it.value),
      dash: `${len.toFixed(2)} ${(CIRC - len).toFixed(2)}`,
      offset: (-acc * CIRC).toFixed(2),
    };
    acc += frac;
    return s;
  });
});

const hover = computed(() => slices.value.find((s) => s.key === hoverKey.value) || null);

// 最大那一个（slices 非空时必有值）；用占位对象兜住类型，避免模板里判空
const EMPTY_SLICE: Slice = {
  key: "",
  name: "",
  cls: "",
  pctText: "",
  valueText: "",
  dash: "",
  offset: "",
};
const top = computed(() => slices.value[0] || EMPTY_SLICE);

// 悬浮明细页脚：token 口径下“合计”本身就是 token，不再重复一行；
// 费用口径下额外给出 token 总量（两个口径在同一个卡里都看得到）。
// 命中率 = read / (read + input)，与顶部「命中率」KPI 同口径。
const totalTokens = computed(() => rows.value.reduce((a, x) => a + tokensOf(x.raw), 0));
const hitText = computed(() => {
  const read = rows.value.reduce((a, x) => a + Number(x.raw.read || 0), 0);
  const input = rows.value.reduce((a, x) => a + Number(x.raw.input || 0), 0);
  const denom = read + input;
  return denom > 0 ? ((read / denom) * 100).toFixed(0) + "%" : "—";
});

const ariaLabel = computed(
  () => `模型占比：${slices.value.map((s) => `${s.name} ${s.pctText}%`).join("，")}`
);
</script>

<style scoped>
.ms {
  flex: none;
  width: 104px;
  /* 在月历网格内垂直居中（不是整列居中）：
     margin-top = 星期行高度（12px 行 + 2px 间距），让环的重心与月历格子的重心对齐 */
  align-self: center;
  margin-top: 14px;
  position: relative; /* 悬浮明细的定位锚点 */
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
}
.ms-top {
  display: flex;
  align-items: center;
  gap: 4px;
  width: 100%;
  font-size: var(--fs-fine);
  line-height: 12px;
}
.ms-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono);
  color: var(--txt);
}
.ms-pct {
  flex: none;
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt-2);
  font-variant-numeric: tabular-nums;
}
.ms-ring-wrap {
  position: relative;
  width: 56px;
  height: 56px;
}
.ms-track,
.ms-seg {
  stroke-linecap: butt;
}
.ms-track {
  stroke: var(--line);
}
.ms-seg {
  transition: opacity 0.12s ease;
}
/* 悬浮时只留当前段，其余压暗，一眼看出是哪一块 */
.ms-seg.dim {
  opacity: 0.22;
}
/* 色板复用主题变量：深浅两套主题下对比度都够，不新增硬编码颜色 */
.ms-seg.c0,
.ms-dot.c0 {
  stroke: var(--acc);
  background: var(--acc);
}
.ms-seg.c1,
.ms-dot.c1 {
  stroke: var(--ok);
  background: var(--ok);
}
.ms-seg.c2,
.ms-dot.c2 {
  stroke: var(--warn);
  background: var(--warn);
}
.ms-seg.c3,
.ms-dot.c3 {
  stroke: var(--c-write);
  background: var(--c-write);
}
.ms-seg.other,
.ms-dot.other {
  stroke: var(--txt-3);
  background: var(--txt-3);
}
.ms-center {
  position: absolute;
  inset: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 1px;
  pointer-events: none;
}
.ms-center b {
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  font-weight: 700;
  color: var(--txt);
  line-height: 1;
}
.ms-center span {
  font-size: var(--fs-fine);
  color: var(--txt-3);
  line-height: 1;
}
.ms-dot {
  flex: none;
  width: 5px;
  height: 5px;
  border-radius: 1.5px;
}
.ms-tip {
  position: absolute;
  top: 100%;
  right: 0;
  /* 透明 padding 当作鼠标从环移到明细卡上的过桥，避免中间断开导致闪一下 */
  padding-top: 5px;
  opacity: 0;
  visibility: hidden;
  transition: opacity 0.12s ease;
  z-index: 3;
}
.ms:hover .ms-tip {
  opacity: 1;
  visibility: visible;
}
.ms-tip-card {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 6px 8px 5px;
  background: var(--ink-2);
  border: 1px solid var(--line-2);
  border-radius: 8px;
  box-shadow: var(--shadow);
}
.ms-tip-head,
.ms-tip-foot {
  display: flex;
  justify-content: space-between;
  gap: 10px;
  font-size: var(--fs-fine);
  color: var(--txt-3);
  font-family: var(--font-mono);
}
.ms-tip-head {
  padding-bottom: 3px;
  border-bottom: 1px solid var(--line);
}
.ms-tip-foot {
  padding-top: 3px;
  border-top: 1px solid var(--line);
}
.ms-tip-row {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 1px 3px;
  margin: 0 -3px;
  border-radius: 4px;
  font-size: var(--fs-fine);
  line-height: 12px;
  transition: background 0.12s ease;
}
.ms-tip-row.on {
  background: var(--acc-2);
}
.ms-tip-name {
  flex: 1;
  min-width: 0;
  max-width: 96px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono);
  color: var(--txt);
}
.ms-tip-val {
  flex: none;
  font-family: var(--font-mono);
  color: var(--txt);
  font-variant-numeric: tabular-nums;
}
.ms-tip-pct {
  flex: none;
  min-width: 20px;
  text-align: right;
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt-2);
  font-variant-numeric: tabular-nums;
}
</style>