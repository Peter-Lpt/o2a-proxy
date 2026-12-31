<template>
  <div ref="rootEl" class="slv">
    <!-- 工具条：搜索 / 状态筛选 / 批量选择（列表变长后没有它基本不可用） -->
    <div class="slv-tools">
      <label class="slv-search">
        <Icon name="search" :size="12" />
        <input
          ref="searchEl"
          v-model="q"
          type="search"
          class="slv-search-input"
          placeholder="搜索服务名 / 账号 / 模型"
          aria-label="搜索服务"
          @keydown.esc.prevent="q = ''"
        />
        <button v-if="q" class="slv-x" title="清空搜索" aria-label="清空搜索" @click="q = ''">
          <Icon name="x" :size="10" />
        </button>
      </label>
      <div class="slv-filters" role="group" aria-label="按运行状态筛选">
        <button
          v-for="f in FILTERS"
          :key="f.key"
          class="slv-filter"
          :class="{ on: filter === f.key }"
          :aria-pressed="filter === f.key"
          @click="filter = f.key"
        >{{ f.label }}<em class="slv-fcount">{{ countOf(f.key) }}</em></button>
      </div>
      <button
        class="slv-batch-btn"
        :class="{ on: batch }"
        :aria-pressed="batch"
        :title="batch ? '退出批量操作' : '批量选择'"
        @click="toggleBatch"
      >
        <Icon name="check" :size="12" /><span>批量</span>
      </button>
    </div>

    <!-- 批量操作条 -->
    <div v-if="batch" class="slv-bulkbar" role="region" aria-label="批量操作">
      <label class="slv-bulk-all">
        <input
          type="checkbox"
          :checked="allPicked"
          :indeterminate.prop="somePicked && !allPicked"
          aria-label="全选可见服务"
          @change="pickAll(($event.target as HTMLInputElement).checked)"
        />
        <span>已选 {{ picked.length }} / {{ shown.length }}</span>
      </label>
      <!-- 破坏性动作与其它动作之间隔一根竖线（按钮规则第 3 条） -->
      <span class="slv-bulk-acts">
        <button class="btn btn-sm" :disabled="!picked.length" @click="emitBatch('batch-start')">启动</button>
        <button class="btn btn-sm" :disabled="!picked.length" @click="emitBatch('batch-stop')">停止</button>
        <span class="sep-v"></span>
        <button class="btn btn-sm btn-danger" :disabled="!picked.length" @click="emitBatch('batch-remove')">删除</button>
      </span>
    </div>

    <TransitionGroup tag="div" class="slv-rows" name="slvrow" :class="{ dragging: !!dragId }" appear>
      <div
        v-for="(r, i) in shown"
        :key="r.id"
        class="slv-row"
        :class="{ off: !r.running, dragging: dragId === r.id }"
        :style="{ '--i': Math.min(i, 12) }"
        :data-id="r.id"
        tabindex="0"
        @click="onRowClick(r.id)"
        @keydown.enter.prevent="$emit('open', r.id)"
        @keydown.up.prevent="focusRow(i - 1)"
        @keydown.down.prevent="focusRow(i + 1)"
      >
        <label v-if="batch" class="slv-pick" @click.stop @pointerdown.stop>
          <input
            type="checkbox"
            :checked="picked.includes(r.id)"
            :aria-label="'选择 ' + r.comment"
            @change="togglePick(r.id)"
          />
        </label>
        <span
          class="slv-grip"
          :class="{ ghost: r.pinned || dragLocked }"
          :title="r.pinned ? '固定行（不参与排序）' : dragLocked ? '清除搜索/筛选后可拖动排序' : '拖动调整顺序'"
          @pointerdown="r.pinned || dragLocked ? undefined : onDragStart($event, r.id)"
        >
          <Icon name="grip" :size="12" />
        </span>
        <span class="dot" :class="{ on: r.running, busy: r.busy }"></span>
        <!-- 两行账目：第一行=身份（名称 + 端口徽章 + 状态徽章），第二行=归属（账号 · 模型）。
             端口是服务在面板里唯一的身份标识，做成徽章；账号/模型弱一档，等宽小字。 -->
        <span class="slv-main">
          <span class="slv-l1">
            <span class="slv-name" :title="r.comment">{{ r.comment }}</span>
            <span class="port" :title="'监听端口 :' + r.port">:{{ r.port }}</span>
            <span v-if="r.running" class="tag ok">运行中</span>
          </span>
          <span class="slv-l2">
            <span class="slv-acct" :title="r.accountLabel">{{ r.accountLabel }}</span>
            <span class="slv-sep"></span>
            <span class="slv-model" :class="{ empty: !r.model }" :title="r.model || '未配置模型'">{{ r.model || "未配置模型" }}</span>
          </span>
        </span>
        <span class="slv-acts" @click.stop>
          <button class="icon-btn slv-power" :class="{ on: r.running }" :title="r.running ? '停止' : '启动'" @click="$emit('toggle', r.id)">
            <Icon :name="r.running ? 'stop' : 'play'" :size="11" />
          </button>
          <!-- 构造行（聚合，pinned）：没有克隆/删除语义，直接不渲染按钮（后端会拒绝）。
               复制/删除默认收起（宽度 0），悬停或键盘聚焦行时才展开——一行两个以上常驻按钮会把列表变成按钮墙。 -->
          <span v-if="!r.pinned" class="slv-more">
            <button class="icon-btn" title="克隆" @click="$emit('clone', r.id)"><Icon name="copy" :size="11" /></button>
            <button class="icon-btn slv-del" title="删除" @click="$emit('remove', r.id)"><Icon name="trash" :size="11" /></button>
          </span>
        </span>
      </div>
    </TransitionGroup>
    <!-- 空态两套话术：筛不到 ≠ 还没有。前者要说明怎么退回来，后者要说明怎么开始。 -->
    <div v-if="!shown.length" class="empty-tip">
      <template v-if="rows.length">
        <b>没有匹配的服务</b>
        <span>试试服务名、端口或账号名</span>
        <button v-if="q || filter !== 'all'" class="link-btn" @click="resetQuery">清除筛选</button>
      </template>
      <template v-else>
        <b>还没有任何服务</b>
        <span>用顶部「+」新建一个，或从「更多 → 导入配置」搬一份进来</span>
      </template>
    </div>
  </div>
