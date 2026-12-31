<template>
  <div>
    <!-- 校验/保存失败：与配置页其它屏同一套红条，逐条列出，改一条少一条 -->
    <div v-if="saveErrors.length" class="band err" role="alert">
      <Icon name="alert" :size="13" class="ic" />
      <div class="body">
        <b>{{ saveErrors.length === 1 ? "有 1 处问题需要处理" : `有 ${saveErrors.length} 处问题需要处理` }}</b>
        <div class="u">
          <div v-for="(e, i) in saveErrors" :key="i">{{ e }}</div>
        </div>
      </div>
    </div>

    <form class="settings" @submit.prevent="$emit('save')">
      <SectionNav :labels="sections" />
      <!-- 状态在前、开关在后：先回答「现在是什么样」，再让人改。
           以前五个 section 平铺，运行态只藏在标签的 title 里，进来第一眼看不到入口在不在跑。 -->
      <section class="sec" tabindex="-1">
        <div class="sec-h">
          <span class="t">聚合状态</span>
          <span class="m">{{ entryRunning ? "RUNNING" : entryCfg.enabled ? "STOPPED" : "DISABLED" }}</span>
        </div>
        <div class="estate">
          <div class="ecell">
            <span class="ek">状态</span>
            <b class="ev" :class="entryRunning ? 'ok' : entryCfg.enabled ? 'warn' : ''">
              <span class="edot" :class="{ on: entryRunning, busy: entryBusy }"></span>
              {{ entryRunning ? "监听中" : entryCfg.enabled ? "已停止" : "未启用" }}
            </b>
          </div>
          <div class="ecell">
            <span class="ek">端口</span>
            <b class="ev mono" :title="entryBaseUrl">{{ entryRunning || entryCfg.port ? `:${entryDisplayPort}` : "—" }}</b>
          </div>
          <div class="ecell">
            <span class="ek">{{ scopeChanged ? "已选账号 · 待生效" : "参与账号" }}</span>
            <b class="ev mono">{{ entryAccountAll ? `${entryAccounts.length} 个（全部）` : `${entryAccounts.length} 个` }}</b>
          </div>
          <div class="ecell">
            <span class="ek">对外名</span>
            <!-- 监听中以引擎上报的可路由名为准（白名单、失败账号、钉选服务它都算过了）；
                 未监听时引擎没有 candidates，只能回退面板缓存估算，加 ≈ 说明口径。 -->
            <b
              class="ev mono"
              :class="{ warn: entryRouteIsLive && !entryRouteCount }"
              :title="entryRouteIsLive ? '引擎上报：/v1/models 当前可路由的对外名' : '聚合未监听：按面板缓存估算，启动后以引擎为准'"
            >{{ entryRouteIsLive ? "" : "≈" }}{{ entryRouteCount }}</b>
          </div>
          <div class="ecell">
            <span class="ek">上游名</span>
            <b class="ev mono" :class="upstreamClass">
              {{ upstreamText }}
            </b>
          </div>
          <div class="ecell">
            <span class="ek">拉取于</span>
            <b class="ev mono" :title="entryUpstream.fetchedAt">{{ entryFetchedAt || "—" }}</b>
          </div>
        </div>
        <!-- 哪个账号的上游模型列表没拉到，就在这里点名：裸名只命中单账号、前缀名消失都源于它。
             cached 与 failed 互斥（缓存补上的账号会从失败清单摘出），所以两种都要单独列，
             否则「用过期缓存顶着」这种更隐蔽的退化永远看不见。 -->
        <p
          v-if="entryRunning && !scopeChanged && (entryUpstream.failed.length || entryUpstream.cached.length)"
          class="model-hint"
          :class="entryUpstream.failed.length ? 'err' : 'warn'"
        >
          <span v-if="entryUpstream.failed.length">
            {{ entryUpstream.failed.join(" · ") }} 的模型列表拉取失败，部分模型可能无法路由。
          </span>
          <span v-if="entryUpstream.cached.length" class="cached">
            {{ entryUpstream.cached.join(" · ") }} 正在使用缓存，模型列表可能已过期。
          </span>
        </p>
        <div class="sec-acts">
          <button
            v-if="!entryRunning"
            type="button"
            class="btn sm"
            :disabled="!entryCfg.enabled || dirty || saving || restarting"
            :title="dirty ? '请先保存配置，避免启动旧账号' : entryCfg.enabled ? '' : '先勾选下方「启用聚合」并保存'"
            @click="startEntry"
          >启动监听</button>
          <button v-else type="button" class="btn ghost sm" @click="stopEntry">停止监听</button>
          <button
            v-if="entryRunning"
            type="button"
            class="btn sm"
            :disabled="dirty || scopeChanged || !revision || saving || restarting || engineRefreshing || modelRefreshing || !entryAccounts.length"
            :title="dirty ? '请先保存配置，避免刷新旧账号' : '仅更新正在运行的聚合入口的模型路由'"
            @click="refreshRoutes"
          >{{ engineRefreshing ? "刷新中…" : "刷新路由" }}</button>
          <!-- 只在「没在跑」时解释为什么：跑着还说「未启用」会自相矛盾（取消勾选后未保存时就会撞上） -->
          <span v-if="!entryRunning && !entryCfg.enabled" class="sec-note">未启用：勾选下方开关并保存后才占端口</span>
          <span v-else-if="!entryRunning" class="sec-note">{{ dirty ? "请先保存配置，或选择「保存并启动」" : "未在监听，点「启动监听」" }}</span>
          <span v-else-if="!entryCfg.enabled" class="sec-note">进程在跑但配置未启用：取消勾选还没保存，或入口是外部启动的</span>
        </div>
        <p v-if="scopeChanged" class="hint">参与账号已变更。下方候选按当前勾选拉取，运行中的路由仍使用已生效的配置。</p>
      </section>

      <section class="sec" tabindex="-1">
        <div class="sec-h"><span class="t">入口设置</span><span class="m">ENTRY</span></div>
        <div class="model-hint">聚合单位是<b>账号</b>：一个端口、一份凭证，按模型名把请求分给各账号下的服务。</div>
        <div v-if="entryExplicitService" class="model-hint">
          当前聚合写在 <code>services[]</code> 里（<code>{{ entryExplicitService.id }}</code>）：
          本页字段保存后会同步到那条服务，端口与普通服务共用同一套冲突校验。
        </div>
        <label class="inline chk"><input v-model="entryCfg.enabled" type="checkbox" class="cbx tgl" /><span>启用聚合（统一入口）<span class="chk-note">关闭后不占入口端口</span></span></label>
        <label class="inline chk"><input v-model="entryCfg.listen" type="checkbox" class="cbx tgl" /><span>随应用自动监听端口<span class="chk-note">关闭后需手动启动</span></span></label>
        <div class="grid2">
          <label>监听端口 port <input v-model.number="entryCfg.port" type="number" min="1" max="65535" /></label>
          <label>接入凭证 auth_token
            <SecretField v-model="entryCfg.auth_token" placeholder="留空 = 沿用各服务凭证" />
          </label>
        </div>
        <!-- 配置端口 ≠ 实际监听端口：只在端口已保存、还没重启时出现，否则这行是噪音 -->
        <p v-if="portMismatch" class="model-hint err">
          配置端口是 {{ entryCfg.port }}，进程还在 {{ entryPortLive }} 上监听——点「保存并重启」换过去。
        </p>
        <div class="model-hint">
          端口与凭证改完点底部「保存配置」；已经监听时点「保存并重启」让新端口/新凭证立即生效。
        </div>
      </section>

      <!-- 接入方式：三类客户端各自的标准路径；上游协议按账号自动适配 -->
      <section class="sec" tabindex="-1">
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
            <span class="ov-k">凭证</span><code class="ov-val">{{ entryToken ? "••••••••" : "未配置（不校验）" }}</code>
            <span class="ov-sub">
              <button type="button" class="btn btn-sm" :disabled="!entryToken" @click="copyCredential">复制</button>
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

      <section class="sec" tabindex="-1">
        <div class="sec-h">
          <span class="t">聚合账号</span>
          <!-- 行是按「全部已配置账号」列的（勾选就是在选参与谁），所以这里分开写：参与数 / 总数 -->
          <span class="m">
            {{ entryAccountAll ? `全部 ${accountGroups.length} 个参与` : `${accountGroups.length} / ${accountRows.length} 个参与` }}
            · {{ rangeLabel }}
          </span>
        </div>
        <label class="inline chk">
          <input
            type="checkbox"
            :checked="entryAccountAll"
            @change="setEntryAllAccounts(ck($event))"
          />
          <span title="entry.accounts 留空 = 已配置账号全部参与">全部账号参与</span>
        </label>
        <p v-if="entryAccounts.length === 1" class="hint">仅 {{ entryAccounts[0] }} 参与，已跳过跨账号重名检测。切换时请先勾选新账号。</p>
        <!-- 一行一个账号：勾选 + 名下服务 + 账号级用量。勾选与用量合成一行，
             否则同一批账号名要在页面上出现两遍。 -->
        <div class="acct-list">
          <label v-for="a in accountRows" :key="a.id || a.name" class="acct-row" :class="{ off: !a.on }">
            <input
              type="checkbox"
              :checked="a.on"
              :disabled="a.on && accountGroups.length === 1"
              :aria-label="a.name + '参与聚合'"
              @change="toggleEntryAccount(a.id, ck($event))"
            />
            <span class="acct-dot" :class="{ on: a.running, busy: a.busy }"></span>
            <span class="acct-nm">{{ a.name }}</span>
            <span
              v-if="entryRunning && !scopeChanged && a.upFailed && a.on"
              class="acct-warn err"
              title="该账号的上游模型列表未拉到，部分模型可能无法路由"
            >上游拉取失败</span>
            <span
              v-else-if="entryRunning && !scopeChanged && a.upCached && a.on"
              class="acct-warn"
              title="本次没拉到上游列表，用的是落盘缓存：名单可能已过期"
            >上游缓存</span>
            <span class="acct-svc" :title="a.svcText">{{ a.svcText }}</span>
            <span class="acct-use" :title="a.useText">{{ a.useText }}</span>
          </label>
          <p v-if="!accountRows.length" class="hint">尚未配置账号（去「账号」页添加）。</p>
        </div>
        <p v-if="!accountGroups.length" class="hint">尚无参与聚合的账号。</p>
        <!-- 无效勾选清理与「重名检测」里的 providers 清理同一套样式：这里也不放概览数字 -->
        <p v-if="entryStaleAccounts.length" class="model-hint err">
          无效账号 {{ entryStaleAccounts.length }} 个：{{ entryStaleAccounts.join(" · ") }}
          <button v-if="entryAccounts.length" type="button" class="btn btn-sm" @click="clearStaleEntryAccounts">清理</button>
          <span v-else>请先选择要参与的账号。</span>
        </p>
        <p v-if="entryMissingProviders.length" class="model-hint err">
          以下模型的提供方已失效，保存前请清理：{{ entryMissingProviders.join(" · ") }}
          <button type="button" class="btn btn-sm" @click="entryMissingProviders.forEach(name => setEntryProvider(name, ''))">清理</button>
        </p>
        <!-- 取数失败与统计页的红条同一套样式（.inline-err 复用 .stats-err 的 token），不用灰色弱提示 -->
        <div v-if="entryOverview.error" class="inline-err"><Icon name="alert" :size="12" />取数失败：{{ entryOverview.error }}</div>
      </section>

      <!-- 模型白名单与主模型（语义对齐单层服务的 models / model / override_model） -->
      <section class="sec" tabindex="-1">
        <div class="sec-h">
          <span class="t">模型白名单</span>
          <span class="m">{{ entryWhitelist.length ? `已限制：对外 ${entryRouteCount} 个名` : "未启用 · 全部名可见" }}</span>
        </div>
        <div class="model-hint">非空 = 对外名只看这份清单（勾选顺序即 <code>/v1/models</code> 顺序）；留空 = 不限制。已选项在下拉里置顶，便于取消。</div>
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
              class="btn btn-sm"
              :disabled="!entryAccounts.length || modelRefreshing || engineRefreshing || saving || restarting"
              title="仅拉取当前勾选账号的模型列表，不更改运行中的路由"
              @click="refreshChoices"
            >{{ modelRefreshing ? "拉取中…" : "拉取候选" }}</button>
          </div>
        </label>
        <p v-if="entryAccounts.length" class="hint">
          <template v-if="entryAccountModels.size">已有 {{ entryAccountModels.size }} / {{ entryAccounts.length }} 个参与账号的模型缓存。</template>
          <template v-else>当前仅显示服务声明的模型。</template>
          点击「拉取候选」仅查询已勾选的账号。
        </p>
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
        <p v-if="entryModelListsComplete && unknownModels.length" class="model-hint">
          参与账号的候选中未找到 {{ unknownModels.join(" · ") }}。自定义模型仍可按入口规则转发。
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

      <section v-if="entryMultiAccount" class="sec" tabindex="-1">
        <div class="sec-h">
          <span class="t">重名检测</span>
          <span class="m">{{ entryDupSummary.total }} 处 · 已指定 {{ entryDupSummary.fixed }} · 待处理 {{ entryDupSummary.pending }}</span>
        </div>
        <p v-if="!entryModelListsComplete" class="hint">仅比较参与账号已声明和已缓存的模型。列表未拉齐，保留已有的提供方设置。</p>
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
              <!-- 不能用 allow-custom：providers 存的是账号 id，自定义输入框会把内部 id（acc-4）
                   直接显示出来。这里只在「该名字的提供方」里选，另加一条显式的「不指定」。 -->
              <SelectBox
                :model-value="entryProviderOf(d.name)"
                :options="[
                  { value: '', label: '不指定 · 都加前缀' },
                  ...d.owners.map((o: any) => ({ value: o.id || o.comment, label: o.comment || o.id })),
                ]"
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
        <p v-else class="hint">当前候选中没有跨账号重名。</p>
      </section>

      <!-- 底部动作栏：与配置页其它屏同一套（左状态、右动作，主操作永远最右） -->
      <div class="actionbar">
        <span class="stat" :class="{ idle: !dirty }">
          {{ dirty ? dirtyCount + " 处改动未保存" : entryRunning ? "运行中 · 无未保存改动" : "无未保存改动" }}
        </span>
        <span class="btns">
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
          <!-- 未启用且没在跑时没有可重启的东西：此时只留主操作「保存配置」，避免两个同名按钮 -->
          <button
            v-if="entryCfg.enabled || entryRunning"
            type="button"
            class="btn sm"
            :disabled="restarting || saving"
            :aria-busy="restarting"
            :title="
              !entryCfg.enabled
                ? '保存并停止入口进程：未启用聚合时不再监听'
                : '保存后重启入口进程：端口 / 凭证 / 白名单这类字段要重启入口才全部生效'
            "
            @click="$emit('save-and-restart')"
          >
            <Icon v-if="restarting" name="refresh" :size="11" class="spin" />
            {{ restarting ? "重启中…" : !entryCfg.enabled ? "保存并停止" : entryRunning ? "保存并重启" : "保存并启动" }}
          </button>
          <button type="submit" class="btn solid lg" :disabled="saving" :aria-busy="saving">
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
// 聚合页：运行状态总览 + 端口/凭证 + 参与账号勾选 + 模型白名单/主模型（语义对齐单层服务）
// + 重名检测（筛选 / 批量指定 / 分页）。账号级用量按页内 5 秒轮询刷新。
// 实时调用流水只在悬浮窗、统计页看，这里不放。
import { computed, ref, watch } from "vue";
import { api } from "../api";
import { cfg, dirty, dirtyCount, status } from "../stores/config";
import { rangeLabel } from "../stores/stats";
import {
  entryAccountAll,
  entryExplicitService,
  entryAccountChoices,
  // 账号级分组（含「没有服务」的账号直达行）与无效勾选清理
  entryAccountGroups as accountGroups,
  entryAccounts,
  entryStaleAccounts,
  clearStaleEntryAccounts,
  entryMissingProviders,
  entryUnusedProviders,
  clearUnusedEntryProviders,
  entryCfg,
  entryDupSummary,
  entryDuplicates,
  entryAccountModels,
  entryModelListsComplete,
  entryMultiAccount,
  entryModelChoices,
  entryPinnedServices,
  entryNameCount,
  entryOverview,
  entryPortLive,
  entryProviderOf,
  entryRunning,
  entryBusy,
  entryStaleWhitelist,
  entryUpstream,
  entryWhitelist,
  fetchEntryAccountModels,
  loadEntryOverview,
  setEntryAllAccounts,
  setEntryProvider,
  toggleEntryAccount,
} from "../stores/services";
import { askConfirm, showToast, toastError } from "../stores/ui";
import { fmtPct } from "../format";
import MultiSelect from "../components/MultiSelect.vue";
import SelectBox from "../components/SelectBox.vue";
import SectionNav from "../components/SectionNav.vue";
import Icon from "../components/Icon.vue";
import { fmtModelTime, modelRefreshing } from "../composables/useModels";

