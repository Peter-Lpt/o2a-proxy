<template>
  <div class="acc-view">
    <div v-if="saveErrors.length" class="band err" role="alert">
      <div class="body"><b>请修正后再保存</b><div class="u"><div v-for="error in saveErrors" :key="error">{{ error }}</div></div></div>
    </div>
    <div class="account-tools">
      <label class="lookup">
        <Icon name="search" :size="14" />
        <input v-model="query" placeholder="搜索账号或端点" aria-label="搜索账号或端点" @keydown.esc="query = ''" />
        <button v-if="query" type="button" aria-label="清空搜索" @click="query = ''"><Icon name="x" :size="12"/></button>
      </label>
      <button type="button" class="btn solid sm" @click="addAccount"><Icon name="plus" :size="12" /> 新建账号</button>
    </div>
    <section class="slab acc-slab">
      <div class="slab-h">
        <div class="seg" aria-label="账号筛选">
          <button v-for="f in scopes" :key="f.value" :class="{on: scope === f.value}" :aria-pressed="scope === f.value"
            @click="scope = f.value">{{ f.label }} {{ f.count }}</button>
        </div>
        <button v-if="dirty" class="btn sm" @click="$emit('save')">保存配置</button>
        <span v-else class="m">上游账号</span>
      </div>
      <div v-if="!visible.length" class="blank">
        {{ accountList.length ? '没有匹配的账号' : '新建账号后即可配置 API Key 和端点' }}
        <button v-if="accountList.length" class="btn sm" @click="resetFilter">重置筛选</button>
      </div>
      <div v-for="acc in visible" :key="acc.id" class="acc-card" :class="{expanded: opened === acc.id}">
      <button type="button" class="acc-row" :aria-expanded="opened === acc.id" @click="toggle(acc.id)">
        <span class="badge" :class="accKindClass(acc)">{{ Array.from(String(acc.name || acc.id))[0]?.toUpperCase() }}</span>
        <span class="account-name">
          <b :title="acc.name || acc.id">{{ acc.name || acc.id }}</b>
          <span>{{ accKindLabel(acc) }} · {{ accDirect(acc) ? "直达" : accScopeLabel(acc) + " 个服务" }}</span>
        </span>
        <span class="acc-metrics">
          <span class="kv"><span>今日{{ accShowFee(acc) ? "费用" : "请求" }}</span><b>{{ accTodayValue(acc) }}</b></span>
          <span class="kv"><span>本月{{ accShowFee(acc) ? "费用" : "请求" }}</span><b>{{ accMonthValue(acc) }}</b></span>
        </span>
        <Icon name="chevron-down" :size="12"/>
      </button>
      <div v-if="opened === acc.id" class="account-detail">
      <template v-if="editingAcc === acc.id">
        <div class="acc-edit">
          <label>账号名称
            <input v-model="acc.name" type="text" spellcheck="false" placeholder="如：阿里云 DashScope" />
          </label>
          <label>API Key
            <SecretField v-model="acc.api_key" placeholder="sk-…" @input="resetTest" />
          </label>
          <div class="ep-grid">
            <label class="ep-field">
              <span class="ep-tag oa">OpenAI</span>
              <input v-model="acc.openai_url" type="text" spellcheck="false" autocomplete="off" placeholder="https://…/v1 或 chat/completions 完整地址" @input="resetTest" />
            </label>
            <label class="ep-field">
              <span class="ep-tag an">Anthropic</span>
              <input v-model="acc.anthropic_url" type="text" spellcheck="false" autocomplete="off" placeholder="https://api.anthropic.com/v1/messages" />
            </label>
          </div>
          <label class="ep-field" style="display: flex">
            <span class="ep-tag" style="background: var(--acc-2); color: var(--acc)">Images</span>
            <input v-model="acc.image_url" type="text" spellcheck="false" autocomplete="off" placeholder="图片端点（可选）：完整 URL；留空由 openai_url 推导 /images/generations" />
          </label>
          <label class="ep-field" style="display: flex">
            <span class="ep-tag" style="background: var(--acc-2); color: var(--acc)">Videos</span>
            <input v-model="acc.video_url" type="text" spellcheck="false" autocomplete="off" placeholder="视频端点（可选）：/v1/videos 或 DashScope video-synthesis 完整 URL；留空由 openai_url 推导" />
          </label>
          <label class="ep-field" style="display: flex">
            <span class="ep-tag" style="background: var(--acc-2); color: var(--acc)">TTS</span>
            <input v-model="acc.speech_url" type="text" spellcheck="false" autocomplete="off" placeholder="语音合成端点（可选）：/v1/audio/speech 或 DashScope SpeechSynthesizer 完整 URL；留空由 openai_url 推导" />
          </label>
          <label class="ep-field" style="display: flex">
            <span class="ep-tag" style="background: var(--acc-2); color: var(--acc)">ASR</span>
            <input v-model="acc.transcription_url" type="text" spellcheck="false" autocomplete="off" placeholder="语音识别端点（可选）：/v1/audio/transcriptions 或 DashScope multimodal-generation 完整 URL；留空由 openai_url 推导" />
          </label>
          <div class="field-row">
            <button class="btn btn-sm" type="button" @click="testAccount">测试连接</button>
            <span class="model-hint" :class="{ err: accHint.err }">{{ accHint.text || '使用当前密钥查询 OpenAI 端点的模型列表' }}</span>
          </div>
          <div class="grid2">
            <label>max_tokens <span class="fc-sub">留空 = 未声明</span>
              <input v-model="acc.max_tokens" type="number" min="1" step="1" placeholder="输出上限" />
            </label>
            <label class="inline">
              <input v-model="acc.context_1m" type="checkbox" class="cbx tgl" />
              <span>1M 上下文</span>
            </label>
          </div>
          <label>思考透传 thinking_mode
            <SelectBox
              :model-value="accThinkingMode(acc)"
              :options="ACC_THINKING_OPTIONS"
              placeholder="自动（未声明）"
              @update:model-value="(v: string) => setAccThinkingMode(acc, v)"
            />
          </label>
          <label>计价 pricing
            <div class="field-row">
              <SelectBox
                :model-value="accPricingMode(acc)"
                :options="ACC_PRICING_MODES"
                placeholder="无（未声明）"
                style="flex: 1"
                @update:model-value="(v: string) => setAccPricingMode(acc, v)"
              />
              <input
                :value="accPricingPlan(acc)"
                type="text"
                spellcheck="false"
                :placeholder="accPricingMode(acc) ? 'plan（可留空）' : '先选计价模式'"
                :disabled="!accPricingMode(acc)"
                style="flex: 1"
                @input="setAccPricingPlan(acc, ($event.target as HTMLInputElement).value)"
              />
            </div>
          </label>
          <div class="model-hint">账号直达转发时的输出上限 / 上下文标记 / 思考参数 / 计价；留空 = 未声明（按端点与额度来源自动推断）。</div>
          <div class="acc-edit-acts">
            <button type="button" class="btn solid sm" @click="$emit('save')">保存配置</button>
            <button type="button" class="btn ghost sm" @click="editingAcc = null">收起</button>
            <span class="acc-edit-tip">同 Key 多端点复用；保存后该账号下所有服务生效</span>
          </div>
        </div>
      </template>
      <template v-else>
        <div class="acc-endpoints">
          <div>
            <span class="ep-lbl"><span class="ep-dot" :class="acc.openai_url ? 'oa' : 'off'"></span>OpenAI</span>
            <span class="ep-val" :class="{ empty: !acc.openai_url }" :title="maskedEndpoint(acc.openai_url) || '未配置'">{{ maskedEndpoint(acc.openai_url) || "未配置" }}</span>
          </div>
          <div>
            <span class="ep-lbl"><span class="ep-dot" :class="acc.anthropic_url ? 'an' : 'off'"></span>Anthropic</span>
            <span class="ep-val" :class="{ empty: !acc.anthropic_url }" :title="maskedEndpoint(acc.anthropic_url) || '未配置'">{{ maskedEndpoint(acc.anthropic_url) || "未配置" }}</span>
          </div>
          <div>
            <span class="ep-lbl"><span class="ep-dot" :class="acc.image_url ? 'oa' : 'off'"></span>Images</span>
            <span class="ep-val" :class="{ empty: !acc.image_url }" :title="maskedEndpoint(acc.image_url) || '未配置（可由 openai_url 推导）'">{{ maskedEndpoint(acc.image_url) || "未配置（可推导）" }}</span>
          </div>
          <div>
            <span class="ep-lbl"><span class="ep-dot" :class="acc.video_url ? 'oa' : 'off'"></span>Videos</span>
            <span class="ep-val" :class="{ empty: !acc.video_url }" :title="maskedEndpoint(acc.video_url) || '未配置（可由 openai_url 推导）'">{{ maskedEndpoint(acc.video_url) || "未配置（可推导）" }}</span>
          </div>
          <div>
            <span class="ep-lbl"><span class="ep-dot" :class="acc.speech_url ? 'oa' : 'off'"></span>TTS</span>
            <span class="ep-val" :class="{ empty: !acc.speech_url }" :title="maskedEndpoint(acc.speech_url) || '未配置（可由 openai_url 推导）'">{{ maskedEndpoint(acc.speech_url) || "未配置（可推导）" }}</span>
          </div>
          <div>
            <span class="ep-lbl"><span class="ep-dot" :class="acc.transcription_url ? 'oa' : 'off'"></span>ASR</span>
            <span class="ep-val" :class="{ empty: !acc.transcription_url }" :title="maskedEndpoint(acc.transcription_url) || '未配置（可由 openai_url 推导）'">{{ maskedEndpoint(acc.transcription_url) || "未配置（可推导）" }}</span>
          </div>
        </div>
        <div v-if="accDefaultsText(acc)" class="acc-defaults">已声明：{{ accDefaultsText(acc) }}</div>
        <div class="acc-acts">
          <button type="button" class="btn ghost sm" @click="editingAcc = acc.id">编辑账号</button>
          <span class="sep-v"></span>
          <button type="button" class="link-danger" @click="removeAccount(acc)">删除</button>
        </div>
      </template>
      </div>
    </div>

    </section>

    <div class="acc-foot">
      <span class="acc-foot-note">账号 = 一个 API Key + 文本端点（OpenAI / Anthropic）+ 可选图片 / 视频 / 语音端点；类型自动推导，单端点时另一类客户端走转换。</span>
    </div>
  </div>
