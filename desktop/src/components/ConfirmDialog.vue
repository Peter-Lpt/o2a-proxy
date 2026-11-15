<template>
  <div v-if="open" class="cd-mask" @mousedown.self="onCancel">
    <div
      ref="boxEl"
      class="cd-box"
      role="alertdialog"
      aria-modal="true"
      :aria-label="title"
      aria-describedby="cd-msg"
      tabindex="-1"
      @keydown.esc.stop.prevent="onCancel"
      @keydown.tab="onTab"
    >
      <div class="cd-title">{{ title }}</div>
      <div id="cd-msg" class="cd-msg">{{ message }}</div>
      <div class="cd-actions">
        <button
          v-for="(c, i) in choices"
          :key="c.label"
          :ref="(el) => setBtn(el as HTMLElement | null, i)"
          type="button"
          class="btn"
          :class="c.kind === 'primary' ? 'solid' : c.kind === 'danger' ? 'danger' : ''"
          @click="onPick(i)"
        >
          {{ c.label }}
        </button>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { nextTick, ref, watch } from "vue";
import type { ConfirmChoice } from "../stores/ui";

const props = withDefaults(
  defineProps<{
    open: boolean;
    title: string;
    message: string;
    choices?: ConfirmChoice[];
    focusIndex?: number;
  }>(),
  { choices: () => [], focusIndex: 0 }
);
const emit = defineEmits<{ (e: "pick", index: number): void; (e: "cancel"): void }>();

const boxEl = ref<HTMLElement | null>(null);
const btns: (HTMLElement | null)[] = [];

function setBtn(el: HTMLElement | null, i: number) {
  btns[i] = el;
}

// 弹层拿到焦点后 Esc 才能落在它身上（否则焦点在面板上，Esc 会被面板的全局处理吃掉），
// 同时把初始焦点放到「取消」这类安全项：直接回车不会误触危险动作。
watch(
  () => props.open,
  async (v) => {
    if (!v) return;
    await nextTick();
    const target = btns[props.focusIndex] || btns[0];
    (target || boxEl.value)?.focus();
  }
);

function onPick(i: number) {
  emit("pick", i);
}
function onCancel() {
  emit("cancel");
}

/** 焦点陷阱：Tab / Shift+Tab 在弹层按钮之间循环，不逃到背后的面板。 */
function onTab(e: KeyboardEvent) {
  const list = btns.filter((b): b is HTMLElement => !!b);
  if (!list.length) return;
  const first = list[0];
  const last = list[list.length - 1];
  const active = document.activeElement as HTMLElement | null;
  if (e.shiftKey) {
    if (active === first || !list.includes(active as HTMLElement)) {
      e.preventDefault();
      last.focus();
    }
  } else if (active === last || !list.includes(active as HTMLElement)) {
    e.preventDefault();
    first.focus();
  }
}
</script>

<style scoped>
.cd-mask {
  position: fixed;
  inset: 0;
  z-index: 200;
  background: var(--overlay);
  backdrop-filter: blur(3px);
  display: flex;
  align-items: center;
  justify-content: center;
  animation: cd-in 0.12s ease-out;
}
@keyframes cd-in {
  from { opacity: 0; }
  to { opacity: 1; }
}
.cd-box {
  width: 322px;
  max-width: 86vw;
  background: var(--ink-1);
  border: 1px solid var(--line-2);
  border-radius: var(--r);
  box-shadow: var(--shadow);
  padding: 15px 16px 13px;
}
.cd-box:focus-visible { outline: none; box-shadow: var(--shadow), var(--focus-ring); }
.cd-title {
  font-weight: 700;
  font-size: var(--fs-title);
  margin-bottom: 7px;
  color: var(--txt);
}
.cd-msg {
  font-size: var(--fs-body);
  color: var(--txt-2);
  line-height: 1.6;
  margin-bottom: 14px;
  word-break: break-word;
  white-space: pre-line;
}
.cd-actions {
  display: flex;
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 8px;
}
.cd-actions .btn { min-height: 32px; }
</style>