</template>

<script setup lang="ts">
//  服务列表视图：服务多起来之后，光有行是不够的。
//   1) 工具条：搜索（服务名 / 账号 / 模型 / 端口）+ 运行状态筛选 + 批量选择；
//   2) 行内操作：状态灯 / 名称 / 端口 / 模型 / 启停·克隆·删除，点击行进入配置页；
//   3) 拖动 ⠿ 调整服务顺序：指针拖拽 + TransitionGroup FLIP 平滑换位。
//      每越一格 emit('reorder')，由父组件按新顺序重排 cfg.services；松手 emit('reorderEnd')
//      触发父组件直接保存（顺序属于配置本体，无需再到配置页手动保存）。
// 搜索/筛选只影响「显示」，不改变 cfg 顺序；批量操作按 id 集合上抛，由父组件统一执行。
import { computed, onUnmounted, ref } from "vue";
import Icon from "./Icon.vue";

export interface ServiceRow {
  id: string;
  comment: string;
  accountLabel: string;
  api: string;
  model: string;
  port: number | string;
  host: string;
  running: boolean;
  busy: boolean;
  pinned?: boolean; // 构造出来的行（如聚合）：不参与拖动排序
}

const props = defineProps<{ services: ServiceRow[] }>();
const emit = defineEmits<{
  (e: "open", id: string): void;
  (e: "toggle", id: string): void;
  (e: "clone", id: string): void;
  (e: "remove", id: string): void;
  (e: "reorder", ids: string[]): void;
  (e: "reorderEnd"): void;
  (e: "batch-start", ids: string[]): void;
  (e: "batch-stop", ids: string[]): void;
  (e: "batch-remove", ids: string[]): void;
}>();