const props = withDefaults(
  defineProps<{
    active: boolean;
    revision?: string;
    saving?: boolean;
    restarting?: boolean;
    saveErrors?: string[];
  }>(),
  { saving: false, restarting: false, saveErrors: () => [] }
);

/** 引擎 /_refresh_models 在途：与 modelRefreshing（拉各账号候选）分开，按钮防重入要两个都看。 */
const engineRefreshing = ref(false);

const emit = defineEmits<{
  (e: "save"): void;
  (e: "discard"): void;
  (e: "save-and-restart"): void;
  // 启停后让面板立刻重读一次状态（否则要等 3s 心跳，按钮会短暂停在旧状态）
  (e: "refresh-status"): void;
}>();

const sections = computed(() => {
  const labels = ["状态", "入口", "接入", "账号", "白名单"];
  if (entryMultiAccount.value) labels.push("重名");
  return labels;
});

const unknownModels = computed(() => {
  const names = new Set(entryStaleWhitelist.value);
  const primary = String(entryCfg.value.model || "").trim();
  if (primary && !entryModelChoices.value.includes(primary) && !entryPinnedServices.value.includes(primary)) names.add(primary);
  return [...names];
});

/** 启用白名单后会被挡住的钉选式服务（它们只能以服务名调用）。 */
const blockedPinned = computed(() =>
  entryPinnedServices.value.filter((n: string) => !entryWhitelist.value.includes(n)),
);

