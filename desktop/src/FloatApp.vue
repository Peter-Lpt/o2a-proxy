<template>
  <div class="float" :class="{ on: anyActive }" data-tauri-drag-region="deep">
    <div class="head">
      <span class="hdot" :class="[dotFill, dotRing]" :title="headDotTitle"></span>
      <!-- 全平台统一：单悬浮窗，下拉在窗口内直接切换服务（保持打开） -->
      <div class="svc-sel" data-tauri-drag-region="false" title="切换服务（窗口内直接切换）">
        <SelectBox embedded v-model="selValue" :options="floatOptions" size="sm" placeholder="全部" />
      </div>
      <div class="runbar" :title="barTitle">
        <span v-for="c in barCells" :key="c.name" class="cell" :class="{ running: c.running, busy: c.busy, cur: c.current }"></span>
        <span v-if="barMore" class="more">+{{ barMore }}</span>
      </div>
      <button class="x" title="打开主面板" data-tauri-drag-region="false" @click="openPanel"><Icon name="panel" :size="12" /></button>
      <button class="x" title="关闭悬浮看板" data-tauri-drag-region="false" @click="closeFloat"><Icon name="x" :size="12" /></button>
    </div>

    <!-- 近5min 为主信息：大数 + 活动时间轴；今日总览一行（只留总量+命中）放在活动条下方、表格上方 -->
    <div class="hero">
      <div class="hero-main">
        <div class="hero-total">
          <b class="hero-num">{{ fmtNum(min1.total) }}</b>
          <span class="hero-unit">tok</span>
          <span class="hero-cap">近 5 分钟</span>
        </div>
        <div class="hero-hit">
          <b class="hero-num" :class="minHitCls">{{ min1.requests ? fmtPct(min1.hitRate) : "—" }}</b>
          <span class="hero-cap">命中</span>
        </div>
      </div>
      <ActivityBars v-if="liveFeed.length" :records="records" :height="barHeight" show-axis />
      <!-- 活动条下方一行：左=近5min 锚点，右=今日总览（靠右对齐） -->
      <div v-if="liveFeed.length" class="bars-foot">
        <span class="mini-line">{{ min1.requests }} 请求 · 输出 {{ fmtNum(min1.tokens) }}</span>
        <span class="today-line"><span class="today-pre">今日 </span>{{ fmtNum(today.total) }} tok · 命中 <b :class="todayHitCls">{{ fmtPct(today.hitRate) }}</b></span>
      </div>
    </div>

    <div class="feed-wrap" data-tauri-drag-region="false">
      <div class="feed">
        <div v-if="!liveFeed.length" class="empty">
          <span class="pulse"><i></i><i></i><i></i><i></i><i></i></span>
          <b>{{ dotFill === "off" ? "服务未启动" : "等待请求" }}</b>
          <span>今日 {{ fmtNum(today.total) }} Token · 暂无实时记录</span>
        </div>
        <table v-else class="lf-grid lf-float">
          <colgroup>
            <col class="c-t" /><col class="c-s" /><col class="c-rd" /><col class="c-ms" /><col class="c-wr" /><col class="c-ou" /><col class="c-du" /><col class="c-h" />
          </colgroup>
          <thead class="sr-only">
            <tr>
              <th scope="col">时间</th><th scope="col">服务</th><th scope="col">缓存读</th>
              <th scope="col">未命中输入</th><th scope="col">缓存写入</th><th scope="col">输出</th>
              <th scope="col">耗时</th><th scope="col">命中率</th>
            </tr>
          </thead>
          <tr v-for="(r, i) in liveFeed" :key="r.key" :class="{ err: r.isErr, flash: i === 0 }" :title="r.isErr ? r.err : `总 ${fmtNum(r.cacheRead + r.miss + r.cacheWrite + r.output)} tok · 耗时 ${r.duration > 0 ? fmtDur(r.duration) : '—'} · ${r.speed > 0 ? fmtSpeed(r.speed) : '—'}`">
            <td class="t">{{ r.time }}</td>
            <td class="svc">{{ r.label }}</td>
            <template v-if="r.isErr">
              <td class="emsg" colspan="4">{{ r.err }}</td>
              <td class="du">{{ r.duration > 0 ? fmtDur(r.duration) : "" }}</td>
              <td class="h hb">✗</td>
            </template>
            <template v-else>
              <td class="rd" title="缓存读">{{ fmtNum(r.cacheRead) }}</td>
              <td class="ms" title="未命中输入">{{ fmtNum(r.miss) }}</td>
              <td class="wr" :title="r.cacheWrite > 0 ? '缓存写入' : ''">{{ r.cacheWrite > 0 ? fmtNum(r.cacheWrite) : "" }}</td>
              <td class="ou" title="输出">{{ fmtNum(r.output) }}</td>
              <td class="du" title="生成速度">{{ r.speed > 0 ? fmtSpeed(r.speed) : "—" }}</td>
              <td class="h" :class="r.hitCls" title="缓存命中率">{{ r.hitPct + "%" }}</td>
            </template>
          </tr>
        </table>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { emit, listen } from "./transport";
