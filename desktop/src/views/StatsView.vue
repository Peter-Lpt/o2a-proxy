<template>
        <!-- 首启引导：无服务 / 有服务无账号 -->
        <div v-if="guide === 'services'" class="card guide-card">
          <div class="guide-title">开始使用 o2a-proxy</div>
          <div class="guide-steps">
            <div class="guide-step"><b>1</b><span>添加服务（选择协议与监听端口）</span><button class="btn btn-sm" @click="$emit('add-service')">添加服务</button></div>
            <div class="guide-step"><b>2</b><span>在「账号」页配置 API Key 与端点</span><button class="btn btn-sm" @click="$emit('go-accounts')">去配置账号</button></div>
            <div class="guide-step"><b>3</b><span>在服务标签上点击 ▶ 启动代理，这里开始出现实时统计</span></div>
          </div>
        </div>
        <div v-else-if="guide === 'accounts'" class="card guide-card">
          <div class="guide-title">还差一个账号</div>
          <div class="guide-steps">
            <div class="guide-step"><b>1</b><span>账号 = API Key + OpenAI / Anthropic 端点</span><button class="btn btn-sm" @click="$emit('go-accounts')">去配置账号</button></div>
            <div class="guide-step"><b>2</b><span>回到服务标签绑定该账号后即可启动</span></div>
          </div>
        </div>

        <!--  骨架屏：首次统计加载未就绪时占位，避免 5s 轮询闪白 -->
        <div v-if="statsLoading && !stats.updatedAt" class="card hero skel" aria-hidden="true">
          <span class="skel-line"></span><b class="skel-bar"></b><span class="skel-line short"></span>
          <span class="skel-bar wide"></span>
        </div>
        <div v-if="statsLoading && !stats.updatedAt" class="card chart-box skel" aria-hidden="true">
          <span class="skel-bar wide"></span>
        </div>

        <!-- 今日·Token 总览 hero 卡：总消耗大数 + 命中/未命中/缓存写/输出 四段堆叠条，
             明细全部内联（原五张 KPI 的 hover 明细归零）。
             历史/自定义区间时口径跟随所选区间（rangeAgg），标题同步 rangeLabel。 -->
        <div v-if="!statsLoading || stats.updatedAt" class="card hero">
          <div class="hero-head">
            <span class="hero-title">{{ heroTitle }} · Token 总览</span>
            <span class="hero-chips">
              <span class="hero-chip" :title="`请求 ${fmtNum(kpiMain.requests)} 次（${heroTitle}）`">请求 <b>{{ fmtNum(kpiMain.requests) }}</b></span>
              <span class="hero-chip" :title="`错误 ${fmtNum(kpiMain.errors)} 次（${heroTitle}）`">错误 <b :class="errCls(kpiMain.errors)">{{ fmtNum(kpiMain.errors) }}</b></span>
              <span
                v-if="showCost"
                class="hero-chip"
                title="费用按当前 pricing.json 重算（记录里的 cost 是写入当时的快照）"
              >费用 <b class="cost">¥{{ fmtCost(kpiMain.cost) }}</b></span>
            </span>
          </div>
          <div class="hero-main">
            <div class="hero-total">
              <b class="hero-num">{{ fmtNum(hero.total) }}</b>
              <span class="hero-unit">tok</span>
              <span class="hero-scope">总消耗 = 命中 + 未命中 + 缓存写 + 输出</span>
            </div>
            <div class="hero-hit">
              <b class="hero-num" :class="hitClass(kpiMain.hitRate)">{{ fmtPct(kpiMain.hitRate) }}</b>
              <span class="hero-scope">命中率（读 / 输入+读）</span>
            </div>
          </div>
          <div class="tbar">
            <i
              v-for="s in hero.segs"
              :key="s.cls"
              v-show="s.share > 0"
              class="tseg"
              :class="s.cls"
              :style="{ width: s.sharePct }"
              :title="`${s.label} ${fmtNum(s.v)}（${s.sharePct}）`"
            ></i>
          </div>
          <div class="hero-legend">
            <span v-for="s in hero.segs" :key="s.cls" class="hl">
              <i class="dotc" :class="s.cls"></i>{{ s.label }}
              <b>{{ fmtNum(s.v) }}</b>
              <em>{{ s.sharePct }}{{ s.note ? " " + s.note : "" }}</em>
            </span>
          </div>
          <div class="hero-foot">
            本小时 {{ fmtNum(totalOf(stats.current)) }} · 本月 {{ fmtNum(totalOf(stats.month)) }} ·
            覆盖率 {{ fmtPct(hero.coverage) }}
            <span class="hero-foot-note">覆盖率 = 读 /（读 + 输入 + 写）</span>
          </div>
        </div>

        <!--  订阅制服务的额度卡（pricing=none 时费用卡隐藏，这里展示额度） -->
        <div v-if="quotaVisible && isAllScope(selected)" class="quota-grid">
          <div class="quota-head-row">
            <button type="button" class="quota-grid-head" :class="{ open: quotaOpen }" @click="quotaOpen = !quotaOpen">
              <span class="quota-grid-title">订阅额度</span>
              <span class="quota-grid-sub">订阅制账号的用量 / 余量集中展示</span>
              <Icon name="chevron-down" :size="12" class="quota-caret" />
            </button>
            <button type="button" class="icon-btn quota-refresh" :class="{ spinning: quotaRefreshing }" :disabled="quotaRefreshing" title="刷新订阅额度" @click="refreshQuota">
              <Icon name="refresh" :size="12" />
            </button>
          </div>
          <template v-if="quotaOpen">
            <div v-if="quotaSnapshots.length" class="quota-grid-body">
              <div v-for="snap in quotaSnapshots" :key="snap.account || snap.accountName" class="quota-grid-item">
                <div class="quota-account">{{ snap.accountName }}</div>
                <QuotaCard :snapshot="snap" />
              </div>
            </div>
            <div v-else class="quota-empty">暂无额度数据</div>
          </template>
        </div>
        <div v-else-if="quotaVisible" class="quota-single-wrap">
          <div class="quota-head-row">
            <button type="button" class="quota-grid-head" :class="{ open: quotaOpen }" @click="quotaOpen = !quotaOpen">
              <span class="quota-grid-title">订阅额度</span>
              <span class="quota-grid-sub">当前账号用量</span>
              <Icon name="chevron-down" :size="12" class="quota-caret" />
            </button>
            <button type="button" class="icon-btn quota-refresh" :class="{ spinning: quotaRefreshing }" :disabled="quotaRefreshing" title="刷新订阅额度" @click="refreshQuota">
              <Icon name="refresh" :size="12" />
            </button>
          </div>
          <template v-if="quotaOpen">
            <QuotaCard v-if="quotaSnapshot" :snapshot="quotaSnapshot" />
            <div v-else class="quota-empty">订阅额度不可用</div>
          </template>
        </div>

        <!-- 性能条：耗时 / 首字 / 速度（近一段时间） -->
        <div class="perf-row">
          <div class="perf-chip" :title="'平均单次耗时（含流式总时长）'">
            <span class="perf-l">耗时</span>
            <b class="perf-v">{{ fmtMs(perf.duration) || "—" }}</b>
          </div>
          <div class="perf-chip" :title="'平均首 token 延迟（流式请求）'">
            <span class="perf-l">首字</span>
            <b class="perf-v">{{ fmtMs(perf.firstToken) || "—" }}</b>
          </div>
          <div class="perf-chip" :title="'平均输出 token 速度'">
            <span class="perf-l">速度</span>
            <b class="perf-v">{{ perf.speed ? fmtSpeed(perf.speed) : "—" }}</b>
          </div>
          <span class="perf-note">{{ isHistoricalRange ? "区间" : "当前" }} · {{ fmtNum(perf.samples) }} 次</span>
        </div>

        <!-- 当前区间为空但存在历史数据：提示用户查看旧数据 -->
        <div v-if="kpiMain.requests === 0 && stats.hasOlderData && !isHistoricalRange" class="hist-hint">
          <Icon name="sparkles" :size="12" />
          <span>今日暂无数据，但历史共有 <b>{{ fmtNum(stats.availableDays?.length) }}</b> 天记录<template v-if="stats.lastDataDate">（最近 {{ stats.lastDataDate }}）</template>。</span>
          <button class="btn btn-sm" @click="calOpen = true">查看历史</button>
        </div>

        <div class="chart-head">
          <div class="chart-left">
            <span class="range-lbl">时间</span>
            <SelectBox
              :model-value="rangeSelectValue"
              :options="rangeSelectOptions"
              size="sm"
              :title="'统计时间区间（' + rangeLabel + '）'"
              @update:model-value="onRangeSelect"
            />
            <button class="cal-btn" :class="{ active: calOpen }" :title="calOpen ? '收起日历' : '自定义日期区间'" @click="calOpen = !calOpen">
              {{ calOpen ? '收起' : '日历' }}<span class="cal-caret">{{ calOpen ? '▲' : '▼' }}</span>
            </button>
            <button v-if="range !== 'today'" class="cal-btn" title="重置为今日" @click="setRange('today')">
              <Icon name="refresh" :size="10" />重置
            </button>
          </div>
          <div class="chart-head-right">
            <SelectBox v-model="modelFilter" :options="filterOptions" size="sm" :title="'按模型过滤整页统计（' + rangeLabel + '）'" />
            <button class="icon-btn" :class="{ spinning: statsLoading }" title="刷新" @click="loadStats()"><Icon name="refresh" :size="12" /></button>
          </div>
        </div>
        <CalendarHeat v-if="calOpen" :service="statsService" :show-cost="showCost" :model="modelFilter" @select="onCalSelect" @quick="onCalQuick">
          <!-- 右侧留白：模型消耗占比环形图（口径跟随日历「请求 / 费用」维度） -->
          <template #aside="{ dim }">
            <ModelShare :models="stats.byModel || []" :dim="dim" />
          </template>
        </CalendarHeat>

        <div v-if="statsError" class="stats-err"><Icon name="alert" :size="12" />{{ statsError }}</div>

        <div class="card chart-box">
          <div class="chart-title">
            <span>缓存命中率 & Token 消耗（{{ chartTitle }}）</span>
            <span v-if="deltaText" class="chart-delta" :class="deltaCls">{{ deltaText }}</span>
            <button class="chart-reset" title="复位缩放与平移" @click="chartResetKey++"><Icon name="refresh" :size="10" /> 复位</button>
          </div>
          <LineChart :labels="chartLabels" :input="chartInput" :read="chartRead" :output="chartOutput" :hit-rate="chartHit" :theme="theme" :reset-key="chartResetKey" />
          <div class="chart-note">命中率 = 缓存读 /（缓存读 + 输入）· 滚轮缩放 · 拖拽平移 · 双击复位</div>
          <div class="updated">{{ stats.updatedAt ? "更新于 " + stats.updatedAt.replace('T', ' ').slice(0, 19) : "—" }}</div>
        </div>

        <div v-if="modelStats.length" class="card model-stats-card">
          <div class="fc-h">
            <span>{{ rangeLabel }}按模型</span>
            <span
              v-if="showCost"
              class="model-stats-total"
              :title="'费用按当前 pricing.json 逐条重算；记录里的 cost 是写入当时的快照，' +
                '价目表（含分时/阶梯/额度规则）更新后历史数字会随之变化'"
            >总费用 ¥{{ fmtCost(modelStats.reduce((a, m) => a + (m.cost || 0), 0)) }}</span>
          </div>
          <div class="model-stats-list">
            <div v-for="m in modelStats" :key="m.model" class="ms-item">
              <div class="ms-row">
                <span class="m" :title="m.model">{{ m.model }}</span>
                <span class="n" :title="`${fmtNum(m.requests)} 次请求`">{{ fmtNum(m.requests) }} 次</span>
                <span class="n" :title="`总消耗 ${fmtNum(m.input + m.read + m.write + m.output)} tok（未命中+命中+缓存写+输出）`">{{ fmtNum(m.input + m.read + m.write + m.output) }} tok</span>
                <span v-if="showCost" class="c" :title="`费用 ¥${fmtCost(m.cost)}`">¥{{ fmtCost(m.cost) }}</span>
              </div>
              <div class="ms-sub">
                <span class="seg-txt read">读{{ fmtNum(m.read) }}</span>
                <span class="seg-txt miss">未中{{ fmtNum(m.input) }}</span>
                <span v-if="m.write > 0" class="seg-txt write">写{{ fmtNum(m.write) }}</span>
                <span class="seg-txt out">出{{ fmtNum(m.output) }}</span>
                <span class="seg-note">命中 {{ fmtPct(m.hitRate) }}</span>
              </div>
            </div>
          </div>
        </div>
        <div v-else class="card">
          <div class="empty-tip">还没有按模型数据，服务跑起来后这里展示各模型用量。</div>
        </div>

        <div v-if="isAllScope(selected) && breakdownRows.length" class="card svc-stats-card">
          <div class="fc-h">
            <span>{{ rangeLabel }}{{ accountMode ? "按账号" : "按服务" }}</span>
            <span
              class="model-stats-total"
              :title="accountMode
                ? '按参与账号合计（每个账号一行，记录只计一次）'
                : '按服务合计（每条记录只计一次）：入口流量是「聚合」那一行，与直连服务行平级，各行相加即总量'"
            >共 {{ fmtNum(breakdownTotal) }} 次</span>
          </div>
          <div class="model-stats-list">
            <!-- 聚合视图：聚合单位是账号，同一入口下的账号各一行 -->
            <template v-if="accountMode">
              <div v-for="a in accountStats" :key="a.account" class="ms-item">
                <div class="ms-row">
                  <span class="m svc" :title="a.accountName">{{ a.accountName }}</span>
                  <span class="n" :title="`${fmtNum(a.requests)} 次请求`">{{ fmtNum(a.requests) }} 次</span>
                  <span class="n" :title="`错误 ${fmtNum(a.errors)} 次`">{{ fmtNum(a.errors) }} 错</span>
                  <span class="n" :title="`总消耗 ${fmtNum(a.input + a.read + a.write + a.output)} tok（未命中+命中+缓存写+输出）`">{{ fmtNum(a.input + a.read + a.write + a.output) }} tok</span>
                  <span v-if="showCost" class="c" :title="`费用 ¥${fmtCost(a.cost)}`">¥{{ fmtCost(a.cost) }}</span>
                </div>
                <div class="ms-sub">
                  <span class="seg-txt read">读{{ fmtNum(a.read) }}</span>
                  <span class="seg-txt miss">未中{{ fmtNum(a.input) }}</span>
                  <span v-if="a.write > 0" class="seg-txt write">写{{ fmtNum(a.write) }}</span>
                  <span class="seg-txt out">出{{ fmtNum(a.output) }}</span>
                  <span class="seg-note">命中 {{ fmtPct(a.hitRate) }}</span>
                  <span v-if="a.avgDurationMs" class="seg-note" :title="`平均耗时 ${fmtMs(a.avgDurationMs)}`">· {{ fmtMs(a.avgDurationMs) }}</span>
                </div>
              </div>
            </template>
            <template v-else>
              <!-- 按服务：入口（聚合）与直连服务同为普通行，不再有父子/子集标注 -->
              <div v-for="s in serviceRows" :key="s.service" class="ms-item">
                <div class="ms-row">
                  <!-- 行首归因三态：当前配置/运行态里的服务 → 显示监听端口；
                       参与账号（引擎合成的账号直达转发，记录挂在账号显示名下）→ 「账号直达」；
                       两者都不是 → 已从配置移除的历史服务名，不能再显示成「账号直达」，
                       否则用户会去找一个并不存在的入口转发 -->
                  <span class="m svc" :title="s.attr.tip">{{ s.service }}<template v-if="s.attr.kind === 'service'"><span class="svc-port" title="监听端口">:{{ s.attr.port }}</span></template><span v-else-if="s.attr.kind === 'account'" class="svc-port" title="账号直达：没有独立监听端口，经聚合入口直转">·账号直达</span><span v-else class="svc-port" title="该服务已从配置中移除，历史记录保留原名（当前没有同名服务或账号）">·历史（已不在配置中）</span></span>
                  <span class="n" :title="`${fmtNum(s.requests)} 次请求`">{{ fmtNum(s.requests) }} 次</span>
                  <span class="n" :title="`错误 ${fmtNum(s.errors)} 次`">{{ fmtNum(s.errors) }} 错</span>
                  <span class="n" :title="`总消耗 ${fmtNum(s.input + s.read + s.write + s.output)} tok（未命中+命中+缓存写+输出）`">{{ fmtNum(s.input + s.read + s.write + s.output) }} tok</span>
                  <span v-if="showCost" class="c" :title="`费用 ¥${fmtCost(s.cost)}`">¥{{ fmtCost(s.cost) }}</span>
                </div>
                <div class="ms-sub">
                  <span class="seg-txt read">读{{ fmtNum(s.read) }}</span>
                  <span class="seg-txt miss">未中{{ fmtNum(s.input) }}</span>
                  <span v-if="s.write > 0" class="seg-txt write">写{{ fmtNum(s.write) }}</span>
                  <span class="seg-txt out">出{{ fmtNum(s.output) }}</span>
                  <span class="seg-note">命中 {{ fmtPct(s.hitRate) }}</span>
                  <span v-if="s.avgDurationMs" class="seg-note" :title="`平均耗时 ${fmtMs(s.avgDurationMs)}`">· {{ fmtMs(s.avgDurationMs) }}</span>
                </div>
              </div>
            </template>
          </div>
        </div>

        <!-- 有当天记录就显示（停机后历史仍可看）；在跑但还没请求时显示占位，
             不依赖 status.services 里那条聚合伪服务行（旧后端可能没有） -->
        <div v-if="liveFeed.length || anyRunning || entryRunning" class="card live-card">
          <div class="live-head">
            <span class="live-title"><span class="live-dot"></span>实时调用</span>
            <span>{{ liveSum }}</span>
          </div>
          <ActivityBars :records="livePool" :height="26" show-axis show-legend />
          <div class="live-feed">
            <!-- 无表头 9 列定宽表：行内彩色单字标签自解释，列列对齐可竖向扫读；
                 总/首字 收进整行 title。错误行合并 token 四列内联显示原因（不悬停也可读），
                 耗时保留（长耗时=超时线索），速度列留白 -->
            <table class="lf-grid">
              <colgroup>
                <col class="c-t" /><col class="c-s" /><col class="c-rd" /><col class="c-ms" /><col class="c-wr" /><col class="c-ou" /><col class="c-du" /><col class="c-sp" /><col class="c-h" />
              </colgroup>
              <tr v-for="r in liveFeed" :key="r.key" :class="{ err: r.isErr }" :title="r.isErr ? r.err : `总 ${fmtNum(r.total)} tok · 命中率 ${r.hitPctFull} · 首字 ${fmtMs(r.firstToken)}`">
                <td class="t">{{ r.time }}</td>
                <td class="svc">{{ r.label }}</td>
                <template v-if="r.isErr">
                  <td class="emsg" colspan="4">{{ r.err }}</td>
                  <td class="du">{{ r.duration > 0 ? fmtMs(r.duration) : "" }}</td>
                  <td class="sp"></td>
                  <td class="h hb">✗</td>
                </template>
                <template v-else>
                  <td class="rd">读{{ fmtNum(r.cacheRead) }}</td>
                  <td class="ms">未{{ fmtNum(r.miss) }}</td>
                  <td class="wr">{{ r.cacheWrite > 0 ? "写" + fmtNum(r.cacheWrite) : "" }}</td>
                  <td class="ou">出{{ fmtNum(r.output) }}</td>
                  <td class="du">{{ r.duration > 0 ? fmtMs(r.duration) : "—" }}</td>
                  <td class="sp">{{ r.speed > 0 ? fmtSpeed(r.speed) : "—" }}</td>
                  <td class="h" :class="r.hitCls">{{ r.hitPct + "%" }}</td>
                </template>
              </tr>
            </table>
          </div>
        </div>

