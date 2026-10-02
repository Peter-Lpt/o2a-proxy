/**
 * `stores/ui.ts` 里 errText / toastError 的文案拼装用例（无测试框架依赖）。
 *
 * 跑法：`node src/stores/ui.test.ts`（Node 22.6+ / 23+ 默认支持 TS 类型擦除），
 * 或 `pnpm test:units`（与其它 stores 用例一起跑）。失败即非 0 退出。
 *
 * 钉住的是「错误怎么变成给人看的一句话」：全角冒号、不带空格、不吞原始信息。
 * 这两支函数是所有错误提示的唯一出口，口径漂了整仓文案就会跟着漂。
 */
import { dismissToast, errText, toast, toastError, toastType } from "./ui.ts";

let failed = 0;
function ok(cond: boolean, msg: string) {
  if (cond) {
    console.log("  ✔ " + msg);
  } else {
    console.error("  ✗ " + msg);
    failed += 1;
  }
}
function eq(a: unknown, b: unknown, msg: string) {
  const same = JSON.stringify(a) === JSON.stringify(b);
  ok(same, same ? msg : `${msg}（期望 ${JSON.stringify(b)}，实际 ${JSON.stringify(a)}）`);
}

// ---------------------------------------------------------------- errText：取文案
eq(errText(new Error("端口 19110 被占用")), "端口 19110 被占用", "Error 实例取 message，不带 `Error: ` 前缀");
eq(errText(new Error("Error: 双层包装")), "双层包装", "message 里再带一层 `Error: ` 也削掉");
eq(errText(new TypeError("x is not a function")), "x is not a function", "子类 Error 同样取 message");
eq(errText(new Error()), "Error", "空 message 的 Error 退回 name，不退化成空串");

// Tauri 风格：命令 Err(String) 原样给到前端，错误码 / 路径必须一字不丢
eq(errText("读取失败：权限不足"), "读取失败：权限不足", "Tauri 字符串错误原样保留（含中文冒号）");
eq(errText("EADDRINUSE: address already in use 127.0.0.1:19110"), "EADDRINUSE: address already in use 127.0.0.1:19110", "错误码与地址原样保留");
eq(errText("  /tmp/config.json 覆盖失败，原文件保持不变: 磁盘满  "), "/tmp/config.json 覆盖失败，原文件保持不变: 磁盘满", "字符串只去首尾空白");
eq(errText("invoke error: 命令 save_config 失败"), "命令 save_config 失败", "削掉 invoke 传输层前缀");

// 结构化载荷（Tauri 抛对象时）与空值
eq(errText({ message: "结构化错误" }), "结构化错误", "对象载荷取 message 字段");
eq(errText({ error: "字段 error 里的原因" }), "字段 error 里的原因", "对象载荷回退 error 字段");
eq(errText({}), "未知错误", "取不到文案的对象给「未知错误」，不显示 [object Object]");
eq(errText(null), "未知错误", "null 给「未知错误」");
eq(errText(undefined), "未知错误", "undefined 给「未知错误」");
eq(errText(""), "未知错误", "空串给「未知错误」");
eq(errText("   "), "未知错误", "全空白串给「未知错误」");
eq(errText(0), "0", "数字错误码照常 String()");

// ---------------------------------------------------------------- toastError：拼提示
toastError("读取配置失败", new Error("权限不足"));
eq(toast.value, "读取配置失败：权限不足", "拼成 `上下文：原因`");
eq(toastType.value, "error", "错误提示固定走 error 类型");
ok(toast.value.includes("："), "分隔符是全角冒号");
ok(!toast.value.includes(": "), "分隔符不带半角冒号加空格");

toastError("保存失败", null);
eq(toast.value, "保存失败：未知错误", "原因缺失时也拼出可读文案");

toastError("", "boom");
eq(toast.value, "boom", "上下文为空串时只提示原因，不留孤零零的冒号");
toastError("   ", "boom");
eq(toast.value, "boom", "上下文只有空白同样按空串处理");

toastError("聚合启动失败", "EADDRINUSE: 端口被占用");
eq(toast.value, "聚合启动失败：EADDRINUSE: 端口被占用", "原因里的半角冒号原样保留（只约定上下文与原因之间的分隔符）");

// showToast 会挂一个 4.2s 的定时器，不主动关掉 Node 会一直等到它触发
dismissToast();
eq(toast.value, "", "dismissToast 清空提示（用例结束不留定时器）");

if (failed > 0) {
  // 抛出即非 0 退出（用例在 vue-tsc 里也要过，不能用 process）
  throw new Error(`ui: ✗ ${failed} 项失败`);
}
console.log("\nui: 全部用例通过");
