/**
 * 浏览器开发态假数据（仅 `pnpm dev` 直开浏览器时生效）。
 *
 * 真实运行环境是 Tauri 2 WebView，`invoke` 可用；但 `pnpm dev` 在浏览器里打开时
 * 没有 Tauri 运行时，所有命令都会抛错，面板只能看到一片错误态。这里在传输层挂一个
 * 假后端，让 UI 改动能被真实渲染、被肉眼与截图验证。
 *
 * 生效条件：`window.__TAURI_INTERNALS__` 不存在（Tauri 注入）。进了 Tauri 就完全不介入。
 */
type Handler = (args?: Record<string, any>) => any;

const NOW = new Date();
const pad = (n: number) => String(n).padStart(2, "0");
const iso = (d: Date) =>
  `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
// 本地时间戳（不带 Z）：真实后端回的是本地墙钟时间，
// 直接塞 toISOString() 会让「更新于」比页面上的行时间早 8 小时，看起来像时钟错了。
const localStamp = (d: Date) =>
  `${iso(d)}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
const today = iso(NOW);

/** 浏览器 dev 态：URL 带 `?empty-today=1` 时模拟「今日无数据、历史有记录」。
 *  真实库只在新的一天还没写入时才会出现这个状态，而它正是历史入口最容易断的场景，
 *  加个开关让这类 UI 改动能在浏览器里直接复核。 */
const EMPTY_TODAY =
  typeof window !== "undefined" && new URLSearchParams(window.location.search).has("empty-today");
/** 最近有数据的那天：当日无数据时往前挪两天（对应提示条里的「最近 X」）。 */
const LAST_DATA_DAY = iso(new Date(NOW.getTime() - 2 * 86400000));

/** 确定性伪随机：同一个 index 每次都得到同一个值，避免刷新后图形跳动。 */
function rnd(seed: number): number {
  const x = Math.sin(seed * 12.9898) * 43758.5453;
  return x - Math.floor(x);
}

// ---------- 配置 ----------
const ACCOUNTS = [
  { id: "acc-1", name: "aliyun", openai_url: "https://dashscope.aliyuncs.com/compatible-mode/v1", api_key: "sk-dev", anthropic_url: "" },
  { id: "acc-2", name: "oc-zen", openai_url: "https://opencode.ai/zen/v1/chat/completions", api_key: "sk-dev", anthropic_url: "" },
  { id: "acc-3", name: "ds", openai_url: "https://api.deepseek.com", api_key: "sk-dev", anthropic_url: "" },
  {
    id: "acc-4",
    name: "oc-go",
    openai_url: "https://opencode.ai/zen/go/v1",
    api_key: "sk-dev",
    anthropic_url: "",
    quota: { url: "https://opencode.ai/zen/go/v1" },
    quota_source: "opencode-go",
  },
  { id: "acc-5", name: "openrouter", openai_url: "https://openrouter.ai/api/v1", api_key: "sk-dev", anthropic_url: "" },
  { id: "acc-6", name: "wb", openai_url: "http://127.0.0.1:17888/v1", api_key: "sk-dev", anthropic_url: "", context_1m: true },
  { id: "acc-7", name: "step", openai_url: "https://api.stepfun.com/v1/chat/completions", api_key: "sk-dev", anthropic_url: "" },
  { id: "acc-8", name: "qoder", openai_url: "http://127.0.0.1:8790/v1", api_key: "sk-dev", anthropic_url: "", context_1m: true },
];

const SERVICES = [
  {
    id: "svc-2418662b",
    comment: "oc-go",
    account: "acc-4",
    api: "openai-completions",
    client: "openai",
    model: "deepseek-v4.1-flash",
    models: ["omen-alpha", "qwen3.8-flash", "glm-5.3-flash"],
    override_model: false,
    listen_address: 11011,
    context_1m: true,
    max_tokens: 4096,
    pricing: "none",
  },
  {
    id: "svc-8a965168",
    comment: "ds",
    account: "acc-3",
    api: "openai-completions",
    client: "auto",
    model: "deepseek-v4-flash",
    override_model: true,
    listen_address: 11012,
    context_1m: true,
  },
  {
    id: "svc-7e0e4640",
    comment: "codex-ds",
    account: "acc-3",
    api: "openai-responses",
    client: "auto",
    model: "deepseek-v4-flash",
    override_model: true,
    listen_address: 11013,
    context_1m: true,
    upstream_api: "openai-responses",
  },
  {
    id: "svc-3b91a0d4",
    comment: "aliyun-max",
    account: "acc-1",
    api: "openai-completions",
    client: "claude",
    model: "qwen-max",
    override_model: true,
    listen_address: 11014,
  },
  {
    id: "svc-55c7e2f1",
    comment: "openrouter",
    account: "acc-5",
    api: "openai-completions",
    client: "auto",
    model: "anthropic/claude-sonnet-4",
    override_model: true,
    listen_address: 11015,
  },
  {
    id: "svc-9d02c4a7",
    comment: "step-3",
    account: "acc-7",
    api: "openai-completions",
    client: "auto",
    model: "step-3",
    override_model: true,
    listen_address: 11016,
  },
];