const scopeChanged = computed(() => {
  const saved: string[] | undefined = status.entry?.accounts;
  return entryRunning.value && Array.isArray(saved)
    && (saved.length !== entryAccounts.value.length || saved.some(name => !entryAccounts.value.includes(name)));
});

/** 状态条上的「上游名」：未监听 / 未拉取 / 有失败账号 / 有缓存账号 / 完整，分开说。 */
const upstreamText = computed(() => {
  const u = entryUpstream.value;
  if (!entryRunning.value) return "未监听";
  if (scopeChanged.value) return "待更新";
  if (!u.total) return "未拉取";
  if (u.failed.length) return `${u.names} 个 · ${u.failed.length} 账号失败`;
  if (u.cached.length) return `${u.names} 个 · ${u.cached.length} 用缓存`;
  return `${u.names} 个`;
});
const upstreamClass = computed(() => {
  const u = entryUpstream.value;
  if (!entryRunning.value || scopeChanged.value || !u.total) return "";
  return u.ready ? "ok" : "warn";
});

/**
 * 「对外名」的口径：监听中以引擎上报的 candidates（`status.entry.task.names`）为准 ——
 * 白名单、失败账号回退、钉选服务它都算过了；未监听时引擎没有 candidates，只能按面板
 * 缓存估算，所以值前加 ≈，避免把估算值当成入口真正能路由的名字数。
 */
