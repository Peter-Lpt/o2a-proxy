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

/**
 * 前端选择键（**不是**服务 id）：聚合标签用 `__entry__`，「全部」作用域用 `__all__`。
 * 桌面端状态行里聚合那条伪服务的 `id` 就是 `__entry__`（真实服务 id 另在 `serviceId`），
 * 任何把状态行 id 回写进服务身份的地方都必须先挡掉这两个串。
 */
export const RESERVED_SERVICE_KEYS = ["__entry__", "__all__"];

/** 这个串是不是前端选择键（不能当服务 id 用）。 */
export function isReservedServiceKey(id: unknown): boolean {
  return RESERVED_SERVICE_KEYS.includes(String(id ?? "").trim());
}

/** 这条服务是不是"聚合"（显式声明的入口服务）。 */
export function isEntryService(s: any): boolean {
  return String(s?.kind || "").trim() === "entry";
}

/** `services[]` 里显式声明的入口服务；没有则聚合只存在于顶层 `entry` 块。 */
export function findEntryService(services: any[] | null | undefined): any | null {
  return (services || []).find(isEntryService) || null;
}

/** 入口服务的稳定 id：显式服务 id 优先，其次镜像/块里的 id，最后固定回退值。
 *  前端选择键（`__entry__`/`__all__`）不是 id：状态行回写、旧版本误写都可能把它带进来，
 *  这里一律当作"没有 id"往下回退，否则统计取数会按一个不存在的 service_id 查空。 */
export function entryServiceIdOf(
  services: any[] | null | undefined,
  entry?: any
): string {
  const explicit = String(findEntryService(services)?.id || "").trim();
  if (explicit && !isReservedServiceKey(explicit)) return explicit;
  const block = String(entry?.id || "").trim();
  if (block && !isReservedServiceKey(block)) return block;
  return ENTRY_SERVICE_ID_FALLBACK;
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

// ---------- 镜像 ↔ 服务的字段映射（唯一出处） ----------
// 以前"服务 → 镜像"有两份等价实现（entryMirrorFromService 派生、PanelApp.syncEntryFromExplicitService
// 原地同步），"镜像 → 服务"还有一份（PanelApp.syncExplicitEntryService）：改字段要改三处、极易漏。
// 现在三个方向都只读这张表，字段名与类型判据不可能再分叉（尤其是显示名 comment）。

/** 字段类型：决定同步时"源值算不算有效"与"目标现有值能不能被覆盖"。 */
export type MirrorFieldKind = "boolean" | "number" | "string" | "array" | "object";

/** 镜像字段 ↔ 服务字段；`kind` 决定同步时是否要求类型匹配。 */
export const MIRROR_FIELDS: Array<
  [mirror: string, service: string, kind: MirrorFieldKind]
> = [
  ["enabled", "enabled", "boolean"],
  // 服务形状里"随应用自动监听"叫 autostart；配置页沿用 listen 的说法
  ["listen", "autostart", "boolean"],
  ["port", "listen_address", "number"],
  ["auth_token", "auth_token", "string"],
  ["accounts", "members", "array"],
  ["models", "models", "array"],
  ["model", "model", "string"],
  ["override_model", "override_model", "boolean"],
  ["providers", "providers", "object"],
  // 显示名：必须双向同步，否则统计页/标签栏（entryDisplayNameOf）与校验文案（entryAsService）
  // 会对同一个聚合给出两个名字，重名检查可能"撞了却不提示"。
  ["comment", "comment", "string"],
];

/** `mirrorFromService` 派生时，服务侧缺失或类型不符时用的缺省值（缺省语义只在这里）。 */
const MIRROR_DEFAULTS: Record<string, any> = {
  enabled: false,
  listen: true, // 缺省 = 启用即自动监听
  port: DEFAULT_ENTRY_PORT,
  auth_token: "",
  accounts: [],
  models: [],
  model: "",
  override_model: false,
  providers: {},
  comment: "",
};

/** 源字段的值按该 kind 算不算有效（number 沿用面板口径：> 0 才算填过）。 */
function sourceFitsKind(v: any, kind: MirrorFieldKind): boolean {
  if (kind === "boolean") return typeof v === "boolean";
  if (kind === "number") return Number(v) > 0;
  if (kind === "string") return typeof v === "string";
  if (kind === "array") return Array.isArray(v);
  return !!v && typeof v === "object";
}

/** 目标字段现有值的类型是否与 kind 相容；未设置（undefined / null）视为可写。 */
function targetFitsKind(v: any, kind: MirrorFieldKind): boolean {
  if (v === undefined || v === null) return true;
  if (kind === "boolean") return typeof v === "boolean";
  if (kind === "number") return typeof v === "number" && Number.isFinite(v);
  if (kind === "string") return typeof v === "string";
  if (kind === "array") return Array.isArray(v);
  return !!v && typeof v === "object";
}

/** 按 kind 落值：数组/对象浅拷贝（避免两侧共享引用），number 归一化，其余原样。 */
function cloneForKind(v: any, kind: MirrorFieldKind): any {
  if (kind === "array") return v.slice();
  if (kind === "object") return { ...v };
  if (kind === "number") return Number(v);
  return v;
}

/**
 * 原地同步一份映射表里的字段：`from` 的有效字段写入 `to`，**只覆盖类型匹配的位置**。
 * 已有值类型不符（例如服务侧 `enabled` 是字符串 `"true"`）时跳过，不拿另一种类型硬覆盖。
 */
function syncByMirrorTable(from: any, to: any, fromIsMirror: boolean): any {
  if (!from || typeof from !== "object" || !to || typeof to !== "object") return to;
  for (const [mKey, sKey, kind] of MIRROR_FIELDS) {
    const srcKey = fromIsMirror ? mKey : sKey;
    const dstKey = fromIsMirror ? sKey : mKey;
    const v = from[srcKey];
    if (!sourceFitsKind(v, kind)) continue;
    if (!targetFitsKind(to[dstKey], kind)) continue;
    to[dstKey] = cloneForKind(v, kind);
  }
  return to;
}

/** 服务 → 镜像（原地，只写类型匹配的字段；不覆盖用户正在编辑的不同类型值）。 */
export function applyServiceToMirror(svc: any, mirror: any): any {
  return syncByMirrorTable(svc, mirror, false);
}

/** 镜像 → 服务（原地，只写类型匹配的字段；id 等未在表里的字段一律不动）。 */
export function applyMirrorToService(mirror: any, svc: any): any {
  return syncByMirrorTable(mirror, svc, true);
}

/** 从入口服务派生配置页镜像：字段与 `entry` 块一一对应，缺省值见 MIRROR_DEFAULTS。 */
export function mirrorFromService(svc: any): any {
  const out: any = {};
  for (const [mKey, sKey, kind] of MIRROR_FIELDS) {
    const v = svc?.[sKey];
    out[mKey] = sourceFitsKind(v, kind)
      ? cloneForKind(v, kind)
      : cloneForKind(MIRROR_DEFAULTS[mKey], kind);
  }
  return out;
}

/** 旧名（兼容既有调用点）：与 `mirrorFromService` 同一实现，即"派生用缺省值"那套语义。 */
export function entryMirrorFromService(svc: any): any {
  return mirrorFromService(svc);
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
  if (typeof e.comment !== "string") e.comment = ""; // 显示名：空 = 回退 DEFAULT_ENTRY_NAME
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
