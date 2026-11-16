<template>
  <div class="act">
    <div v-if="showAxis" class="act-axis">
      <span>-{{ spanLabel }}</span>
      <span>-{{ halfLabel }}</span>
      <span class="act-now"><i></i>now</span>
    </div>
    <!-- canvas 对读屏是空白：给 role="img" + 一句话摘要，别让它成为无障碍盲区 -->
    <canvas
      ref="el"
      role="img"
      :aria-label="ariaLabel"
      :style="{ height: (height ?? 26) + 'px' }"
    ></canvas>
    <div v-if="showLegend" class="act-legend">
      <span><i class="lg-g"></i>高命中</span>
      <span><i class="lg-a"></i>中命中</span>
      <span><i class="lg-d"></i>低命中 / 空桶</span>
      <span class="lg-note">条高=请求数 · 填充=命中率</span>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { hitTier } from "../format";

// 活动时间轴：把最近 nBuckets × bucketSec 秒切成等宽时间桶，
// 条高 = 桶内请求数（忙闲）、条内实心填充高度 = 桶均命中率（大致）、
// 颜色 = 命中率档位（好坏），空桶画 2px 灰点。最右桶 = 当前时刻，描呼吸光圈提示「live」。
// 与旧 Spark（一根=一次请求、高=命中率）的区别：带时间轴，
// 能直接回答「此刻有没有在跑」。数据全部来自现有 live records。
const props = defineProps<{
  records: any[]; // getLive 记录：timestamp + cache_hit_rate
  height?: number;
  bucketSec?: number; // 桶宽（秒）
  nBuckets?: number; // 桶数
  showAxis?: boolean;
  showLegend?: boolean;
}>();

const el = ref<HTMLCanvasElement | null>(null);

const bucketSec = computed(() => props.bucketSec ?? 15);
const nBuckets = computed(() => props.nBuckets ?? 20);
const ariaLabel = computed(() => {
  const n = props.records?.length ?? 0;
  return n
    ? `活动时间轴：最近 ${fmtSpan(bucketSec.value * nBuckets.value)} 共 ${n} 次请求，条高为请求数、填充高度为命中率。`
    : `活动时间轴：最近 ${fmtSpan(bucketSec.value * nBuckets.value)} 内暂无请求。`;
});
const spanLabel = computed(() => fmtSpan(bucketSec.value * nBuckets.value));
const halfLabel = computed(() => fmtSpan(Math.round((bucketSec.value * nBuckets.value) / 2)));

function fmtSpan(sec: number): string {
  return sec >= 60 ? `${(sec / 60).toFixed(sec % 60 ? 1 : 0)}min` : `${sec}s`;
}

function bucketize(): { count: number; sumRate: number }[] {
  const n = nBuckets.value;
  const bs = bucketSec.value * 1000;
  const buckets = Array.from({ length: n }, () => ({ count: 0, sumRate: 0 }));
  // 桶边界对齐墙上时钟（epoch 的 15s 整数倍 = :00/:15/:30/:45），而不是「绘制时刻」的相对分桶。
  // 相对分桶的坑：now 每次重绘都在走，5s 轮询一旦跨过 15s 边界，所有记录整体换桶，
  // 中间桶的颜色/高度会突然跳变（用户看到的「错位异常」）。绝对分桶下，
  // 同一条记录在桶边界前无论重绘多少次都落在同一桶、像素完全一致，整排只在边界处左移一格。
  const nowSlot = Math.floor(Date.now() / bs);
  for (const r of props.records || []) {
    const ts = Date.parse(String(r.timestamp || "").replace(" ", "T"));
    if (!Number.isFinite(ts)) continue;
    const idx = nowSlot - Math.floor(ts / bs);
    if (idx < 0 || idx >= n) continue; // 窗口外（含未来时钟偏差）丢弃
    const b = buckets[n - 1 - idx]; // 右端 = 最新
    b.count += 1;
    b.sumRate += Math.max(0, Math.min(1, Number(r.cache_hit_rate) || 0));
  }
  return buckets;
}

function cssVar(name: string, fallback: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || fallback;
}

