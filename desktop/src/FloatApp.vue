<template>
  <div class="float" :class="{ on: anyActive }" data-tauri-drag-region="deep">
    <div class="head">
      <span class="hdot" :class="[dotFill, dotRing]" :title="headDotTitle"></span>
      <!-- 全平台统一：单悬浮窗，下拉在窗口内直接切换服务（保持打开） -->
      <div class="svc-sel" data-tauri-drag-region="false" title="切换服务（窗口内直接切换）">
        <SelectBox v-model="selValue" :options="floatOptions" size="sm" placeholder="全部" />
      </div>
      <div class="runbar" :title="barTitle">
        <span v-for="c in barCells" :key="c.name" class="cell" :class="{ running: c.running, busy: c.busy, cur: c.current }"></span>
        <span v-if="barMore" class="more">+{{ barMore }}</span>
      </div>
      <button class="x" title="打开主面板" data-tauri-drag-region="false" @click="openPanel"><Icon name="panel" :size="12" /></button>
      <button class="x" title="关闭悬浮看板" data-tauri-drag-region="false" @click="closeFloat"><Icon name="x" :size="12" /></button>
    </div>

    <div class="stats">
      <div class="num" :title="numReqTitle">
        <b>{{ fmtNum(min1.requests) }}</b><span>近5min 请求</span>
      </div>
      <div class="num" :title="numTokTitle">
        <b>{{ fmtNum(min1.tokens) }}</b><span>近5min Token</span>
      </div>
      <div class="num" :title="numHitTitle">
        <b :class="hitCls">{{ now1min.length ? fmtPct(min1.hitRate) : "—" }}</b><span>近5min 命中</span>
      </div>
    </div>

    <div class="spark-box">
      <Spark :points="spark" :height="36" class="spark-canvas" />
      <div class="spark-meta">
        <span class="sm">{{ sparkRange[0] }}</span>
        <span class="sm-lbl">缓存命中 · {{ spark.length }} 次</span>
        <span class="sm">{{ sparkRange[1] }}</span>
      </div>
    </div>

    <div class="feed-wrap" data-tauri-drag-region="false">
      <div class="feed">
        <div v-if="!liveFeed.length" class="empty">等待请求…</div>
        <div v-for="(r, i) in liveFeed" :key="r.key" class="row" :class="{ flash: i === 0, err: r.isErr }">
          <span class="t">{{ r.time }}</span>
          <span v-if="r.label" class="svc">{{ r.label }}</span>
          <span v-if="r.isErr" class="err-lbl" :title="r.err">{{ r.err }}</span>
          <span v-else class="k">↑{{ fmtNum(r.total) }} · 读{{ fmtNum(r.cacheRead) }} · ↓{{ fmtNum(r.output) }}<span v-if="r.speed > 0" class="spd" :title="'输出 ' + r.speed + ' tok/s'">·{{ fmtSpeed(r.speed) }}</span></span>
          <span class="h" :class="r.hitCls">{{ r.hitPct }}%</span>
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { emit, listen } from "@tauri-apps/api/event";
import { api, fmtNum, fmtPct } from "./api";
import { hitTier, todayLiveRecords } from "./format";
import Icon from "./components/Icon.vue";
import SelectBox from "./components/SelectBox.vue";
import Spark from "./components/Spark.vue";
import { entryDisplayName, entryServiceId } from "./stores/services";
import { applyTheme, getTheme, watchSystemTheme, type Theme } from "./theme";

const status = ref<any>({ services: [] });
const records = ref<any[]>([]);
const theme = ref<Theme>(getTheme());
let timers: any[] = [];
let resizeTimer: any = null;

function fmtSpeed(s: number): string {
  if (!s || isNaN(s) || s <= 0) return "";
  return s >= 1000 ? (s / 1000).toFixed(1) + "k/s" : s.toFixed(0) + "/s";
}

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
let unlistenFloat: (() => void) | null = null;
let unlistenSwitch: (() => void) | null = null;

function onFloatVisible(visible: boolean) {
  const was = floatVisible.value;
  floatVisible.value = visible;
  if (visible && !was) {
    refresh();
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
  let input = 0, read = 0, output = 0;
  list.forEach((r: any) => {
    input += Number(r.input_tokens || 0);
    read += Number(r.cache_read_tokens || 0);
    output += Number(r.output_tokens || 0);
  });
  const denom = read + input;
  return {
    requests: list.length,
    tokens: output,
    hitRate: denom > 0 ? read / denom : 0,
  };
});