</template>

<script setup lang="ts">
//  统计页视图：从 PanelApp 零行为变更迁出。
// 统计数据与轮询来自 stores/stats；服务运行态来自 stores/services。
import { computed, ref } from "vue";
import { fmtCost, fmtNum, fmtPct } from "../api";
import { hitTier, todayLiveRecords } from "../format";
import { cfg, selected } from "../stores/config";
import {
  anyRunning,
  entryDisplayName,
  entryPortLive,
  entryRunning,
  serviceList,
} from "../stores/services";
import {
  attributeService,
  type AttributionInput,
} from "../stores/serviceAttribution";
import { status } from "../stores/config";
import {
  calOpen,
  chartResetKey,
  liveRecords,
  loadStats,
  loadQuota,
  modelFilter,
  quotaSnapshot,
  quotaSnapshots,
  quotaVisible,
  isAllScope,
  range,
  rangeLabel,
  rangeSelectOptions,
  rangeSelectValue,
  setRange,
  showCost,
  stats,
  statsError,
  statsLoading,
  statsService,
  onCalSelect,
  onCalQuick,
  onRangeSelect,
} from "../stores/stats";
import CalendarHeat from "../components/CalendarHeat.vue";
import Icon from "../components/Icon.vue";
import LineChart from "../components/LineChart.vue";
import ModelShare from "../components/ModelShare.vue";
import QuotaCard from "../components/QuotaCard.vue";
import SelectBox from "../components/SelectBox.vue";
import ActivityBars from "../components/ActivityBars.vue";

