<template>
        <!-- 首启引导：无服务 / 有服务无账号。
             不再是一张蓝渐变卡片，而是一条 info band：只有一个动作，其余是说明。 -->
        <div v-if="guide === 'services'" class="band info guide">
          <Icon name="sparkles" :size="13" class="ic" />
          <div class="body">
            <b>开始使用 o2a-proxy</b>
            <div class="u">
              <div>添加服务：选择协议与监听端口</div>
              <div>在「账号」页配置 API Key 与端点</div>
              <div>在服务标签上点 ▶ 启动代理，这里开始出数</div>
            </div>
          </div>
          <div class="acts">
            <button class="btn sm" @click="$emit('add-service')">添加服务</button>
            <button class="btn sm" @click="$emit('go-accounts')">去配置账号</button>
          </div>
        </div>
        <div v-else-if="guide === 'accounts'" class="band info guide">
          <Icon name="sparkles" :size="13" class="ic" />
          <div class="body">
            <b>还差一个账号</b>
            <div class="u">
              <div>账号 = API Key + OpenAI / Anthropic 端点</div>
              <div>回到服务标签绑定该账号后即可启动</div>
            </div>
          </div>
          <div class="acts">
            <button class="btn sm" @click="$emit('go-accounts')">去配置账号</button>
          </div>
        </div>

        <!--  骨架屏：首次统计加载未就绪时占位，避免 5s 轮询闪白 -->
        <div v-if="statsLoading && !stats.updatedAt" class="slab kpi-slab skel" aria-hidden="true">
          <span class="skel-line"></span><b class="skel-bar"></b><span class="skel-bar wide"></span>
        </div>
        <div v-if="statsLoading && !stats.updatedAt" class="slab chart-slab skel" aria-hidden="true">
          <span class="skel-bar wide"></span>
        </div>

        <div class="stats-tools" ref="statsTools">
          <div class="chart-ctl">
            <SelectBox
              class="sb-range"
              :model-value="rangeSelectValue"
              :options="rangeSelectOptions"
              size="sm"
              :title="'统计时间区间（' + rangeLabel + '）'"
              @update:model-value="onRangeSelect"
            />
            <button class="cal-btn" :class="{ active: calOpen }" :title="calOpen ? '收起日历' : '自定义日期区间'" @click="toggleCalendar()">
              {{ calOpen ? '收起' : '日历' }}<span class="cal-caret">{{ calOpen ? '▲' : '▼' }}</span>
            </button>
            <!-- 手选区间生效时给一个始终可见的撤回入口：日历收起后也能一键回到今日 -->
            <button v-if="manualRange" class="cal-btn reset-btn" title="清除手选区间，回到今日" @click="resetRange()">重置</button>
            <SelectBox v-model="modelFilter" :options="filterOptions" size="sm" :title="'按模型过滤整页统计（' + rangeLabel + '）'" />
            <button class="icon-btn" :class="{ spinning: statsLoading }" title="刷新" @click="loadStats()"><Icon name="refresh" :size="11" /></button>
          </div>
        </div>
        <div v-if="calOpen" class="stats-calendar">
          <CalendarHeat
            :service="statsService"
            :show-cost="showCost"
            :model="modelFilter"
            :sel-start="customRange?.start"
            :sel-end="customRange?.end"
            @select="onCalSelect"
            @quick="onCalQuick"
            @reset="resetRange"
          >
            <template #aside="{ dim }">
              <ModelShare :models="stats.byModel || []" :dim="dim" />
            </template>
          </CalendarHeat>
        </div>
        <!-- KPI 板块：左边一颗 30px 大数（总消耗），右边三格用竖线分开（请求 / 命中率 / 费用）。
             旧版是三张并排卡片，各自还带标题和边框，一行里出现三次同样的框。 -->
        <section v-if="!statsLoading || stats.updatedAt" class="slab kpi-slab" style="--i: 0">
          <div class="slab-h">
            <span class="t">{{ heroTitle }} · 用量总览</span>
            <span class="m">覆盖率 {{ fmtPct(hero.coverage) }}</span>
          </div>
          <div class="kpi">
            <div class="kpi-main">
              <b class="big">{{ fmtNum(hero.total) }}<span>Token</span></b>
            </div>
            <div class="kpi-side">
              <div class="kv">
                <span>请求</span>
                <b :title="`${fmtNum(kpiMain.requests)} 次请求`">{{ fmtNum(kpiMain.requests) }}</b>
              </div>
              <div class="kv">
                <span>命中率</span>
                <b :class="hitClass(kpiMain.hitRate)" :title="'命中率 = 缓存读 /（缓存读 + 输入）'">{{ fmtPct(kpiMain.hitRate) }}</b>
              </div>
              <div v-if="showCost" class="kv">
                <span>费用</span>
                <b class="warn" :title="'费用按当前 pricing.json 重算'">¥{{ fmtCost(kpiMain.cost) }}</b>
              </div>
            </div>
          </div>
          <!-- 四段占比条 + 图例：与趋势图、明细表同一套数据墨 -->
          <div class="meter">
            <i
              v-for="s in hero.segs"
              :key="s.cls"
              v-show="s.share > 0"
              :class="[s.cls.replace('seg-', ''), { muted: highlight && highlight !== s.cls }]"
              :style="{ width: s.sharePct }"
              :title="`${s.label} ${fmtNum(s.v)}（${s.sharePct}）`"
            ></i>
          </div>
          <div class="legend">
            <div v-for="s in hero.segs" :key="s.cls" @mouseenter="highlight = s.cls" @mouseleave="highlight = ''" :title="s.note ? `${s.label} · ${s.note}` : s.label">
              <span class="k"><i :class="s.cls.replace('seg-', '')"></i>{{ s.label }}</span>
              <span class="v"><b>{{ fmtNum(s.v) }}</b><em>{{ s.sharePct }}</em></span>
            </div>
          </div>
          <!-- 脚注：把原来独立的「性能条」压回这一行等宽小字里 -->
          <div class="cfoot">
            <span>
              本小时 {{ fmtNum(totalOf(stats.current)) }}<b>·</b>本月 {{ fmtNum(totalOf(stats.month)) }}
            </span>
            <span class="r">
              {{ perf.duration ? fmtMs(perf.duration) : "—" }} 耗时<b>·</b>{{ perf.firstToken ? fmtMs(perf.firstToken) : "—" }} 首字<b>·</b>{{ perf.speed ? fmtSpeed(perf.speed) : "—" }}
            </span>
          </div>
        </section>

        <!--  订阅制服务的额度（pricing=none 时费用卡隐藏，这里展示额度） -->
        <section v-if="quotaVisible" class="slab quota-slab" style="--i: 1">
          <div class="slab-h">
            <button type="button" class="t quota-toggle" :aria-expanded="quotaOpen" @click="toggleQuota">
              订阅额度 <Icon name="chevron-down" :size="12" />
            </button>
            <span class="m">
              <span v-if="!quotaOpen">{{ quotaSummary }}</span>
              <button type="button" class="icon-btn" :class="{ spinning: quotaRefreshing }" :disabled="quotaRefreshing" title="刷新订阅额度" @click="refreshQuota">
                <Icon name="refresh" :size="11" />
              </button>
            </span>
          </div>
          <template v-if="quotaOpen">
            <div v-if="isAllScope(selected) && quotaSnapshots.length" class="quota-grid">
              <div v-for="snap in quotaSnapshots" :key="snap.account || snap.accountName" class="quota-grid-item">
                <QuotaCard :snapshot="snap" :name="snap.accountName" />
              </div>
            </div>
            <QuotaCard v-else-if="quotaSnapshot" :snapshot="quotaSnapshot" />
            <div v-else class="quota-empty">暂无额度数据</div>
          </template>
        </section>
        <!-- 当前区间为空但存在历史数据：提示条只是补充一句说明，
             不能顶掉下面的图表板块——时间区间、日历、模型过滤是唯一的历史入口，
             被顶掉时「查看历史」点了也没地方渲染日历。 -->
        <div v-if="showHistHint" class="hist-hint">
          <Icon name="sparkles" :size="12" />
          <span>今日暂无数据，但历史共有 <b>{{ fmtNum(stats.availableDays?.length) }}</b> 天记录<template v-if="stats.lastDataDate">（最近 {{ stats.lastDataDate }}）</template>。</span>
          <button class="btn sm" @click="toggleCalendar">{{ calOpen ? "收起" : "查看历史" }}</button>
        </div>

        <!-- 图例与指标切换仍由 TrendChart 自己管（它的 tc-head 已改成 .seg / .chip 语言）。 -->
        <section v-if="!statsLoading || stats.updatedAt" class="slab chart-slab" style="--i: 2">

          <div class="slab-h">
            <span class="t">
              Token 消耗与命中率
              <span v-if="deltaText" class="chart-delta" :class="deltaCls">{{ deltaText }}</span>
            </span>
            <span class="m">TOKEN · {{ kindLabel }}</span>
          </div>
          <TrendChart
            :labels="chartLabels"
            :input="chartInput"
            :read="chartRead"
            :output="chartOutput"
            :requests="chartRequests"
            :hit-rate="chartHit"
            :theme="theme"
            :reset-key="chartResetKey"
            :pending="chartPending"
            :height="chartHeight"
          />
          <div class="cfoot">
            <span>命中率 = 缓存读 /（缓存读 + 输入）<b>·</b>滚轮缩放 · 双击复位</span>
            <span class="r">{{ stats.updatedAt ? "更新于 " + stats.updatedAt.replace('T', ' ').slice(11, 19) : "—" }}</span>
          </div>
        </section>

        <!-- 取数失败：错误态（带重试），与「暂无数据」空态严格区分 -->
        <div v-if="statsError" class="band err" role="alert">
          <Icon name="alert" :size="13" class="ic" />
          <div class="body">
            <b>统计读取失败</b>
            <div class="u"><div>{{ statsError }}</div></div>
          </div>
          <div class="acts">
            <button type="button" class="btn sm" :disabled="statsLoading" @click="loadStats()">
              <Icon name="refresh" :size="11" :class="{ spinning: statsLoading }" />{{ statsLoading ? "重试中…" : "重试" }}
            </button>
            <button type="button" class="btn sm" @click="openConfigFile()">打开 config.json</button>
          </div>
        </div>

        <!-- 按模型：账本行（竖脊 + 名称/副行 + 右对齐金额） -->
        <section v-if="modelStats.length" class="slab model-stats-card" style="--i: 3">
          <div class="slab-h">
            <span class="t">{{ rangeLabel }}按模型</span>
            <span class="m">{{ modelStats.length }} 个模型</span>
          </div>
          <div class="ledger">
            <div v-for="m in modelStats" :key="m.model" class="row">
              <div class="gut"></div>
              <div class="main">
                <span class="nm" :title="m.model">{{ m.model }}</span>
                <span class="sub">
                  {{ fmtNum(m.requests) }} 次<span class="sep">·</span>命中 {{ fmtPct(m.hitRate) }}
                  <template v-if="showCost">
                    <span class="sep">·</span><span class="est" :title="'费用是按 pricing.json 单价估算的，token 才是实际用量'">≈¥{{ fmtCost(m.cost) }}</span>
                  </template>
                </span>
              </div>
              <!-- token 是实际用量，放右列做主角；费用只是估算，退到副行 -->
              <div class="end">
                <b class="tok">{{ fmtNum(m.input + m.read + m.write + m.output) }}<span class="u">tok</span></b>
                <span class="share">{{ pctOf(m.input + m.read + m.write + m.output, modelTokTotal) }}</span>
              </div>
            </div>
          </div>
        </section>
        <section v-else class="slab" style="--i: 3">
          <div class="empty-tip">还没有按模型数据，服务跑起来后这里展示各模型用量。</div>
        </section>

        <!-- 按服务 / 按账号：同一套账本行 -->
        <section v-if="isAllScope(selected) && breakdownRows.length" class="slab svc-stats-card" style="--i: 4">
          <div class="slab-h">
            <span class="t">{{ rangeLabel }}{{ accountMode ? "按账号" : "按服务" }}</span>
            <span class="m" :title="accountMode ? '按参与账号合计（每个账号一行，记录只计一次）' : '按服务合计（每条记录只计一次）'">共 {{ fmtNum(breakdownTotal) }} 次</span>
          </div>
          <div class="ledger">
            <!-- 聚合视图：聚合单位是账号，同一入口下的账号各一行 -->
            <template v-if="accountMode">
              <div v-for="a in accountStats" :key="a.account" class="row">
                <div class="gut"></div>
                <div class="main">
                  <span class="nm" :title="a.accountName">{{ a.accountName }}</span>
                  <span class="sub">
                    {{ fmtNum(a.requests) }} 次
                    <template v-if="a.errors > 0"><span class="sep">·</span><span class="seg-txt err">{{ fmtNum(a.errors) }} 错</span></template>
                    <span class="sep">·</span>{{ fmtNum(a.input + a.read + a.write + a.output) }} tok
                    <span class="sep">·</span>命中 {{ fmtPct(a.hitRate) }}
                    <template v-if="a.avgDurationMs"><span class="sep">·</span>{{ fmtMs(a.avgDurationMs) }}</template>
                  </span>
                </div>
                <div class="end">
                  <b v-if="showCost">¥{{ fmtCost(a.cost) }}</b>
                  <span class="s">{{ pctOf(a.input + a.read + a.write + a.output, breakdownTokTotal) }}</span>
                </div>
              </div>
            </template>
            <template v-else>
              <!-- 按服务：入口（聚合）与直连服务同为普通行，不再有父子/子集标注 -->
              <div v-for="s in serviceRows" :key="s.service" class="row">
                <!-- 竖脊上的点只表达一件事：这一行现在是否在跑 -->
                <div class="gut"><span class="dot" :class="rowDot(s)"></span></div>
                <div class="main">
                  <span class="nm" :title="s.attr.tip">
                    {{ s.service }}
                    <span v-if="s.attr.kind === 'service'" class="port" title="监听端口">:{{ s.attr.port }}</span>
                    <span v-else-if="s.attr.kind === 'account'" class="tag" title="账号直达：没有独立监听端口，经聚合入口直转">直达</span>
                    <span v-else class="tag" title="该服务已从配置中移除，历史记录保留原名">历史</span>
                  </span>
                  <span class="sub">
                    {{ fmtNum(s.requests) }} 次
                    <template v-if="s.errors > 0"><span class="sep">·</span><span class="seg-txt err">{{ fmtNum(s.errors) }} 错</span></template>
                    <span class="sep">·</span>{{ fmtNum(s.input + s.read + s.write + s.output) }} tok
                    <span class="sep">·</span>命中 {{ fmtPct(s.hitRate) }}
                    <template v-if="s.avgDurationMs"><span class="sep">·</span>{{ fmtMs(s.avgDurationMs) }}</template>
                  </span>
                </div>
                <div class="end">
                  <b v-if="showCost">¥{{ fmtCost(s.cost) }}</b>
                  <span class="s">{{ pctOf(s.input + s.read + s.write + s.output, breakdownTokTotal) }}</span>
                </div>
              </div>
            </template>
          </div>
        </section>

        <!-- 实时调用：标题行带绿点，正文是无表头定宽表 -->
        <section v-if="liveFeed.length || anyRunning || entryRunning" class="slab live-card" style="--i: 5">
          <div class="slab-h">
            <span class="t"><span class="live-dot"></span>实时调用</span>
            <span class="m">{{ liveSum }}</span>
          </div>
          <ActivityBars :records="livePool" :height="26" show-axis show-legend />
          <div class="live-feed">
            <!-- 无表头 9 列定宽表：行内不再带「读/未/写/出」前缀字，
                 列义由 sr-only 表头 + 列色表达，宽度省下来给数字本身。
                 错误行合并 token 四列内联显示原因（不悬停也可读）。 -->
            <table class="lf-grid">
              <colgroup>
                <col class="c-t" /><col class="c-s" /><col class="c-rd" /><col class="c-ms" /><col class="c-wr" /><col class="c-ou" /><col class="c-du" /><col class="c-sp" /><col class="c-h" />
              </colgroup>
              <thead class="sr-only">
                <tr>
                  <th scope="col">时间</th><th scope="col">服务</th><th scope="col">缓存读</th>
                  <th scope="col">未命中输入</th><th scope="col">缓存写入</th><th scope="col">输出</th>
                  <th scope="col">耗时</th><th scope="col">速度</th><th scope="col">命中率</th>
                </tr>
              </thead>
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
                  <td class="rd">{{ fmtNum(r.cacheRead) }}</td>
                  <td class="ms">{{ fmtNum(r.miss) }}</td>
                  <td class="wr">{{ r.cacheWrite > 0 ? fmtNum(r.cacheWrite) : "" }}</td>
                  <td class="ou">{{ fmtNum(r.output) }}</td>
                  <td class="du">{{ r.duration > 0 ? fmtMs(r.duration) : "—" }}</td>
                  <td class="sp">{{ r.speed > 0 ? fmtSpeed(r.speed) : "—" }}</td>
                  <td class="h" :class="r.hitCls">{{ r.hitPct + "%" }}</td>
                </template>
              </tr>
            </table>
          </div>
        </section>

