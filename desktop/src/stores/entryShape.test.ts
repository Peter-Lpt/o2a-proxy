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
  MIRROR_FIELDS,
  RESERVED_SERVICE_KEYS,
  applyMirrorToService,
  applyServiceToMirror,
  ensureEntryMirror,
  entryDisplayNameOf,
  entryMirrorFromService,
  entryServiceIdOf,
  findEntryService,
  isEntryService,
  isReservedServiceKey,
  listableServices,
  mirrorFromService,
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

// 前端选择键不是服务 id：状态行里聚合的 `id` 就是 `__entry__`，被回写进服务身份后
// 统计会按一个不存在的 service_id 查，聚合视图恒为 0 请求（回归用例）。
ok(isReservedServiceKey("__entry__") && isReservedServiceKey(" __all__ "), "选择键被认出来");
ok(!isReservedServiceKey("svc-entry") && !isReservedServiceKey(""), "真实 id 与空串不算选择键");
eq(RESERVED_SERVICE_KEYS.length, 2, "保留串只有聚合与全部两个");
eq(
  entryServiceIdOf([{ id: "__entry__", kind: "entry" }], {}),
  ENTRY_SERVICE_ID_FALLBACK,
  "服务行 id 被写成选择键时回退到固定 id"
);
eq(
  entryServiceIdOf([{ id: "__entry__", kind: "entry" }], { id: "svc-9f3a2b1c" }),
  "svc-9f3a2b1c",
  "服务行是选择键时继续用块里的 id"
);
eq(entryServiceIdOf([], { id: "__entry__" }), ENTRY_SERVICE_ID_FALLBACK, "块里的 id 是选择键也回退");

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
    comment: "聚合",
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
    comment: "",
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

// ---------------------------------------------------------------- 显示名口径（本批修复）
// 病：入口服务与顶层 entry 块并存且 comment 不一致时，统计页/标签栏走 entryDisplayNameOf
// （服务优先），而 PanelApp.entryAsService() 走"镜像优先" → 校验重名用旧名、界面显示新名，
// 可能"名字撞了却不提示"。现在两处同源：entryAsService() 的 comment 就是
// entryDisplayNameOf(...)，且载入同步会把 comment 一起写进镜像，两个来源不可能再分叉。
const renamed: any = {
  entry: { comment: "旧名", port: 19110 },
  services: [{ id: "svc-entry", kind: "entry", comment: "新名", listen_address: 19110 }],
};
// 修前：PanelApp.entryAsService() 走"镜像 comment 优先" → 取到"旧名"，
// 而统计页/标签栏走 entryDisplayNameOf（服务优先）→ 取到"新名"，同名空间撞了也不提示。
const staleMirrorName = renamed.entry.comment;
ok(staleMirrorName !== renamed.services[0].comment, "并存且不一致：两个来源本来就给出两个名字");
eq(
  entryDisplayNameOf(renamed.services, renamed.entry),
  "新名",
  "服务与镜像 comment 不一致时，显示名一律取入口服务（统计页/标签栏口径）"
);
// PanelApp.loadConfig 的同步链：ensureEntryMirror（已有镜像则不覆盖）→ applyServiceToMirror 原地同步
ensureEntryMirror(renamed);
applyServiceToMirror(renamed.services[0], renamed.entry);
eq(renamed.entry.comment, "新名", "载入同步把入口服务 comment 写进镜像（以前唯独漏了 comment）");
eq(
  entryDisplayNameOf(renamed.services, renamed.entry),
  "新名",
  "同步后 PanelApp.entryAsService() 的取名（= entryDisplayNameOf）与统计页同名"
);
eq(
  entryDisplayNameOf(renamed.services, renamed.entry),
  renamed.services[0].comment,
  "重名校验文案与界面显示取同一个名字（撞了就会提示）"
);

// ---------------------------------------------------------------- 双向同步（同一张映射表）
const full: any = {
  id: "svc-entry",
  kind: "entry",
  comment: "双向",
  enabled: true,
  autostart: true,
  listen_address: 19222,
  auth_token: "tk2",
  members: ["acc-1"],
  models: ["m1"],
  model: "m1",
  override_model: true,
  providers: { m1: "acc-1" },
};
const mirrored = mirrorFromService(full);
const round: any = { id: "svc-entry", kind: "entry" };
applyMirrorToService(mirrored, round);
eq(round.comment, "双向", "镜像 → 服务：comment 一起同步");
eq(round.autostart, true, "镜像 → 服务：listen 写回 autostart");
eq(round.listen_address, 19222, "镜像 → 服务：port 写回 listen_address");
eq(round.members, ["acc-1"], "镜像 → 服务：accounts 写回 members");
eq(round.providers, { m1: "acc-1" }, "镜像 → 服务：providers 同步");
eq(round.id, "svc-entry", "镜像 → 服务：id 不在映射表里，原样保留");
ok(round.providers !== mirrored.providers, "写回服务时浅拷贝，两侧不共享引用");
const back: any = {};
applyServiceToMirror(round, back);
for (const [m, s] of MIRROR_FIELDS) {
  eq(back[m], mirrored[m], `服务 ↔ 镜像双向一轮后 ${m}（服务侧 ${s}）一致`);
}

// 缺省：映射表里每个镜像字段都要有值（派生结果不缺字段，v-model 才稳定）
for (const [m] of MIRROR_FIELDS) {
  ok(mirrorFromService({ kind: "entry" })[m] !== undefined, `服务缺字段时 ${m} 也有缺省值`);
}
// 派生出的数组/对象与源不共享引用（改一侧不会串到另一侧）
const srcRefs: any = { kind: "entry", members: ["a"], providers: { x: "y" } };
const derived = mirrorFromService(srcRefs);
srcRefs.members.push("b");
srcRefs.providers.x = "z";
eq(derived.accounts, ["a"], "派生镜像与 members 不共享引用");
eq(derived.providers, { x: "y" }, "派生镜像与 providers 不共享引用");

// ---------------------------------------------------------------- 原地同步只写类型匹配的字段
const badTarget: any = { id: "svc-entry", kind: "entry", enabled: "true" };
applyMirrorToService({ enabled: true, listen: true, port: 19110, comment: "n" }, badTarget);
eq(badTarget.enabled, "true", "服务侧 enabled 是字符串时，不被镜像的布尔覆盖");
eq(badTarget.autostart, true, "目标未设置时按映射表写入");
eq(badTarget.listen_address, 19110, "目标未设置时端口写入");
eq(badTarget.comment, "n", "目标未设置时 comment 写入");
const badSource: any = { id: "svc-entry", kind: "entry" };
applyMirrorToService({ enabled: "yes", port: "abc", accounts: "nope", comment: "ok" }, badSource);
eq(badSource.enabled, undefined, "镜像 enabled 不是布尔时不写服务");
eq(badSource.listen_address, undefined, "镜像 port 不是正数时不写服务");
eq(badSource.members, undefined, "镜像 accounts 不是数组时不写服务");
eq(badSource.comment, "ok", "同一批里合法的字段照常写入");

if (failed > 0) {
  // 抛出即非 0 退出（用例在 vue-tsc 里也要过，不能用 process）
  throw new Error(`entryShape: ✗ ${failed} 项失败`);
}
console.log("\nentryShape: 全部用例通过");