const rows = computed(() => props.services);

// ---------- 搜索 / 筛选 ----------
const q = ref("");
const searchEl = ref<HTMLInputElement | null>(null);
type FilterKey = "all" | "running" | "stopped";
const FILTERS: { key: FilterKey; label: string }[] = [
  { key: "all", label: "全部" },
  { key: "running", label: "运行中" },
  { key: "stopped", label: "已停止" },
];
const filter = ref<FilterKey>("all");

function hay(r: ServiceRow): string {
  return [r.comment, r.accountLabel, r.model, r.api, r.port].join(" ").toLowerCase();
}
const shown = computed(() => {
  const kw = q.value.trim().toLowerCase();
  return rows.value.filter((r) => {
    if (filter.value === "running" && !r.running) return false;
    if (filter.value === "stopped" && r.running) return false;
    if (!kw) return true;
    return hay(r).includes(kw);
  });
});
function countOf(k: FilterKey): number {
  if (k === "running") return rows.value.filter((r) => r.running).length;
  if (k === "stopped") return rows.value.filter((r) => !r.running).length;
  return rows.value.length;
}
function resetQuery() {
  q.value = "";
  filter.value = "all";
}

// ---------- 批量选择 ----------
const batch = ref(false);
const picked = ref<string[]>([]);
function toggleBatch() {
  batch.value = !batch.value;
  if (!batch.value) picked.value = [];
}
function togglePick(id: string) {
  picked.value = picked.value.includes(id)
    ? picked.value.filter((x) => x !== id)
    : [...picked.value, id];
}
const allPicked = computed(() => shown.value.length > 0 && shown.value.every((r) => picked.value.includes(r.id)));
const somePicked = computed(() => picked.value.length > 0);
function pickAll(on: boolean) {
  picked.value = on ? shown.value.map((r) => r.id) : [];
}
// 批量动作只对可见且选中、且不是构造行（聚合）的服务生效
function emitBatch(kind: "batch-start" | "batch-stop" | "batch-remove") {
  const ids = picked.value.filter((id) => shown.value.some((r) => r.id === id && !r.pinned));
  if (!ids.length) return;
  if (kind === "batch-start") emit("batch-start", ids);
  else if (kind === "batch-stop") emit("batch-stop", ids);
  else emit("batch-remove", ids);
  picked.value = picked.value.filter((id) => !ids.includes(id));
}

// ---------- 键盘可达性 ----------
const rootEl = ref<HTMLElement | null>(null);
//  Ctrl+K：打开列表后聚焦首行（原聚焦搜索框，搜索已移除）
defineExpose({
  focusList: () => rootEl.value?.querySelector<HTMLElement>(".slv-row")?.focus(),
  focusSearch: () => searchEl.value?.focus(),
});

function focusRow(i: number) {
  const items = rootEl.value?.querySelectorAll<HTMLElement>(".slv-row");
  if (!items || !items.length) return;
  const el = items[Math.max(0, Math.min(items.length - 1, i))];
  el?.focus();
  el?.scrollIntoView({ block: "nearest" });
}

// ---------- 拖动排序（指针拖拽，越格即重排，FLIP 负责平滑动画） ----------
// 监听必须挂 window 而不是手柄元素：Vue 重排列表时对已有节点做「先摘除再插入」的
// DOM 移动，元素离开文档树的瞬间其上的指针捕获会被浏览器隐式释放（Pointer Events
// 规范），挂在手柄上时第一次换位后拖动即中断；window 级监听不受 DOM 变动影响，
// 按住即可连续拖过多个位置。
// 有搜索词或状态筛选时禁止拖动：emit 的是可见子集的顺序，隐藏行会被挤到末尾。
const dragLocked = computed(() => !!q.value.trim() || filter.value !== "all");
const dragId = ref<string | null>(null);
let dragMoved = false;
let clickGuardUntil = 0;
let stopDrag: (() => void) | null = null;

