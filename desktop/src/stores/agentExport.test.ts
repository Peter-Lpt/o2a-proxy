import { usageCsv, usageDetails } from "./usageDetails.ts";
import type { LocalAgent } from "./agentTimeline.ts";

function check(ok: boolean, label: string) {
  if (!ok) throw new Error(label);
  console.log(" ✔ " + label);
}
const entry = { parts: [1_000_000_000, 5, 3, 2], hours: [], last: 0, sessions: [1],
  sessionTokens: { "1": 1_000_000_010 },
  cost: { estimated: { USD: 3 }, actual: {}, free: 0, unknown: 0 } };
const sources: LocalAgent[] = [
  { kind: "one", name: "A", warning: "private-path", days: {
    "2025-12-31": { alpha: entry },
    "2026-01-01": { beta: { ...entry, cost: { estimated: { CNY: 16 }, actual: {}, free: 0, unknown: 0 } } },
  } },
  { kind: "two", name: "B", warning: "", days: {
    "2026-01-01": { alpha: entry, ' =1,"danger"': { parts: [7,0,0,0], sessions: [], hours: [], last: 0,
      missing: [false,true,true,true], cost: { actual: {}, estimated: {}, free: 0, unknown: 1 } } },
  } },
];
const dates = ["2025-12-31", "2026-01-01"] as const;
const result = usageDetails(sources, dates, "");
check(result.sessions.length === 2 && result.sessions[0].tokens === 2_000_000_020 &&
  result.average === 1_500_000_015 && result.unknownSessionTokens === 7, "跨年跨模型合并同源会话，不合并不同来源的同一序号");
check(result.costs.length === 2 && result.costs[0].currency === "CNY" && result.costs[1].estimated === 6
  && result.costs[1].actual === null && result.unknown === 1, "币种隔离，未知与实际费用不能补零");
const csv = usageCsv(sources, dates, "");
check(csv.includes("' =1,\"\"danger\"\"") && !csv.includes("private-path") && csv.includes(",7,,,,7,"),
  "CSV 防公式注入，保留未知分项，排除来源提示原文");
const filtered = usageCsv(sources, [dates[1], dates[1]], "alpha");
check(!filtered.includes("2025-") && !filtered.includes("beta") && filtered.includes("USD 3")
  && filtered.split("\r\n").length === 3, "日期与模型筛选联动导出");
check(usageDetails(sources, dates, "nonexistent").average === null, "无会话时均值未知");
