import { fmtActivity } from "../format.ts";
function check(ok: boolean, label: string) {
  if (!ok) throw new Error(label);
  console.log(" ✔ " + label);
}
check(fmtActivity(0) === "未同步" && fmtActivity(0, "未知") === "未知" &&
  fmtActivity(new Date(2020, 1, 3, 8, 1).getTime()/1000) === "2020/02/03 08:01", "历史活动时间保留年份与缺失状态");
import { canBind } from "./officialAgent.ts";
const official = { id: "oa", openai_url: "https://api.openai.com/v1" };
check(canBind("codex", official) && canBind("claude", { id: "cc", anthropic_url: "https://api.anthropic.com/v1/messages" })
  && canBind("dsh", { id: "ds", openai_url: "https://api.deepseek.com" }), "官方端点匹配客户端");
check(!canBind("pi", official) && !canBind("hermes", official) && !canBind("claude", official)
  && !canBind("codex", { ...official, anthropic_url: "https://example.org" })
  && !canBind("codex", { ...official, video_url: "https://example.org" })
  && !canBind("codex", { id: "fake", openai_url: "https://api.openai.com.example.org" })
  && !canBind("codex", { id: "none" }), "拒绝第三方、混合端点与无对应官方账号的客户端");

import { agentChartMax, bounds, groupAgentSeries, timeline, summarize as summarizeAgent, rankAgentUsage, rankModels, tokenBreakdown } from "./agentTimeline.ts";
const newYear = new Date(2025, 0, 1);
check(bounds("week", newYear).start === "2024-12-30" &&
  bounds("lastweek", newYear).end === "2024-12-29" &&
  bounds("lastmonth", newYear).start === "2024-12-01" &&
  bounds("lastmonth", new Date(2024, 2, 1)).end === "2024-02-29" &&
  bounds("30d", newYear).start === "2024-12-03", "跨年、周一、闰月和滚动区间");
const localUsage = { hours: [10, ...Array(23).fill(0)], parts: [1,2,3,4], last: 1, sessions: [0] };
const localAgent = { kind: "pi", name: "Pi", warning: "", days: {
  "2024-12-31": { a: localUsage }, "2025-01-01": { a: localUsage, b: localUsage },
}};
const weekUsage = summarizeAgent(localAgent, timeline(bounds("week", newYear)), "");
const hourly = summarizeAgent(localAgent, timeline(bounds("today", newYear)), "b");
const long = summarizeAgent(localAgent, timeline({ start:"2020-01-01", end:"2025-01-01" }), "");
check(weekUsage.series.join() === "0,10,20" && weekUsage.sessions === 1 &&
  hourly.series.length === 24 && hourly.series[0] === 10 && hourly.tokens === 10 &&
  long.series.length <= 45 && long.series.reduce((x,y) => x+y, 0) === 30,
  "小时、跨日、长区间与模型筛选守恒，会话跨模型去重");

const inputOnly = { kind: "doubaowork", parts: [99, 0, 0, 0] };
const split = tokenBreakdown([weekUsage, inputOnly]);
check(split.parts.join() === "102,6,9,12" && split.readRatio === 9/24 &&
  tokenBreakdown([inputOnly]).readRatio === null && tokenBreakdown([]).readRatio === null,
  "缓存读取率按输入量加权，排除缺失缓存数据的豆包工作，空分母无比率");
const weekAxis = timeline(bounds("week", newYear));
const other = summarizeAgent({ ...localAgent, name:"Other", kind:"other" }, weekAxis, "b");
const across = rankModels([weekUsage, other], weekAxis, -1, "");
check(across.length === 2 && across[0].model === "a" && across[0].amount === 20 &&
  across[1].amount === 20 && across[1].sources.join() === "Pi,Other", "同名模型跨来源合并，来源按 Agent 去重");
check(rankModels([weekUsage], weekAxis, 1, "")[0].amount === 10 &&
  rankModels([weekUsage], weekAxis, 0, "").length === 0, "固定日期与空时段的模型排行");
const hourAxis = timeline(bounds("today", newYear));
const late = { ...localUsage, hours: [...Array(23).fill(0),10] };
const atNight = summarizeAgent({ ...localAgent, days: { "2025-01-01": { a:late, b:late } } }, hourAxis, "b");
const hourModels = rankModels([atNight], hourAxis, 23, "b");
check(hourModels.length === 1 && hourModels[0].model === "b" && hourModels[0].amount === 10,
  "小时排行保留模型筛选，按本地小时切片");
const longAxis = timeline({start:"2024-11-15",end:"2024-12-31"});
const multi = summarizeAgent(localAgent, longAxis, "");
check(rankModels([multi], longAxis, 23, "")[0].amount === 10,
  "长区间固定末段不计入结束日之后的用量");

const many=Array.from({length:200},(_,i)=>({
  kind:"agent-"+i,name:"Agent "+i,tokens:i+1,series:[200-i,i+1],last:i,
}));
const tokenTotal=many.reduce((n,a)=>n+a.tokens,0);
const top=rankAgentUsage(many,-1,tokenTotal,6);
check(top.rows.length===6 && top.count===200 && top.rows[0].kind==="agent-199",
  "大量 Agent 默认只渲染前六项，完整计数可展开");
const all=rankAgentUsage(many,-1,tokenTotal,200);
check(all.count===200 && all.rows.length===200 &&
  all.rows.find(a=>a.kind==="agent-42")?.share===43/tokenTotal*100,"展开不改变汇总或占比分母");
const pinned=rankAgentUsage(many,0,tokenTotal,200);
check(pinned.rows[0].kind==="agent-0" && pinned.rows[0].amount===200 &&
  Math.abs(pinned.rows.reduce((n,a)=>n+a.share,0)-100)<1e-8,"固定柱形按该时段排序，全部 Agent 占比守恒");

