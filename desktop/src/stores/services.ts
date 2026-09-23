/**
 * 服务域状态与逻辑（ stores 拆分）。
 *
 * 从 PanelApp 零行为变更迁出：服务列表/选中态/运行态映射/模型缓存读取/
 * comment 草稿与别名映射草稿/下拉选项常量/入口出口提示。
 * PanelApp 与 ServicesView 共享同一份实例。
 */
import { computed, reactive, ref, watch } from "vue";
import { cfg, status, selected, selectedSvc, page, isSvcEnabled, ALL } from "./config";
import { range } from "./stats";
import { api } from "../api";
import { showToast } from "./ui";
import { modelCache } from "../composables/useModels";

// ---------- 列表与运行态 ----------

export const serviceList = computed(() =>
  (cfg.services || []).filter((s: any) => s.comment || s === selectedSvc.value)
);

export const runningMap = computed<Record<string, boolean>>(() => {
  const m: Record<string, boolean> = {};
  (status.services || []).forEach((s: any) => {
    if (s.id) m[s.id] = !!s.running;
    else m[s.name] = !!s.running;
  });
  return m;
});

// 忙碌态：服务有活跃任务（引擎 /status 的 task.active）
export const busyMap = computed<Record<string, boolean>>(() => {
  const m: Record<string, boolean> = {};
  (status.services || []).forEach((s: any) => {
    if (s.id) m[s.id] = !!s.task?.active;
    else m[s.name] = !!s.task?.active;
  });
  return m;
});

export const anyRunning = computed(() => Object.values(runningMap.value).some(Boolean));
export const anyBusy = computed(() => Object.values(busyMap.value).some(Boolean));

// ---------- 选中服务 ----------

export const activeSvcRunning = computed(
  () => !!activeSvc.value && !!runningMap.value[activeSvc.value.id || activeSvc.value.comment]
);

export const activeSvc = computed(() => {
  if (selected.value === ALL) return null;
  const cur = selectedSvc.value;
  if (cur && (cfg.services || []).includes(cur)) return cur;
  // 身份查找：id 优先（稳定身份，改名瞬间列表身份不变），comment 兼容兜底
  const byId = serviceList.value.find((s: any) => s.id === selected.value) || null;
  const byName = byId || serviceList.value.find((s: any) => s.comment === selected.value) || null;
  if (byName) selectedSvc.value = byName;
  return byName;
});

export function accountById(id: string | undefined | null): any {
  return (cfg.accounts || []).find((a: any) => a.id === id);
}

export const activeSvcAccount = computed(() => accountById(activeSvc.value?.account));

// ---------- 账号展示辅助 ----------

export function accKindLabel(acc: any): string {
  const o = !!String(acc?.openai_url || "").trim();
  const a = !!String(acc?.anthropic_url || "").trim();
  if (o && a) return "双协议";
  if (o) return "OpenAI";
  if (a) return "Anthropic";
  return "未配置端点";
}

export function accKindClass(acc: any): string {
  const o = !!String(acc?.openai_url || "").trim();
  const a = !!String(acc?.anthropic_url || "").trim();
  return o && a ? "both" : o ? "openai" : a ? "anthropic" : "none";
}

export const accountOptions = computed(() =>
  (cfg.accounts || []).map((a: any) => ({
    value: a.id,
    label: (a.name || a.id) + " · " + accKindLabel(a),
  }))
);

// ---------- 模型缓存读取 ----------

export const fetchedModels = computed<string[]>(() => {
  const s = activeSvc.value;
  if (!s) return [];
  const acc = accountById(s.account);
  if (!acc) return [];
  const baseUrl = String(acc.openai_url || "").trim();
  const apiKey = String(acc.api_key || "").trim();
  if (!baseUrl) return [];
  return modelCache.get(`${baseUrl}\n${apiKey}`)?.models || [];
});

// ----------  白名单 / 别名 / 策略 ----------

