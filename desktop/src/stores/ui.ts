/**
 * 全局 UI 状态（stores/config.ts 单一数据源方向的 UI 部分）。
 *
 * toast（含动作按钮/手动关闭）与确认弹层（confirmBox）在此集中管理，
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
 * 传输层包装带来的前缀噪声：`String(new Error(...))` 会多出一个 `Error: `，
 * 传输层失败还可能带 `invoke error: `。只削掉这一层包装，后面的原始信息
 * （含错误码）原样保留。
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
/**
 * 确认弹层支持 1..3 个选项：危险/不可逆动作走三选一（保留 / 丢弃 / 取消），
 * 每个选项自带自己的回调 —— 这样「丢弃」能真的回滚，而不是只重置脏基线。
 */
export type ConfirmChoiceKind = "default" | "primary" | "danger";

export type ConfirmChoice = {
  label: string;
  kind?: ConfirmChoiceKind;
  /** 按下该选项时执行；弹层先关闭再调用，回调里可以再次弹层。 */
  fn: () => void;
};

export const confirmBox = ref<{
  title: string;
  message: string;
  choices: ConfirmChoice[];
  /** 初始聚焦的选项下标（默认聚焦「取消」这类安全项）。 */
  focusIndex: number;
} | null>(null);

/** 兼容二分确认的旧签名：取消 / 确认。 */
export function askConfirm(
  title: string,
  message: string,
  action: () => void,
  okText = "确认",
  okKind: ConfirmChoiceKind = "danger"
) {
  askChoose(title, message, [
    { label: "取消", kind: "default", fn: () => {} },
    { label: okText, kind: okKind, fn: action },
  ]);
}

/** 多选一确认框（2~3 个选项）。第一个选项默认拿到焦点（安全默认）。 */
export function askChoose(title: string, message: string, choices: ConfirmChoice[], focusIndex = 0) {
  confirmBox.value = {
    title,
    message,
    choices: choices.length ? choices : [{ label: "关闭", fn: () => {} }],
    focusIndex: Math.min(Math.max(0, focusIndex), Math.max(0, choices.length - 1)),
  };
}

/** 未保存改动专用：保留（先保存）/ 丢弃（真回滚）/ 取消。 */
export function askUnsaved(
  onKeep: () => void,
  onDiscard: () => void,
  message = "当前修改尚未保存。保留会先写入 config.json；丢弃会还原到上次保存的内容。"
) {
  askChoose("有未保存的改动", message, [
    { label: "取消", kind: "default", fn: () => {} },
    { label: "丢弃改动", kind: "danger", fn: onDiscard },
    { label: "保留并继续", kind: "primary", fn: onKeep },
  ]);
}

/** 执行第 i 个选项（弹层已关闭后再跑回调，避免回调里再弹层被覆盖）。 */
export function onConfirmChoice(i: number) {
  const cb = confirmBox.value;
  confirmBox.value = null;
  cb?.choices[i]?.fn?.();
}

/** 兼容旧调用：确认最后一项。 */
export function onConfirmOk() {
  const cb = confirmBox.value;
  confirmBox.value = null;
  cb?.choices[cb.choices.length - 1]?.fn?.();
}