function onDragStart(e: PointerEvent, id: string) {
  if (e.pointerType === "mouse" && e.button !== 0) return;
  if (dragLocked.value) return;
  if (shown.value.find((x: any) => x.id === id)?.pinned) return; // 聚合等构造行不可拖
  e.preventDefault(); // 不触发文本选择 / 原生拖拽
  stopDrag?.(); // 防御：上一会话未正常结束时先清理
  dragId.value = id;
  dragMoved = false;
  const onMove = (ev: PointerEvent) => onDragMove(ev);
  const onUp = () => {
    clickGuardUntil = Date.now() + 150;
    stopDrag?.();
    if (dragMoved) emit("reorderEnd");
  };
  stopDrag = () => {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    window.removeEventListener("pointercancel", onUp);
    stopDrag = null;
    dragId.value = null;
  };
  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", onUp);
  window.addEventListener("pointercancel", onUp);
}

onUnmounted(() => stopDrag?.());

// 无指针捕获后，拖拽收尾的 click 可能落在行内任意元素上：短暂窗口内忽略，
// 避免拖完一下直接跳进配置页
function onRowClick(id: string) {
  if (Date.now() < clickGuardUntil) return;
  emit("open", id);
}

function onDragMove(ev: PointerEvent) {
  const id = dragId.value;
  if (!id) return;
  const container = rootEl.value?.querySelector<HTMLElement>(".slv-rows");
  if (!container) return;
  const items = container.querySelectorAll<HTMLElement>(".slv-row");
  const n = items.length;
  if (n < 2) return;
  const from = shown.value.findIndex((r) => r.id === id);
  if (from < 0) return;
  // 行高一致（行内全部单行省略），直接按指针在容器内的内容坐标换算目标槽位。
  // 不依赖动画中的瞬时 DOM 位置，避免 FLIP 位移与命中检测互相反馈导致抖动。
  const first = items[0].getBoundingClientRect();
  const box = container.getBoundingClientRect();
  const slot = first.height; // .slv-rows 的 gap 为 0
  if (slot <= 0) return;
  // 接近上下边缘时自动滚动（列表由外层 main 滚动时同样生效）
  const scroller = container.closest<HTMLElement>(".slv-roll-clip, main");
  const EDGE = 18;
  if (scroller) {
    const sb = scroller.getBoundingClientRect();
    if (ev.clientY < sb.top + EDGE) scroller.scrollTop -= 7;
    else if (ev.clientY > sb.bottom - EDGE) scroller.scrollTop += 7;
  }
  const y = ev.clientY - box.top + container.scrollTop;
  const target = Math.max(0, Math.min(n - 1, Math.floor(y / slot)));
  if (target === from) return;
  dragMoved = true;
  const ids = shown.value.map((r) => r.id);
  ids.splice(from, 1);
  ids.splice(target, 0, id);
  emit("reorder", ids);
}
</script>

<style scoped>
/* ---------- 工具条 ---------- */
.slv-tools {
  display: flex; align-items: center; gap: 6px;
  flex-wrap: nowrap;
}
.slv-search {
  display: flex; align-items: center; gap: 5px;
  flex: 1 1 auto; min-width: 96px;
  padding: 0 7px; min-height: 28px;
  background: var(--ink-1); border: 1px solid var(--line);
  border-radius: var(--r-sm);
  color: var(--txt-3);
  transition: border-color 0.15s, box-shadow 0.15s;
}
.slv-search:focus-within { border-color: var(--acc); box-shadow: var(--focus-ring); }
.slv-search-input {
  flex: 1; min-width: 0;
  background: none; border: none; outline: none;
  font-size: var(--fs-label); color: var(--txt);
}
.slv-search-input::placeholder { color: var(--txt-3); }
.slv-search-input::-webkit-search-cancel-button { display: none; }
.slv-x {
  flex: none; width: 16px; height: 16px; border-radius: 4px;
  display: inline-flex; align-items: center; justify-content: center;
  color: var(--txt-3);
}
.slv-x:hover { color: var(--txt); background: var(--hover-strong); }

