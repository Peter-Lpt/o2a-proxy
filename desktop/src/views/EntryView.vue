<template>
  <div>
    <form @submit.prevent="$emit('save')">
      <section class="sec">
        <div class="sec-h"><span class="t">聚合</span><span class="m">ENTRY</span></div>
        <div class="model-hint">聚合单位是<b>账号</b>。</div>
        <div v-if="entryExplicitService" class="model-hint">
          当前聚合写在 <code>services[]</code> 里（<code>{{ entryExplicitService.id }}</code>）：
          本页字段保存后会同步到那条服务，端口与普通服务共用同一套冲突校验。
        </div>
        <label class="inline chk"><input v-model="entryCfg.enabled" type="checkbox" class="cbx tgl" /><span>启用聚合（统一入口）<span class="chk-note">关闭后不占入口端口</span></span></label>
        <label class="inline chk"><input v-model="entryCfg.listen" type="checkbox" class="cbx tgl" /><span>随应用自动监听端口<span class="chk-note">关闭后需手动启动</span></span></label>
        <div class="grid2">
          <label>监听端口 port <input v-model.number="entryCfg.port" type="number" min="1" max="65535" /></label>
          <label>接入凭证 auth_token
            <input v-model="entryCfg.auth_token" type="text" placeholder="留空 = 沿用各服务凭证" />
          </label>
        </div>
        <div class="sec-acts">
          <button v-if="!entryRunning" type="button" class="btn sm" :disabled="!entryCfg.enabled" :title="entryCfg.enabled ? '' : '先勾选上方「启用聚合」'" @click="startEntry">启动监听</button>
          <button v-else type="button" class="btn ghost sm" @click="stopEntry">停止监听</button>
          <button type="submit" class="btn solid sm">保存配置</button>
          <span v-if="!entryCfg.enabled" class="sec-note">未启用：勾选开关后保存</span>
        </div>
      </section>

      <!-- 接入方式：三类客户端各自的标准路径；上游协议按账号自动适配 -->
      <section class="sec">
        <div class="sec-h">
          <span class="t">接入方式</span>
          <span class="m">同一端口 · 协议自动适配</span>
        </div>
        <div class="ov-rows">
          <div class="ov-row">
            <span class="ov-k">地址</span><code class="ov-val">{{ entryBaseUrl }}</code>
            <span class="ov-sub">
              <button type="button" class="btn btn-sm" @click="copyText(entryBaseUrl, '地址')">复制</button>
            </span>
          </div>
          <div class="ov-row">
            <span class="ov-k">凭证</span><code class="ov-val">{{ entryToken || "未配置（不校验）" }}</code>
            <span class="ov-sub">
              <button type="button" class="btn btn-sm" :disabled="!entryToken" @click="copyText(entryToken, '凭证')">复制</button>
            </span>
          </div>
        </div>

        <div class="ep-list">
          <div class="ep" v-for="e in entryEndpoints" :key="e.name">
            <div class="ep-head">
              <span class="ep-name">{{ e.name }}</span>
              <button type="button" class="btn btn-sm" @click="copyText(e.url, e.name + ' 路径')">复制</button>
            </div>
            <code class="ep-url">{{ e.url }}</code>
          </div>
        </div>
      </section>

      <section class="sec">
        <div class="sec-h">
          <span class="t">聚合账号</span>
          <span class="m">{{ accountGroups.length }} 个账号 · {{ rangeLabel }}</span>
        </div>
        <label class="inline chk">
          <input
            type="checkbox"
            :checked="entryAccountAll"
            @change="setEntryAllAccounts(ck($event))"
          />
          <span title="entry.accounts 留空 = 已配置账号全部参与">全部账号参与</span>
        </label>
        <!-- 一行一个账号：勾选 + 名下服务 + 账号级用量。勾选与用量合成一行，
             否则同一批账号名要在页面上出现两遍。 -->
        <div class="acct-list">
          <label v-for="a in accountRows" :key="a.id || a.name" class="acct-row">
            <input
              type="checkbox"
              :checked="a.on"
              :disabled="entryAccountAll"
              @change="toggleEntryAccount(a.id, ck($event))"
            />
            <span class="acct-dot" :class="{ on: a.running, busy: a.busy }"></span>
            <span class="acct-nm">{{ a.name }}</span>
            <span class="acct-svc" :title="a.svcText">{{ a.svcText }}</span>
            <span class="acct-use" :title="a.useText">{{ a.useText }}</span>
          </label>
          <p v-if="!accountRows.length" class="hint">尚未配置账号（去「账号」页添加）。</p>
        </div>
        <p v-if="!accountGroups.length" class="hint">尚无参与聚合的账号。</p>
        <!-- 无效勾选清理与「重名检测」里的 providers 清理同一套样式：这里也不放概览数字 -->
        <p v-if="entryStaleAccounts.length" class="model-hint err">
          无效账号 {{ entryStaleAccounts.length }} 个（已不存在，会让聚合变空）：{{ entryStaleAccounts.join(" · ") }}
          <button type="button" class="btn btn-sm" @click="clearStaleEntryAccounts">清理</button>
        </p>
        <!-- 取数失败与统计页的红条同一套样式（.inline-err 复用 .stats-err 的 token），不用灰色弱提示 -->
        <div v-if="entryOverview.error" class="inline-err"><Icon name="alert" :size="12" />取数失败：{{ entryOverview.error }}</div>
      </section>

      <!-- 模型白名单与主模型（语义对齐单层服务的 models / model / override_model） -->
      <section class="sec">
        <div class="sec-h">
          <span class="t">模型白名单</span>
          <span class="m">{{ entryWhitelist.length ? `已限制：对外 ${entryNameCount} 个名` : "未启用 · 全部名可见" }}</span>
        </div>
        <div class="model-hint">非空 = 对外名只看这份清单（勾选顺序即 <code>/v1/models</code> 顺序）；留空 = 不限制。</div>
        <label class="mt">可见模型 models
          <div class="field-row">
            <MultiSelect
              v-model="entryCfg.models"
              :options="entryModelChoices"
              placeholder="留空 = 不限制（全部对外名）"
              style="flex: 1"
            />
            <button
              type="button"
              class="icon-btn"
              :class="{ spinning: modelRefreshing }"
              title="从参与账号拉取模型列表"
              @click="reloadAccountModels"
            >
              <Icon name="refresh" :size="12" />
            </button>
          </div>
        </label>
        <p v-if="!entryAccountModelsReady" class="hint">点 ↻ 拉取参与账号的模型列表（也可直接选服务对外名）。</p>
        <div class="grid2">
          <label>主模型 model
            <SelectBox
              v-model="entryCfg.model"
              :options="entryModelChoices"
              allow-custom
              placeholder="留空 = 不指定"
            />
          </label>
          <label class="chk ovr" title="开 = 不管客户端传什么模型名，一律钉到主模型">
            <input v-model="entryCfg.override_model" type="checkbox" class="cbx tgl" />
            <span>覆盖客户端模型 <code>override_model</code></span>
          </label>
        </div>
        <p v-if="entryCfg.model && !entryModelChoices.includes(entryCfg.model)" class="model-hint err">
          主模型 {{ entryCfg.model }} 没有任何提供方，入口调不到。
        </p>
        <p v-if="entryStaleWhitelist.length" class="model-hint err">
          无法归属的条目（勾了也调不通）：{{ entryStaleWhitelist.join(" · ") }}
        </p>
        <p v-if="entryWhitelist.length && blockedPinned.length" class="model-hint">
          白名单下钉选式服务不能再用服务名调用：{{ blockedPinned.join(" · ") }}
        </p>
        <p v-if="entryCfg.override_model && !entryCfg.model" class="model-hint err">
          覆盖客户端模型已开但主模型为空：仍按客户端模型名路由。
        </p>
        <div class="model-hint">
          主模型恒放行；关闭覆盖时只在客户端未传模型名时兜底。保存即热加载。
        </div>
      </section>

      <section class="sec">
        <div class="sec-h">
          <span class="t">重名检测</span>
          <span class="m">{{ entryDupSummary.total }} 处 · 已指定 {{ entryDupSummary.fixed }} · 待处理 {{ entryDupSummary.pending }}</span>
        </div>
        <!-- providers 里已无对应重名的条目：不生效，且此时下面的重名列表可能是空的，
             所以提示放在 template 外面，否则永远不会显示 -->
        <p v-if="entryUnusedProviders.length" class="model-hint err">
          providers 里有 {{ entryUnusedProviders.length }} 条指定已无对应重名（不生效）：{{ entryUnusedProviders.join(" · ") }}
          <button type="button" class="btn btn-sm" @click="clearUnusedEntryProviders">清理</button>
        </p>
        <template v-if="entryDuplicates.length">
          <div class="field-row dup-filter">
            <input v-model="dupQuery" type="text" class="dup-search" placeholder="筛选模型名或账号名…" spellcheck="false" />
            <!-- 三个互斥筛选，不是三个按钮：用分段控件，选中态与列表筛选/图表指标同一套 -->
            <span class="seg dup-seg">
              <button type="button" :class="{ on: dupFilter === 'all' }" @click="dupFilter = 'all'">全部</button>
              <button type="button" :class="{ on: dupFilter === 'pending' }" @click="dupFilter = 'pending'">待指定</button>
              <button type="button" :class="{ on: dupFilter === 'fixed' }" @click="dupFilter = 'fixed'">已指定</button>
            </span>
            <button v-if="dupFilter !== 'all' || dupQuery" type="button" class="btn btn-sm" @click="dupFilter = 'all'; dupQuery = ''">重置</button>
          </div>

          <div v-if="dupSelected.length" class="field-row dup-batch">
            <span class="fc-sub">已选 {{ dupSelected.length }} 项 · 批量指定提供方：</span>
            <SelectBox
              :model-value="''"
              :options="dupBatchOwners"
              allow-custom
              placeholder="选一个对所有所选都成立的账号"
              @update:model-value="(v: string) => applyBatchProvider(v)"
            />
            <button type="button" class="btn btn-sm" @click="applyBatchClear">批量取消指定</button>
            <button type="button" class="btn btn-sm" @click="dupSelected = []">完成</button>
          </div>

          <div class="model-hint">指定后裸名归该账号，其余账号用 <code>账号名/模型名</code>；不指定则都加前缀。</div>
          <div class="dup-list">
            <div v-for="d in dupVisible" :key="d.name" class="dup-row">
              <input
                type="checkbox"
                class="dup-check"
                :checked="dupSelected.includes(d.name)"
                @change="toggleDupSelect(d.name)"
              />
              <div class="dup-main">
                <div class="dup-name">{{ d.name }}</div>
                <div class="dup-owners">由 {{ d.owners.map((o: any) => o.comment || o.id).join(" · ") }} 提供</div>
              </div>
              <SelectBox
                :model-value="entryProviderOf(d.name)"
                :options="d.owners.map((o: any) => ({ value: o.id || o.comment, label: o.comment }))"
                allow-custom
                placeholder="不指定 · 都加前缀"
                @update:model-value="(v: string) => setEntryProvider(d.name, v)"
              />
            </div>
            <div v-if="!dupVisible.length" class="hint">没有匹配的重名条目。</div>
            <button
              v-if="dupFiltered.length > dupLimit"
              type="button"
              class="btn btn-sm dup-more"
              @click="dupLimit += DUP_PAGE"
            >
              继续显示（还有 {{ dupFiltered.length - dupLimit }} 项）
            </button>
          </div>
        </template>
        <p v-else class="hint">
          没有跨账号重名，裸名直接可用。
          <template v-if="!entryAccountModelsReady">
            上游列表未拉取，当前只按服务发布名判定。
          </template>
        </p>
      </section>
    </form>
  </div>