function draw() {
  const c = el.value;
  if (!c) return;
  const dpr = window.devicePixelRatio || 1;
  const w = c.clientWidth || 200;
  const h = props.height ?? 26;
  c.width = w * dpr;
  c.height = h * dpr;
  const ctx = c.getContext("2d");
  if (!ctx) return;
  ctx.scale(dpr, dpr);
  ctx.clearRect(0, 0, w, h);

  const buckets = bucketize();
  // 空窗期（窗口内无任何请求）：整排 2px 灰点既难看又像渲染故障，
  // 改为一行居中提示，明确表达「静默」而非「坏了」。
  if (!buckets.some((b) => b.count > 0)) {
    ctx.fillStyle = cssVar("--txt-3", "#8b93a3");
    ctx.font = "9.5px ui-monospace, Menlo, monospace";
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(`近${spanLabel.value}无调用`, w / 2, h / 2);
    return;
  }
  const colors: Record<string, string> = {
    good: cssVar("--ok", "#1fab6b"),
    mid: cssVar("--warn", "#f5a623"),
    bad: cssVar("--txt-3", "#c3cad6"),
  };
  const slot = w / buckets.length;
  const bw = Math.max(3, slot - 2);
  buckets.forEach((b, i) => {
    const x = i * slot + (slot - bw) / 2;
    if (b.count === 0) {
      ctx.fillStyle = colors.bad;
      ctx.beginPath();
      ctx.roundRect(x, h - 2, bw, 2, 1);
      ctx.fill();
      return;
    }
    // 固定 sqrt 刻度（6 条封顶满高、1 条≈4 成），不按窗口最大值归一化——
    // 否则新请求抬升 maxCount 会让所有旧条整体缩一截，看起来「一会儿大一会儿小」。
    const bh = Math.max(4, Math.min(h - 2, (h - 4) * Math.sqrt(Math.min(1, b.count / 6))));
    const rate = Math.min(1, Math.max(0, b.sumRate / b.count));
    const col = colors[hitTier(rate, true)];
    // 条内双通道：整条淡色底 = 请求量（忙闲），实心填充高度 = 桶均命中率（大致）。
    // 条宽仅 ~13px 放不下数字，用「填充几成 = 命中几成」直读。
    ctx.globalAlpha = 0.25;
    ctx.fillStyle = col;
    ctx.beginPath();
    ctx.roundRect(x, h - bh, bw, bh, 2);
    ctx.fill();
    ctx.globalAlpha = 1;
    const fh = Math.max(2, bh * rate);
    ctx.fillStyle = col;
    ctx.beginPath();
    ctx.roundRect(x, h - fh, bw, fh, 2);
    ctx.fill();
    if (i === buckets.length - 1) {
      // 当前时间桶：静态描边圈 + 轴上呼吸点（CSS 动画）共同表达 live
      ctx.strokeStyle = colors.good;
      ctx.globalAlpha = 0.5;
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      ctx.roundRect(x - 2, h - bh - 2, bw + 4, bh + 4, 3);
      ctx.stroke();
      ctx.globalAlpha = 1;
    }
  });
}

let ro: ResizeObserver | null = null;
let mo: MutationObserver | null = null;

onMounted(() => {
  draw();
  // 悬浮窗可缩放：宽度变化时重绘，保证桶铺满
  if (el.value) {
    ro = new ResizeObserver(draw);
    ro.observe(el.value);
  }
  // 主题切换不触发 records 变化，监听 html[data-theme] 重取色值
  mo = new MutationObserver(draw);
  mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
});
onUnmounted(() => {
  if (ro) { ro.disconnect(); ro = null; }
  if (mo) { mo.disconnect(); mo = null; }
});
watch(() => props.records, draw);
</script>

<style scoped>
.act { display: flex; flex-direction: column; gap: 1px; }
canvas { display: block; width: 100%; }
.act-axis {
  display: flex; justify-content: space-between;
  font-size: var(--fs-fine); color: var(--txt-3); line-height: 1.2;
}
.act-now { display: inline-flex; align-items: center; gap: 3px; color: var(--ok); }
/* 「现在」这个点不呼吸：位置（最右端）已经说明了时间，闪烁只是噪音 */
.act-now i { width: 5px; height: 5px; border-radius: 50%; background: var(--ok); }
.act-legend { display: flex; gap: 10px; font-size: var(--fs-fine); color: var(--txt-3); line-height: 1.4; }
.act-legend i { display: inline-block; width: 6px; height: 6px; border-radius: 2px; margin-right: 3px; }
.lg-g { background: var(--ok); }
.lg-a { background: var(--warn); }
.lg-d { background: var(--txt-3); }
.lg-note { margin-left: auto; }
</style>
