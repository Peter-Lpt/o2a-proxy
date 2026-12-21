/**
 * `stores/quotaScope.ts` 纯函数用例（无测试框架依赖）。
 *
 * 跑法：`node src/stores/quotaScope.test.ts`（Node 22.6+ / 23+ 默认支持 TS 类型擦除），
 * 或 `pnpm test:units`（连同 accountDefaults 用例一起跑）。失败即非 0 退出。
 */
import {
  accountNeedsQuota,
  isNonTokenPricing,
  isQuotaSourceDeclared,
  quotaAccountIds,
  statsQuotaAccountIds,
} from "./quotaScope.ts";

let failed = 0;
function ok(cond: unknown, msg: string) {
  if (cond) return;
  failed++;
  console.error("FAIL: " + msg);
}
function eq(got: unknown, want: unknown, msg: string) {
  const g = JSON.stringify(got);
  const w = JSON.stringify(want);
  if (g === w) return;
  failed++;
  console.error(`FAIL: ${msg}\n  got  ${g}\n  want ${w}`);
}

// ---------- 单账号判定 ----------
ok(isQuotaSourceDeclared("opencode-go"), "quota_source=opencode-go 算已声明");
ok(isQuotaSourceDeclared(" codex "), "quota_source 去掉首尾空白后判定");
ok(!isQuotaSourceDeclared(""), "空 quota_source = 未声明");
ok(!isQuotaSourceDeclared(undefined), "缺失 quota_source = 未声明");
ok(!isQuotaSourceDeclared("auto"), "auto = 未声明");
ok(!isQuotaSourceDeclared("none"), "none = 未声明");

ok(isNonTokenPricing("none"), '服务 pricing:"none" = 不计费');
ok(isNonTokenPricing({ mode: "subscription" }), "pricing.mode=subscription = 不计费");
ok(isNonTokenPricing({ mode: "free", plan: "x" }), "pricing.mode=free = 不计费");
ok(!isNonTokenPricing({ mode: "token" }), "pricing.mode=token = 按量");
ok(!isNonTokenPricing(undefined), "未声明 pricing = 按量");

ok(accountNeedsQuota({ quota_source: "opencode-go" }, []), "账号声明 quota_source → 需要额度");
ok(accountNeedsQuota({ pricing: { mode: "subscription" } }, []), "账号声明订阅计价 → 需要额度");
ok(accountNeedsQuota({}, [{ pricing: { mode: "free" } }]), "名下免费服务 → 需要额度");
ok(!accountNeedsQuota({}, [{ pricing: { mode: "token" } }]), "纯按量服务 → 不需要额度");
ok(!accountNeedsQuota({ quota_source: "auto" }, []), "quota_source=auto 的纯按量账号 → 不需要额度");
ok(!accountNeedsQuota(undefined, []), "账号不存在且无声明 → 不需要额度");

// ---------- 枚举口径 ----------
const accounts = [
  { id: "acc-sub", name: "订阅账号" },
  { id: "acc-pay", name: "按量账号" },
  { id: "acc-direct", name: "账号直达", quota_source: "opencode-go" },
  { id: "acc-free", name: "免费账号", pricing: { mode: "free" } },
];
const services = [
  { account: "acc-sub", comment: "sub-svc", pricing: { mode: "subscription" } },
  { account: "acc-pay", comment: "pay-svc", pricing: { mode: "token" } },
  { account: "acc-sub", comment: "pay-on-same-account" },
];

// 不限运行范围的额度资格判定
eq(quotaAccountIds(accounts, services, null), ["acc-sub", "acc-direct", "acc-free"], "不限范围：取订阅/免费/账号直达，跳过纯按量");
// 纯按量账号：既不声明 quota_source / pricing，也没有不计费服务 → 一个请求都不发
// （聚合视图传进来的 services 已由 scopedServices 收窄到参与账号）
const payOnly = [{ account: "acc-pay", comment: "pay-svc", pricing: { mode: "token" } }];
eq(quotaAccountIds(accounts, payOnly, [accounts[1]]), [], "只勾选纯按量账号 → 不取额度");
// 聚合视图：只认参与聚合的账号
eq(quotaAccountIds(accounts, [], [accounts[2]]), ["acc-direct"], "聚合视图：只取参与账号里的账号直达");
eq(quotaAccountIds(accounts, [], []), [], "聚合视图无参与账号 → 不取额度");
// 参与账号下的不计费服务同样进入（勾选 acc-pay，但服务是订阅制）
const subOnPay = [{ account: "acc-pay", comment: "x", pricing: { mode: "subscription" } }];
eq(quotaAccountIds(accounts, subOnPay, [accounts[1]]), ["acc-pay"], "参与账号的订阅服务 → 取额度");
// 服务引用配置里没有的账号 id：兜底仍要取
eq(
  quotaAccountIds([], [{ account: "ghost", pricing: { mode: "subscription" } }], null),
  ["ghost"],
  "服务引用了配置外的账号 id → 兜底取额度"
);
// 账号名与 id 都在参与判定里（entry.accounts 允许写显示名）
eq(quotaAccountIds(accounts, [], [accounts[3]]), ["acc-free"], "参与账号按 id 命中");
// 服务的 account 字段写显示名（历史写法）：折算成 id 再取额度
eq(
  quotaAccountIds(
    [{ id: "acc-x", name: "aliyun" }],
    [{ account: "aliyun", comment: "s", pricing: { mode: "subscription" } }],
    null
  ),
  ["acc-x"],
  "服务按显示名引用账号 → 折算为账号 id"
);
// 保序去重：参与账号已含 acc-sub，服务枚举不再重复
eq(
  quotaAccountIds(accounts, [{ account: "acc-sub", pricing: { mode: "subscription" } }], [accounts[0], accounts[2]]),
  ["acc-sub", "acc-direct"],
  "参与账号 ∪ 服务账号保序去重"
);

// 统计页：仅聚合运行，oc-go 未参与，已停止的 oc 不能把它带回来。
const oc = { id: "oc-id", name: "oc-go", quota_source: "opencode-go" };
const pool = [accounts[1], oc, accounts[2]];
const independent = [{ id: "oc", account: "oc-go", pricing: "none" }];
eq(statsQuotaAccountIds(pool, independent, [accounts[1]], { oc: false }), [], "停止且未参与的 oc 不展示");
eq(statsQuotaAccountIds(pool, independent, [accounts[1]], { oc: true }), ["oc-id"], "独立服务启动后展示");
eq(statsQuotaAccountIds(pool, independent, [accounts[1]]), [], "仅聚合不混入独立账号");
eq(statsQuotaAccountIds(pool, independent, [oc], { oc: true }), ["oc-id"], "聚合与独立共用账号去重");
eq(statsQuotaAccountIds(pool, independent, pool, {}), ["oc-id", "acc-direct"], "聚合全选含无服务直达账号");
eq(statsQuotaAccountIds(pool, independent, [], {}), [], "没有运行中的入口不查额度");
eq(statsQuotaAccountIds(pool, [{ id: "oc", account: "oc-go" }], [], { oc: true }), ["oc-id"], "运行服务继承账号额度声明");
eq(statsQuotaAccountIds(accounts, services, [accounts[0]]), ["acc-sub"], "参与账号保留服务级订阅声明");

if (failed) {
  console.error(`quotaScope: ${failed} 例失败`);
  throw new Error(`quotaScope: ${failed} 例失败`);
}
console.log("quotaScope: 全部用例通过");
