<template>
  <div>
    <div v-if="activeSvcRunning" class="cfg-lock">
      <span class="cfg-lock-msg"><Icon name="lock" :size="13" /> 服务「{{ activeSvc.comment }}」运行中，该服务配置已锁定</span>
      <button class="btn btn-sm" @click="api.stopService(activeSvc.id || activeSvc.comment)">停止该代理以编辑</button>
    </div>
    <form @submit.prevent="$emit('save')">
      <!-- 全部视图：全局配置 + 概览 -->
      <template v-if="selected === ALL">
        <div class="card form-card">
          <div class="fc-h">全局配置 <span class="fc-sub">作用于所有服务</span></div>
          <label>认证令牌 auth_token <span class="fc-sub" style="font-weight:400" title="全局兜底，服务级可覆盖">（需重启生效）</span>
            <input v-model="cfg.auth_token" type="text" placeholder="留空 = 不校验（本机任意进程可用）" :disabled="anyRunning" />
          </label>
          <label class="inline"><input v-model="cfg.cache_stats_enabled" type="checkbox" :disabled="anyRunning" /><span>启用缓存统计</span></label>
          <div class="model-hint">聚合的启用与配置：顶部选中「聚合」后的聚合配置页。</div>
          <div class="grid2">
            <label>保留天数 <input v-model.number="cfg.cache_stats_retention_days" type="number" min="0" max="3650" title="0 = 保留全部（不做保留期清理）；其余为保留天数" :disabled="anyRunning" /></label>
            <label>统计目录 <input v-model="cfg.cache_stats_dir" type="text" placeholder="留空使用默认" :disabled="anyRunning" /></label>
          </div>
          <div class="model-hint">留空使用默认目录：{{ status.statsDir || "…" }}；保留天数填 <b>0</b> = 保留全部（不清理）</div>
        </div>
        <div class="card form-card">
          <div class="fc-h">上游自动重试 retry <span class="fc-sub">作用于所有服务（需重启生效）</span></div>
          <label class="inline"><input v-model="retryCfg.enabled" type="checkbox" :disabled="anyRunning" /><span>启用自动重试（429/5xx 可重试错误按退避重放）</span></label>
          <div class="grid2">
            <label>重试次数 max_attempts <input v-model.number="retryCfg.max_attempts" type="number" min="0" :disabled="anyRunning" /></label>
            <label>退避基数 base_ms <input v-model.number="retryCfg.base_ms" type="number" min="1" :disabled="anyRunning" /></label>
            <label>等待上限 max_ms <input v-model.number="retryCfg.max_ms" type="number" min="1" :disabled="anyRunning" /></label>
          </div>
          <div class="model-hint">关闭 = 透传（下游自带退避）；缺省 5 次 / 1s 起 / 30s 封顶。</div>
        </div>
        <div class="card form-card">
          <div class="fc-h">出网代理 proxy <span class="fc-sub">作用于所有服务（需重启生效）</span></div>
          <label class="inline"><input v-model="proxyCfg.enabled" type="checkbox" :disabled="anyRunning" /><span>启用出网代理（关掉 TUN 时必需）</span></label>
          <label>代理地址 url
            <input v-model="proxyCfg.url" type="text" spellcheck="false" placeholder="http://127.0.0.1:6789（也支持 socks5://）" :disabled="anyRunning" />
          </label>
          <label>不走代理 no_proxy <span class="fc-sub" style="font-weight:400">逗号分隔，留空 = 仅回环直连</span>
            <input v-model="proxyNoProxy" type="text" spellcheck="false" placeholder="例如 api.internal, 10.0.0.0/8" :disabled="anyRunning" />
          </label>
          <div class="model-hint">
            reqwest 不读 Windows 系统代理，关掉 TUN 后必须在此显式指定。环境变量优先：
            <code>O2A_PROXY_URL</code> &gt; <code>HTTPS_PROXY</code> &gt; <code>HTTP_PROXY</code> &gt; <code>ALL_PROXY</code>
            （命中即启用，url 可留空）；<code>127.0.0.1</code> / <code>localhost</code> / <code>::1</code> 恒直连。
          </div>
        </div>
        <div class="card form-card">
          <div class="fc-h">统一位置 <span class="fc-sub">配置 / 密钥 / 定价 / 套餐 / 统计 / 日志的共同目录</span></div>
          <label>位置目录
            <div class="field-row">
              <input v-model="cfgLocInput" type="text" spellcheck="false"
                     placeholder="目录绝对路径（也可填 config.json 文件路径）" :disabled="cfgLoc?.envLocked" />
              <button type="button" class="btn btn-sm" @click="browseConfigDir" :disabled="cfgLoc?.envLocked">浏览目录</button>
              <button type="button" class="btn btn-sm" @click="browseConfigFile" :disabled="cfgLoc?.envLocked">选 config.json</button>
            </div>
          </label>
          <div class="model-hint">
            来源：<span class="src-tag" :class="cfgLoc?.source">{{ srcLabel }}</span>
          </div>
          <div class="form-actions" style="margin-top:8px">
            <button type="button" class="btn btn-sm btn-primary" @click="applyLocation" :disabled="cfgLoc?.envLocked">应用位置</button>
            <button type="button" class="btn btn-sm" @click="resetLocation">恢复默认</button>
          </div>
          <p class="hint">六类文件都读写此目录；切换后立即重载，运行中的服务需重启（旧位置文件不自动迁移）。统计目录若单独配了 <code>cache_stats_dir</code> 以它为准。
            <template v-if="cfgLoc?.envLocked">当前由环境变量 <code>O2A_ROOT</code> 整体覆盖，本卡片不可编辑。</template>
            <template v-else-if="cfgLoc?.envOverrides?.length">以下单项被环境变量覆盖：<code>{{ cfgLoc.envOverrides.join(" / ") }}</code>。</template>
          </p>
        </div>
        <div class="card form-card">
          <div class="fc-h">概览</div>
          <div class="ov-rows">
            <div class="ov-row"><span class="ov-k">服务</span><b>{{ serviceList.length }}</b><span class="ov-sub">{{ runningCount }} 运行中 · {{ stoppedCount }} 已停止</span></div>
            <div class="ov-row"><span class="ov-k">账号</span><b>{{ accountList.length }}</b><span class="ov-sub">{{ dualCount }} 双协议 · {{ oaCount }} OpenAI · {{ anCount }} Anthropic</span></div>
            <div class="ov-row"><span class="ov-k">端口</span><b>{{ portSummary }}</b><span class="ov-sub">每服务独立监听</span></div>
          </div>
          <p class="hint">先到「账号」页添加账号，再在服务里绑定；引擎按 client × 端点自动选透传或转换。</p>
        </div>
      </template>
      <!-- 单独服务视图：该服务配置 -->
      <template v-else>
        <div class="card form-card">
          <div class="fc-h">服务配置 <span class="fc-sub">{{ activeSvc?.comment || "未配置" }}</span></div>
          <div v-if="activeSvc">
            <div v-if="activeSvcAccount" class="acc-mini">
              <span class="acc-mini-title">所属账号</span>
              <span class="acc-kind" :class="accKindClass(activeSvcAccount)">{{ accKindLabel(activeSvcAccount) }}</span>
              <span class="acc-mini-ep oa">{{ activeSvcAccount.openai_url || "无 OpenAI 端点" }}</span>
              <span class="acc-mini-ep an">{{ activeSvcAccount.anthropic_url || "无 Anthropic 端点" }}</span>
              <button type="button" class="link-btn" @click="page = 'accounts'">管理账号 →</button>
            </div>
            <label>备注 comment
              <input v-model="draftComment" type="text" :disabled="activeSvcRunning"
                     @change="commitComment" @blur="commitComment" />
            </label>
            <div v-if="commentErr" class="field-err">{{ commentErr }}</div>
            <label>账号 account
              <SelectBox v-model="activeSvc.account" :options="accountOptions" :disabled="activeSvcRunning" />
            </label>
            <label>客户端类型 client
              <SelectBox v-model="activeSvc.client" :options="clientOptions" :disabled="activeSvcRunning" />
            </label>
            <label>入口协议 api
              <SelectBox v-model="activeSvc.api" :options="apiOptions" placeholder="默认（回退 client/自动识别）" allow-custom :disabled="activeSvcRunning" />
            </label>
            <label v-if="activeSvc.api === 'openai-responses'" class="upstream-api-label" title="上游原生支持 Responses 时选透传">上游协议 upstream_api
              <SelectBox v-model="activeSvc.upstream_api" :options="upstreamApiOptions" :disabled="activeSvcRunning" />
            </label>
            <label title="Anthropic thinking / Responses reasoning → 上游">思考透传 thinking_mode
              <SelectBox v-model="activeSvc.thinking_mode" :options="thinkingOptions" placeholder="auto（默认）" :disabled="activeSvcRunning" />
            </label>
            <div class="proto-row"><span class="proto-lbl">入口协议</span><span class="proto-val">{{ entryProto }}</span></div>
            <label>主模型 model
              <div class="field-row">
                <SelectBox v-model="activeSvc.model" :options="fetchedModels" allow-custom placeholder="选择或输入模型" :disabled="activeSvcRunning" style="flex:1" />
                <button type="button" class="icon-btn" :class="{ spinning: modelRefreshing }" title="刷新模型列表" @click="$emit('refresh-models')"><Icon name="refresh" :size="12" /></button>
              </div>
            </label>
            <label class="inline"><input v-model="activeSvc.override_model" type="checkbox" :disabled="activeSvcRunning" /><span title="关：透传客户端请求的模型名">覆盖客户端模型 override_model</span></label>
            <label>可见模型 models <span class="fc-sub" style="font-weight:400">（留空不限制；需重启生效）</span>
              <MultiSelect v-model="activeSvcModels" :options="fetchedModels" :locked="activeSvc?.model || ''" :disabled="activeSvcRunning" />
            </label>
            <label>白名单外请求 model_policy
              <SelectBox v-model="activeSvc.model_policy" :options="policyOptions" placeholder="clamp（默认）" :disabled="activeSvcRunning" />
            </label>
            <label title="统计记对外名，实际转发用上游名">别名映射 models_map
              <div class="map-editor">
                <textarea v-model="modelsMapDraft" rows="3" spellcheck="false" :disabled="activeSvcRunning"
                          placeholder="claude-sonnet-4=deepseek-v4-flash" @change="commitModelsMap"></textarea>
              </div>
            </label>
            <div class="grid2">
              <label>监听端口 listen_address <input v-model="activeSvc.listen_address" type="number" min="1" max="65535" :disabled="activeSvcRunning" /></label>
              <label>监听地址 listen_host <input v-model="activeSvc.listen_host" type="text" placeholder="127.0.0.1" :disabled="activeSvcRunning" /></label>
            </div>
            <div v-if="exposedWithoutToken" class="expose-warn">
              监听地址不是本机回环、又没设接入凭证：同网段任何人都能用这个账号的额度。
              引擎会拒绝启动这样的服务，请改听 127.0.0.1 或填一个 auth_token。
            </div>
            <label>接入凭证 auth_token <span class="fc-sub" style="font-weight:400" title="非空时客户端需带 Authorization: Bearer / x-api-key">（需重启生效）</span>
              <input v-model="activeSvc.auth_token" type="text" placeholder="留空 = 不校验（本机任意进程可用）" :disabled="activeSvcRunning" />
            </label>
            <div class="grid2">
              <label>max_tokens <span class="fc-sub" style="font-weight:400" title="留空 = 不注入 max_tokens，由上游用自己的缺省输出预算；填了才会覆盖客户端请求里缺失的上限">（留空 = 不注入）</span>
                <input v-model="activeSvc.max_tokens" type="number" min="1" placeholder="留空 = 交上游缺省" :disabled="activeSvcRunning" />
              </label>
              <label class="inline"><input v-model="activeSvc.context_1m" type="checkbox" :disabled="activeSvcRunning" /><span>1M 上下文</span></label>
            </div>
            <div class="model-hint">{{ outHint }}</div>
          </div>
          <div v-else class="hint">尚未配置服务，点击右上角「添加服务」。</div>
          <div class="model-hint" :class="{ err: modelHint.err }">{{ modelHint.text }}</div>
        </div>
      </template>

      <div class="form-actions">
        <button type="submit" class="btn btn-primary" :class="{ attn: dirty && !activeSvcRunning }" :disabled="activeSvcRunning">保存配置</button>
        <button v-if="selected !== ALL && activeSvc" type="button" class="btn btn-primary"
                :disabled="!activeSvcRunning" title="停止 → 用新配置重新启动该服务"
                @click="$emit('save-and-restart')">保存并重启</button>
        <button v-if="selected !== ALL && activeSvc" type="button" class="btn" @click="$emit('clone')"
                title="复制当前服务配置，自动分配下一个空闲端口">克隆</button>
        <button v-if="selected !== ALL" type="button" class="btn btn-danger" @click="$emit('remove')" :disabled="activeSvcRunning || !activeSvc">删除此服务</button>
        <button type="button" class="btn" @click="api.openConfigFile()">打开 config.json</button>
      </div>
    </form>
  </div>
