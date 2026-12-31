<template>
  <Transition name="iofade">
    <div v-if="open" class="io-mask" @click.self="emit('close')">
      <div
        ref="boxEl"
        class="io-box"
        role="dialog"
        aria-modal="true"
        aria-labelledby="io-title"
        tabindex="-1"
        @keydown.esc.stop="emit('close')"
        @keydown.tab="onTab"
      >
        <header class="io-head">
          <h2 id="io-title">{{ mode === "export" ? "导出配置" : "导入配置" }}</h2>
          <button class="icon-btn" title="关闭（Esc）" aria-label="关闭" @click="emit('close')">
            <Icon name="x" :size="12" />
          </button>
        </header>

        <!-- 导出 -->
        <template v-if="mode === 'export'">
          <p class="io-note">
            包含未保存的修改、完整 API Key 和接入凭证。文件为明文，剪贴板历史也可能保留密钥。请仅用于个人备份，勿发送给他人。
          </p>
          <label class="io-consent">
            <input v-model="authorized" type="checkbox" class="cbx" /> 允许本次导出明文凭据
          </label>
          <pre v-if="authorized" ref="preEl" class="io-code" tabindex="0" aria-label="配置 JSON">{{ exportText }}</pre>
          <!-- 主操作永远最右：复制是这里的「完成」动作，另存为是它的一种替代路径 -->
          <div class="io-acts">
            <button class="btn btn-sm" :disabled="!authorized" @click="downloadExport">
              <Icon name="download" :size="11" /> 另存为文件
            </button>
            <span class="sep-v"></span>
            <button class="btn btn-sm solid" :disabled="!authorized" @click="copyExport">
              <Icon name="copy" :size="11" /> 复制 JSON
            </button>
          </div>
        </template>

        <!-- 导入 -->
        <template v-else>
          <p class="io-note">
            先从文件读取或直接粘贴 JSON，再选择要覆盖的部分。导入只改内存，仍需要点「保存配置」才写入磁盘。
          </p>
          <div class="io-acts io-acts-top">
            <label class="btn btn-sm io-file">
              <Icon name="upload" :size="11" /> 选择文件
              <input type="file" accept="application/json,.json" @change="onFile" />
            </label>
            <button class="btn btn-sm" :disabled="!text.trim()" @click="text = ''">清空</button>
          </div>
          <textarea
            v-model="text"
            class="io-input mono"
            spellcheck="false"
            aria-label="粘贴配置 JSON"
            placeholder='在此粘贴 config.json 内容，例如 {"accounts":[…],"services":[…]…}'
            @input="parseErr = ''"
          ></textarea>

          <div v-if="parseErr" class="io-err" role="alert">
            <Icon name="alert" :size="11" /> {{ parseErr }}
          </div>
          <div v-else-if="parsed" class="io-preview">
            <span class="io-chip">账号 {{ parsed.accounts }}</span>
            <span class="io-chip">服务 {{ parsed.services }}</span>
            <span v-if="parsed.retry" class="io-chip">重试 ✓</span>
            <span v-if="parsed.proxy" class="io-chip">出网代理 ✓</span>
            <span v-if="parsed.auth_token" class="io-chip">auth_token ✓</span>
          </div>

          <fieldset class="io-scope">
            <legend class="io-legend">覆盖范围</legend>
            <label class="io-radio">
              <input v-model="scope" type="radio" value="services" />
              <span>仅服务列表<small>保留现有账号与全局设置</small></span>
            </label>
            <label class="io-radio">
              <input v-model="scope" type="radio" value="all" />
              <span>整个配置<small>账号 / 服务 / 重试 / 出网代理全部替换</small></span>
            </label>
          </fieldset>

          <div class="io-acts">
            <button class="btn btn-sm" @click="emit('close')">取消</button>
            <span class="sep-v"></span>
            <button class="btn btn-sm solid" :disabled="!parsed" @click="doImport">
              <Icon name="check" :size="11" /> 导入（未保存）
            </button>
          </div>
        </template>
      </div>
    </div>
  </Transition>
</template>

