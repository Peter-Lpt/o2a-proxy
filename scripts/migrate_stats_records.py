#!/usr/bin/env python3
"""把历史统计记录迁移到「服务 + 账号」两维模型。

背景
----
经聚合（统一入口）转发的请求，此前记成**成员服务**（`service`/`service_id` = 成员），
再用 `via` / `entry` / `entry_id` / `member_kind` / `requested_model` 旁挂来源维度。
现在入口是一条真实服务，入口流量直接记成**入口服务自己**，记录只表达两件事：
客户端连的是哪个服务、真正转发用了哪个账号。因此历史数据需要一次性批处理：

1. 记录：`via=entry`（或带 `entry_id` / `entry` 字段）的行改写为
   `service` / `service_id` = 入口服务的显示名 / id，并删掉那些旁挂字段；
2. 汇总：`<stats>/summary/<成员 id>/` 并到 `<stats>/summary/<入口 id>/`。
   汇总属派生数据，且目录里分不出入口与直连流量 —— 只有当该成员在 JSONL 里**全是入口流量**
   时才合并，混合流量会告警跳过（可以让后续写入重建，或自行删除旧目录）。

默认是 dry-run，只打印将要做的改动；加 `--apply` 才落盘（落盘前逐文件备份为 `.bak-migrate`）。

落盘要在**没有引擎写入**的时候做：迁移对 JSONL 是原地重写，边写边改会丢掉并发追加的行。
面板退出后引擎会跟着退出，此时跑最稳；最近 60 秒内有文件被写过会直接拒绝落盘，
确认无写入（例如刚跑完 dry-run）可用 `--force` 跳过这道闸。

用法
----
    # 先预览（可随时跑，不改文件）
    python3 scripts/migrate_stats_records.py --stats-dir data/cache_stats --config config.json
    # 退出面板后落盘
    python3 scripts/migrate_stats_records.py --stats-dir data/cache_stats --config config.json --apply
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import time
from pathlib import Path

# 落盘前视作"仍在写入"的窗口（秒）：迁移是原地重写，边写边改会丢并发追加的行
WRITE_GUARD_SECONDS = 60

# 旁挂的来源维度字段（新模型不再产生，读到即视为历史记录）
LEGACY_KEYS = ("via", "entry", "entry_id", "member_kind", "requested_model")


def no_cost_services(config_path: Path) -> dict[str, bool]:
    """服务 → 是否"不计价"（`pricing.mode != token`，与读取端判定同口径）。

    历史记录没有 `no_cost` 快照时，读取端只能靠当前配置的服务名回退判断；
    迁移会把 `service` 改成入口，回退就失效了 —— 所以要把这个快照补进记录里，
    否则订阅制流量会被按量重算（实测会把 0 元显示成上百元）。
    """
    try:
        cfg = json.loads(config_path.read_text(encoding="utf-8"))
    except Exception:
        return {}
    out: dict[str, bool] = {}
    for svc in cfg.get("services") or []:
        mode = str(((svc.get("pricing") or {}).get("mode")) or "token").lower()
        flag = mode != "token"
        for key in (svc.get("id"), svc.get("comment"), svc.get("name")):
            key = str(key or "").strip()
            if key:
                out[key] = flag
    return out


def all_services_are_no_cost(config_path: Path) -> bool:
    """所有服务都是不计价的（订阅制等）：迁移后入口记录缺少 no_cost 快照时据此补齐。

    只在"全部服务都不计价"时才敢这么补 —— 混合计价时无法从入口记录反推成员身份，
    宁可不动（由读取端按当前配置回退）。
    """
    flags = list(no_cost_services(config_path).values())
    return bool(flags) and all(flags)


def entry_identity(config_path: Path) -> tuple[str, str]:
    """入口服务的 (id, 显示名)：services[] 里显式的 kind=entry 优先，否则由顶层 entry 块派生。"""
    try:
        cfg = json.loads(config_path.read_text(encoding="utf-8"))
    except Exception as e:  # 配置读不出来时用默认身份，避免脚本变成阻塞点
        print(f"  ! 读取 {config_path} 失败（{e}），改用默认入口身份 svc-entry/聚合", file=sys.stderr)
        return "svc-entry", "聚合"
    for svc in cfg.get("services") or []:
        if str(svc.get("kind") or "").strip() == "entry":
            sid = str(svc.get("id") or "").strip() or "svc-entry"
            name = str(svc.get("comment") or svc.get("name") or "").strip() or "聚合"
            return sid, name
    block = cfg.get("entry") or {}
    name = str(block.get("comment") or "").strip() or "聚合"
    return "svc-entry", name


def is_entry_record(rec: dict) -> bool:
    """历史记录是否属于入口流量（旧模型用旁挂字段表达）。"""
    return any(k in rec for k in LEGACY_KEYS)


def dumps(rec: dict) -> str:
    """与引擎写侧一致的紧凑单行 JSON（键排序、保留中文）。"""
    return json.dumps(rec, ensure_ascii=False, sort_keys=True, separators=(", ", ": "))


def backup(path: Path) -> Path:
    """备份一次即可，不覆盖既有备份。"""
    bak = path.with_name(path.name + ".bak-migrate")
    if not bak.exists():
        shutil.copy2(path, bak)
    return bak


def migrate_jsonl(
    path: Path,
    entry_id: str,
    entry_name: str,
    no_cost_by_service: dict[str, bool],
    entry_no_cost: bool,
    apply: bool,
) -> tuple[int, int, int, dict[str, list[int]]]:
    """改写一个按天的 JSONL。

    返回 (入口记录数, 直连记录数, 补了 no_cost 快照的条数, 每个服务 id 的 [入口数, 直连数])。
    "入口记录"包含两种：还带旁挂字段的（本次改写身份）与已经改过身份但缺 `no_cost` 快照的。
    """
    entry_n = direct_n = backfilled = 0
    per_service: dict[str, list[int]] = {}
    out_lines: list[str] = []
    changed = False
    with path.open(encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                rec = json.loads(line)
            except json.JSONDecodeError:
                out_lines.append(line)  # 坏行原样保留，不静默丢数据
                continue
            sid = str(rec.get("service_id") or rec.get("service") or "")
            legacy = is_entry_record(rec)
            is_entry = legacy or sid == entry_id or str(rec.get("service") or "") == entry_name
            bucket = per_service.setdefault(sid, [0, 0])

            # 补 `no_cost` 快照：历史记录没有这个字段时，读取端只能按当前配置的服务名回退；
            # 一旦身份改成入口，订阅制流量就会被按量重算（实测把 0 元显示成上百元）。
            # 判定顺序：① 旧身份能查到服务 → 用该服务的计价模式；
            #           ② 查不到但确认是入口记录且所有服务都不计价 → true；
            #           ③ 只要记录里有非零费用，就说明写入当时确实在计价 ——
            #              不能拿今天的订阅配置把历史费用抹成 0（这是快照字段的意义）。
            if "no_cost" not in rec:
                flag: bool | None = None
                for key in (sid, str(rec.get("service") or "")):
                    if key in no_cost_by_service:
                        flag = no_cost_by_service[key]
                        break
                if flag is None and is_entry and entry_no_cost:
                    flag = True
                if flag is True and (rec.get("cost") or 0) > 0:
                    flag = False
                if flag is not None:
                    rec["no_cost"] = flag
                    backfilled += 1
                    changed = True
            # 修正自相矛盾的快照：标了不计价却有非零费用（早期批处理按"当前配置"补过
            # true，把写入当时确实在计价的记录也抹平了）。以记录里的费用为准。
            elif rec.get("no_cost") is True and (rec.get("cost") or 0) > 0:
                rec["no_cost"] = False
                backfilled += 1
                changed = True

            if legacy:
                for k in LEGACY_KEYS:
                    rec.pop(k, None)
                rec["service"] = entry_name
                rec["service_id"] = entry_id
                changed = True

            if is_entry:
                entry_n += 1
                bucket[0] += 1
            else:
                direct_n += 1
                bucket[1] += 1
            out_lines.append(dumps(rec))
    if changed and apply:
        backup(path)
        path.write_text("\n".join(out_lines) + "\n", encoding="utf-8")
    return entry_n, direct_n, backfilled, per_service


def merge_summary_hours(dst: dict, src: dict) -> dict:
    """把 src 的小时桶按数值相加合并进 dst（同日两份汇总）。"""
    for hour, bucket in (src.get("hours") or {}).items():
        target = dst.setdefault("hours", {}).setdefault(hour, {})
        for k, v in bucket.items():
            if isinstance(v, (int, float)) and isinstance(target.get(k), (int, float)):
                target[k] = target[k] + v
            else:
                target.setdefault(k, v)
    for k, v in src.items():
        if k == "hours":
            continue
        if isinstance(v, (int, float)) and isinstance(dst.get(k), (int, float)):
            dst[k] = dst[k] + v
        else:
            dst.setdefault(k, v)
    return dst


def migrate_summary(stats_dir: Path, entry_id: str, per_service: dict[str, list[int]], apply: bool) -> list[str]:
    """把"全是入口流量"的成员汇总目录并到入口目录；混合流量的目录告警跳过。"""
    notes: list[str] = []
    summary_dir = stats_dir / "summary"
    if not summary_dir.is_dir():
        return notes
    target_dir = summary_dir / entry_id
    for child in sorted(summary_dir.iterdir()):
        if not child.is_dir() or child.name == entry_id:
            continue
        counts = per_service.get(child.name, [0, 0])
        entry_n, direct_n = counts
        if entry_n == 0:
            continue
        if direct_n > 0:
            notes.append(
                f"  跳过汇总目录 {child.name}/：JSONL 里有 {direct_n} 条直连记录，"
                f"目录内分不出入口与直连，未合并（汇总属派生数据，可由后续写入重建）"
            )
            continue
        for f in sorted(child.iterdir()):
            if not f.is_file() or f.suffix != ".json":
                continue
            dst = target_dir / f.name
            if dst.exists():
                merged = merge_summary_hours(
                    json.loads(dst.read_text(encoding="utf-8")),
                    json.loads(f.read_text(encoding="utf-8")),
                )
                if apply:
                    backup(dst)
                    dst.write_text(json.dumps(merged, ensure_ascii=False, sort_keys=True), encoding="utf-8")
                    f.unlink()
                notes.append(f"  合并汇总 {child.name}/{f.name} → {entry_id}/{f.name}")
            else:
                if apply:
                    target_dir.mkdir(parents=True, exist_ok=True)
                    shutil.move(str(f), str(dst))
                notes.append(f"  迁移汇总 {child.name}/{f.name} → {entry_id}/{f.name}")
        # 目录空了就删掉（dry-run 不动）
        if apply:
            try:
                child.rmdir()
            except OSError:
                pass
    return notes


def main() -> int:
    ap = argparse.ArgumentParser(description="历史统计记录迁移到「服务 + 账号」两维模型")
    ap.add_argument("--stats-dir", default="data/cache_stats", help="统计目录（默认 data/cache_stats）")
    ap.add_argument("--config", default="config.json", help="用于解析入口身份的 config.json")
    ap.add_argument("--apply", action="store_true", help="真正落盘（默认只打印将要做的改动）")
    ap.add_argument(
        "--force",
        action="store_true",
        help=f"即使最近 {WRITE_GUARD_SECONDS} 秒内有统计文件在写入也落盘（有丢行风险）",
    )
    args = ap.parse_args()

    stats_dir = Path(args.stats_dir).expanduser().resolve()
    if not stats_dir.is_dir():
        print(f"统计目录不存在：{stats_dir}", file=sys.stderr)
        return 2
    # 迁移对每个 JSONL 是**原地重写**（truncate + write），不是 tmp+rename：
    # 两种做法都会跟正在写入的引擎打架 —— 原地重写丢掉并发追加的行，rename 则让引擎
    # 后续追加落进旧 inode（新文件从此不再增长）。所以落盘前先要求"没有活跃写入"。
    if args.apply:
        recent = [
            p
            for p in sorted(stats_dir.glob("*.jsonl"))
            if time.time() - p.stat().st_mtime < WRITE_GUARD_SECONDS
        ]
        if recent:
            detail = "、".join(
                f"{p.name}（{int(time.time() - p.stat().st_mtime)} 秒前）" for p in recent
            )
            if not args.force:
                print(
                    f"拒绝落盘：{detail} 还在写入。迁移是原地重写，边写边改会丢并发追加的行。",
                    file=sys.stderr,
                )
                print(
                    "请先退出面板（它托管的引擎会一起退出）再跑；"
                    "确认确实没有写入时可加 --force。",
                    file=sys.stderr,
                )
                return 3
            print(f"警告：{detail} 仍在写入，--force 继续（可能丢行）")
    entry_id, entry_name = entry_identity(Path(args.config))
    no_cost_by_service = no_cost_services(Path(args.config))
    entry_no_cost = all_services_are_no_cost(Path(args.config))
    print(f"统计目录：{stats_dir}")
    print(f"入口身份：id={entry_id} 显示名={entry_name}")
    if no_cost_by_service:
        sub = [k for k, v in no_cost_by_service.items() if v]
        if sub:
            print(f"不计价服务（迁移时补 no_cost 快照）：{', '.join(sorted(sub))}")
    if entry_no_cost:
        print("全部服务都不计价 → 入口记录缺少 no_cost 快照时补 true")
    print(f"模式：{'应用改动' if args.apply else 'dry-run（加 --apply 落盘）'}\n")

    total_entry = total_direct = total_backfilled = 0
    per_service: dict[str, list[int]] = {}
    for path in sorted(stats_dir.glob("*.jsonl")):
        entry_n, direct_n, backfilled, per = migrate_jsonl(
            path, entry_id, entry_name, no_cost_by_service, entry_no_cost, args.apply
        )
        if entry_n or direct_n:
            extra = f"，补 no_cost {backfilled} 条" if backfilled else ""
            print(f"  {path.name}: 入口 {entry_n} 条 / 直连 {direct_n} 条{extra}")
        total_entry += entry_n
        total_direct += direct_n
        total_backfilled += backfilled
        for sid, counts in per.items():
            slot = per_service.setdefault(sid, [0, 0])
            slot[0] += counts[0]
            slot[1] += counts[1]

    print(f"\n汇总目录处理：")
    notes = migrate_summary(stats_dir, entry_id, per_service, args.apply)
    for n in notes:
        print(n)
    if not notes:
        print("  （没有需要处理的成员汇总目录）")

    print(
        f"\n合计：入口记录 {total_entry} 条（service={entry_name}/{entry_id}），"
        f"直连记录 {total_direct} 条不变，补 no_cost 快照 {total_backfilled} 条"
    )
    if not args.apply and total_entry:
        print("以上为预览；确认后加 --apply 落盘（逐文件备份为 *.bak-migrate）")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