</template>

<script setup lang="ts">
//  配置页视图：从 PanelApp 零行为变更迁出。
// 共享状态（cfg / 选中服务 / 运行态 / 模型缓存 / 草稿）来自 stores；
// 保存 / 热重启 / 克隆 / 删除等编排动作经 emit 由 PanelApp 执行。
import { computed, onMounted, ref } from "vue";
import { open as tauriOpenDialog } from "@tauri-apps/plugin-dialog";
import { api } from "../api";
import { cfg, page, status, selected, ALL, dirty } from "../stores/config";
import {
  accountOptions,
  accKindClass,
  accKindLabel,
  activeSvc,
  activeSvcAccount,
  activeSvcModels,
  activeSvcRunning,
  anyRunning,
  commitComment,
  commitModelsMap,
  commentErr,
  draftComment,
  entryProto,
  fetchedModels,
  modelsMapDraft,
  outHint,
  policyOptions,
  runningMap,
  serviceList,
  clientOptions,
  apiOptions,
  upstreamApiOptions,
  thinkingOptions,
} from "../stores/services";
import { modelHint, modelRefreshing } from "../composables/useModels";
import Icon from "../components/Icon.vue";
import MultiSelect from "../components/MultiSelect.vue";
import SelectBox from "../components/SelectBox.vue";

