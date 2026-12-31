<template>
  <div class="popover">
    <div v-if="configLoadError || configSaveError" class="load-error" role="alert">
      <span>{{ configLoadError || configSaveError }}</span>
      <div>
        <button type="button" class="btn btn-sm" @click="showConfigLocation">文件位置</button>
        <button v-if="canRestore" type="button" class="btn btn-sm" :disabled="recovering" @click="requestRecovery(true)">恢复备份</button>
        <button v-if="configLoadError" type="button" class="btn btn-sm" :disabled="recovering" @click="requestRecovery(false)">{{ recovering ? "处理中…" : "重新读取" }}</button>
        <button v-else type="button" class="btn btn-sm" :disabled="saving" @click="saveConfig()">重试保存</button>
      </div>
    </div>
    <div v-else-if="statusFailed" class="load-error" role="alert">
      <span>无法读取代理状态，当前显示的信息可能已过期。</span>
      <div><button class="btn btn-sm" @click="loadStatus()">重试</button></div>
    </div>
    <div v-else-if="failedProxy" class="load-error proxy-failure" role="alert">
      <span>{{ failedProxy.label }} · {{ failedProxy.reason }}。请检查端口和配置。</span>
      <div>
        <button class="btn btn-sm" @click="dismissProxy(failedProxy.id)">关闭</button>
        <button class="btn btn-sm" @click="openHelp">诊断</button>
        <button class="btn btn-sm" :disabled="retryingProxy || saving" @click="retryProxy">{{ retryingProxy ? "正在启动…" : "重新启动" }}</button>
      </div>
    </div>
    <header class="head" :inert="saving || recovering">
      <div class="brand">
        <span class="logo"><Icon name="swap" :size="15" /></span>
        <div class="brand-txt">
          <div class="title">o2a-proxy</div>
          <!-- 状态行：胶囊点 + 状态字 · 竖线 · 端口串。运行态才上色，停止时整行转灰，
               比原来「一行文字 + 右侧一颗孤立信号灯」更好读，也少一个悬浮元素。 -->
          <div v-if="unavailable || statusFailed" class="sub" id="headSub">
            <span>{{ unavailable ? "等待恢复配置" : "服务状态未知" }}</span>
          </div>
          <div v-else class="sub" id="headSub" :title="headSubTitle">
            <span class="state" :class="headOrbCls" :title="headOrbTitle">
              <span class="d"></span>{{ headStateText }}
            </span>
            <i></i>
            <span class="sub-rest">{{ headRestText }}</span>
            <span v-if="selected !== ALL && activeSvc?.context_1m" class="on-tag">1M</span>
            <span v-if="offError" class="off-err" :title="offError">{{ offError }}</span>
          </div>
        </div>
      </div>
      <div class="head-actions">
        <button class="icon-btn" :title="themeTitle" @click="onToggleTheme">
          <Icon :name="themeIcon" :size="14" />
        </button>
        <button class="icon-btn" title="添加服务" :disabled="unavailable" @click="addService"><Icon name="plus" :size="14" /></button>
        <button
          class="icon-btn"
          :title="floatService ? '为「' + floatService + '」开启悬浮看板' : '开启全部悬浮看板'"
          @click="onToggleFloat"
        ><Icon name="float" :size="14" /></button>
        <div ref="moreWrap" class="more-wrap">
          <button
            class="icon-btn"
            :class="{ active: moreOpen }"
            title="更多：导入/导出配置、日志、帮助"
            aria-haspopup="menu"
            :aria-expanded="moreOpen"
            @click="toggleMore"
          >
            <Icon name="more" :size="14" />
          </button>
          <Transition name="morefade">
            <div v-if="moreOpen" class="more-menu" role="menu" @keydown.esc.stop="closeMore">
              <button class="more-item" role="menuitem" :disabled="unavailable" @click="openIO('import')">
                <Icon name="upload" :size="12" /><span>导入配置…</span>
              </button>
              <button class="more-item" role="menuitem" :disabled="unavailable" @click="openIO('export')">
                <Icon name="download" :size="12" /><span>导出配置…</span>
              </button>
              <div class="more-sep" role="separator"></div>
              <button class="more-item" role="menuitem" @click="openLogs">
                <Icon name="scroll" :size="12" /><span>查看日志</span>
              </button>
              <button class="more-item" role="menuitem" @click="openHelp">
                <Icon name="help" :size="12" /><span>帮助与诊断</span>
              </button>
            </div>
          </Transition>
        </div>
      </div>
    </header>

    <!-- 主导航始终在同一位置。服务选择只属于统计与配置，不参与主导航的布局。 -->
    <nav class="tabs" aria-label="主导航" :inert="saving || recovering" @keydown="navigateTabs">
      <button v-for="(item,index) in navigation" :key="item.id" class="tab"
        :class="{ active: page === item.id }" :aria-current="page === item.id ? 'page' : undefined"
        :title="item.label + ' · Ctrl / ⌘ ' + (index + 1)" @click="goPage(item.id)">
        <Icon :name="item.icon" :size="14"/>{{ item.label }}
        <span v-if="item.id === 'config' && dirty && !unavailable" class="tab-dirty" role="status" aria-label="配置有未保存改动" :title="dirtyCount + ' 处改动未保存'"></span>
      </button>
    </nav>

    <div v-show="!unavailable && isServicePage" class="service-context" :inert="saving || recovering">
      <div class="svc-bar">
        <div class="svc-tabs-zone">
          <Transition name="swapfade">
            <div v-if="!useListView" class="svc-tabs" ref="svcTabs" @mousedown="onTabsDown" @wheel.prevent="onTabsWheel" @scroll="onTabsScroll">
              <button class="svc-tab" :class="{ active: selected === '__all__' }" @click="selectAll">
                <span class="dot" :class="{ on: anyRunning, busy: anyBusy }"></span>全部
              </button>
              <!-- 聚合标签常驻：「未启用」时也要能点进去勾选启用（否则入口开关藏在全局配置里，
                   新用户根本找不到聚合页） -->
              <button
                class="svc-tab svc-entry-tab"
                :class="{ active: selected === ENTRY_KEY, 'entry-off': !entryCfg.enabled }"
                :title="entryDisplayName + ' · :' + entryPortLive + ' · ' + (!entryCfg.enabled ? '未启用' : entryRunning ? '运行中' : '已停止')"
                @click="selectEntry"
              >
                <span class="dot" :class="{ on: entryRunning, busy: entryBusy }"></span>{{ entryDisplayName }}
                <span class="power" @click.stop="toggleEntryRun" :title="entryRunning ? '停止聚合' : '启动聚合'">
                  <Icon :name="entryRunning ? 'stop' : 'play'" :size="10" />
                </span>
              </button>
              <button
                v-for="s in serviceList"
                :key="s.id || s.comment"
                class="svc-tab"
                :class="{ active: selected === (s.id || s.comment) }"
                @click="selectService(s)"
                :title="s.comment + ' · ' + (s.client || 'auto') + ' · :' + (s.listen_address ?? '?')"
              >
                <span class="dot" :class="{ on: runningMap[s.id], busy: busyMap[s.id] }"></span>{{ s.comment }}
                <span class="power" @click.stop="toggleSvc(s.id)" :title="runningMap[s.id] ? '停止' : '启动'">
                  <Icon :name="runningMap[s.id] ? 'stop' : 'play'" :size="10" />
                </span>
              </button>
            </div>
            <span v-else class="svc-mode-hint" aria-hidden="true">
              <Icon name="grip" :size="11" />拖动调整服务顺序 · 松手自动保存
            </span>
          </Transition>
          <span v-if="tabEdgeL && !useListView" class="tab-edge left" aria-hidden="true"></span>
          <span v-if="tabEdgeR && !useListView" class="tab-edge right" aria-hidden="true"></span>
        </div>
        <button class="icon-btn svc-toggle" :class="{ active: useListView }"
                :title="useListView ? '切换为标签栏' : '切换为服务列表（拖动排序）'"
                @click="toggleListView">
          <Icon :name="useListView ? 'panel' : 'chevron-down'" :size="12" />
        </button>
      </div>

      <!--  服务列表视图：服务 >6 自动启用，或手动切换；拖动行 ⠿ 调整顺序（松手自动保存） -->
      <Transition name="slvroll">
        <div v-if="useListView" class="slv-roll">
          <div class="slv-roll-clip">
            <div class="card slv-card">
              <ServiceListView ref="listViewRef" :services="listRows" @open="openServiceFromList" @toggle="toggleSvc"
                               @clone="cloneById" @remove="removeById"
                               @reorder="reorderServices" @reorder-end="onReorderEnd"
                               @batch-start="(ids) => batchRun(ids, true)" @batch-stop="(ids) => batchRun(ids, false)"
                               @batch-remove="batchRemove" />
            </div>
          </div>
        </div>
      </Transition>
    </div>

    <main ref="panelMain" :inert="saving || recovering">
      <KeepAlive>
        <AgentsView v-if="page === 'agents'" />
      </KeepAlive>
      <section v-if="unavailable && page !== 'agents'" class="panel active">
        <h3>等待恢复配置</h3>
        <p>配置尚未读取，暂时无法管理服务、账号和代理统计。请按顶部提示修复文件。仍可在 Agent 页查看本机会话用量。</p>
      </section>
      <template v-if="!unavailable">
      <!-- 统计（拆分为 views/StatsView.vue） -->
      <section v-show="page === 'stats'" class="panel stats-panel" :class="{ active: page === 'stats' }">
        <StatsView :theme="theme" @add-service="addService" @go-accounts="goAccounts" />
      </section>
      <!-- 配置（拆分为 views/ServicesView.vue；选中「聚合」时展示统一入口配置 views/EntryView.vue） -->
      <section v-show="page === 'config'" class="panel" :class="{ active: page === 'config' }">
        <EntryView
          v-if="selected === ENTRY_KEY"
          :active="page === 'config' && panelVisible"
          :revision="revision"
          :saving="saving"
          :restarting="restarting"
          :save-errors="saveErrors"
          @save="saveConfig()"
          @discard="discardChanges()"
          @save-and-restart="saveAndRestartEntry"
          @refresh-status="loadStatus()"
        />
        <ServicesView
          v-else
          :saving="saving"
          :restarting="restarting"
          :save-errors="saveErrors"
          @save="saveConfig()"
          @save-and-restart="saveAndRestart"
          @discard="discardChanges()"
          @restart-service="restartActive"
          @stop-service="stopActive"
          @clone="cloneService()"
          @remove="removeSvc()"
          @refresh-models="refreshModels(true)"
          @reload="onLocationReload"
        />
      </section>
      <!-- 账号（拆分为 views/AccountsView.vue） -->
      <section v-show="page === 'accounts'" class="panel" :class="{ active: page === 'accounts' }">
        <AccountsView :save-errors="saveErrors" :acc-stats="accStats" :acc-stats-state="accStatsState" @save="saveConfig()" />
      </section>
      </template>
    </main>

    <footer class="foot">
      <span>o2a-proxy · v{{ version }}</span>
      <button class="link-btn" @click="quitApp">退出应用</button>
    </footer>
    <div
      id="toast"
      class="toast"
      :class="{ show: !!toast, [toastType]: !!toast }"
      role="status"
      aria-live="polite"
      aria-atomic="true"
    >
      <span class="toast-msg">{{ toast }}</span>
      <button v-if="toastAction" class="toast-act" @click="onToastAction">{{ toastAction.label }}</button>
      <button v-if="toast && toastAction" class="toast-x" @click="dismissToast">×</button>
    </div>
    <HelpDialog :open="helpOpen" :config-ready="!!revision && !configLoadError" :save-failed="!!configSaveError"
      :status-ready="statusReady" :has-proxy-failure="!!failedProxy" @close="helpOpen = false" />
    <ConfigIODialog :open="ioOpen" :mode="ioMode" @close="ioOpen = false" />
    <LogView :open="logOpen" @close="logOpen = false" />
    <ConfirmDialog
      :open="!!confirmBox"
      :title="confirmBox?.title || ''"
      :message="confirmBox?.message || ''"
      :choices="confirmBox?.choices || []"
      :focus-index="confirmBox?.focusIndex || 0"
      @pick="onConfirmChoice"
      @cancel="confirmBox = null"
    />
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, reactive, ref, watch } from "vue";
import { emit, listen } from "./transport";
import { api } from "./api";
import ConfigIODialog from "./components/ConfigIODialog.vue";
import ConfirmDialog from "./components/ConfirmDialog.vue";
import HelpDialog from "./components/HelpDialog.vue";
import LogView from "./components/LogView.vue";
import Icon from "./components/Icon.vue";
import ServiceListView, { type ServiceRow } from "./components/ServiceListView.vue";
import AgentsView from "./views/AgentsView.vue";
import AccountsView from "./views/AccountsView.vue";
import ServicesView from "./views/ServicesView.vue";
import { applyTheme, getTheme, toggleTheme, watchSystemTheme, type Theme } from "./theme";
import {
  MODEL_CACHE_TTL,
  cacheKey,
  fmtModelTime,
  modelCache,
  performFetchModels,
  setModelHint,
} from "./composables/useModels";
import {
  invalidateQuota,
  loadLive,
  loadStats,
  modelFilter,
  stats,
} from "./stores/stats";
import StatsView from "./views/StatsView.vue";
import {
  accountById,
  activeSvc,
  anyBusy,
  anyRunning,
  busyMap,
  commitComment,
  commentErr,
  commitModelsMap,
  entryDisplayName,
  findAccountByRef,
  floatService,
  runningMap,
  serviceList,
} from "./stores/services";
import {
  dirty,
  dirtyCount,
  ensureSvcIds,
  ensureUiBlocks,
  newSvcId,
  page,
  rollbackCfg,
  selected,
  selectedSvc,
  snapCfg,
  status,
  cfg,
  ALL,
} from "./stores/config";
import {
  ensureEntryCfg,
  entryAccounts,
  entryCfg,
  entryBusy,
  entryNameCount,
  entryProviderOf,
  entryPortLive,
  entryRunning,
  toggleEntryRun,
} from "./stores/services";
import {
  DEFAULT_ENTRY_NAME,
  DEFAULT_ENTRY_PORT,
  applyMirrorToService,
  applyServiceToMirror,
  entryDisplayNameOf,
  entryServiceIdOf,
  findEntryService,
  isEntryService,
  isReservedServiceKey,
} from "./stores/entryShape";
import { version } from "../package.json";
import { isEndpointValid } from "./stores/diagnostics";
import { normalizeAccountDefaults } from "./stores/accountDefaults";
import EntryView from "./views/EntryView.vue";
import {
  confirmBox,
  toast,
  toastType,
  toastAction,
  askConfirm,
  askUnsaved,
  dismissToast,
  errText,
  onConfirmChoice,
  onToastAction,
  showToast,
  toastError,
} from "./stores/ui";

