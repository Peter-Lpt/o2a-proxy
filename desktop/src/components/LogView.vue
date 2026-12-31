<template>
  <Transition name="logfade">
    <div v-if="open" class="log-mask" @click.self="emit('close')">
      <div
        ref="boxEl"
        class="log-box"
        role="dialog"
        aria-modal="true"
        aria-labelledby="log-title"
        tabindex="-1"
        @keydown.esc.stop="emit('close')"
        @keydown.tab="onTab"
      >
        <header class="lg-head">
          <h2 id="log-title">代理日志</h2>
          <button class="icon-btn" title="关闭（Esc）" aria-label="关闭" @click="emit('close')">
            <Icon name="x" :size="12" />
          </button>
        </header>

        <div class="lg-bar">
          <div class="lg-files" role="tablist" aria-label="日志文件">
            <button
              v-for="f in files"
              :key="f.name"
              class="lg-file"
              :class="{ on: f.name === active }"
              role="tab"
              :aria-selected="f.name === active"
              :title="f.name + ' · ' + fmtSize(f.size)"
              @click="pick(f.name)"
            >{{ shortName(f.name) }}</button>
          </div>
          <button class="icon-btn" title="刷新" aria-label="刷新日志" :disabled="loading" @click="reload">
            <Icon name="refresh" :size="12" :class="{ spin: loading }" />
          </button>
        </div>

        <div v-if="err" class="lg-err" role="alert">
          <Icon name="alert" :size="11" /> {{ err }}
          <button class="btn btn-sm" @click="reload">重试</button>
        </div>
        <template v-else>
          <pre v-if="text" ref="preEl" class="lg-body mono" tabindex="0" aria-label="日志内容">{{ text }}</pre>
          <div v-else-if="!loading" class="lg-empty">
            <template v-if="files.length">选一个日志文件查看尾部内容</template>
            <template v-else>日志目录还是空的，代理启动后才会产生日志</template>
          </div>
          <div class="lg-foot">
            <span v-if="truncated" class="lg-note">仅显示尾部 {{ fmtSize(text.length) }}</span>
            <span class="lg-dir" :title="dir">{{ dir || "日志目录未知" }}</span>
            <button class="btn btn-sm" :disabled="!active || !text" @click="copyText">
              <Icon name="copy" :size="11" /> 复制
            </button>
          </div>
        </template>
      </div>
    </div>
  </Transition>
</template>

<script setup lang="ts">
// 日志视图：只读地看 logs/ 下每个代理日志文件的尾部。
// 不引入 tail 轮询（面板常驻 1s 心跳已经够短），打开时读一次 + 手动刷新。
import { nextTick, ref, watch } from "vue";
import Icon from "./Icon.vue";
import { api } from "../api";
import { redactLog } from "../stores/diagnostics";
import { showToast } from "../stores/ui";

const props = defineProps<{ open: boolean }>();
const emit = defineEmits<{ (e: "close"): void }>();

type LogFile = { name: string; size: number; modified: number };
const boxEl = ref<HTMLElement | null>(null);
const preEl = ref<HTMLElement | null>(null);
const files = ref<LogFile[]>([]);
const dir = ref("");
const active = ref("");
const text = ref("");
const truncated = ref(false);
const loading = ref(false);
const err = ref("");