</template>

<script setup lang="ts">
import SecretField from "../components/SecretField.vue";
//  账号页视图：从 PanelApp 零行为变更迁出。
// 共享状态（cfg / toast / confirm）来自 stores；账号统计（accStats）由父组件
// 心跳轮询后经 props 下发，本组件只读展示。
import { computed, nextTick, ref, watch } from "vue";
import { isEndpointValid, maskedEndpoint } from "../stores/diagnostics";
import { api, fmtCost, fmtNum } from "../api";
import { cfg, dirty } from "../stores/config";
import { accKindClass, accKindLabel } from "../stores/services";
import {
  ACC_PRICING_MODES,
  ACC_THINKING_OPTIONS,
  accDefaultsText,
  accPricingMode,
  accPricingPlan,
  accThinkingMode,
  setAccPricingMode,
  setAccPricingPlan,
  setAccThinkingMode,
} from "../stores/accountDefaults";
import { askConfirm, showToast } from "../stores/ui";
import { isNonTokenPricing } from "../stores/quotaScope";
import { cacheKey, putModelCache } from "../composables/useModels";
import Icon from "../components/Icon.vue";
import SelectBox from "../components/SelectBox.vue";

const props = defineProps<{
  saveErrors: string[];
  accStats: Record<string, any>;
  accStatsState: Record<string, "loading" | "ok" | "err">;
}>();

