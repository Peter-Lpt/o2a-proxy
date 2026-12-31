export interface LocalAgent {
  kind: string;
  name: string;
  warning: string;
  detected?: boolean;
  official?: boolean;
  checkedAt?: number;
  scannedAt?: number;
  scanMs?: number;
  stale?: boolean;
  paused?: boolean;
  days: Record<string, Record<string, {
    hours: number[]; sessions: number[]; parts: number[]; last: number;
    hourParts?: Record<string, number[]>;
    sessionTokens?: Record<string, number>;
    unknownSessionTokens?: number;
    cost?: {
      estimated: Record<string, number>;
      actual: Record<string, number>;
      unknown: number;
      free: number;
    };
    missing?: boolean[];
    events?: number;
  }>>;
}

export const presets = [
  ["today", "今日"], ["yesterday", "昨日"], ["week", "本周"], ["lastweek", "上周"],
  ["month", "本月"], ["lastmonth", "上月"], ["7d", "近 7 天"], ["30d", "近 30 天"],
].map(([value, label]) => ({ value, label }));

// Calendar dates use UTC ordinals so a local day always occupies one slot across DST.
const day = 86400000;
const iso = (n: number) => new Date(n).toISOString().slice(0, 10);
export function bounds(key: string, now: Date) {
  const y = now.getFullYear(), m = now.getMonth();
  const today = Date.UTC(y, m, now.getDate());
  const monday = today - ((now.getDay() + 6) % 7) * day;
  const month = Date.UTC(y, m, 1);
  const ranges: Record<string, number[]> = {
    yesterday: [today - day, today - day], week: [monday, today],
    lastweek: [monday - 7 * day, monday - day], month: [month, today],
    lastmonth: [Date.UTC(y, m - 1, 1), month - day],
    "7d": [today - 6 * day, today], "30d": [today - 29 * day, today],
  };
  const [a, b] = ranges[key] || [today, today];
  return { start: iso(a), end: iso(b) };
}

export function timeline({ start, end }: {start: string; end: string}) {
  const first = Date.parse(start);
  const days = (Date.parse(end) - first) / day + 1;
  const hourly = days === 1;
  const step = Math.ceil(days / 45);
  const labels = Array.from({length: hourly ? 24 : Math.ceil(days / step)}, (_, i) => {
    if (hourly) return String(i).padStart(2, "0") + ":00";
    const from = iso(first + i * step * day);
    const to = iso(first + Math.min(days - 1, (i + 1) * step - 1) * day);
    return from === to ? from : from + " – " + to;
  });
  return { start, end, labels, hourly, step, first };
}

// Compare the same number of preceding calendar dates, including idle days.
// Missing history is not evidence of a zero-valued baseline.
export function usageComparison(heat: Record<string, number>, axis: ReturnType<typeof timeline>) {
  const days = (Date.parse(axis.end) - axis.first) / day + 1;
  const start = iso(axis.first - days * day);
  const end = iso(axis.first - day);
  let previous: number | null = null;
  let total = 0, active = 0, peak = 0;
  for (const [date, tokens] of Object.entries(heat)) {
    if (date >= start && date <= end) previous = (previous ?? 0) + tokens;
    if (date < axis.start || date > axis.end) continue;
    total += tokens;
    if (tokens) active++;
    peak = Math.max(peak, tokens);
  }
  return { start, end, days, active, peak, average: total / days, previous,
    delta: previous ? (total - previous) / previous : null };
}

export function summarize(a: LocalAgent, axis: ReturnType<typeof timeline>, filter: string, metric = -1) {
  const sessions = new Set<number>();
  const models = new Map<string, number>();
  const parts = [0, 0, 0, 0];
  const series = axis.labels.map(() => 0);
  const missing = [false, false, false, false];
  let unknownSessions = false;
  let cacheRead = 0, cacheBase = 0;
  let last = 0;
  for (const [date, entries] of Object.entries(a.days)) {
    if (date < axis.start || date > axis.end) continue;
    for (const [model, usage] of Object.entries(entries)) {
      if (filter && filter !== model) continue;
      last = Math.max(last, usage.last);
      usage.sessions.forEach(s => sessions.add(s));
      usage.parts.forEach((n, i) => parts[i] += n);
      const sum = usage.parts.reduce((x, y) => x + y, 0);
      const absent = usage.missing || (a.kind === "doubaowork" ? [false, true, true, true] : []);
      if (sum) {
        absent.forEach((unknown, i) => { if (unknown) missing[i] = true; });
        if (usage.unknownSessionTokens || !usage.sessions.length) unknownSessions = true;
      }
      if (!absent[0] && !absent[2] && !absent[3]) {
        cacheRead += usage.parts[2];
        cacheBase += usage.parts[0] + usage.parts[2] + usage.parts[3];
      }
      const tokens = metric < 0 ? sum : usage.parts[metric];
      models.set(model, (models.get(model) || 0) + tokens);
      if (axis.hourly) usage.hours.forEach((n, i) => {
        series[i] += metric < 0 ? n : usage.hourParts?.[i]?.[metric] ?? 0;
      });
      else series[Math.floor((Date.parse(date) - axis.first) / day / axis.step)] += tokens;
    }
  }
  return { ...a, parts, series, last, missing, unknownSessions, cacheBase, cacheRead,
    sessions: sessions.size, tokens: metric < 0 ? parts.reduce((x, y) => x + y, 0) : parts[metric],
    models: [...models].sort((a, b) => b[1] - a[1]) };
}

