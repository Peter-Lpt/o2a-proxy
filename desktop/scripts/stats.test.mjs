import assert from "node:assert/strict";
import { createServer } from "vite";

// The store reads preferences on import. Keep the Node fixture in memory
// even when the host has a persistent Web Storage backend.
const preferences = new Map();
Object.defineProperty(globalThis, "localStorage", {
  configurable: true,
  value: {
    getItem: key => preferences.get(key) ?? null,
    setItem: (key, value) => preferences.set(key, String(value)),
    removeItem: key => preferences.delete(key),
  },
});

// 用 Vite 加载实际 store，手动控制 Tauri 响应顺序。
const server = await createServer({ configFile: false, optimizeDeps: { noDiscovery: true, include: [] }, server: { middlewareMode: true, hmr: false } });
try {
  const { api } = await server.ssrLoadModule("/src/api.ts");
  const s = await server.ssrLoadModule("/src/stores/stats.ts");
  const { selected, selectedSvc, cfg } = await server.ssrLoadModule("/src/stores/config.ts");
  const stats = [], live = [];
  api.getStats = () => new Promise((resolve, reject) => stats.push({ resolve, reject }));
  api.getLive = () => new Promise((resolve, reject) => live.push({ resolve, reject }));

  assert.equal(s.range.value, "today");
  s.persistRangePref();
  assert.equal(preferences.get("o2a-stats-range"), "today");
  const first = s.loadStats();
  selected.value = "svc-b";
  const second = s.loadStats();
  stats[1].resolve({ today: 2 });
  await second;
  stats[0].resolve({ today: 1 });
  await first;
  assert.equal(s.stats.today, 2);

  s.range.value = "custom";
  s.persistRangePref();
  assert.equal(preferences.has("o2a-stats-range"), false);
  s.customRange.value = { start: "2026-01-01", end: "2026-01-02" };
  const old = s.loadStats();
  s.customRange.value.end = "2026-01-03";
  const current = s.loadStats();
  stats[2].reject(new Error("obsolete"));
  await old;
  assert.equal(s.statsLoading.value, true);
  assert.equal(s.statsError.value, "");
  stats[3].resolve({ today: 3 });
  await current;
  assert.equal(s.statsLoading.value, false);

  s.modelFilter.value = "missing";
  const failed = s.loadStats();
  await s.loadStats();
  assert.equal(stats.length, 5);
  stats[4].reject(new Error("current"));
  await failed;
  assert.match(s.statsError.value, /current/);
  assert.equal(s.stats.today, undefined);
  s.modelFilter.value = "";

  const a = s.loadLive();
  s.modelFilter.value = "b";
  const b = s.loadLive();
  s.modelFilter.value = "";
  const back = s.loadLive();
  live[2].resolve({ records: [3] });
  await back;
  live[0].resolve({ records: [1] });
  live[1].reject(new Error("obsolete"));
  await Promise.all([a, b]);
  assert.deepEqual(s.liveRecords.value, [3]);
  cfg.services = [{ id: "svc-b", account: "fixture", pricing: "none" }];
  selectedSvc.value = cfg.services[0];
  assert.deepEqual(s.quotaAccounts.value, ["fixture"]);
  const quota = [];
  api.getQuota = () => new Promise(resolve => quota.push(resolve));
  const before = s.loadQuota();
  s.invalidateQuota();
  const after = s.loadQuota();
  quota[1]({ remaining: 8 });
  await after;
  quota[0]({ remaining: 1 });
  await before;
  assert.equal(s.quotaSnapshot.value.remaining, 8);
  console.log("stats, live and quota race tests passed");
} finally {
  await server.close();
}
