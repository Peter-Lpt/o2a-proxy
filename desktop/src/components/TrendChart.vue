<template>
  <div class="tc">
    <!-- 图例 + 指标切换：图例是真实按钮，可键盘操作 -->
    <div class="tc-head">
      <div class="seg" role="group" aria-label="图表指标">
        <button
          v-for="m in METRICS"
          :key="m.key"
          type="button"
          :class="{ on: metric === m.key }"
          :aria-pressed="metric === m.key"
          @click="setMetric(m.key)"
        >{{ m.label }}</button>
      </div>
      <div class="chips" role="group" aria-label="序列显示开关">
        <button
          v-for="s in legendSeries"
          :key="s.key"
          type="button"
          class="chip"
          :class="{ off: !visible[s.key] }"
          :aria-pressed="!!visible[s.key]"
          :title="`${visible[s.key] ? '隐藏' : '显示'}${s.label}`"
          @click="toggleSeries(s.key)"
        >
          <i :class="s.key" :style="{ background: `var(${s.token})` }"></i>{{ s.label }}
        </button>
      </div>
    </div>

    <div ref="plotEl" class="tc-plot">
      <svg
        ref="svgEl"
        class="tc-svg"
        role="img"
        :aria-label="ariaLabel"
        tabindex="-1"
      ></svg>
      <!-- 内联 tooltip：跟随图表容器定位，不挂到 body（避免主题/圆角/层级错位） -->
      <div ref="tipEl" class="tc-tip" hidden></div>
      <div v-if="isEmpty" class="tc-empty">暂无数据，等待请求产生统计</div>
    </div>

    <!-- 底部：仅在缩放后出现「还原」胶囊；口径与更新时间由页面层 .cfoot 统一承担，不重复 -->
    <div v-if="zoomChip" class="tc-foot">
      <button type="button" class="tc-zoom" @click="resetZoom">{{ zoomChip }} · 还原</button>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * TrendChart：堆叠面积 + 右轴命中率虚线的趋势图（纯 SVG，零依赖）。
 *
 * 设计要点（对齐 blusage 总览趋势图）：
 * - 三条 token 序列堆叠填充（输入·未命中 / 缓存命中 / 输出），命中率走右轴虚线；
 * - 平滑用 Fritsch–Carlson 单调三次插值：相邻桶差 10 倍也不过冲出假尖峰，
 *   且**不把控制点夹回线段范围**（夹了就削平真实峰值）；
 * - 布局按真实像素宽度排，不用 viewBox 拉伸，文字永不变形；
 * - 颜色全部来自 CSS 变量，亮/暗主题自动跟随；
 * - 重画时只改路径 `d`，只有尺寸/配色/层数变化才重建节点，避免每次 mousemove 全量重建。
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { fmtNum } from "../format";

const props = withDefaults(
  defineProps<{
    /** 横轴桶标签（HH:MM 或 MM-DD） */
    labels: string[];
    /** 输入（未命中缓存）token */
    input: number[];
    /** 缓存命中（缓存读）token */
    read: number[];
    /** 输出 token */
    output: number[];
    /** 命中率 0..1，缺位用 null 断线 */
    hitRate: (number | null)[];
    /** 请求数（「请求」指标模式下使用） */
    requests?: number[];
    /** 主题标识：变化时重读 CSS 变量 */
    theme?: string;
    /** 递增即复位缩放 */
    resetKey?: number;
    /** 图表高度（px） */
    height?: number;
    /** 最后一个桶尚未结算（当分钟/当小时），切出曲线并用斜纹标注 */
    pending?: boolean;
  }>(),
  {
    requests: () => [],
    theme: "",
    resetKey: 0,
    height: 208,
    pending: false,
  }
);

const METRICS = [
  { key: "token" as const, label: "Token" },
  { key: "requests" as const, label: "请求" },
];
type MetricKey = "token" | "requests";

const SVG_NS = "http://www.w3.org/2000/svg";
const DOT_MIN_GAP = 12;
const MIN_SPAN_POINTS = 2;

const svgEl = ref<SVGSVGElement | null>(null);
const plotEl = ref<HTMLElement | null>(null);
const tipEl = ref<HTMLElement | null>(null);

const metric = ref<MetricKey>("token");
const visible = ref<Record<string, boolean>>({
  input: true,
  read: true,
  output: true,
  hit: true,
  // 「请求」模式的面积也走这条开关；漏了它会让 layerKeys() 返回空数组，
  // buildNodes 就不生成 #tcg-requests 渐变，面积 fill 落到未解析的 url() → 整块变黑
  requests: true,
});

const legendSeries = computed(() => {
  if (metric.value === "requests") {
    return [
      { key: "requests", label: "请求", token: "--chart-input" },
      { key: "hit", label: "命中率", token: "--chart-hit" },
    ];
  }
  return [
    { key: "input", label: "输入·未命中", token: "--chart-input" },
    { key: "read", label: "缓存命中", token: "--chart-read" },
    { key: "output", label: "输出", token: "--chart-output" },
    { key: "hit", label: "命中率", token: "--chart-hit" },
  ];
});

/** 每个桶归一化后的数值 */
type Row = {
  label: string;
  input: number;
  read: number;
  output: number;
  requests: number;
  hit: number | null;
};

const rows = computed<Row[]>(() => {
  const n = props.labels.length;
  const out: Row[] = [];
  for (let i = 0; i < n; i++) {
    const h = props.hitRate?.[i];
    out.push({
      label: props.labels[i] ?? "",
      input: Number(props.input?.[i]) || 0,
      read: Number(props.read?.[i]) || 0,
      output: Number(props.output?.[i]) || 0,
      requests: Number(props.requests?.[i]) || 0,
      // 缺值断线：0 与「没数据」语义不同，绝不能把没数据画成 0
      hit: h == null || !Number.isFinite(h) ? null : Number(h),
    });
  }
  return out;
});