</template>

<script setup lang="ts">
//  统计页视图：从 PanelApp 零行为变更迁出。
// 统计数据与轮询来自 stores/stats；服务运行态来自 stores/services。
import { computed, onUnmounted, ref } from "vue";
import { api, fmtCost, fmtNum, fmtPct } from "../api";
import { hitTier, todayLiveRecords } from "../format";
import { cfg, selected } from "../stores/config";
import {
  anyRunning,
  entryDisplayName,
  entryPortLive,
  entryRunning,
  runningMap,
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
  customRange,
  presetKey,
  resetRange,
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
import TrendChart from "../components/TrendChart.vue";
import ModelShare from "../components/ModelShare.vue";
import QuotaCard from "../components/QuotaCard.vue";
import SelectBox from "../components/SelectBox.vue";
import ActivityBars from "../components/ActivityBars.vue";

const chartHeight = ref(188);
function sizeChart() { chartHeight.value = Math.min(260, Math.max(125, Math.round(window.innerHeight * .25))); }
sizeChart();
window.addEventListener("resize", sizeChart);
onUnmounted(() => window.removeEventListener("resize", sizeChart));
const quotaOpen = ref(localStorage.getItem("o2a.quota.collapsed") !== "1");
const quotaSummary = computed(() => {
  const snapshots = quotaSnapshots.value;
  const values = snapshots.flatMap(s => (s.windows || []).map((w: {pct:number|null}) => w.pct)).filter(Number.isFinite);
  const summary = values.length ? "最高已用 " + Math.round(Math.max(...values)) + "%" : "查看详情";
  return snapshots.some(s => s.stale) ? summary + " · 可能滞后" : summary;
});
function toggleQuota() {
  quotaOpen.value = !quotaOpen.value;
  localStorage.setItem("o2a.quota.collapsed", quotaOpen.value ? "0" : "1");
}
const highlight = ref("");
const quotaRefreshing = ref(false);

/** 统计读取失败时给一条自救路径：直接打开 config.json 改 cache_stats_enabled。 */
async function openConfigFile() {
  try {
    await api.openConfigFile();
  } catch {
    /* 浏览器 dev 态无 Tauri 时不弹错 */
  }
}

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
  return Number(o?.input || 0) + Number(o?.read || 0) + Number(o?.write || 0) + Number(o?.output || 0);
}