import { api, fmtNum, fmtPct } from "./api";
import { hitTier, todayLiveRecords } from "./format";
import Icon from "./components/Icon.vue";
import ActivityBars from "./components/ActivityBars.vue";
import SelectBox from "./components/SelectBox.vue";
import { entryDisplayName, entryServiceId } from "./stores/services";
import { applyTheme, getTheme, watchSystemTheme, type Theme } from "./theme";

const status = ref<any>({ services: [] });
const records = ref<any[]>([]);
const theme = ref<Theme>(getTheme());
let timers: any[] = [];
let resizeTimer: any = null;

// 初始服务从 URL 解析（#/float?service=xxx；共享窗口初始为全部）；
// 由 Rust 发 float-switch 事件在共享窗口内切换服务。
const floatService = ref<string>(
  (() => {
    const m = (window.location.hash || "").match(/[?&]service=([^&]+)/);
    return m ? decodeURIComponent(m[1]) : "";
  })()
);
// 与 Rust 端窗口 label 一致（统一为 float），由创建时 URL 参数传入，
// 用于过滤各自窗口的事件。
const floatLabel = (() => {
  const m = (window.location.hash || "").match(/[?&]label=([^&]+)/);
  return m ? decodeURIComponent(m[1]) : "float";
})();
// 可见性守卫：隐藏时暂停轮询（Rust 发 float-visible 事件 + document.hidden 双保险）
const floatVisible = ref(!document.hidden);
const cleanups: Array<() => void> = [];
let disposed = false;
function subscribe<T>(event: string, handler: (e: { payload: T }) => void) {
  listen<T>(event, handler).then(stop => {
    if (disposed) stop();
    else cleanups.push(stop);
  }).catch(() => {});
}

function onFloatVisible(visible: boolean) {
  const was = floatVisible.value;
  floatVisible.value = visible;
  if (visible && !was) {
    refresh();
    scheduleFit(900);
  }
}

// 全平台统一：单共享悬浮窗，标题栏下拉在窗口内直接切换服务（保持打开，不先关再开）。
const selValue = ref(floatService.value);
watch(floatService, (v) => {
  selValue.value = v;
});
// 切换服务：纯切换语义（选不同服务保持打开只换内容；选当前服务无操作），
// 本地立即更新并刷新（Rust float-switch 事件兜底同步）
watch(selValue, async (v) => {
  if (v === floatService.value) return;
  try {
    await api.toggleFloatFor(v);
    floatService.value = v;
    refresh();
  } catch (_) {
    selValue.value = floatService.value; // 失败回弹
  }
});
// 聚合（统一入口）作为可观测目标：记录按真实服务记账（service = 入口服务本身），
// 观测量 = 入口名下各账号的合集。显示名跟随入口服务的 comment，默认「聚合」。
const ENTRY_NAME = entryDisplayName;
// 账号 id → 显示名（status 里带一份轻量映射；id→name → 回退原值）
const accountMap = computed(() => {
  const m = new Map<string, string>();
  for (const a of status.value.accounts || []) m.set(String(a.id || ""), String(a.name || a.id || ""));
  return m;
});
function acctName(id: unknown): string {
  const k = String(id || "");
  return k ? accountMap.value.get(k) || k : "";
}
/** 行首标签：全部/聚合看账号（聚合单位=账号），单服务视图看服务名。 */
const labelIsAccount = computed(() => !floatService.value || floatService.value === ENTRY_NAME.value);
const floatOptions = computed(() => {
  const entry = (status.value.services || []).find((s: any) => s.isEntry);
  return [
    { value: "", label: "全部" },
    ...(entry
      ? [{ value: ENTRY_NAME.value, label: ENTRY_NAME.value }]
      : []),
    ...(status.value.services || [])
      .filter((s: any) => !s.isEntry)
      .map((s: any) => ({
        value: s.name,
        label: s.name,
      })),
  ];
});