defineEmits<{ (e: "save"): void }>();

const editingAcc = ref<string | null>(null);
const accHint = ref<{ text: string; err: boolean }>({ text: "", err: false });
let testSeq = 0;

const accountList = computed(() => cfg.accounts || []);

const opened = ref<string | null>(null);
const query = ref("");
const scope = ref("all");
const scopes = computed(() => {
  const count = accountList.value.length;
  const direct = accountList.value.filter(accDirect).length;
  return [{value:"all", label:"全部", count}, {value:"linked", label:"已绑定", count:count-direct},
    {value:"direct", label:"直达", count:direct}];
});
const visible = computed(() => {
  const q = query.value.trim().toLowerCase();
  return accountList.value.filter((acc: any) =>
    (scope.value === "all" || (scope.value === "direct") === accDirect(acc)) &&
    (!q || [acc.name, acc.id, acc.openai_url, acc.anthropic_url, acc.image_url, acc.video_url, acc.speech_url, acc.transcription_url].some(v => v?.toLowerCase().includes(q))
       || editingAcc.value === acc.id));
});
function resetFilter() { scope.value = "all"; query.value = ""; }
function toggle(id: string) {
  editingAcc.value = null;
  opened.value = opened.value === id ? null : id;
}
watch(editingAcc, () => {
  testSeq++;
  setAccHint("");
}, {flush:"sync"});
watch([opened, editingAcc], async () => {
  if (!opened.value) return;
  await nextTick();
  const card = document.querySelector<HTMLElement>(".acc-card.expanded");
  card?.scrollIntoView({block:editingAcc.value ? "start" : "nearest"});
  if (editingAcc.value) card?.querySelector<HTMLInputElement>(".acc-edit input")?.focus({preventScroll:true});
});
watch([scope, query], () => {
  if (!visible.value.some((acc: any) => acc.id === opened.value)) {
    editingAcc.value = null;
    opened.value = null;
  }
});

