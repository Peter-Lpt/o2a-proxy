import type { LocalAgent } from "./agentTimeline";

export type Range = readonly [string, string];
type Session = { kind: string; name: string; id: number; tokens: number };
type Cost = { currency: string; model: string; estimated: number | null; actual: number | null };

function* selected(sources: readonly LocalAgent[], [start, end]: Range, filter: string) {
  for (const source of sources) {
    for (const [date, models] of Object.entries(source.days)) {
      if (date < start || date > end) continue;
      for (const [model, usage] of Object.entries(models)) {
        if (filter && model !== filter) continue;
        const total = usage.parts.reduce((sum, n) => sum + n, 0);
        yield { source, date, model, usage, total };
      }
    }
  }
}

// Session ordinals are unique within one source snapshot. Never merge the
// same ordinal from two clients, or count a session again after midnight.
export function usageDetails(sources: readonly LocalAgent[], range: Range, filter: string) {
  const sessions = new Map<string, Session>();
  const costs = new Map<string, Cost>();
  let known = 0, unknownSessionTokens = 0, free = 0, unknown = 0, unknownGroups = 0;
  for (const { source, model, usage, total } of selected(sources, range, filter)) {
    const { kind, name } = source;
    let attributed = 0;
    for (const [ordinal, tokens] of Object.entries(usage.sessionTokens ?? {})) {
      const key = kind + ":" + ordinal;
      const item = sessions.get(key) ?? { kind, name, id: Number(ordinal), tokens: 0 };
      item.tokens += tokens;
      sessions.set(key, item);
      attributed += tokens;
    }
    known += attributed;
    unknownSessionTokens += usage.unknownSessionTokens ?? Math.max(0, total - attributed);
    const cost = usage.cost;
    if (!cost) {
      // An old snapshot has no per-event count. Track at least one unknown
      // group, without ever assigning its tokens to a session or billing it.
      if (usage.events == null) unknownGroups++;
      else unknown += usage.events;
      continue;
    }
    free += cost.free;
    unknown += cost.unknown;
    for (const field of ["estimated", "actual"] as const) {
      for (const [currency, value] of Object.entries(cost[field])) {
        const key = JSON.stringify([currency, model]);
        const row = costs.get(key) ?? { currency, model, estimated: null, actual: null };
        row[field] = (row[field] ?? 0) + value;
        costs.set(key, row);
      }
    }
  }
  return {
    sessions: Array.from(sessions.values()).sort((a, b) => b.tokens - a.tokens || a.id - b.id),
    average: sessions.size ? known / sessions.size : null,
    unknownSessionTokens, free, unknown, unknownGroups,
    costs: Array.from(costs.values()).sort((a, b) => a.currency.localeCompare(b.currency)
      || (b.estimated ?? -1) - (a.estimated ?? -1) || (b.actual ?? -1) - (a.actual ?? -1)),
  };
}

function csvCell(value: number | string | undefined) {
  if (typeof value === "number") return String(value);
  if (value === undefined) return "";
  // Spreadsheet formula injection is possible even in a quoted field.
  const safe = /^[\s\u0000-\u001f]*[=+@-]/.test(value) ? "'" + value : value;
  return '"' + safe.replace(/"/g, '""') + '"';
}

function prices(values?: Record<string, number>) {
  if (!values || !Object.keys(values).length) return undefined;
  return Object.entries(values).map(([currency, n]) => currency + " " + n).join(" / ");
}

export function usageCsv(sources: readonly LocalAgent[], range: Range, filter: string) {
  const rows = ["日期,Agent,来源,模型,输入,输出,缓存读,缓存写,已知总量,当日模型会话数,估算费用,实际费用,免费事件,未知费用事件,状态"];
  for (const { source, date, model, usage, total } of selected(sources, range, filter)) {
    const parts = usage.parts.map((n, i) =>
      (usage.missing?.[i] || (source.kind === "doubaowork" && i > 0)) && !n ? undefined : n);
    const status = [source.stale && "旧数据", source.paused && "已停止",
      source.warning && "来源提示", usage.missing?.some(Boolean) && "字段不完整",
      !usage.cost && "费用未知"].filter(Boolean).join(" / ");
    rows.push([date, source.name, source.kind, model, ...parts, total,
      usage.sessions.length || undefined, prices(usage.cost?.estimated), prices(usage.cost?.actual),
      usage.cost?.free, usage.cost?.unknown, status].map(csvCell).join(","));
  }
  if (rows.length === 1) throw new Error("当前范围没有可导出的记录");
  return "\uFEFF" + rows.join("\r\n") + "\r\n";
}