check(agentChartMax(0)===1 && agentChartMax(130200)===200000 &&
  agentChartMax(2500000)===2500000 && agentChartMax(2500001)===5000000 &&
  agentChartMax(9900000000)===10000000000,
  "趋势坐标轴刻度向上取整且真实峰值不溢出");

const grouped = groupAgentSeries([...many].reverse());
check(grouped.length === 6 && grouped[5].grouped &&
  [0, 1].every(i => grouped.reduce((n, a) => n + a.series[i], 0) === many.reduce((n, a) => n + a.series[i], 0)) &&
  groupAgentSeries(many.slice(0, 6)).every(a => !a.grouped),
  "多 Agent 图表合并其他来源但每个时段总量守恒");

// Two clients may each label a local session "0". Their ordinals are only
// meaningful within that source, even for a shared model and overlapping days.
import { usageComparison, type LocalAgent } from "./agentTimeline.ts";
function sample(hour: number, multiple: number) {
  const parts = [100_000_000, 20_000_000, 30_000_000, 5_000_000].map(n => n * multiple);
  const tokens = 155_000_000 * multiple;
  return {
    parts, last: hour + 100, sessions: [0], events: 1,
    hours: Array.from({ length: 24 }, (_, i) => i === hour ? tokens : 0),
    hourParts: { [hour]: parts }, sessionTokens: { "0": tokens },
    unknownSessionTokens: 0,
    cost: { estimated: { USD: multiple }, actual: {}, unknown: 0, free: 0 },
  };
}
const history: LocalAgent[] = [
  { kind: "pi", name: "Pi", warning: "", days: {
    "2024-12-30": { shared: sample(12, 100) },
    "2024-12-31": { shared: sample(0, 1), other: sample(23, 2) },
    "2025-01-01": { shared: sample(23, 3) },
  } },
  { kind: "omp", name: "OMP", warning: "", days: {
    "2024-12-31": { shared: sample(23, 4) },
    "2025-01-01": { other: sample(0, 5) },
    "2025-01-02": { other: sample(0, 100) },
  } },
  { kind: "offline", name: "Offline", warning: "不可用", stale: true, days: {} },
];
const span = timeline({ start: "2024-12-31", end: "2025-01-01" });
const midnight = timeline({ start: "2024-12-31", end: "2024-12-31" });
const sum = (values: readonly number[]) => values.reduce((a, b) => a + b, 0);
const unit = [155_000_000, 100_000_000, 20_000_000, 30_000_000, 5_000_000];
for (const metric of [-1, 0, 1, 2, 3]) {
  const scale = unit[metric + 1];
  for (const [axis, model, expected] of [
    [span, "", [7, 8]], [span, "shared", [5, 3]], [span, "other", [2, 5]],
    [midnight, "", [1, ...Array(22).fill(0), 6]],
    [midnight, "shared", [1, ...Array(22).fill(0), 4]],
  ] as const) {
    const rows = history.map(a => summarizeAgent(a, axis, model, metric));
    const total = sum(expected) * scale;
    const models = rankModels(rows, axis, -1, model, metric);
    const ok = sum(rows.map(r => r.tokens)) === total &&
      sum(models.map(m => m.amount)) === total &&
      (!model || models.every(m => m.model === model)) &&
      rows.every(r => sum(r.series) === r.tokens) &&
      expected.every((n, i) => {
        const agents = rankAgentUsage(rows, i, scale * n, rows.length);
        const ranked = rankModels(rows, axis, i, model, metric);
        return sum(rows.map(a => a.series[i])) === n * scale &&
          sum(agents.rows.map(a => a.amount)) === n * scale &&
          sum(ranked.map(m => m.amount)) === n * scale &&
          Math.abs(sum(agents.rows.map(a => a.share)) - (n ? 100 : 0)) < 1e-6;
      });
    if (!ok) throw new Error("统计维度不守恒 " + JSON.stringify({ metric, model, hourly: axis.hourly }));
  }
}
const summary = history.map(a => summarizeAgent(a, span, ""));
check(sum(summary.map(a => a.tokens)) === 2_325_000_000 &&
  sum(summary.map(a => a.sessions)) === 2 && summary[2].stale === true,
  "跨年 23 亿 Token，全部及四项按小时、日期、模型和来源守恒，会话跨来源独立");
const comparison = usageComparison({
  "2024-12-28": 90, "2024-12-29": 20, "2024-12-30": 40,
  "2024-12-31": 0, "2025-01-01": 90, "2025-01-02": 100,
}, span);
check(comparison.previous === 60 && comparison.delta === 0.5 &&
  comparison.average === 45 && comparison.active === 1 && comparison.days === 2 && comparison.peak === 90,
  "上一周期使用等长区间，日均包含零记录日，忽略范围外用量");
const noPrior = usageComparison({ "2025-01-01": 10 }, span);
check(noPrior.previous === null && noPrior.delta === null, "上期无记录不虚构增长率");
const incomplete = summarizeAgent({
  ...history[0], days: { "2025-01-01": { unavailable: {
    ...sample(12, 1), sessions: [], sessionTokens: {}, unknownSessionTokens: 155_000_000,
    missing: [false, false, false, true],
  } } },
}, span, "");
check(incomplete.tokens === 155_000_000 && incomplete.unknownSessions && !incomplete.sessions &&
  incomplete.missing[3] && tokenBreakdown([incomplete]).readRatio === null &&
  tokenBreakdown([...summary, incomplete]).readRatio === tokenBreakdown(summary).readRatio,
  "字段缺失与未知会话保留已知用量，排除缓存分母不可比的数据");