const CONFIG = {
  _readme_proxy: "引擎出网代理。不开 TUN 时 reqwest 不读 Windows 系统代理。",
  _readme_retry: "可选。引擎侧自动重试。",
  accounts: ACCOUNTS,
  auth_token: "qs-cc",
  cache_stats_enabled: true,
  cache_stats_retention_days: 90,
  proxy: "",
  retry: { enabled: true, max_attempts: 3 },
  services: SERVICES,
  // 聚合（与 get_status 里那条伪行保持同一份事实：启用、端口 10999、两个参与账号）。
  // 少了这块，聚合页会显示「进程在跑但配置未启用」「配置端口 ≠ 实际监听端口」两个假告警。
  entry: {
    enabled: true,
    listen: true,
    port: 10999,
    auth_token: "",
    accounts: ["acc-4", "acc-3"],
    models: [],
    providers: {},
  },
};

// 运行态：前两个服务在跑，用来同时看到「运行中」和「已停止」两种界面
const RUNNING = new Set(["svc-2418662b", "svc-8a965168"]);

// ---------- 统计 ----------
/** 造一条分钟序列：带早晚高峰形状 + 一点噪声，让堆叠面积和曲线形状都看得清。 */
function minuteSeries(n: number, kind: "minute" | "day") {
  const out: any[] = [];
  const step = kind === "minute" ? 60000 : 86400000;
  const end = NOW.getTime();
  for (let i = n - 1; i >= 0; i--) {
    const t = new Date(end - i * step);
    const frac = (n - 1 - i) / Math.max(1, n - 1);
    // 双峰形状：早晚各一个波峰
    const wave =
      0.34 +
      0.5 * Math.exp(-Math.pow((frac - 0.28) / 0.16, 2)) +
      0.62 * Math.exp(-Math.pow((frac - 0.72) / 0.19, 2));
    const noise = 0.72 + rnd(i * 3.7 + n) * 0.55;
    const requests = Math.max(0, Math.round(wave * noise * 26));
    const input = requests * (820 + Math.round(rnd(i + 11) * 1500));
    const read = requests * (2100 + Math.round(rnd(i + 23) * 5200));
    const output = requests * (240 + Math.round(rnd(i + 37) * 420));
    const write = requests * Math.round(rnd(i + 41) * 180);
    const denom = read + input;
    out.push({
      requests,
      errors: rnd(i + 53) > 0.93 ? 1 : 0,
      input,
      read,
      write,
      output,
      cost: Number(((input * 2 + read * 0.2 + output * 8) / 1e6).toFixed(4)),
      avgDurationMs: Math.round(1800 + rnd(i + 61) * 2600),
      hitRate: denom > 0 ? read / denom : 0,
      coverage: denom + write > 0 ? read / (denom + write) : 0,
      avgFirstTokenMs: Math.round(380 + rnd(i + 71) * 520),
      avgTokensPerSec: Math.round(40 + rnd(i + 79) * 55),
      label:
        kind === "minute"
          ? `${pad(t.getHours())}:${pad(t.getMinutes())}`
          : `${pad(t.getMonth() + 1)}-${pad(t.getDate())}`,
      ...(kind === "minute"
        ? { minute: `${iso(t)}T${pad(t.getHours())}:${pad(t.getMinutes())}` }
        : { date: iso(t) }),
    });
  }
  return out;
}

function sumSeries(series: any[]) {
  const agg = {
    requests: 0, errors: 0, input: 0, read: 0, write: 0, output: 0, cost: 0,
    hitRate: 0, coverage: 0, avgDurationMs: 0, avgFirstTokenMs: 0, avgTokensPerSec: 0,
  };
  for (const s of series) {
    agg.requests += s.requests;
    agg.errors += s.errors;
    agg.input += s.input;
    agg.read += s.read;
    agg.write += s.write;
    agg.output += s.output;
    agg.cost += s.cost;
  }
  agg.cost = Number(agg.cost.toFixed(4));
  const denom = agg.read + agg.input;
  agg.hitRate = denom > 0 ? agg.read / denom : 0;
  const cov = denom + agg.write;
  agg.coverage = cov > 0 ? agg.read / cov : 0;
  return agg;
}