// 服务状态文案（运行条 tooltip 用）：灰=未启动，绿=已启动无请求，琥珀=有请求未结束
function svcStateTxt(s: any): string {
  if (!s.running) return "未启动";
  return s.task?.active ? "有请求处理中" : "已启动";
}

// 全局：任一服务有请求未结束（驱动窗口边框与「全部」视图圆点）
const anyActive = computed(() =>
  (status.value.services || []).some((s: any) => s.task?.active)
);
const anyRunning = computed(() => (status.value.services || []).some((s: any) => s.running));

// 圆点填充（当前视图，语义对齐 task.active=有请求未结束）：
// 灰=未启动，绿=已启动无请求，琥珀=有请求未结束
const dotFill = computed<"off" | "ready" | "busy">(() => {
  const svc = floatService.value;
  if (!svc) {
    if (anyActive.value) return "busy";
    return anyRunning.value ? "ready" : "off";
  }
  const cur = (status.value.services || []).find((x: any) => x.name === svc);
  if (!cur?.running) return "off";
  return cur.task?.active ? "busy" : "ready";
});
// 圆点色环（仅单服务视图）：其他服务已启动=绿环，其中有请求未结束=琥珀环
const dotRing = computed<"" | "run" | "busy">(() => {
  const svc = floatService.value;
  if (!svc) return "";
  const others = (status.value.services || []).filter((x: any) => x.name !== svc && x.running);
  if (!others.length) return "";
  return others.some((x: any) => x.task?.active) ? "busy" : "run";
});
const headDotTitle = computed(() => {
  const name = floatService.value || "全部";
  const fillTxt =
    dotFill.value === "busy" ? "有请求处理中" : dotFill.value === "ready" ? "已启动" : "未启动";
  const ringTxt =
    dotRing.value === "busy"
      ? "；其他服务有请求处理中"
      : dotRing.value === "run"
        ? "；其他服务已启动"
        : "";
  return `${name}：${fillTxt}${ringTxt}`;
});

// 运行条：每格=一个服务（固定配置顺序，与下拉/面板标签一致），替代原端口文本
const BAR_MAX = 8;
const barCells = computed(() =>
  (status.value.services || []).slice(0, BAR_MAX).map((s: any) => ({
    name: s.name,
    running: !!s.running,
    busy: !!s.task?.active,
    current: !!floatService.value && s.name === floatService.value,
  }))
);
const barMore = computed(() => Math.max(0, (status.value.services || []).length - BAR_MAX));
const barTitle = computed(() =>
  (status.value.services || [])
    .map((s: any) => `${s.name} :${s.port} · ${svcStateTxt(s)}`)
    .join("\n")
);
const now1min = computed(() => {
  const cutoff = Date.now() - 300_000;
  return (records.value || []).filter((r: any) => {
    const ts = new Date(String(r.timestamp || "").replace("T", " ")).getTime();
    return !isNaN(ts) && ts >= cutoff;
  });
});

const min1 = computed(() => {
  const list = now1min.value;
  let input = 0, read = 0, write = 0, output = 0;
  list.forEach((r: any) => {
    input += Number(r.input_tokens || 0);
    read += Number(r.cache_read_tokens || 0);
    write += Number(r.cache_creation_tokens || 0);
    output += Number(r.output_tokens || 0);
  });
  const denom = read + input;
  return {
    requests: list.length,
    tokens: output,
    // 与今日 hero 同口径：未命中(input) + 命中(read) + 缓存写(write) + 输出(output)
    total: input + read + write + output,
    hitRate: denom > 0 ? read / denom : 0,
  };
});

