/**
 * `stores/accountDefaults.ts` 纯函数用例（无测试框架依赖）：账号级转发默认值的
 * 表单取值 / 写回 / 保存前归一化，重点覆盖「无损往返」与「留空不落配置」。
 *
 * 跑法：`node src/stores/accountDefaults.test.ts`，或 `pnpm test:units`。
 */
import {
  accDefaultsText,
  accPricingMode,
  accPricingPlan,
  accThinkingMode,
  normalizeAccountDefaults,
  setAccPricingMode,
  setAccPricingPlan,
  setAccThinkingMode,
} from "./accountDefaults.ts";

let failed = 0;
function eq(got: unknown, want: unknown, msg: string) {
  const g = JSON.stringify(got);
  const w = JSON.stringify(want);
  if (g === w) return;
  failed++;
  console.error(`FAIL: ${msg}\n  got  ${g}\n  want ${w}`);
}

// ---------- 已声明值的往返 ----------
const declared = {
  id: "acc-2",
  name: "oc-go",
  quota_source: "opencode-go",
  max_tokens: "128000",
  context_1m: true,
  thinking_mode: "passthrough",
  pricing: { mode: "subscription", plan: "opencode-go", batch: true },
};
// 表单读到声明值
eq(accThinkingMode(declared), "passthrough", "表单读到 thinking_mode");
eq(accPricingMode(declared), "subscription", "表单读到 pricing.mode");
eq(accPricingPlan(declared), "opencode-go", "表单读到 pricing.plan");
eq(accDefaultsText(declared), "思考 passthrough · 计价 subscription · opencode-go · 上限 128k · 1M 上下文", "卡片文案列出已声明值");

// 模拟「保存 → 写盘 → 重新读回」：JSON 往返 + 归一化，三个字段一个都不能丢
const roundTrip = JSON.parse(JSON.stringify(declared));
normalizeAccountDefaults(roundTrip);
eq(roundTrip.max_tokens, 128000, "max_tokens 数字字符串归一为数字并保留");
eq(roundTrip.context_1m, true, "context_1m 保留");
eq(roundTrip.thinking_mode, "passthrough", "thinking_mode 保留");
// pricing 里没在表单出现的附加键（batch）不能被覆盖掉
eq(roundTrip.pricing, { mode: "subscription", plan: "opencode-go", batch: true }, "pricing 附加键无损保留");
eq(roundTrip.quota_source, "opencode-go", "quota_source 等其它账号字段不受影响");
// 二次归一化幂等（保存两次结果一致）
const again = JSON.parse(JSON.stringify(roundTrip));
normalizeAccountDefaults(again);
eq(again, roundTrip, "归一化幂等");

// ---------- 完整往返：config.json → 表单 → 保存归一化 → 重新加载 → 表单 ----------
function formSnapshot(acc: any) {
  const mt = acc?.max_tokens;
  return {
    thinking: accThinkingMode(acc),
    pricingMode: accPricingMode(acc),
    pricingPlan: accPricingPlan(acc),
    maxTokens: mt === undefined || mt === null || mt === "" ? "" : Number(mt),
    context1m: !!acc?.context_1m,
  };
}
for (const raw of [declared, { id: "acc-1", name: "n", max_tokens: "", context_1m: false, thinking_mode: "" }]) {
  const before = formSnapshot(raw);
  const saved = JSON.parse(JSON.stringify(raw));
  normalizeAccountDefaults(saved); // 保存链路（PanelApp.normalizeConfig）
  const reloaded = JSON.parse(JSON.stringify(saved)); // 写盘 → 读回（api.saveConfig → loadConfig）
  eq(formSnapshot(reloaded), before, "表单值在「保存 → 重新加载」后不丢: " + JSON.stringify(raw.max_tokens));
}

// ---------- 留空 / 未勾选不写进配置 ----------
const blank = {
  id: "acc-1",
  name: "dashScope",
  api_key: "",
  openai_url: "https://x/v1",
  max_tokens: "",
  context_1m: false,
  thinking_mode: "",
};
normalizeAccountDefaults(blank);
eq(blank, { id: "acc-1", name: "dashScope", api_key: "", openai_url: "https://x/v1" }, "留空 / 未勾选 → 字段全部删除");

// thinking_mode: auto 与缺省同义，不落配置（与 services[].thinking_mode 归一化一致）
const autoMode = { thinking_mode: "auto" };
normalizeAccountDefaults(autoMode);
eq(autoMode, {}, "thinking_mode=auto 归为未声明");