export const policyOptions = [
  { value: "clamp", label: "clamp（白名单外强转主模型，默认）" },
  { value: "reject", label: "reject（返回 400 并列出可用模型）" },
  { value: "passthrough", label: "passthrough（白名单仅展示，请求照旧）" },
];

export const activeSvcModels = computed<string[]>({
  get: () => (activeSvc.value?.models as string[]) || [],
  set: (v) => {
    const s = activeSvc.value;
    if (!s) return;
    s.models = Array.from(new Set(v)).filter(Boolean);
  },
});

export const modelsMapDraft = ref("");
watch(activeSvc, (s) => {
  modelsMapDraft.value = Object.entries(s?.models_map || {})
    .map(([k, v]) => `${k}=${v}`)
    .join("\n");
});

function parseModelsMap(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of String(text || "").split(/\r?\n/)) {
    const idx = line.indexOf("=");
    if (idx <= 0) continue;
    const k = line.slice(0, idx).trim();
    const v = line.slice(idx + 1).trim();
    if (k && v) out[k] = v;
  }
  return out;
}

export function commitModelsMap(): boolean {
  const s = activeSvc.value;
  if (!s) return true;
  const map = parseModelsMap(modelsMapDraft.value);
  if (Object.keys(map).length !== modelsMapDraft.value.split(/\r?\n/).filter((l) => l.trim()).length) {
    showToast("别名映射存在无法解析的行（应为 对外名=上游名），已忽略无效行", "error");
  }
  s.models_map = map;
  modelsMapDraft.value = Object.entries(map).map(([k, v]) => `${k}=${v}`).join("\n");
  return true;
}

// ---------- comment 改名草稿（） ----------

export const draftComment = ref("");
export const commentErr = ref("");
watch(activeSvc, (s) => {
  draftComment.value = s?.comment || "";
  commentErr.value = "";
});

