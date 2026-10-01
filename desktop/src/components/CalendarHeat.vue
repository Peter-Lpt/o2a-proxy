<template>
  <div class="cal">
    <div class="cal-top">
      <button class="cal-nav" title="上一月" @click="shiftMonth(-1)">◀</button>
      <span class="cal-title">{{ view.year }}年{{ view.month + 1 }}月</span>
      <button class="cal-nav" title="下一月" @click="shiftMonth(1)">▶</button>
      <div class="cal-dim" role="group" aria-label="热力维度">
        <button class="cal-dim-btn" :class="{ active: dim === 'tokens' }" @click="dim = 'tokens'">Token</button>
        <button v-if="showCost" class="cal-dim-btn" :class="{ active: dim === 'cost' }" @click="dim = 'cost'">费用</button>
      </div>
      <span class="cal-legend"><i class="lg" style="opacity:0.15"></i><i class="lg" style="opacity:0.4"></i><i class="lg" style="opacity:0.65"></i><i class="lg" style="opacity:1"></i><span>少→多</span></span>
    </div>
    <div class="cal-body">
      <div class="cal-ops">
        <button class="cal-q" @click="$emit('quick', 'yesterday')">昨日</button>
        <button class="cal-q" @click="$emit('quick', '7d')">近7天</button>
        <button class="cal-q" @click="$emit('quick', '30d')">近30天</button>
      </div>
      <div class="cal-right">
        <div class="cal-dow">
          <span v-for="w in weeks" :key="w">{{ w }}</span>
        </div>
        <div class="cal-grid">
          <template v-for="(cell, i) in cells" :key="i">
            <span v-if="!cell" class="cal-cell cal-blank"></span>
            <button
              v-else
              class="cal-cell"
              :class="cellCls(cell)"
              :style="cell.style"
              :title="cell.title"
              :disabled="cell.disabled"
              @click="pick(cell.date)"
            ></button>
          </template>
        </div>
      </div>
      <!-- 右侧留白：父组件可通过 aside 插槽放模型占比图例（dim 随热力维度联动）
           无插槽内容时不渲染任何节点，布局与原来一致 -->
      <slot name="aside" :dim="dim" />
    </div>
    <!-- 口径说明：热力图数字跟随当前模型过滤与聚合作用域，和旁边 KPI/图表同源 -->
    <div class="cal-hint" :title="scopeHintTitle">{{ scopeHint }}</div>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { api } from "../api";
import { fmtNum } from "../format";

// model / via 与统计页其余卡片同口径：日历数字跟随当前模型过滤与聚合作用域。
// 取数在 Rust 侧完成过滤（不在这里按记录二次筛选），避免与 KPI 对不上。
const props = defineProps<{
  service: string;
  showCost?: boolean;
  model?: string;
  via?: string;
}>();
const emit = defineEmits<{
  select: [start: string, end: string];
  quick: [key: string];
}>();

// 卡片底部的口径说明：把当前生效的筛选写清楚，避免用户误以为热力图是全量
const scopeHint = computed(() => {
  const parts: string[] = [];
  if (props.via === "entry") parts.push("仅聚合入口流量");
  if (props.model) parts.push(`仅模型 ${props.model}`);
  return parts.length ? `口径跟随当前筛选：${parts.join(" · ")}` : "口径：全部流量 · 全部模型";
});
const scopeHintTitle = computed(
  () => `${scopeHint.value}（与上方 KPI、图表同一份过滤后的记录）`
);

const BLUE = [79, 140, 255]; // --blue
const DOWS = ["一", "二", "三", "四", "五", "六", "日"];

const daily = ref<Record<string, { requests: number; tokens: number; cost: number }>>({});
const start = ref<string | null>(null); // 区间起点
const end = ref<string | null>(null); // 区间终点
const dim = ref<"tokens" | "cost">("tokens"); // 热力维度：消耗 token / 费用
// 订阅制服务（无价格）时强制回到 token 维度
watch(
  () => props.showCost,
  (v) => {
    if (v === false) dim.value = "tokens";
  }
);
const view = ref<{ year: number; month: number }>({
  year: new Date().getFullYear(),
  month: new Date().getMonth(),
});

interface Cell {
  date: string;
  requests: number;
  tokens: number;
  cost: number;
  disabled: boolean;
  style: string;
  title: string;
}
const cells = ref<(Cell | null)[]>([]);
const weeks = DOWS;

function toISO(d: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}
function startOfDay(d: Date): Date {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate());
}