<script setup lang="ts">
// 配置导入 / 导出：把配置在面板之间搬家的最小实现。
//  - 导出：展示当前内存配置的 JSON，可复制或另存为文件（不落盘，不改变 cfg）。
//  - 导入：从文件或粘贴板读 JSON，校验形状，按「仅服务 / 整份」覆盖内存 cfg，
//    然后交给配置页的脏标记 + 保存流程 —— 这样丢弃/回滚语义和手工编辑完全一致。
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import Icon from "./Icon.vue";
import { cfg } from "../stores/config";
import { showToast } from "../stores/ui";

const props = defineProps<{ open: boolean; mode: "export" | "import" }>();
const emit = defineEmits<{ (e: "close"): void }>();

const boxEl = ref<HTMLElement | null>(null);
const preEl = ref<HTMLElement | null>(null);
const text = ref("");
const parseErr = ref("");
const scope = ref<"services" | "all">("services");

const authorized = ref(false);
function conceal() { authorized.value = false; }
onMounted(() => window.addEventListener("blur", conceal));
onUnmounted(() => window.removeEventListener("blur", conceal));
const exportText = computed(() => JSON.stringify(cfg, null, 2));

const parsed = computed<null | { accounts: number; services: number; retry: boolean; proxy: boolean; auth_token: boolean; data: any }>(() => {
  const raw = text.value.trim();
  if (!raw) return null;
  try {
    const data = JSON.parse(raw);
    if (!data || typeof data !== "object" || Array.isArray(data)) {
      parseErr.value = "顶层必须是一个对象（形如 { \"services\": [...] }）";
      return null;
    }
    const svcArr = Array.isArray(data.services) ? data.services : null;
    const accArr = Array.isArray(data.accounts) ? data.accounts : null;
    if (!svcArr && !accArr) {
      parseErr.value = "没有找到 services 或 accounts 数组，这不是一份可用的配置";
      return null;
    }
    const badSvc = svcArr?.findIndex((s: any) => !s || typeof s !== "object");
    if (badSvc != null && badSvc >= 0) {
      parseErr.value = `services[${badSvc}] 不是对象`;
      return null;
    }
    parseErr.value = "";
    return {
      accounts: accArr ? accArr.length : 0,
      services: svcArr ? svcArr.length : 0,
      retry: !!data.retry,
      proxy: !!data.proxy,
      auth_token: typeof data.auth_token === "string" && data.auth_token.length > 0,
      data,
    };
  } catch {
    parseErr.value = "JSON 解析失败，请检查格式与引号";
    return null;
  }
});

function onFile(e: Event) {
  const f = (e.target as HTMLInputElement).files?.[0];
  if (!f) return;
  const r = new FileReader();
  r.onload = () => {
    text.value = String(r.result || "");
    parseErr.value = "";
  };
  r.onerror = () => (parseErr.value = "文件读取失败");
  r.readAsText(f, "utf-8");
  (e.target as HTMLInputElement).value = "";
}

function doImport() {
  const p = parsed.value;
  if (!p) return;
  const d = p.data;
  if (scope.value === "services") {
    if (!Array.isArray(d.services)) {
      showToast("这份 JSON 里没有 services 数组", "error");
      return;
    }
    cfg.services = JSON.parse(JSON.stringify(d.services));
  } else {
    // 整份替换：保留面板自身的只读说明字段不明智（它们本来就是给用户看的），
    // 但既然用户选择「整个配置」，就按他给的来 —— 缺省键保持现状而不是删掉。
    for (const k of Object.keys(d)) {
      cfg[k] = JSON.parse(JSON.stringify(d[k]));
    }
  }
  const n = Array.isArray(d.services) ? d.services.length : 0;
  showToast(
    scope.value === "services"
      ? `已导入 ${n} 个服务到内存，点「保存配置」写入磁盘`
      : "已导入整份配置到内存，点「保存配置」写入磁盘",
    "success"
  );
  emit("close");
}