const quotaOpen = ref(true);
const quotaRefreshing = ref(false);

async function refreshQuota() {
  if (quotaRefreshing.value) return;
  quotaRefreshing.value = true;
  try {
    await loadQuota(true);
  } finally {
    quotaRefreshing.value = false;
  }
}

defineProps<{ theme: string }>();
defineEmits<{
  (e: "add-service"): void;
  (e: "go-accounts"): void;
}>();

// 首启引导：无服务 / 有服务但无账号
const guide = computed(() => {
  if (!serviceList.value.length) return "services";
  if (!(cfg.accounts || []).length) return "accounts";
  return "";
});

function totalOf(o: any): number {
  // 总消耗口径：输入(未命中) + 缓存读(命中) + 缓存写 + 输出 —— 与「全部消耗」语义一致。
  // 历史 bug：原先漏了 write（cache_creation），已随 hero 卡改版修正。
  return Number(o?.input || 0) + Number(o?.read || 0) + Number(o?.write || 0) + Number(o?.output || 0);
}

// 当前所选区间是否属于历史/自定义（今日之外）。历史/自定义时顶部 KPI 行
// 切到所选区间汇总，让日期筛选的作用范围覆盖整页统计，而非只影响图表。
const isHistoricalRange = computed(
  () => range.value === "custom" || ["yesterday", "week", "lastweek", "month", "lastmonth"].includes(range.value)
);
// 顶部 hero 主值：默认今日锚点；历史/自定义区间改用所选区间汇总（rangeAgg）。
// 请求/错误/命中率/费用进 hero 卡 chips 与大数，token 分解见下方 hero。
const kpiMain = computed(() => {
  if (!isHistoricalRange.value) {
    return {
      requests: Number(stats.today?.requests || 0),
      errors: Number(stats.today?.errors || 0),
      hitRate: stats.today?.hitRate || 0,
      cost: Number(stats.today?.cost || 0),
    };
  }
  const ra = stats.rangeAgg || {};
  return {
    requests: Number(ra.requests || 0),
    errors: Number(ra.errors || 0),
    hitRate: ra.hitRate || 0,
    cost: Number(ra.cost || 0),
  };
});