const BY_MODEL = [
  { model: "deepseek-v4.1-flash", requests: 412, input: 386_000, read: 1_924_000, write: 41_000, output: 128_000, cost: 2.4182, hitRate: 0.833, avgDurationMs: 3120, avgFirstTokenMs: 512, avgTokensPerSec: 71 },
  { model: "qwen3.8-flash", requests: 236, input: 214_000, read: 861_000, write: 22_000, output: 74_000, cost: 1.1043, hitRate: 0.801, avgDurationMs: 2740, avgFirstTokenMs: 468, avgTokensPerSec: 64 },
  { model: "glm-5.3-flash", requests: 118, input: 132_000, read: 402_000, write: 11_000, output: 39_000, cost: 0.5811, hitRate: 0.753, avgDurationMs: 3310, avgFirstTokenMs: 604, avgTokensPerSec: 52 },
  { model: "deepseek-v4-flash", requests: 94, input: 96_000, read: 288_000, write: 8_000, output: 31_000, cost: 0.3902, hitRate: 0.75, avgDurationMs: 2410, avgFirstTokenMs: 402, avgTokensPerSec: 78 },
];

const BY_SERVICE = [
  { service: "oc-go", requests: 498, input: 478_000, read: 2_204_000, write: 52_000, output: 152_000, cost: 2.9021, hitRate: 0.822 },
  { service: "ds", requests: 268, input: 258_000, read: 906_000, write: 24_000, output: 82_000, cost: 1.2418, hitRate: 0.778 },
  { service: "codex-ds", requests: 94, input: 92_000, read: 365_000, write: 6_000, output: 38_000, cost: 0.4299, hitRate: 0.799 },
];

const LIVE = Array.from({ length: 12 }, (_, i) => {
  const t = new Date(NOW.getTime() - i * 47_000);
  const model = BY_MODEL[i % BY_MODEL.length].model;
  const svc = BY_SERVICE[i % BY_SERVICE.length];
  const input = 900 + Math.round(rnd(i + 3) * 2600);
  const read = 1800 + Math.round(rnd(i + 9) * 8600);
  // 命中率与速度必须真给：真实后端记录里带 cache_hit_rate / output_tokens_per_sec，
  // 假数据漏了它们，"实时调用"每行就会恒显示 0% 命中、速度列恒为「—」，
  // 截图验证时会被误判成前端算错。
  const hitRate = read / (read + input);
  return {
    timestamp: `${iso(t)}T${pad(t.getHours())}:${pad(t.getMinutes())}:${pad(t.getSeconds())}`,
    service: svc.service,
    service_id: SERVICES.find((s) => s.comment === svc.service)?.id || "",
    account: "acc-4",
    account_name: "oc-go",
    model,
    input_tokens: input,
    cache_read_tokens: read,
    cache_write_tokens: Math.round(rnd(i + 17) * 300),
    output_tokens: 120 + Math.round(rnd(i + 19) * 900),
    cost: Number(((input * 2 + read * 0.2) / 1e6).toFixed(4)),
    duration_ms: 1800 + Math.round(rnd(i + 29) * 3400),
    first_token_ms: 320 + Math.round(rnd(i + 31) * 600),
    cache_hit_rate: Number(hitRate.toFixed(4)),
    tokens_per_sec: 40 + Math.round(rnd(i + 41) * 60),
    output_tokens_per_sec: 40 + Math.round(rnd(i + 41) * 60),
    status: rnd(i + 43) > 0.9 ? 429 : 200,
    stream: true,
  };
});

const STATS_CACHE: Record<string, any> = {};

