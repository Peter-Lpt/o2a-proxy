<template>
  <Transition name="helpfade">
    <div v-if="open" class="help-mask" @click.self="emit('close')">
      <div
        ref="boxEl"
        class="help-box"
        role="dialog"
        aria-modal="true"
        aria-labelledby="help-title"
        tabindex="-1"
        @keydown.esc.stop="emit('close')"
        @keydown.tab="onTab"
      >
        <header class="hp-head">
          <h2 id="help-title">帮助与诊断</h2>
          <button class="icon-btn" title="关闭（Esc）" aria-label="关闭" @click="emit('close')">
            <Icon name="x" :size="12" />
          </button>
        </header>

        <div class="hp-body">
          <section class="hp-sec">
            <h3>本机诊断</h3>
            <pre class="hp-report">{{ report }}</pre>
            <div class="hp-acts">
              <button type="button" class="btn btn-sm solid export-diagnostics" :disabled="exporting" @click="saveReport">
                <Icon name="download" :size="12"/>{{ exporting ? '保存中…' : '导出脱敏诊断' }}
              </button>
              <span role="status">{{ feedback }}</span>
            </div>
            <p class="hp-hint">仅保存上方摘要到本地。不会附带日志、路径、名称、端点、密钥或会话内容。</p>
          </section>
          <section class="hp-sec">
            <h3>故障排查</h3>
            <p class="hp-note" v-if="!configReady || saveFailed">配置异常时保留配置目录内所有文件。检查磁盘空间及权限，关闭其他正在编辑的实例，再根据主面板顶部提示重试。</p>
            <p class="hp-note" v-if="hasProxyFailure || !statusReady">检查本地端口是否被占用、账号是否已绑定。修正后保存，再从主面板重新启动。</p>
            <p class="hp-note">没有代理统计时，确认客户端连接本机服务端口且已启用统计。Agent 页读取本地会话，数据可能与代理统计重叠，请分别查看。</p>
          </section>
          <section class="hp-sec">
            <h3>键盘与快捷操作</h3>
            <dl class="hp-keys">
              <div><dt><kbd>Ctrl</kbd> + <kbd>K</kbd></dt><dd>展开服务列表并聚焦第一行</dd></div>
              <div><dt><kbd>Esc</kbd></dt><dd>关闭弹层 / 收起提示 / 隐藏面板</dd></div>
              <div><dt><kbd>↑</kbd> <kbd>↓</kbd></dt><dd>在服务列表中移动焦点，<kbd>Enter</kbd> 进入配置</dd></div>
              <div><dt>滚轮 / 拖拽</dt><dd>缩放与平移趋势图，双击复位</dd></div>
            </dl>
          </section>

          <section class="hp-sec">
            <h3>统计口径</h3>
            <p class="hp-note">
              命中率 = 缓存读 /（缓存读 + 输入）。覆盖率 = 读 /（读 + 输入 + 写），
              分母含缓存写入，因此覆盖率恒 ≤ 命中率。
            </p>
          </section>

          <details class="hp-sec">
            <summary>文件位置 · 可能含本机用户名</summary>
            <div v-if="locErr" class="hp-err" role="alert">
              <Icon name="alert" :size="11" /> 位置读取失败：{{ locErr }}
            </div>
            <div v-else-if="loading" role="status">正在读取位置…</div>
            <div v-else class="hp-paths">
              <div v-for="p in paths" :key="p.key" class="hp-path">
                <span class="hp-key">{{ p.label }}</span>
                <code class="hp-val" :title="p.value">{{ p.value || "—" }}</code>
              </div>
            </div>
            <div class="hp-acts">
              <button class="btn btn-sm" :disabled="!paths.length" @click="copyPaths">
                <Icon name="copy" :size="11" /> 复制全部路径
              </button>
              <button class="btn btn-sm" @click="openConfig">打开 config.json</button>
              <button class="btn btn-sm" @click="reloadLocation" :disabled="loading">
                <Icon name="refresh" :size="11" :class="{ spin: loading }" /> 刷新
              </button>
            </div>
            <p class="hp-hint">
              复制或分享前，请检查路径中是否包含私人信息。
            </p>
          </details>
        </div>
      </div>
    </div>
  </Transition>
</template>

<script setup lang="ts">
// 帮助与诊断：把「藏在文档里的东西」放进面板——快捷键、统计口径、文件位置、日志目录。
import { computed, nextTick, ref, watch } from "vue";
import Icon from "./Icon.vue";
import { api } from "../api";
import { showToast } from "../stores/ui";

import { version } from "../../package.json";
import { diagnosticText } from "../stores/diagnostics";
import { exportDiagnostics } from "../stores/agentExport";
import { cfg, status } from "../stores/config";
import { statsError } from "../stores/stats";

const props = defineProps<{
  open: boolean;
  configReady: boolean;
  statusReady: boolean;
  saveFailed: boolean;
  hasProxyFailure: boolean;
}>();
const report = computed(() => diagnosticText({
  version,
  platform: navigator.platform,
  configReady: props.configReady,
  statusReady: props.statusReady,
  saveFailed: props.saveFailed,
  hasProxyFailure: props.hasProxyFailure,
  accounts: cfg.accounts?.length ?? 0,
  services: status.services?.length ?? 0,
  running: status.services?.filter((s: {running:boolean}) => s.running).length ?? 0,
  statsFailed: !!statsError.value,
}));
const exporting = ref(false);
const feedback = ref("");
async function saveReport() {
  if (exporting.value) return;
  exporting.value = true;
  feedback.value = "";
  try {
    if (await exportDiagnostics(report.value)) feedback.value = "已导出诊断摘要";
  } catch {
    feedback.value = "保存失败，请检查目录权限和可用空间";
  } finally {
    exporting.value = false;
  }
}
const emit = defineEmits<{ (e: "close"): void }>();