// 今日总览（与主面板 hero 同一口径：总消耗 = 未命中 + 命中 + 缓存写 + 输出）。
// 数据来自 getStats(service,"today") 轮询；服务作用域与 getLive 一致。
const statsToday = ref<any>(null);
const today = computed(() => {
  const a = statsToday.value || {};
  // 悬浮窗今日只展示「总量 + 命中率」一行；口径与主面板 hero 一致：
  // 总消耗 = 未命中(input) + 命中(read) + 缓存写(write) + 输出(output)
  const total = Number(a.input || 0) + Number(a.read || 0) + Number(a.write || 0) + Number(a.output || 0);
  return {
    total,
    hitRate: a.hitRate != null ? Number(a.hitRate) : 0,
  };
});
const minHitCls = computed(() => hitTier(min1.value.hitRate, false));
const todayHitCls = computed(() => (statsToday.value ? hitTier(today.value.hitRate, false) : "bad"));

function fmtDur(ms: number): string {
  if (!ms || ms <= 0) return "";
  return ms >= 10000 ? (ms / 1000).toFixed(0) + "s" : (ms / 1000).toFixed(1) + "s";
}

function fmtSpeed(s: number): string {
  if (!s || isNaN(s) || s <= 0) return "";
  return s >= 1000 ? (s / 1000).toFixed(1) + "k/s" : s.toFixed(0) + "/s";
}

// 严格按当天 + 完整时间戳倒序（最新在前）：跨天残留的旧记录不展示，
// 时间列因此恒为 HH:mm:ss，不会被误读成当天时刻。
const liveFeed = computed(() =>
  todayLiveRecords(records.value, 24).map((r: any) => {
    const rate = Number(r.cache_hit_rate || 0);
    const isErr = !!r.error || r.status === "error";
    const ts = String(r.timestamp || "");
    // key 必须唯一：同秒内多条记录（如同秒重复报错）若 key 相同，
    // Vue 的 keyed diff 会丢映射，节点会被钉在旧位置不再移动。
    return {
      key: `${ts}_${r.service}_${r.input_tokens}_${r.cache_read_tokens}_${r.cache_write_tokens}_${r.output_tokens}_${r.duration_ms}_${r.error || ""}`,
      time: ts.slice(11, 19),
      label: labelIsAccount.value ? acctName(r.account) || r.service || "" : r.service || "",
      cacheRead: Number(r.cache_read_tokens || 0),
      miss: Number(r.input_tokens || 0),
      cacheWrite: Number(r.cache_write_tokens || 0),
      output: Number(r.output_tokens || 0),
      hitPct: (rate * 100).toFixed(0),
      hitCls: hitTier(rate, true),
      isErr,
      err: isErr ? String(r.error || r.status || "error") : "",
      duration: Number(r.duration_ms || 0),
      speed: Number(r.output_tokens_per_sec || 0),
    };
  })
);

async function refresh() {
  try {
    status.value = await api.getStatus();
    // 今日总览与实时列表同一服务作用域：全部=空串，聚合=入口 id，单服务=显示名
    const scope = !floatService.value
      ? ""
      : floatService.value === ENTRY_NAME.value
        ? entryServiceId.value
        : floatService.value;
    try {
      statsToday.value = (await api.getStats(scope, "today"))?.today || null;
    } catch (_) {
      statsToday.value = null;
    }
    if (floatService.value === ENTRY_NAME.value) {
      // 聚合视图：经入口的流量就记在入口服务名下（service=聚合 / service_id=svc-entry），
      // 所以按入口服务 id 取数即可；过滤由后端在「截断最近 80 条之前」完成 ——
      // 入口流量稀疏时，若先取全量再在前端过滤，这些记录会被更新的直连记录挤出窗口。
      const d = await api.getLive(entryServiceId.value);
      records.value = d?.records || [];
    } else {
      const d = await api.getLive(floatService.value);
      records.value = d?.records || [];
    }
  } catch (e) {
    records.value = [];
  }
}

// 关闭本悬浮窗（隐藏共享窗口）
async function closeFloat() {
  try {
    await api.toggleFloatFor(floatService.value);
  } catch (_) {}
}

// 打开主面板（隐藏时唤出）
function openPanel() {
  api.togglePanel().catch(() => {});
}

function onStorage() {
  theme.value = applyTheme();
}