// 数字 hover 明细（近 5 分钟窗口分解）
const numBreakdown = computed(() => {
  const list = now1min.value;
  let input = 0, read = 0, write = 0, output = 0;
  list.forEach((r: any) => {
    input += Number(r.input_tokens || 0);
    read += Number(r.cache_read_tokens || 0);
    write += Number(r.cache_write_tokens || 0);
    output += Number(r.output_tokens || 0);
  });
  return { input, read, write, output };
});
const numReqTitle = computed(() => `近5min 请求：${min1.value.requests} 次`);
const numTokTitle = computed(
  () =>
    `近5min Token（${numBreakdown.value.output} 输出）\n输入 ${numBreakdown.value.input} · 缓存读 ${numBreakdown.value.read} · 缓存写 ${numBreakdown.value.write}`
);
const numHitTitle = computed(() =>
  now1min.value.length
    ? `近5min 命中率：${fmtPct(min1.value.hitRate)}（缓存读 ${numBreakdown.value.read} / 输入+读 ${numBreakdown.value.read + numBreakdown.value.input}）`
    : "近5min 暂无请求"
);

const hitCls = computed(() => hitTier(min1.value.hitRate, false));

// getLive 返回最新在前；先按当天过滤 + 时间倒序，再取最近 40 条反转为时间正序（旧→新，最新在右）
const pending = computed(() => todayLiveRecords(records.value, 40).reverse());
const spark = computed(() => pending.value.map((r: any) => Number(r.cache_hit_rate || 0)));
const sparkRange = computed(() => {
  if (!pending.value.length) return ["", ""];
  const first = String(pending.value[0].timestamp || "").slice(11, 16);
  const last = String(pending.value[pending.value.length - 1].timestamp || "").slice(11, 16);
  return [first, last];
});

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
      total:
        Number(r.input_tokens || 0) +
        Number(r.cache_read_tokens || 0) +
        Number(r.cache_write_tokens || 0),
      cacheRead: Number(r.cache_read_tokens || 0),
      output: Number(r.output_tokens || 0),
      hitPct: (rate * 100).toFixed(0),
      hitCls: hitTier(rate, true),
      isErr,
      err: isErr ? String(r.error || r.status || "error") : "",
      duration: Number(r.duration_ms || 0),
      firstToken: Number(r.first_token_ms || 0),
      speed: Number(r.output_tokens_per_sec || 0),
    };
  })
);

