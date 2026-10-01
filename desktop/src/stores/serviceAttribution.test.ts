/**
 * `stores/serviceAttribution.ts` 纯函数用例（无测试框架依赖）。
 *
 * 跑法：`node src/stores/serviceAttribution.test.ts`，或 `pnpm test:units`。失败即非 0 退出。
 *
 * 这套归因决定统计页「按服务」那一列怎么显示：当前服务显示端口、账号直达显示「账号直达」、
 * 已从配置移除的历史服务必须显示「历史（已不在配置中）」—— 最后这条以前被并入「账号直达」，
 * 会引导用户去找一个并不存在的入口转发。
 */
import {
  attributeService,
  isAccountName,
  isKnownService,
  servicePort,
  type AttributionInput,
} from "./serviceAttribution.ts";

let failed = 0;
function eq(a: unknown, b: unknown, msg: string) {
  const same = JSON.stringify(a) === JSON.stringify(b);
  if (same) {
    console.log("  ✔ " + msg);
  } else {
    console.error(`  ✗ ${msg}（期望 ${JSON.stringify(b)}，实际 ${JSON.stringify(a)}）`);
    failed += 1;
  }
}

const input: AttributionInput = {
  services: [
    { comment: "正常服务", listen_address: 19110 },
    { comment: "聚合的旧名字", listen_address: 19111 },
  ],
  runtime: [
    { name: "聚合", port: 19120, isEntry: true },
    { name: "运行态服务", port: 19121 },
  ],
  accounts: [
    { id: "acc-1", name: "账号A" },
    { id: "acc-2" }, // 没有显示名：按 id 兜底
  ],
  entryName: "聚合",
  entryPort: 19120,
};

// ---------------------------------------------------------------- 三态归因
eq(attributeService("正常服务", input).kind, "service", "配置里的服务 → service");
eq(servicePort("正常服务", input), 19110, "服务端口取配置里的 listen_address");
eq(attributeService("聚合", input).kind, "service", "聚合入口本身也算已知服务");
eq(servicePort("聚合", input), 19120, "聚合端口取运行中上报的真实端口");
eq(attributeService("运行态服务", input).kind, "service", "只在运行态出现的服务也算已知");
eq(servicePort("运行态服务", input), 19121, "运行态兜底端口");

eq(attributeService("账号A", input).kind, "account", "账号显示名 → 账号直达");
eq(attributeService("acc-2", input).kind, "account", "账号 id（没有显示名）也认");
eq(attributeService("账号A", input).port, null, "账号直达没有端口");

eq(attributeService("早就删掉的服务", input).kind, "history", "两者都不是 → 历史");
eq(
  attributeService("早就删掉的服务", input).tip.includes("已从配置中移除"),
  true,
  "历史态的提示要说明原因"
);
eq(attributeService("", input).kind, "history", "空名字归到历史态（不 panic）");

// ---------------------------------------------------------------- 判定顺序与边界
eq(
  attributeService("聚合的旧名字", input).kind,
  "service",
  "服务名与账号名无关时按服务判定"
);
const clash: AttributionInput = {
  services: [{ comment: "同名", listen_address: 19130 }],
  accounts: [{ id: "acc-9", name: "同名" }],
  entryName: "聚合",
  entryPort: 19120,
};
eq(attributeService("同名", clash).kind, "service", "服务名与账号名撞车时服务优先（顺序即契约）");
eq(attributeService("同名", clash).port, 19130, "撞车时显示的是服务端口");

eq(isKnownService("聚合", input), true, "isKnownService 认聚合入口");
eq(isKnownService("运行态服务", { runtime: input.runtime }), true, "只给运行态也认");
eq(isKnownService("聚合", { runtime: input.runtime }), false, "运行态里的聚合行（isEntry）不能当普通服务认");
eq(isAccountName("acc-1", input), true, "isAccountName 认 id");
eq(isAccountName("账号A", input), true, "isAccountName 认显示名");
eq(isAccountName("acc-1", { accounts: [] }), false, "没有账号时不认");
eq(servicePort("不存在", input), "?", "查不到端口时回退 '?'");

if (failed > 0) {
  throw new Error(`serviceAttribution: ✗ ${failed} 项失败`);
}
console.log("\nserviceAttribution: 全部用例通过");