/** 自定义区间（日历手选/昨日/近7天）的按天序列：同一天数字恒定，切区间不会乱跳。 */
function dayPoints(start: string, end: string) {
  const s = new Date(`${start}T00:00:00`).getTime();
  const e = new Date(`${end}T00:00:00`).getTime();
  const days = Math.min(90, Math.max(1, Math.round((e - s) / 86400000) + 1));
  const out: any[] = [];
  for (let i = 0; i < days; i++) {
    const d = new Date(s + i * 86400000);
    const date = iso(d);
    const seed = Math.round(d.getTime() / 86400000);
    const empty = EMPTY_TODAY && date > LAST_DATA_DAY;
    const requests = empty ? 0 : Math.round(60 + rnd(seed) * 320);
    const input = requests * (700 + Math.round(rnd(seed + 1) * 1200));
    const read = requests * (1900 + Math.round(rnd(seed + 2) * 4800));
    const write = requests * Math.round(rnd(seed + 3) * 160);
    const output = requests * (210 + Math.round(rnd(seed + 4) * 380));
    const denom = read + input;
    out.push({
      requests,
      errors: empty ? 0 : rnd(seed + 5) > 0.9 ? 1 : 0,
      input,
      read,
      write,
      output,
      cost: Number(((input * 2 + read * 0.2 + output * 8) / 1e6).toFixed(4)),
      avgDurationMs: Math.round(1800 + rnd(seed + 6) * 2600),
      hitRate: denom > 0 ? read / denom : null,
      coverage: denom + write > 0 ? read / (denom + write) : 0,
      avgFirstTokenMs: Math.round(380 + rnd(seed + 7) * 520),
      avgTokensPerSec: Math.round(40 + rnd(seed + 8) * 55),
      label: `${pad(d.getMonth() + 1)}-${pad(d.getDate())}`,
      date,
    });
  }
  return out;
}

function buildStats(range: string, model?: string, start?: string, end?: string) {
  const key = `${range}|${model || ""}|${start || ""}|${end || ""}`;
  if (STATS_CACHE[key]) return STATS_CACHE[key];
  const dayMode = range === "week" || range === "month" || range === "lastweek" || range === "lastmonth";
  const n = dayMode ? (range === "month" ? 30 : 7) : 90;
  const series = minuteSeries(n, dayMode ? "day" : "minute");
  const rangeAgg = sumSeries(series);
  const prevAgg = { ...rangeAgg };
  prevAgg.requests = Math.round(rangeAgg.requests * 0.86);
  prevAgg.input = Math.round(rangeAgg.input * 0.94);
  prevAgg.read = Math.round(rangeAgg.read * 0.79);
  prevAgg.output = Math.round(rangeAgg.output * 0.91);
  const monthSeries = minuteSeries(30, "day");
  // 今日口径是「最近 90 分钟」，本月口径是「近 30 天」：直接拿两条序列相加会让
  // 本月比今日还小（账号页会显示「今日 ¥11.03 · 本月 ¥3.96」这种不合逻辑的数）。
  // 这里按天粒度把本月放大到约为今日的 12~18 倍，量级才像真的。
  const monthAgg = sumSeries(monthSeries);
  // 以请求数为锚：让本月约为今日的 14 倍，量级才可信（30 天 vs 90 分钟）。
  const monthScale = Math.max(1, Math.round((rangeAgg.requests * 14) / Math.max(1, monthAgg.requests)));
  for (const k of ["requests", "errors", "input", "read", "write", "output"] as const) {
    (monthAgg as any)[k] = Math.round((monthAgg as any)[k] * monthScale);
  }
  monthAgg.cost = Number((monthAgg.cost * monthScale).toFixed(4));
  const monthDenom = monthAgg.read + monthAgg.input;
  monthAgg.hitRate = monthDenom > 0 ? monthAgg.read / monthDenom : 0;
  monthAgg.coverage = monthDenom + monthAgg.write > 0 ? monthAgg.read / (monthDenom + monthAgg.write) : 0;
  const out = {
    updatedAt: localStamp(NOW),
    showCost: true,
    current: series[series.length - 1],
    today: rangeAgg,
    availableDays: Array.from({ length: 42 }, (_, i) =>
      iso(new Date(NOW.getTime() - i * 86400000))
    ).reverse(),
    hasOlderData: true,
    lastDataDate: EMPTY_TODAY ? LAST_DATA_DAY : iso(new Date(NOW.getTime() - 86400000)),
    month: { ...monthAgg, days: 30 },
    range,
    model: model || "",
    models: BY_MODEL.map((m) => m.model),
    rangeLabel: "今日",
    prevLabel: "昨日",
    rangeStart: today,
    rangeEnd: today,
    seriesKind: dayMode ? "day" : "minute",
    series,
    byModel: BY_MODEL,
    byService: BY_SERVICE,
    byAccount: [],
    rangeAgg,
    prevAgg,
  };
  if (EMPTY_TODAY) {
    // 今日归零、本月保留（本月是跨天累计的数）：提示条 + 历史日历才是这一屏的主角
    const zero = {
      requests: 0, errors: 0, input: 0, read: 0, write: 0, output: 0, cost: 0,
      hitRate: 0, coverage: 0, avgDurationMs: 0, avgFirstTokenMs: 0, avgTokensPerSec: 0,
    };
    out.today = { ...zero };
    out.current = { ...zero };
    out.rangeAgg = { ...zero };
    out.series = series.map((x) => ({ ...x, ...zero, cost: 0, hitRate: null }));
  }
  // 自定义区间：后端按起止日期出数，rangeAgg 就是这段时间的汇总（整页 KPI 跟着走）
  if (start && end) {
    const days = dayPoints(start, end);
    out.series = days;
    out.seriesKind = "day";
    out.rangeStart = start;
    out.rangeEnd = end;
    out.rangeAgg = sumSeries(days);
    out.current = out.rangeAgg;
    out.prevAgg = { ...out.rangeAgg };
  }
  STATS_CACHE[key] = out;
  return out;
}