const panelMain = ref<HTMLElement | null>(null);
const svcTabs = ref<HTMLElement | null>(null);
let tabsDrag: { startX: number; startScroll: number; moved: boolean } | null = null;

// 服务标签栏：鼠标拖拽横向滚动 + 滚轮横向滚动（服务多时避免难用的窄滚动条）
function onTabsDown(e: MouseEvent) {
  // 启停按钮上的按下不触发拖动，保留点击语义
  if ((e.target as HTMLElement).closest(".power")) return;
  tabsDrag = { startX: e.clientX, startScroll: svcTabs.value?.scrollLeft || 0, moved: false };
  // 注意：不在 mousedown 时加 dragging 类（pointer-events:none 会吞掉 mouseup/click，导致标签无法切换）
  const onMove = (ev: MouseEvent) => {
    const d = tabsDrag;
    if (!d || !svcTabs.value) return;
    const dx = ev.clientX - d.startX;
    // 超过阈值才算拖动：此时才加 dragging 类（防 hover 闪烁）并开始滚动
    if (!d.moved && Math.abs(dx) > 4) {
      d.moved = true;
      svcTabs.value.classList.add("dragging");
    }
    if (d.moved) svcTabs.value.scrollLeft = d.startScroll - dx;
  };
  const onUp = () => {
    const wasDrag = tabsDrag?.moved;
    tabsDrag = null;
    svcTabs.value?.classList.remove("dragging");
    window.removeEventListener("mousemove", onMove);
    window.removeEventListener("mouseup", onUp);
    if (wasDrag) {
      // 拖动结束不选中服务：拦截本次 click
      document.addEventListener(
        "click",
        (ev) => {
          ev.stopPropagation();
          ev.preventDefault();
        },
        { capture: true, once: true }
      );
    }
  };
  window.addEventListener("mousemove", onMove);
  window.addEventListener("mouseup", onUp);
}

function onTabsWheel(e: WheelEvent) {
  const el = svcTabs.value;
  if (!el) return;
  const dx = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
  el.scrollLeft += dx;
}
const offError = ref("");
/** 配置/密钥读取失败的原因（非空时面板顶部常驻横幅，避免"看起来配置是空的"）。 */
const configLoadError = ref("");
const configSaveError = ref("");
const recovering = ref(false);
const canRestore = ref(false);
const revision = ref<string>();
const unavailable = computed(() => revision.value === undefined && !!configLoadError.value);
watch(dirty, changed => { if (!changed) configSaveError.value = ""; });

function configFailure(error: unknown, operation: "read" | "write" | "restore") {
  // File/parser errors can contain paths or excerpts of private values.
  const code = errText(error).match(/^\[([A-Z_]+)\]/)?.[1];
  configSaveError.value = "";
  canRestore.value = code === "CONFIG_INVALID";
  if (code === "CONFIG_INVALID") {
    configLoadError.value = "配置或凭据损坏，已阻止写入。请修复 config.json 和 auth.json，或恢复成对备份。";
  } else if (code === "RECOVERY_FAILED") {
    configLoadError.value = "上次保存中断，自动恢复失败。已阻止写入。保留目录内的临时文件与备份，检查权限和磁盘空间后重新读取。";
  } else if (code === "BACKUP_INVALID" || operation === "restore") {
    configLoadError.value = "备份不可用或恢复失败。已阻止写入，请检查目录权限，或手动恢复同一版本的配置和凭据后重新读取。";
  } else if (code === "CONFIG_CONFLICT") {
    configLoadError.value = "其他实例已修改配置。当前编辑仍保留，请先导出要保留的修改，再重新读取磁盘版本。";
  } else {
    const hint = code === "CONFIG_BUSY" ? "其他实例正在操作配置，请稍后重试。" : "请检查配置目录权限和磁盘空间。";
    if (operation === "write") configSaveError.value = "保存失败，当前编辑仍保留。" + hint;
    else configLoadError.value = "读取失败，已阻止写入。" + hint;
  }
}

async function showConfigLocation() {
  try {
    const location = await api.getConfigLocation();
    askConfirm("配置文件位置", location.base || location.config, () => {
      api.openConfigFile().catch(() => showToast("无法打开配置文件，请检查文件权限", "error"));
    }, "打开配置", "primary");
  } catch {
    showToast("无法获取配置路径，请检查应用数据目录", "error");
  }
}
/** 保存/校验失败时逐条列出的问题（配置页顶部渲染，改一条少一条）。 */
const saveErrors = ref<string[]>([]);

/** 写错误并把红条滚进视野：保存按钮在页底，不滚的话用户只看得到一条 toast。 */
function setSaveErrors(errs: string[]) {
  saveErrors.value = errs;
  if (!errs.length) return;
  void nextTick(() => {
    document
      .querySelector(".panel.active .band.err")
      ?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  });
}
/** 保存 / 重启的进行中标记：两个按钮各自防重入，且互不锁死。 */
const saving = ref(false);
const restarting = ref(false);
const navigation = [
  { id: "stats", label: "统计", icon: "chart" },
  { id: "config", label: "配置", icon: "sliders" },
  { id: "accounts", label: "账号", icon: "person" },
  { id: "agents", label: "Agent", icon: "agent" },
] as const;
type Page = typeof page.value;
const isServicePage = computed(() => page.value === "stats" || page.value === "config");
let lastServicePage: "stats" | "config" = "stats";
const theme = ref<Theme>(getTheme());
const tabEdgeL = ref(false);
const tabEdgeR = ref(false);

// 模型缓存子系统移至 composables/useModels.ts（与账号页连通性测试共享）
const accStats = reactive<Record<string, any>>({});
const accStatsState = reactive<Record<string, "loading" | "ok" | "err">>({});

// ---------- 确认弹层（状态移至 stores/ui.ts） ----------

// ---------- 主题（深/浅/跟随系统） ----------
const themeIcon = computed(() => (theme.value === "system" ? "auto" : theme.value === "dark" ? "sun" : "moon"));
const themeTitle = computed(() =>
  theme.value === "system"
    ? "跟随系统（点击切为深色）"
    : theme.value === "dark"
      ? "切换到浅色"
      : "切换为跟随系统"
);
function emitTheme() {
  emit("o2a-theme", theme.value).catch(() => {});
}
function onToggleTheme() {
  theme.value = toggleTheme();
  emitTheme();
}

// ---------- 服务标签栏：溢出渐隐提示 ----------
function onTabsScroll() {
  const el = svcTabs.value;
  if (!el) {
    tabEdgeL.value = tabEdgeR.value = false;
    return;
  }
  tabEdgeL.value = el.scrollLeft > 2;
  tabEdgeR.value = el.scrollLeft < el.scrollWidth - el.clientWidth - 2;
}