// hero 卡标题：非历史档恒为「今日」（KPI 锚点就是 today），历史档跟随所选区间
const heroTitle = computed(() => (isHistoricalRange.value ? rangeLabel.value : "今日"));

// hero 卡数据：四类 token 分解 + 占比（堆叠条与图例共用同一份 segs，颜色一一对应）。
// 命中 = read（缓存读）· 未命中 = input（新输入）· 缓存写 = write（cache_creation）· 输出 = output
const hero = computed(() => {
  const a: any = isHistoricalRange.value ? stats.rangeAgg || {} : stats.today || {};
  const input = Number(a.input || 0);
  const read = Number(a.read || 0);
  const write = Number(a.write || 0);
  const output = Number(a.output || 0);
  const total = input + read + write + output;
  const mk = (cls: string, label: string, note: string, v: number) => {
    const share = total > 0 ? (v / total) * 100 : 0;
    return { cls, label, note, v, share, sharePct: share.toFixed(1) + "%" };
  };
  return {
    input,
    read,
    write,
    output,
    total,
    coverage: Number(a.coverage || 0),
    segs: [
      mk("seg-read", "命中", "缓存读", read),
      mk("seg-miss", "未命中", "新输入", input),
      mk("seg-write", "缓存写", "", write),
      mk("seg-out", "输出", "", output),
    ],
  };
});