</template>

<script setup lang="ts">
// 聚合页：端口 + 启停 + 参与账号勾选 + 模型白名单/主模型（语义对齐单层服务）；
// 账号级用量按页内 5 秒轮询刷新；重名检测支持筛选 / 批量指定 / 分页。
// 实时调用与汇总数字只在悬浮窗、统计页看，这里不放。
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { api } from "../api";
import { cfg } from "../stores/config";
import { rangeLabel } from "../stores/stats";
import {
  entryAccountAll,
  entryExplicitService,
  entryAccountChoices,
  // 账号级分组（含「没有服务」的账号直达行）与无效勾选清理
  entryAccountGroups as accountGroups,
  entryStaleAccounts,
  clearStaleEntryAccounts,
  entryUnusedProviders,
  clearUnusedEntryProviders,
  entryCfg,
  entryDupSummary,
  entryDuplicates,
  entryAccountModelsReady,
  entryModelChoices,
  entryPinnedServices,
  entryNameCount,
  entryOverview,
  entryPortLive,
  entryProviderOf,
  entryRunning,
  entryStaleWhitelist,
  entryWhitelist,
  fetchEntryAccountModels,
  loadEntryOverview,
  setEntryAllAccounts,
  setEntryProvider,
  toggleEntryAccount,
} from "../stores/services";
import { showToast, toastError } from "../stores/ui";
import { fmtPct } from "../format";
import MultiSelect from "../components/MultiSelect.vue";
import SelectBox from "../components/SelectBox.vue";
import Icon from "../components/Icon.vue";
import { modelRefreshing } from "../composables/useModels";