/* 状态筛选：分段控件（数字长在标签里，不用点开才知道有几个） */
.slv-filters {
  display: inline-flex; gap: 1px; flex: none;
  background: var(--ink-2); border: 1px solid var(--line);
  border-radius: var(--r-sm); padding: 2px;
}
.slv-fsep { display: none; }
.slv-filter {
  display: inline-flex; align-items: center; gap: 3px;
  min-height: 22px; padding: 0 6px; border-radius: 5px;
  font-size: var(--fs-fine); color: var(--txt-3);
  transition: background 0.14s, color 0.14s;
}
.slv-filter:hover { color: var(--txt-2); }
.slv-filter.on { background: var(--ink-0); color: var(--txt); font-weight: 600; box-shadow: var(--sh-soft); }
.slv-fcount {
  font-style: normal;
  font-family: var(--font-mono); font-size: var(--fs-fine); font-variant-numeric: tabular-nums;
  opacity: 0.7;
}
.slv-filter.on .slv-fcount { opacity: 1; }
/* 批量入口：与搜索框等高同底的图标钮，不占行宽 */
.slv-batch-btn {
  flex: none; width: 28px; height: 28px;
  display: grid; place-items: center;
  border-radius: var(--r-sm);
  border: 1px solid var(--line); background: var(--ink-1);
  color: var(--txt-3);
  transition: color 0.14s, background 0.14s, border-color 0.14s;
}
.slv-batch-btn span { display: none; }
.slv-batch-btn:hover { color: var(--txt); background: var(--ink-2); border-color: var(--line-2); }
.slv-batch-btn.on { color: var(--acc); border-color: var(--acc); background: var(--acc-2); }

.slv-bulkbar {
  display: flex; align-items: center; justify-content: space-between; gap: 8px;
  padding: 6px 8px; border-radius: var(--r-sm);
  background: var(--acc-2); border: 1px solid var(--acc);
  font-size: var(--fs-fine); color: var(--txt);
}
.slv-bulk-all { display: inline-flex; align-items: center; gap: 6px; cursor: pointer; }
.slv-bulk-acts { display: inline-flex; gap: 4px; }
.slv-pick { display: inline-flex; align-items: center; padding: 0 1px; }
.slv-pick input,
.slv-bulk-all input { width: 15px; height: 15px; cursor: pointer; }
.slv .link-btn { margin-left: 6px; }
.slv .link-btn:hover { color: var(--acc); }