// 性能条（平均耗时 / 首字 / 输出速度）：来自当前时段（today）或所选区间（rangeAgg）
const perf = computed(() => {
  const src = isHistoricalRange.value ? stats.rangeAgg || {} : stats.today || {};
  return {
    duration: Number(src.avgDurationMs || 0),
    firstToken: Number(src.avgFirstTokenMs || 0),
    speed: Number(src.avgTokensPerSec || 0),
    samples: Number(src.requests || 0),
  };
});

// 耗时格式化：<1000ms 显示 ms，否则显示 s 并保留一位小数
function fmtMs(ms: number): string {
  if (!ms || isNaN(ms) || ms <= 0) return "";
  if (ms < 1000) return ms.toFixed(0) + "ms";
  return (ms / 1000).toFixed(1) + "s";
}
// 输出速度格式化：tok/s，>=1000 显示 k
function fmtSpeed(s: number): string {
  if (!s || isNaN(s) || s <= 0) return "";
  return s >= 1000 ? (s / 1000).toFixed(1) + "k/s" : s.toFixed(0) + "/s";
}

function hitClass(r: number): string {
  return hitTier(r, false);
}

function errCls(n: number | undefined): string {
  const v = Number(n || 0);
  return v > 0 ? "mid" : "";
}

// 模型下拉选项：用后端返回的区间内模型全集（models 不受过滤影响，
// 保证选中某模型后仍能切换到其他模型）；旧版后端回退到 byModel 推导。
const modelOptions = computed(() => {
  if (Array.isArray(stats.models) && stats.models.length) return stats.models as string[];
  return (stats.byModel || []).map((m: any) => m.model);
});