defineEmits<{ (e: "save"): void }>();

/** 启用白名单后会被挡住的钉选式服务（它们只能以服务名调用）。 */
const blockedPinned = computed(() =>
  entryPinnedServices.value.filter((n: string) => !entryWhitelist.value.includes(n)),
);

/** 逐参与账号拉上游模型列表（与服务页共用缓存，10 分钟内直接命中）。 */
async function reloadAccountModels() {
  const n = await fetchEntryAccountModels();
  showToast(
    n ? `已刷新 ${n} 个账号的模型列表` : "拉取失败：检查参与账号的 OpenAI 端点与 Key",
    n ? "success" : "error",
  );
}

/** checkbox 事件只取 checked（模板里少写一串断言）。 */
const ck = (e: Event) => (e.target as HTMLInputElement).checked;

/** 账号行：勾选状态（全部账号）+ 参与状态下的服务与用量拼成一行。 */
const accountRows = computed(() => {
  const byKey = new Map<string, any>();
  for (const g of accountGroups.value) {
    byKey.set(g.id, g);
    byKey.set(g.name, g);
  }
  return entryAccountChoices.value.map((a: any) => {
    const g = byKey.get(a.id) || byKey.get(a.name);
    const services: any[] = g?.services || [];
    const svcText = !g
      ? "未参与聚合"
      : services.length
        ? services.map((m: any) => `${m.name}:${m.port}`).join(" · ")
        : "账号直达";
    const useText = g
      ? `${fmtN(g.requests)} 次 · ${fmtPct(g.hitRate)} · ${fmtN(g.tokens)} tok`
      : "";
    return {
      ...a,
      running: services.some((m: any) => m.running),
      busy: services.some((m: any) => m.busy),
      svcText,
      useText,
    };
  });
});