function buildDaily(start: string, end: string) {
  const s = new Date(`${start}T00:00:00`);
  const e = new Date(`${end}T00:00:00`);
  const out: any[] = [];
  const days = Math.max(1, Math.round((e.getTime() - s.getTime()) / 86400000) + 1);
  for (let i = 0; i < days; i++) {
    const d = new Date(s.getTime() + i * 86400000);
    const r = rnd(i + 5);
    let requests = Math.round(r * 380);
    let tokens = requests * (1200 + Math.round(rnd(i + 13) * 6400));
    let cost = Number((requests * (0.004 + rnd(i + 21) * 0.006)).toFixed(4));
    // 「今日无数据」场景：最近有数据那天之后的日子留空，热力图才对得上提示条
    if (EMPTY_TODAY && iso(d) > LAST_DATA_DAY) {
      requests = 0;
      tokens = 0;
      cost = 0;
    }
    out.push({ date: iso(d), requests, tokens, cost });
  }
  return { daily: out };
}

/** 实时刷新：每次读都把时间轴整体往前挪一点，让「数据在动」看得出来。 */
function shiftLive() {
  const t = new Date();
  return LIVE.map((r, i) => {
    const d = new Date(t.getTime() - i * 47_000);
    return {
      ...r,
      timestamp: `${iso(d)}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`,
    };
  });
}

// ---------- 命令表 ----------
// 聚合入口的 /status 摘要（与 engine/src/entry/http.rs 的 status_response 同形状）：
// 两个参与账号故意一种「拉取失败」一种「用缓存顶着」，浏览器里才能同时看到红/琥珀两档提示；
// total 必须等于参与账号数（引擎只对参与账号发起拉取），否则数字自相矛盾。
// names 是引擎算好的可路由对外名数（candidates），与 upstream_names（上游去重名）不是一个口径。
const ENTRY_TASK = {
  active: false,
  active_streams: 1,
  selectable: true,
  names: 47,
  upstream_total: 2,
  upstream_failed: ["oc-go"],
  upstream_names: 42,
  upstream_cached: ["ds"],
  // 引擎给的是 RFC3339 UTC：本地时区下应显示为 MM-DD HH:mm
  models_fetched_at: "2026-11-14T08:20:00Z",
};

/** 入口是否在监听。start_entry / stop_entry 改这里，get_status 读这里 —— 有了可变状态，
 *  「启停后状态条是否立刻跟上」才能在浏览器里验。 */
let entryLive = true;
/** 实际监听端口：启动时从配置快照过来，保存配置不会改它——这样「保存了但没重启」才会
 *  出现「配置端口 ≠ 实际监听端口」，与真机行为一致。 */
let entryLivePort = 10999;

/** 配置里的入口端口（改完点保存即生效于 CONFIG，但要重启才真的换端口）。 */
function configuredEntryPort(): number {
  return Number((CONFIG as any).entry?.port) || 10999;
}

/** 入口 /status 摘要（与 engine/src/entry/http.rs 的 status_response 同形状）。
 *  port 是实际监听端口（引擎自报），configPort 是配置端口，二者可以不同。 */