function onVisibility() {
  onFloatVisible(!document.hidden);
}

// 记忆悬浮窗尺寸：用户缩放后写入 localStorage，下次启动恢复
const barHeight = ref(window.innerHeight <= 190 ? 22 : 40);
function onWinResize() {
  barHeight.value = window.innerHeight <= 190 ? 22 : 40;
  if (!autoFitting) lastUserResize = Date.now();
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => {
    try {
      localStorage.setItem(
        "o2a-float-size",
        JSON.stringify({ w: window.innerWidth, h: window.innerHeight })
      );
    } catch (_) {}
  }, 400);
}
function restoreFloatSize() {
  try {
    const saved = JSON.parse(localStorage.getItem("o2a-float-size") || "null");
    if (saved && saved.w > 0 && saved.h > 0) {
      api.setFloatSize(Number(saved.w), Number(saved.h)).catch(() => {});
    }
  } catch (_) {}
}

// —— 内容自适应高度：feed 行少时窗口下方大片空白，自动收缩到内容高（只缩不涨）。
// 用户手动拖拽后 5s 内不抢高度；自身 set_size 触发的 resize 不算手动。
let autoFitting = false;
let lastUserResize = 0;
let fitTimer: any = null;
function scheduleFit(delay = 700) {
  clearTimeout(fitTimer);
  fitTimer = setTimeout(fitToContent, delay);
}
function fitToContent() {
  if (autoFitting || document.hidden || !floatVisible.value) return;
  if (Date.now() - lastUserResize < 5000) return;
  const root = document.querySelector(".float");
  const head = root?.querySelector(".head") as HTMLElement | null;
  const hero = root?.querySelector(".hero") as HTMLElement | null;
  const feed = root?.querySelector(".feed") as HTMLElement | null;
  if (!head || !hero || !feed) return;
  // 26 = .float 上下 inset 12 + 边框/呼吸 14
  const need = Math.ceil(head.offsetHeight + hero.offsetHeight + feed.scrollHeight + 26);
  if (window.innerHeight - need > 40) {
    autoFitting = true;
    api.setFloatSize(window.innerWidth, Math.max(170, need)).catch(() => {});
    setTimeout(() => { autoFitting = false; }, 800);
  }
}

onMounted(() => {
  theme.value = applyTheme();
  window.addEventListener("storage", onStorage);
  document.addEventListener("visibilitychange", onVisibility);
  window.addEventListener("resize", onWinResize);
  restoreFloatSize();
  scheduleFit(1500);
  watch(records, () => scheduleFit());
  // 主题跨窗口同步：面板/悬浮窗任一侧切换，另一侧立即跟随
  subscribe<string>("o2a-theme", (e) => {
    const t = e.payload as Theme;
    if (t !== theme.value) {
      theme.value = t;
      applyTheme(t);
    }
  });
  cleanups.push(watchSystemTheme(() => {
    theme.value = applyTheme();
    emit("o2a-theme", theme.value).catch(() => {});
  }));
  subscribe<any>("float-visible", (e) => {
    const p = e.payload || {};
    if (p.label === floatLabel) onFloatVisible(!!p.visible);
  });
  // Windows 共享窗口：Rust 切换服务时更新并立即刷新数据（按 label 过滤）
  subscribe<any>("float-switch", (e) => {
    const p = e.payload || {};
    if (p.label !== floatLabel) return;
    if (typeof p.service === "string" && p.service !== floatService.value) {
      floatService.value = p.service;
      refresh();
    }
  });
  refresh();
  // 悬浮窗隐藏时暂停轮询，可见时才拉数据，避免空转；
  // 5s 一次：活动条/表格的刷新节奏放慢，减少无意义重绘
  timers.push(
    setInterval(() => {
      if (floatVisible.value) refresh();
    }, 5000)
  );
});
onUnmounted(() => {
  window.removeEventListener("storage", onStorage);
  document.removeEventListener("visibilitychange", onVisibility);
  window.removeEventListener("resize", onWinResize);
  clearTimeout(resizeTimer);
  clearTimeout(fitTimer);
  disposed = true;
  for (const stop of cleanups) stop();
  timers.forEach(clearInterval);
});
</script>

