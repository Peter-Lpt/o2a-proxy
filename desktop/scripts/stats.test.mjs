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
  const { selected, selectedSvc, cfg, status, page, snapCfg, rollbackCfg } = await server.ssrLoadModule("/src/stores/config.ts");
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

  const entry = await server.ssrLoadModule("/src/stores/services.ts");
  selected.value = "__entry__";
  selectedSvc.value = null;
  page.value = "config";
  cfg.accounts = ["a", "b", "c", "d"].map((id, index) => ({
    id, name: index === 0 ? "d" : id.toUpperCase(), openai_url: "https://" + id + ".invalid", api_key: "test", pricing: "none",
  }));
  cfg.services = [
    { id: "svc-entry", kind: "entry", members: ["d"], providers: { common: "d" } },
    { id: "pin", account: "a", comment: "excluded", override_model: true },
    { id: "b-service", account: "b", models: ["common", "only-b"] },
    { id: "d-service", account: "d", models: ["common", "only-d"] },
  ];
  status.entry = { running: true, members: ["excluded"], accounts: ["d", "B", "C", "D"] };
  entry.ensureEntryCfg(cfg);
  snapCfg();
  assert.deepEqual(entry.entryAccounts.value, ["D"], "a display name must not shadow a selected id");
  assert.deepEqual(entry.entryAccountChoices.value.map(a => a.on), [false, false, false, true]);
  assert.deepEqual(entry.entryPinnedServices.value, [], "old status cannot reintroduce a service");
  assert.deepEqual(s.quotaAccounts.value, ["d"]);
  api.getStats = async () => ({});
  const quotaRequests = [];
  api.getQuota = async id => { quotaRequests.push(id); };
  await s.loadStats();
  assert.deepEqual(quotaRequests, [], "no background quota probe during editing");
  entry.entryOverview.rows = [{account:"d", accountName:"D", requests:3}, {account:"a", accountName:"d", requests:7}];
  assert.equal(entry.entryAccountGroups.value[0].requests, 3, "a display name must not override another id's usage");
  status.entry.task = {upstream_failed:["d"], upstream_cached:["B","D"]};
  assert.deepEqual(entry.entryUpstream.value.failed, []);
  assert.deepEqual(entry.entryUpstream.value.cached, ["D"]);
  cfg.entry.providers.stale = "deleted";
  assert.deepEqual(entry.entryMissingProviders.value, ["stale"]);
  entry.setEntryProvider("stale", "");

  const calls = [];
  let finish;
  api.fetchModels = url => {
    calls.push(url);
    return new Promise(resolve => { finish = resolve; });
  };
  const pending = entry.fetchEntryAccountModels();
  assert.deepEqual(calls, ["https://d.invalid"]);
  entry.toggleEntryAccount("d", false);
  assert.deepEqual(cfg.entry.accounts, ["d"], "unchecking the last selected account must not select all");
  entry.toggleEntryAccount("b", true);
  assert.equal(entry.entryDupSummary.value.fixed, 1);
  entry.toggleEntryAccount("d", false);
  finish({ ok: true, models: ["common", "late-d"] });
  await pending;
  assert.deepEqual(entry.entryModelChoices.value, ["common", "only-b"]);
  assert.deepEqual(entry.entryDuplicates.value, []);
  assert.deepEqual(entry.entryUnusedProviders.value, []);
  assert.deepEqual(cfg.entry.providers, { common: "d" });
  assert.deepEqual(s.quotaAccounts.value, ["b"]);
  assert.deepEqual(calls, ["https://d.invalid"], "changing selection is local");
  cfg.entry.accounts = ["B", "D"];
  entry.toggleEntryAccount("d", false);
  assert.deepEqual(cfg.entry.accounts, ["b"], "legacy display names can be deselected");
  cfg.entry.accounts = ["deleted"];
  entry.clearStaleEntryAccounts();
  assert.equal(await entry.fetchEntryAccountModels(), 0);
  assert.deepEqual(entry.entryAccounts.value, []);
  assert.deepEqual(entry.entryModelChoices.value, []);
  assert.equal(calls.length, 1);
  entry.setEntryAllAccounts(true);
  assert.equal(entry.entryParticipantAccounts.value.length, 4);
  assert(rollbackCfg());
  assert.deepEqual(entry.entryAccounts.value, ["D"]);
  assert.deepEqual(entry.entryModelChoices.value, ["common", "late-d", "only-d"]);
  console.log("entry account scope, model requests, quota and delayed results passed");
} finally {
  await server.close();
}