// 非法 max_tokens：与引擎 parse_account_defaults 同口径（<=0 / 非整数 → 未声明）
for (const bad of [0, -5, "abc", 5.5, "4096.5"]) {
  const o: any = { max_tokens: bad };
  normalizeAccountDefaults(o);
  eq(o, {}, `非法 max_tokens ${JSON.stringify(bad)} → 未声明`);
}
// 数字与数字字符串都接受
const fromNumber: any = { max_tokens: 4096 };
normalizeAccountDefaults(fromNumber);
eq(fromNumber, { max_tokens: 4096 }, "数字 max_tokens 保留");

// ---------- pricing 归一化与别名 ----------
eq(accPricingMode({ pricing: "none" }), "subscription", '字符串 "none" 是 subscription 兼容别名');
eq(accPricingMode({ pricing: { mode: "free" } }), "free", "对象 mode 直接读回");
eq(accPricingPlan({ pricing: "none" }), "", '字符串 "none" 没有 plan');
const alias: any = { pricing: "none" };
normalizeAccountDefaults(alias);
eq(alias, { pricing: "none" }, '字符串 pricing 原样保留（删了会变成按 quota_source 推断）');
const emptyStr: any = { pricing: "" };
normalizeAccountDefaults(emptyStr);
eq(emptyStr, { pricing: "" }, "空字符串 pricing 原样保留（引擎按显式 token 解析）");
const badType: any = { pricing: 42 };
normalizeAccountDefaults(badType);
eq(badType, {}, "数字 pricing 视为未声明");
const arrType: any = { pricing: ["subscription"] };
normalizeAccountDefaults(arrType);
eq(arrType, {}, "数组 pricing 视为未声明");
const emptyObj: any = { pricing: {} };
normalizeAccountDefaults(emptyObj);
eq(emptyObj, {}, "空 pricing 对象 → 删除字段");
const blankPlan: any = { pricing: { mode: "subscription", plan: "   " } };
normalizeAccountDefaults(blankPlan);
eq(blankPlan, { pricing: { mode: "subscription" } }, "空 plan 键清掉，mode 保留");

// ---------- 写回：表单改值 ----------
const edit: any = {};
setAccThinkingMode(edit, "effort");
eq(edit.thinking_mode, "effort", "选 effort 写回 thinking_mode");
setAccThinkingMode(edit, "");
eq(edit, {}, "改回「自动（未声明）」→ 删除字段");
setAccThinkingMode(edit, "");
eq(edit, {}, "已在未声明时再选未声明 → 不产生改动（不触发未保存标记）");

const price: any = { pricing: "none" };
setAccPricingPlan(price, "opencode-go");
eq(price.pricing, { mode: "subscription", plan: "opencode-go" }, '字符串别名落到对象时补回 mode（不退化成 token）');
setAccPricingPlan(price, "");
eq(price.pricing, { mode: "subscription" }, "清空 plan 保留 mode");
setAccPricingMode(price, "free");
eq(price.pricing, { mode: "free" }, "切换 mode 保留其它键（此处 plan 已空）");
setAccPricingMode(price, "");
eq(price, {}, "选「无（未声明）」→ 删除 pricing 字段");
setAccPricingPlan(price, "x");
eq(price, {}, "没有 mode 时写 plan 不落字段");

// 已声明账号的未改动值：三个 setter 都不应改动对象（避免误报未保存）
const untouched = JSON.parse(JSON.stringify(declared));
const snapshot = JSON.stringify(untouched);
setAccThinkingMode(untouched, "passthrough");
setAccPricingMode(untouched, "subscription");
setAccPricingPlan(untouched, "opencode-go");
eq(JSON.stringify(untouched), snapshot, "重复选择同一个值不产生改动");

// ---------- 卡片文案：未声明不显示 ----------
eq(accDefaultsText({}), "", "未声明 → 卡片不显示");
eq(accDefaultsText({ max_tokens: 1000000, context_1m: true }), "上限 1M · 1M 上下文", "上限 + 1M 上下文文案");
eq(accDefaultsText({ max_tokens: 4096 }), "上限 4k", "4096 → 4k");
eq(accDefaultsText({ pricing: { mode: "free" } }), "计价 free", "只有 mode 时不出 plan");

if (failed) {
  console.error(`accountDefaults: ${failed} 例失败`);
  throw new Error(`accountDefaults: ${failed} 例失败`);
}
console.log("accountDefaults: 全部用例通过");