// 当前所选区间是否属于历史/自定义（今日之外）。历史/自定义时顶部 KPI 行
// 切到所选区间汇总，让日期筛选的作用范围覆盖整页统计，而非只影响图表。
const isHistoricalRange = computed(
  () => range.value === "custom" || ["yesterday", "week", "lastweek", "month", "lastmonth"].includes(range.value)
);
// 今日/当前区间为空但库里还有旧记录：提示条与图表区并列显示，不互相顶掉
const showHistHint = computed(
  () => kpiMain.value.requests === 0 && !!stats.hasOlderData && !isHistoricalRange.value
);

// 「查看历史」：展开日历并把它滚进视野
function toggleCalendar() {
  calOpen.value = !calOpen.value;
  if (calOpen.value) statsTools.value?.closest("main")?.scrollTo({top:0});
}
const statsTools = ref<HTMLElement | null>(null);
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
// 手选区间（不含近7天/近30天这类预设）：控件行据此露出「重置」
const manualRange = computed(() => !!customRange.value && !presetKey.value);

// 「全部」视图：按服务汇总（后端 byService）；「聚合」视图：聚合单位是账号
// （后端 byAccount，名称已按 config.json 的 accounts 解析好）。
const serviceStats = computed(() => stats.byService || []);
// 行首归因在渲染前算好（三态：服务端口 / 账号直达 / 已移除的历史服务）
const serviceRows = computed(() =>
  (serviceStats.value as any[]).map((s: any) => ({ ...s, attr: svcAttribution(s.service) }))
);
// 账本行左侧的圆点：服务在跑就是绿点，没跑是灰点。账号行没有运行态，不画点。
function rowDot(s: any): string {
  const name = String(s.service || "");
  if (name === entryDisplayName.value) return entryRunning.value ? "on" : "";
  const svc = (serviceList.value as any[]).find(
    (x: any) => (x.comment || x.id) === name || x.id === name
  );
  if (!svc) return "";
  return runningMap.value[svc.id || svc.comment] ? "on" : "";
}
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