function buildStatus() {
  const configPort = configuredEntryPort();
  const entryPort = entryLive ? entryLivePort : configPort;
  const participants = CONFIG.accounts.filter(a => !CONFIG.entry.accounts.length || CONFIG.entry.accounts.includes(a.id));
  const accounts = participants.map(a => a.name);
  const members = CONFIG.services.filter(s => participants.some(a => a.id === s.account)).map(s => s.comment);
  return {
    root: "F:\\workspace\\demo\\o2a-proxy",
    statsDir: "F:\\workspace\\demo\\o2a-proxy\\data\\cache_stats",
    accounts: ACCOUNTS.map((a) => ({ id: a.id, name: a.name })),
    services: [
      {
        id: "__entry__",
        serviceId: "svc-entry",
        kind: "entry",
        name: "聚合",
        comment: "聚合",
        running: entryLive,
        enabled: !!(CONFIG as any).entry?.enabled,
        port: entryPort,
        listen_address: entryPort,
        listen_host: "127.0.0.1",
        host: "127.0.0.1",
        mode: "entry",
        model: "按模型名路由",
        isEntry: true,
        task: ENTRY_TASK,
        accounts,
        members,
      },
      ...SERVICES.map((s) => ({
        id: s.id,
        name: s.comment,
        comment: s.comment,
        running: RUNNING.has(s.id),
        enabled: true,
        port: s.listen_address,
        listen_address: s.listen_address,
        listen_host: "127.0.0.1",
        host: "127.0.0.1",
        mode: "claude",
        model: s.model,
        context_1m: !!s.context_1m,
        task: { active: RUNNING.has(s.id), active_streams: RUNNING.has(s.id) ? 2 : 0 },
      })),
    ],
    entry: {
      enabled: !!(CONFIG as any).entry?.enabled,
      id: "svc-entry",
      kind: "entry",
      name: "聚合",
      port: entryPort,
      configPort,
      running: entryLive,
      accounts,
      members,
      task: ENTRY_TASK,
    },
  };
}