const filterOptions = computed(() => [
  { value: "", label: "全部模型" },
  ...modelOptions.value.map((m: any) => ({ value: m, label: m })),
]);

const modelStats = computed(() => {
  const arr = stats.byModel || [];
  return (arr as any[]).filter((m: any) => !modelFilter.value || m.model === modelFilter.value);
});

// 「全部」视图：按服务汇总（后端 byService）；「聚合」视图：聚合单位是账号
// （后端 byAccount，名称已按 config.json 的 accounts 解析好）。
const serviceStats = computed(() => stats.byService || []);
// 行首归因在渲染前算好（三态：服务端口 / 账号直达 / 已移除的历史服务）
const serviceRows = computed(() =>
  (serviceStats.value as any[]).map((s: any) => ({ ...s, attr: svcAttribution(s.service) }))
);
const accountStats = computed(() => stats.byAccount || []);
const entryScope = computed(() => selected.value === "__entry__");
// 账号口径只在后端确实给了 byAccount 时生效：半升级（新前端 + 旧后端）下
// 退回按服务，不能让整张卡片凭空消失。
const accountMode = computed(() => entryScope.value && accountStats.value.length > 0);
// 卡片取哪一份明细：聚合看账号、全部看服务
const breakdownRows = computed(() => (accountMode.value ? accountStats.value : serviceStats.value));
const breakdownTotal = computed(() =>
  (breakdownRows.value as any[]).reduce((a: number, s: any) => a + Number(s.requests || 0), 0)
);