// 账号聚合统计（前端合并该账号下各服务的 getStats）
function loadAccountStats() {
  if (page.value !== "accounts") return;
  (cfg.accounts || []).forEach((acc: any) => {
    const svcs = (cfg.services || []).filter((s: any) => s.account === acc.id);
    if (!svcs.length) {
      loadAccountDirectStats(acc);
      return;
    }
    // 已有数据时静默刷新，避免每 10s 轮询闪烁
    if (!accStats[acc.id]) accStatsState[acc.id] = "loading";
    Promise.all(svcs.map((s: any) => api.getStats(s.id || s.comment)))
      .then((res: any[]) => {
        let cost = 0, req = 0, mcost = 0, mreq = 0;
        res.forEach((r: any) => {
          cost += Number(r.today?.cost || 0);
          req += Number(r.today?.requests || 0);
          mcost += Number(r.month?.cost || 0);
          mreq += Number(r.month?.requests || 0);
        });
        accStats[acc.id] = { today: { cost, requests: req }, month: { cost: mcost, requests: mreq } };
        accStatsState[acc.id] = "ok";
      })
      .catch(() => {
        accStats[acc.id] = { today: { cost: 0, requests: 0 }, month: { cost: 0, requests: 0 } };
        accStatsState[acc.id] = "err";
      });
  });
}
/**
 * 无服务账号（账号直达）的用量：引擎为「参与聚合但没有非钉选服务」的账号合成
 * 账号直达服务，统计记在账号显示名（name || id）下 —— 以前前端直接填 0，账号页
 * 「今日」恒为 0。这里按账号显示名取一次，取不到就退回 0。
 *
 * 显示名与某个服务 comment 撞车时不动（否则会把那个服务的流量算到这个账号头上）。
 */
function loadAccountDirectStats(acc: any) {
  const display = String(acc.name || acc.id || "").trim();
  const clash = (cfg.services || []).some(
    (s: any) => String(s.comment || "").trim() === display
  );
  if (!display || clash) {
    accStats[acc.id] = { today: { cost: 0, requests: 0 }, month: { cost: 0, requests: 0 } };
    accStatsState[acc.id] = "ok";
    return;
  }
  if (!accStats[acc.id]) accStatsState[acc.id] = "loading";
  api
    .getStats(display)
    .then((r: any) => {
      accStats[acc.id] = {
        today: { cost: Number(r?.today?.cost || 0), requests: Number(r?.today?.requests || 0) },
        month: { cost: Number(r?.month?.cost || 0), requests: Number(r?.month?.requests || 0) },
      };
      accStatsState[acc.id] = "ok";
    })
    .catch(() => {
      accStats[acc.id] = { today: { cost: 0, requests: 0 }, month: { cost: 0, requests: 0 } };
      accStatsState[acc.id] = "err";
    });
}
// （accStatsText / testAccount / debounceTestAccount / addAccount / removeAccount
//   已移至 views/AccountsView.vue）

async function fetchModels(force = false) {
  // 聚合页只在用户手动拉取时请求参与账号，不能沿用上次选中的独立服务。
  if (selected.value === ENTRY_KEY) return;
  if (selected.value === ALL) {
    setModelHint("选择具体服务后可拉取模型列表", false);
    return;
  }
  const s = activeSvc.value;
  if (!s) {
    setModelHint("");
    return;
  }
  const acc = accountById(s.account);
  if (!acc) {
    setModelHint("请先在「账号」页创建并绑定账号", false);
    return;
  }
  const baseUrl = String(acc.openai_url || "").trim();
  const apiKey = String(acc.api_key || "").trim();
  if (!baseUrl) {
    setModelHint("该账号未配置 OpenAI 端点，无法拉取模型列表", false);
    return;
  }
  const key = cacheKey(baseUrl, apiKey);
  const entry = modelCache.get(key);
  const now = Date.now();
  if (!force && entry && now - entry.fetchedAt < MODEL_CACHE_TTL) {
    setModelHint(`已加载 ${entry.models.length} 个模型（更新于 ${fmtModelTime(entry.fetchedAt)}）`, false);
    return;
  }
  if (!force && entry && entry.models.length) {
    if (!apiKey) {
      setModelHint(`模型可能已过期（上次成功 ${fmtModelTime(entry.fetchedAt)}）；该账号未填写 Key，无法刷新`, true);
      return;
    }
    setModelHint(`模型可能已过期（上次成功 ${fmtModelTime(entry.fetchedAt)}），正在后台刷新…`, false);
    void performFetchModels(baseUrl, apiKey).then((models) => {
      const curSvc = activeSvc.value;
      const curAcc = curSvc ? accountById(curSvc.account) : null;
      const curKey = curAcc
        ? cacheKey(String(curAcc.openai_url || "").trim(), String(curAcc.api_key || "").trim())
        : "";
      if (curKey !== key) return; // 用户已切换服务/账号，不污染当前提示
      if (models !== null) {
        setModelHint(`已加载 ${models.length} 个模型（更新于 ${fmtModelTime(Date.now())}）`, false);
      } else if (modelCache.get(key)?.models?.length) {
        setModelHint("后台刷新失败，已保留上次成功列表", true);
      }
    });
    return;
  }
  if (!apiKey) {
    setModelHint("该账号未填写 API Key，拉取模型列表需要 Key", false);
    return;
  }
  setModelHint("正在拉取模型列表…", false);
  const models = await performFetchModels(baseUrl, apiKey);
  const curSvc = activeSvc.value;
  const curAcc = curSvc ? accountById(curSvc.account) : null;
  const curKey = curAcc
    ? cacheKey(String(curAcc.openai_url || "").trim(), String(curAcc.api_key || "").trim())
    : "";
  if (curKey !== key) return; // 等待期间用户切换了服务/账号，不污染当前提示
  if (models !== null) {
    setModelHint(`已加载 ${models.length} 个模型（更新于 ${fmtModelTime(Date.now())}）`, false);
  } else if (modelCache.get(key)?.models?.length) {
    setModelHint("刷新失败，已保留上次成功列表；可点击右侧刷新重试", true);
  } else {
    setModelHint("拉取模型失败", true);
  }
}

async function refreshModels(force = true) {
  await fetchModels(force);
}

// ---------- Toast（状态与逻辑移至 stores/ui.ts） ----------

// 退出应用：确认（运行中的代理会被停止）
function quitApp() {
  askConfirm(
    "退出应用",
    "确定退出 o2a-proxy？\n运行中的代理服务将被停止。",
    () => {
      api.quitApp();
    },
    "退出"
  );
}

// 服务标签以配置为准（添加/删除立即生效），运行态从 status 映射
const headOrbCls = computed(() => (anyBusy.value ? "busy" : anyRunning.value ? "running" : "stopped"));
const headOrbTitle = computed(() =>
  anyBusy.value ? "正在处理请求" : anyRunning.value ? "运行中" : "已停止"
);
/** 头部状态行：运行中显示「N 个运行中」，否则「已停止」。 */
const headStateText = computed(() =>
  anyBusy.value ? "处理中" : anyRunning.value ? `${runningList.value.length + (entryRunning.value ? 1 : 0)} 个运行中` : "已停止"
);
/** 状态行右半段：有端口就列端口（等宽），一个都没跑就给服务总数。 */
const headPorts = computed(() => {
  const ports = runningList.value.map((s: any) => s.listen_address).filter(Boolean);
  if (entryRunning.value) ports.unshift(entryPortLive.value);
  return ports;
});
/** 状态行右半段：跑着就列端口；没跑时给「N 个服务」，选中单个服务时补上它的端口与模型。 */
const headRestText = computed(() => {
  if (headPorts.value.length) return headPorts.value.join(" · ");
  if (selected.value !== ALL) {
    const s = activeSvc.value;
    if (s) return [s.listen_address ? ":" + s.listen_address : "", s.model || ""].filter(Boolean).join(" · ") || "未配置";
  }
  return `${serviceList.value.length} 个服务`;
});
const headSubTitle = computed(() => headPorts.value.length ? "监听端口：" + headPorts.value.join(" / ") : headStateText.value);
function selectService(s: any) {
  selectedSvc.value = s;
  selected.value = s.id || s.comment;
}
/** 选中聚合作为统计口径（与真实服务标签一致：只选中不跳页；聚合配置页走底部页签）。 */
function selectEntry() {
  selectedSvc.value = null;
  selected.value = ENTRY_KEY;
}
function selectAll() {
  selectedSvc.value = null;
  selected.value = ALL;
}
function navigateTabs(event: KeyboardEvent) {
  const nav = event.currentTarget as HTMLElement;
  const tabs = [...nav.querySelectorAll<HTMLButtonElement>(".tab")];
  const current = tabs.indexOf(event.target as HTMLButtonElement);
  if (current < 0 || event.altKey || event.ctrlKey || event.metaKey) return;
  const next = ({ ArrowLeft: (current + tabs.length - 1) % tabs.length, ArrowRight: (current + 1) % tabs.length,
    Home: 0, End: tabs.length - 1 } as Record<string, number>)[event.key];
  if (next === undefined) return;
  event.preventDefault();
  tabs[next].focus({ preventScroll: true });
  goPage(navigation[next].id);
}

// 查看本地用量不会提交或丢弃表单。返回原编辑页也无需打断，其余切页仍按原规则确认。
let beforeAgents: Page = "stats";
function goPage(p: Page) {
  if (p === page.value) return;
  const visiting = p === "agents" || (page.value === "agents" && p === beforeAgents);
  if (!visiting && dirty.value && !unavailable.value) {
    askUnsaved(
      // 保留：先落盘（失败就停在原页，不带着未保存状态跳走）
      async () => {
        if (await saveConfig()) page.value = p;
      },
      // 丢弃：真回滚到上次保存的内容，再跳页
      () => {
        discardChanges();
        page.value = p;
      },
      `当前修改尚未保存。切换到「${navigation.find(item => item.id === p)?.label}」前请选择如何处理：
· 保留并继续 = 先写入 config.json，再切页
· 丢弃改动 = 还原到上次保存的内容，再切页`
    );
    return;
  }
  page.value = p;
}

// ----------  克隆服务 ----------
function cloneService(svc?: any) {
  const s = svc || activeSvc.value;
  if (!s) return;
  const used = new Set(
    (cfg.services || [])
      .map((x: any) => Number(x.listen_address))
      .filter((n: any) => Number.isFinite(n))
  );
  let port = Number(s.listen_address) || 11011;
  do {
    port = port >= 65535 ? 11011 : port + 1;
  } while (used.has(port));
  const copy = JSON.parse(JSON.stringify(s));
  copy.id = newSvcId();
  copy.comment = (s.comment || "服务") + "-copy";
  copy.listen_address = port;
  cfg.services.push(copy);
  selectedSvc.value = copy;
  selected.value = copy.id;
  showToast(`已克隆「${s.comment}」→ 端口 :${port}，保存后生效`, "success");
}
function cloneById(id: string) {
  if (isEntryRow(id)) {
    showToast("聚合不需要克隆（它已经把参与账号合并在一个端口上）", "error");
    return;
  }
  const s = (cfg.services || []).find((x: any) => (x.id || x.comment) === id);
  if (s) cloneService(s);
}
function removeById(id: string) {
  if (isEntryRow(id)) {
    showToast("聚合是构造出来的服务，不能删除；到「聚合」页关闭启用即可", "error");
    return;
  }
  const s = (cfg.services || []).find((x: any) => (x.id || x.comment) === id);
  if (s) removeSvc(s);
}