export function validateCommentName(name: string, self: any): string {
  const v = String(name || "").trim();
  if (!v) return "名称不能为空";
  if (/[\/\\:*?"<>|]/.test(v)) return "名称含非法文件名字符（/ \\ : * ? \" < > |）";
  const dup = (cfg.services || []).find((s: any) => s !== self && s.comment === v);
  if (dup) return `与其他服务重名：「${v}」（:${dup.listen_address} · ${dup.model || "?"}）`;
  return "";
}

export function commitComment(): boolean {
  const s = activeSvc.value;
  if (!s) return true;
  if (draftComment.value === s.comment) {
    commentErr.value = "";
    return true;
  }
  const err = validateCommentName(draftComment.value, s);
  if (err) {
    commentErr.value = err; // 不写回、不 toast
    return false;
  }
  commentErr.value = "";
  s.comment = draftComment.value.trim();
  return true;
}

// ---------- 下拉选项常量 ----------

export const clientOptions = [
  { value: "auto", label: "auto（自动识别协议）" },
  { value: "anthropic", label: "anthropic（Claude Code）" },
  { value: "openai", label: "openai（Codex / OpenAI 兼容）" },
];
export const apiOptions = [
  { value: "openai-completions", label: "openai-completions（pi / 常规 Chat，整包透传）" },
  { value: "openai-responses", label: "openai-responses（Codex 专属 Responses）" },
  { value: "anthropic-messages", label: "anthropic-messages（Claude Code）" },
];
export const upstreamApiOptions = [
  { value: "openai-completions", label: "openai-completions（上游只支持 Chat → 自动转换）" },
  { value: "openai-responses", label: "openai-responses（上游原生支持 Responses，如 DeepSeek → 整包透传）" },
];
export const thinkingOptions = [
  { value: "auto", label: "auto（按上游自动推断）" },
  { value: "passthrough", label: "passthrough（thinking 对象原样透传，DeepSeek / Kimi 类）" },
  { value: "effort", label: "effort（reasoning_effort 档位，OpenAI 标准）" },
  { value: "enable_thinking", label: "enable_thinking（布尔开关，DashScope / Qwen 类）" },
  { value: "none", label: "none（不透传）" },
];

// ---------- 入口 / 出口提示 ----------

export const entryProto = computed(() => {
  const api = activeSvc.value?.api || "";
  if (api === "anthropic-messages") return "入口 /v1/messages（Anthropic Messages）";
  if (api === "openai-responses") return "入口 /v1/responses（OpenAI Responses）";
  if (api === "openai-completions") return "入口 /chat/completions（Chat Completions）";
  const c = activeSvc.value?.client || "auto";
  if (c === "anthropic") return "入口 /v1/messages（Anthropic Messages）";
  if (c === "openai") return "入口 /v1/responses · /chat/completions（OpenAI 兼容）";
  return "自动识别：/v1/messages · /v1/responses · /chat/completions";
});

export const outHint = computed(() => {
  const s = activeSvc.value;
  const acc = accountById(s?.account);
  if (!s || !acc) return "请先绑定账号";
  const o = String(acc.openai_url || "").trim();
  const a = String(acc.anthropic_url || "").trim();
  const api = s.api || "";
  if (api === "openai-completions") {
    return o
      ? `入口 Chat → 出口 ${o}（整包透传，零转换）`
      : "⚠ 该账号未配置 OpenAI 端点";
  }
  if (api === "openai-responses") {
    if (!o) return "⚠ 该账号未配置 OpenAI 端点";
    const up = s.upstream_api || "openai-completions";
    return up === "openai-responses"
      ? `入口 Responses → 出口 ${o}（上游原生支持，整包透传）`
      : `入口 Responses → 出口 ${o}（转 Chat 发送，响应转回 Responses）`;
  }
  if (api === "anthropic-messages") {
    return a
      ? `入口 /v1/messages → 出口 ${a}（直连透传）`
      : o
        ? `入口 /v1/messages → 出口 ${o}（转换发送）`
        : "⚠ 该账号未配置任何端点";
  }
  // auto
  if (a) return `自动识别 → Claude 透传 ${a}；Codex 请求需 OpenAI 端点`;
  return o ? `自动识别 → 出口 ${o}（Claude 转换 / Codex 透传）` : "⚠ 该账号未配置任何端点";
});

// ---------- 悬浮窗目标服务 ----------

export const floatService = computed(() =>
  selected.value === ALL
    ? ""
    : serviceList.value.find((s: any) => (s.id || s.comment) === selected.value)?.comment || ""
);

// ---------- 统一入口（config 顶层 entry 块） ----------

/**
 * 归一化顶层 entry 块（缺省端口 11010 / providers 空对象）。
 * 在 loadConfig 时调用：让 entry 块进入配置快照，避免首次渲染卡片时
 * 才补字段导致「未保存改动」误报。
 */
export function ensureEntryCfg(c: any) {
  if (!c.entry || typeof c.entry !== "object") c.entry = {};
  const e = c.entry;
  if (typeof e.enabled !== "boolean") e.enabled = false;
  if (!Number.isFinite(e.port) || Number(e.port) <= 0) e.port = 11010;
  if (typeof e.auth_token !== "string") e.auth_token = "";
  if (typeof e.listen !== "boolean") e.listen = true; // 缺省 = 启用即自动监听
  if (!e.providers || typeof e.providers !== "object") e.providers = {};
}

export const entryCfg = computed<any>(() => {
  ensureEntryCfg(cfg);
  return cfg.entry;
});

export const entryRunning = computed(() => !!status.entry?.running);
export const entryPortLive = computed(() => Number(status.entry?.port) || Number(entryCfg.value.port) || 11010);

/** 非钉选服务的对外名集合（models 白名单 ∪ 别名键 ∪ 主模型）。 */
function svcExternalNames(s: any): string[] {
  if (s.override_model) return []; // 钉选服务只以服务名发布
  const out: string[] = [];
  const push = (n: any) => {
    const v = String(n ?? "").trim();
    if (v && !out.includes(v)) out.push(v);
  };
  for (const m of s.models || []) push(m);
  for (const k of Object.keys(s.models_map || {})) push(k);
  push(s.model);
  return out;
}

/** 服务所属账号 {id, comment}（聚合单位 = 账号；服务经 account 字段引用账号 id）。 */
function accountOfService(svc: any): { id: string; comment: string } | null {
  const acc = (cfg.accounts || []).find((a: any) => String(a.id) === String(svc.account || ""));
  if (acc) return { id: String(acc.id), comment: String(acc.name || acc.id) };
  // 服务未引用已声明账号：以账号字段自身兜底（显示名 = 该值）
  const raw = String(svc.account || "").trim();
  return raw ? { id: raw, comment: raw } : null;
}

export function entryProviderOf(name: string): string {
  const raw = String(entryCfg.value.providers[name] || "").trim();
  if (!raw) return "";
  // 值 = 账号 id 或显示名；兼容旧服务 id/显示名（折算其所属账号），优先级与引擎一致
  const acc = (cfg.accounts || []).find(
    (a: any) => String(a.id) === raw || String(a.name || "") === raw,
  );
  if (acc) return String(acc.id);
  const svc = (cfg.services || []).find(
    (s: any) => String(s.id) === raw || String(s.comment || "") === raw,
  );
  if (svc) {
    const a = accountOfService(svc);
    if (a) return a.id;
  }
  return raw;
}

/** 指定/清除重名提供方（值为账号 id，稳定身份；清空 = 不指定，全部加前缀）。 */
export function setEntryProvider(name: string, accountId: string) {
  if (accountId) entryCfg.value.providers[name] = accountId;
  else delete entryCfg.value.providers[name];
}

// ---------- 聚合成员（聚合单位 = 账号；桌面端把已配置账号整体交给引擎） ----------

/** 参与聚合的账号显示名（来自桌面端 status，回退配置）。 */
export const entryAccounts = computed<string[]>(() => {
  const fromStatus: string[] = status.entry?.accounts || [];
  if (fromStatus.length) return fromStatus;
  return (cfg.accounts || [])
    .map((a: any) => String(a.name || a.id || "").trim())
    .filter(Boolean);
});

/** 参与聚合的服务显示名（= 这些账号下 enabled 的服务）。 */
export const entryMembers = computed<string[]>(() => {
  const fromStatus: string[] = status.entry?.members || [];
  if (fromStatus.length) return fromStatus;
  return (cfg.services || [])
    .filter((x: any) => x.enabled !== false)
    .map((x: any) => String(x.comment || x.id || "").trim())
    .filter(Boolean);
});

/**
/**
 * 重名检测（对齐引擎 EntryState.acct_bare，聚合单位 = 账号）：参与聚合的账号里，
 * 对外名（模型白名单 ∪ 别名键 ∪ 主模型）被 2 个以上账号提供 → 需要指定提供方。
 * 同一账号下的服务模型天然不重：owners 按账号去重，同账号多服务同名不算重名。
 */
export const entryDuplicates = computed(() => {
  const members = new Set(entryMembers.value);
  const byName = new Map<string, any[]>();
  for (const s of cfg.services || []) {
    if (!isSvcEnabled(s.enabled)) continue;
    if (members.size && !members.has(String(s.comment || ""))) continue;
    for (const n of svcExternalNames(s)) {
      if (!byName.has(n)) byName.set(n, []);
      byName.get(n)!.push(s);
    }
  }
  return [...byName.entries()]
    .map(([name, ss]) => {
      const owners: { id: string; comment: string }[] = [];
      for (const s of ss) {
        const a = accountOfService(s);
        if (a && !owners.some((x) => x.id === a.id)) owners.push(a);
      }
      return { name, owners };
    })
    .filter((d) => d.owners.length > 1);
});

/** 已指定 / 待指定的重名数（筛选摘要）。 */
export const entryDupSummary = computed(() => {
  const all = entryDuplicates.value;
  const fixed = all.filter((d: any) => !!entryProviderOf(d.name)).length;
  return { total: all.length, fixed, pending: all.length - fixed };
});

/** 入口对外名清单（与引擎名字表同口径：白名单 ∪ 别名键 ∪ 主模型；钉选服务用服务名）。 */
export const entryNames = computed<string[]>(() => {
  const members = new Set(entryMembers.value);
  const list: string[] = [];
  const push = (n: any) => {
    const v = String(n ?? "").trim();
    if (v && !list.includes(v)) list.push(v);
  };
  for (const s of cfg.services || []) {
    if (!isSvcEnabled(s.enabled)) continue;
    if (members.size && !members.has(String(s.comment || ""))) continue;
    if (s.override_model) {
      push(s.comment || s.id);
      continue;
    }
    for (const n of svcExternalNames(s)) push(n);
  }
  return list;
});

/** 聚合路由表规模（对外名数量）。 */
export const entryNameCount = computed(() => entryNames.value.length);

// ---------- 聚合调用概览（只统计经入口端口转发的请求，via=entry） ----------
export const entryOverview = reactive<{ error: string; rows: any[]; total: any }>({
  error: "",
  rows: [],
  total: {},
});

/** 合并 byService 行为聚合口径（命中率/覆盖率按分子分母重算，均耗时按请求数加权）。 */
function mergeAggs(rows: any[]): any {
  const t = { requests: 0, errors: 0, input: 0, read: 0, write: 0, output: 0, cost: 0, _d: 0 };
  for (const r of rows) {
    t.requests += Number(r.requests || 0);
    t.errors += Number(r.errors || 0);
    t.input += Number(r.input || 0);
    t.read += Number(r.read || 0);
    t.write += Number(r.write || 0);
    t.output += Number(r.output || 0);
    t.cost += Number(r.cost || 0);
    t._d += Number(r.avgDurationMs || 0) * Number(r.requests || 0);
  }
  const denHit = t.read + t.input;
  const denCov = denHit + t.write;
  return {
    ...t,
    cost: Math.round(t.cost * 10000) / 10000,
    hitRate: denHit > 0 ? t.read / denHit : 0,
    coverage: denCov > 0 ? t.read / denCov : 0,
    avgDurationMs: t.requests > 0 ? Math.round((t._d / t.requests) * 10) / 10 : 0,
  };
}

/** 拉取聚合概览：只取 via=entry 的记录 → 按参与账号的服务分列 → 合并总计。 */
export async function loadEntryOverview() {
  const names = new Set(entryMembers.value);
  if (!names.size) {
    entryOverview.rows = [];
    entryOverview.total = {};
    return;
  }
  entryOverview.error = "";
  try {
    const st = await api.getStats("", range.value, undefined, undefined, undefined, "entry");
    const rows = (st?.byService || [])
      .filter((r: any) => names.has(String(r.service || "")))
      .sort((a: any, b: any) => Number(b.requests || 0) - Number(a.requests || 0));
    entryOverview.rows = rows;
    entryOverview.total = mergeAggs(rows);
  } catch (e: any) {
    entryOverview.error = String(e);
  }
}

// ---------- 聚合运行态与顶栏启停 ----------
export const entryBusy = computed(() => !!status.entry?.task?.active);
export const entryStreams = computed(() => Number(status.entry?.task?.active_streams || 0));

/** 顶栏聚合启停：未启用配置时先引导去聚合页。 */
export async function toggleEntryRun() {
  if (entryRunning.value) {
    try {
      await api.stopEntry();
      showToast("聚合已停止", "success");
    } catch (e: any) {
      showToast("聚合停止失败: " + e, "error");
    }
    return;
  }
  if (!entryCfg.value.enabled) {
    showToast("聚合未启用：请到「配置」页全局配置中启用", "error");
    page.value = "config";
    return;
  }
  try {
    await api.startEntry();
    showToast("聚合已启动监听", "success");
  } catch (e: any) {
    showToast("聚合启动失败: " + e, "error");
  }
}

/** 是否随应用自动监听端口（entry.listen；关闭 = 只保留聚合配置，手动启动）。 */
export const entryListen = computed(() => entryCfg.value.listen !== false);
