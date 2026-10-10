<template>
  <div class="linechart">
    <canvas ref="el"></canvas>
    <div v-if="showHint" class="lc-hint">滚轮缩放 · 拖拽平移 · 双击复位</div>
    <div class="lc-legend">
      <span><i class="dot input"></i>输入</span>
      <span><i class="dot read"></i>缓存读</span>
      <span><i class="dot output"></i>输出</span>
      <span><i class="dot hit"></i>命中率</span>
    </div>
  </div>
</template>

<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from "vue";
import { fmtNum, fmtPct } from "../format";

const props = defineProps<{
  labels: string[];
  input: number[];
  read: number[];
  output: number[];
  hitRate: number[];
  theme?: string;
  resetKey?: number; // 递增时复位缩放/平移视图
}>();

const el = ref<HTMLCanvasElement | null>(null);
let DPR = 1;
let W = 0;
let H = 0;
const PADL = 52;
const PADR = 42;
const PADT = 14;
const PADB = 26;

const vp = { zoom: 1, pan: 0 };
let dataLen = 0;

// 十字准星（hover 位置）与交互提示
let crossX: number | null = null;
let crossIdx = -1;
const showHint = ref(false);
let hintShownOnce = false;
let hintTimer: any = null;

function showHintOnce() {
  if (hintShownOnce || showHint.value) return;
  hintShownOnce = true;
  showHint.value = true;
  clearTimeout(hintTimer);
  hintTimer = setTimeout(() => (showHint.value = false), 3600);
}

function cssVar(name: string, fb: string): string {
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return v || fb;
}

function fmtComma(n: number): string {
  return Math.round(Number(n) || 0).toLocaleString("en-US");
}

function niceMax(v: number): number {
  if (v <= 0) return 1;
  const pow = Math.pow(10, Math.floor(Math.log10(v)));
  const f = v / pow;
  let nf: number;
  if (f <= 1) nf = 1;
  else if (f <= 1.5) nf = 1.5;
  else if (f <= 2) nf = 2;
  else if (f <= 2.5) nf = 2.5;
  else if (f <= 3) nf = 3;
  else if (f <= 4) nf = 4;
  else if (f <= 5) nf = 5;
  else if (f <= 6) nf = 6;
  else if (f <= 8) nf = 8;
  else nf = 10;
  return nf * pow;
}

function hexA(hex: string, a: number): string {
  if (hex[0] !== "#") return hex;
  const r = parseInt(hex.slice(1, 3), 16);
  const g = parseInt(hex.slice(3, 5), 16);
  const b = parseInt(hex.slice(5, 7), 16);
  return `rgba(${r},${g},${b},${a})`;
}

function tracePath(g: CanvasRenderingContext2D, pts: { x: number; y: number }[]) {
  g.moveTo(pts[0].x, pts[0].y);
  if (pts.length === 2) {
    g.lineTo(pts[1].x, pts[1].y);
    return;
  }
  for (let i = 0; i < pts.length - 1; i++) {
    const p0 = pts[Math.max(0, i - 1)];
    const p1 = pts[i];
    const p2 = pts[i + 1];
    const p3 = pts[Math.min(pts.length - 1, i + 2)];
    const c1x = p1.x + (p2.x - p0.x) / 6;
    const c1y = p1.y + (p2.y - p0.y) / 6;
    const c2x = p2.x - (p3.x - p1.x) / 6;
    const c2y = p2.y - (p3.y - p1.y) / 6;
    // 将控制点 y 限制在当前段两端点 y 之间，曲线（控制点凸包内）
    // 就不会弯曲超出波峰/波谷，进而不会越过图表的上下边界线
    const lo = Math.min(p1.y, p2.y);
    const hi = Math.max(p1.y, p2.y);
    g.bezierCurveTo(
      c1x,
      Math.max(lo, Math.min(hi, c1y)),
      c2x,
      Math.max(lo, Math.min(hi, c2y)),
      p2.x,
      p2.y
    );
  }
}

function setup(): CanvasRenderingContext2D | null {
  const c = el.value;
  if (!c) return null;
  DPR = window.devicePixelRatio || 1;
  W = c.clientWidth || 340;
  H = 170;
  c.width = W * DPR;
  c.height = H * DPR;
  const g = c.getContext("2d");
  if (!g) return null;
  g.scale(DPR, DPR);
  return g;
}