const emit = defineEmits<{
  (e: "save"): void;
  (e: "save-and-restart"): void;
  (e: "clone"): void;
  (e: "remove"): void;
  (e: "refresh-models"): void;
  (e: "reload"): void;
}>();

// 监听地址 + 凭证的组合检查：非回环监听且无凭证 = 额度对局域网开放（引擎会拒绝启动）
// 回环口径与 `engine/src/state.rs::is_loopback_host` 同口径，改动需同步：
// 少认一种写法就会对引擎放行的配置误报「引擎会拒绝启动」（如展开式 IPv6 回环）。
function isLoopbackHost(host: any): boolean {
  const h = String(host ?? "").trim().replace(/^\[|\]$/g, "").toLowerCase();
  return (
    h === "" ||
    h === "localhost" ||
    h === "::1" ||
    h === "0:0:0:0:0:0:0:1" ||
    h.startsWith("127.")
  );
}
const exposedWithoutToken = computed(() => {
  const s: any = activeSvc.value;
  return !!s && !isLoopbackHost(s.listen_host) && !String(s.auth_token ?? "").trim();
});

// ---------- 统一位置（仅本页 UI 状态） ----------
const cfgLoc = ref<any>(null);
const cfgLocInput = ref("");
const srcLabel = computed(() => {
  const s = cfgLoc.value?.source;
  if (s === "env") return "环境变量（优先级最高）";
  if (s === "settings") return "UI 设置";
  if (s === "green") return "绿色版默认目录";
  return "默认位置（引擎根 / 项目根）";
});