const entryRouteCount = computed(() =>
  entryRunning.value ? entryUpstream.value.routes : entryNameCount.value,
);
const entryRouteIsLive = computed(() => entryRunning.value);

/** `models_fetched_at` 是 RFC3339 UTC；显示前换成本地 MM-DD HH:mm（已是本地串就原样）。 */
const entryFetchedAt = computed(() => {
  if (scopeChanged.value) return "";
  const raw = entryUpstream.value.fetchedAt;
  if (!raw) return "";
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? raw : fmtModelTime(d.getTime());
});

/**
 * 配置里的端口已经存了、但进程还在老端口上监听（保存后没重启就会这样）。
 * 编辑到一半不提示：那时端口还只是草稿（保存也可能失败），底部「N 处改动未保存」已经说明状态。
 */
const portMismatch = computed(
  () =>
    !dirty.value &&
    entryRunning.value &&
    !!entryCfg.value.port &&
    Number(entryCfg.value.port) !== Number(entryPortLive.value),
);

// 候选按草稿勾选拉取，入口刷新只认已保存的账号。两个动作不能串联，否则会重复请求或探测旧账号。
async function refreshRoutes() {
  if (!entryRunning.value || dirty.value || scopeChanged.value || !props.revision || !entryAccounts.value.length || engineRefreshing.value || modelRefreshing.value) return;
  engineRefreshing.value = true;
  try {
    const result = await api.refreshEntryModels(props.revision);
    showToast(`聚合路由已刷新，共 ${Number(result?.names || 0)} 个对外名`, "success");
    emit("refresh-status");
  } catch (e) {
    toastError("刷新聚合路由失败", e);
  } finally {
    engineRefreshing.value = false;
  }
}