const boxEl = ref<HTMLElement | null>(null);
const loading = ref(false);
const locErr = ref("");

type PathRow = { key: string; label: string; value: string };
const paths = ref<PathRow[]>([]);

const LABELS: { key: string; label: string }[] = [
  { key: "base", label: "统一位置" },
  { key: "config", label: "config.json" },
  { key: "auth", label: "auth.json" },
  { key: "pricing", label: "pricing.json" },
  { key: "plans", label: "plans.json" },
  { key: "stats", label: "统计目录" },
  { key: "logs", label: "日志目录" },
];

async function reloadLocation() {
  loading.value = true;
  locErr.value = "";
  try {
    const loc: any = await api.getConfigLocation();
    paths.value = LABELS.map((l) => ({
      key: l.key,
      label: l.label,
      value: String(loc?.[l.key] || ""),
    })).filter((p) => p.value);
    if (!paths.value.length) locErr.value = "后端没有返回位置信息";
  } catch {
    locErr.value = "请检查配置目录权限";
  } finally {
    loading.value = false;
  }
}

async function copyPaths() {
  const text = paths.value.map((p) => `${p.label}: ${p.value}`).join("\n");
  try {
    await navigator.clipboard.writeText(text);
    showToast("路径已复制到剪贴板", "success");
  } catch {
    showToast("复制失败：浏览器拒绝了剪贴板权限", "error");
  }
}

async function openConfig() {
  try {
    await api.openConfigFile();
  } catch (e: any) {
    showToast(`打开失败：${String(e?.message || e)}`, "error");
  }
}

function onTab(e: KeyboardEvent) {
  const items = boxEl.value?.querySelectorAll<HTMLElement>(
    'summary, button:not([disabled]), [href], input, select, textarea, [tabindex]:not([tabindex="-1"])'
  );
  const visible = Array.from(items ?? []).filter(el => el.getClientRects().length);
  if (!visible.length) return;
  const first = visible[0];
  const last = visible[visible.length - 1];
  const active = document.activeElement as HTMLElement | null;
  if (e.shiftKey && active === first) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && active === last) {
    e.preventDefault();
    first.focus();
  }
}

watch(
  () => props.open,
  (v) => {
    feedback.value = "";
    if (!v) return;
    nextTick(() => boxEl.value?.focus());
    reloadLocation();
  }
);
</script>

<style scoped>
.help-mask {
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
.help-box {
  width: 100%;
  max-width: 392px;
  max-height: 86vh;
  display: flex;
  flex-direction: column;
  background: var(--ink-1);
  border: 1px solid var(--line-2);
  border-radius: var(--r);
  box-shadow: var(--shadow);
  outline: none;
}
.hp-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 12px 14px 10px;
  border-bottom: 1px solid var(--line);
}
.hp-head h2 {
  font-size: var(--fs-title);
  font-weight: 600;
  letter-spacing: -0.01em;
}
.hp-body {
  overflow-y: auto;
  padding: 12px 14px 14px;
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.hp-report {
  padding:10px; border-radius:var(--r-sm); background:var(--ink-2);
  color:var(--txt); white-space:pre-wrap; font:inherit; line-height:1.65;
  font-size:var(--fs-body); user-select:text;
}
.hp-acts span { font-size:var(--fs-label); color:var(--txt-2); align-self:center; }
.hp-sec summary { cursor:pointer; color:var(--acc); font-size:var(--fs-body); margin-bottom:8px; }
.hp-sec h3 {
  font-size: var(--fs-fine);
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--txt-3);
  margin-bottom: 7px;
}
.hp-keys {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.hp-keys > div {
  display: flex;
  align-items: baseline;
  gap: 8px;
}
.hp-keys dt {
  flex: none;
  width: 96px;
  text-align: right;
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt-2);
}
.hp-keys dd {
  font-size: var(--fs-body);
  color: var(--txt);
  line-height: 1.5;
}
kbd {
  display: inline-block;
  padding: 0 4px;
  border: 1px solid var(--line-2);
  border-bottom-width: 2px;
  border-radius: var(--r-xs);
  background: var(--ink-2);
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
}
.hp-note,
.hp-hint {
  font-size: var(--fs-body);
  color: var(--txt-2);
  line-height: 1.6;
}
.hp-hint {
  margin-top: 7px;
}
.hp-paths {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.hp-path {
  display: flex;
  align-items: baseline;
  gap: 6px;
  font-size: var(--fs-fine);
}
.hp-key {
  flex: none;
  width: 74px;
  color: var(--txt-3);
}
.hp-val {
  flex: 1;
  min-width: 0;
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt-2);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  user-select: text;
}
.hp-acts {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-top: 9px;
}
.hp-acts .btn {
  min-height: 26px;
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.hp-err {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: var(--fs-body);
  color: var(--err);
}
.spin {
  animation: hp-spin 0.8s linear infinite;
}
@keyframes hp-spin {
  to {
    transform: rotate(360deg);
  }
}
.helpfade-enter-active,
.helpfade-leave-active {
  transition: opacity 0.16s ease;
}
.helpfade-enter-from,
.helpfade-leave-to {
  opacity: 0;
}
</style>