const configFixture = typeof window === "undefined" ? null : new URLSearchParams(window.location.search).get("configFixture");
// 浏览器回归使用第 4 个账号，确保能发现“预热第 1 个账号”的越界请求。
if (configFixture === "entry") {
  CONFIG.entry.accounts = ["acc-4"];
  ENTRY_TASK.upstream_total = 1;
  ENTRY_TASK.upstream_failed = [];
  ENTRY_TASK.upstream_cached = [];
}
let mockRevision = 0;
const pausedSources = new Set<string>();
const clearedSources = new Set<string>();
let failNextClear = typeof window !== "undefined" && new URLSearchParams(window.location.search).has("agentClearFailure");
const handlers: Record<string, Handler> = {
  set_agent_paused: ({ kind, paused }: any) => {
    if (paused) pausedSources.add(kind);
    else {
      pausedSources.delete(kind);
      clearedSources.delete(kind);
    }
  },
  clear_agent_index: ({ kind }: any) => {
    if (!pausedSources.has(kind)) throw new Error("pause required");
    if (failNextClear) {
      failNextClear = false;
      throw new Error("部分索引未能清除");
    }
    clearedSources.add(kind);
  },
  local_agent_quota: () => [{label:"5 小时", usedPercent:32, resetAt:Math.floor(Date.now()/1000)+4800, updatedAt:Math.floor(Date.now()/1000)}],
  local_agent_usage: async (args) => {
    const params = typeof window === "undefined" ? new URLSearchParams() : new URLSearchParams(window.location.search);
    const stress = params.get("agentFixture") === "many";
    const large = params.get("agentFixture") === "large";
    const fixtures: [string, string, string, number][] = [
      ["zcode", "ZCode", "", 0],
      ["codex", "Codex", "gpt-5", 8200],
      ["claude", "Claude Code", "claude-sonnet", 5200],
      ["dsh", "DeepSeek Harness", "deepseek-chat", 1500],
    ];
    if (large) {
      fixtures.push(["pi", "Pi", "deepseek-chat", 120], ["hermes", "Hermes", "", 0]);
    } else if (stress) {
      fixtures.push(["pi", "Pi", "deepseek-chat", 1300], ["hermes", "Hermes", "gpt-5", 200]);
      for (let i = 0; i < 40; i++) {
        fixtures.push(["fixture-" + i, "Synthetic Agent " + i + " · 长名称验证", "fixture-model-" + (i % 7), i + 10]);
      }
    }
    const checkedAt = Math.floor(Date.now() / 1000);
    const rows = fixtures.map(([kind, name, model, rate]) => {
      const days = Object.fromEntries(Array.from({ length: 90 }, (_, i) => {
        const date = new Date();
        date.setDate(date.getDate() - i);
        // Stress fixtures are deterministic even when tests run before 07:00.
        const scale = large ? (kind === "dsh" ? 660 : kind === "codex" ? 9 : 1) : 1;
        const hours = Array.from({ length: 24 }, (_, h) =>
          h < 7 || (!stress && !i && h > NOW.getHours()) ? 0 : ((h * 7 + i + rate) % 11) * rate * scale);
        const tokens = hours.reduce((a, b) => a + b);
        const split = (n: number) => large ? [n * .12, n * .04, n * .81, n * .03] : [n * .4, n * .1, n / 2, 0];
        const priced = !model.startsWith("fixture-");
        return [iso(date), { [model]: {
          parts: split(tokens), hourParts: Object.fromEntries(hours.map((n, h) => [h, split(n)])),
          sessionTokens: { [i]: Math.floor(tokens / 2), [i+1]: Math.ceil(tokens / 2) }, unknownSessionTokens: 0,
          missing: [false, false, false, false], events: 2,
          cost: { estimated: priced ? { USD: tokens / 1e6 } : {}, unknown: priced ? 0 : 2, free: 0, actual: {} },
          hours, sessions: [i, i + 1], last: Math.floor(date.getTime() / 1000),
        } }];
      }));
      return { kind, name, paused: pausedSources.has(kind), days: rate && !clearedSources.has(kind) ? days : {}, warning: "", detected: !!rate && !clearedSources.has(kind),
        official: ["codex", "claude", "dsh"].includes(kind), checkedAt, scannedAt: checkedAt };
    });
    // A deliberately slow synthetic final provider for browser-only progress tests.
    if (params.get("agentProgress") === "1") {
      for (let i = 0; i < rows.length; i++) {
        if (i === rows.length - 1) await new Promise(r => setTimeout(r, 900));
        args?.onProgress?.({ completed: i + 1, total: rows.length, row: args?.includeRows ? rows[i] : undefined });
      }
    }
    return rows;
  },
  read_config: () => {
    if (!mockRevision && configFixture === "empty") return { accounts: [], services: [], _o2aRevision: "0" };
    if (!mockRevision && configFixture === "invalid") throw new Error("[CONFIG_INVALID]");
    if (configFixture === "recovery") throw new Error("[RECOVERY_FAILED]");
    return { ...JSON.parse(JSON.stringify(CONFIG)), _o2aRevision: String(mockRevision) };
  },
  restore_config_backup: () => { mockRevision++; },
  // 真的把改动并回 CONFIG：保存后 loadConfig 才能读回新值，
  // 否则「保存 → 脏标清空 → 再读一次」这条链路在浏览器里永远验不了。
  save_config: (args: any) => {
    if (configFixture === "save") throw new Error("[CONFIG_IO]");
    if (args.expectedRevision !== String(mockRevision) || configFixture === "conflict") throw new Error("[CONFIG_CONFLICT]");
    const next = args?.cfg;
    if (next && typeof next === "object") Object.assign(CONFIG, next);
    return String(++mockRevision);
  },
  get_status: () => configFixture === "empty" ? { services: [] } : buildStatus(),
  is_port_open: () => false,
  get_quota: (a) => ({
    // 形状对齐 crates/o2a-quota/src/base.rs 的 make_snapshot / empty_window
    adapterId: "opencode-go",
    scope: "account",
    source: "remote",
    fetched_at: NOW.toISOString().slice(0, 19),
    stale: false,
    windows: [
      { kind: "rolling", unit: "requests", used: 128_400, limit: 400_000, pct: 32.1, reset_at: new Date(NOW.getTime() + 3_600_000 * 2.4).toISOString() },
      { kind: "weekly", unit: "requests", used: 1_942_000, limit: 4_000_000, pct: 48.6, reset_at: new Date(NOW.getTime() + 86_400_000 * 2.1).toISOString() },
    ],
    plan: { name: "OpenCode Go", included: { unit: "requests", amount: 4_000_000 } },
    account: a?.account || "acc-4",
  }),
  reload_engine: () => ({ ok: true, reloaded: 2 }),
  start_service: args => { if (args?.name) RUNNING.add(args.name); },
  stop_service: () => null,
  toggle_service: () => null,
  start_entry: () => {
    entryLive = true;
    entryLivePort = configuredEntryPort();
    return null;
  },
  stop_entry: () => {
    entryLive = false;
    return null;
  },
  refresh_entry_models: () => ({
    port: entryLive ? entryLivePort : configuredEntryPort(),
    names: ENTRY_TASK.names,
  }),
  get_stats: (a) => configFixture === "empty" ? {
    updatedAt: localStamp(NOW), showCost: false, today: {}, rangeAgg: {}, month: {},
    series: [], availableDays: [], models: [], byModel: [], byService: [], byAccount: [],
  } : buildStats(String(a?.range || "today"), a?.model || "", a?.start, a?.end),
  get_daily: (a) => buildDaily(String(a?.start || today), String(a?.end || today)),
  get_live: () => ({ records: configFixture === "empty" ? [] : shiftLive(), updatedAt: localStamp(NOW) }),
  fetch_models: () => ({ ok: true, models: ["deepseek-v4.1-flash", "qwen3.8-flash", "glm-5.3-flash", "deepseek-v4-flash"] }),
  open_config_file: () => null,
  read_proxy_log: (args: any) => {
    const files = [
      { name: "proxy___entry__.log", size: 5016900, modified: Date.now() },
      { name: "proxy_oc-go.log", size: 1415151, modified: Date.now() - 86400e3 * 2 },
      { name: "proxy_ds.log", size: 88120, modified: Date.now() - 86400e3 * 5 },
    ];
    const out: any = { dir: "F:\\workspace\\demo\\o2a-proxy\\logs", files };
    if (args?.name) {
      out.name = args.name;
      out.truncated = true;
      out.text = [
        "[2026-11-14 16:31:02.114] INFO  o2a_engine::proxy: 请求 model=deepseek-v4.1-flash stream=true",
        "[2026-11-14 16:31:02.117] INFO  o2a_engine::route: 选中服务 oc-go (:11011) account=acc-4",
        "[2026-11-14 16:31:02.480] DEBUG o2a_engine::upstream: 上游响应 200 首字 412ms",
        "[2026-11-14 16:31:03.901] INFO  o2a_engine::usage: in=6412 read=2348 write=0 out=410 cost=0.0052",
        "[2026-11-14 16:32:14.007] WARN  o2a_engine::retry: 429 命中可重试错误，退避 1000ms 后重放",
        "[2026-11-14 16:32:15.112] INFO  o2a_engine::upstream: 上游响应 200 首字 388ms",
        "[2026-11-14 16:33:44.220] ERROR o2a_engine::proxy: 上游连接失败 error=connection reset by peer",
      ].join("\n");
    }
    return out;
  },
  get_config_location: () => ({
    root: "F:\\workspace\\demo\\o2a-proxy",
    source: "default",
    locked: false,
    config: "F:\\workspace\\demo\\o2a-proxy\\config.json",
    auth: "F:\\workspace\\demo\\o2a-proxy\\auth.json",
    pricing: "F:\\workspace\\demo\\o2a-proxy\\pricing.json",
    plans: "F:\\workspace\\demo\\o2a-proxy\\plans.json",
    stats: "F:\\workspace\\demo\\o2a-proxy\\data\\cache_stats",
    envLocked: false,
    envOverrides: [],
  }),
  set_config_location: () => ({ ok: true }),
  toggle_float_for: () => true,
  toggle_panel: () => true,
  hide_panel: () => null,
  set_float_size: () => null,
  quit_app: () => null,
};