// 当月月历格子（周一开头，不足 7 的倍数用空位补齐），热力色按当前维度分档
function buildCells() {
  const { year, month } = view.value;
  const first = new Date(year, month, 1);
  const daysInMonth = new Date(year, month + 1, 0).getDate();
  const lead = (first.getDay() + 6) % 7; // 周一=0 的偏移
  const total = Math.ceil((lead + daysInMonth) / 7) * 7;
  const today = startOfDay(new Date());
  const vals = Object.values(daily.value);
  const maxTok = Math.max(1, ...vals.map((v) => v.tokens));
  const maxCost = Math.max(1e-6, ...vals.map((v) => v.cost));
  const arr: (Cell | null)[] = [];
  for (let i = 0; i < total; i++) {
    if (i < lead) {
      arr.push(null);
      continue;
    }
    const day = i - lead + 1;
    const d = new Date(year, month, day);
    const date = toISO(d);
    const disabled = d.getTime() > today.getTime();
    const info = daily.value[date] || { requests: 0, tokens: 0, cost: 0 };
    const reqTitle = info.requests > 0 ? ` · ${info.requests} 次` : " · 无请求";
    const tokTitle = info.tokens > 0 ? ` · ${fmtNum(info.tokens)} tok` : "";
    const costTitle = props.showCost !== false && info.cost > 0 ? ` · ¥${info.cost.toFixed(4)}` : "";
    arr.push({
      date,
      requests: info.requests,
      tokens: info.tokens,
      cost: info.cost,
      disabled,
      style: disabled ? "" : heatStyle(info, maxTok, maxCost),
      title: `${date}${tokTitle}${reqTitle}${costTitle}`,
    });
  }
  cells.value = arr;
}

// 热力色：0 → 弱底；>0 按相对最大值分档深浅（token / 费用两套归一化）
function heatStyle(
  info: { tokens: number; cost: number },
  maxTok: number,
  maxCost: number
): string {
  const v = dim.value === "cost" ? info.cost : info.tokens;
  const max = dim.value === "cost" ? maxCost : maxTok;
  if (v <= 0) return `background: rgba(${BLUE[0]},${BLUE[1]},${BLUE[2]},0.07)`;
  const t = max > 0 ? v / max : 0;
  const a = 0.2 + t * 0.8;
  return `background: rgba(${BLUE[0]},${BLUE[1]},${BLUE[2]},${a.toFixed(2)})`;
}

// 选中样式：今天细描边，起点/终点粗描边，区间内格子内边框高亮
function isInRange(date: string): boolean {
  if (!start.value || !end.value) return false;
  return date >= start.value && date <= end.value;
}
function cellCls(cell: Cell): Record<string, boolean> {
  return {
    "cal-today": !cell.disabled && cell.date === toISO(startOfDay(new Date())),
    "cal-in-range": !cell.disabled && isInRange(cell.date),
    "cal-end": !cell.disabled && (cell.date === start.value || cell.date === end.value),
    "cal-future": cell.disabled,
  };
}

// 点选：无选择或已有完整区间 → 重新开始；仅有起点且点击同一天 → 单选该天
// （起止同天的一次性选中）；否则 → 点终点生效（面板保持打开可微调）
function pick(date: string) {
  if (!start.value || (start.value && end.value)) {
    start.value = date;
    end.value = null;
    return;
  }
  if (date === start.value) {
    const s = start.value;
    end.value = s;
    emit("select", s, s);
    return;
  }
  const [a, b] = [start.value, date].sort();
  start.value = a;
  end.value = b;
  emit("select", a, b);
}

// 翻月：已有完整区间则清空；只有起点则保留（支持跨月继续选终点）；不越过当前月
function shiftMonth(delta: number) {
  const { year, month } = view.value;
  const nm = month + delta;
  const ny = year + Math.floor(nm / 12);
  const nmonth = ((nm % 12) + 12) % 12;
  const now = new Date();
  if (ny > now.getFullYear() || (ny === now.getFullYear() && nmonth > now.getMonth())) {
    return;
  }
  view.value = { year: ny, month: nmonth };
  if (end.value) {
    start.value = null;
    end.value = null;
  }
  load();
}

async function load() {
  // 先把当月格子铺出来（无数据时为空态）：日历打开、翻月、切服务时
  // 左侧不再空白，也不会残留上个月的格子，数据到了再上色。
  buildCells();
  try {
    const { year, month } = view.value;
    const first = toISO(new Date(year, month, 1));
    const last = toISO(new Date(year, month + 1, 0));
    const d = await api.getDaily(
      props.service,
      first,
      last,
      props.model || undefined,
      props.via || undefined
    );
    const map: Record<string, { requests: number; tokens: number; cost: number }> = {};
    (d?.daily || []).forEach((x: any) => {
      map[x.date] = {
        requests: Number(x.requests || 0),
        tokens: Number(x.tokens || 0),
        cost: Number(x.cost || 0),
      };
    });
    daily.value = map;
    buildCells();
  } catch (_) {
    daily.value = {};
  }
}

