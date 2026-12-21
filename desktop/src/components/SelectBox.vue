<template>
  <div ref="rootEl" class="sb" :class="[{ open, disabled, embedded }, sizeClass]">
    <div v-if="allowCustom" class="sb-input">
      <input
        :value="modelValue"
        type="text"
        spellcheck="false"
        autocomplete="off"
        :placeholder="placeholder"
        :disabled="disabled"
        @focus="openMenu"
        @input="onInput"
        @keydown.esc.stop="close"
        @keydown.down.prevent="moveHighlight(1)"
        @keydown.up.prevent="moveHighlight(-1)"
        @keydown.enter.prevent="pickHighlighted"
      />
      <button type="button" class="sb-chevron-btn" :title="open ? '收起' : '展开'" :disabled="disabled" @click="toggle">
        <Icon name="chevron-down" :size="12" :class="{ flip: open }" />
      </button>
    </div>
    <button
      v-else
      type="button"
      class="sb-btn"
      :disabled="disabled"
      :aria-expanded="open"
      aria-haspopup="listbox"
      @click="toggle"
      @keydown.esc.stop="close"
      @keydown.down.prevent="moveHighlight(1)"
      @keydown.up.prevent="moveHighlight(-1)"
      @keydown.enter.prevent="pickHighlighted"
    >
      <span class="sb-label">
        {{ currentLabel }}
      </span>
      <Icon name="chevron-down" :size="12" :class="{ flip: open }" />
    </button>

    <div v-if="open && !embedded" class="sb-mask" data-tauri-drag-region="false" @mousedown="close"></div>

    <div v-if="open" class="sb-menu" :style="embedded ? undefined : menuStyle" role="listbox">
      <!-- 非 custom 模式同样提供搜索（模型一多不用滚动查找） -->
      <div v-if="!allowCustom && (opts.length > 8 || query)" class="sb-search">
        <input
          ref="searchEl"
          v-model="query"
          type="text"
          spellcheck="false"
          autocomplete="off"
          placeholder="搜索…"
          @keydown.esc.stop="close"
          @keydown.down.prevent="moveHighlight(1)"
          @keydown.up.prevent="moveHighlight(-1)"
          @keydown.enter.prevent="pickHighlighted"
        />
      </div>
      <button
        v-for="(opt, i) in visibleOptions"
        :key="opt.value"
        :title="opt.label"
        type="button"
        class="sb-opt"
        :class="{ active: opt.value === modelValue, highlighted: i === highlightIndex }"
        role="option"
        :aria-selected="opt.value === modelValue"
        @mouseenter="highlightIndex = i"
        @click="pick(opt.value)"
      >
        {{ opt.label }}
      </button>
      <div v-if="!visibleOptions.length" class="sb-empty">无匹配项</div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from "vue";
import Icon from "./Icon.vue";

const props = defineProps<{
  modelValue: string;
  options?: (string | { value: string; label?: string })[];
  placeholder?: string;
  embedded?: boolean;
  allowCustom?: boolean;
  size?: "sm" | "md";
  disabled?: boolean;
}>();

const emit = defineEmits<{ (e: "update:modelValue", v: string): void }>();

const rootEl = ref<HTMLElement | null>(null);
const searchEl = ref<HTMLInputElement | null>(null);
const open = ref(false);
const query = ref("");
const menuStyle = ref<Record<string, string>>({});
const highlightIndex = ref(-1);

const opts = computed(() =>
  (props.options || []).map((o) =>
    typeof o === "string"
      ? { value: o, label: o }
      : { value: o.value, label: o.label || o.value }
  )
);

const currentLabel = computed(
  () =>
    opts.value.find((o) => o.value === props.modelValue)?.label ||
    props.modelValue ||
    props.placeholder ||
    ""
);

const visibleOptions = computed(() => {
  if (!query.value) return opts.value;
  const q = query.value.toLowerCase();
  return opts.value.filter(
    (o) => o.value.toLowerCase().includes(q) || (o.label || "").toLowerCase().includes(q)
  );
});

const sizeClass = computed(() => (props.size === "sm" ? "sb-sm" : "sb-md"));

// ---- 视口感知定位 ----
// 下拉菜单是 position:fixed，但会被 webview 窗口边界裁剪：小窗口（如悬浮窗
// 默认高度 ~230px）里菜单超出窗口底部的选项点不到。因此：
// 1. maxHeight 按窗口剩余空间收敛（不再固定 220px），菜单内部滚动选择；
// 2. 下方空间不足且上方更宽裕时向上翻转（bottom 锚定，不依赖渲染后高度）。
const MENU_MAX_H = 220;
const MENU_MIN_H = 96; // 最小可视高度：保证至少能滚出几个选项
const MENU_GAP = 4;
const VIEWPORT_MARGIN = 8;

