/**
 * 传输层收口 —— 前端所有命令调用与事件订阅都从这里走。
 *
 * 当前唯一外壳是 Tauri 2 + 系统 WebView（Windows=WebView2，macOS=WKWebView，
 * Linux=WebKitGTK），走 `@tauri-apps/api` 的 invoke / listen / emit。
 *
 * 这层存在的意义不是抽象多外壳，而是让上层组件与 stores 只依赖 `call` /
 * `listen` / `emit` 三个入口：命令名与事件名一旦要改（比如统一加前缀），
 * 只需要动这一个文件。历史上这里还有一套自研 wry 外壳的 HTTP 桥接
 * （`window.__O2A_WRY__` + `/invoke` + `o2a://event`），那版 Rust 实现
 * （原 `crates/o2a-desktop-wry`）已废弃删除，前端分支已随之移除。
 */
import { invoke } from "@tauri-apps/api/core";
import { emit as tauriEmit, listen as tauriListen } from "@tauri-apps/api/event";

/** 命令调用：与 Tauri `invoke` 同形（command 名 + 可选参数字典）。 */
export async function call<T = any>(
  command: string,
  args?: Record<string, unknown>
): Promise<T> {
  return invoke<T>(command, args);
}

/** 事件订阅：返回取消函数。 */
export async function listen<T = any>(
  event: string,
  handler: (event: { event: string; payload: T }) => void
): Promise<() => void> {
  return tauriListen<T>(event, handler);
}

/** 前端 → 全部窗口的广播事件（主题切换等）。 */
export async function emit(event: string, payload?: unknown): Promise<void> {
  return tauriEmit(event, payload);
}