function render() {
  const c = el.value;
  const g = c ? c.getContext("2d") : null;
  if (!c || !g) return;
  const labels = props.labels || [];
  const series = [
    { name: "输入", color: cssVar("--chart-input", "#9aa3b2"), data: props.input || [] },
    { name: "缓存读", color: cssVar("--chart-read", "#4f8cff"), data: props.read || [] },
    { name: "输出", color: cssVar("--chart-output", "#f5a623"), data: props.output || [] },
  ];
  const hitData = props.hitRate || [];
  const n = labels.length;
  const plotW = W - PADL - PADR;
  const plotH = H - PADT - PADB;

  // viewport
  const visCount = Math.max(3, Math.min(n, Math.round(n / vp.zoom)));
  const maxPan = Math.max(0, n - visCount);
  vp.pan = Math.max(0, Math.min(maxPan, Math.round(vp.pan)));
  const si = vp.pan;
  const ei = Math.min(n, si + visCount);
  const visLabels = labels.slice(si, ei);

  let maxTok = 0;
  for (let i = si; i < ei; i++) {
    for (const ser of series) maxTok = Math.max(maxTok, Number(ser.data[i] || 0));
  }
  maxTok = niceMax(maxTok || 1);

  g.clearRect(0, 0, W, H);

  // grid + left axis
  g.strokeStyle = cssVar("--chart-grid", "#eef1f5");
  g.fillStyle = cssVar("--chart-text", "#9aa3b2");
  g.font = "10px monospace";
  g.textAlign = "right";
  g.textBaseline = "middle";
  const ticks = 6;
  for (let i = 0; i <= ticks; i++) {
    const y = PADT + (plotH * i) / ticks;
    g.beginPath();
    g.moveTo(PADL, y);
    g.lineTo(PADL + plotW, y);
    g.stroke();
    g.fillText(fmtNum(maxTok * (1 - i / ticks)), PADL - 6, y);
  }
  // sub-grid
  g.save();
  g.setLineDash([2, 3]);
  g.strokeStyle = cssVar("--chart-grid", "#f0f2f6");
  g.lineWidth = 0.5;
  for (let i = 0; i < ticks; i++) {
    const y = PADT + (plotH * (i + 0.5)) / ticks;
    g.beginPath();
    g.moveTo(PADL, y);
    g.lineTo(PADL + plotW, y);
    g.stroke();
  }
  g.restore();
  // right axis (hit %)
  g.textAlign = "left";
  for (let i = 0; i <= ticks; i++) {
    const y = PADT + (plotH * i) / ticks;
    g.fillText(((1 - i / ticks) * 100).toFixed(0) + "%", PADL + plotW + 6, y);
  }

  if (n === 0) {
    g.fillStyle = cssVar("--chart-text", "#5f6c85");
    g.textAlign = "center";
    g.fillText("暂无数据，等待请求产生统计", W / 2, H / 2);
    return;
  }

  const slot = plotW / Math.max(1, visLabels.length);
  const xCenter = (vi: number) => PADL + slot * (vi - si) + slot / 2;

  // 折线图：各 token 序列独立成线（不堆叠、不填充）
  for (const ser of series) {
    const pts: { x: number; y: number }[] = [];
    for (let vi = si; vi < ei; vi++) {
      const v = Number(ser.data[vi] || 0);
      pts.push({ x: xCenter(vi), y: PADT + plotH * (1 - Math.min(v, maxTok) / maxTok) });
    }
    if (pts.length) {
      g.beginPath();
      tracePath(g, pts);
      g.strokeStyle = ser.color;
      g.lineWidth = 2;
      g.lineJoin = "round";
      g.lineCap = "round";
      g.stroke();
      // 数据点小圆点
      for (const p of pts) {
        g.beginPath();
        g.arc(p.x, p.y, 2.2, 0, Math.PI * 2);
        g.fillStyle = ser.color;
        g.fill();
      }
    }
  }

  // hit rate line
  const hitPts: { x: number; y: number }[] = [];
  for (let vi = si; vi < ei; vi++) {
    const v = hitData[vi];
    if (v != null && v > 0) hitPts.push({ x: xCenter(vi), y: PADT + plotH * (1 - Math.min(v, 1)) });
  }
  if (hitPts.length > 1) {
    g.beginPath();
    tracePath(g, hitPts);
    g.strokeStyle = hexA(cssVar("--chart-hit", "#1fab6b"), 0.55);
    g.lineWidth = 2;
    g.lineJoin = "round";
    g.stroke();
  }
  for (const p of hitPts) {
    g.beginPath();
    g.arc(p.x, p.y, 3, 0, Math.PI * 2);
    g.fillStyle = cssVar("--chart-hit", "#1fab6b");
    g.fill();
    g.strokeStyle = "#fff";
    g.lineWidth = 1.2;
    g.stroke();
  }

  // 十字准星：hover 位置的竖虚线 + 各序列点位高亮
  if (crossX !== null && crossIdx >= si && crossIdx < ei) {
    g.save();
    g.setLineDash([3, 3]);
    g.strokeStyle = cssVar("--chart-crosshair", "rgba(255,255,255,0.3)");
    g.lineWidth = 1;
    g.beginPath();
    g.moveTo(crossX, PADT);
    g.lineTo(crossX, PADT + plotH);
    g.stroke();
    g.restore();
    for (const ser of series) {
      const v = Number(ser.data[crossIdx] || 0);
      const y = PADT + plotH * (1 - Math.min(v, maxTok) / maxTok);
      g.beginPath();
      g.arc(crossX, y, 3.4, 0, Math.PI * 2);
      g.fillStyle = ser.color;
      g.fill();
      g.strokeStyle = "#fff";
      g.lineWidth = 1;
      g.stroke();
    }
  }

  g.fillStyle = cssVar("--chart-text", "#9aa3b2");
  g.textAlign = "center";
  g.textBaseline = "top";
  // x labels：按 measureText 实测宽度自适应步长（估算字符宽不可靠），
  // 相邻标签至少留 12px 间距；首尾标签中心向内夹取，避免越界压到 y 轴刻度。
  const labelW = (l: unknown) => g.measureText(String(l)).width;
  const maxLabelW = visLabels.reduce((m: number, l) => Math.max(m, labelW(l)), 0);
  const pxPerSlot = plotW / Math.max(1, visLabels.length);
  const step = Math.max(1, Math.ceil((maxLabelW + 12) / Math.max(0.01, pxPerSlot)));
  // 末尾时间必画；若上一个刻度与末尾距离不足一个步长，则让位给末尾（否则两标签挤叠）
  const last = visLabels.length - 1;
  if (last < 0) return;
  const idxs: number[] = [];
  for (let i = 0; i < last; i += step) idxs.push(i);
  if (idxs.length && last - idxs[idxs.length - 1] < step) idxs.pop();
  idxs.push(last);
  for (const i of idxs) {
    const half = labelW(visLabels[i]) / 2;
    const x = Math.min(Math.max(xCenter(si + i), half + 2), W - half - 2);
    g.fillText(String(visLabels[i]), x, PADT + plotH + 6);
  }
}