function computeMenuStyle(): Record<string, string> {
  const root = rootEl.value;
  if (!root) return {};
  const rect = root.getBoundingClientRect();
  const vh = window.innerHeight;
  const below = vh - rect.bottom - VIEWPORT_MARGIN;
  const above = rect.top - VIEWPORT_MARGIN;
  const base = {
    left: `${rect.left}px`,
    width: `${rect.width}px`,
  };
  // 下方放得下（或上下都不够时优先向下，符合直觉）
  if (below >= MENU_MIN_H || below >= above) {
    return {
      ...base,
      top: `${rect.bottom + MENU_GAP}px`,
      maxHeight: `${Math.max(MENU_MIN_H, Math.min(MENU_MAX_H, below))}px`,
    };
  }
  // 向上翻转
  return {
    ...base,
    bottom: `${vh - rect.top + MENU_GAP}px`,
    maxHeight: `${Math.max(MENU_MIN_H, Math.min(MENU_MAX_H, above))}px`,
  };
}

function openMenu() {
  if (!rootEl.value) return;
  if (!props.embedded) menuStyle.value = computeMenuStyle();
  open.value = true;
  // 高亮当前值，便于键盘直接确认
  const idx = visibleOptions.value.findIndex((o) => o.value === props.modelValue);
  highlightIndex.value = idx >= 0 ? idx : 0;
  // 非 custom 模式打开后聚焦搜索框（下一帧等渲染）
  if (!props.allowCustom) {
    nextTick(() => searchEl.value?.focus());
  }
}

function close() {
  open.value = false;
  highlightIndex.value = -1;
  if (!props.allowCustom) query.value = ""; // custom 模式的 query 即输入文本，不清
}

function toggle() {
  if (open.value) close();
  else openMenu();
}

function pick(v: string) {
  emit("update:modelValue", v);
  close();
}

// 键盘导航：↑↓ 移动高亮，Enter 确认，Esc 收起
function moveHighlight(delta: number) {
  if (!open.value) {
    openMenu();
    return;
  }
  const n = visibleOptions.value.length;
  if (!n) return;
  const cur = highlightIndex.value < 0 ? 0 : highlightIndex.value;
  highlightIndex.value = (cur + delta + n) % n;
  const menu = rootEl.value?.querySelector<HTMLElement>(".sb-menu");
  const opt = menu?.querySelectorAll<HTMLElement>(".sb-opt")[highlightIndex.value];
  opt?.scrollIntoView({ block: "nearest" });
}

function pickHighlighted() {
  if (!open.value) {
    openMenu();
    return;
  }
  const list = visibleOptions.value;
  const idx = highlightIndex.value >= 0 ? highlightIndex.value : 0;
  if (list[idx]) pick(list[idx].value);
}

function onInput(e: Event) {
  query.value = (e.target as HTMLInputElement).value;
  emit("update:modelValue", query.value);
  if (!open.value) openMenu();
}

function onViewportChange() {
  if (open.value) {
    // 滚动/缩放时按当前视口重新定位（含向下/向上翻转与限高），保持对齐输入框
    const root = rootEl.value;
    if (!root) return close();
    if (!props.embedded) menuStyle.value = computeMenuStyle();
  }
}

// 点击组件外部任意位置收起下拉（更可靠，不依赖 fixed 遮罩层）
function onDocDown(e: MouseEvent) {
  if (!open.value) return;
  const root = rootEl.value;
  if (root && !root.contains(e.target as Node)) close();
}

watch(
  () => props.modelValue,
  (v) => {
    if (props.allowCustom) query.value = v;
  }
);

// 非 custom 模式搜索时高亮复位，避免指向被过滤掉的项
watch(query, () => {
  if (!props.allowCustom && open.value) highlightIndex.value = 0;
});

window.addEventListener("scroll", onViewportChange, true);
window.addEventListener("resize", onViewportChange);
document.addEventListener("mousedown", onDocDown);
onBeforeUnmount(() => {
  window.removeEventListener("scroll", onViewportChange, true);
  window.removeEventListener("resize", onViewportChange);
  document.removeEventListener("mousedown", onDocDown);
});
</script>