async function refresh() {
  try {
    status.value = await api.getStatus();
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
function onWinResize() {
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

onMounted(() => {
  theme.value = applyTheme();
  window.addEventListener("storage", onStorage);
  document.addEventListener("visibilitychange", onVisibility);
  window.addEventListener("resize", onWinResize);
  restoreFloatSize();
  // 主题跨窗口同步：面板/悬浮窗任一侧切换，另一侧立即跟随
  listen<string>("o2a-theme", (e) => {
    const t = e.payload as Theme;
    if (t !== theme.value) {
      theme.value = t;
      applyTheme(t);
    }
  }).catch(() => {});
  watchSystemTheme(() => {
    theme.value = applyTheme();
    emit("o2a-theme", theme.value).catch(() => {});
  });
  listen<any>("float-visible", (e) => {
    const p = e.payload || {};
    if (p.label === floatLabel) onFloatVisible(!!p.visible);
  }).then((f) => (unlistenFloat = f));
  // Windows 共享窗口：Rust 切换服务时更新并立即刷新数据（按 label 过滤）
  listen<any>("float-switch", (e) => {
    const p = e.payload || {};
    if (p.label !== floatLabel) return;
    if (typeof p.service === "string" && p.service !== floatService.value) {
      floatService.value = p.service;
      refresh();
    }
  }).then((f) => (unlistenSwitch = f));
  refresh();
  // 悬浮窗隐藏时暂停轮询，可见时才拉数据，避免空转
  timers.push(
    setInterval(() => {
      if (floatVisible.value) refresh();
    }, 2000)
  );
});
onUnmounted(() => {
  window.removeEventListener("storage", onStorage);
  document.removeEventListener("visibilitychange", onVisibility);
  window.removeEventListener("resize", onWinResize);
  clearTimeout(resizeTimer);
  unlistenFloat?.();
  unlistenSwitch?.();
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
  background: var(--float-bg, rgba(13, 18, 32, 0.97));
  border: 1px solid var(--glass-border);
  /* 不加 box-shadow：透明窗口的 CSS 阴影只能渲染在窗口内 6px 边距里，
     在 Windows WebView2 上会形成一圈半透明的"第二层边"（Mac WKWebView
     合成不明显）；悬浮窗不投真实阴影到桌面，去掉后与主面板一致 */
  overflow: hidden;
  font-family: -apple-system, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
  color: var(--text);
  font-size: 12px;
  user-select: none;
  display: flex;
  flex-direction: column;
}
.float.on { border-color: rgba(52, 211, 153, 0.4); }
.head { display: flex; align-items: center; gap: 6px; padding: 8px 10px 4px; flex: none; }
/* 头部状态点：填充=当前视图请求状态（灰=未启动 / 绿=已启动无请求 / 琥珀=有请求未结束），
   色环=单服务视图下其他服务的状态（绿=已启动 / 琥珀=有请求）；
   环与填充之间留 1px 浮窗底色间隙，同色时也能看出是环 */
.hdot {
  width: 9px; height: 9px; border-radius: 50%;
  background: var(--dot-idle);
  flex: none;
}
.hdot.ready { background: var(--green); }
.hdot.busy { background: var(--amber); }
.hdot.ring-run { box-shadow: 0 0 0 1px var(--float-bg), 0 0 0 2.5px var(--green); }
.hdot.ring-busy { box-shadow: 0 0 0 1px var(--float-bg), 0 0 0 2.5px var(--amber); }
@keyframes blink { 50% { opacity: 0.3; } }
/* 服务切换下拉：融入悬浮窗配色——按钮透明背景 + 浮窗同款边框（--glass-border），
   hover 轻亮；菜单用浮窗底色（--float-bg），避免与面板输入框风格割裂 */
.svc-sel { flex: none; }
.svc-sel :deep(.sb) { min-width: 92px; }
.svc-sel :deep(.sb-btn) {
  background: transparent;
  border: 1px solid var(--glass-border);
  border-radius: 6px;
}
.svc-sel :deep(.sb-btn:hover),
.svc-sel :deep(.sb.open .sb-btn) {
  background: var(--bg3);
  border-color: var(--glass-border);
}
.svc-sel :deep(.sb-menu) {
  background: var(--float-bg);
  border: 1px solid var(--glass-border);
}
/* 运行条：每格=一个服务（固定配置顺序，与下拉/面板标签一致）；灰=未启动，
   绿=已启动无请求，琥珀+呼吸=有请求未结束；当前服务在单服务视图下加高标记 */
.runbar { display: flex; align-items: center; gap: 3px; flex: 1; min-width: 0; overflow: hidden; margin-left: 2px; }
.cell { width: 8px; height: 4px; border-radius: 2px; background: var(--dot-idle); flex: none; }
.cell.running { background: var(--green); }
.cell.busy { background: var(--amber); animation: blink 1.2s ease-in-out infinite; }
.cell.cur { height: 8px; }
.more { font-size: 9.5px; color: var(--muted); flex: none; }
.x {
  width: 18px; height: 18px; border: none; border-radius: 5px;
  background: transparent; color: var(--muted); cursor: pointer; font-size: 11px; line-height: 1;
}
.x:hover { background: var(--bg3); color: var(--text); }
.stats { display: grid; grid-template-columns: repeat(3, 1fr); padding: 2px 10px 4px; gap: 4px; font-variant-numeric: tabular-nums; flex: none; }
.num b { display: block; font-size: 15px; font-weight: 700; font-family: var(--font-mono, ui-monospace, Consolas, monospace); }
.num b.good { color: var(--green); }
.num b.mid { color: var(--amber); }
.num span { font-size: 10px; color: var(--muted); }
.spark-box { flex: none; padding: 0 10px 2px; }
/* 悬浮窗里没有外层宽度约束（主面板用 .live-spark 的 width:100%），
   必须给 canvas 固定 CSS 尺寸；否则画布会按 dpr 逐次放大，在高分屏下撑爆布局 */
.spark-canvas { display: block; width: 100%; height: 36px; }
.spark-meta { display: flex; justify-content: space-between; align-items: center; font-size: 9.5px; color: var(--muted-2); font-variant-numeric: tabular-nums; margin-top: 1px; }
.sm-lbl { color: var(--muted); }
.feed-wrap {
  flex: 1 1 auto; min-height: 46px;
  overflow: hidden;
  border-top: 1px solid var(--hairline);
  border-radius: 0 0 14px 14px;
}
.feed {
  height: 100%; overflow-y: auto;
  overflow-x: hidden;
  padding: 3px 10px 6px; font-size: 10.5px; font-variant-numeric: tabular-nums;
}
.row { display: flex; gap: 6px; padding: 2px 0; white-space: nowrap; align-items: baseline; }
.row.flash { animation: flash 1.2s ease-out; }
@keyframes flash { 0% { background: rgba(45,127,249,.14); } 100% { background: transparent; } }
.t { color: var(--muted); flex: none; }
.svc { color: var(--muted); flex: none; font-size: 10px; }
.k { flex: 1; overflow: hidden; text-overflow: ellipsis; }
.k .spd { color: var(--muted-2); font-size: 9.5px; }
.err-lbl {
  flex: 1; overflow: hidden; text-overflow: ellipsis; color: var(--red);
}
.row.err .t { color: var(--red); }
.row.err .svc { color: var(--red); }
.row.err .h { color: var(--red); }
.h { flex: none; font-weight: 700; min-width: 36px; text-align: right; }
.h.good { color: var(--green); }
.h.mid { color: var(--amber); }
.h.bad { color: var(--muted-2); }
.empty { text-align: center; color: var(--muted); padding: 5px 0; font-size: 10.5px; }
::-webkit-scrollbar { width: 4px; }
::-webkit-scrollbar-thumb { background: var(--scrollbar); border-radius: 2px; }
</style>