// 账本行右侧的占比：分母是该板块自身合计（模型板块对模型总额，服务板块对服务总额）。
// 无数据时给「—」而不是 0.0%，后者会让人以为有量但极小。
const modelTokTotal = computed(() =>
  modelStats.value.reduce((a: number, m: any) => a + Number(m.input || 0) + Number(m.read || 0) + Number(m.write || 0) + Number(m.output || 0), 0)
);
const breakdownTokTotal = computed(() =>
  (breakdownRows.value as any[]).reduce((a: number, r: any) => a + Number(r.input || 0) + Number(r.read || 0) + Number(r.write || 0) + Number(r.output || 0), 0)
);
function pctOf(v: number, total: number): string {
  if (!total) return "—";
  return ((v / total) * 100).toFixed(1) + "%";
}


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
    requests: s.map((x: any) => Number(x.requests || 0)),
    // 缺值必须是 null（断线），不能落成 0：没数据 ≠ 命中率为 0
    hit: s.map((x: any) =>
      x.hitRate == null || !Number.isFinite(Number(x.hitRate)) ? null : Number(x.hitRate)
    ),
  };
});

const chartLabels = computed(() => chartData.value.labels);
const chartInput = computed(() => chartData.value.input);
const chartRead = computed(() => chartData.value.read);
const chartOutput = computed(() => chartData.value.output);
const chartRequests = computed(() => chartData.value.requests);
const chartHit = computed(() => chartData.value.hit);

