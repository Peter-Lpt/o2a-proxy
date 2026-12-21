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

import { bounds, timeline, summarize as summarizeAgent } from "./agentTimeline.ts";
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
