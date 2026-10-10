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

    <!-- 今日总览 hero：与主面板同一视觉语言（大数 + 四段堆叠条 + 命中/未中/写/出图例），
         近5min 降为一行小字锚点 -->
    <div class="hero">
      <div class="hero-main">
        <div class="hero-total">
          <b class="hero-num">{{ fmtNum(today.total) }}</b>
          <span class="hero-unit">tok</span>
          <span class="hero-cap">今日总消耗</span>
        </div>
        <div class="hero-hit">
          <b class="hero-num" :class="todayHitCls">{{ fmtPct(today.hitRate) }}</b>
          <span class="hero-cap">命中</span>
        </div>
      </div>
      <div class="tbar">
        <i
          v-for="s in today.segs"
          :key="s.cls"
          v-show="s.share > 0"
          class="tseg"
          :class="s.cls"
          :style="{ width: s.sharePct }"
          :title="`${s.label} ${fmtNum(s.v)}（${s.sharePct}）`"
        ></i>
      </div>
      <div class="hero-legend">
        <span v-for="s in today.segs" :key="s.cls" class="hl">
          <i class="dotc" :class="s.cls"></i>{{ s.label }} <b>{{ fmtNum(s.v) }}</b>
        </span>
      </div>
      <div class="mini-line">
        近5min {{ fmtNum(min1.requests) }} 请求 · 命中 {{ now1min.length ? fmtPct(min1.hitRate) : "—" }} · 输出 {{ fmtNum(min1.tokens) }}
      </div>
    </div>

    <div class="feed-wrap" data-tauri-drag-region="false">
      <div class="feed">
        <div v-if="!liveFeed.length" class="empty">等待请求…</div>
        <div v-for="(r, i) in liveFeed" :key="r.key" class="item" :class="{ flash: i === 0, err: r.isErr }">
          <div class="l1">
            <span class="t">{{ r.time }}</span>
            <span v-if="r.label" class="svc">{{ r.label }}</span>
            <span v-if="r.isErr" class="err-lbl" :title="r.err">{{ r.err }}</span>
            <span v-else class="h" :class="r.hitCls">{{ r.hitPct }}% 命中</span>
          </div>
          <div v-if="!r.isErr" class="l2">
            <span class="seg-txt read">读{{ fmtNum(r.cacheRead) }}</span>
            <span class="seg-txt miss">未中{{ fmtNum(r.miss) }}</span>
            <span v-if="r.cacheWrite > 0" class="seg-txt write">写{{ fmtNum(r.cacheWrite) }}</span>
            <span class="seg-txt out">出{{ fmtNum(r.output) }}</span>
            <span class="m">
              <template v-if="r.duration > 0">{{ fmtDur(r.duration) }}</template>
              <template v-if="r.speed > 0"> · {{ fmtSpeed(r.speed) }}</template>
            </span>
          </div>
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

// 今日总览（与主面板 hero 同一口径：总消耗 = 未命中 + 命中 + 缓存写 + 输出）。
// 数据来自 getStats(service,"today") 轮询；服务作用域与 getLive 一致。
const statsToday = ref<any>(null);
const today = computed(() => {
  const a = statsToday.value || {};
  const input = Number(a.input || 0);
  const read = Number(a.read || 0);
  const write = Number(a.write || 0);
  const output = Number(a.output || 0);
  const total = input + read + write + output;
  const mk = (cls: string, label: string, v: number) => {
    const share = total > 0 ? (v / total) * 100 : 0;
    return { cls, label, v, share, sharePct: share.toFixed(1) + "%" };
  };
  return {
    total,
    hitRate: a.hitRate != null ? Number(a.hitRate) : 0,
    segs: [
      mk("seg-read", "命中", read),
      mk("seg-miss", "未中", input),
      mk("seg-write", "写", write),
      mk("seg-out", "出", output),
    ],
  };
});
const todayHitCls = computed(() => (statsToday.value ? hitTier(today.value.hitRate, false) : "bad"));

function fmtDur(ms: number): string {
  if (!ms || ms <= 0) return "";
  return ms >= 10000 ? (ms / 1000).toFixed(0) + "s" : (ms / 1000).toFixed(1) + "s";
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
/* 今日总览 hero（与主面板同一视觉语言） */
.hero { flex: none; padding: 2px 10px 6px; font-variant-numeric: tabular-nums; }
.hero-main { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; }
.hero-num {
  font-size: 21px; font-weight: 700; line-height: 1.15;
  font-family: var(--font-mono, ui-monospace, Consolas, monospace);
}
.hero-num.good { color: var(--green); }
.hero-num.mid { color: var(--amber); }
.hero-num.bad { color: var(--muted-2); }
.hero-unit { font-size: 10px; color: var(--muted); margin-left: 3px; }
.hero-cap { font-size: 9.5px; color: var(--muted-2); margin-left: 5px; }
.hero-hit { text-align: right; flex: none; }
.tbar { display: flex; gap: 2px; height: 7px; margin: 5px 0 4px; }
.tbar .tseg { border-radius: 3px; min-width: 3px; }
.seg-read { background: var(--green); }
.seg-miss { background: var(--amber); }
.seg-write { background: var(--cyan); }
.seg-out { background: var(--blue); }
.hero-legend { display: flex; flex-wrap: wrap; gap: 2px 10px; font-size: 9.5px; color: var(--muted); }
.hero-legend .hl { display: inline-flex; align-items: center; gap: 3px; white-space: nowrap; }
.hero-legend .hl b { color: var(--text); font-weight: 600; }
.dotc { width: 6px; height: 6px; border-radius: 2px; flex: none; }
.mini-line { margin-top: 4px; font-size: 9.5px; color: var(--muted-2); }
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
/* 两行式明细：上行 时间·服务·命中率，下行 读/未中/写/出 + 耗时速度，不再截断 */
.item { padding: 2.5px 0; animation: feed-in 0.25s ease-out; }
.item.flash { animation: flash 1.2s ease-out, feed-in 0.25s ease-out; }
@keyframes flash { 0% { background: rgba(45,127,249,.14); } 100% { background: transparent; } }
@keyframes feed-in {
  from { opacity: 0; transform: translateY(3px); }
  to { opacity: 1; transform: translateY(0); }
}
.l1 { display: flex; gap: 6px; align-items: baseline; white-space: nowrap; }
.l2 { display: flex; gap: 7px; align-items: baseline; white-space: nowrap; margin-top: 1px; }
.t { color: var(--muted); flex: none; }
.svc { color: var(--muted); flex: none; font-size: 10px; }
.seg-txt { font-weight: 600; }
.seg-txt.read { color: var(--green); }
.seg-txt.miss { color: var(--amber); }
.seg-txt.write { color: var(--cyan); }
.seg-txt.out { color: var(--blue); }
.l2 .m { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; text-align: right; color: var(--muted-2); font-size: 9.5px; font-weight: 400; }
.err-lbl {
  flex: 1; overflow: hidden; text-overflow: ellipsis; color: var(--red);
}
.item.err .t { color: var(--red); }
.item.err .svc { color: var(--red); }
.item.err .h { color: var(--red); }
.h { flex: none; font-weight: 700; margin-left: auto; }
.h.good { color: var(--green); }
.h.mid { color: var(--amber); }
.h.bad { color: var(--muted-2); }
.empty { text-align: center; color: var(--muted); padding: 5px 0; font-size: 10.5px; }
::-webkit-scrollbar { width: 4px; }
::-webkit-scrollbar-thumb { background: var(--scrollbar); border-radius: 2px; }
</style>
