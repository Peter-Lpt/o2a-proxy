<template>
  <div class="cfg-view">
    <!-- 校验/保存失败：逐条列出，改一条少一条（不是只报第一条） -->
    <div v-if="saveErrors.length" class="band err" role="alert">
      <Icon name="alert" :size="13" class="ic" />
      <div class="body">
        <b>{{ saveErrors.length === 1 ? "有 1 处问题需要处理" : `有 ${saveErrors.length} 处问题需要处理` }}</b>
        <div class="u">
          <div v-for="(e, i) in saveErrors" :key="i">{{ e }}</div>
        </div>
      </div>
    </div>

    <!-- 运行中锁定：不是卡片，是一条锁条。破例停留在原地，给出唯一的解锁出口。 -->
    <div v-if="activeSvcRunning" class="lockbar" role="status">
      <span class="ic"><Icon name="lock" :size="13" /></span>
      <span class="msg">
        <b>运行中，字段已锁定</b>
        <span class="lock-sub" title="引擎只在启动时读一次配置，改动需重启才生效">改动需重启才生效</span>
      </span>
      <span class="acts">
        <button type="button" class="btn sm" @click="$emit('stop-service')">停止以编辑</button>
        <span class="sep-v"></span>
        <button type="button" class="btn sm ghost" @click="$emit('restart-service')" :disabled="restarting">重启</button>
      </span>
    </div>

    <form class="settings" @submit.prevent="$emit('save')">
      <SectionNav :labels="selected === ALL ? ['全局','重试','代理','位置','概览'] : ['协议','模型','监听与凭证']" />
      <!-- ============ 全部视图：全局设置 ============ -->
      <template v-if="selected === ALL">
        <section class="sec" tabindex="-1">
          <div class="sec-h"><span class="t">全局配置</span><span class="m">GLOBAL</span></div>
          <label>认证令牌 auth_token
            <SecretField v-model="cfg.auth_token" placeholder="留空 = 不校验（本机任意进程可用）" :disabled="anyRunning" />
          </label>
          <label class="inline">
            <input v-model="cfg.cache_stats_enabled" type="checkbox" class="cbx tgl" :disabled="anyRunning" />
            <span>启用缓存统计</span>
          </label>
          <div class="grid2">
            <label>保留天数
              <input v-model.number="cfg.cache_stats_retention_days" type="number" min="0" max="3650" title="0 = 保留全部（不做保留期清理）；其余为保留天数" :disabled="anyRunning" />
            </label>
            <label>统计目录
              <input v-model="cfg.cache_stats_dir" type="text" placeholder="留空使用默认" :disabled="anyRunning" />
            </label>
          </div>
          <div class="model-hint">留空使用默认目录：{{ status.statsDir || "…" }}；保留天数填 <b>0</b> = 保留全部（不清理）。聚合的启用与配置在顶部「聚合」标签的配置页。</div>
        </section>

        <section class="sec" tabindex="-1">
          <div class="sec-h"><span class="t">上游自动重试</span><span class="m">RETRY</span></div>
          <label class="inline">
            <input v-model="retryCfg.enabled" type="checkbox" class="cbx tgl" :disabled="anyRunning" />
            <span>启用自动重试（429/5xx 可重试错误按退避重放）</span>
          </label>
          <div class="grid2">
            <label>重试次数 max_attempts <input v-model.number="retryCfg.max_attempts" type="number" min="0" :disabled="anyRunning" /></label>
            <label>退避基数 base_ms <input v-model.number="retryCfg.base_ms" type="number" min="1" :disabled="anyRunning" /></label>
            <label>等待上限 max_ms <input v-model.number="retryCfg.max_ms" type="number" min="1" :disabled="anyRunning" /></label>
          </div>
          <div class="model-hint">关闭 = 透传（下游自带退避）；缺省 5 次 / 1s 起 / 30s 封顶。改动需重启生效。</div>
        </section>

        <section class="sec" tabindex="-1">
          <div class="sec-h"><span class="t">出网代理</span><span class="m">PROXY</span></div>
          <label class="inline">
            <input v-model="proxyCfg.enabled" type="checkbox" class="cbx tgl" :disabled="anyRunning" />
            <span>启用出网代理（关掉 TUN 时必需）</span>
          </label>
          <label>代理地址 url
            <SecretField v-model="proxyCfg.url" spellcheck="false" placeholder="http://127.0.0.1:6789（也支持 socks5://）" :disabled="anyRunning" />
          </label>
          <label>不走代理 no_proxy <span class="fc-sub">逗号分隔，留空 = 仅回环直连</span>
            <input v-model="proxyNoProxy" type="text" spellcheck="false" placeholder="例如 api.internal, 10.0.0.0/8" :disabled="anyRunning" />
          </label>
          <div class="model-hint">
            reqwest 不读 Windows 系统代理，关掉 TUN 后必须在此显式指定。环境变量优先：
            <code>O2A_PROXY_URL</code> &gt; <code>HTTPS_PROXY</code> &gt; <code>HTTP_PROXY</code> &gt; <code>ALL_PROXY</code>
            （命中即启用，url 可留空）；<code>127.0.0.1</code> / <code>localhost</code> / <code>::1</code> 恒直连。需重启生效。
          </div>
        </section>

        <section class="sec" tabindex="-1">
          <div class="sec-h"><span class="t">统一位置</span><span class="m">FILES</span></div>
          <label>位置目录
            <div class="field-row">
              <input v-model="cfgLocInput" type="text" spellcheck="false"
                     placeholder="目录绝对路径（也可填 config.json 文件路径）" :disabled="cfgLoc?.envLocked" />
              <button type="button" class="btn sm" @click="browseConfigDir" :disabled="cfgLoc?.envLocked">浏览</button>
              <button type="button" class="btn sm" @click="browseConfigFile" :disabled="cfgLoc?.envLocked">选文件</button>
            </div>
          </label>
          <div class="cfg-src">
            <span class="src-tag" :class="cfgLoc?.source">{{ srcLabel }}</span>
            <span class="cfg-src-acts">
              <button type="button" class="btn sm acc" @click="applyLocation" :disabled="cfgLoc?.envLocked">应用位置</button>
              <button type="button" class="btn sm ghost" @click="resetLocation">恢复默认</button>
            </span>
          </div>
          <div class="model-hint">
            六类文件都读写此目录；切换后立即重载，运行中的服务需重启（旧位置文件不自动迁移）。统计目录若单独配了 <code>cache_stats_dir</code> 以它为准。
            <template v-if="cfgLoc?.envLocked">当前由环境变量 <code>O2A_ROOT</code> 整体覆盖，本节不可编辑。</template>
            <template v-else-if="cfgLoc?.envOverrides?.length">以下单项被环境变量覆盖：<code>{{ cfgLoc.envOverrides.join(" / ") }}</code>。</template>
          </div>
        </section>

        <section class="sec" tabindex="-1">
          <div class="sec-h"><span class="t">概览</span><span class="m">SUMMARY</span></div>
          <div class="ov-rows">
            <div class="ov-row"><span class="ov-k">服务</span><b>{{ serviceList.length }}</b><span class="ov-sub">{{ runningCount }} 运行中 · {{ stoppedCount }} 已停止</span></div>
            <div class="ov-row"><span class="ov-k">账号</span><b>{{ accountList.length }}</b><span class="ov-sub">{{ accountBreakdown }}</span></div>
            <div class="ov-row"><span class="ov-k">端口</span><b>{{ portSummary }}</b><span class="ov-sub">每服务独立监听</span></div>
          </div>
          <div class="model-hint">先到「账号」页添加账号，再在服务里绑定；引擎按 client × 端点自动选透传或转换。</div>
        </section>
      </template>

      <!-- ============ 单服务视图 ============ -->
      <template v-else>
        <!-- 服务身份行：名称 + 运行标签 + 端口徽章 + 行内动作（复制 / 删除） -->
        <div v-if="activeSvc" class="svc-head">
          <div class="svc-id">
            <span class="svc-name">{{ activeSvc.comment || "未命名服务" }}</span>
            <span class="tag" :class="activeSvcRunning ? 'ok' : ''">{{ activeSvcRunning ? "运行中" : "已停止" }}</span>
            <span class="port">:{{ activeSvc.listen_address || "—" }}</span>
          </div>
          <div class="svc-head-acts">
            <button type="button" class="icon-btn" title="复制此服务" @click="$emit('clone')"><Icon name="copy" :size="13" /></button>
            <button type="button" class="icon-btn" title="删除此服务" :disabled="!activeSvc" @click="$emit('remove')"><Icon name="trash" :size="13" /></button>
          </div>
        </div>

        <section v-if="activeSvc" class="sec" tabindex="-1">
          <div class="sec-h"><span class="t">归属与协议</span><span class="m">LISTEN / UPSTREAM</span></div>
          <div v-if="activeSvcAccount" class="acc-mini">
            <div class="acc-mini-head">
              <span class="acc-mini-title">所属账号</span>
              <span class="acc-kind" :class="accKindClass(activeSvcAccount)">{{ accKindLabel(activeSvcAccount) }}</span>
              <button type="button" class="link-btn" @click="page = 'accounts'">管理账号 →</button>
            </div>
            <div class="acc-mini-eps">
              <div :title="activeSvcAccount.openai_url || '未配置 OpenAI 端点'">
                <span class="ep-lbl"><i class="ep-dot" :class="activeSvcAccount.openai_url ? 'oa' : 'off'"></i>OAI</span>
                <span class="acc-mini-ep" :class="{ none: !activeSvcAccount.openai_url }">{{ activeSvcAccount.openai_url || "未配置" }}</span>
              </div>
              <div :title="activeSvcAccount.anthropic_url || '未配置 Anthropic 端点'">
                <span class="ep-lbl"><i class="ep-dot" :class="activeSvcAccount.anthropic_url ? 'an' : 'off'"></i>ANT</span>
                <span class="acc-mini-ep" :class="{ none: !activeSvcAccount.anthropic_url }">{{ activeSvcAccount.anthropic_url || "未配置" }}</span>
              </div>
              <div :title="activeSvcAccount.image_url || '未配置 Images 端点（可由 openai_url 推导）'">
                <span class="ep-lbl"><i class="ep-dot" :class="activeSvcAccount.image_url ? 'oa' : 'off'"></i>IMG</span>
                <span class="acc-mini-ep" :class="{ none: !activeSvcAccount.image_url }">{{ activeSvcAccount.image_url || "未配置（可推导）" }}</span>
              </div>
              <div :title="activeSvcAccount.video_url || '未配置 Videos 端点（可由 openai_url 推导）'">
                <span class="ep-lbl"><i class="ep-dot" :class="activeSvcAccount.video_url ? 'oa' : 'off'"></i>VID</span>
                <span class="acc-mini-ep" :class="{ none: !activeSvcAccount.video_url }">{{ activeSvcAccount.video_url || "未配置（可推导）" }}</span>
              </div>
              <div :title="activeSvcAccount.speech_url || '未配置 TTS 端点（可由 openai_url 推导）'">
                <span class="ep-lbl"><i class="ep-dot" :class="activeSvcAccount.speech_url ? 'oa' : 'off'"></i>TTS</span>
                <span class="acc-mini-ep" :class="{ none: !activeSvcAccount.speech_url }">{{ activeSvcAccount.speech_url || "未配置（可推导）" }}</span>
              </div>
              <div :title="activeSvcAccount.transcription_url || '未配置 ASR 端点（可由 openai_url 推导）'">
                <span class="ep-lbl"><i class="ep-dot" :class="activeSvcAccount.transcription_url ? 'oa' : 'off'"></i>ASR</span>
                <span class="acc-mini-ep" :class="{ none: !activeSvcAccount.transcription_url }">{{ activeSvcAccount.transcription_url || "未配置（可推导）" }}</span>
              </div>
            </div>
          </div>
          <label>备注 comment
            <input v-model="draftComment" type="text" :disabled="activeSvcRunning" @change="commitComment" @blur="commitComment" />
          </label>
          <div v-if="commentErr" class="field-err">{{ commentErr }}</div>
          <div class="grid2">
            <label>账号 account
              <SelectBox v-model="activeSvc.account" :options="accountOptions" :disabled="activeSvcRunning" />
            </label>
            <label>客户端类型 client
              <SelectBox v-model="activeSvc.client" :options="clientOptions" :disabled="activeSvcRunning" />
            </label>
          </div>
          <div class="grid2">
            <label>入口协议 api
              <SelectBox v-model="activeSvc.api" :options="apiOptions" placeholder="默认（回退 client/自动识别）" allow-custom :disabled="activeSvcRunning" />
            </label>
            <label v-if="activeSvc.api === 'openai-responses' || activeSvc.api === 'openai-images' || activeSvc.api === 'openai-videos' || activeSvc.api === 'openai-audio'" class="upstream-api-label" title="上游原生协议：可透传或转协议">上游协议 upstream_api
              <SelectBox v-model="activeSvc.upstream_api" :options="upstreamApiOptions" :placeholder="activeSvc.api === 'openai-images' ? 'openai-images（默认，整包透传）' : activeSvc.api === 'openai-videos' ? 'openai-videos（默认，整包透传）' : activeSvc.api === 'openai-audio' ? 'openai-audio（默认，整包透传）' : ''" :disabled="activeSvcRunning" />
            </label>
            <label title="Anthropic thinking / Responses reasoning → 上游">思考透传 thinking_mode
              <SelectBox v-model="activeSvc.thinking_mode" :options="thinkingOptions" placeholder="auto（默认）" :disabled="activeSvcRunning" />
            </label>
          </div>
          <div class="proto-row"><span class="proto-lbl">实际入口</span><span class="proto-val">{{ entryProto }}</span></div>
        </section>

        <section v-if="activeSvc" class="sec" tabindex="-1">
          <div class="sec-h"><span class="t">模型</span><span class="m">MODEL</span></div>
          <label>主模型 model
            <div class="field-row">
              <SelectBox v-model="activeSvc.model" :options="fetchedModels" allow-custom placeholder="选择或输入模型" :disabled="activeSvcRunning" style="flex:1" />
              <button type="button" class="icon-btn" :class="{ spinning: modelRefreshing }" title="刷新模型列表" @click="$emit('refresh-models')"><Icon name="refresh" :size="12" /></button>
            </div>
          </label>
          <label class="inline">
            <input v-model="activeSvc.override_model" type="checkbox" class="cbx tgl" :disabled="activeSvcRunning" />
            <span title="关：透传客户端请求的模型名">覆盖客户端模型 override_model</span>
          </label>
          <label>可见模型 models <span class="fc-sub">留空不限制，需重启生效</span>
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
          <div class="model-hint" :class="{ err: modelHint.err }">{{ modelHint.text }}</div>
        </section>

        <section v-if="activeSvc" class="sec" tabindex="-1">
          <div class="sec-h"><span class="t">监听与凭证</span><span class="m">LISTEN</span></div>
          <div class="grid2">
            <label>监听端口 listen_address <input v-model="activeSvc.listen_address" type="number" min="1" max="65535" :disabled="activeSvcRunning" /></label>
            <label>监听地址 listen_host <input v-model="activeSvc.listen_host" type="text" placeholder="127.0.0.1" :disabled="activeSvcRunning" /></label>
          </div>
          <div v-if="exposedWithoutToken" class="band warn expose-warn">
            <Icon name="alert" :size="13" class="ic" />
            <div class="body">
              <b>这个服务会对同网段开放</b>
              <div class="u">
                <div>监听地址不是本机回环、又没设接入凭证：同网段任何人都能用这个账号的额度。</div>
                <div>引擎会拒绝启动这样的服务，请改听 127.0.0.1 或填一个 auth_token。</div>
              </div>
            </div>
          </div>
          <label>接入凭证 auth_token <span class="fc-sub">非空时客户端需带 Authorization: Bearer / x-api-key，需重启生效</span>
            <SecretField v-model="activeSvc.auth_token" placeholder="留空 = 不校验（本机任意进程可用）" :disabled="activeSvcRunning" />
          </label>
          <div class="grid2">
            <label>max_tokens <span class="fc-sub">留空 = 交上游缺省</span>
              <input v-model="activeSvc.max_tokens" type="number" min="1" placeholder="留空 = 不注入" :disabled="activeSvcRunning" />
            </label>
            <label class="inline">
              <input v-model="activeSvc.context_1m" type="checkbox" class="cbx tgl" :disabled="activeSvcRunning" />
              <span>1M 上下文</span>
            </label>
          </div>
          <div class="model-hint">{{ outHint }}</div>
        </section>

        <div v-if="!activeSvc" class="empty-tip">尚未配置服务，点击右上角「+」添加服务。</div>
      </template>

      <!-- 底部动作栏：每屏只有一个主操作（反色、加大），永远最右；
           破坏性动作与其它动作之间隔一根竖线。 -->
      <div class="actionbar">
        <span class="stat" :class="{ idle: !dirty }">
          {{ dirty ? dirtyCount + " 处改动未保存" : activeSvcRunning ? "运行中 · 只读" : "无未保存改动" }}
        </span>
        <span class="btns">
          <!-- 次级/工具动作在左，主操作永远最右（按钮规则第 2 条） -->
          <button type="button" class="icon-btn" title="打开 config.json" @click="api.openConfigFile()">
            <Icon name="scroll" :size="13" />
          </button>
          <button
            v-if="dirty"
            type="button"
            class="btn ghost sm"
            title="还原到上次保存的内容（会真正回滚内存里的改动）"
            @click="$emit('discard')"
          >丢弃</button>
          <span v-if="dirty" class="sep-v"></span>
          <button
            v-if="selected !== ALL && activeSvc"
            type="button"
            class="btn sm"
            :disabled="restarting || saving"
            :aria-busy="restarting"
            title="保存后重启该服务：auth_token / 重试 / 可见模型这类字段必须重启才生效"
            @click="$emit('save-and-restart')"
          >
            <Icon v-if="restarting" name="refresh" :size="11" class="spin" />
            {{ restarting ? "重启中…" : activeSvcRunning ? "保存并重启" : "保存并启动" }}
          </button>
          <button
            type="submit"
            class="btn solid lg"
            :disabled="saving"
            :aria-busy="saving"
          >
            <Icon v-if="saving" name="refresh" :size="12" class="spin" />
            {{ saving ? "保存中…" : "保存配置" }}
          </button>
        </span>
      </div>
    </form>
  </div>
