/**
 * `stores/entryShape.ts` 纯函数用例（无测试框架依赖）。
 *
 * 跑法：`node src/stores/entryShape.test.ts`（Node 22.6+ / 23+ 默认支持 TS 类型擦除），
 * 或 `pnpm test:units`（与其它 stores 用例一起跑）。失败即非 0 退出。
 *
 * 覆盖的是"聚合在面板里怎么被认出来、怎么编辑"这套规则 —— 它决定了聚合页与统计页
 * 是否正常，但只有 vue-tsc 兜着，所以这里逐条钉住。
 */
import {
  DEFAULT_ENTRY_NAME,
  DEFAULT_ENTRY_PORT,
  ENTRY_SERVICE_ID_FALLBACK,
  ensureEntryMirror,
  entryDisplayNameOf,
  entryMirrorFromService,
  entryServiceIdOf,
  findEntryService,
  isEntryService,
  listableServices,
} from "./entryShape.ts";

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

// ---------------------------------------------------------------- 识别
ok(isEntryService({ kind: "entry" }), "kind=entry 被认成入口服务");
ok(isEntryService({ kind: " entry " }), "kind 带空白也认");
ok(!isEntryService({ kind: "" }) && !isEntryService({}), "没有 kind 的普通服务不算入口");
eq(
  findEntryService([{ id: "a" }, { id: "svc-entry", kind: "entry" }, { id: "b" }])?.id,
  "svc-entry",
  "能从服务列表里找出入口服务"
);
eq(findEntryService([{ id: "a" }]), null, "没有入口服务时返回 null");

// ---------------------------------------------------------------- id / 显示名
eq(entryServiceIdOf([{ id: "custom-entry", kind: "entry" }], {}), "custom-entry", "显式入口服务的 id 优先");
eq(entryServiceIdOf([], { id: "block-id" }), "block-id", "没有显式服务时用块里的 id");
eq(entryServiceIdOf([], {}), ENTRY_SERVICE_ID_FALLBACK, "都没有时用固定回退 id");
eq(entryServiceIdOf([{ id: "svc-entry", kind: "entry" }], { id: "block-id" }), "svc-entry", "服务 id 压过块里的 id");

eq(entryDisplayNameOf([{ id: "e", kind: "entry", comment: "我的聚合" }], {}), "我的聚合", "显示名跟随入口服务");
eq(entryDisplayNameOf([], { comment: "块里的名字" }), "块里的名字", "没有显式服务时用镜像/块里的名字");
eq(entryDisplayNameOf([], {}), DEFAULT_ENTRY_NAME, "都没有时默认「聚合」");
eq(
  entryDisplayNameOf([{ id: "e", kind: "entry", comment: "  " }], { comment: "镜像名" }),
  "镜像名",
  "服务 comment 为空白时回退到镜像"
);

// ---------------------------------------------------------------- 镜像派生
const svc = {
  id: "svc-entry",
  kind: "entry",
  comment: "聚合",
  listen_address: 19110,
  autostart: false,
  enabled: true,
  auth_token: "tk",
  members: ["acc-1"],
  models: ["m1"],
  model: "m1",
  override_model: true,
  providers: { m1: "acc-1" },
};
eq(
  entryMirrorFromService(svc),
  {
    enabled: true,
    listen: false,
    port: 19110,
    auth_token: "tk",
    accounts: ["acc-1"],
    models: ["m1"],
    model: "m1",
    override_model: true,
    providers: { m1: "acc-1" },
  },
  "镜像字段与服务字段一一对应（listen↔autostart、port↔listen_address、accounts↔members）"
);
const bare = entryMirrorFromService({ id: "e", kind: "entry" });
eq(bare.enabled, false, "服务没写 enabled 时镜像按未启用");
eq(bare.listen, true, "服务没写 autostart 时镜像按自动监听");
eq(bare.port, DEFAULT_ENTRY_PORT, "服务没写端口时用默认端口");
eq(bare.accounts, [] as string[], "服务没写 members 时镜像是空数组");

// ---------------------------------------------------------------- ensureEntryMirror
// 1) 只有镜像（旧写法）：原地补默认值，保持同一个对象
const onlyBlock: any = { entry: { port: 19120 } };
const before = onlyBlock.entry;
ensureEntryMirror(onlyBlock);
ok(before === onlyBlock.entry, "已有镜像时原地补字段（引用不变，v-model 才不会写丢）");
eq(
  { ...onlyBlock.entry },
  {
    port: 19120,
    enabled: false,
    auth_token: "",
    listen: true,
    providers: {},
    accounts: [],
    models: [],
    model: "",
    override_model: false,
  },
  "旧写法：缺省字段被补齐"
);

// 2) 只有服务（规范形状）：从服务派生镜像
const onlySvc: any = { services: [svc] };
ensureEntryMirror(onlySvc);
eq(onlySvc.entry.port, 19110, "规范形状下镜像端口来自服务");
eq(onlySvc.entry.accounts, ["acc-1"], "规范形状下参与账号来自服务 members");
eq(onlySvc.entry.providers, { m1: "acc-1" }, "规范形状下重名指定来自服务");

// 3) 两种形状并存：镜像已存在就不覆盖（它是用户正在编辑的那份）
const both: any = { entry: { port: 19199, accounts: ["acc-2"] }, services: [svc] };
ensureEntryMirror(both);
eq(both.entry.port, 19199, "并存时保留已有镜像（不拿服务覆盖用户编辑中的值）");
eq(ensureEntryMirror({}).port, DEFAULT_ENTRY_PORT, "空配置也能拿到可用镜像");

// ---------------------------------------------------------------- 普通服务列表
const selected = { id: "svc-plain", comment: "普通服务" };
const entry = { id: "svc-entry", kind: "entry", comment: "聚合" };
eq(
  listableServices([entry, selected, { id: "x" }], null).map((s: any) => s.id),
  ["svc-plain"],
  "入口服务不进普通服务列表（由「聚合」标签代表）"
);
eq(
  listableServices([{ id: "no-comment" }], null).length,
  0,
  "没有 comment 的行不显示（沿用旧行为：服务先命名再上列表）"
);
eq(
  listableServices([entry, selected], entry).map((s: any) => s.id),
  ["svc-entry", "svc-plain"],
  "正在编辑入口服务时它保留在列表里（否则编辑中会消失）"
);

if (failed > 0) {
  // 抛出即非 0 退出（用例在 vue-tsc 里也要过，不能用 process）
  throw new Error(`entryShape: ✗ ${failed} 项失败`);
}
console.log("\nentryShape: 全部用例通过");