async function refreshChoices() {
  if (engineRefreshing.value || modelRefreshing.value || !entryAccounts.value.length) return;
  const participants = entryAccounts.value;
  const count = await fetchEntryAccountModels();
  if (participants !== entryAccounts.value || !props.active) return;
  if (!count) {
    showToast("未获取到候选，请检查参与账号的 OpenAI 端点与密钥", "error");
    return;
  }
  showToast(`已有 ${count} / ${participants.length} 个参与账号的模型候选`, count === participants.length ? "success" : "info");
}

/** checkbox 事件只取 checked（模板里少写一串断言）。 */
const ck = (e: Event) => (e.target as HTMLInputElement).checked;

/** 账号行：勾选状态（全部账号）+ 参与状态下的服务与用量拼成一行。 */
const accountRows = computed(() => {
  const byId = new Map(accountGroups.value.map(g => [g.id, g]));
  const failed = new Set(entryUpstream.value.failed);
  const cached = new Set(entryUpstream.value.cached);
  return entryAccountChoices.value.map((a: any) => {
    const g = a.on ? byId.get(a.id) : undefined;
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
      upFailed: failed.has(a.name),
      upCached: cached.has(a.name),
      svcText,
      useText,
    };
  });
});

// ---------- 接入方式（地址与凭证） ----------
/**
 * 展示用端口：监听中必须用真实监听端口（客户端要连的就是它）；没在监听时用配置端口，
 * 否则改完端口还没启动，地址栏还挂着上一次的旧端口，复制出去就是错的。
 */