onMounted(async () => {
  try {
    cfgLoc.value = await api.getConfigLocation();
    cfgLocInput.value = cfgLoc.value?.base || cfgLoc.value?.config || "";
  } catch (e) {
    cfgLoc.value = null;
  }
});

/** 选文件 / 选目录：走 Tauri dialog 插件，取消时返回 null。 */
async function pickPath(opts: {
  title: string;
  directory: boolean;
  filters?: { name: string; extensions: string[] }[];
}): Promise<string | null> {
  return tauriOpenDialog({
    title: opts.title,
    multiple: false,
    directory: opts.directory,
    filters: opts.filters,
  });
}

async function browseConfigFile() {
  const sel = await pickPath({
    title: "选择 config.json（以其所在目录为统一位置）",
    directory: false,
    filters: [{ name: "JSON 配置", extensions: ["json"] }],
  });
  if (typeof sel === "string" && sel) cfgLocInput.value = sel;
}

async function browseConfigDir() {
  const sel = await pickPath({
    title: "选择统一位置目录（存放配置 / 定价 / 统计 / 日志）",
    directory: true,
  });
  if (typeof sel === "string" && sel) cfgLocInput.value = sel;
}

async function applyLocation() {
  const p = cfgLocInput.value.trim();
  if (!p) return;
  cfgLoc.value = await api.setConfigLocation(p);
  cfgLocInput.value = cfgLoc.value?.base || cfgLoc.value?.config || p;
  emit("reload");
}