// ----------  服务列表视图（手动切换，偏好持久化；拖动行 ⠿ 调整顺序） ----------
const LIST_PREF_KEY = "o2a.panel.listView";
const useListView = ref(localStorage.getItem(LIST_PREF_KEY) === "1");
function toggleListView() {
  useListView.value = !useListView.value;
  localStorage.setItem(LIST_PREF_KEY, useListView.value ? "1" : "0");
}
// ---------- 更多菜单（导入导出 / 日志 / 帮助） ----------
const moreWrap = ref<HTMLElement | null>(null);
const moreOpen = ref(false);
const helpOpen = ref(false);
const ioOpen = ref(false);
const ioMode = ref<"export" | "import">("export");
const logOpen = ref(false);

function closeMore() {
  moreOpen.value = false;
}

function toggleMore() {
  moreOpen.value = !moreOpen.value;
}

function openIO(mode: "export" | "import") {
  closeMore();
  ioMode.value = mode;
  ioOpen.value = true;
}

function openHelp() {
  closeMore();
  helpOpen.value = true;
}

function openLogs() {
  closeMore();
  logOpen.value = true;
}

// 点外面 / Esc 关闭菜单：菜单不是模态层，点到面板别处就该收起
function onDocPointerDown(e: PointerEvent) {
  if (!moreOpen.value) return;
  if (!moreWrap.value) return;
  if (!moreWrap.value.contains(e.target as Node)) closeMore();
}

const listRows = computed<ServiceRow[]>(() => [
  // 聚合（统一入口）作为构造出来的服务排在最前：与真实服务同一行格式、同一端口列
  ...(entryCfg.value.enabled
    ? [{
        id: ENTRY_KEY,
        comment: entryDisplayName.value,
        accountLabel: entryAccounts.value.join(" · ") || "全部账号",
        api: "entry",
        model: entryNameCount.value + " 个对外名",
        port: entryPortLive.value,
        host: "127.0.0.1",
        running: entryRunning.value,
        busy: entryBusy.value,
        pinned: true,
      } as ServiceRow]
    : []),
  ...(cfg.services || []).map((s: any) => {
    const st = (status.services || []).find((x: any) => x.id === s.id);
    const acc = accountById(s.account);
    return {
      id: s.id || s.comment,
      comment: s.comment || "",
      accountLabel: acc ? acc.name || acc.id : "未绑定账号",
      api: s.api || "auto",
      model: s.model || "",
      port: s.listen_address ?? "?",
      host: String(s.listen_host || "127.0.0.1"),
      running: !!runningMap.value[s.id || s.comment],
      busy: !!busyMap.value[s.id || s.comment],
      ...(st ? {} : {}),
    };
  }),
]);
const ENTRY_KEY = "__entry__";
function isEntryRow(id: string) {
  return id === ENTRY_KEY;
}

// ---------- 批量操作 ----------
// 列表多选后的启动 / 停止 / 删除。逐个执行而不是并发：引擎侧每个服务都要走一次
// 端口探测 + 站点启动，打并发只会互相抢端口，进度也不可控。
const batchBusy = ref(false);
async function batchRun(ids: string[], start: boolean) {
  if (batchBusy.value || !ids.length) return;
  batchBusy.value = true;
  let ok = 0;
  const fails: string[] = [];
  try {
    for (const id of ids) {
      if (isEntryRow(id)) continue;
      const svc = (cfg.services || []).find((x: any) => (x.id || x.comment) === id);
      const st = (status.services || []).find(
        (x: any) =>
          (x.id && x.id === id) ||
          (x.name && svc && x.name === svc.comment) ||
          (svc && x.port && String(x.port) === String(svc.listen_address))
      );
      const key = st?.id || st?.name || id;
      if (!st) {
        fails.push(svc?.comment || id);
        continue;
      }
      try {
        if (start) await api.startService(key);
        else await api.stopService(key);
        ok++;
      } catch {
        fails.push(svc?.comment || id);
      }
    }
    await loadStatus();
    const label = start ? "启动" : "停止";
    if (fails.length) {
      showToast(`已${label} ${ok} 个，${fails.length} 个失败：${fails.join("、")}`, "error");
    } else {
      showToast(`已${label} ${ok} 个服务`, "success");
    }
  } finally {
    batchBusy.value = false;
  }
}

function batchRemove(ids: string[]) {
  const list = ids.filter((id) => !isEntryRow(id));
  if (!list.length) return;
  const names = list
    .map((id) => (cfg.services || []).find((x: any) => (x.id || x.comment) === id)?.comment || id)
    .join("、");
  askConfirm(
    "批量删除服务",
    `确定删除 ${list.length} 个服务？
${names}
保存配置后生效。`,
    () => {
      const removed = (cfg.services || []).filter((x: any) => list.includes(x.id || x.comment));
      cfg.services = (cfg.services || []).filter((x: any) => !list.includes(x.id || x.comment));
      if (removed.some((s: any) => s === selectedSvc.value)) {
        selectedSvc.value = null;
        selected.value = ALL;
      }
      showToast(`已删除 ${removed.length} 个服务，点击保存生效`, "success", {
        label: "撤销",
        fn: () => {
          cfg.services = [...removed, ...(cfg.services || [])];
          showToast(`已恢复 ${removed.length} 个服务`, "success");
        },
      });
    },
    "删除"
  );
}

function openServiceFromList(id: string) {
  if (isEntryRow(id)) {
    // 聚合：选中后进「配置」页（其配置已并入配置页签）
    selectedSvc.value = null;
    selected.value = ENTRY_KEY;
    page.value = "config";
    return;
  }
  const s = (cfg.services || []).find((x: any) => (x.id || x.comment) === id);
  if (s) {
    selectService(s);
    page.value = "config";
  }
}
// ----------  拖动排序：按列表新顺序重排 cfg.services ----------
// 拖动过程中仅内存态重排（对象引用不变，选中态不受影响）；松手后 onReorderEnd
// 直接复用 saveConfig 完整管线落盘（草稿提交 → 校验 → 写入 → 热加载 → 快照复位），
// 顺序属于配置本体，无需再到配置页手动保存。
function reorderServices(ids: string[]) {
  const byKey = new Map<string, any>(
    (cfg.services || []).map((s: any) => [s.id || s.comment, s])
  );
  const next: any[] = [];
  for (const k of ids) {
    const s = byKey.get(k);
    if (s) {
      next.push(s);
      byKey.delete(k);
    }
  }
  // 兜底：不在列表 id 集合里的服务保持原相对顺序追加
  for (const s of cfg.services || []) {
    if (byKey.has(s.id || s.comment)) next.push(s);
  }
  cfg.services = next;
}
function onReorderEnd() {
  void saveConfig();
}

// ---------- comment 改名 draft 提交 ----------
// 改名输入绑本地 draft，@change / 失焦 / 保存时才写回；
// 校验失败 → 输入框下方红字，不写回、不 toast（回绑问题已由 id 身份物理消除）
// 「保存并重启」：引擎启动时一次性读取配置。与「保存」是两个独立动作——
// 保存只管落盘 + 热加载；保存并重启 = 保存后把该服务重启一遍，适用于必须重启才生效的字段。
// 服务没在跑时它就是「保存并启动」：语义一致（让新配置生效），不会把自己锁死。
async function saveAndRestart() {
  const s = activeSvc.value;
  if (!s || restarting.value) return;
  restarting.value = true;
  try {
    const ok = await saveConfig();
    if (!ok) return;
    const key = s.id || s.comment;
    const wasRunning = !!runningMap.value[key];
    await api.stopService(key);
    await api.startService(key);
    await loadStatus();
    showToast(
      wasRunning
        ? `「${s.comment}」已保存并重启，新配置已生效`
        : `「${s.comment}」已保存并启动`,
      "success"
    );
  } catch (e) {
    toastError("重启失败", e);
  } finally {
    restarting.value = false;
  }
}

// 聚合（统一入口）走同一套「保存并重启」语义：入口是桌面端托管的独立进程，
// 端口 / 凭证 / 参与账号 / 白名单都只在它启动时读一次，所以要停→启一遍才全部生效。
async function saveAndRestartEntry() {
  if (restarting.value) return;
  restarting.value = true;
  try {
    const ok = await saveConfig();
    if (!ok) return;
    const wasRunning = entryRunning.value;
    const nowEnabled = !!entryCfg.value.enabled;
    if (wasRunning) await api.stopEntry();
    if (nowEnabled) await api.startEntry();
    await loadStatus();
    showToast(
      nowEnabled
        ? wasRunning
          ? "聚合已保存并重启，新配置已生效"
          : "聚合已保存并启动监听"
        : "聚合已保存：已关闭启用，入口进程不再监听",
      "success"
    );
  } catch (e) {
    toastError("聚合重启失败", e);
  } finally {
    restarting.value = false;
  }
}

/** 只重启当前服务（不改配置）：运行中被锁住的字段想改，先点这里。 */
async function restartActive() {
  const s = activeSvc.value;
  if (!s || restarting.value) return;
  const key = s.id || s.comment;
  restarting.value = true;
  try {
    await api.stopService(key);
    await api.startService(key);
    await loadStatus();
    showToast(`「${s.comment}」已重启`, "success");
  } catch (e) {
    toastError("重启失败", e);
  } finally {
    restarting.value = false;
  }
}

/** 停止当前服务（解锁该服务的字段级编辑）。 */
async function stopActive() {
  const s = activeSvc.value;
  if (!s) return;
  try {
    await api.stopService(s.id || s.comment);
    await loadStatus();
    showToast(`已停止「${s.comment}」，现在可以编辑`, "info");
  } catch (e) {
    toastError("停止失败", e);
  }
}

/** 丢弃未保存改动：必须回滚数据本体（只重置脏基线会让改动下次保存又落盘）。 */
function discardChanges(scopeLabel = "未保存的改动") {
  if (!rollbackCfg()) {
    showToast("回滚失败：配置快照不可用", "error");
    return;
  }
  commitComment();
  snapCfg();
  restartOnlySnapshot = restartOnlySignature();
  saveErrors.value = [];
  showToast(`已回滚${scopeLabel}，配置已还原到上次保存的内容`, "info");
}

function goAccounts() {
  page.value = "accounts";
}

// 服务入口提示：api 显式声明优先，回退 client / 自动识别

const runningList = computed(() =>
  serviceList.value.filter((s: any) => runningMap.value[s.id || s.comment])
);
// ---------- 服务身份 id（id 化；生成/补齐移至 stores/config.ts） ----------