const entryDisplayPort = computed(() =>
  entryRunning.value || !entryCfg.value.port
    ? entryPortLive.value
    : Number(entryCfg.value.port) || entryPortLive.value,
);
const entryBaseUrl = computed(() => `http://127.0.0.1:${entryDisplayPort.value}`);
/** 三类客户端的协议路径（展示与一键复制）。 */
const entryEndpoints = computed(() => [
  { name: "Anthropic", url: `${entryBaseUrl.value}/v1/messages` },
  { name: "OpenAI Chat", url: `${entryBaseUrl.value}/v1/chat/completions` },
  { name: "Responses", url: `${entryBaseUrl.value}/v1/responses` },
]);
const entryToken = computed(() => String(entryCfg.value.auth_token || cfg.auth_token || "").trim());
function copyCredential() {
  askConfirm("复制完整凭证？", "其他应用和剪贴板历史可能读取凭证。使用后请清理剪贴板。",
    () => copyText(entryToken.value, "凭证"), "复制凭证");
}
async function copyText(text: string, label: string) {
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
    showToast(`${label}已复制`, "success");
  } catch (e) {
    toastError("复制失败", e);
  }
}

// 只在聚合配置可见时读取本地用量。打开面板、切换标签或修改勾选都不主动请求上游。
watch([() => props.active, rangeLabel], ([active], _, cleanup) => {
  if (!active) return;
  void loadEntryOverview();
  const timer = window.setInterval(loadEntryOverview, 5000);
  cleanup(() => window.clearInterval(timer));
}, { immediate: true });

// ---------- 重名检测：筛选 + 分页 + 批量 ----------
const DUP_PAGE = 20;
const dupQuery = ref("");
const dupFilter = ref<"all" | "pending" | "fixed">("all");
const dupLimit = ref(DUP_PAGE);
const dupSelected = ref<string[]>([]);