function draw() {
  if (setup()) render();
}

// ---------- tooltip ----------
let tip: HTMLDivElement | null = null;
let dragging = false;
let dragX = 0;
let dragPan = 0;

function ensureTip() {
  if (tip) return tip;
  tip = document.createElement("div");
  tip.className = "chart-tip";
  tip.style.display = "none";
  document.body.appendChild(tip);
  return tip;
}

function onMove(ev: MouseEvent) {
  const c = el.value;
  if (!c) return;
  const t = ensureTip();
  const rect = c.getBoundingClientRect();
  const mx = ev.clientX - rect.left;
  const my = ev.clientY - rect.top;
  showHintOnce();
  if (dragging) {
    if (dataLen) {
      const visCount = Math.max(3, Math.min(dataLen, Math.round(dataLen / vp.zoom)));
      const slot = (rect.width - PADL - PADR) / visCount;
      vp.pan = Math.round(dragPan + (dragX - ev.clientX) / slot);
      vp.pan = Math.max(0, Math.min(dataLen - visCount, vp.pan));
      crossX = null;
      crossIdx = -1;
      draw();
    }
    t.style.display = "none";
    return;
  }
  if (mx < PADL || mx > PADL + (rect.width - PADL - PADR) || my < PADT || my > PADT + (170 - PADT - PADB)) {
    t.style.display = "none";
    if (crossX !== null) {
      crossX = null;
      crossIdx = -1;
      draw();
    }
    return;
  }
  const labels = props.labels || [];
  const n = labels.length;
  if (!n) return;
  const visCount = Math.max(3, Math.min(n, Math.round(n / vp.zoom)));
  const si = vp.pan;
  const ei = Math.min(n, si + visCount);
  const slot = (rect.width - PADL - PADR) / visCount;
  const relX = mx - PADL;
  const idx = Math.floor(relX / slot);
  const dataIdx = si + idx;
  if (dataIdx < si || dataIdx >= ei) {
    t.style.display = "none";
    if (crossX !== null) {
      crossX = null;
      crossIdx = -1;
      draw();
    }
    return;
  }
  crossX = mx;
  crossIdx = dataIdx;
  draw();
  const input = props.input || [], read = props.read || [], output = props.output || [];
  const hit = props.hitRate || [];
  const i = Number(input[dataIdx] || 0);
  const r = Number(read[dataIdx] || 0);
  const o = Number(output[dataIdx] || 0);
  const h = hit[dataIdx];
  let html = `<div class="tip-label">${labels[dataIdx]}</div>`;
  html += `<div class="tip-row"><i style="background:${cssVar("--chart-input", "#9aa3b2")}"></i>输入<span>${fmtComma(i)}</span></div>`;
  html += `<div class="tip-row"><i style="background:${cssVar("--chart-read", "#4f8cff")}"></i>缓存读<span>${fmtComma(r)}</span></div>`;
  html += `<div class="tip-row"><i style="background:${cssVar("--chart-output", "#f5a623")}"></i>输出<span>${fmtComma(o)}</span></div>`;
  if (h != null && h > 0) {
    html += `<div class="tip-row"><i style="background:${cssVar("--chart-hit", "#1fab6b")}"></i>命中率<span>${fmtPct(h)}</span></div>`;
  }
  html += `<div class="tip-total">总计 <span>${fmtComma(i + r + o)}</span></div>`;
  t.innerHTML = html;
  t.style.display = "block";
  const tr = t.getBoundingClientRect();
  let tx = ev.clientX + 12;
  let ty = ev.clientY - tr.height - 8;
  if (tx + tr.width > window.innerWidth - 8) tx = ev.clientX - tr.width - 12;
  if (ty < 8) ty = ev.clientY + 16;
  t.style.left = tx + "px";
  t.style.top = ty + "px";
}