async function loadConfig(expectedRevision?: string) {
  try {
    const prev = selectedSvc.value;
    const prevEntry = selected.value === "__entry__"; // 聚合选中：重载后保持，不走服务重新关联
    const prevId = prev?.id || null;
    const prevName = prev?.comment || (prevEntry || selected.value === ALL ? null : selected.value);
    const prevPort = prev?.listen_address;
    const { _o2aRevision, ...c } = await api.getConfig();
    if (typeof _o2aRevision !== "string") throw new Error("[CONFIG_IO]");
    if (expectedRevision !== undefined && expectedRevision !== _o2aRevision) {
      throw new Error("[CONFIG_CONFLICT]");
    }
    revision.value = _o2aRevision;
    invalidateQuota();
    Object.keys(cfg).forEach((k) => delete (cfg as any)[k]);
    Object.assign(cfg, c || {});
    migrateAccounts(cfg);
    ensureSvcIds(cfg);
    ensureEntryCfg(cfg);
    // 聚合若已写成 services[] 里的一条服务，先把它的字段同步进 entry 块：
    // 配置页显示的就是实际生效的值，之后的编辑在保存时再同步回那条服务。
    syncEntryFromExplicitService();
    // 配置页的可编辑块（retry / proxy）在视图里是 v-model 绑定到 cfg 上的：
    // 若缺省就现补，视图一打开就会写脏 cfg（打开配置页 = 立刻「有未保存改动」）。
    // 所以在加载时就把默认形态补齐，快照里就带着它们。
    ensureUiBlocks(cfg);
    // 配置重载后重新关联选中服务：优先按 id（稳定身份，改名不丢选中），
    // 其次按名称 / 端口（兼容）；找不到则回到“全部”，不静默跳到第一个服务。
    // 聚合选中不受影响（prevEntry 时 prevId/prevName 均为 null，走最后分支）。
    if (prevEntry) {
      selectedSvc.value = null;
      selected.value = "__entry__";
    } else if (prevId || prevName) {
      const svcs: any[] = cfg.services || [];
      const next =
        (prevId ? svcs.find((s: any) => s.id === prevId) : null) ||
        (prevName ? svcs.find((s: any) => s.comment === prevName) : null) ||
        (prevPort
          ? svcs.find((s: any) => String(s.listen_address) === String(prevPort))
          : null) ||
        null;
      if (next) {
        selectedSvc.value = next;
        selected.value = String(next.id || next.comment || selected.value);
      } else {
        selectedSvc.value = null;
        selected.value = ALL;
      }
    } else {
      selectedSvc.value = null;
    }
  } catch (e) {
    configFailure(e, "read");
    if (expectedRevision !== undefined) configLoadError.value = "已保存，重新读取未完成。" + configLoadError.value;
    return false;
  }
  configLoadError.value = configSaveError.value = "";
  canRestore.value = false;
  snapCfg();
  restartOnlySnapshot = restartOnlySignature();
  return true;
}

function requestRecovery(restore: boolean) {
  async function run() {
    if (recovering.value || saving.value) return;
    recovering.value = true;
    try {
      if (restore) await api.restoreConfigBackup();
      if (await loadConfig()) {
        await loadStatus();
        showToast(restore ? "已从备份恢复配置和凭据" : "已重新读取配置和凭据", "success");
      }
    } catch (e) {
      configFailure(e, "restore");
    } finally {
      recovering.value = false;
    }
  }
  if (restore || (!unavailable.value && dirty.value)) {
    askConfirm(restore ? "恢复配置和凭据？" : "重新读取磁盘版本？",
      (restore ? "将使用同一版本的备份替换磁盘上的配置与凭据。" : "") +
      "重新读取后，未保存的修改将丢失。", run, restore ? "恢复备份" : "重新读取");
  } else void run();
}

// 配置位置应用/恢复后（ServicesView）重新加载配置与状态
async function toggleSvc(id: string) {
  if (isEntryRow(id)) {
    await toggleEntryRun();
    return;
  }
  const svc = (cfg.services || []).find((s: any) => (s.id || s.comment) === id);
  if (!svc) {
    showToast("服务不存在或尚未添加", "error");
    return;
  }
  // 状态还没拉回来时先刷新一次，避免“服务尚未保存”误报
  if (!(status.services || []).length) {
    await loadStatus();
  }
  // 兼容 id/name/port 三种身份：有些旧配置里服务没有 id，后端状态会按 name 返回
  const st = (status.services || []).find(
    (s: any) =>
      (s.id && s.id === id) ||
      (s.name && s.name === svc.comment) ||
      (s.port && String(s.port) === String(svc.listen_address))
  );
  const key = st?.id || st?.name || (st?.port != null ? String(st.port) : id);
  if (!st || !key || !(key in runningMap.value)) {
    showToast("该服务尚未保存，请先保存配置", "error");
    return;
  }
  const label = svc.comment || key;
  try {
    await api.toggleService(key);
    await loadStatus();
    offError.value = "";
    showToast(label + (runningMap.value[key] ? " 已启动" : " 已停止"), "success");
  } catch (e) {
    toastError("操作失败", e);
    offError.value = errText(e);
  }
}

async function onLocationReload() {
  await loadConfig();
  await loadStatus();
}

// 引擎/桌面端读取 config.json 后可能会补齐/修正服务 id（例如 engine _ensure_service_ids
// 把缺失 id 写入磁盘）。面板内存里的 cfg 不会自动感知，导致 stats/启停仍用旧 id。
// 这里用 status（来自磁盘 config）把同 comment/端口的服务 id 回写到 cfg，自动愈合。
function syncServiceIdsFromStatus() {
  // 记录同步前是否干净：自动回写 id 是后台自愈，不应让“未保存”误报；
  // 但若用户已有未保存改动，则不能覆盖快照把用户的修改误标为已保存。
  const wasClean = !dirty.value;
  const statusServices: any[] = (status as any).services || [];
  let healed = false;
  for (const ss of statusServices) {
    // 聚合那条伪服务行的 `id` 是前端选择键（ENTRY_KEY），真实服务 id 在 `serviceId`；
    // 普通服务行的 `id` 才是磁盘上的服务 id。这里若照抄 `ss.id`，聚合的取数 id 会被
    // 写成 `__entry__`，统计按一个不存在的 service_id 查 → 聚合视图永远是 0 请求。
    const sid = String((ss?.kind === "entry" ? ss?.serviceId : ss?.id) || "").trim();
    if (!sid || isReservedServiceKey(sid)) continue;
    const svc = (cfg.services || []).find(
      (s: any) =>
        (ss.name && ss.name === s.comment) ||
        (ss.port && String(ss.port) === String(s.listen_address))
    );
    if (svc && svc.id !== sid) {
      svc.id = sid;
      healed = true;
    }
  }
  if (healed && wasClean) {
    snapCfg(); // 自愈 id 视为配置已同步，不进入脏状态
  }
  if (healed && selected.value !== ALL) {
    const cur = selectedSvc.value;
    const next = (cfg.services || []).find((s: any) => s.comment === cur?.comment);
    if (next) selected.value = String(next.id || next.comment);
  }
}

type FailedProxy = { id: string; label: string; reason: string; entry: boolean };
const proxyFailures = ref<FailedProxy[]>([]);
const failedProxy = computed(() => proxyFailures.value[0]);
const retryingProxy = ref(false);
const statusReady = ref(false);
const statusFailed = ref(false);
let statusRequest = 0, settledStatus = 0;
function dismissProxy(id: string) {
  proxyFailures.value = proxyFailures.value.filter(row => row.id !== id);
}
function reportProxy(id: string, reason: string) {
  const entry = isEntryRow(id) || id === entryServiceIdOf(cfg.services, entryCfg.value);
  const label = entry ? "聚合入口" : serviceList.value.find(s => s.id === id)?.comment || "代理";
  dismissProxy(id);
  proxyFailures.value.push({ id, label, entry, reason });
  void loadStatus();
}
async function retryProxy() {
  const failure = failedProxy.value;
  if (!failure || retryingProxy.value) return;
  if (dirty.value) {
    showToast("请先保存或丢弃修改，再重新启动代理", "error");
    return;
  }
  retryingProxy.value = true;
  try {
    if (failure.entry) await api.startEntry();
    else await api.startService(failure.id);
    proxyFailures.value = proxyFailures.value.filter(row => row !== failure);
    showToast("已请求启动，正在检查状态", "info");
    await loadStatus();
  } catch {
    showToast("启动失败，请检查端口冲突和账号配置", "error");
  } finally {
    retryingProxy.value = false;
  }
}
async function loadStatus() {
  const request = ++statusRequest;
  try {
    const s = await api.getStatus();
    if (request < settledStatus) return;
    settledStatus = request;
    statusFailed.value = false;
    statusReady.value = true;
    Object.keys(status).forEach((k) => delete (status as any)[k]);
    Object.assign(status, s);
    syncServiceIdsFromStatus();
    if (proxyFailures.value.length) {
      proxyFailures.value = proxyFailures.value.filter(row => !(row.entry ? entryRunning.value : runningMap.value[row.id]));
    }
  } catch {
    if (request < settledStatus) return;
    settledStatus = request;
    statusFailed.value = true;
    statusReady.value = false;
  }
}


// 悬浮窗开关：切换当前选中服务（或全部）的悬浮窗，失败时给出提示
async function onToggleFloat() {
  try {
    await api.toggleFloatFor(floatService.value);
  } catch (e) {
    toastError("悬浮窗切换失败", e);
  }
}

function addService() {
  if (!cfg.accounts?.length) {
    goAccounts();
    showToast("请先新建并保存上游账号，再添加服务", "info");
    return;
  }
  cfg.services = cfg.services || [];
  const used = new Set(
    (cfg.services || [])
      .map((s: any) => Number(s.listen_address))
      .filter((n: any) => Number.isFinite(n))
  );
  let port = 11011;
  while (used.has(port)) port++;
  // 默认模型留空 + 表单必填高亮（原硬编码 qwen-plus 对非 qwen 账号是错的）；
  // 名字用「新服务-N」；id 即刻生成（稳定身份，未保存也不会与其他服务混淆）
  const svc = {
    id: newSvcId(),
    comment: "新服务-" + (cfg.services.length + 1),
    account: (cfg.accounts || [])[0]?.id || "",
    client: "auto",
    model: "",
    override_model: true,
    listen_address: port,
    context_1m: false,
    // max_tokens 不再预填 4096：留空 = 不注入，交上游用它自己的缺省输出预算。
    // 预填小数值会把上游默认预算压小，长回答会被上游按 length 收尾（截断）。
    max_tokens: "",
  };
  cfg.services.push(svc);
  selectedSvc.value = svc;
  selected.value = svc.id;
  page.value = "config";
  showToast("已添加服务，绑定账号并选择模型后保存", "success");
}

function removeSvc(target?: any) {
  const s = target || activeSvc.value;
  if (!s) return;
  const name = s.comment;
  const running = !!runningMap.value[s.id || s.comment];
  askConfirm(
    "删除服务",
    running
      ? `服务「${name}」正在运行，删除将先停止它并从配置中移除。\n保存配置后生效。`
      : `确定删除服务「${name}」？\n保存配置后生效。`,
    () => {
      const idx = (cfg.services || []).indexOf(s);
      if (running) api.stopService(s.id || s.comment).catch(() => {});
      cfg.services = cfg.services.filter((x: any) => x.id !== s.id);
      selectedSvc.value = null;
      selected.value = ALL;
      //  撤销：仅内存态回滚（未保存不落盘）
      showToast(`已删除服务「${name}」，点击保存生效`, "success", {
        label: "撤销",
        fn: () => {
          if (idx >= 0) (cfg.services || []).splice(idx, 0, s);
          else (cfg.services || []).push(s);
          selectedSvc.value = s;
          selected.value = s.id || s.comment;
          showToast(`已恢复「${name}」`, "success");
        },
      });
    },
    "删除"
  );
}