const dupFiltered = computed(() => {
  const q = dupQuery.value.trim().toLowerCase();
  return entryDuplicates.value.filter((d: any) => {
    const fixed = d.owners.some((o: any) => o.id === entryProviderOf(d.name));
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
    emit("refresh-status");
    void loadEntryOverview();
  } catch (e) {
    toastError("聚合启动失败", e);
  }
}
async function stopEntry() {
  try {
    await api.stopEntry();
    showToast("聚合已停止", "success");
    emit("refresh-status");
  } catch (e) {
    toastError("聚合停止失败", e);
  }
}

// ---------- 数字格式（本页只用得上原样分组：账号级用量是几百几千的量级） ----------
const fmtN = (v: any) => Number(v || 0).toLocaleString();
</script>

<style scoped>
/* 保存/重启按钮里的转圈（与 ServicesView 同一套：keyframes 定义在全局 styles.css） */
.spin { animation: spin 0.8s linear infinite; }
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
/* 状态条：标签在上、值在下。比 KPI 板块轻，进来第一眼就能核对入口在不在跑。
   六格一行；窄窗（悬浮窗尺寸）折成 3×2，不会把「42 个 · 1 账号失败」挤成省略号。
   分隔线用格子的 inset 阴影，容器自身透明，折行时不会留下被 gap 底色填满的空格。 */
.estate {
  display: grid;
  grid-template-columns: repeat(6, 1fr);
  background:linear-gradient(145deg,var(--acc-2),var(--ink-1));
  border: 1px solid var(--line);
  border-radius: var(--r-sm);
  overflow: hidden;
  margin: 2px 0 4px;
}
@media (max-width: 860px) {
  .estate { grid-template-columns: repeat(3, 1fr); }
}
.ecell {
  display: flex;
  min-width: 0;
  flex-direction: column;
  gap: 3px;
  padding: 7px 9px;
  box-shadow: inset -1px -1px 0 var(--line);
  transition:background .18s;
}
.ecell:hover { background:var(--hover-strong); }
.ek {
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt-3);
  text-transform: uppercase;
  letter-spacing: 0.05em;
}
.ev {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: var(--fs-body);
  font-weight: 600;
  color: var(--txt);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ev.mono { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.ev.ok { color: var(--ok); }
.ev.warn { color: var(--warn); }
.edot {
  flex: none;
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: var(--txt-3);
  opacity: 0.55;
}
.edot.on { background: var(--ok); opacity: 1; }
.edot.busy { background: var(--warn); opacity: 1; }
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
/* 未参与的账号整行压暗：一眼分得出「有哪些账号」和「哪些在聚合里」 */
.acct-row.off { opacity: 0.55; }
.acct-row input[type="checkbox"] { flex: none; }
.acct-dot {
  flex: none; width: 5px; height: 5px; border-radius: 50%;
  background: var(--txt-3); opacity: 0.55;
}
.acct-dot.on { background: var(--ok); opacity: 1; }
.acct-dot.busy { background: var(--warn); opacity: 1; }
.acct-nm { flex: none; font-weight: 600; }
.acct-warn {
  flex: none;
  padding: 0 5px;
  border-radius: var(--r-xs);
  font-size: var(--fs-fine);
  background: color-mix(in srgb, var(--warn) 14%, transparent);
  color: var(--warn);
  white-space: nowrap;
}
/* 同一个提示条里两档退化配色分开：失败红、用缓存琥珀（提示条整体按最严重的那档着色） */
.estate + .model-hint {
  font: 500 var(--fs-label)/1.65 var(--font-ui);
  margin-top: 7px;
  overflow-wrap: anywhere;
}
[data-theme="light"] .estate + .model-hint.err {
  color: color-mix(in srgb, var(--err) 82%, var(--txt));
}
.model-hint .cached { color: var(--warn); }
/* 拉取失败比「用缓存顶着」更严重：同一徽标用红/琥珀区分两档退化 */
.acct-warn.err {
  background: color-mix(in srgb, var(--err) 14%, transparent);
  color: var(--err);
}
.acct-svc {
  min-width: 0; flex: 1;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  font-family: var(--font-mono); font-size: var(--fs-fine); color: var(--txt-3);
}
.acct-use {
  flex: none; font-family: var(--font-mono); font-size: var(--fs-fine);
  color: var(--txt-3); font-variant-numeric: tabular-nums; white-space: nowrap;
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