.slv {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.slv-rows {
  display: flex;
  flex-direction: column;
  gap: 0;
}
.slv-rows.dragging {
  user-select: none;
  cursor: grabbing;
}
.slv-row {
  position: relative;
  display: flex;
  align-items: center;
  gap: 7px;
  background: transparent;
  border: none;
  border-radius: 0;
  padding: 7px 4px;
  cursor: pointer;
  min-height: 34px;
  transition: background 0.14s, box-shadow 0.14s, opacity 0.14s;
}
/* 竖脊：整份列表只有这一条竖线，拖拽把手压在轴线上；首末行各收一半 */
.slv-row::before {
  content: ""; position: absolute; left: 12px; top: 0; bottom: 0;
  width: 1px; background: var(--line); pointer-events: none;
}
.slv-row:first-child::before { top: 50%; }
.slv-row:last-child::before { bottom: 50%; }
.slv-row:last-child { border-bottom: 1px solid var(--line); }
/* 两行账目主体：名称/端口/状态在上，账号/模型在下 */
.slv-main { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
.slv-l1 { display: flex; align-items: center; gap: 6px; min-width: 0; }
.slv-l2 {
  display: flex; align-items: center; gap: 6px; min-width: 0;
  font-family: var(--font-mono); font-size: var(--fs-fine); color: var(--txt-3);
}
.slv-l2 > span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.slv-sep { flex: none; width: 1px; height: 8px; background: var(--line); }
/* 行内动作：默认只露电源键，悬停/聚焦行才展开复制与删除 */
.slv-acts .icon-btn.slv-del:hover { color: var(--err); background: color-mix(in srgb, var(--err) 12%, transparent); }
.slv-more {
  display: inline-flex; gap: 2px; width: 0; overflow: hidden; opacity: 0;
  transition: width 0.18s var(--ease-sw), opacity 0.14s;
}
.slv-row:hover .slv-more,
.slv-row:focus-within .slv-more { width: 58px; opacity: 1; }
.slv-power.on { color: var(--ok); }
.slv-del:hover { color: var(--err); background: color-mix(in srgb, var(--err) 12%, transparent); }
.slv-row:hover { background: var(--hover); }
.slv-row:focus-visible { box-shadow: inset 3px 0 0 var(--acc); }
.slv-row.off {
  opacity: 0.78;
}
.slv-row.dragging {
  opacity: 0.95;
  background: var(--ink-2);
  box-shadow: var(--shadow), inset 2px 0 0 var(--acc);
  position: relative;
  z-index: 2;
}
.slv-grip {
  flex: none; position: relative; z-index: 1;
  display: inline-flex; align-items: center;
  padding: 3px 2px;
  border-radius: 5px;
  color: var(--txt-3); opacity: 0;
  cursor: grab;
  transition: opacity 0.14s, color 0.14s;
  touch-action: none; /* 触屏拖拽不被页面滚动手势接管 */
}
.slv-row:hover .slv-grip, .slv-row:focus-within .slv-grip { opacity: 0.75; }
.slv-grip:hover { color: var(--txt); opacity: 1; }
.slv-grip.ghost {
  opacity: 0.25;
  cursor: default;
}
.slv-grip:hover {
  color: var(--txt);
  background: var(--ink-3);
}
.slv-rows.dragging .slv-grip {
  cursor: grabbing;
}
.slv-name {
  font-family: var(--font-ui);
  min-width: 0;
  flex: 0 1 auto;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 600;
  font-size: var(--fs-body);
  color: var(--txt);
}
/* 账号列：弱于服务名、强于端口，长账号名（聚合的参与账号合集）省略号收尾 */
.slv-acct {
  flex: none;
  max-width: 46%;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--txt-2);
}
.slv-meta {
  flex: none;
  font-size: var(--fs-fine);
  color: var(--txt-3);
  font-family: var(--font-mono);
}
.slv-model {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--txt-3);
}
.slv-model.empty {
  color: var(--txt-3);
}
.slv-acts {
  flex: none;
  display: inline-flex;
  gap: 2px;
  /* 行内动作：26×26 的小方块，带发丝边框与弱底——悬停时才浮出，默认不抢行的注意力 */
}
.slv-acts .icon-btn {
  width: 26px; height: 26px; border-radius: var(--r-sm);
  background: var(--ink-1); border: 1px solid var(--line);
}
.slv-acts .icon-btn:hover { background: var(--ink-3); border-color: var(--line-2); color: var(--txt); }
.slv-acts .icon-btn.slv-power.on { color: var(--ok); border-color: color-mix(in srgb, var(--ok) 32%, transparent); background: color-mix(in srgb, var(--ok) 8%, transparent); }
.slv-acts .icon-btn.slv-power.on:hover { background: color-mix(in srgb, var(--ok) 16%, transparent); border-color: var(--ok); }

/* FLIP：拖动换位时其他行平滑滑动 */
.slvrow-move {
  transition: transform 0.22s cubic-bezier(0.22, 0.61, 0.36, 1);
}
/* 展开/新增服务时行级联入场（--i 由行内样式给出，封顶避免长列表延迟过久） */
.slvrow-enter-active {
  transition: opacity 0.2s ease, transform 0.24s cubic-bezier(0.22, 0.61, 0.36, 1);
  transition-delay: calc(var(--i) * 22ms);
}
.slvrow-enter-from {
  opacity: 0;
  transform: translateY(-6px);
}
/* 列表不做筛选，仅在服务被删除时移除行：直接消失，让 move 动画补位 */
.slvrow-leave-active {
  display: none;
}
</style>