/**
 * 配置校验：返回**全部**问题而不是第一条。
 *
 * 只报第一条的体验很糟——用户改完一处保存，又冒出下一处。这里逐条收集，
 * 保存时一次性列在配置页顶部，改完一起消失。
 */
function validateConfigList(): string[] {
  const errs: string[] = [];
  const svcs = cfg.services || [];
  const seen = new Set<string>();
  const hostPort = new Map<string, string>(); // host:port → 首个占用服务名（端口冲突检测）
  for (const s of svcs) {
    // 入口服务（kind=entry）不走普通服务的账号/主模型校验：它没有绑定账号，
    // 主模型与白名单由下面的聚合校验负责。
    if (isEntryService(s)) continue;
    const comment = String(s.comment || "").trim();
    if (!comment) {
      errs.push("服务备注 comment 不能为空");
      continue; // 没有名字，后面的逐条报错全都会变成「服务  的」，没有可读性
    }
    if (seen.has(comment)) errs.push(`服务备注重复：${comment}`);
    seen.add(comment);
    if (!accountById(s.account)) errs.push(`服务「${comment}」未绑定有效账号`);
    if (!String(s.model || "").trim()) errs.push(`服务「${comment}」未配置主模型 model（必填）`);
    const port = Number(s.listen_address);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      errs.push(`服务「${comment}」的监听端口无效（需为 1-65535 整数）`);
    }
    const host = String(s.listen_host || "127.0.0.1").trim() || "127.0.0.1";
    const key = `${host}:${port}`;
    const firstOwner = hostPort.get(key);
    if (firstOwner) {
      errs.push(
        `端口冲突：服务「${firstOwner}」与「${comment}」同时监听 ${key}（第二个绑定时会启动失败），请修改其一的端口`
      );
    }
    hostPort.set(key, comment);
    // 形状与端点的匹配：OpenAI 形状的客户端（client=openai）必须有 OpenAI 端点。
    // 只有 Anthropic 端点的账号在运行时会明确 400（"账号没有 OpenAI 端点"），
    // 这里提前拦住，避免保存完才发现所有请求都失败。
    // 注意 client=anthropic 不需要这条：账号只有 Anthropic 端点时走原生 Direct 透传，是支持的。
    const cli = String(s.client || "auto").trim();
    const accOfSvc = accountById(s.account);
    const mediaApi = String(s.api || "").trim();
    const hasOpenai = !!String(accOfSvc?.openai_url || "").trim();
    const mediaMissing =
      mediaApi === "openai-images"
        ? !String(accOfSvc?.image_url || "").trim() && !hasOpenai
        : mediaApi === "openai-videos"
          ? !String(accOfSvc?.video_url || "").trim() && !hasOpenai
          : mediaApi === "openai-audio"
            ? !String(accOfSvc?.speech_url || "").trim() &&
              !String(accOfSvc?.transcription_url || "").trim() &&
              !hasOpenai
            : false;
    const isMediaApi =
      mediaApi === "openai-images" || mediaApi === "openai-videos" || mediaApi === "openai-audio";
    if (mediaMissing) {
      errs.push(
        `服务「${comment}」选了媒体入口协议 api=${mediaApi}，但账号「${accOfSvc?.name || s.account}」没有对应端点：` +
          "请填写 image_url / video_url / speech_url / transcription_url，或填写 openai_url 以推导默认端点"
      );
    } else if (!isMediaApi && cli === "openai" && !hasOpenai) {
      errs.push(
        `服务「${comment}」选了 OpenAI 形状客户端，但账号「${accOfSvc?.name || s.account}」没有 OpenAI 端点：` +
          "引擎会在运行时报 400 无法接入。请给账号补 openai_url，或把客户端形状改为 auto / anthropic"
      );
    }
    if (s.max_tokens !== undefined && s.max_tokens !== null && s.max_tokens !== "") {
      const mt = Number(s.max_tokens);
      if (!Number.isInteger(mt) || mt < 1) errs.push(`服务「${comment}」的 max_tokens 无效`);
    }
  }
  const endpointNames = {
    openai_url: "OpenAI", anthropic_url: "Anthropic", image_url: "图片",
    video_url: "视频", speech_url: "语音合成", transcription_url: "语音识别",
  };
  for (const a of cfg.accounts || []) {
    for (const [field, label] of Object.entries(endpointNames)) {
      const url = String(a[field] || "").trim();
      if (url && !isEndpointValid(url)) errs.push(`账号「${a.name || a.id}」的 ${label} 端点需为完整 HTTP 或 HTTPS 地址，不能内嵌用户名或密码`);
    }
    if (!String(a.name || "").trim()) errs.push("账号名称不能为空");
    if (
      !String(a.openai_url || "").trim() &&
      !String(a.anthropic_url || "").trim() &&
      !String(a.image_url || "").trim() &&
      !String(a.video_url || "").trim() &&
      !String(a.speech_url || "").trim() &&
      !String(a.transcription_url || "").trim()
    ) {
      errs.push(
        `账号「${a.name || a.id}」未配置任何端点（OpenAI / Anthropic / 图片 / 视频 / 语音至少填一个）`
      );
    }
  }
  // 聚合（统一入口）按服务形状校验：它与普通服务共用端口、账号与名字空间
  const entry = entryAsService();
  if (entry) {
    // 与统计页/标签栏同口径（entryDisplayNameOf 已做空值回退）
    const comment = String(entry.comment).trim() || DEFAULT_ENTRY_NAME;
    if (seen.has(comment)) {
      errs.push(`聚合的显示名「${comment}」与服务备注重名：聚合也占一个名字空间，请改名其一`);
    }
    const port = Number(entry.listen_address);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      errs.push("聚合的监听端口无效（需为 1-65535 整数）");
    }
    const host = String(entry.listen_host || "127.0.0.1").trim() || "127.0.0.1";
    const key = `${host}:${port}`;
    if (entry.enabled) {
      const owner = hostPort.get(key);
      if (owner) {
        errs.push(`端口冲突：聚合与服务「${owner}」同时监听 ${key}（聚合启动时会失败），请修改其一的端口`);
      }
      hostPort.set(key, comment);
    }
    const members: any[] = Array.isArray(entry.members) ? entry.members : [];
    for (const m of members) {
      const k = String(m || "").trim();
      if (!k) continue;
      if (!findAccountByRef(k)) {
        errs.push(`聚合的参与账号「${k}」不存在，请在聚合配置中重新选择参与账号`);
      }
    }
    const models: any[] = Array.isArray(entry.models) ? entry.models : [];
    if (models.some((m: any) => !String(m ?? "").trim())) {
      errs.push("聚合的模型白名单里有空条目，请删除后再保存");
    }
    const providers = entry.providers && typeof entry.providers === "object" ? entry.providers : {};
    for (const [name, target] of Object.entries(providers)) {
      if (!String(name || "").trim()) errs.push("聚合的重名指定里有空模型名，请删除后再保存");
      const t = String(target ?? "").trim();
      if (!t || !findAccountByRef(entryProviderOf(name))) {
        errs.push(`聚合的重名指定「${name}」的提供方「${t || "（空）"}」不是已配置的账号（写账号 id 或显示名）`);
      }
    }
  }
  return errs;
}

/** 聚合当前生效的"服务形状"（services[] 里显式声明的入口优先，否则由 entry 块派生）。 */
function entryAsService(): any | null {
  const explicit = findEntryService(cfg.services as any[]);
  const e: any = cfg.entry;
  if (!explicit && !e) return null;
  return {
    id: entryServiceIdOf(cfg.services as any[], e),
    kind: "entry",
    // 显示名与统计页/标签栏同口径（入口服务 comment 优先）：
    // 以前这里镜像 comment 优先，校验文案与界面显示会对同一个聚合给出两个名字。
    comment: entryDisplayNameOf(cfg.services as any[], e),
    listen_address: Number(e?.port) || Number(explicit?.listen_address) || DEFAULT_ENTRY_PORT,
    listen_host: "127.0.0.1",
    members: Array.isArray(e?.accounts) ? e.accounts : [],
    models: Array.isArray(e?.models) ? e.models : [],
    providers: e?.providers && typeof e.providers === "object" ? e.providers : {},
    enabled: !!e?.enabled,
  };
}

// 旧配置（services 内嵌 url/key，无 accounts）自动迁移为新结构
function migrateAccounts(c: any) {
  const modeToClient: Record<string, string> = {
    claude: "anthropic",
    codex: "openai",
    direct: "anthropic",
  };
  c.accounts = c.accounts || [];
  c.services = c.services || [];
  const hasLegacy = (c.services as any[]).some(
    (s: any) => s.openai_base_url || s.openai_api_key
  );
  if (!c.accounts.length && hasLegacy) {
    // 生成 acc-N 前先查重，避免与存量账号 id 冲突导致 Key 错挂
    const usedIds = new Set(
      (c.accounts as any[]).map((a: any) => String(a.id || "")).filter(Boolean)
    );
    const nextAccId = () => {
      let i = 1;
      while (usedIds.has("acc-" + i)) i++;
      const id = "acc-" + i;
      usedIds.add(id);
      return id;
    };
    const generated = (c.services as any[]).map((s: any, i: number) => ({
      id: nextAccId(),
      name: s.comment || "账号" + (i + 1),
      api_key: s.openai_api_key || "",
      openai_url: s.openai_base_url || "",
      anthropic_url: s.anthropic_base_url || "",
    }));
    c.accounts = generated;
    (c.services as any[]).forEach((s: any, i: number) => {
      s.account = generated[i]?.id || "";
      s.client = modeToClient[s.mode || "claude"] || "auto";
      delete s.openai_base_url;
      delete s.openai_api_key;
      delete s.anthropic_base_url;
    });
  }
  (c.services as any[]).forEach((s: any) => {
    if (!s.client) s.client = modeToClient[s.mode || "claude"] || "auto";
  });
}

/** 入口若已写成 services[] 里的一条服务，载入时把它的字段同步进 entry 块（配置页据此显示）。 */
function syncEntryFromExplicitService() {
  const explicit = findEntryService(cfg.services as any[]);
  if (!explicit) return;
  const e: any = cfg.entry || (cfg.entry = {});
  // 原地同步（保持 v-model 绑定的同一个对象）；映射表在 stores/entryShape.ts，含显示名 comment
  applyServiceToMirror(explicit, e);
}