// 账本三格的数据：服务数 / 今日 / 本月。统计未就绪时给「—」而不是 0，
// 否则加载中会被误读成「今天真的没量」。
function accShowFee(acc: any): boolean {
  return (cfg.services || []).some(
    (s: any) => s.account === acc.id && !isNonTokenPricing(s.pricing)
  );
}
/** 没有服务绑定的账号：引擎会为它合成「账号直达」转发（行首用空心点区分） */
function accDirect(acc: any): boolean {
  return !(cfg.services || []).some((s: any) => s.account === acc.id);
}
function accScopeLabel(acc: any): string {
  const n = (cfg.services || []).filter((s: any) => s.account === acc.id).length;
  // 无服务账号：引擎为它合成「账号直达」转发，记录挂在账号显示名下 → 标「直达」
  return n ? String(n) : "直达";
}
const accDash = (acc: any) => props.accStatsState[acc.id] === "loading" || props.accStatsState[acc.id] === "err";
function accTodayValue(acc: any): string {
  if (accDash(acc) || !props.accStats[acc.id]) return "—";
  const st = props.accStats[acc.id];
  return accShowFee(acc) ? "¥" + fmtCost(st.today.cost) : fmtNum(st.today.requests);
}
function accMonthValue(acc: any): string {
  if (accDash(acc) || !props.accStats[acc.id]) return "—";
  const st = props.accStats[acc.id];
  return accShowFee(acc) ? "¥" + fmtCost(st.month.cost) : fmtNum(st.month.requests);
}

function setAccHint(text: string, err = false) {
  accHint.value = { text, err };
}

// 账号连通性测试：探测 OpenAI 端点的 /models
async function testAccount() {
  const acc = accountList.value.find((a: any) => a.id === editingAcc.value);
  if (!acc) {
    setAccHint("");
    return;
  }
  const baseUrl = String(acc.openai_url || "").trim();
  const apiKey = String(acc.api_key || "").trim();
  if (!baseUrl) {
    setAccHint("填写 OpenAI 端点后可连通性测试", false);
    return;
  }
  if (!isEndpointValid(baseUrl)) {
    setAccHint("请先填写完整的 HTTP 或 HTTPS 地址", true);
    return;
  }
  const seq = ++testSeq;
  setAccHint("正在测试连接…", false);
  try {
    const res = await api.fetchModels(baseUrl, apiKey);
    if (seq !== testSeq) return;
    if (res.ok) {
      putModelCache(cacheKey(baseUrl, apiKey), res.models);
      setAccHint(`连接成功：${res.models.length} 个模型可用`, false);
    } else {
      setAccHint("未获取到模型，请检查端点和密钥", true);
    }
  } catch {
    if (seq !== testSeq) return;
    // 只落输入框下方的行内提示（不是 toast）
    setAccHint("连接失败，请检查端点、密钥和网络", true);
  }
}
function resetTest() {
  testSeq++;
  setAccHint("");
}

function addAccount() {
  cfg.accounts = cfg.accounts || [];
  const used = new Set((cfg.accounts || []).map((a: any) => a.id));
  let n = 1;
  while (used.has("acc-" + n)) n++;
  const acc = {
    id: "acc-" + n,
    name: "账号" + n,
    api_key: "",
    openai_url: "",
    anthropic_url: "",
    image_url: "",
    video_url: "",
    speech_url: "",
    transcription_url: "",
  };
  resetFilter();
  cfg.accounts.push(acc);
  opened.value = acc.id;
  editingAcc.value = acc.id;
  accHint.value = { text: "已新建账号，填写端点与 Key 后保存", err: false };
}

