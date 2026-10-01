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

用法
----
    python3 scripts/migrate_stats_records.py --stats-dir data/cache_stats --config config.json
    python3 scripts/migrate_stats_records.py --stats-dir data/cache_stats --config config.json --apply
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
from pathlib import Path

# 旁挂的来源维度字段（新模型不再产生，读到即视为历史记录）
LEGACY_KEYS = ("via", "entry", "entry_id", "member_kind", "requested_model")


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


def migrate_jsonl(path: Path, entry_id: str, entry_name: str, apply: bool) -> tuple[int, int, dict[str, list[int]]]:
    """改写一个按天的 JSONL。返回 (入口记录数, 直连记录数, 每个 service_id 的 [入口数, 直连数])。"""
    entry_n = direct_n = 0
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
            bucket = per_service.setdefault(sid, [0, 0])
            if is_entry_record(rec):
                for k in LEGACY_KEYS:
                    rec.pop(k, None)
                rec["service"] = entry_name
                rec["service_id"] = entry_id
                entry_n += 1
                bucket[0] += 1
                changed = True
            else:
                direct_n += 1
                bucket[1] += 1
            out_lines.append(dumps(rec))
    if changed and apply:
        backup(path)
        path.write_text("\n".join(out_lines) + "\n", encoding="utf-8")
    return entry_n, direct_n, per_service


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
    args = ap.parse_args()

    stats_dir = Path(args.stats_dir).expanduser().resolve()
    if not stats_dir.is_dir():
        print(f"统计目录不存在：{stats_dir}", file=sys.stderr)
        return 2
    entry_id, entry_name = entry_identity(Path(args.config))
    print(f"统计目录：{stats_dir}")
    print(f"入口身份：id={entry_id} 显示名={entry_name}")
    print(f"模式：{'应用改动' if args.apply else 'dry-run（加 --apply 落盘）'}\n")

    total_entry = total_direct = 0
    per_service: dict[str, list[int]] = {}
    for path in sorted(stats_dir.glob("*.jsonl")):
        entry_n, direct_n, per = migrate_jsonl(path, entry_id, entry_name, args.apply)
        if entry_n or direct_n:
            flag = "改写" if entry_n else "无需改写"
            print(f"  {path.name}: 入口 {entry_n} 条 / 直连 {direct_n} 条 → {flag}")
        total_entry += entry_n
        total_direct += direct_n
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

    print(f"\n合计：入口记录 {total_entry} 条改写为 service={entry_name}/{entry_id}，直连记录 {total_direct} 条不变")
    if not args.apply and total_entry:
        print("以上为预览；确认后加 --apply 落盘（逐文件备份为 *.bak-migrate）")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