/** 入口若已写成 services[] 里的一条服务，保存时把配置页改过的字段同步过去（id 保留）。 */
function syncExplicitEntryService() {
  const explicit = findEntryService(cfg.services as any[]);
  if (!explicit) return;
  applyMirrorToService(cfg.entry || {}, explicit);
}

function normalizeConfig() {
  syncExplicitEntryService();
  (cfg.services || []).forEach((s: any) => {
    s.comment = String(s.comment || "").trim();
    s.listen_address = Number(s.listen_address);
    s.listen_host = String(s.listen_host || "").trim();
    if (!s.listen_host) delete s.listen_host;
    if (s.max_tokens === "" || s.max_tokens === undefined || s.max_tokens === null) {
      delete s.max_tokens;
    } else {
      s.max_tokens = Number(s.max_tokens);
    }
    s.context_1m = !!s.context_1m;
    if (!s.api) delete s.api;
    const apiNow = String(s.api || "").trim();
    if (!s.upstream_api || s.upstream_api === "openai-completions") {
      if (apiNow === "openai-images") s.upstream_api = "openai-images";
      else if (apiNow === "openai-videos") s.upstream_api = "openai-videos";
      else if (apiNow === "openai-audio") s.upstream_api = "openai-audio";
    }
    if (!s.upstream_api || s.upstream_api === "openai-completions") delete s.upstream_api;
    if (!s.thinking_mode || s.thinking_mode === "auto") delete s.thinking_mode;
    //  白名单 / 别名 / 策略归一化（空值删除字段，与 normalizeConfig 风格一致）
    if (Array.isArray(s.models)) {
      s.models = s.models.map((m: any) => String(m).trim()).filter(Boolean);
      if (!s.models.length) delete s.models;
    }
    if (s.models_map && typeof s.models_map === "object") {
      const map: Record<string, string> = {};
      for (const [k, v] of Object.entries(s.models_map)) {
        if (String(k).trim() && String(v).trim()) map[String(k).trim()] = String(v).trim();
      }
      if (Object.keys(map).length) s.models_map = map;
      else delete s.models_map;
    }
    if (!s.model_policy || s.model_policy === "clamp") delete s.model_policy;
    s.auth_token = String(s.auth_token || "").trim();
    if (!s.auth_token) delete s.auth_token;
    delete s.openai_base_url;
    delete s.openai_api_key;
    delete s.anthropic_base_url;
  });
  (cfg.accounts || []).forEach((a: any) => {
    a.name = String(a.name || "").trim();
    a.api_key = String(a.api_key || "");
    a.openai_url = String(a.openai_url || "").trim();
    a.anthropic_url = String(a.anthropic_url || "").trim();
    a.image_url = String(a.image_url || "").trim();
    a.video_url = String(a.video_url || "").trim();
    a.speech_url = String(a.speech_url || "").trim();
    a.transcription_url = String(a.transcription_url || "").trim();
    // 账号级转发默认值（max_tokens / context_1m / thinking_mode / pricing）：
    // 留空 / 未勾选 / 非法一律不落配置，避免把「未声明」写成显式默认值。
    // quota_source / quota / api 等其它账号字段不在这里动。
    normalizeAccountDefaults(a);
  });
  if (cfg.cache_stats_enabled !== undefined) cfg.cache_stats_enabled = !!cfg.cache_stats_enabled;
  if (cfg.cache_stats_retention_days !== undefined) {
    const d = Number(cfg.cache_stats_retention_days);
    cfg.cache_stats_retention_days = Number.isInteger(d) && d >= 1 ? d : 30;
  }
  // retry 块：关闭时删除整块（引擎缺省即关，保持配置干净）；开启时强转数值
  if (cfg.retry !== undefined) {
    const r = cfg.retry && typeof cfg.retry === "object" && !Array.isArray(cfg.retry) ? cfg.retry : {};
    const normInt = (v: any, d: number, min: number) => {
      const n = Number(v);
      return Number.isInteger(n) && n >= min ? n : d;
    };
    cfg.retry = {
      enabled: !!r.enabled,
      max_attempts: normInt(r.max_attempts, 5, 0),
      base_ms: normInt(r.base_ms, 1000, 1),
      max_ms: normInt(r.max_ms, 30000, 1),
    };
    if (!cfg.retry.enabled) delete cfg.retry;
  }
  // proxy 块：url 是用户输入，不该因为临时关闭被清掉 —— 只有「关闭 + 无 url + 无 no_proxy」
  // 才整块删除（引擎缺省即直连），否则保留定形后的三字段。
  if (cfg.proxy !== undefined) {
    const p = cfg.proxy && typeof cfg.proxy === "object" && !Array.isArray(cfg.proxy) ? cfg.proxy : {};
    const list = Array.isArray(p.no_proxy) ? p.no_proxy : [];
    const no_proxy = [...new Set(list.map((x: any) => String(x || "").trim()).filter(Boolean))];
    const url = String(p.url || "").trim();
    const enabled = !!p.enabled;
    if (!enabled && !url && !no_proxy.length) delete cfg.proxy;
    else cfg.proxy = { enabled, url, no_proxy };
  }
}

function computeRemovedServices(oldList: any[], newList: any[]): string[] {
  // id 化：删除判定按 id 差集 —— 改名（id 不变）不再被误判为删除；
  // 旧状态列表无 id（旧版本）时回退按 comment，改名按端口启发式兜底。
  // 聚合行是运行态伪行（isEntry）：status.services 里有，而 cfg.services 里可能也有一条
  // kind=entry 的真服务；必须按 isEntry 排除，否则每次保存都会把它当成"被删除的服务"停掉。
  const newIds = new Set(newList.map((x: any) => x.id).filter(Boolean));
  const newNames = new Set(newList.map((x: any) => x.comment));
  return oldList
    .filter((x: any) => {
      if (x.isEntry) return false;
      if (x.id && newIds.has(x.id)) return false;
      if (!x.id && newNames.has(x.name)) return false;
      // 无 id 的旧状态：旧名消失但端口被新服务占用视为改名，不停止进程
      if (!x.id) {
        const renamed = newList.some(
          (s: any) => s.comment !== x.name && String(s.listen_address) === String(x.port)
        );
        if (renamed) return false;
      }
      return true;
    })
    .map((x: any) => x.id || x.name);
}

//  端口占用预检：未运行服务的端口被占（外部进程）时保存前提醒
async function precheckPorts(): Promise<string[]> {
  const busy: string[] = [];
  for (const s of cfg.services || []) {
    const port = Number(s.listen_address);
    if (!Number.isInteger(port) || port < 1 || port > 65535) continue;
    const host = String(s.listen_host || "127.0.0.1").trim() || "127.0.0.1";
    if (runningMap.value[s.id || s.comment]) continue; // 自己管理的运行中服务跳过
    if (await api.isPortOpen(host, port).catch(() => false)) {
      busy.push(`${host}:${port}（服务「${s.comment}」）`);
    }
  }
  return busy;
}

// 只能靠重启生效的字段（与 ServicesView 的「需重启生效」标注同一份名单）：
// 全局/服务级 auth_token、上游重试 retry、上游出网代理 proxy、可见模型白名单 models。
// 热加载成功不代表这些字段生效了，提示必须说实话。
function restartOnlySignature(): string {
  const c: any = cfg;
  return JSON.stringify({
    auth_token: c?.auth_token ?? "",
    retry: c?.retry ?? {},
    proxy: c?.proxy ?? {},
    services: (c?.services || []).map((s: any) => [s.id, s.auth_token ?? "", s.models ?? []]),
  });
}
let restartOnlySnapshot = "";

/**
 * 保存配置。返回是否成功（「保存并重启」据此决定要不要继续重启）。
 *
 * 三个刻意的选择：
 * 1. 校验失败时把所有问题一次性列出来（saveErrors → 配置页顶部），不是只报第一条；
 * 2. saving 防重入：连点保存会并发写 config.json，第二次可能读到第一次的中间态；
 * 3. 热重载失败必须显式报 error —— 「配置已写入」不等于「已生效」，说半句真话最坑人。
 */
async function saveConfig(): Promise<boolean> {
  if (saving.value || recovering.value) return false;
  if (revision.value === undefined || configLoadError.value) {
    showToast("请先成功读取配置，再保存修改", "error");
    return false;
  }
  saving.value = true;
  try {
    return await saveConfigInner(revision.value);
  } finally {
    saving.value = false;
  }
}

async function saveConfigInner(expectedRevision: string): Promise<boolean> {
  // 保存前先提交 comment draft 与 models_map 草稿
  if (!commitComment() || !commitModelsMap()) {
    setSaveErrors([commentErr.value || "别名映射 models_map 格式有误，请检查后再保存"]);
    showToast("表单校验未通过，请修正后再保存", "error");
    return false;
  }
  const errList = validateConfigList();
  if (errList.length) {
    setSaveErrors(errList);
    if (page.value === "stats" || page.value === "agents") showToast(errList[0], "error");
    return false;
  }
  saveErrors.value = [];
  precheckPorts().then((busy) => {
    if (busy.length) {
      toastError("端口已被外部进程占用（启动会失败）", busy.join("、"));
    }
  });
  normalizeConfig();
  // 保存前先记下「重启才生效」的字段有没有变（loadConfig 之后就无法再比）
  const restartOnlyDirty = restartOnlySignature() !== restartOnlySnapshot;
  // 保存前记下聚合的运行/启用态：保存后据此判断是否"关掉即停"
  const entryWasRunning = entryRunning.value;
  const entryWasEnabled = !!entryCfg.value.enabled;
  try {
    const removed = computeRemovedServices(status.services || [], cfg.services || []);
    const savedRevision = await api.saveConfig(cfg, expectedRevision);
    if (!await loadConfig(savedRevision)) return false;
    await loadStatus();
    loadAccountStats();
    for (const n of removed) {
      await api.stopService(n).catch(() => {});
    }
    // 热加载：优先触发热重载（原地生效，无需重启）；失败则回退"重启生效"提示
    if (entryWasEnabled && entryWasRunning && !entryCfg.value.enabled) {
      // 配置里已关闭聚合：Rust 侧保存后会停掉进程，这里只做明确反馈
      showToast("聚合已关闭：入口进程已停止监听", "info");
    }
    // 协议形状提示：Responses 原生透传的服务只服务 Responses 形状客户端
    // （api 与 upstream_api 同时是 openai-responses 时没有 Chat/Anthropic 的转换路径，
    //  引擎对这两种入站返回 400）。拼进保存结果里，避免单独弹一条盖掉保存状态。
    const responsesOnly = (cfg.services || []).filter(
      (x: any) =>
        String(x.api || "").trim() === "openai-responses" &&
        String(x.upstream_api || "").trim() === "openai-responses"
    );
    const shapeHint = responsesOnly.length
      ? `；注意「${responsesOnly
          .map((x: any) => String(x.comment || x.id || ""))
          .filter(Boolean)
          .join("、")}」是 Responses 原生透传，仅 Codex 这类 Responses 客户端可接入（Chat / Anthropic 客户端会 400）`
      : "";
    if (anyRunning.value || entryRunning.value) {
      let reloadFailed = false;
      try {
        const res: any = await api.reloadEngine();
        const errs: string[] = res?.errors || [];
        if (res?.reloaded) {
          if (restartOnlyDirty) {
            showToast(
              "配置已写入并热加载；auth_token / 上游重试 / 可见模型的改动需重启对应服务后生效" + shapeHint,
              "info"
            );
          } else {
            showToast(`配置已写入并热加载（${res.reloaded} 个服务生效）${shapeHint}`, "success");
          }
        } else {
          showToast("配置已写入 config.json，运行中的服务重启后生效" + shapeHint, "info");
        }
        if (errs.length) {
          reloadFailed = true;
          toastError("部分服务热重载失败", errs.join("；"));
        }
      } catch (e) {
        reloadFailed = true;
        toastError("热重载失败（配置已写入，重启服务后才生效）", e);
      }
      if (reloadFailed) setSaveErrors(["热重载失败：运行的代理仍在使用旧配置，请点「保存并重启」或手动重启服务"]);
    } else {
      showToast("配置已保存" + shapeHint, "success");
    }
    snapCfg();
    return true;
  } catch (e) {
    configFailure(e, "write");
    return false;
  }
}