// 逐分钟视图里最后一桶通常还没走完（当分钟尚未出账），标成「待结算」，
// 让曲线不要把半截数字画成真实下探。
const chartPending = computed(
  () => seriesKind.value === "minute" && range.value === "today" && chartLabels.value.length > 1
);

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
/* 额度区：帐目式两行制（名称 + 来源 tag / 数值 + 4px 进度条 / 底部 mono 小字）。
   不再用 260px 起的自适应网格——430px 宽下面它只会折成一列，白白多一层间距。 */
.quota-grid { display: flex; flex-direction: column; gap: 10px; }
.quota-grid-item { display: flex; flex-direction: column; gap: 3px; }
.quota-account {
  font-size: var(--fs-label); color: var(--txt-2); font-weight: 600;
  display: flex; align-items: center; gap: 6px;
}
.quota-empty {
  padding: 10px 0; font-size: var(--fs-body); color: var(--txt-3);
}

/* slab-h 右侧的操作组：文字按钮退成 mono 小字，和英文小标同一档 */
.slab-h .m { display: inline-flex; align-items: center; gap: 6px; }
.slab-h .icon-btn { width: 22px; height: 22px; min-width: 22px; }
/* 按模型行：token 是实际用量，右列放大加粗做主角；
   费用只是按单价估算，压到副行的灰色小字里 */