// 维度切换：重算热力色（数据已加载，无需重新请求）
watch(dim, () => buildCells());

onMounted(() => {
  load();
});
// 服务切换时刷新热力图并重置选择
watch(
  () => props.service,
  () => {
    start.value = null;
    end.value = null;
    load();
  }
);
// 模型过滤 / 聚合作用域变化时重新取数：热力图必须跟着整页口径走
// （保留当前点选区间，只刷新数值）
watch(
  () => [props.model, props.via],
  () => {
    load();
  }
);
</script>

<style scoped>
.cal {
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding: 8px 10px 9px;
  background: var(--bg2);
  border: 1px solid var(--border-soft);
  border-radius: 10px;
  margin: 0 0 9px;
}
.cal-top {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
}
.cal-nav {
  width: 16px;
  height: 16px;
  font-size: 8px;
  line-height: 1;
  color: var(--muted);
  background: transparent;
  border: 1px solid var(--border-soft);
  border-radius: 4px;
  transition: all 0.15s;
  padding: 0;
}
.cal-nav:hover {
  border-color: var(--blue);
  color: var(--text);
}
.cal-title {
  font-size: 10.5px;
  font-weight: 600;
  color: var(--text);
  min-width: 62px;
  text-align: center;
}
.cal-dim {
  display: inline-flex;
  margin-left: 4px;
  border: 1px solid var(--border-soft);
  border-radius: 6px;
  overflow: hidden;
}
.cal-dim-btn {
  padding: 2px 7px;
  font-size: 9.5px;
  color: var(--muted);
  background: transparent;
  transition: all 0.15s;
}
.cal-dim-btn + .cal-dim-btn {
  border-left: 1px solid var(--border-soft);
}
.cal-dim-btn:hover {
  color: var(--text);
}
.cal-dim-btn.active {
  background: var(--blue-dim);
  color: var(--blue);
  font-weight: 600;
}
.cal-legend {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  margin-left: auto;
  font-size: 8.5px;
  color: var(--muted);
}
.cal-legend .lg {
  display: inline-block;
  width: 7px;
  height: 7px;
  border-radius: 1.5px;
  background: rgb(79, 140, 255);
}
/* 左右布局：左侧操作列 + 右侧月历，无背景直接融入卡片 */
.cal-body {
  display: flex;
  gap: 12px;
  align-items: flex-start;
}
.cal-ops {
  flex: none;
  width: 70px;
  display: flex;
  flex-direction: column;
  justify-content: center;
  gap: 5px;
  padding-top: 12px; /* 与星期行底部对齐 */
}
.cal-q {
  padding: 5px 0;
  font-size: 10.5px;
  color: var(--muted);
  background: transparent;
  border: 1px solid var(--border-soft);
  border-radius: 6px;
  transition: all 0.15s;
}
.cal-q:hover {
  border-color: var(--blue);
  color: var(--text);
  background: var(--blue-dim);
}
.cal-right {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
}
.cal-dow {
  display: grid;
  grid-template-columns: repeat(7, 16px);
  gap: 2px;
  margin-bottom: 2px;
}
.cal-hint {
  margin-top: 3px;
  font-size: 8.5px;
  color: var(--muted-2);
  text-align: center;
}
.cal-dow span {
  height: 12px;
  line-height: 12px;
  font-size: 8.5px;
  color: var(--muted-2);
  text-align: center;
}
.cal-grid {
  display: grid;
  grid-template-columns: repeat(7, 16px);
  gap: 2px;
}
.cal-cell {
  width: 16px;
  height: 16px;
  border: none;
  border-radius: 2.5px;
  padding: 0;
  cursor: pointer;
  transition: filter 0.1s;
}
.cal-cell:hover {
  filter: brightness(1.15);
}
.cal-blank {
  visibility: hidden;
}
.cal-cell.cal-future {
  cursor: default;
  visibility: hidden;
}
.cal-cell.cal-today {
  outline: 1px solid var(--blue);
  outline-offset: 0;
}
/* 选中区间：端点粗描边，区间内格子内边框高亮 */
.cal-cell.cal-in-range {
  box-shadow: inset 0 0 0 1.5px rgba(79, 140, 255, 0.9);
}
.cal-cell.cal-end {
  outline: 2px solid var(--blue);
  outline-offset: 0;
  box-shadow: inset 0 0 0 1.5px rgba(79, 140, 255, 0.9);
}
</style>