function shortName(n: string) {
  return n.replace(/^proxy_/, "").replace(/\.log$/, "") || n;
}
function fmtSize(n: number) {
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

let requestId = 0;
async function load(name?: string) {
  const id = ++requestId;
  loading.value = true;
  err.value = "";
  try {
    const r: any = await api.readProxyLog(name);
    if (id !== requestId) return;
    dir.value = r?.dir || "";
    files.value = (r?.files || []) as LogFile[];
    if (name) {
      text.value = redactLog(String(r?.text || ""));
      truncated.value = !!r?.truncated;
      active.value = name;
      await nextTick();
      if (preEl.value) preEl.value.scrollTop = preEl.value.scrollHeight;
    } else {
      text.value = "";
      truncated.value = false;
      active.value = "";
    }
  } catch {
    if (id === requestId) err.value = "读取日志失败，请确认文件存在且可读";
  } finally {
    if (id === requestId) loading.value = false;
  }
}

function pick(name: string) {
  if (loading.value) return;
  load(name);
}

function reload() {
  load(active.value || undefined);
}

async function copyText() {
  try {
    await navigator.clipboard.writeText(text.value);
    showToast("已复制显示内容，分享前请再次检查隐私", "success");
  } catch {
    showToast("复制失败：剪贴板权限被拒绝", "error");
    preEl.value?.focus();
  }
}

function onTab(e: KeyboardEvent) {
  const items = boxEl.value?.querySelectorAll<HTMLElement>(
    'button:not([disabled]), [tabindex]:not([tabindex="-1"])'
  );
  if (!items || !items.length) return;
  const first = items[0];
  const last = items[items.length - 1];
  const a = document.activeElement as HTMLElement | null;
  if (e.shiftKey && a === first) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && a === last) {
    e.preventDefault();
    first.focus();
  }
}

watch(
  () => props.open,
  (v) => {
    if (!v) {
      requestId++;
      text.value = "";
      return;
    }
    nextTick(() => boxEl.value?.focus());
    load();
  }
);
</script>

<style scoped>
.log-mask {
  position: fixed;
  inset: 0;
  z-index: 120;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  background: var(--overlay);
  backdrop-filter: blur(3px);
}
.log-box {
  width: 100%;
  max-width: 400px;
  max-height: 88vh;
  display: flex;
  flex-direction: column;
  background: var(--ink-1);
  border: 1px solid var(--line-2);
  border-radius: var(--r);
  box-shadow: var(--shadow);
  padding: 12px 14px 12px;
  outline: none;
}
.lg-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 8px;
}
.lg-head h2 {
  font-size: var(--fs-title);
  font-weight: 600;
  letter-spacing: -0.01em;
}
.lg-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 8px;
}
/* 文件选择器用分段控件（与统计页 .seg、列表页状态筛选同一套语言），
   不用一排圆角胶囊——胶囊是「标签」，分段是「互斥选择」，这里是后者。 */
.lg-files {
  flex: 1;
  min-width: 0;
  display: inline-flex;
  gap: 1px;
  overflow-x: auto;
  scrollbar-width: none;
  padding: 2px;
  background: var(--ink-2);
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
}
.lg-files::-webkit-scrollbar {
  height: 0;
}
.lg-file {
  flex: none;
  min-height: 23px;
  padding: 2px 8px;
  border: none;
  border-radius: var(--r-xs);
  background: transparent;
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt-3);
  transition: color var(--t-hover), background var(--t-hover);
}
.lg-file:hover {
  color: var(--txt);
}
.lg-file.on {
  color: var(--txt);
  background: var(--ink-3);
}
.lg-body {
  flex: 1;
  min-height: 200px;
  max-height: 60vh;
  overflow: auto;
  margin: 0;
  padding: 8px 9px;
  background: var(--ink-0);
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  font-size: var(--fs-fine);
  line-height: 1.6;
  color: var(--txt-2);
  white-space: pre-wrap;
  word-break: break-all;
  user-select: text;
}
.lg-empty {
  flex: 1;
  min-height: 160px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: 1px dashed var(--line-2);
  border-radius: var(--r-sm);
  font-size: var(--fs-fine);
  color: var(--txt-3);
}
.lg-err {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: var(--fs-fine);
  color: var(--err);
  padding: 8px 0;
}
.lg-foot {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 8px;
  font-size: var(--fs-fine);
  color: var(--txt-3);
}
.lg-note {
  flex: none;
  padding: 1px 6px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--warn) 12%, transparent);
  color: var(--warn);
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
}
.lg-dir {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
}
.lg-foot .btn {
  min-height: 26px;
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.spin {
  animation: log-spin 0.8s linear infinite;
}
@keyframes log-spin {
  to {
    transform: rotate(360deg);
  }
}
.logfade-enter-active,
.logfade-leave-active {
  transition: opacity 0.16s ease;
}
.logfade-enter-from,
.logfade-leave-to {
  opacity: 0;
}
</style>
