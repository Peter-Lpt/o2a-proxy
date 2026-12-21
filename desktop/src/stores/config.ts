/**
 * 配置/运行态单一数据源（stores/config.ts）。
 *
 * PanelApp 与拆分出的各视图组件共享同一份响应式状态：
 * - cfg / status：config.json 与引擎状态镜像
 * - selected / selectedSvc：选中服务身份（id 优先）
 * - page：主页面签
 * - 脏状态快照：snapCfg / dirty
 * - 服务 id 生成
 */
import { computed, reactive, ref } from "vue";

export const ALL = "__all__";
export const cfg = reactive<any>({});
export const status = reactive<any>({ services: [] });
export const selected = ref<string>(ALL);
export const selectedSvc = ref<any | null>(null);
export const page = ref<"stats" | "config" | "accounts" | "agents">("stats");

/** `enabled` 统一解析（与引擎 o2a-config::parse_service_enabled、桌面端 Rust 侧同口径）：
 *  缺失/其它值 = 启用；仅布尔 false 或字符串 "false" = 停用。 */
export function isSvcEnabled(v: any): boolean {
  if (v === false) return false;
  if (typeof v === "string") return v.trim().toLowerCase() !== "false";
  return true;
}

// ----------  服务身份 id ----------
// svc-<8 位十六进制随机>：稳定身份，生成后终生不变；comment 仅为显示名。
export function newSvcId(): string {
  const b = new Uint8Array(4);
  crypto.getRandomValues(b);
  return "svc-" + Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
}

export function ensureSvcIds(c: any) {
  const used = new Set<string>();
  for (const s of c.services || []) {
    // 已有且唯一的 id 一律保留（id 是稳定身份：统计记录按它归属，重造会让
    // 「聚合」这类按 id 取数的视图查不到自己的历史记录）；只补缺失/重复的。
    if (s.id && !used.has(s.id)) {
      used.add(s.id);
      continue;
    }
    let id = newSvcId();
    while (used.has(id)) id = newSvcId();
    s.id = id;
    used.add(id);
  }
}

// ----------  脏状态 ----------
// 快照用 ref 保存：snapCfg() 后即使 cfg 本身没有再次变化，dirty 也会因
// 快照依赖变化而重新计算，避免“加载/弃改后仍误报未保存”的过期脏状态。
// 初始快照直接取当前空 cfg，避免配置尚未加载时被误判为“有未保存改动”。
const cfgSnapshot = ref(JSON.stringify(cfg));
export function snapCfg() {
  cfgSnapshot.value = JSON.stringify(cfg);
}

/**
 * 真正回滚：把 cfg 就地还原成上次保存/加载时的内容。
 *
 * 只重置脏基线（旧实现）会把「已丢弃」的编辑留在内存里，下一次保存又写回
 * config.json —— 用户明明点了「丢弃」。所以丢弃必须同时回滚数据本体。
 * 就地改属性（而不是 `cfg = ...`）是因为 cfg 是模块级 reactive 单例，
 * 各视图与 PanelApp 持有的是同一个对象引用。
 */
export function rollbackCfg(): boolean {
  const snap = cfgSnapshot.value;
  let next: any;
  try {
    next = JSON.parse(snap);
  } catch {
    return false;
  }
  // 逐键删除 + 逐键写回：保证引用稳定，也保证被删掉的键真的消失
  for (const k of Object.keys(cfg)) delete (cfg as any)[k];
  Object.assign(cfg, next && typeof next === "object" ? next : {});
  return true;
}

/** 当前配置里与快照不同的字段路径（用于「逐条列出校验失败」的上下文提示）。 */
export const dirtyCount = computed(() => {
  const a = JSON.stringify(cfg);
  const b = cfgSnapshot.value;
  if (a === b) return 0;
  const parse = (s: string) => {
    try {
      return JSON.parse(s);
    } catch {
      return null;
    }
  };
  const x = parse(a);
  const y = parse(b);
  if (!x || !y) return 1;
  let n = 0;
  const walk = (p: any, q: any) => {
    if (p === q) return;
    if (typeof p !== "object" || p === null || typeof q !== "object" || q === null) {
      if (JSON.stringify(p) !== JSON.stringify(q)) n++;
      return;
    }
    const keys = new Set([...Object.keys(p), ...Object.keys(q)]);
    keys.forEach((k) => walk(p[k], q[k]));
  };
  walk(x, y);
  return n;
});

export const dirty = computed(() => JSON.stringify(cfg) !== cfgSnapshot.value);

/**
 * 补齐配置页表单直接 v-model 的可编辑块（retry / proxy）的默认真实形状。
 *
 * 视图里的 `retryCfg` / `proxyCfg` 必须在缺省时现补对象，否则模板绑定会炸；
 * 但如果只在视图里补，**打开配置页就等于改了 cfg** —— 脏标记立刻亮起，
 * 「未保存改动」提示变成假警报。所以在加载配置时就补齐，并让它进入快照。
 */
export function ensureUiBlocks(c: any) {
  if (!c || typeof c !== "object") return;
  if (!c.retry || typeof c.retry !== "object" || Array.isArray(c.retry)) {
    c.retry = { enabled: false, max_attempts: 5, base_ms: 1000, max_ms: 30000 };
  }
  if (!c.proxy || typeof c.proxy !== "object" || Array.isArray(c.proxy)) {
    c.proxy = { enabled: false, url: "", no_proxy: [] };
  }
  if (!Array.isArray(c.proxy.no_proxy)) c.proxy.no_proxy = [];
}
