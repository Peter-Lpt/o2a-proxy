/**
 * 聚合（统一入口）与服务形状的**纯逻辑**：不依赖 Vue / Tauri，便于直接用 Node 单测。
 *
 * 磁盘上的规范形状是 `services[]` 里 `kind: "entry"` 的一条服务；配置页编辑的是
 * 一份 `entry` 镜像 —— 读入时从入口服务派生、保存时由 Rust 侧折回服务并删除块。
 * 列表过滤、显示名、取数用的 id 都集中在这里，保证面板各处口径一致。
 */

/** 入口服务的固定 id（没有显式声明入口服务时，引擎加载期编译出的就是这个）。 */
export const ENTRY_SERVICE_ID_FALLBACK = "svc-entry";
/** 聚合的默认显示名。 */
export const DEFAULT_ENTRY_NAME = "聚合";
/** 入口默认监听端口。 */
export const DEFAULT_ENTRY_PORT = 11010;

/** 这条服务是不是"聚合"（显式声明的入口服务）。 */
export function isEntryService(s: any): boolean {
  return String(s?.kind || "").trim() === "entry";
}

/** `services[]` 里显式声明的入口服务；没有则聚合只存在于顶层 `entry` 块。 */
export function findEntryService(services: any[] | null | undefined): any | null {
  return (services || []).find(isEntryService) || null;
}

/** 入口服务的稳定 id：显式服务 id 优先，其次镜像/块里的 id，最后固定回退值。 */
export function entryServiceIdOf(
  services: any[] | null | undefined,
  entry?: any
): string {
  const explicit = String(findEntryService(services)?.id || "").trim();
  if (explicit) return explicit;
  return String(entry?.id || "").trim() || ENTRY_SERVICE_ID_FALLBACK;
}

/** 聚合的显示名：入口服务 comment 优先，其次镜像，最后默认「聚合」。 */
export function entryDisplayNameOf(
  services: any[] | null | undefined,
  entry?: any
): string {
  return (
    String(findEntryService(services)?.comment || "").trim() ||
    String(entry?.comment || "").trim() ||
    DEFAULT_ENTRY_NAME
  );
}

/** 从入口服务派生配置页镜像：字段与 `entry` 块一一对应（缺省值在 ensureEntryMirror 里补）。 */
export function entryMirrorFromService(svc: any): any {
  return {
    enabled: typeof svc?.enabled === "boolean" ? svc.enabled : false,
    // 服务形状里"随应用自动监听"叫 autostart；配置页沿用 listen 的说法
    listen: typeof svc?.autostart === "boolean" ? svc.autostart : true,
    port: Number(svc?.listen_address) > 0 ? Number(svc.listen_address) : DEFAULT_ENTRY_PORT,
    auth_token: typeof svc?.auth_token === "string" ? svc.auth_token : "",
    accounts: Array.isArray(svc?.members) ? svc.members.slice() : [],
    models: Array.isArray(svc?.models) ? svc.models.slice() : [],
    model: typeof svc?.model === "string" ? svc.model : "",
    override_model: typeof svc?.override_model === "boolean" ? svc.override_model : false,
    providers:
      svc?.providers && typeof svc.providers === "object" ? { ...svc.providers } : {},
  };
}

/**
 * 确保配置对象里有一份**可编辑**的 `entry` 镜像：缺失时从入口服务派生，随后补默认值。
 *
 * 注意必须保持"同一个对象"（存在时原地补字段，不替换）：表单 `v-model` 绑的就是它。
 * 返回镜像本身。
 */
export function ensureEntryMirror(c: any): any {
  if (!c || typeof c !== "object") return {};
  const needsMirror = !c.entry || typeof c.entry !== "object";
  if (needsMirror) {
    const explicit = findEntryService(c.services);
    if (explicit) c.entry = entryMirrorFromService(explicit);
  }
  if (!c.entry || typeof c.entry !== "object") c.entry = {};
  const e = c.entry;
  if (typeof e.enabled !== "boolean") e.enabled = false;
  if (!Number.isFinite(e.port) || Number(e.port) <= 0) e.port = DEFAULT_ENTRY_PORT;
  if (typeof e.auth_token !== "string") e.auth_token = "";
  if (typeof e.listen !== "boolean") e.listen = true; // 缺省 = 启用即自动监听
  if (!e.providers || typeof e.providers !== "object") e.providers = {};
  if (!Array.isArray(e.accounts)) e.accounts = []; // 参与账号（id）；空 = 全部
  if (!Array.isArray(e.models)) e.models = []; // 模型白名单（对外名）；空 = 不限制
  if (typeof e.model !== "string") e.model = "";
  if (typeof e.override_model !== "boolean") e.override_model = false;
  return e;
}

/**
 * 普通服务列表：显式声明的入口服务由顶部「聚合」标签代表，不在列表里再出现一次；
 * 正在编辑它的那一条保留（否则编辑过程中服务会从列表里消失）。没有 comment 的行照旧隐藏。
 */
export function listableServices(
  services: any[] | null | undefined,
  selected?: any
): any[] {
  return (services || []).filter(
    (s: any) => (!isEntryService(s) || s === selected) && (s?.comment || s === selected)
  );
}