/** 浏览器 dev 态：Tauri 未注入时才挂假后端。 */
export const DEV_MOCK =
  typeof window !== "undefined" && !("__TAURI_INTERNALS__" in window);

/** 假命令调用：未知命令一律返回 null 而不是抛错（避免某个没覆盖到的入口把界面打红）。 */
export async function mockCall<T = any>(command: string, args?: Record<string, any>): Promise<T> {
  if (configFixture === "entry") {
    if (command === "fetch_models") {
      const account = ACCOUNTS.find(a => a.openai_url === args?.baseUrl);
      performance.mark("entry:models:" + (account?.id || "unknown"));
    }
    if (command === "refresh_entry_models") {
      if (args?.expectedRevision !== String(mockRevision)) throw new Error("[CONFIG_CONFLICT]");
      performance.mark("entry:routes");
    }
  }
  const fn = handlers[command];
  if (!fn) {
    // 便于发现遗漏：控制台留痕，但界面不报错
    // eslint-disable-next-line no-console
    console.warn(`[devmock] 未覆盖的命令：${command}`);
    return null as unknown as T;
  }
  // 模拟真实 IPC 的异步时序
  await new Promise((r) => setTimeout(r, 24));
  return fn(args) as T;
}

export async function mockListen<T>(event: string, handler: (message: {event: string; payload: T}) => void) {
  if (event === "proxy-stopped" && configFixture === "exit") {
    const timer = setTimeout(() => {
      const id = SERVICES[0].id;
      RUNNING.delete(id);
      handler({ event, payload: { id, message: "代理意外退出" } as T });
    }, 250);
    return () => clearTimeout(timer);
  }
  return () => {};
}

export async function mockEmit(): Promise<void> {}