// 服务名 → 监听端口（配置里的 listen_address；聚合行用 status 的入口端口）
/** 归因所需的现场数据（服务列表 / 运行态 / 账号 / 聚合入口），每次调用现取。 */
function attributionInput(): AttributionInput {
  return {
    services: serviceList.value as any[],
    runtime: (status.services || []) as any[],
    accounts: (cfg.accounts || []) as any[],
    entryName: entryDisplayName.value,
    entryPort: entryPortLive.value,
  };
}

/** 行首归因三态（服务带端口 / 账号直达 / 历史），规则见 stores/serviceAttribution.ts。 */
const svcAttribution = (name: string) =>
  attributeService(String(name || ""), attributionInput());

// 账号 id → 显示名（config 里查不到就用 id 兜底；unknown 交给调用方回退服务名）
function accountLabel(id: unknown): string {
  const key = String(id || "");
  if (!key) return "";
  const acc = (cfg.accounts || []).find((a: any) => String(a.id) === key);
  return acc?.name || acc?.id || key;
}

// 按服务：入口（聚合）与直连服务同为普通行（后端 byService 按 service 归并），
// 不再合成「聚合」行、也不再有「其中经聚合」的父子标注：各行相加就是总量。
// 所选范围的相关文案与同比
// 历史入口已由日历取代（点两个日期即可），仅保留今日/本月两档
const prevLabel = computed(() => String(stats.prevLabel || "上期"));
const seriesKind = computed(() => String(stats.seriesKind || "minute"));
const kindLabel = computed(() =>
  seriesKind.value === "minute" ? "逐分钟" : seriesKind.value === "hour" ? "逐小时" : "逐日"
);
const chartTitle = computed(() => `${rangeLabel.value}${kindLabel.value}`);
const deltaText = computed(() => {
  // 同比只在历史档显示（今日/本月为当前期，不比）
  if (range.value === "today" || range.value === "month") return "";
  const a = Number(stats.rangeAgg?.requests || 0);
  const b = Number(stats.prevAgg?.requests || 0);
  if (!b) return `较${prevLabel.value} —`;
  const pct = Math.round(((a - b) / b) * 100);
  return `较${prevLabel.value} ${pct >= 0 ? "+" : ""}${pct}% ${pct >= 0 ? "↑" : "↓"}`;
});
const deltaCls = computed(() => {
  if (range.value === "today" || range.value === "month") return "";
  const a = Number(stats.rangeAgg?.requests || 0);
  const b = Number(stats.prevAgg?.requests || 0);
  if (!b) return "";
  return a >= b ? "up" : "down";
});

const chartData = computed(() => {
  const s: any[] = stats.series || [];
  return {
    labels: s.map((x: any) => x.label),
    input: s.map((x: any) => Number(x.input || 0)),
    read: s.map((x: any) => Number(x.read || 0)),
    output: s.map((x: any) => Number(x.output || 0)),
    hit: s.map((x: any) => x.hitRate || 0),
  };
});

const chartLabels = computed(() => chartData.value.labels);
const chartInput = computed(() => chartData.value.input);
const chartRead = computed(() => chartData.value.read);
const chartOutput = computed(() => chartData.value.output);
const chartHit = computed(() => chartData.value.hit);

