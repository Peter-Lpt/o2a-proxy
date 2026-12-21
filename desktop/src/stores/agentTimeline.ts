export interface LocalAgent {
  kind: string;
  name: string;
  warning: string;
  detected?: boolean;
  official?: boolean;
  days: Record<string, Record<string, {
    hours: number[]; sessions: number[]; parts: number[]; last: number;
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

export function summarize(a: LocalAgent, axis: ReturnType<typeof timeline>, filter: string) {
  const sessions = new Set<number>();
  const models = new Map<string, number>();
  const parts = [0, 0, 0, 0];
  const series = axis.labels.map(() => 0);
  let last = 0;
  for (const [date, entries] of Object.entries(a.days)) {
    if (date < axis.start || date > axis.end) continue;
    for (const [model, usage] of Object.entries(entries)) {
      if (filter && filter !== model) continue;
      last = Math.max(last, usage.last);
      usage.sessions.forEach(s => sessions.add(s));
      usage.parts.forEach((n, i) => parts[i] += n);
      const tokens = usage.parts.reduce((x, y) => x + y, 0);
      models.set(model, (models.get(model) || 0) + tokens);
      if (axis.hourly) usage.hours.forEach((n, i) => series[i] += n);
      else series[Math.floor((Date.parse(date) - axis.first) / day / axis.step)] += tokens;
    }
  }
  return { ...a, parts, series, last, sessions: sessions.size, tokens: parts.reduce((x, y) => x + y, 0),
    models: [...models].sort((a, b) => b[1] - a[1]) };
}
