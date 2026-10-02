/**
 * 全局 UI 状态（ stores/config.ts 单一数据源方向的 UI 部分）。
 *
 * toast（含动作按钮/手动关闭，）与确认弹层（confirmBox）在此集中管理，
 * 供 PanelApp 与拆分后的各视图组件共享同一实例。
 */
import { ref } from "vue";

// ---------- Toast ----------
export const toast = ref("");
export const toastType = ref<"info" | "success" | "error">("info");
export const toastAction = ref<{ label: string; fn: () => void } | null>(null);

let toastTimer: ReturnType<typeof setTimeout> | null = null;

export function showToast(
  msg: string,
  type: "info" | "success" | "error" = "info",
  action?: { label: string; fn: () => void }
) {
  toast.value = msg;
  toastType.value = type;
  toastAction.value = action || null;
  if (toastTimer) clearTimeout(toastTimer);
  // 带动作（如「撤销」）的 toast 时长更长，给用户反应时间
  const ttl = action ? 5000 : type === "error" ? 4200 : 2200;
  toastTimer = setTimeout(() => {
    toast.value = "";
    toastAction.value = null;
  }, ttl);
}

export function onToastAction() {
  const act = toastAction.value;
  dismissToast();
  act?.fn();
}

export function dismissToast() {
  if (toastTimer) clearTimeout(toastTimer);
  toast.value = "";
  toastAction.value = null;
}

// ---------- 错误文案与错误提示 ----------
/**
 * invoke 包装带来的前缀噪声：`String(new Error(...))` 会多出一个 `Error: `，
 * 传输层失败还可能带 `invoke error: `。只削掉这一层包装，后面的原始信息（含 Tauri 的错误码）原样保留。
 */
const ERR_PREFIX = /^(?:Error:\s*|invoke\s*(?:error)?\s*:\s*)/i;

/** 错误对象 → 展示文案：统一走 String()，并去掉 invoke 包装带来的前缀噪声（若有）。 */
export function errText(e: unknown): string {
  if (e === null || e === undefined) return "未知错误";
  if (e instanceof Error) {
    // 走 message 而不是 String(e)：后者会带上 `Error: ` 前缀
    const msg = String(e.message || "").trim();
    return msg ? msg.replace(ERR_PREFIX, "") : e.name || "未知错误";
  }
  if (typeof e === "object") {
    // 结构化载荷（Tauri 直接抛对象时）：优先取 message / error 字段，避免显示成 [object Object]
    const raw =
      (e as { message?: unknown }).message ?? (e as { error?: unknown }).error;
    if (typeof raw === "string" && raw.trim()) return raw.trim().replace(ERR_PREFIX, "");
  }
  const s = String(e).trim();
  if (!s || s === "[object Object]") return "未知错误";
  return s.replace(ERR_PREFIX, "");
}

/** 统一的错误提示：`上下文：原因`（全角冒号、不带空格）。 */
export function toastError(context: string, e: unknown): void {
  const reason = errText(e);
  const ctx = String(context || "").trim();
  // 上下文为空串时只提示原因，不留一个孤零零的全角冒号
  showToast(ctx ? `${ctx}：${reason}` : reason, "error");
}

// ---------- 确认弹层 ----------
export const confirmBox = ref<{
  title: string;
  message: string;
  okText?: string;
  action: () => void;
} | null>(null);

export function askConfirm(
  title: string,
  message: string,
  action: () => void,
  okText = "确认"
) {
  confirmBox.value = { title, message, action, okText };
}

export function onConfirmOk() {
  const cb = confirmBox.value;
  confirmBox.value = null;
  cb?.action();
}