<style scoped>
* { margin: 0; padding: 0; box-sizing: border-box; }
.float {
  position: absolute;
  inset: 6px; /* 铺满窗口（留 6px 边距，保证 border 完整显示），随窗口缩放自适应 */
  border-radius: 14px; /* 与主面板 .popover 一致 */
  /* 不用 backdrop-filter：透明置顶窗口上每帧采样/模糊桌面是拖动卡顿主因，
     改用接近不透明的实色背景，保证拖动流畅 */
  background: var(--float-bg);
  border: 1px solid var(--glass-border);
  /* 不加 box-shadow：透明窗口的 CSS 阴影只能渲染在窗口内 6px 边距里，
     在 Windows WebView2 上会形成一圈半透明的"第二层边"（Mac WKWebView
     合成不明显）；悬浮窗不投真实阴影到桌面，去掉后与主面板一致 */
  overflow: hidden;
  font-family: -apple-system, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
  color: var(--txt);
  font-size: var(--fs-body);
  user-select: none;
  display: flex;
  flex-direction: column;
}
.float.on { border-color: color-mix(in srgb, var(--ok) 40%, transparent); }
.head { display: flex; align-items: center; gap: 6px; padding: 8px 10px 4px; flex: none; }
/* 头部状态点：填充=当前视图请求状态（灰=未启动 / 绿=已启动无请求 / 琥珀=有请求未结束），
   色环=单服务视图下其他服务的状态（绿=已启动 / 琥珀=有请求）；
   环与填充之间留 1px 浮窗底色间隙，同色时也能看出是环 */
.hdot {
  width: 9px; height: 9px; border-radius: 50%;
  background: var(--dot-idle);
  flex: none;
}
.hdot.ready { background: var(--ok); }
.hdot.busy { background: var(--warn); }
.hdot.ring-run { box-shadow: 0 0 0 1px var(--float-bg), 0 0 0 2.5px var(--ok); }
.hdot.ring-busy { box-shadow: 0 0 0 1px var(--float-bg), 0 0 0 2.5px var(--warn); }
/* 服务切换下拉：融入悬浮窗配色——按钮透明背景 + 浮窗同款边框（--glass-border），
   hover 轻亮；菜单用浮窗底色（--float-bg），避免与面板输入框风格割裂 */
.svc-sel { width: clamp(100px, 38%, 175px); min-width: 0; }
.svc-sel :deep(.sb) { min-width: 92px; }
.svc-sel :deep(.sb-btn) {
  background: transparent;
  border: 1px solid var(--glass-border);
  border-radius: 6px;
}
.svc-sel :deep(.sb-btn:hover),
.svc-sel :deep(.sb.open .sb-btn) {
  background: var(--hover-strong);
  border-color: var(--glass-border);
}
/* 运行条：每格=一个服务（固定配置顺序，与下拉/面板标签一致）；灰=未启动，
   绿=已启动无请求，琥珀=有请求未结束；当前服务在单服务视图下加高标记。
   状态用颜色表达就够——4px 高的小格子一闪一闪只会让人以为在抖动。 */