async function resetLocation() {
  cfgLoc.value = await api.setConfigLocation("");
  cfgLocInput.value = cfgLoc.value?.base || cfgLoc.value?.config || "";
  emit("reload");
}

// ---------- 概览计数 ----------
const accountList = computed(() => cfg.accounts || []);

// retry 块 UI 兜底：配置缺省/非法时显示默认态（保存时由 PanelApp normalizeConfig 定形）
const retryCfg = computed<any>(() => {
  if (!cfg.retry || typeof cfg.retry !== "object" || Array.isArray(cfg.retry)) {
    cfg.retry = { enabled: false, max_attempts: 5, base_ms: 1000, max_ms: 30000 };
  }
  return cfg.retry;
});

// proxy 块 UI 兜底：配置缺省/非法时显示默认态（保存时由 PanelApp normalizeConfig 定形）
const proxyCfg = computed<any>(() => {
  if (!cfg.proxy || typeof cfg.proxy !== "object" || Array.isArray(cfg.proxy)) {
    cfg.proxy = { enabled: false, url: "", no_proxy: [] };
  }
  if (!Array.isArray(cfg.proxy.no_proxy)) cfg.proxy.no_proxy = [];
  return cfg.proxy;
});

// no_proxy 用逗号分隔的文本框编辑：数组 ⇄ 文本双向同步（保存时由 normalizeConfig 去空/去重）
const proxyNoProxy = computed<string>({
  get: () => proxyCfg.value.no_proxy.join(", "),
  set: (v: string) => {
    proxyCfg.value.no_proxy = String(v || "")
      .split(",")
      .map((x: string) => x.trim())
      .filter(Boolean);
  },
});
const runningCount = computed(() => Object.values(runningMap.value).filter(Boolean).length);
const stoppedCount = computed(() => Math.max(0, serviceList.value.length - runningCount.value));
const dualCount = computed(
  () => (cfg.accounts || []).filter((a: any) => String(a.openai_url || "").trim() && String(a.anthropic_url || "").trim()).length
);
const oaCount = computed(
  () => (cfg.accounts || []).filter((a: any) => String(a.openai_url || "").trim() && !String(a.anthropic_url || "").trim()).length
);
const anCount = computed(
  () => (cfg.accounts || []).filter((a: any) => !String(a.openai_url || "").trim() && String(a.anthropic_url || "").trim()).length
);
const portSummary = computed(() => {
  const ports = (cfg.services || []).map((s: any) => s.listen_address).filter((p: any) => p);
  if (!ports.length) return "—";
  const n = ports.map(Number);
  return Math.min(...n) === Math.max(...n) ? String(n[0]) : `${Math.min(...n)}–${Math.max(...n)}`;
});
</script>
<style scoped>
.expose-warn {
  margin: 0 0 10px;
  padding: 7px 9px;
  border: 1px solid var(--border);
  border-left: 3px solid #e5534b;
  border-radius: 6px;
  background: var(--bg);
  color: #e5534b;
  font-size: 11px;
  line-height: 1.6;
}
.map-editor {
  width: 100%;
}
.map-editor textarea {
  display: block;
  width: 100%;
  box-sizing: border-box;
  background: var(--bg);
  border: 1px solid var(--border-soft);
  border-radius: 8px;
  padding: 8px 10px;
  font-family: var(--font-mono);
  font-size: 11.5px;
  line-height: 1.6;
  color: var(--text);
  outline: none;
  resize: vertical;
  min-height: 64px;
  transition: border-color 0.15s, box-shadow 0.15s;
}
.map-editor textarea:focus {
  border-color: var(--blue);
  box-shadow: 0 0 0 3px rgba(79, 140, 255, 0.15);
}
.map-editor-tip {
  margin-top: 3px;
  font-size: 10.5px;
  color: var(--muted-2);
  line-height: 1.5;
}
</style>