function onLeave() {
  if (tip) tip.style.display = "none";
  if (crossX !== null) {
    crossX = null;
    crossIdx = -1;
    draw();
  }
}

function onWheel(ev: WheelEvent) {
  ev.preventDefault();
  const c = el.value;
  if (!c) return;
  const n = dataLen;
  if (!n) return;
  const rect = c.getBoundingClientRect();
  const mx = ev.clientX - rect.left;
  const ratio = Math.max(0, Math.min(1, (mx - PADL) / (rect.width - PADL - PADR)));
  const oldVis = Math.round(n / vp.zoom);
  const factor = ev.deltaY < 0 ? 1.2 : 1 / 1.2;
  vp.zoom = Math.max(1, Math.min(8, vp.zoom * factor));
  const newVis = Math.round(n / vp.zoom);
  const center = vp.pan + oldVis * ratio;
  vp.pan = Math.round(center - newVis * ratio);
  vp.pan = Math.max(0, Math.min(n - newVis, vp.pan));
  crossX = null;
  crossIdx = -1;
  draw();
}

function onDown(ev: MouseEvent) {
  dragging = true;
  dragX = ev.clientX;
  dragPan = vp.pan;
}

function onUp() {
  dragging = false;
}

function onDbl() {
  vp.zoom = 1;
  vp.pan = 0;
  crossX = null;
  crossIdx = -1;
  draw();
}

onMounted(() => {
  dataLen = props.labels?.length || 0;
  draw();
  const c = el.value;
  if (c) {
    c.onmousemove = onMove;
    c.onmouseleave = onLeave;
    c.onmousedown = onDown;
    c.onmouseup = onUp;
    c.ondblclick = onDbl;
    c.onwheel = onWheel;
  }
});

onUnmounted(() => {
  if (tip) tip.remove();
  clearTimeout(hintTimer);
});

// 复位按钮（resetKey 递增）：恢复默认缩放/平移
watch(
  () => props.resetKey,
  () => {
    if (props.resetKey === undefined) return;
    vp.zoom = 1;
    vp.pan = 0;
    crossX = null;
    crossIdx = -1;
    draw();
  }
);

watch(
  () => [props.labels, props.input, props.read, props.output, props.hitRate, props.theme],
  () => {
    dataLen = props.labels?.length || 0;
    draw();
  },
  { deep: true }
);
</script>

<style scoped>
.linechart {
  position: relative;
}
.linechart canvas {
  width: 100%;
  height: 170px;
  display: block;
  cursor: crosshair;
}
.lc-hint {
  position: absolute;
  top: 5px;
  right: 6px;
  padding: 3px 9px;
  font-size: 10px;
  color: var(--muted);
  background: var(--bg3);
  border: 1px solid var(--border-soft);
  border-radius: 999px;
  pointer-events: none;
  opacity: 0.92;
  z-index: 2;
  animation: lc-hint-in 0.18s ease-out;
}
@keyframes lc-hint-in {
  from { opacity: 0; transform: translateY(-3px); }
  to { opacity: 0.92; transform: none; }
}
.lc-legend {
  display: flex;
  flex-wrap: wrap;
  gap: 14px;
  font-size: 10.5px;
  color: #5f6c85;
  padding: 3px 2px 0;
}
/* 图例：所有序列都是折线，标记统一为方块（圆角矩形），不再混用圆点 */
.lc-legend .dot {
  display: inline-block;
  width: 8px;
  height: 8px;
  border-radius: 2px;
  margin-right: 4px;
}
.dot.input { background: var(--chart-input, #9aa3b2); }
.dot.read { background: var(--chart-read, #4f8cff); }
.dot.output { background: var(--chart-output, #f5a623); }
.dot.hit { background: var(--chart-hit, #1fab6b); }
</style>