// 配置文件位置来源标签
watch(selected, (v) => {
  // 「全部」与「聚合」都不是真实服务：清空 selectedSvc 即可，
  // 不能走服务回退（否则聚合选中会被立刻覆盖成第一个服务）
  if (v === ALL || v === "__entry__") {
    selectedSvc.value = null;
  } else {
    // id 优先（稳定身份），comment 兼容兜底
    const next =
      (cfg.services || []).find((s: any) => (s.id || s.comment) === v) || null;
    if (next) {
      selectedSvc.value = next;
    } else if ((cfg.services || []).length) {
      // 选中值失效时自动落到第一个服务，避免配置页空白/“尚未配置服务”
      selectedSvc.value = (cfg.services || [])[0];
      selected.value = selectedSvc.value.id || selectedSvc.value.comment;
    } else {
      selectedSvc.value = null;
    }
  }
  modelFilter.value = "";
  loadStats();
  loadLive();
  if (page.value === "config") fetchModels();
});

// 模型过滤切换：整页统计（KPI / 性能条 / 图表 / 按模型 / 按服务）按所选模型
// 重新拉取（后端记录层过滤）；实时调用也由后端在截断前过滤。
watch(modelFilter, () => {
  loadStats();
  loadLive();
});

// main 在四页之间复用。DOM 更新前读取旧位置，更新后同步还原，避免先显示页首再跳回。
const positions = new Map<string, number>();
const scrollKey = computed(() => isServicePage.value ? `${page.value}:${selected.value}` : page.value);
watch(scrollKey, (_, previous) => {
  if (panelMain.value) positions.set(previous, panelMain.value.scrollTop);
});
watch(scrollKey, async key => {
  // v-show 的显示切换也在本轮 post 队列。等它完成，否则隐藏页的滚动高度仍是 0。
  await nextTick();
  if (scrollKey.value !== key) return;
  if (panelMain.value) panelMain.value.scrollTop = positions.get(key) ?? 0;
  if (!isServicePage.value || !svcTabs.value) return;
  const rail = svcTabs.value;
  const tab = rail.querySelector<HTMLElement>(".svc-tab.active");
  if (tab) {
    const delta = tab.getBoundingClientRect().left - rail.getBoundingClientRect().left;
    if (delta < 0) rail.scrollLeft += delta;
    else if (delta + tab.offsetWidth > rail.clientWidth) rail.scrollLeft += delta + tab.offsetWidth - rail.clientWidth;
  }
  onTabsScroll();
}, { flush: "post" });

watch(page, (p, previous) => {
  if (p === "agents") beforeAgents = previous;
  if (p === "config" || p === "stats") lastServicePage = p;
  if (p === "config") fetchModels();
  if (p === "accounts") loadAccountStats();
  if (p === "stats") {
    loadStats();
    loadLive();
  }
});

// 切换服务绑定的账号时，模型列表跟随新账号的端点刷新
watch(
  () => activeSvc.value?.account,
  () => {
    if (page.value === "config") fetchModels();
  }
);

// 服务增删后刷新 tab 溢出遮罩
watch(
  serviceList,
  () => {
    nextTick(onTabsScroll);
  },
  { deep: true }
);

// ----------  单一心跳轮询 ----------
// 原 4 个独立 setInterval（3s 状态 / 5s 统计 / 3s 实时 / 10s 账号）收敛为
// 单一 1s tick，按各自周期分发；暂停条件（面板隐藏 / 文档隐藏）只判一处。
// 统计轮询自适应降频：连续无变化时 5s → 15s。
let heartbeat: any = null;
let lastStatus = 0, lastStats = 0, lastLive = 0, lastAcc = 0;
let statsIdleCount = 0;
const statsInterval = () => (statsIdleCount >= 3 ? 15000 : 5000);
function heartbeatTick() {
  if (!panelVisible.value || document.hidden) return;
  const now = Date.now();
  if (now - lastStatus >= 3000) { lastStatus = now; loadStatus(); }
  if (page.value === "agents") return;
  if (now - lastLive >= 5000) { lastLive = now; loadLive(); }
  if (now - lastStats >= statsInterval()) {
    lastStats = now;
    const before = stats.today;
    loadStats().then((updated) => {
      if (!updated) return;
      // 无变化 → 计数+1（触发降频）；有变化 → 复位
      if (JSON.stringify(stats.today) === JSON.stringify(before)) statsIdleCount = Math.min(statsIdleCount + 1, 5);
      else statsIdleCount = 0;
    });
  }
  if (now - lastAcc >= 10000) { lastAcc = now; loadAccountStats(); }
}
function startHeartbeat() {
  lastStatus = lastStats = lastLive = lastAcc = 0;
  heartbeat = setInterval(heartbeatTick, 1000);
}
// 面板可见性：隐藏时暂停轮询，避免面板长期隐藏期间空转 + 反复全量读统计。
// 托盘点击/失焦收起由 Rust 发 panel-visible 事件通知（可靠），再叠加
// document.hidden（WebView2 窗口隐藏时可见性置位）双保险；
// 变为可见时立即刷新一轮，不等下一个轮询周期。
const panelVisible = ref(!document.hidden);
const proxyListeners: Array<() => void> = [];
let unlistenPanel: (() => void) | null = null;
function onPanelVisible(visible: boolean) {
  const was = panelVisible.value;
  panelVisible.value = visible;
  if (visible && !was) {
    loadStatus();
    if (page.value === "agents") return;
    loadStats();
    loadLive();
    loadAccountStats();
  }
}
function onVisibilityChange() {
  onPanelVisible(!document.hidden);
}

// ----------  键盘流：Ctrl+K 打开服务列表快速跳转；Esc 关面板 ----------
const listViewRef = ref<InstanceType<typeof ServiceListView> | null>(null);
/** 焦点是否落在可编辑控件里（输入框/文本域/下拉/可编辑区域）。 */
function isEditableTarget(t: EventTarget | null): boolean {
  const el = t as HTMLElement | null;
  if (!el || !el.tagName) return false;
  const tag = el.tagName.toLowerCase();
  if (tag === "input" || tag === "textarea" || tag === "select") return true;
  return el.isContentEditable === true;
}

function onGlobalKeydown(e: KeyboardEvent) {
  // 已被更内层控件处理过的按键（如搜索框里按 Esc 清空）不再接力，
  // 否则「清空搜索」会顺带把整个面板收起来。
  if (e.defaultPrevented) return;
  if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey) {
    if (confirmBox.value || helpOpen.value || logOpen.value || ioOpen.value || saving.value || recovering.value) return;
    if (/^[1-4]$/.test(e.key) && !isEditableTarget(e.target)) {
      e.preventDefault();
      goPage(navigation[Number(e.key) - 1].id);
    } else if (e.key.toLowerCase() === "k" && !unavailable.value) {
      e.preventDefault();
      if (!isServicePage.value) goPage(lastServicePage);
      if (!isServicePage.value) return;
      if (!useListView.value) toggleListView();
      nextTick(() => listViewRef.value?.focusSearch());
    }
  } else if (e.key === "Escape") {
    // Esc 分层：更多菜单 → 弹层（帮助/导入导出/日志）→ 确认弹层 → 提示条 → 面板本身。
    // 顺序反了就会「在输入框里按 Esc，整个面板消失」。
    if (moreOpen.value) {
      closeMore();
      return;
    }
    if (helpOpen.value || ioOpen.value || logOpen.value) {
      helpOpen.value = false;
      ioOpen.value = false;
      logOpen.value = false;
      return;
    }
    if (confirmBox.value) {
      confirmBox.value = null;
      return;
    }
    if (toastAction.value) {
      toastAction.value = null;
      return;
    }
    // 最后一道闸：焦点还在输入类控件里时不隐藏窗口。
    // 否则在「添加服务」表单里按 Esc 想取消输入，整个面板会直接消失。
    if (isEditableTarget(e.target)) {
      (e.target as HTMLElement).blur();
      return;
    }
    api.hidePanel().catch(() => {});
  }
}

onMounted(async () => {
  await Promise.all([loadConfig(), loadStatus()]);
  loadStats();
  loadLive();
  loadAccountStats();
  listen<boolean>("panel-visible", (e) => onPanelVisible(!!e.payload)).then(
    (f) => (unlistenPanel = f)
  );
  // 引擎子进程启动失败（异步回报：start_service 即返回，失败由监视线程推送）
  listen<{ id: string }>("proxy-start-failed", ({ payload }) => {
    reportProxy(payload.id, "启动失败");
  }).then(stop => proxyListeners.push(stop)).catch(() => showToast("无法监听代理启动状态", "error"));
  listen<{ id: string; message?: string }>("proxy-stopped", ({ payload }) => {
    if (payload.message) reportProxy(payload.id, "代理意外退出");
    else void loadStatus();
  }).then(stop => proxyListeners.push(stop)).catch(() => showToast("无法监听代理退出状态", "error"));
  document.addEventListener("visibilitychange", onVisibilityChange);
  document.addEventListener("keydown", onGlobalKeydown);
  document.addEventListener("pointerdown", onDocPointerDown, true);
  // 主题：跨窗口同步（Tauri event）+ 系统深浅跟随
  listen<string>("o2a-theme", (e) => {
    if (e.payload !== theme.value) {
      theme.value = e.payload as Theme;
      applyTheme(theme.value);
    }
  }).catch(() => {});
  watchSystemTheme(() => emitTheme());
  emitTheme();
  nextTick(onTabsScroll);
  startHeartbeat();
});
onUnmounted(() => {
  unlistenPanel?.();
  proxyListeners.forEach(stop => stop());
  document.removeEventListener("visibilitychange", onVisibilityChange);
  document.removeEventListener("keydown", onGlobalKeydown);
  document.removeEventListener("pointerdown", onDocPointerDown, true);
  if (heartbeat) clearInterval(heartbeat);
});
</script>