// ---------- 接入方式（地址与凭证） ----------
const entryBaseUrl = computed(() => `http://127.0.0.1:${entryPortLive.value}`);
/** 三类客户端的协议路径（展示与一键复制）。 */
const entryEndpoints = computed(() => [
  { name: "Anthropic", url: `${entryBaseUrl.value}/v1/messages` },
  { name: "OpenAI Chat", url: `${entryBaseUrl.value}/v1/chat/completions` },
  { name: "Responses", url: `${entryBaseUrl.value}/v1/responses` },
]);
const entryToken = computed(() => String(entryCfg.value.auth_token || cfg.auth_token || "").trim());
async function copyText(text: string, label: string) {
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
    showToast(`${label}已复制`, "success");
  } catch (e) {
    toastError("复制失败", e);
  }
}

// ---------- 页内轮询（打开即刷新，离开即停）：只为「聚合账号」卡里的账号级用量 ----------
let timer: number | undefined;
async function refresh() {
  await loadEntryOverview();
}
onMounted(() => {
  refresh();
  void fetchEntryAccountModels(); // 静默预热：失败不打扰，点 ↻ 才提示
  timer = window.setInterval(refresh, 5000);
});
onBeforeUnmount(() => {
  if (timer) window.clearInterval(timer);
});
watch(rangeLabel, () => refresh());

