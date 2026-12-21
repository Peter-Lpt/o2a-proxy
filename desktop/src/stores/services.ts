/**
 * 服务域状态与逻辑（stores 拆分）。
 *
 * 从 PanelApp 零行为变更迁出：服务列表/选中态/运行态映射/模型缓存读取/
 * comment 草稿与别名映射草稿/下拉选项常量/入口出口提示。
 * PanelApp 与 ServicesView 共享同一份实例。
 */
import { computed, reactive, ref, watch } from "vue";
import { cfg, status, selected, selectedSvc, page, isSvcEnabled, ALL } from "./config";
import {
  DEFAULT_ENTRY_PORT,
  ensureEntryMirror,
  entryDisplayNameOf,
  entryServiceIdOf,
  findEntryService,
  isEntryService,
  listableServices,
} from "./entryShape";
import { range } from "./stats";
import { api } from "../api";
import { errText, showToast, toastError } from "./ui";
import { cacheKey, modelCache, modelCacheVersion, performFetchModels } from "../composables/useModels";

// ---------- 列表与运行态 ----------

export const serviceList = computed(() =>
  listableServices(cfg.services as any[], selectedSvc.value)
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

/**
 * 账号引用是否命中该账号：id 优先，显示名兜底（两者都 trim 后比较）。
 *
 * 服务的 `account`、勾选的 `entry.accounts`、`entry.providers` 的值历史上都允许写
 * 账号 id 或显示名；各处以前各写一份（有的只 String() 一侧、有的漏 trim），这里收敛成一个口径。
 */
export function accountMatches(acc: any, ref: unknown): boolean {
  const v = String(ref ?? "").trim();
  if (!v) return false;
  return String(acc?.id ?? "").trim() === v || String(acc?.name ?? "").trim() === v;
}

/** 按引用（id 或显示名）找账号；找不到返回 null。只认 id 的路径用 `accountById`，别混用。 */
export function findAccountByRef(ref: unknown): any | null {
  return (cfg.accounts || []).find((a: any) => accountMatches(a, ref)) || null;
}

export const activeSvcAccount = computed(() => accountById(activeSvc.value?.account));

// ---------- 账号展示辅助 ----------

export function accKindLabel(acc: any): string {
  const o = !!String(acc?.openai_url || "").trim();
  const a = !!String(acc?.anthropic_url || "").trim();
  const m = !!String(
    acc?.image_url || acc?.video_url || acc?.speech_url || acc?.transcription_url || ""
  ).trim();
  if (o && a) return "双协议";
  if (o) return "OpenAI";
  if (a) return "Anthropic";
  if (m) return "媒体";
  return "未配置端点";
}

export function accKindClass(acc: any): string {
  const o = !!String(acc?.openai_url || "").trim();
  const a = !!String(acc?.anthropic_url || "").trim();
  const m = !!String(
    acc?.image_url || acc?.video_url || acc?.speech_url || acc?.transcription_url || ""
  ).trim();
  return o && a ? "both" : o ? "openai" : a ? "anthropic" : m ? "media" : "none";
}

/** 媒体端点：与引擎 normalize_*_url 同口径（显式字段空时由 openai_url 推导）。 */
function mediaEndpointOf(
  acc: any,
  field: "image_url" | "video_url" | "speech_url" | "transcription_url",
  suffix: string
): string {
  const trimSlash = (u: string) => u.replace(/\/+$/, "");
  const raw = trimSlash(String(acc?.[field] || "").trim());
  if (raw) {
    if (raw.endsWith("/chat/completions")) {
      return raw.slice(0, -"/chat/completions".length) + suffix;
    }
    if (raw.endsWith("/v1") || raw.endsWith("/v1beta")) {
      return raw + suffix;
    }
    return raw;
  }
  const o = trimSlash(String(acc?.openai_url || "").trim());
  if (!o) return "";
  const base = o.endsWith("/chat/completions") ? o.slice(0, -"/chat/completions".length) : o;
  return base + suffix;
}

/** 图片生成端点：与引擎 normalize_image_url 同口径（image_url 空时由 openai_url 推导）。 */
export function imageEndpointOf(acc: any): string {
  return mediaEndpointOf(acc, "image_url", "/images/generations");
}
export function videoEndpointOf(acc: any): string {
  return mediaEndpointOf(acc, "video_url", "/videos");
}
export function speechEndpointOf(acc: any): string {
  return mediaEndpointOf(acc, "speech_url", "/audio/speech");
}
export function transcriptionEndpointOf(acc: any): string {
  return mediaEndpointOf(acc, "transcription_url", "/audio/transcriptions");
}

export const accountOptions = computed(() =>
  (cfg.accounts || []).map((a: any) => ({
    value: a.id,
    label: (a.name || a.id) + " · " + accKindLabel(a),
  }))
);

// ---------- 模型缓存读取 ----------

export const fetchedModels = computed<string[]>(() => {
  // touch 版本号：Map 不是响应式的，不这样读会在 ↻ 拉取成功后仍显示旧缓存
  modelCacheVersion.value;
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

// ---------- comment 改名草稿 ----------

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
  // 入口服务的 comment 是聚合显示名的权威来源（entryDisplayNameOf 服务优先）：改名后把镜像
  // 一起更新，否则保存时"镜像 → 服务"的 comment 同步会把刚改的名字写回旧值。
  if (isEntryService(s)) entryCfg.value.comment = s.comment;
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
  { value: "openai-images", label: "openai-images（图片生成 /v1/images/generations）" },
  { value: "openai-videos", label: "openai-videos（视频生成 /v1/videos）" },
  { value: "openai-audio", label: "openai-audio（语音合成 /v1/audio/speech · 识别 /v1/audio/transcriptions）" },
];
export const upstreamApiOptions = [
  { value: "openai-completions", label: "openai-completions（上游只支持 Chat → 自动转换）" },
  { value: "openai-responses", label: "openai-responses（上游原生支持 Responses，如 DeepSeek → 整包透传）" },
  { value: "openai-images", label: "openai-images（上游 OpenAI Images 兼容 → 整包透传）" },
  { value: "dashscope-images", label: "dashscope-images（上游 DashScope 原生 multimodal-generation → 转协议）" },
  { value: "openai-videos", label: "openai-videos（上游 OpenAI Videos 兼容 → 整包透传）" },
  { value: "dashscope-videos", label: "dashscope-videos（上游 DashScope 异步视频任务 → 转协议）" },
  { value: "openai-audio", label: "openai-audio（上游 OpenAI Audio 兼容 → 整包透传）" },
  { value: "dashscope-audio", label: "dashscope-audio（上游 DashScope TTS / ASR 原生 → 转协议）" },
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
  if (api === "openai-images") return "入口 /v1/images/generations（OpenAI Images）";
  if (api === "openai-videos") return "入口 /v1/videos（OpenAI Videos）";
  if (api === "openai-audio") return "入口 /v1/audio/speech · /v1/audio/transcriptions（OpenAI Audio）";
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
  if (api === "openai-images") {
    const i = imageEndpointOf(acc);
    if (!i) return "⚠ 该账号未配置图片端点（image_url，或可用 openai_url 推导）";
    const up = s.upstream_api || "openai-images";
    return up === "dashscope-images"
      ? `入口 Images → 出口 ${i}（转 DashScope 原生 multimodal-generation）`
      : `入口 Images → 出口 ${i}（OpenAI Images 整包透传）`;
  }
  if (api === "openai-videos") {
    const v = videoEndpointOf(acc);
    if (!v) return "⚠ 该账号未配置视频端点（video_url，或可用 openai_url 推导）";
    const up = s.upstream_api || "openai-videos";
    return up === "dashscope-videos"
      ? `入口 Videos → 出口 ${v}（转 DashScope 异步视频任务）`
      : `入口 Videos → 出口 ${v}（OpenAI Videos 整包透传）`;
  }
  if (api === "openai-audio") {
    const sp = speechEndpointOf(acc);
    const tr = transcriptionEndpointOf(acc);
    if (!sp && !tr) {
      return "⚠ 该账号未配置音频端点（speech_url / transcription_url，或可用 openai_url 推导）";
    }
    const up = s.upstream_api || "openai-audio";
    const how = up === "dashscope-audio" ? "转 DashScope 原生协议" : "OpenAI Audio 整包透传";
    return `入口 Audio → 出口 speech ${sp || "未配置"} · transcriptions ${tr || "未配置"}（${how}）`;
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
 * 归一化顶层 entry 块（缺省端口 = DEFAULT_ENTRY_PORT / providers 空对象）。
 * 在 loadConfig 时调用：让 entry 块进入配置快照，避免首次渲染卡片时
 * 才补字段导致「未保存改动」误报。
 */
export function ensureEntryCfg(c: any) {
  // 规则本身在 stores/entryShape.ts（纯函数、有 Node 单测）：磁盘上聚合已经是
  // services[] 里的一条服务，配置页仍编辑一份 `entry` 镜像（读入时从服务派生、
  // 保存时折回服务），这样表单绑定不用改，而磁盘只有一种形状。
  ensureEntryMirror(c);
}

/** services[] 里显式声明的入口服务（新写法）；没有则聚合只存在于顶层 entry 块。 */
export const entryExplicitService = computed<any | null>(() =>
  findEntryService(cfg.services as any[])
);

/**
 * 聚合的配置镜像：**可写**的真实对象（表单直接 v-model 到它）。
 *
 * 磁盘上的规范形状是 `services[]` 里 `kind=entry` 的那条服务；`entry` 只是面板的编辑面，
 * 读取时由 `ensureEntryCfg` 从服务派生、保存时由 Rust 侧折回服务并删除 —— 因此这里必须
 * 返回镜像本身而不是合并出的临时对象（否则 v-model 写进临时对象会被静默丢弃）。
 */
export const entryCfg = computed<any>(() => {
  ensureEntryCfg(cfg);
  return cfg.entry;
});

/** 聚合的显示名：优先磁盘上的入口服务 comment，其次镜像，最后默认「聚合」。 */
export const entryDisplayName = computed(() =>
  entryDisplayNameOf(cfg.services as any[], cfg.entry)
);

export const entryRunning = computed(() => !!status.entry?.running);
/** 入口的真实监听端口：运行中用引擎上报值，未运行回退配置（status.entry.port 已是二者归一）。 */
export const entryPortLive = computed(() => Number(status.entry?.port) || Number(entryCfg.value.port) || DEFAULT_ENTRY_PORT);

/** 入口服务的稳定 id：services[] 里显式声明的入口优先，否则为加载期编译出的固定 id。
 *  统计、实时、日历按它查询入口实体，与普通服务同一套取数路径。 */
export const entryServiceId = computed(() =>
  entryServiceIdOf(cfg.services as any[], cfg.entry)
);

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
  const acc = findAccountByRef(raw);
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

/** providers 里已无对应重名的条目：只有跨账号重名才需要指定提供方，这些条目不生效。 */
export const entryUnusedProviders = computed<string[]>(() => {
  const dups = new Set(entryDuplicates.value.map((d: any) => d.name));
  return Object.keys(entryCfg.value.providers || {}).filter((n) => !dups.has(n));
});

/** 一键清理不生效的重名指定（只删 providers 条目，不碰其它配置）。 */
export function clearUnusedEntryProviders() {
  const names = entryUnusedProviders.value;
  if (!names.length) return;
  for (const n of names) delete entryCfg.value.providers[n];
  showToast(`已清理 ${names.length} 条不生效的重名指定`, "success");
}

// ---------- 聚合成员（聚合单位 = 账号；参与哪些账号由聚合页勾选） ----------

/** 聚合页勾选的参与账号（entry.accounts，账号 id；空 = 全部参与）。 */
export const entryAccountsSelected = computed<string[]>(() => entryCfg.value.accounts || []);

/** 未做任何勾选限制 = 全部账号参与。 */
export const entryAccountAll = computed(() => entryAccountsSelected.value.length === 0);

/** entry.accounts 里已经对不上任何已配置账号的条目（账号被删/改名/拼错）。
 *  非空时入口一个账号都不满足（选择集非空），会静默变成空聚合——必须显式提醒。 */
export const entryStaleAccounts = computed<string[]>(() =>
  entryAccountsSelected.value.filter((k) => !findAccountByRef(k))
);

/** 清理无效勾选项：清完为空 = 回到「全部账号参与」（entry.accounts 留空）。 */
export function clearStaleEntryAccounts() {
  const stale = new Set(entryStaleAccounts.value);
  if (!stale.size) return;
  entryCfg.value.accounts = entryAccountsSelected.value.filter((k) => !stale.has(k));
  showToast(
    entryCfg.value.accounts.length
      ? `已移除 ${stale.size} 个无效账号条目`
      : `已移除 ${stale.size} 个无效条目：未勾选任何账号 = 全部账号参与`,
    "success"
  );
}

/** 账号勾选面板数据源：id / 显示名 / 该账号下 enabled 服务数 / 当前是否参与。 */
export const entryAccountChoices = computed(() => {
  const sel = entryAccountsSelected.value;
  return (cfg.accounts || []).map((a: any) => {
    const id = String(a.id || "").trim();
    const name = String(a.name || id).trim();
    const services = (cfg.services || []).filter(
      (s: any) => String(s.account || "") === id && isSvcEnabled(s.enabled),
    ).length;
    // 匹配口径与引擎一致：id 或显示名都算勾选（手写 config 用显示名时不至于界面骗人）
    const on = entryAccountAll.value || sel.some((k: string) => accountMatches(a, k));
    return { id, name, services, on };
  });
});

/** 「全部账号参与」开关：开 = entry.accounts 置空；关 = 固化为当前全部账号 id。 */
export function setEntryAllAccounts(on: boolean) {
  const all = (cfg.accounts || []).map((a: any) => String(a.id || "").trim()).filter(Boolean);
  entryCfg.value.accounts = on ? [] : all;
}

/**
 * 勾选 / 取消某个账号。从「全部参与」状态开始取消时，先把其余账号固化为显式列表；
 * 取消到空 = 回到「全部参与」（与 entry.accounts 留空同语义）。
 */
export function toggleEntryAccount(id: string, on: boolean) {
  const e = entryCfg.value;
  const all = (cfg.accounts || []).map((a: any) => String(a.id || "").trim()).filter(Boolean);
  if (!on && !e.accounts.length) {
    e.accounts = all.filter((x: string) => x !== id);
    return;
  }
  const next = new Set<string>(e.accounts);
  if (on) next.add(id);
  else next.delete(id);
  e.accounts = [...next];
  // 取消到空 = 「全部账号参与」：反直觉，明确告知一下（否则看起来像“没选任何账号”）
  if (!e.accounts.length) showToast("未勾选任何账号 = 全部账号参与（entry.accounts 留空）", "info");
}

/** 参与聚合的账号显示名（来自桌面端 status，回退配置 + entry.accounts 勾选）。 */
export const entryAccounts = computed<string[]>(() => {
  const fromStatus: string[] = status.entry?.accounts || [];
  if (fromStatus.length) return fromStatus;
  const sel = entryAccountsSelected.value;
  return (cfg.accounts || [])
    .filter((a: any) => !sel.length || sel.some((k: string) => accountMatches(a, k)))
    .map((a: any) => String(a.name || a.id || "").trim())
    .filter(Boolean);
});

/** 参与聚合的服务显示名（= 参与账号下 enabled 的服务）。 */
export const entryMembers = computed<string[]>(() => {
  const fromStatus: string[] = status.entry?.members || [];
  if (fromStatus.length) return fromStatus;
  const sel = entryAccountsSelected.value;
  return (cfg.services || [])
    .filter((x: any) => x.enabled !== false)
    .filter((x: any) => !sel.length || sel.includes(String(x.account || "")))
    .map((x: any) => String(x.comment || x.id || "").trim())
    .filter(Boolean);
});

/**
 * 重名检测（对齐引擎 EntryState.acct_bare，聚合单位 = 账号）：参与聚合账号的名字集合
 * （上游模型 ∪ 服务发布对外名）里，同一名字被 2 个以上账号提供 → 需要指定提供方。
 * 同一账号下的服务模型天然不重：owners 按账号去重，同账号多服务同名不算重名。
 * 上游列表没拉到的账号（见 entryAccountModelsReady）只剩服务发布名参与判定。
 */
export const entryDuplicates = computed(() => {
  const byName = new Map<string, { id: string; comment: string }[]>();
  for (const [id, u] of entryAccountNames.value) {
    for (const n of u.names) {
      if (!byName.has(n)) byName.set(n, []);
      const owners = byName.get(n)!;
      if (!owners.some((o) => o.id === id)) owners.push({ id, comment: u.comment });
    }
  }
  return [...byName.entries()]
    .sort((a, b) => (a[0] < b[0] ? -1 : 1))
    .map(([name, owners]) => ({ name, owners }))
    .filter((d) => d.owners.length > 1);
});

/** 已指定 / 待指定的重名数（筛选摘要）。 */
export const entryDupSummary = computed(() => {
  const all = entryDuplicates.value;
  const fixed = all.filter((d: any) => !!entryProviderOf(d.name)).length;
  return { total: all.length, fixed, pending: all.length - fixed };
});

/**
 * 聚合名字口径（对齐引擎 acct_bare，聚合单位 = 账号）：参与账号 → 名字集合 =
 * 上游模型列表（modelCache）∪ 该账号服务发布的对外名。重名检测、候选与路由表共用
 * 这一份 —— 账号没服务也算数，只要上游列表拉到了。钉选式服务只以服务名发布
 * （由 entryPinnedServices 单列），不进账号名字集合。
 */
const entryAccountNames = computed<Map<string, { comment: string; names: Set<string> }>>(() => {
  const out = new Map<string, { comment: string; names: Set<string> }>();
  for (const a of entryParticipantAccounts.value) {
    const id = String(a.id || "").trim();
    const comment = String(a.name || id).trim();
    if (!id || !comment) continue;
    out.set(id, { comment, names: new Set(entryAccountModels.value.get(comment) || []) });
  }
  for (const s of cfg.services || []) {
    if (!isSvcEnabled(s.enabled) || s.override_model) continue;
    const acc = accountOfService(s);
    const slot = acc && out.get(acc.id);
    if (!slot) continue;
    for (const n of svcExternalNames(s)) slot.names.add(n);
  }
  return out;
});

/** 名字被几个参与账号提供（>1 = 跨账号重名，需用 账号名/模型名 消歧）。 */
function ownersOf(name: string, table: Map<string, { names: Set<string> }>): number {
  let n = 0;
  for (const u of table.values()) if (u.names.has(name)) n++;
  return n;
}

/** 参与聚合的账号对象（与引擎 account_in_entry 同口径：entry.accounts 空 = 全部）。 */
export const entryParticipantAccounts = computed<any[]>(() => {
  const sel = entryAccountsSelected.value;
  return (cfg.accounts || []).filter(
    (a: any) => !sel.length || sel.some((k: string) => accountMatches(a, k))
  );
});

/** 参与账号的上游模型列表（与服务页同一份 modelCache）：账号显示名 → 模型名。 */
export const entryAccountModels = computed<Map<string, string[]>>(() => {
  // touch 版本号：拉取完成后要立刻重算（候选列表与重名检测都读这份）
  modelCacheVersion.value;
  const out = new Map<string, string[]>();
  for (const a of entryParticipantAccounts.value) {
    const disp = String(a.name || a.id || "").trim();
    const baseUrl = String(a.openai_url || "").trim();
    const apiKey = String(a.api_key || "").trim();
    if (!disp || !baseUrl || !apiKey) continue;
    const models = modelCache.get(cacheKey(baseUrl, apiKey))?.models || [];
    if (models.length) out.set(disp, models);
  }
  return out;
});

/** 有没有拉到任何参与账号的模型列表（没拉过时要提醒去 ↻ 刷新）。 */
export const entryAccountModelsReady = computed(() => entryAccountModels.value.size > 0);

/**
 * 手动刷新模型名：先让入口重拉上游名字表（引擎 /_refresh_models），再拉各账号的前端候选。
 * 两步都要：引擎那张表决定「能不能路由」，前端这份决定「白名单/重名检测能选什么」。
 * 返回 { names } = 引擎侧刷新后的对外名数；未运行时会抛错由调用方提示。
 */
export async function refreshEntryModels(): Promise<{ names: number }> {
  const r = await api.refreshEntryModels();
  return { names: Number(r?.names || 0) };
}

/** 逐参与账号拉上游模型列表（复用服务页的缓存与并发去重）。 */
export async function fetchEntryAccountModels(): Promise<number> {
  const jobs = entryParticipantAccounts.value
    .map((a: any) => [String(a.openai_url || "").trim(), String(a.api_key || "").trim()] as const)
    .filter(([url, key]) => url && key)
    .map(([url, key]) => performFetchModels(url, key).catch(() => null));
  const done = await Promise.all(jobs);
  return done.filter((x) => x && x.length).length;
}

/**
 * 聚合可选模型名：参与账号的上游模型列表 ∪ 服务侧对外名。只出模型名、不出服务名；
 * 裸名恒可选；跨账号重名再补 `账号名/模型名` 前缀写法（没发布的名字靠 entry.models
 * 权威声明 + 账号兜底归属转发）。
 */
export const entryModelChoices = computed<string[]>(() => {
  const table = entryAccountNames.value;
  const out: string[] = [];
  const push = (v: string) => {
    const x = String(v ?? "").trim();
    if (x && !out.includes(x)) out.push(x);
  };
  for (const u of table.values()) {
    for (const n of [...u.names].sort()) {
      // 唯一名出裸名；跨账号重名裸名与前缀都可选（裸名条目 = 全账号放行，
      // 调用时用 账号名/模型名 消歧，或在重名检测里指定提供方后直接用裸名）
      push(n);
      if (ownersOf(n, table) > 1) push(`${u.comment}/${n}`);
    }
  }
  return out;
});

/** 参与聚合的钉选式服务名（只能以服务名调用；启用白名单后会被入口挡住）。 */
export const entryPinnedServices = computed<string[]>(() => {
  const members = new Set(entryMembers.value);
  return (cfg.services || [])
    .filter((s: any) => isSvcEnabled(s.enabled) && s.override_model)
    .map((s: any) => String(s.comment || s.id || "").trim())
    .filter((n: string) => n && (!members.size || members.has(n)));
});

/**
 * 入口路由表对外名（与引擎 EntryState.candidates 同口径 = 能当模型名用的名字）：
 * 模型对外名（同账号多服务同名算一个；跨账号重名展开为 账号名/裸名）
 * + 钉选式（override_model）服务名。非钉选服务的服务名不列。
 */
export const entryNames = computed<string[]>(() => {
  const list: string[] = [...entryPinnedServices.value];
  const push = (v: string) => {
    const x = String(v ?? "").trim();
    if (x && !list.includes(x)) list.push(x);
  };
  const table = entryAccountNames.value;
  const bare = [...new Set([...table.values()].flatMap((u) => [...u.names]))].sort();
  for (const n of bare) {
    const owners = [...table.values()].filter((u) => u.names.has(n));
    if (owners.length > 1) for (const u of owners) push(`${u.comment}/${n}`);
    else push(n);
  }
  return list;
});

/** 聚合模型白名单（entry.models；空 = 不限制）。 */
export const entryWhitelist = computed<string[]>(() => entryCfg.value.models || []);

/** 白名单里无法归属的条目：既不是可选/裸模型名，也不是钉选服务名（账号改名/删除或拼错）。 */
export const entryStaleWhitelist = computed(() => {
  const ok = new Set([...entryModelChoices.value, ...entryPinnedServices.value]);
  // 裸名也是合法条目（重名时靠前缀写法 / 提供方指定调用），不算无法归属
  for (const u of entryAccountNames.value.values()) for (const n of u.names) ok.add(n);
  return entryWhitelist.value.filter((n) => !ok.has(n));
});

/** 入口对外名数量：白名单为空 = 路由表全量；非空 = entry.models 条目数（主模型恒放行再 +1）。 */
export const entryNameCount = computed(() => {
  const wl = entryWhitelist.value;
  if (!wl.length) return entryNames.value.length;
  const m = String(entryCfg.value.model || "").trim();
  return m && !wl.includes(m) ? wl.length + 1 : wl.length;
});

// ---------- 聚合调用概览（入口服务名下的请求，按账号拆开） ----------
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

/** 拉取聚合概览：按入口服务查询（记录就记在入口服务名下）→ 按账号汇总（后端 byAccount）
 *  → 合并总计。账号口径能盖住“参与但没有服务”的账号（引擎合成的账号直达流量）。
 */
export async function loadEntryOverview() {
  entryOverview.error = "";
  try {
    const st = await api.getStats(entryServiceId.value, range.value);
    const rows: any[] = (Array.isArray(st?.byAccount) ? st.byAccount : [])
      .map((r: any) => ({
        ...r,
        accountName: String(r.accountName || accountById(String(r.account || ""))?.name || r.account || ""),
      }))
      .sort((a: any, b: any) => Number(b.requests || 0) - Number(a.requests || 0));
    entryOverview.rows = rows;
    entryOverview.total = rows.length ? mergeAggs(rows) : {};
  } catch (e) {
    entryOverview.rows = [];
    entryOverview.total = {};
    // 只落状态（由 EntryView 的行内错误条展示），不弹 toast
    entryOverview.error = errText(e);
  }
}

/**
 * 聚合账号卡的数据源：参与账号 → 该账号下的 enabled 服务（名/端口/运行态）+ 账号级用量。
 * 没有 enabled 服务的账号标 `direct`：引擎为它合成账号直达服务（账号端点 + 密钥直转），
 * 所以它也会有真实流量（以前按服务列会整个看不到）。
 */
export const entryAccountGroups = computed(() => {
  const statOf = new Map<string, any>();
  for (const r of entryOverview.rows || []) {
    for (const k of [String(r.account || ""), String(r.accountName || "")]) if (k) statOf.set(k, r);
  }
  const statusOf = new Map<string, any>();
  for (const s of status.services || []) statusOf.set(String(s.name || ""), s);
  return entryParticipantAccounts.value.map((a: any) => {
    const id = String(a.id || "").trim();
    const name = String(a.name || id).trim();
    const stat = statOf.get(id) || statOf.get(name);
    const services = (cfg.services || [])
      .filter((s: any) => String(s.account || "") === id && isSvcEnabled(s.enabled))
      .map((s: any) => {
        const n = String(s.comment || s.id || "");
        const st = statusOf.get(n) || {};
        return {
          name: n,
          port: st.port ?? s.listen_address ?? "?",
          model: st.model || s.model || "",
          running: !!st.running,
          busy: !!st.task?.active,
        };
      });
    return {
      id,
      name,
      services,
      direct: services.length === 0,
      requests: Number(stat?.requests || 0),
      errors: Number(stat?.errors || 0),
      hitRate: Number(stat?.hitRate || 0),
      tokens: Number(stat?.input || 0) + Number(stat?.read || 0) + Number(stat?.output || 0),
      cost: Number(stat?.cost || 0),
    };
  });
});

// ---------- 聚合运行态与顶栏启停 ----------
export const entryBusy = computed(() => !!status.entry?.task?.active);

/**
 * 引擎侧「上游模型名」的现状（`/status` 里的 upstream_* 字段）。
 * 桌面端 get_status 已把整份 /status 塞进 status.entry.task，所以这些字段一直拿得到，
 * 只是以前面板没展示：而裸名只命中单账号、前缀名消失这类退化，根因就是这里列出的账号。
 */
export const entryUpstream = computed(() => {
  const t: any = status.entry?.task || {};
  const asList = (v: any): string[] =>
    Array.isArray(v) ? v.map((x: any) => String(x || "").trim()).filter(Boolean) : [];
  return {
    total: Number(t.upstream_total || 0),
    names: Number(t.upstream_names || 0),
    // 入口当前真正可路由的对外名数（引擎按白名单算好的 candidates）
    routes: Number(t.names || 0),
    failed: asList(t.upstream_failed),
    cached: asList(t.upstream_cached),
    fetchedAt: String(t.models_fetched_at || "").trim(),
    // 拉过（total>0）、没有失败账号、也没用过期缓存 = 上游名是完整的
    ready:
      Number(t.upstream_total || 0) > 0 &&
      asList(t.upstream_failed).length === 0 &&
      asList(t.upstream_cached).length === 0,
  };
});

/** 顶栏聚合启停：未启用配置时先勾上「启用聚合」并引导去聚合页保存。 */
export async function toggleEntryRun() {
  if (entryRunning.value) {
    try {
      await api.stopEntry();
      showToast("聚合已停止", "success");
    } catch (e) {
      toastError("聚合停止失败", e);
    }
    return;
  }
  if (!entryCfg.value.enabled) {
    // 真的把开关打开：以前只提示「已勾选」却没改配置，用户按提示找不到已勾上的开关
    entryCfg.value.enabled = true;
    showToast("已勾选「启用聚合」：到聚合页保存后生效", "info");
    selected.value = "__entry__";
    page.value = "config";
    return;
  }
  try {
    await api.startEntry();
    showToast("聚合已启动监听", "success");
  } catch (e) {
    toastError("聚合启动失败", e);
  }
}