function removeAccount(acc: any) {
  const refs = (cfg.services || []).filter((s: any) => s.account === acc.id);
  if (refs.length) {
    showToast(`无法删除：仍有 ${refs.length} 个服务引用该账号（${refs.map((s: any) => s.comment).join("、")}）`, "error");
    return;
  }
  askConfirm(
    "删除账号",
    `确定删除账号「${acc.name || acc.id}」？\n其 API Key 与端点将从配置中移除，保存后生效。`,
    () => {
      const idx = (cfg.accounts || []).indexOf(acc);
      cfg.accounts = cfg.accounts.filter((a: any) => a.id !== acc.id);
      if (editingAcc.value === acc.id) editingAcc.value = null;
      //  撤销：仅内存态回滚（未保存不落盘）
      showToast(`已删除账号「${acc.name || acc.id}」，点击保存配置生效`, "success", {
        label: "撤销",
        fn: () => {
          if (idx >= 0) (cfg.accounts || []).splice(idx, 0, acc);
          else (cfg.accounts || []).push(acc);
          showToast(`已恢复账号「${acc.name || acc.id}」`, "success");
        },
      });
    },
    "删除"
  );
}
</script>

<style scoped>
.acc-view .band.err { margin-bottom:16px; scroll-margin-top:10px; }
.account-tools, .lookup, .account-detail, .acc-row { font-variant-numeric:tabular-nums; }
.account-tools, .lookup { display:flex; align-items:center; gap:8px; }
.account-tools { position:sticky; top:-12px; z-index:4; background:var(--ink-0); margin:-12px 0 0; padding:12px 0 6px; }
.account-tools .btn { height:31px; }
.lookup { flex:1; min-width:0; padding:0 9px; border-radius:9px; border:1px solid var(--line-2); background:var(--ink-1); color:var(--txt-2); }
.lookup:focus-within { border-color:var(--acc); box-shadow:var(--focus-ring); }
.lookup input { min-width:0; flex:1; padding:0; background:none; border:0; height:30px; color:var(--txt); outline:none; box-shadow:none; }
.acc-slab { padding-top:6px; }
.acc-slab .slab-h { align-items:center; }
.acc-row { width:100%; grid-template-columns:auto minmax(0,1fr) auto auto; gap:9px; text-align:left; color:var(--txt-2); padding:clamp(7px,1.45vh,15px) 1px; line-height:1.55; transition:background .16s; }
.acc-row:hover, .expanded { background:var(--hover); }
.badge { display:grid; place-items:center; width:32px; height:32px; border-radius:10px; font-size:15px; font-weight:650; color:var(--txt-2); background:var(--ink-3); transition:transform .2s; }
.badge.openai { color:var(--ok); background:color-mix(in srgb,var(--ok) 13%,transparent); }
.badge.anthropic { color:var(--c-out); background:color-mix(in srgb,var(--c-out) 13%,transparent); }
.badge.media, .badge.both { color:var(--acc); background:var(--acc-2); }
.acc-row:hover .badge { transform:translateY(-2px); }
.account-name span, .account-name b { display:block; white-space:nowrap; text-overflow:ellipsis; overflow:hidden; }
.account-name span { font-size:var(--fs-label); }
.account-name b, .acc-metrics b { color:var(--txt); font:650 var(--fs-title)/1.55 var(--font-ui); }
.acc-metrics .kv { min-width:64px; max-width:88px; }
.acc-metrics b { overflow:hidden; text-overflow:ellipsis; }
.acc-row > svg { transition:transform .2s; }
.expanded .acc-row > svg { transform:rotate(180deg); }
.acc-card { scroll-margin-top:52px; }
.account-detail { padding:0 9px; animation:panel-in .18s ease-out; }
.blank { padding:24px 0; text-align:center; color:var(--txt-2); }
.acc-edit-acts { position:sticky; bottom:0; z-index:2; background:var(--ink-0); padding:8px 0; }
@media (max-height:600px) { .acc-row { padding:5px 0; } .badge { width:28px; height:28px; } }
</style>