// ---------- 重名检测：筛选 + 分页 + 批量 ----------
const DUP_PAGE = 20;
const dupQuery = ref("");
const dupFilter = ref<"all" | "pending" | "fixed">("all");
const dupLimit = ref(DUP_PAGE);
const dupSelected = ref<string[]>([]);

const dupFiltered = computed(() => {
  const q = dupQuery.value.trim().toLowerCase();
  return entryDuplicates.value.filter((d: any) => {
    const fixed = !!entryProviderOf(d.name);
    if (dupFilter.value === "pending" && fixed) return false;
    if (dupFilter.value === "fixed" && !fixed) return false;
    if (!q) return true;
    const owners = d.owners.map((o: any) => `${o.comment || ""} ${o.id || ""}`).join(" ").toLowerCase();
    return String(d.name).toLowerCase().includes(q) || owners.includes(q);
  });
});
const dupVisible = computed(() => dupFiltered.value.slice(0, dupLimit.value));
watch([dupQuery, dupFilter], () => {
  dupLimit.value = DUP_PAGE;
});
// 成员变化导致重名集合收缩时，清掉已不存在的选中项
watch(entryDuplicates, (rows) => {
  const names = new Set(rows.map((d: any) => d.name));
  dupSelected.value = dupSelected.value.filter((n) => names.has(n));
});

function toggleDupSelect(name: string) {
  const i = dupSelected.value.indexOf(name);
  if (i >= 0) dupSelected.value.splice(i, 1);
  else dupSelected.value.push(name);
}

/** 批量可选项：对所有所选重名都成立的提供方（owner 集合交集）。 */
const dupBatchOwners = computed(() => {
  const rows = entryDuplicates.value.filter((d: any) => dupSelected.value.includes(d.name));
  if (!rows.length) return [];
  let inter: string[] | null = null;
  const label = new Map<string, string>();
  for (const d of rows as any[]) {
    const ids: string[] = d.owners.map((o: any) => String(o.id || o.comment));
    d.owners.forEach((o: any) => label.set(String(o.id || o.comment), String(o.comment || o.id)));
    inter = inter === null ? ids : inter.filter((x: string) => ids.includes(x));
  }
  return (inter || []).map((id) => ({ value: id, label: label.get(id) || id }));
});

function applyBatchProvider(v: string) {
  if (!v) return;
  const n = dupSelected.value.length;
  for (const name of dupSelected.value) setEntryProvider(name, v);
  showToast(`已把 ${n} 项的提供方指定为该账号`, "success");
  dupSelected.value = [];
}
function applyBatchClear() {
  const n = dupSelected.value.length;
  for (const name of dupSelected.value) setEntryProvider(name, "");
  showToast(`已取消 ${n} 项指定（都加前缀）`, "success");
  dupSelected.value = [];
}

// ---------- 启停 ----------
async function startEntry() {
  try {
    await api.startEntry();
    showToast("聚合已启动监听", "success");
    refresh();
  } catch (e) {
    toastError("聚合启动失败", e);
  }
}
async function stopEntry() {
  try {
    await api.stopEntry();
    showToast("聚合已停止", "success");
  } catch (e) {
    toastError("聚合停止失败", e);
  }
}

// ---------- 数字格式（本页只用得上原样分组：账号级用量是几百几千的量级） ----------
const fmtN = (v: any) => Number(v || 0).toLocaleString();
</script>

