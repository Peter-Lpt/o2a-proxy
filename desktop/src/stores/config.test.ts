/**
 * `stores/config.ts` 服务身份 id 用例（无测试框架依赖）。
 *
 * 跑法：`node src/stores/config.test.ts`（Node 22.6+ / 23+ 默认支持 TS 类型擦除），
 * 或 `pnpm test:units`（与其它 stores 用例一起跑）。失败即非 0 退出。
 *
 * 钉住的是"id 是稳定身份"这条规则：统计记录按 service_id 归属，读配置时若把已有
 * id 重造，按 id 取数的视图（聚合就是按 `svc-entry` 取数）会查不到自己的历史记录。
 */
import { ALL, ensureSvcIds, newSvcId } from "./config.ts";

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
const SVCI_D = /^svc-[0-9a-f]{8}$/;

// ---------------------------------------------------------------- 保留已有 id
const keep: any = {
  services: [
    { id: "svc-entry", kind: "entry", comment: "聚合" },
    { id: "svc-2418662b", comment: "oc-go" },
    { id: "svc-8a965168", comment: "ds" },
  ],
};
ensureSvcIds(keep);
eq(
  keep.services.map((s: any) => s.id),
  ["svc-entry", "svc-2418662b", "svc-8a965168"],
  "已有且唯一的 id 原样保留（聚合的 svc-entry 不能被重造）"
);
ensureSvcIds(keep);
eq(keep.services[0].id, "svc-entry", "重复调用幂等：id 不会第二次被换掉");

// ---------------------------------------------------------------- 补缺失 id
const missing: any = { services: [{ comment: "a" }, { comment: "b" }, {}] };
ensureSvcIds(missing);
ok(
  missing.services.every((s: any) => SVCI_D.test(s.id)),
  "缺 id 的服务补成 svc-<8 位十六进制>"
);
ok(
  Array.from(new Set(missing.services.map((s: any) => s.id))).length === 3,
  "补出来的 id 互不相同"
);

// ---------------------------------------------------------------- 重复 id 去重
const dup: any = { services: [{ id: "svc-dup" }, { id: "svc-dup" }, { id: "svc-keep" }] };
ensureSvcIds(dup);
eq(dup.services[0].id, "svc-dup", "重复 id 的第一条保留");
ok(
  dup.services[1].id !== "svc-dup" && SVCI_D.test(dup.services[1].id),
  "重复 id 的后续条目重造一个新 id"
);
eq(dup.services[2].id, "svc-keep", "其它唯一 id 不受重复项影响");

// ---------------------------------------------------------------- 边界
ensureSvcIds({});
ensureSvcIds({ services: [] });
ok(true, "空配置 / 空服务列表不抛错");
eq(ALL, "__all__", "「全部」作用域常量不变");
ok(SVCI_D.test(newSvcId()), "newSvcId 形状稳定");

if (failed > 0) {
  // 抛出即非 0 退出（用例在 vue-tsc 里也要过，不能用 process）
  throw new Error(`config: ✗ ${failed} 项失败`);
}
console.log("\nconfig: 全部用例通过");