.model-stats-card .end { align-items: center; }
.model-stats-card .end .tok {
  font-size: var(--fs-title); font-weight: 700; color: var(--txt);
  letter-spacing: -0.01em;
}
.model-stats-card .end .tok .u {
  margin-left: 2px; font-size: var(--fs-fine); font-weight: 600;
  color: var(--txt-3); letter-spacing: 0;
}
/* 占比做成小徽标：跟端口徽章同一套（--acc-2 底 + --acc 字），一眼看见谁占大头 */
.model-stats-card .end .share {
  /* 定宽 + 居中：占比从 9.1% 到 100.0% 字数不同，不定宽的话上面 tok 的右边缘会歪 */
  display: inline-flex; align-items: center; justify-content: center;
  min-width: 42px;
  padding: 1px 4px; border-radius: var(--r-xs);
  background: var(--acc-2); color: var(--acc);
  font-size: var(--fs-fine); font-weight: 600;
}
.model-stats-card .sub .est { color: var(--txt-3); }
.chart-ctl { display: flex; align-items: center; gap: 6px; flex-wrap: nowrap; margin-bottom: 2px; }
.chart-ctl .sb { width: 84px; flex: none; }
/* 区间框要放得下「11-09 ~ 11-11」这种自定义日期，模型框保持窄的 */
.chart-ctl .sb.sb-range { width: 112px; }
.chart-ctl .icon-btn { width: 30px; height: 30px; min-width: 30px; flex: none; }