<style scoped>
/* 协议路径列表：标签行 + 独占一行的完整 URL，避免行内换行挤压按钮 */
.ep {
  padding: 7px 0;
  border-bottom: 1px dashed var(--line-2);
}
.ep:last-child {
  border-bottom: none;
}
.ep-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.ep-name {
  font-weight: 600;
  font-size: var(--fs-body);
}
.ep-head .btn {
  flex: none;
  white-space: nowrap;
}
.ov-val {
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: var(--fs-body);
  font-weight: 400;
  color: var(--txt);
}
/* 接入方式里的等宽值（地址 / 凭证）：跟正文区分开，但不抢眼 */
.ep-url {
  display: block;
  margin-top: 3px;
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  font-size: var(--fs-label);
  color: var(--txt);
  word-break: break-all;
  user-select: all;
}
.dot {
  display: inline-block;
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--txt-3);
  margin-right: 5px;
  vertical-align: 1px;
}
.dot.on {
  background: var(--ok);
}
.dot.busy {
  background: var(--warn);
}
/* 账号行：勾选 · 状态点 · 名字 · 服务 · 用量。等宽数字让四行用量右端对齐 */
.acct-list {
  display: flex; flex-direction: column;
  margin: 2px 0 0; padding-left: 1px;
  border-top: 1px solid var(--line);
}
.acct-row {
  display: flex !important; flex-direction: row !important;
  align-items: center; gap: 8px;
  min-height: 27px; margin-bottom: 0 !important;
  padding: 0 0 0 1px;
  border-bottom: 1px solid var(--line);
  font-size: var(--fs-body) !important; color: var(--txt) !important;
  cursor: pointer;
}
.acct-row:last-of-type { border-bottom: none; }
.acct-row input[type="checkbox"] { flex: none; }
.acct-dot {
  flex: none; width: 5px; height: 5px; border-radius: 50%;
  background: var(--txt-3); opacity: 0.55;
}
.acct-dot.on { background: var(--ok); opacity: 1; }
.acct-dot.busy { background: var(--warn); opacity: 1; }
.acct-nm { flex: none; font-weight: 600; }
.acct-svc {
  min-width: 0; flex: 1;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  font-family: var(--font-mono); font-size: var(--fs-fine); color: var(--txt-3);
}
.acct-use {
  flex: none; font-family: var(--font-mono); font-size: var(--fs-fine);
  color: var(--txt-3); font-variant-numeric: tabular-nums; white-space: nowrap;
}
.acct-group { margin-top: 10px; }
.acct-group:first-of-type { margin-top: 12px; }
.acct-h {
  display: flex; align-items: baseline; gap: 6px;
  font-size: var(--fs-body); font-weight: 600;
  padding-bottom: 3px; border-bottom: 1px solid var(--line);
}
.acct-h .fc-sub {
  min-width: 0; flex: 1;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  font-weight: 400;
}
.card-actions {
  margin-top: 8px;
}
.dup-filter {
  margin-bottom: 6px;
}
/* 分段控件在一行里要能收缩（搜索框先让位），轨道样式复用全局 .seg */
.dup-seg { flex: none; }
.dup-seg button { min-height: 22px; padding: 0 8px; }
.ep-list {
  margin-top: 6px;
  padding-top: 2px;
}
.dup-search {
  flex: 1;
  min-width: 120px;
}
.dup-batch {
  padding: 6px 8px;
  border: 1px solid var(--line-2);
  border-radius: 6px;
  background: var(--ink-1);
}
.dup-list {
  margin-top: 6px;
}
.dup-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 0;
  border-bottom: 1px dashed var(--line-2);
}
.dup-row:last-child {
  border-bottom: none;
}
.dup-check {
  flex: none;
}
.dup-main {
  flex: 1;
  min-width: 0;
}
.dup-name {
  font-weight: 600;
  word-break: break-all;
}
.dup-owners {
  font-size: var(--fs-label);
  color: var(--txt-2);
}
.dup-more {
  margin-top: 8px;
  width: 100%;
}
</style>