// Some clients report only input. Include their known tokens in the total,
// but don't turn an unknown cache measurement into a cache miss.
export function tokenBreakdown(rows: readonly { kind: string; parts: number[]; cacheBase?: number; cacheRead?: number }[]) {
  const parts = [0, 0, 0, 0];
  let measuredInput = 0;
  let measuredReads = 0;
  let inputOnly = 0;
  for (const row of rows) {
    row.parts.forEach((n, i) => parts[i] += n);
    if (row.kind === "doubaowork") inputOnly += row.parts[0];
    else {
      measuredInput += row.cacheBase ?? (row.parts[0] + row.parts[2] + row.parts[3]);
      measuredReads += row.cacheRead ?? row.parts[2];
    }
  }
  return {
    parts, inputOnly,
    readRatio: measuredInput ? measuredReads / measuredInput : null,
  };
}

// Reuse the range totals except when the user explicitly selects a time bin.
// Hourly snapshots contain token totals only, not per-hour session counts.
export function rankModels(rows: readonly ReturnType<typeof summarize>[],
  axis: ReturnType<typeof timeline>, focus: number, filter: string, metric = -1) {
  const totals = new Map<string, { model: string; amount: number; sources: string[] }>();
  for (const row of rows) {
    const amounts = new Map<string, number>();
    if (focus >= 0) {
      const first = axis.hourly ? axis.first : axis.first + focus * axis.step * day;
      const count = axis.hourly ? 1 : axis.step;
      for (let i = 0; i < count; i++) {
        const date = iso(first + i * day);
        if (date > axis.end) break;
        for (const [model, usage] of Object.entries(row.days[date] || {})) {
          if (filter && model !== filter) continue;
          const n = axis.hourly
            ? metric < 0 ? usage.hours[focus] : usage.hourParts?.[focus]?.[metric] ?? 0
            : metric < 0 ? usage.parts.reduce((a, b) => a + b, 0) : usage.parts[metric];
          amounts.set(model, (amounts.get(model) || 0) + n);
        }
      }
    }
    for (const [model, amount] of focus < 0 ? row.models : amounts) {
      if (!amount) continue;
      const item = totals.get(model) ?? { model, amount: 0, sources: [] as string[] };
      item.amount += amount;
      item.sources.push(row.name);
      totals.set(model, item);
    }
  }
  return [...totals.values()].sort((a, b) => b.amount - a.amount || a.model.localeCompare(b.model));
}

// List expansion never changes the accounting scope or share denominator.
export function rankAgentUsage<T extends {
  kind: string; name: string; tokens: number; series: number[]; last: number;
}>(
  rows: readonly T[], focus: number, total: number, limit: number,
) {
  const ranked = rows.map(a => {
    const amount = focus < 0 ? a.tokens : (a.series[focus] ?? 0);
    return { ...a, amount, share: total > 0 ? amount / total * 100 : 0 };
  }).sort((a, b) => b.amount - a.amount || b.last - a.last || a.kind.localeCompare(b.kind));
  return { rows: ranked.slice(0, limit), count: ranked.length };
}

// Rounded upper bound for a labeled linear axis; no artificially inflated
// minimum bar heights that misrepresent small usage values.
export function agentChartMax(rawPeak: number) {
  const peak = Number.isFinite(rawPeak) ? Math.max(1, rawPeak) : 1;
  const magnitude = 10 ** Math.floor(Math.log10(peak));
  return ([1, 2, 2.5, 5, 10].find(n => n * magnitude >= peak) ?? 10) * magnitude;
}

// Keep the six-series chart bounded without truncating the underlying usage.
// Input rows are ranked by selected-date token total.
export function groupAgentSeries(rows: readonly { kind: string; tokens: number; series: number[] }[]) {
  const nonzero = rows.filter(a => a.tokens > 0);
  const top = (nonzero.length <= 6 ? nonzero : nonzero.slice(0, 5))
    .map(a => ({ kind: a.kind, series: a.series, grouped: false }));
  if (nonzero.length <= 6) return top;
  const rest = nonzero.slice(5);
  return [...top, {
    kind: "other-agents",
    series: rest[0].series.map((_, i) => rest.reduce((n, a) => n + a.series[i], 0)),
    grouped: true,
  }];
}