</template>

<script setup lang="ts">
import SecretField from "../components/SecretField.vue";
//  配置页视图：从 PanelApp 零行为变更迁出。
// 共享状态（cfg / 选中服务 / 运行态 / 模型缓存 / 草稿）来自 stores；
// 保存 / 热重启 / 克隆 / 删除等编排动作经 emit 由 PanelApp 执行。
import { computed, onMounted, ref } from "vue";
import { open as tauriOpenDialog } from "@tauri-apps/plugin-dialog";
import { api } from "../api";
import { cfg, dirty, dirtyCount, page, status, selected, ALL } from "../stores/config";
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
import SectionNav from "../components/SectionNav.vue";
import Icon from "../components/Icon.vue";
import MultiSelect from "../components/MultiSelect.vue";
import SelectBox from "../components/SelectBox.vue";

withDefaults(
  defineProps<{
    saving?: boolean;
    restarting?: boolean;
    saveErrors?: string[];
  }>(),
  { saving: false, restarting: false, saveErrors: () => [] }
);

const emit = defineEmits<{
  (e: "save"): void;
  (e: "save-and-restart"): void;
  (e: "discard"): void;
  (e: "restart-service"): void;
  (e: "stop-service"): void;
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
// 只列非零项：430 宽下「0 双协议 · 8 OpenAI · 0 Anthropic」会顶到屏幕外，
// 而且零值本身不提供信息——没有的那一类不必占位。
const accountBreakdown = computed(() => {
  const parts: string[] = [];
  if (dualCount.value) parts.push(`${dualCount.value} 双协议`);
  if (oaCount.value) parts.push(`${oaCount.value} OpenAI`);
  if (anCount.value) parts.push(`${anCount.value} Anthropic`);
  return parts.length ? parts.join(" · ") : "都还没配端点";
});
const portSummary = computed(() => {
  const ports = (cfg.services || []).map((s: any) => s.listen_address).filter((p: any) => p);
  if (!ports.length) return "—";
  const n = ports.map(Number);
  return Math.min(...n) === Math.max(...n) ? String(n[0]) : `${Math.min(...n)}–${Math.max(...n)}`;
});
</script>
<style scoped>
/* 配置页局部样式：所有通用件（.sec / .lockbar / .actionbar / .band / .port / .tag）
   都在 styles.css 里，这里只留本页独有的两小块。 */
.cfg-view { padding-bottom: 0; }
.spin { animation: spin 0.8s linear infinite; }

/* 服务身份行：名称 + 运行标签 + 端口徽章，右侧两个图标动作 */
.svc-head {
  display: flex; align-items: center; gap: 8px;
  padding: 4px 0 11px;
}
.svc-id { display: inline-flex; align-items: center; gap: 7px; min-width: 0; }
.svc-name {
  font-size: 15px; font-weight: 700; color: var(--txt);
  letter-spacing: -0.01em;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}
.svc-head-acts { display: inline-flex; align-items: center; gap: 2px; margin-left: auto; flex: none; }

/* 锁条副文：能截就截，绝不压到右边动作上 */
.lock-sub {
  color: var(--txt-3); font-size: var(--fs-fine);
  min-width: 0; flex: 1 1 auto;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}

/* 位置来源 + 动作：一行，来源在左，动作贴右 */
.cfg-src {
  display: flex; align-items: center; gap: 8px;
  margin: -2px 0 6px;
}
.cfg-src-acts { display: inline-flex; align-items: center; gap: 6px; margin-left: auto; }

/* 勾选框与开关的外观统一在 styles.css 的全局规则里（input[type=checkbox] 与 .cbx.tgl），
   这里不再重复定义 .cbx——两套规则叠加时会互相覆盖背景色，是上一轮「勾选框发灰」的原因。 */

/* 别名映射：textarea 与输入框同底同边 */
.map-editor { width: 100%; }
.map-editor textarea {
  display: block; width: 100%; box-sizing: border-box;
  background: var(--ink-1); border: 1px solid var(--line);
  border-radius: var(--r-sm); padding: 8px 9px;
  font-family: var(--font-mono); font-size: var(--fs-label); line-height: 1.6;
  color: var(--txt); outline: none; resize: vertical; min-height: 64px;
  transition: border-color var(--t-hover), box-shadow var(--t-hover);
}
.map-editor textarea:focus { border-color: var(--acc); box-shadow: 0 0 0 3px var(--acc-2); }
.map-editor-tip { margin-top: 3px; font-size: var(--fs-fine); color: var(--txt-3); line-height: 1.5; }

/* 暴露风险提示：band.warn 已是通用件，这里只取消它的下边距叠加 */
.expose-warn { margin: 2px 0 10px; }
</style>