const isEmpty = computed(() => {
  if (!rows.value.length) return true;
  return rows.value.every(
    (r) => r.input === 0 && r.read === 0 && r.output === 0 && r.requests === 0
  );
});

const ariaLabel = computed(() => {
  const n = rows.value.length;
  if (!n) return "Token 与缓存命中率趋势图，暂无数据";
  const last = rows.value[n - 1];
  return (
    `Token 与缓存命中率趋势图，共 ${n} 个数据点，` +
    `末点 ${last.label}：输入 ${fmtNum(last.input)}、缓存命中 ${fmtNum(last.read)}、输出 ${fmtNum(last.output)}。` +
    "命中率 = 缓存读 /（缓存读 + 输入）。"
  );
});

// ---------- 几何与视图状态 ----------
const PAD_L = 46;
const PAD_R = 40;
const PAD_T = 10;
const PAD_B = 22;

type View = { a: number; b: number };
let view: View = { a: 0, b: 0 };
let userZoom = false;
/** 上一帧的数据快照，用于刷新时保留缩放 */
let lastTickCount = 0;

let palette = readPalette();

function cssVar(name: string, fallback: string): string {
  if (typeof window === "undefined") return fallback;
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return v || fallback;
}

function readPalette() {
  return {
    input: cssVar("--chart-input", "#9aa3b2"),
    read: cssVar("--chart-read", "#4f8cff"),
    output: cssVar("--chart-output", "#f5a623"),
    hit: cssVar("--chart-hit", "#1fab6b"),
    grid: cssVar("--chart-grid", "rgba(255,255,255,.05)"),
    text: cssVar("--chart-text", "#5f6c85"),
    cross: cssVar("--chart-crosshair", "rgba(255,255,255,.3)"),
    tipBg: cssVar("--chart-tooltip-bg", "rgba(16,23,42,.96)"),
    tipBorder: cssVar("--chart-tooltip-border", "#2b3a5c"),
    panel: cssVar("--ink-1", "#10172a"),
    muted: cssVar("--txt-2", "#93a0b8"),
  };
}

function el(tag: string, attrs?: Record<string, string | number>): SVGElement {
  const n = document.createElementNS(SVG_NS, tag);
  if (attrs) {
    for (const k of Object.keys(attrs)) n.setAttribute(k, String(attrs[k]));
  }
  return n;
}

/** 1/1.5/2/2.5/3/4/5/6/8/10 ×10ⁿ 的「好看」刻度，返回 [0, …, ≥max] */
function niceTicks(max: number, count: number): number[] {
  if (!(max > 0)) return [0, 1];
  const raw = max / Math.max(1, count);
  const p = Math.pow(10, Math.floor(Math.log10(raw)));
  const mant = raw / p;
  const CAND = [1, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10];
  let m = CAND[CAND.length - 1];
  for (const c of CAND) {
    if (mant <= c + 1e-9) {
      m = c;
      break;
    }
  }
  const step = m * p;
  const n = Math.max(1, Math.ceil((max - step * 1e-9) / step));
  const out: number[] = [];
  for (let i = 0; i <= n; i++) out.push(Math.round(i * step * 1e6) / 1e6);
  return out.length < 2 ? [0, max] : out;
}

/**
 * Fritsch–Carlson 单调三次插值路径。
 * 关键：切线由相邻斜率决定，控制点**不夹回** [lo, hi]——夹了就会削平真实峰值。
 */
function curveTo(pts: [number, number][], move = true): string {
  const n = pts.length;
  if (!n) return "";
  let d = (move ? "M" : "L") + pts[0][0].toFixed(1) + "," + pts[0][1].toFixed(1);
  if (n === 1) return d;
  const m: number[] = [];
  for (let i = 0; i < n - 1; i++) {
    const dx = pts[i + 1][0] - pts[i][0];
    m.push(dx ? (pts[i + 1][1] - pts[i][1]) / dx : 0);
  }
  const t: number[] = [];
  t[0] = m[0];
  t[n - 1] = m[n - 2];
  for (let i = 1; i < n - 1; i++) {
    if (m[i - 1] * m[i] <= 0) {
      t[i] = 0;
    } else {
      const a = (m[i - 1] + m[i]) / 2;
      const ratio = a / m[i];
      t[i] = ratio > 3 ? m[i] * 3 : ratio < -3 ? m[i] * -3 : a;
    }
  }
  for (let i = 0; i < n - 1; i++) {
    const p0 = pts[i];
    const p1 = pts[i + 1];
    const dx2 = (p1[0] - p0[0]) / 3;
    d +=
      " C" + (p0[0] + dx2).toFixed(1) + "," + (p0[1] + t[i] * dx2).toFixed(1) +
      " " + (p1[0] - dx2).toFixed(1) + "," + (p1[1] - t[i + 1] * dx2).toFixed(1) +
      " " + p1[0].toFixed(1) + "," + p1[1].toFixed(1);
  }
  return d;
}

function areaD(top: [number, number][], bottom: [number, number][]): string {
  if (!top.length) return "";
  let d = curveTo(top, true);
  const rev = bottom.slice().reverse();
  for (const p of rev) d += " L" + p[0].toFixed(1) + "," + p[1].toFixed(1);
  return d + " Z";
}