// 实时调用跟随模型过滤与服务作用域：这两层过滤已在 Rust 侧「截断最近 80 条之前」
// 完成（stores/stats.ts 的 loadLive 把 modelFilter 与当前服务传给后端），
// 这里只保留当天过滤这一层展示兜底（跨天残留的旧记录不渲染成当天时刻）。
const livePool = computed(() => todayLiveRecords(liveRecords.value));
const liveFeed = computed(() => {
  // livePool 已按时间倒序，直接取最近 30 条
  return livePool.value.slice(0, 30).map((r: any) => {
    const rate = Number(r.cache_hit_rate || 0);
    const isErr = !!r.error || r.status === "error";
    // key 必须唯一：同秒内多条记录（如同秒重复报错）若 key 相同，
    // Vue 的 keyed diff 会丢映射，节点会被钉在旧位置不再移动。
    return {
      key: `${r.timestamp}_${r.service}_${r.input_tokens}_${r.cache_read_tokens}_${r.cache_write_tokens}_${r.output_tokens}_${r.duration_ms}_${r.error || ""}`,
      time: String(r.timestamp || "").slice(11, 19),
      // 行首标签按账号（全部 / 聚合：记录自带 account id 解析成账号名；
      // 单服务视图才显示服务名，那里两者一一对应）
      label: isAllScope(selected.value) ? accountLabel(r.account) || r.service || "" : r.service || "",
      total:
        Number(r.input_tokens || 0) +
        Number(r.cache_read_tokens || 0) +
        Number(r.cache_write_tokens || 0) +
        Number(r.output_tokens || 0),
      // 四类 token 全内联（两行式明细行用，颜色与 hero 堆叠条一一对应）
      cacheRead: Number(r.cache_read_tokens || 0),
      miss: Number(r.input_tokens || 0),
      cacheWrite: Number(r.cache_write_tokens || 0),
      output: Number(r.output_tokens || 0),
      hitPct: (rate * 100).toFixed(0),
      hitPctFull: (rate * 100).toFixed(2) + "%",
      hitCls: hitTier(rate, true),
      isErr,
      err: isErr ? String(r.error || r.status || "error") : "",
      duration: Number(r.duration_ms || 0),
      firstToken: Number(r.first_token_ms || 0),
      speed: Number(r.output_tokens_per_sec || 0),
    };
  });
});

// 近 5 分钟汇总（命中率用近 5 分钟 token 加权）
const liveSum = computed(() => {
  const pool = livePool.value;
  if (!pool.length) return "等待请求…";
  const now = Date.now();
  let n = 0, inp = 0, rd = 0, wr = 0, out = 0;
  for (const r of pool) {
    const ts = Date.parse(r.timestamp);
    if (isNaN(ts) || now - ts > 300000) continue;
    n++;
    inp += Number(r.input_tokens || 0);
    rd += Number(r.cache_read_tokens || 0);
    wr += Number(r.cache_write_tokens || 0);
    out += Number(r.output_tokens || 0);
  }
  if (n > 0) {
    const hr = rd + inp > 0 ? rd / (rd + inp) : 0;
    return `近5min：${n} 次 · ${fmtNum(inp + rd + wr + out)} tok · 命中 ${(hr * 100).toFixed(0)}%`;
  }
  const last = pool[pool.length - 1];
  return `最近一次 ${String(last.timestamp || "").slice(11, 19)}`;
});


</script>


<style scoped>
.quota-grid {
  margin: 10px 0 8px;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
  gap: 8px;
}
.quota-head-row {
  grid-column: 1 / -1;
  display: flex;
  align-items: center;
  gap: 8px;
}
.quota-grid-head {
  flex: 1;
  display: flex;
  align-items: baseline;
  gap: 8px;
  font-size: 12px;
  font-family: inherit;
  color: inherit;
  text-align: left;
  background: none;
  border: none;
  padding: 0;
  cursor: pointer;
  transition: opacity 0.15s;
}
.quota-grid-head:hover {
  opacity: 0.82;
}
.quota-grid-title {
  font-weight: 600;
}
.quota-grid-sub {
  color: var(--muted-2);
  font-size: 10.5px;
}
.quota-caret {
  margin-left: auto;
  color: var(--muted);
  transition: transform 0.2s ease;
}
.quota-grid-head.open .quota-caret {
  transform: rotate(180deg);
}
.quota-refresh {
  flex: none;
}
.quota-grid-item {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.quota-account {
  font-size: 11px;
  color: var(--muted);
  padding-left: 2px;
}
.quota-grid-body {
  grid-column: 1 / -1;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
  gap: 8px;
  margin-top: 2px;
}
.quota-empty {
  grid-column: 1 / -1;
  background: var(--bg);
  border: 1px dashed var(--border-soft);
  border-radius: 10px;
  padding: 10px 12px;
  font-size: 11.5px;
  color: var(--muted-2);
  margin-top: 2px;
}
.quota-single-wrap {
  margin: 10px 0 8px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
@media (max-width: 720px) {
  .quota-grid {
    grid-template-columns: 1fr;
  }
}
/* 服务行端口角标（按服务列表） */
.svc-port {
  margin-left: 4px;
  font-size: 10px;
  color: var(--muted-2);
  font-variant-numeric: tabular-nums;
}
</style>