/* 「重置」只在手选区间生效时出现：跟日历按钮同高同圆角，但更轻，
   免得和「收起」的高亮状态抢视觉 */
.chart-ctl .reset-btn { padding: 0 8px; color: var(--txt-3); }
.chart-ctl .reset-btn:hover { color: var(--txt); }

/* 首启引导：.band.info 已经是通用结构，这里只压一下动作区 */
.guide .acts { flex-direction: column; align-items: stretch; gap: 4px; }
.guide .acts .btn { flex: none; }

/* 错误态用量：只给一条 3px 的左侧红脊，不再整块染红底 */
.seg-txt.err { color: var(--err); }

/* 旧标记兼容（模板迁移期间可能仍有引用） */
.note-sep { margin: 0 5px; color: var(--line-2); }
.svc-port {
  margin-left: 4px;
  font-family: var(--font-mono);
  font-size: var(--fs-fine);
  color: var(--txt-3);
  font-variant-numeric: tabular-nums;
}
@media (max-height: 660px) {
  .quota-grid { gap: 7px; }
}

.stats-tools, .stats-calendar, .quota-slab { grid-column:1/-1; }
.stats-tools { position:sticky; top:-12px; z-index:5; background:var(--ink-0); padding:12px 0 6px; margin:-12px 0 0; }
.stats-tools .sb:not(.sb-range) { flex:1; min-width:0; }
.stats-tools .chart-ctl { max-width:625px; margin:0; }
.stats-calendar, .quota-grid { animation:panel-in .2s ease-out; }
.kpi-slab { padding:10px 0 12px; }
.kpi-slab .big { font-family:var(--font-ui); font-size:clamp(27px,4.6vh,40px); letter-spacing:-1.3px; }
.kpi-main .big span { color:var(--txt-2); }
.kpi-side .kv { display:flex; flex-direction:column-reverse; gap:2px; }
.kpi-side b { font:650 clamp(13px,2vh,18px)/1.3 var(--font-ui); font-variant-numeric:tabular-nums; }
.kpi-side .kv span { color:var(--txt-2); font-size:var(--fs-label); }
.kpi-slab .meter { height:8px; border-radius:5px; margin:14px 0 8px; }
.meter i { transition:width .32s var(--ease-sw),opacity .18s; }
.meter i.muted { opacity:.2; }
.legend > div { border-radius:5px; padding:3px 0; transition:background .15s; }
.legend > div:hover { background:var(--hover-strong); }
.legend .v b { font-family:var(--font-ui); font-size:var(--fs-body); }
.cfoot { display:flex; flex-wrap:wrap; gap:3px 6px; margin-top:6px; line-height:1.55; }
.kpi-slab .cfoot span { white-space:normal; }
.slab-h .t { font-size:var(--fs-title); }
.quota-slab { padding:5px 0; border:0; }
.quota-slab .slab-h { align-items:center; margin-bottom:3px; }
.quota-toggle { display:flex; align-items:center; gap:6px; }
.quota-toggle:hover { color:var(--acc); }
.quota-toggle svg { transition:transform .18s; }
.quota-toggle[aria-expanded=true] svg { transform:rotate(180deg); }
.quota-slab :deep(.quota-card) { display:grid; grid-template-columns:repeat(auto-fit,minmax(min(180px,100%),1fr)); gap:7px 14px; }
.quota-slab :deep(.quota-head), .quota-slab :deep(.quota-plan) { grid-column:1/-1; flex-wrap:wrap; overflow-wrap:anywhere; }
.quota-slab :deep(.quota-row) { flex-wrap:wrap; gap:2px 4px; }
.quota-slab :deep(.quota-val) { font-family:var(--font-ui); overflow-wrap:anywhere; }
.quota-slab :deep(.quota-sub) { font-family:var(--font-ui); }
.quota-slab :deep(.quota-window) { min-width:0; }
.chart-slab { margin:10px 0; padding:11px; border-radius:12px; border:1px solid var(--line); background:linear-gradient(165deg,color-mix(in srgb,var(--acc) 9%,transparent),var(--ink-1)); }
.chart-slab .slab-h { margin-bottom:10px; }
.chart-slab .cfoot { white-space:normal; }
@media(max-height:640px) {
  .kpi-slab { padding:5px 0; }
  .kpi-slab .meter { margin:7px 0 4px; }
  .quota-slab { padding:6px 0; }
  .chart-slab { margin:5px 0; }
}
</style>