.runbar { display: flex; align-items: center; gap: 3px; flex: 1; min-width: 0; overflow: hidden; margin-left: 2px; }
.cell { width: 8px; height: 4px; border-radius: 2px; background: var(--dot-idle); flex: none; }
.cell.running { background: var(--ok); }
.cell.busy { background: var(--warn); }
.cell.cur { height: 8px; }
.more { font-size: var(--fs-fine); color: var(--txt-2); flex: none; }
.x {
  flex: none; width: 22px; height: 22px; border: none; border-radius: 5px;
  background: transparent; color: var(--txt-2); cursor: pointer; font-size: var(--fs-body); line-height: 1;
}
.x:hover { background: var(--hover-strong); color: var(--txt); }
/* 今日总览 hero（与主面板同一视觉语言） */
.hero { flex: none; padding: 6px 12px 5px; font-variant-numeric: tabular-nums; }
.hero-main { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; }
.hero-num {
  font-size: var(--fs-kpi); font-weight: 700; line-height: 1; letter-spacing: -0.025em;
  font-family: var(--font-ui);
}
.hero-num.good { color: var(--ok); }
.hero-num.mid { color: var(--warn); }
.hero-num.bad { color: var(--txt-3); }
.hero-unit { font-size: var(--fs-fine); color: var(--txt-3); margin-left: 4px; }
.hero-cap { font-size: var(--fs-fine); color: var(--txt-3); margin-left: 4px; }
.hero-hit { text-align: right; flex: none; }
/* 活动条下方脚注行：左近5min锚点、右今日总览（靠右） */
.bars-foot { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; margin-top: 3px; }
.mini-line { font-size: var(--fs-fine); color: var(--txt-3); white-space: nowrap; }
.today-line { font-size: var(--fs-fine); color: var(--txt-3); font-family: var(--font-mono); font-variant-numeric: tabular-nums; white-space: nowrap; }
.today-line b { font-weight: 600; }
.today-line b.good { color: var(--ok); }
.today-line b.mid { color: var(--warn); }
.today-line b.bad { color: var(--txt-3); }
.feed-wrap {
  position: relative;
  flex: 1 1 auto; min-height: 0;
  overflow: hidden;
  border-top: 1px solid var(--line);
  border-radius: 0 0 14px 14px;
}
.feed {
  height: 100%; overflow-y: auto;
  overflow-x: hidden;
  padding: 3px 10px 6px; font-size: var(--fs-label); font-variant-numeric: tabular-nums;
}
/* feed 表格样式走全局 .lf-grid（styles.css），这里只留容器与动效 */
@keyframes flash { 0% { background: color-mix(in srgb, var(--acc) 14%, transparent); } 100% { background: transparent; } }
@keyframes feed-in {
  from { opacity: 0; transform: translateY(3px); }
  to { opacity: 1; transform: translateY(0); }
}
.lf-grid.lf-float tr { animation: feed-in 0.25s ease-out; }
.lf-grid.lf-float tr.flash { animation: flash 1.2s ease-out, feed-in 0.25s ease-out; }
.empty {
  display:flex; flex-direction:column; align-items:center; justify-content:center;
  height:100%; gap:4px; color:var(--txt-2); font-size:var(--fs-label);
}
.empty b { color:var(--txt); font-size:var(--fs-body); }
.pulse { display:flex; gap:3px; height:22px; align-items:center; margin-bottom:3px; }
.pulse i { width:3px; height:6px; border-radius:2px; background:var(--acc); opacity:.55; }
.pulse i:nth-child(even) { height:13px; opacity:.75; }
.pulse i:nth-child(3) { height:21px; opacity:1; }
.float:has(.sb.open) :is(.hero,.feed-wrap) { visibility:hidden; }
.float:has(.empty) .hero { padding-bottom:10px; }
@media (max-height:200px) { .pulse { display:none; } }
::-webkit-scrollbar { width: 4px; }
::-webkit-scrollbar-thumb { background: var(--scrollbar); border-radius: 2px; }

/* ================= 窄窗口 / 矮窗口 =================
   Tauri 的真实下限是 min_inner_size(300, 170)（desktop/src-tauri/src/lib.rs），
   所以 434×234 不是保险值。这里的原则是：不折行、不删格、不截断数值，
   只收列宽 / 间距 / 内边距并降一档字号——折成两行会让同高度可见的请求数变少。
   媒体查询按视口宽度写，Tauri 里视口 = 窗口逻辑尺寸，1:1 对应。 */
@media (max-width: 399px) {
  .head { gap: 5px; padding: 6px 8px 4px; }
  .svc-sel :deep(.sb) { min-width: 70px; }
  .hero { padding: 6px 10px 4px; }
  .hero-num { font-size: 24px; }
  .feed { padding: 3px 7px 6px; }
}
/* 300px 这一档：右侧脚注省掉「今日」两字，给左侧近 5min 锚点让位 */
@media (max-width: 330px) {
  .today-pre { display: none; }
  .bars-foot { gap:3px; }
  .today-line { font-family:var(--font-ui); }
}
/* 300×170 双下限：只压纵向留白，20 桶 × 15s 仍是完整 5 分钟，
   明细区继续可滚动（矮窗下可见 2~3 行是下限本身的物理限制，不靠删信息换空间） */
@media (max-height: 190px) {
  .hero { padding-top: 4px; padding-bottom: 2px; }
  .hero-num { font-size: 22px; }
  .feed { padding-top: 2px; }
}
</style>