async function copyExport() {
  try {
    await navigator.clipboard.writeText(exportText.value);
    conceal();
    showToast("配置 JSON 已复制，请及时清理剪贴板", "success");
  } catch {
    showToast("复制失败：剪贴板权限被拒绝，可手动全选文本复制", "error");
    preEl.value?.focus();
  }
}

function downloadExport() {
  try {
    const blob = new Blob([exportText.value], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `o2a-config-${new Date().toISOString().slice(0, 10)}.json`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 2000);
    conceal();
    showToast("已导出配置文件", "success");
  } catch (e: any) {
    showToast(`导出失败：${String(e?.message || e)}`, "error");
  }
}

function onTab(e: KeyboardEvent) {
  const items = boxEl.value?.querySelectorAll<HTMLElement>(
    'button:not([disabled]), [href], input, select, textarea, [tabindex]:not([tabindex="-1"])'
  );
  if (!items || !items.length) return;
  const first = items[0];
  const last = items[items.length - 1];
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
    conceal();
    parseErr.value = "";
    text.value = "";
    if (!v) return;
    nextTick(() => boxEl.value?.focus());
  }
);
</script>

<style scoped>
.io-consent { display:flex; gap:6px; align-items:center; font-size:var(--fs-body); color:var(--err); }
.io-mask {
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
.io-box {
  width: 100%;
  max-width: 400px;
  max-height: 88vh;
  display: flex;
  flex-direction: column;
  background: var(--ink-1);
  border: 1px solid var(--line-2);
  border-radius: var(--r);
  box-shadow: var(--shadow);
  padding: 12px 14px 14px;
  outline: none;
}
.io-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 10px;
}
.io-head h2 {
  font-size: var(--fs-title);
  font-weight: 600;
  letter-spacing: -0.01em;
}
.io-note {
  font-size: var(--fs-body);
  color: var(--txt-2);
  line-height: 1.6;
  margin-bottom: 8px;
}
.io-note code {
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt);
}
.io-code {
  flex: 1;
  min-height: 180px;
  max-height: 320px;
  overflow: auto;
  margin: 0 0 10px;
  padding: 8px 9px;
  background: var(--ink-0);
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  line-height: 1.55;
  color: var(--txt-2);
  user-select: text;
  white-space: pre;
}
.io-input {
  width: 100%;
  min-height: 130px;
  max-height: 260px;
  resize: vertical;
  padding: 8px 9px;
  background: var(--ink-0);
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  font-size: var(--fs-fine);
  line-height: 1.55;
  color: var(--txt);
  user-select: text;
}
.io-input:focus {
  outline: none;
  border-color: var(--acc);
  box-shadow: var(--focus-ring);
}
.io-acts {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 10px;
}
.io-acts-top {
  margin: 0 0 7px;
  justify-content: flex-start;
}
.io-acts .btn {
  min-height: 28px;
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.io-file {
  position: relative;
  overflow: hidden;
  cursor: pointer;
}
.io-file input {
  position: absolute;
  inset: 0;
  opacity: 0;
  cursor: pointer;
}
.io-err {
  display: flex;
  align-items: flex-start;
  gap: 5px;
  margin-top: 7px;
  font-size: var(--fs-body);
  color: var(--err);
  line-height: 1.5;
}
.io-preview {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  margin-top: 8px;
}
.io-chip {
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--ink-2);
  border: 1px solid var(--line);
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt-2);
}
.io-scope {
  margin-top: 10px;
  padding: 0;
  border: none;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.io-legend {
  font-size: var(--fs-fine);
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--txt-3);
  margin-bottom: 5px;
}
.io-radio {
  display: flex;
  align-items: flex-start;
  gap: 6px;
  font-size: var(--fs-body);
  color: var(--txt);
  cursor: pointer;
}
.io-radio input {
  margin-top: 1px;
  accent-color: var(--acc);
}
.io-radio small {
  display: block;
  color: var(--txt-3);
  font-size: var(--fs-fine);
}
.iofade-enter-active,
.iofade-leave-active {
  transition: opacity 0.16s ease;
}
.iofade-enter-from,
.iofade-leave-to {
  opacity: 0;
}
</style>