function esc(s: string): string {
  return String(s).replace(/[&<>"']/g, (c) =>
    c === "&" ? "&amp;" : c === "<" ? "&lt;" : c === ">" ? "&gt;" : c === '"' ? "&quot;" : "&#39;"
  );
}

// ---------- 节点缓存（in-place 更新） ----------
type Nodes = {
  defs: SVGDefsElement;
  clip: SVGRectElement;
  gridG: SVGGElement;
  minorG: SVGGElement;
  areaG: SVGGElement;
  lineG: SVGGElement;
  dotG: SVGGElement;
  hitPath: SVGPathElement;
  xG: SVGGElement;
  yLabG: SVGGElement;
  rLabG: SVGGElement;
  cutG: SVGGElement;
  cutLine: SVGLineElement;
  cutShade: SVGRectElement;
  cutLab: SVGTextElement;
  crossV: SVGLineElement;
  crossH: SVGLineElement;
  hoverG: SVGGElement;
  key: string;
};
let nodes: Nodes | null = null;
let geo: {
  w: number;
  h: number;
  plotW: number;
  plotH: number;
  a: number;
  b: number;
  yMax: number;
  xAt: (i: number) => number;
  yAt: (v: number) => number;
  rYAt: (v: number) => number;
} | null = null;

let rafId = 0;
let hoverIdx = -1;
let hoverPy: number | null = null;
let dragging: { x: number; view: View } | null = null;
let resizeObs: ResizeObserver | null = null;
let resizeTimer: number | null = null;

function layerKeys(): string[] {
  if (metric.value === "requests") return visible.value.requests ? ["requests"] : [];
  return (["input", "read", "output"] as const).filter((k) => visible.value[k]);
}

function buildNodes(w: number, h: number): Nodes {
  const svg = svgEl.value!;
  svg.setAttribute("width", String(w));
  svg.setAttribute("height", String(h));
  svg.replaceChildren();

  const defs = el("defs") as SVGDefsElement;
  const keys = layerKeys();
  const colors: Record<string, string> = {
    input: palette.input,
    read: palette.read,
    output: palette.output,
    requests: palette.input,
  };
  for (const k of keys) {
    const g = el("linearGradient", {
      id: `tcg-${k}`,
      x1: "0",
      y1: "0",
      x2: "0",
      y2: "1",
    }) as SVGLinearGradientElement;
    const s1 = el("stop", { offset: "0%", "stop-opacity": "0.82" });
    s1.style.stopColor = colors[k] || palette.input;
    const s2 = el("stop", { offset: "100%", "stop-opacity": "0.3" });
    s2.style.stopColor = colors[k] || palette.input;
    g.appendChild(s1);
    g.appendChild(s2);
    defs.appendChild(g);
  }
  const clipPath = el("clipPath", { id: "tc-clip" });
  const clip = el("rect", { x: PAD_L, y: PAD_T, width: Math.max(0, w - PAD_L - PAD_R), height: Math.max(0, h - PAD_T - PAD_B) }) as SVGRectElement;
  clipPath.appendChild(clip);
  defs.appendChild(clipPath);
  svg.appendChild(defs);

  const minorG = el("g") as SVGGElement;
  const gridG = el("g") as SVGGElement;
  const areaG = el("g") as SVGGElement;
  const lineG = el("g") as SVGGElement;
  const dotG = el("g") as SVGGElement;
  const hoverG = el("g") as SVGGElement;
  const xG = el("g") as SVGGElement;
  const yLabG = el("g") as SVGGElement;
  const rLabG = el("g") as SVGGElement;
  svg.appendChild(minorG);
  svg.appendChild(gridG);

  const contentG = el("g") as SVGGElement;
  contentG.setAttribute("clip-path", "url(#tc-clip)");
  contentG.appendChild(areaG);
  contentG.appendChild(lineG);
  contentG.appendChild(dotG);
  svg.appendChild(contentG);

  // 命中率虚线也裁进绘图区
  const hitPath = el("path", { fill: "none" }) as SVGPathElement;
  hitPath.style.stroke = palette.hit;
  hitPath.style.strokeWidth = "1.6";
  hitPath.style.strokeDasharray = "4 3";
  hitPath.style.strokeOpacity = "0.9";
  hitPath.style.strokeLinejoin = "round";
  const hitWrap = el("g") as SVGGElement;
  hitWrap.setAttribute("clip-path", "url(#tc-clip)");
  hitWrap.appendChild(hitPath);
  svg.appendChild(hitWrap);

  // 待结算切线与斜纹
  const cutG = el("g") as SVGGElement;
  cutG.style.display = "none";
  const cutShade = el("rect", { y: PAD_T, height: Math.max(0, h - PAD_T - PAD_B) }) as SVGRectElement;
  cutShade.setAttribute("fill", "url(#tc-hatch)");
  const cutLine = el("line", { y1: PAD_T, y2: h - PAD_B }) as SVGLineElement;
  cutLine.style.stroke = palette.text;
  cutLine.style.strokeWidth = "1";
  cutLine.style.strokeDasharray = "3 3";
  const cutLab = el("text", {}) as SVGTextElement;
  cutLab.style.fill = palette.muted;
  cutLab.style.fontSize = "9.5px";
  cutLab.style.fontFamily = "var(--font-mono)";
  cutLab.style.letterSpacing = ".02em";
  cutG.appendChild(cutShade);
  cutG.appendChild(cutLine);
  cutG.appendChild(cutLab);
  svg.appendChild(cutG);

  // 斜纹 pattern
  const pat = el("pattern", { id: "tc-hatch", width: "6", height: "6", patternUnits: "userSpaceOnUse", patternTransform: "rotate(45)" });
  const pl = el("line", { x1: "0", y1: "0", x2: "0", y2: "6" });
  pl.style.stroke = palette.grid;
  pl.style.strokeWidth = "1.4";
  pat.appendChild(pl);
  defs.appendChild(pat);

  svg.appendChild(xG);
  svg.appendChild(yLabG);
  svg.appendChild(rLabG);
  svg.appendChild(hoverG);

  const crossV = el("line", { y1: PAD_T, y2: h - PAD_B }) as SVGLineElement;
  crossV.style.stroke = palette.cross;
  crossV.style.strokeWidth = "1";
  crossV.style.strokeDasharray = "3 3";
  crossV.style.display = "none";
  const crossH = el("line", { x1: PAD_L, x2: w - PAD_R }) as SVGLineElement;
  crossH.style.stroke = palette.cross;
  crossH.style.strokeWidth = "1";
  crossH.style.strokeDasharray = "3 3";
  crossH.style.display = "none";
  svg.appendChild(crossV);
  svg.appendChild(crossH);

  return {
    defs,
    clip,
    gridG,
    minorG,
    areaG,
    lineG,
    dotG,
    hitPath,
    xG,
    yLabG,
    rLabG,
    cutG,
    cutLine,
    cutShade,
    cutLab,
    crossV,
    crossH,
    hoverG,
    key: `${w}x${h}|${palette.read}|${keys.join(",")}|${visible.value.hit}`,
  };
}

function textNode(x: number, y: number, s: string, anchor = "start"): SVGTextElement {
  const n = el("text", { x: x.toFixed(1), y: y.toFixed(1), "text-anchor": anchor }) as SVGTextElement;
  n.style.fill = palette.text;
  n.style.fontSize = "9.5px";
  n.style.fontFamily = "var(--font-mono)";
  n.style.fontVariantNumeric = "tabular-nums";
  n.style.letterSpacing = ".02em";
  n.textContent = s;
  return n;
}

function draw() {
  rafId = 0;
  const svg = svgEl.value;
  const plot = plotEl.value;
  if (!svg || !plot) return;
  const w = Math.round(plot.clientWidth);
  if (w < 80) return; // 隐藏 / 尚未布局：跳过，别画一张 0 宽的图
  const h = props.height;
  const plotW = Math.max(10, w - PAD_L - PAD_R);
  const plotH = Math.max(10, h - PAD_T - PAD_B);
  const data = rows.value;
  const n = data.length;
  if (!n) {
    if (nodes) nodes.key = "";
    svg.replaceChildren();
    return;
  }

  palette = readPalette();
  const keys = layerKeys();
  const wantKey = `${w}x${h}|${palette.read}|${keys.join(",")}|${visible.value.hit}`;
  if (!nodes || nodes.key !== wantKey) {
    nodes = buildNodes(w, h);
  }
  const nd = nodes;

  // 视图窗口（索引空间）：首帧 / 数据量变化时重置到全量
  if (!view.b || view.b <= view.a) view = { a: 0, b: Math.max(MIN_SPAN_POINTS, n - 1) };
  if (n !== lastTickCount) {
    // 数据刷新：尽量保留缩放，只在跨度/尾部明显变化时复位
    if (!userZoom || n !== lastTickCount) {
      if (!userZoom || Math.abs((view.b - view.a) - (n - 1)) > Math.max(2, (n - 1) * 0.05)) {
        view = { a: 0, b: Math.max(MIN_SPAN_POINTS, n - 1) };
        userZoom = false;
      }
    }
    lastTickCount = n;
  }
  const a = Math.max(0, Math.min(view.a, n - 2));
  const b = Math.max(a + 1, Math.min(view.b, n - 1));
  view = { a, b };
  const span = Math.max(1e-9, b - a);
  const xAt = (i: number) => PAD_L + ((i - a) / span) * plotW;

  // 待结算：最后一个桶切出曲线
  const nCut = props.pending && n > 1 ? n - 1 : n;

  // y 轴上限
  let maxV = 0;
  for (let i = 0; i < nCut; i++) {
    const r = data[i];
    if (metric.value === "requests") maxV = Math.max(maxV, r.requests);
    else if (keys.length) {
      let t = 0;
      for (const k of keys) t += (r as any)[k] as number;
      maxV = Math.max(maxV, t);
    }
  }
  const ticks = niceTicks(maxV * 1.08 || 1, 4);
  const yMax = ticks[ticks.length - 1] || 1;
  const yAt = (v: number) => PAD_T + plotH * (1 - (v || 0) / yMax);
  const rYAt = (v: number) => PAD_T + plotH * (1 - Math.max(0, Math.min(1, v || 0)));

  geo = { w, h, plotW, plotH, a, b, yMax, xAt, yAt, rYAt };

  // ---- 网格 + 左轴刻度（5 条） ----
  nd.gridG.replaceChildren();
  nd.minorG.replaceChildren();
  const G = 4;
  for (let g = 0; g <= G; g++) {
    const gv = (yMax * g) / G;
    const gy = yAt(gv);
    const gl = el("line", { x1: PAD_L, x2: w - PAD_R, y1: gy.toFixed(1), y2: gy.toFixed(1) });
    gl.style.stroke = palette.grid;
    gl.style.strokeWidth = g === 0 ? "1" : "1";
    nd.gridG.appendChild(gl);
    const lbl = textNode(PAD_L - 8, gy + 3.5, fmtNum(gv), "end");
    nd.gridG.appendChild(lbl);
    // 次网格（虚线）
    if (g < G) {
      const my = yAt((yMax * (g + 0.5)) / G);
      const ml = el("line", { x1: PAD_L, x2: w - PAD_R, y1: my.toFixed(1), y2: my.toFixed(1) });
      ml.style.stroke = palette.grid;
      ml.style.strokeWidth = "1";
      ml.style.strokeDasharray = "2 4";
      ml.style.opacity = "0.55";
      nd.minorG.appendChild(ml);
    }
  }

  // ---- 右轴：0 / 50 / 100% ----
  nd.rLabG.replaceChildren();
  [0, 0.5, 1].forEach((v) => {
    const y = rYAt(v);
    const t = textNode(w - PAD_R + 8, y + 3.5, `${Math.round(v * 100)}%`, "start");
    nd.rLabG.appendChild(t);
  });

  // ---- 堆叠面积 ----
  nd.areaG.replaceChildren();
  nd.lineG.replaceChildren();
  nd.dotG.replaceChildren();
  const idxs: number[] = [];
  for (let i = Math.max(0, Math.floor(a) - 2); i <= Math.min(n - 1, Math.ceil(b) + 2); i++) idxs.push(i);

  if (metric.value === "token") {
    const cum: number[] = new Array(idxs.length).fill(0);
    for (const k of keys) {
      const top: [number, number][] = [];
      const bot: [number, number][] = [];
      idxs.forEach((i, j) => {
        const v = (data[i] as any)[k] as number;
        const base = cum[j];
        bot.push([xAt(i), yAt(base)]);
        top.push([xAt(i), yAt(base + v)]);
        cum[j] = base + v;
      });
      const area = el("path", { d: areaD(top, bot) }) as SVGPathElement;
      area.setAttribute("fill", `url(#tcg-${k})`);
      nd.areaG.appendChild(area);
      const line = el("path", { d: curveTo(top, true) }) as SVGPathElement;
      line.setAttribute("fill", "none");
      line.style.stroke = (palette as any)[k] || palette.input;
      line.style.strokeWidth = "1.6";
      line.style.strokeLinejoin = "round";
      line.style.strokeLinecap = "round";
      nd.lineG.appendChild(line);
    }
    // 上沿数据点（总消耗）——单条点列比逐序列散点干净得多；
    // 间距太小就不画（否则点糊成一条噪声虚线）
    const gap = plotW / Math.max(1, span);
    if (gap >= DOT_MIN_GAP) {
      const total: [number, number][] = [];
      idxs.forEach((i) => {
        let t = 0;
        for (const k of keys) t += (data[i] as any)[k] as number;
        total.push([xAt(i), yAt(t)]);
      });
      total.forEach(([x, y]) => {
        const c = el("circle", { cx: x.toFixed(2), cy: y.toFixed(2), r: "2" }) as SVGCircleElement;
        c.style.fill = palette.panel;
        c.style.stroke = palette.muted;
        c.style.strokeWidth = "1.2";
        nd.dotG.appendChild(c);
      });
    }
  } else if (visible.value.requests) {
    // 请求模式：单层面积（关掉「请求」chip 时不画面积，只留命中率虚线）
    const top: [number, number][] = [];
    const bot: [number, number][] = [];
    idxs.forEach((i) => {
      bot.push([xAt(i), yAt(0)]);
      top.push([xAt(i), yAt(data[i].requests)]);
    });
    const area = el("path", { d: areaD(top, bot) }) as SVGPathElement;
    area.setAttribute("fill", "url(#tcg-requests)");
    nd.areaG.appendChild(area);
    const line = el("path", { d: curveTo(top, true) }) as SVGPathElement;
    line.setAttribute("fill", "none");
    line.style.stroke = palette.input;
    line.style.strokeWidth = "1.6";
    nd.lineG.appendChild(line);
  }

  // ---- 命中率虚线（缺值断线） ----
  if (visible.value.hit) {
    nd.hitPath.style.display = "";
    const segs: [number, number][][] = [];
    let cur: [number, number][] = [];
    for (let i = Math.max(0, Math.floor(a) - 2); i <= Math.min(nCut - 1, Math.ceil(b) + 2); i++) {
      const v = data[i].hit;
      if (v == null) {
        if (cur.length) {
          segs.push(cur);
          cur = [];
        }
        continue;
      }
      cur.push([xAt(i), rYAt(v)]);
    }
    if (cur.length) segs.push(cur);
    let d = "";
    for (const s of segs) {
      if (s.length === 1) {
        d += ` M${s[0][0].toFixed(1)},${s[0][1].toFixed(1)} L${(s[0][0] + 0.6).toFixed(1)},${s[0][1].toFixed(1)}`;
      } else {
        d += " " + curveTo(s, true);
      }
    }
    nd.hitPath.setAttribute("d", d.trim());
  } else {
    nd.hitPath.style.display = "none";
    nd.hitPath.setAttribute("d", "");
  }

  // ---- 待结算切线 + 斜纹 ----
  if (props.pending && n > 1) {
    const cutX = Math.min(w - PAD_R, xAt(n - 1) - (plotW / span) * 0.5);
    if (cutX > PAD_L && cutX < w - PAD_R) {
      nd.cutG.style.display = "";
      nd.cutLine.setAttribute("x1", cutX.toFixed(1));
      nd.cutLine.setAttribute("x2", cutX.toFixed(1));
      nd.cutShade.setAttribute("x", cutX.toFixed(1));
      nd.cutShade.setAttribute("width", Math.max(0, w - PAD_R - cutX).toFixed(1));
      nd.cutLab.setAttribute("x", Math.max(PAD_L, cutX - 6).toFixed(1));
      nd.cutLab.setAttribute("y", (PAD_T + 10).toFixed(1));
      nd.cutLab.setAttribute("text-anchor", "end");
      nd.cutLab.textContent = "末桶未结算";
    } else {
      nd.cutG.style.display = "none";
    }
  } else {
    nd.cutG.style.display = "none";
  }

  // ---- 横轴刻度 ----
  nd.xG.replaceChildren();
  const wantTicks = Math.max(2, Math.min(7, Math.floor(plotW / 72)));
  const stepIdx = span / (wantTicks - 1);
  for (let t = 0; t < wantTicks; t++) {
    const i = a + t * stepIdx;
    const ii = Math.round(Math.min(n - 1, Math.max(0, i)));
    const x = xAt(i);
    const anchor = t === 0 ? "start" : t === wantTicks - 1 ? "end" : "middle";
    const lbl = textNode(t === 0 ? PAD_L : t === wantTicks - 1 ? w - PAD_R : x, h - PAD_B + 14, data[ii]?.label ?? "", anchor);
    nd.xG.appendChild(lbl);
  }

  // 缩放提示
  updateZoomChip();

  // 悬停态重绘（数据刷新时保持位置）
  if (hoverIdx >= 0) paintHover(Math.min(n - 1, hoverIdx), hoverPy);
}

function scheduleDraw() {
  if (rafId) return;
  rafId = requestAnimationFrame(draw);
}

// ---------- 缩放 / 平移 ----------
const zoomChip = ref("");

function updateZoomChip() {
  const n = rows.value.length;
  if (!userZoom || n < 2) {
    zoomChip.value = "";
    return;
  }
  const spanPct = Math.round(((view.b - view.a) / Math.max(1, n - 1)) * 100);
  const pts = Math.round(view.b - view.a) + 1;
  zoomChip.value = `已放大 · 显示 ${pts} 个点（占区间 ${spanPct}%）`;
}

function resetZoom() {
  const n = rows.value.length;
  view = { a: 0, b: Math.max(MIN_SPAN_POINTS, n - 1) };
  userZoom = false;
  hoverIdx = -1;
  hideTip();
  draw();
}

function setMetric(k: MetricKey) {
  if (metric.value === k) return;
  metric.value = k;
  nextTick(() => {
    lastTickCount = 0;
    draw();
  });
}

function toggleSeries(key: string) {
  visible.value[key] = !visible.value[key];
  // 至少保留一条 token 序列，否则面积图没意义
  if (metric.value === "token" && !visible.value.input && !visible.value.read && !visible.value.output) {
    visible.value[key] = true;
  }
  nextTick(() => {
    lastTickCount = 0;
    draw();
  });
}

function pointAt(ev: PointerEvent | WheelEvent | MouseEvent) {
  const rect = svgEl.value!.getBoundingClientRect();
  return { x: ev.clientX - rect.left, y: ev.clientY - rect.top };
}

function nearestIndex(px: number): number {
  if (!geo) return -1;
  const n = rows.value.length;
  const frac = (px - PAD_L) / Math.max(1, geo.plotW);
  const i = Math.round(geo.a + frac * (geo.b - geo.a));
  if (i < 0 || i >= n) return -1;
  const gap = geo.plotW / Math.max(1, geo.b - geo.a);
  if (Math.abs(geo.xAt(i) - px) > Math.max(18, gap / 2)) return -1;
  return i;
}

function hideTip() {
  const tip = tipEl.value;
  if (tip) tip.hidden = true;
  if (nodes) {
    nodes.crossV.style.display = "none";
    nodes.crossH.style.display = "none";
    nodes.hoverG.replaceChildren();
  }
  hoverIdx = -1;
  hoverPy = null;
}

function paintHover(idx: number, py: number | null) {
  const nd = nodes;
  const svg = svgEl.value;
  const tip = tipEl.value;
  if (!nd || !svg || !geo) return;
  const data = rows.value;
  if (idx < 0 || idx >= data.length) {
    hideTip();
    return;
  }
  hoverIdx = idx;
  hoverPy = py;
  const x = geo.xAt(idx);
  nd.crossV.style.display = "";
  nd.crossV.setAttribute("x1", x.toFixed(1));
  nd.crossV.setAttribute("x2", x.toFixed(1));
  if (py != null && py >= PAD_T && py <= PAD_T + geo.plotH) {
    nd.crossH.style.display = "";
    nd.crossH.setAttribute("y1", py.toFixed(1));
    nd.crossH.setAttribute("y2", py.toFixed(1));
  } else {
    nd.crossH.style.display = "none";
  }

  nd.hoverG.replaceChildren();
  const r = data[idx];
  const dots: { color: string; cy: number }[] = [];
  if (metric.value === "requests") {
    dots.push({ color: palette.input, cy: geo.yAt(r.requests) });
  } else {
    let cum = 0;
    for (const k of layerKeys()) {
      const v = (r as any)[k] as number;
      cum += v;
      if (v > 0) dots.push({ color: (palette as any)[k] || palette.input, cy: geo.yAt(cum - v / 2) });
    }
  }
  if (r.hit != null && visible.value.hit) dots.push({ color: palette.hit, cy: geo.rYAt(r.hit) });

  for (const d of dots) {
    const c = el("circle", { cx: x.toFixed(2), cy: d.cy.toFixed(2), r: "3" }) as SVGCircleElement;
    c.style.fill = palette.panel;
    c.style.stroke = d.color;
    c.style.strokeWidth = "2";
    nd.hoverG.appendChild(c);
  }

  if (!tip) return;
  // 全部文本先 esc 再进 innerHTML
  const lines: string[] = [];
  if (metric.value === "requests") {
    lines.push(`<div class="tr"><span><i style="background:${esc(palette.input)}"></i>请求</span><b>${esc(fmtNum(r.requests))}</b></div>`);
  } else {
    const total = r.input + r.read + r.output;
    if (visible.value.input) lines.push(`<div class="tr"><span><i style="background:${esc(palette.input)}"></i>输入·未命中</span><b>${esc(fmtNum(r.input))}</b></div>`);
    if (visible.value.read) lines.push(`<div class="tr"><span><i style="background:${esc(palette.read)}"></i>缓存命中</span><b>${esc(fmtNum(r.read))}</b></div>`);
    if (visible.value.output) lines.push(`<div class="tr"><span><i style="background:${esc(palette.output)}"></i>输出</span><b>${esc(fmtNum(r.output))}</b></div>`);
    lines.push(`<div class="tr total"><span>合计</span><b>${esc(fmtNum(total))}</b></div>`);
  }
  if (r.hit != null) {
    lines.push(`<div class="tr"><span><i style="background:${esc(palette.hit)}"></i>命中率</span><b>${(r.hit * 100).toFixed(1)}%</b></div>`);
  }
  tip.innerHTML = `<div class="th">${esc(r.label)}</div>${lines.join("")}`;
  tip.hidden = false;
  // 贴指针但不越出容器
  const tw = tip.offsetWidth || 150;
  const plotW = geo.w;
  let left = x + 14;
  if (left + tw > plotW - 4) left = x - tw - 14;
  if (left < 4) left = 4;
  const th = tip.offsetHeight || 80;
  const top = Math.min(Math.max(4, PAD_T + 4), Math.max(4, geo.h - th - 4));
  tip.style.left = `${left}px`;
  tip.style.top = `${top}px`;
}

function onWheel(ev: WheelEvent) {
  ev.preventDefault();
  if (!geo) return;
  const n = rows.value.length;
  if (n < 3) return;
  // 自适应：触控板/鼠标滚轮都按方向取固定倍率
  const factor = (ev.deltaY || 0) > 0 ? 1.3 : 0.77;
  const { x } = pointAt(ev);
  const domSpan = n - 1;
  const span = view.b - view.a;
  const next = Math.max(2, Math.min(domSpan, span * factor));
  const ratio = Math.max(0, Math.min(1, (geo.a + ((x - PAD_L) / Math.max(1, geo.plotW)) * span - view.a) / Math.max(1e-9, span)));
  let na = view.a + ((x - PAD_L) / Math.max(1, geo.plotW)) * span - next * ratio;
  na = Math.max(0, Math.min(na, n - 1 - next));
  view = { a: na, b: na + next };
  userZoom = true;
  scheduleDraw();
}

function onPointerDown(ev: PointerEvent) {
  if (ev.button !== 0) return;
  const p = pointAt(ev);
  paintHover(nearestIndex(p.x), p.y);
  try {
    svgEl.value?.setPointerCapture(ev.pointerId);
  } catch {
    /* 某些浏览器不支持隐式捕获，忽略 */
  }
  dragging = { x: ev.clientX, view: { a: view.a, b: view.b } };
  if (svgEl.value) svgEl.value.style.cursor = "grabbing";
}

function onPointerMove(ev: PointerEvent) {
  if (!geo) return;
  const p = pointAt(ev);
  if (dragging) {
    const span = dragging.view.b - dragging.view.a;
    const dt = ((ev.clientX - dragging.x) / Math.max(1, geo.plotW)) * span;
    const n = rows.value.length;
    let na = dragging.view.a - dt;
    na = Math.max(0, Math.min(na, n - 1 - span));
    view = { a: na, b: na + span };
    userZoom = true;
    scheduleDraw();
    return;
  }
  paintHover(nearestIndex(p.x), p.y);
}

function onPointerUp(ev: PointerEvent) {
  if (dragging) {
    dragging = null;
    if (svgEl.value) svgEl.value.style.cursor = "";
    try {
      svgEl.value?.releasePointerCapture(ev.pointerId);
    } catch {
      /* 已释放 */
    }
  }
}

function onLeave() {
  if (dragging) return;
  hideTip();
}

function bind() {
  const svg = svgEl.value;
  if (!svg) return;
  // 触屏没有 hover，滚轮缩放也没意义：跳过（(pointer: coarse)）
  const coarse = typeof window !== "undefined" && window.matchMedia?.("(pointer: coarse)").matches;
  if (!coarse) {
    svg.addEventListener("wheel", onWheel, { passive: false });
    svg.addEventListener("dblclick", resetZoom);
  }
  svg.addEventListener("pointerdown", onPointerDown);
  svg.addEventListener("pointermove", onPointerMove);
  svg.addEventListener("pointerup", onPointerUp);
  svg.addEventListener("pointercancel", onPointerUp);
  svg.addEventListener("pointerleave", onLeave);
}

function observeResize() {
  if (typeof ResizeObserver === "undefined" || !plotEl.value) return;
  resizeObs = new ResizeObserver(() => {
    // 120ms 防抖：拖窗口时不要每帧重排
    if (resizeTimer) window.clearTimeout(resizeTimer);
    resizeTimer = window.setTimeout(() => {
      resizeTimer = null;
      nodes = null;
      scheduleDraw();
    }, 120);
  });
  resizeObs.observe(plotEl.value);
}

const prefersReduced =
  typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

onMounted(() => {
  bind();
  observeResize();
  lastTickCount = 0;
  draw();
  if (!prefersReduced) {
    svgEl.value?.classList.add("ov-fade");
  }
});

onBeforeUnmount(() => {
  if (rafId) cancelAnimationFrame(rafId);
  if (resizeTimer) window.clearTimeout(resizeTimer);
  resizeObs?.disconnect();
  resizeObs = null;
  const svg = svgEl.value;
  if (svg) {
    svg.removeEventListener("wheel", onWheel);
    svg.removeEventListener("dblclick", resetZoom);
    svg.removeEventListener("pointerdown", onPointerDown);
    svg.removeEventListener("pointermove", onPointerMove);
    svg.removeEventListener("pointerup", onPointerUp);
    svg.removeEventListener("pointercancel", onPointerUp);
    svg.removeEventListener("pointerleave", onLeave);
  }
  nodes = null;
});

watch(
  () => [props.labels, props.input, props.read, props.output, props.hitRate, props.requests, props.pending],
  () => {
    // 数据刷新：保留缩放（尾桶只往后挪一点点时不做任何重置）
    scheduleDraw();
  },
  { deep: false }
);

watch(
  () => props.theme,
  () => {
    palette = readPalette();
    nodes = null;
    scheduleDraw();
  }
);

watch(
  () => props.height,
  () => {
    nodes = null;
    scheduleDraw();
  }
);

watch(
  () => props.resetKey,
  () => resetZoom()
);
</script>

<style scoped>
.tc { display: flex; flex-direction: column; gap: var(--sp-2); }

/* 控制行：左指标分段（.seg）、右四系列开关（.chips），一行放下，
   中间用 space-between 顶开——窄窗下也不换行（宽度不够时右侧 chips 自行收缩）。 */
.tc-head {
  display: flex; align-items: center; justify-content: space-between;
  gap: 8px; margin-bottom: 6px;
}

.tc-head .seg {
  display: inline-flex; padding: 2px; gap: 1px; flex: none;
  background: var(--ink-2); border: 1px solid var(--line); border-radius: var(--r-sm);
}
.tc-head .seg button {
  padding: 3px 8px; border-radius: 5px;
  font-size: var(--fs-label); color: var(--txt-3);
  transition: background var(--t-hover), color var(--t-hover);
}
.tc-head .seg button:hover { color: var(--txt-2); }
.tc-head .seg button.on { background: var(--ink-0); color: var(--txt); font-weight: 600; box-shadow: var(--sh-soft); }
.tc-head .seg button:focus-visible { outline: none; box-shadow: var(--focus-ring); }

.tc-head .chips { display: flex; align-items: center; gap: 1px; min-width: 0; overflow: hidden; }
.tc-head .chip {
  display: inline-flex; align-items: center; gap: 4px; flex: none;
  padding: 3px 5px; border-radius: var(--r-xs);
  font-size: var(--fs-fine); color: var(--txt-2);
  transition: opacity var(--t-hover), background var(--t-hover), color var(--t-hover);
}
.tc-head .chip:hover { color: var(--txt); }
.tc-head .chip.off { opacity: 0.32; }
.tc-head .chip:focus-visible { outline: none; box-shadow: var(--focus-ring); }
/* 系列色块必须与统计页图例、四段占比条同色：都取 --c-* */
.tc-head .chip i { width: 6px; height: 6px; border-radius: 2px; flex: none; }
.tc-head .chip i.input { background: var(--c-miss); }
.tc-head .chip i.read { background: var(--c-read); }
.tc-head .chip i.output { background: var(--c-out); }
.tc-head .chip i.hit { background: var(--c-hit); }

.tc-plot { position: relative; width: 100%; }
.tc-svg { display: block; width: 100%; }
.tc-svg.ov-fade { animation: ov-fade 0.24s ease-out; }
@keyframes ov-fade { from { opacity: 0.35; } to { opacity: 1; } }

.tc-tip {
  position: absolute; z-index: 5; pointer-events: none;
  min-width: 132px; padding: 7px 9px;
  background: var(--chart-tooltip-bg);
  border: 1px solid var(--chart-tooltip-border);
  border-radius: var(--r-sm);
  box-shadow: var(--shadow);
  backdrop-filter: blur(10px);
  font-size: var(--fs-label); line-height: 1.5;
  color: var(--txt);
}
.tc-tip :deep(.th) {
  color: var(--txt-2); font-family: var(--font-mono);
  font-size: var(--fs-fine); letter-spacing: 0.02em; font-variant-numeric: tabular-nums;
  margin-bottom: 4px;
}
.tc-tip :deep(.tr) { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
.tc-tip :deep(.tr span) { display: inline-flex; align-items: center; gap: 5px; color: var(--txt-2); white-space: nowrap; }
.tc-tip :deep(.tr i) { width: 8px; height: 8px; border-radius: 2px; flex: none; }
.tc-tip :deep(.tr b) { font-family: var(--font-mono); font-variant-numeric: tabular-nums; font-weight: 600; }
.tc-tip :deep(.tr.total) {
  margin-top: 4px; padding-top: 4px;
  border-top: 1px solid var(--line);
}

.tc-empty {
  position: absolute; inset: 0;
  display: flex; align-items: center; justify-content: center;
  margin: 6px 0;
  border: 1px dashed var(--line-2);
  border-radius: var(--r-sm);
  color: var(--txt-3); font-size: var(--fs-body);
  background: var(--ink-1);
}

.tc-foot { display: flex; align-items: center; gap: var(--sp-2); margin-top: 4px; }
.tc-zoom {
  padding: 2px 8px; border-radius: 999px;
  border: 1px solid var(--line-2); background: transparent;
  font-family: var(--font-mono); font-size: var(--fs-fine);
  letter-spacing: 0.02em; font-variant-numeric: tabular-nums;
  color: var(--txt-2);
  transition: color 0.15s, border-color 0.15s;
}
.tc-zoom:hover { color: var(--txt); border-color: var(--line-2); }
.tc-zoom:focus-visible { outline: none; box-shadow: var(--focus-ring); }

@media (prefers-reduced-motion: reduce) {
  .tc-svg.ov-fade { animation: none; }
  .tc-head .seg button, .tc-head .chip { transition: none; }
}
</style>