<style scoped>
.sb {
  position: relative;
  min-width: 0;
}
.sb.disabled {
  opacity: 0.55;
  pointer-events: none;
}
.sb-input {
  position: relative;
  display: flex;
  align-items: center;
}
.sb-input input {
  width: 100%;
  background: var(--ink-1);
  border: 1px solid var(--line);
  border-radius: 8px;
  padding: 7px 28px 7px 9px;
  font-size: var(--fs-body);
  color: var(--txt);
  outline: none;
  transition: border-color 0.15s, box-shadow 0.15s;
}
.sb-input input:focus {
  border-color: var(--acc);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--acc) 15%, transparent);
}
.sb-chevron-btn {
  position: absolute;
  right: 4px;
  top: 50%;
  transform: translateY(-50%);
  width: 22px;
  height: 22px;
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--txt-2);
  border-radius: 6px;
}
.sb-chevron-btn:hover {
  color: var(--txt);
  background: var(--ink-2);
}
.sb-btn {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  width: 100%;
  background: var(--ink-1);
  border: 1px solid var(--line);
  border-radius: 8px;
  padding: 6px 9px;
  font-size: var(--fs-body);
  color: var(--txt);
  position: relative;
  transition: border-color 0.15s, box-shadow 0.15s;
}
.sb-btn:hover,
.sb.open .sb-btn {
  border-color: var(--acc);
}
.sb-md .sb-btn {
  padding: 7px 9px;
}
.sb-sm .sb-btn {
  padding: 3px 8px;
  min-height: 30px;
  font-size: var(--fs-label);
}
.sb-label {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.sb-chevron-btn svg,
.sb-btn > svg {
  transition: transform 0.15s;
  color: var(--txt-2);
}
.sb-chevron-btn svg.flip,
.sb-btn > svg.flip {
  transform: rotate(180deg);
}
.sb-menu {
  position: fixed;
  z-index: 1000;
  /* 浮层表面用 --ink-1（和弹窗同档）：深色下比面板亮一档、浅色下是纯白，
     浮在面板上才有「抬起来」的层级感；--ink-2 是凹进去的内部槽色，用在菜单上会显得脏。 */
  background: var(--ink-1);
  border: 1px solid var(--line-2);
  border-radius: 10px;
  box-shadow: var(--shadow);
  overflow-y: auto;
  padding: 4px;
  animation: sb-in 0.12s ease-out;
}
/* 展开时的全屏透明遮罩：点击任意位置收起下拉。
   必须标记 data-tauri-drag-region=false，否则悬浮窗的拖拽区会吞掉
   mousedown，导致点击拖拽区域（标题/统计区等）下拉无法收起。 */
.sb-mask {
  position: fixed;
  inset: 0;
  z-index: 999;
  cursor: default;
}
@keyframes sb-in {
  from {
    opacity: 0;
    transform: translateY(-3px);
  }
  to {
    opacity: 1;
    transform: translateY(0);
  }
}
.sb-opt {
  display: block;
  width: 100%;
  text-align: left;
  padding: 7px 9px;
  border-radius: 7px;
  font-size: var(--fs-body);
  color: var(--txt);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.sb-opt:hover {
  background: var(--acc-2);
}
.sb-opt.active {
  background: var(--acc-2);
  color: var(--acc);
}
.sb-opt.highlighted {
  background: var(--acc-2);
}
.sb-opt.highlighted:not(.active) {
  color: var(--txt);
  outline: 1px solid color-mix(in srgb, var(--acc) 50%, transparent);
  outline-offset: -1px;
}
.sb-empty {
  padding: 8px;
  font-size: var(--fs-label);
  color: var(--txt-3);
  text-align: center;
}
.sb-search {
  padding: 2px 2px 4px;
  border-bottom: 1px solid var(--line);
  margin-bottom: 3px;
}
.sb-search input {
  width: 100%;
  background: var(--ink-1);
  border: 1px solid var(--line);
  border-radius: 6px;
  padding: 4px 8px;
  font-size: var(--fs-body);
  color: var(--txt);
  outline: none;
}
.sb-search input:focus {
  border-color: var(--acc);
}
/* 悬浮窗内直接使用标题栏以下的区域，避免小菜单切断数字和时间轴。 */
.sb.embedded { position:static; }
.embedded .sb-menu {
  position:absolute; inset:43px 0 0; padding:8px 10px;
  border:0; border-top:1px solid var(--line); border-radius:0;
  background:var(--ink-0); box-shadow:none; display:grid;
  grid-template-columns:repeat(auto-fit,minmax(118px,1fr));
  grid-auto-rows:max-content; gap:6px; align-content:start; overscroll-behavior:contain;
  -webkit-app-region:no-drag;
}
.embedded .sb-menu:not(:has(.sb-opt:nth-of-type(4))) { grid-template-columns:1fr; }
.embedded .sb-search,.embedded .sb-empty { grid-column:1/-1; }
.embedded .sb-opt {
  min-width:0; padding:7px 10px; background:var(--ink-2); border:1px solid var(--line);
  transition:background .14s, border-color .14s;
}
.embedded .sb-opt:hover,.embedded .sb-opt.highlighted { border-color:var(--acc); outline:none; }
.embedded .sb-opt.active { color:var(--acc); background:var(--acc-2); font-weight:650; }
.embedded .sb-opt.active::after { content:"✓"; float:right; }
@media(max-width:399px) { .embedded .sb-menu { top:40px; } }
@media(max-height:190px) {
  .embedded .sb-menu { padding:5px 8px; gap:4px; }
  .embedded .sb-opt { padding:4px 7px; line-height:14px; }
}
</style>
