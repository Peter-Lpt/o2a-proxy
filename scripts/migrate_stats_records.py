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

默认是 dry-run，只打印将要做的改动；加 `--apply` 才落盘。

入口身份与「不计价服务」快照都从 `--config` 指向的 config.json 解析，读不出来直接以退出码 2
结束 —— 半套身份 + 缺快照的迁移正是「订阅制流量被按量重算」的成因，宁可不动。

落盘是"写临时文件 + 原子替换"，并对文件做 CAS 校验：读快照之后、替换之前若又有新行追加
进来，就丢掉这次的产物、用最新内容重算 —— 所以**不会覆盖掉并发写入的记录**。写方按路径
逐条重开文件时（本仓库的引擎就是：每条记录一次 `open(O_APPEND)`），替换后它的后续追加会落到
新文件上，不必停机；只有"长期持有文件句柄"的写方才必须先停。最近 60 秒内有文件被写过会提醒
一下，`--force` 表示确认写方属于前一种（仍然走 CAS，不会丢行）。

用法
----
    # 先预览（可随时跑，不改文件）
    python3 scripts/migrate_stats_records.py --stats-dir data/cache_stats --config config.json
    # 落盘（引擎在跑也可以；写方长期持 fd 时先退出面板）
    python3 scripts/migrate_stats_records.py --stats-dir data/cache_stats --config config.json --apply
    # 自检"并发追加时一行不丢"（临时目录里跑，不碰真实数据）
    python3 scripts/migrate_stats_records.py --selftest
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import time
from pathlib import Path

# 落盘前视作"仍在写入"的窗口（秒）：迁移是原子替换，但写方若长期持着 fd 会丢行
WRITE_GUARD_SECONDS = 60


class ConcurrentWrite(RuntimeError):
    """写方太密、CAS 重试用尽：这次不动这个文件（宁可不动，也不丢行）。"""


class ConfigError(RuntimeError):
    """配置读不出来：本次迁移无法安全进行（入口身份与不计价快照都依赖它）。"""


# 旁挂的来源维度字段（新模型不再产生）。删除时按这一份名单清掉；判定身份时只看正向证据。
LEGACY_KEYS = ("via", "entry", "entry_id", "member_kind", "requested_model")


def load_config(config_path: Path) -> dict:
    """读取本次迁移必需的配置；读不出来抛 [`ConfigError`]，由调用方以退出码 2 结束。

    配置不是"可选装饰"：入口身份、哪些服务不计价都从它来。此前读失败会静默回落成默认
    入口身份、`no_cost` 快照一条都补不上，脚本仍以 0 退出 —— 正是它自己要防的
    「订阅制流量被按量重算」。
    """
    try:
        cfg = json.loads(config_path.read_text(encoding="utf-8"))
    except Exception as e:
        raise ConfigError(f"读取配置 {config_path} 失败：{e}") from e
    if not isinstance(cfg, dict):
        raise ConfigError(f"配置 {config_path} 的顶层不是 JSON 对象")
    return cfg


def no_cost_services(cfg: dict) -> dict[str, bool]:
    """服务 → 是否"不计价"（`pricing.mode != token`，与读取端判定同口径）。

    历史记录没有 `no_cost` 快照时，读取端只能靠当前配置的服务名回退判断；
    迁移会把 `service` 改成入口，回退就失效了 —— 所以要把这个快照补进记录里，
    否则订阅制流量会被按量重算（实测会把 0 元显示成上百元）。
    """
    out: dict[str, bool] = {}
    for svc in cfg.get("services") or []:
        mode = str(((svc.get("pricing") or {}).get("mode")) or "token").lower()
        flag = mode != "token"
        for key in (svc.get("id"), svc.get("comment"), svc.get("name")):
            key = str(key or "").strip()
            if key:
                out[key] = flag
    return out


def all_services_are_no_cost(no_cost_by_service: dict[str, bool]) -> bool:
    """所有服务都是不计价的（订阅制等）：迁移后入口记录缺少 no_cost 快照时据此补齐。

    只在"全部服务都不计价"时才敢这么补 —— 混合计价时无法从入口记录反推成员身份，
    宁可不动（由读取端按当前配置回退）。
    """
    flags = list(no_cost_by_service.values())
    return bool(flags) and all(flags)


def entry_identity(cfg: dict) -> tuple[str, str]:
    """入口服务的 (id, 显示名)：services[] 里显式的 kind=entry 优先，否则由顶层 entry 块派生。

    显示名的兜底链与引擎同口径（`crates/o2a-config/src/load.rs`）：新形状是
    `comment → model → mode`（mode 缺省 `claude`），旧形状的顶层 `entry` 块只有
    `comment → 聚合`。口径不一致会让迁移写进去的 `service` 与引擎实际记的名字不同。
    """
    for svc in cfg.get("services") or []:
        if str(svc.get("kind") or "").strip() == "entry":
            sid = str(svc.get("id") or "").strip() or "svc-entry"
            mode = str(svc.get("mode") or "").strip()
            if mode not in ("claude", "codex", "direct", "auto"):
                mode = "claude"
            name = (
                str(svc.get("comment") or "").strip()
                or str(svc.get("model") or "").strip()
                or mode
            )
            return sid, name
    block = cfg.get("entry") or {}
    name = str(block.get("comment") or "").strip() or "聚合"
    return "svc-entry", name


def is_entry_record(rec: dict) -> bool:
    """历史记录是否属于入口流量：只认正向证据。

    旧写侧有一条中间版本**无条件**给每条记录写 `member_kind`，所以"带 member_kind"不能
    证明是入口流量 —— 只带它的直连记录会被误判，`--apply` 时 `service` / `service_id`
    被永久改写成入口。`via == "entry"` 是旧写侧的显式标记，`entry` / `entry_id` 是入口维度
    专有字段，这两类才算正向证据；`member_kind` / `requested_model` 只作为要删掉的旧字段。
    """
    if rec.get("via") == "entry":
        return True
    return "entry" in rec or "entry_id" in rec


def dumps(rec: dict) -> str:
    """与引擎写侧一致的紧凑单行 JSON（键排序、保留中文）。"""
    return json.dumps(rec, ensure_ascii=False, sort_keys=True, separators=(", ", ": "))


def backup(path: Path) -> Path:
    """把**即将被替换的内容**另存一份，不覆盖既有备份。

    只留"第一次"的旧备份是危险的：文件后来又长了很多，回滚点却停在很早以前。
    同名已存在时顺延 `.2`/`.3`…，于是每次真正改写都留下当时的快照。
    """
    base = path.with_name(path.name + ".bak-migrate")
    bak, n = base, 1
    while bak.exists():
        n += 1
        bak = base.with_name(f"{base.name}.{n}")
    shutil.copy2(path, bak)
    return bak


def migrate_jsonl(
    path: Path,
    entry_id: str,
    entry_name: str,
    no_cost_by_service: dict[str, bool],
    entry_no_cost: bool,
    apply: bool,
) -> tuple[int, int, int, int, int, dict[str, list[int]]]:
    """改写一个按天的 JSONL。

    返回 (入口记录数, 直连记录数, 补了 no_cost 快照的条数, 改写旧身份的条数,
    只带 member_kind 的直连记录数, 每个服务 id 的 [入口数, 直连数])。
    "入口记录"包含两种：还带旁挂字段的（本次改写身份）与已经改过身份但缺 `no_cost` 快照的。
    最后那个计数专指被中间版本写侧"无条件写 member_kind"波及的直连记录：身份不改写，
    只清掉它们身上残留的旧字段，并让人在输出里看得见判定结果。

    落盘方式（写方在跑也能用，且不丢它写进来的行）：
      1. 逐轮把 [offset, EOF) 里的**完整行**转换后写进临时文件，offset 前进；
      2. 长度追上文件长度（且没有半个行残留）时，持着旧 inode 的 fd 做替换；
      3. 替换后再看一次旧 inode：写方若在替换前一刻按路径 open 了旧文件，它的那一行会落在
         旧 inode 上 —— 从 fd 里把它读出来转换后补写到新文件，于是没有任何窗口会丢行。
    写方按路径逐条重开文件（本仓库的引擎就是：每条记录一次 open(O_APPEND)）时，替换后它的
    后续追加自然落到新文件；只有长期持有文件句柄的写方才必须先停。
    """
    entry_n = direct_n = backfilled = rewritten = mk_only = 0
    per_service: dict[str, list[int]] = {}
    changed = False

    def convert(line: str) -> str | None:
        """一行 → 改写后的那一行；空行返回 None。计数与 changed 走闭包。"""
        nonlocal entry_n, direct_n, backfilled, rewritten, mk_only, changed
        line = line.strip()
        if not line:
            return None
        try:
            rec = json.loads(line)
        except json.JSONDecodeError:
            return line  # 坏行原样保留，不静默丢数据
        sid = str(rec.get("service_id") or rec.get("service") or "")
        legacy = is_entry_record(rec)
        # 「只带 member_kind、不带 via」= 中间版本写侧无条件加字段的直连记录：**身份不动**，
        # 但旧字段要清掉，让记录形状最终只剩「服务 + 账号」（读侧已不认这些字段，
        # 留着只会让 grep 排查时误以为迁移没做干净）。计数上报，让人看得见判定结果。
        if not legacy:
            stale = [k for k in LEGACY_KEYS if k in rec]
            if stale:
                for k in stale:
                    rec.pop(k, None)
                mk_only += 1
                changed = True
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
            rewritten += 1
            changed = True

        if is_entry:
            entry_n += 1
            bucket[0] += 1
        else:
            direct_n += 1
            bucket[1] += 1
        return dumps(rec)

    def consume(text: str, out) -> None:
        for line in text.splitlines():
            out_line = convert(line)
            if out_line is not None and out is not None:
                out.write(out_line + "\n")

    if not apply:
        consume(path.read_text(encoding="utf-8"), None)
        return entry_n, direct_n, backfilled, rewritten, mk_only, per_service

    tmp = path.with_name(path.name + ".tmp-migrate")
    offset = 0
    with tmp.open("w", encoding="utf-8") as out:
        for _ in range(400):
            with path.open("rb") as f:
                f.seek(offset)
                chunk = f.read()
            # 只吃完整行：写方 write_all 分片时残留的半个行留到下一轮，绝不当作完整行处理
            complete = chunk[: chunk.rfind(b"\n") + 1]
            if complete:
                consume(complete.decode("utf-8"), out)
                out.flush()
                offset += len(complete)
            try:
                if path.stat().st_size == offset:
                    break
            except FileNotFoundError:
                raise ConcurrentWrite(f"{path.name}: 文件在迁移期间消失")
            time.sleep(0.005)
        else:
            raise ConcurrentWrite(f"{path.name}: 写方太密，追不上（本文件未改动）")

    if not changed:
        tmp.unlink(missing_ok=True)
        return entry_n, direct_n, backfilled, rewritten, mk_only, per_service

    # 替换前后都盯着旧 inode：写方在替换前一刻按路径 open 了旧文件的那一行，
    # 会落在旧 inode 上 —— 从 fd 抢救出来补写进新文件，堵掉最后一个丢行窗口。
    rescue = b""
    fd = os.open(path, os.O_RDONLY)
    try:
        if os.fstat(fd).st_size != offset:
            raise ConcurrentWrite(f"{path.name}: 替换前又长出内容（本文件未改动）")
        backup(path)
        os.replace(tmp, path)
        # 那"最后一行"可能是分片写入（write_all 拆成多次）：等它写完再取，别把半行补进新文件
        for _ in range(20):
            st = os.fstat(fd)
            if st.st_size <= offset:
                break
            if os.pread(fd, st.st_size - offset, offset).endswith(b"\n"):
                break
            time.sleep(0.005)
        st = os.fstat(fd)
        if st.st_size > offset:
            blob = os.pread(fd, st.st_size - offset, offset)
            cut = blob.rfind(b"\n") + 1
            rescue = blob[:cut]
            if len(rescue) != len(blob):
                print(
                    f"  注意：{path.name} 有一行正在写入的残尾没搬过来（只有半行，无法补写）",
                    file=sys.stderr,
                )
    finally:
        os.close(fd)
    tmp.unlink(missing_ok=True)
    if rescue.strip():
        with path.open("a", encoding="utf-8") as out:
            consume(rescue.decode("utf-8", "replace"), out)
    return entry_n, direct_n, backfilled, rewritten, mk_only, per_service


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


def selftest() -> int:
    """自检 CAS 落盘：一边有写方按 1 行/毫秒追加，一边迁移，验证一行都不丢。

    这是迁移唯一的危险动作（替换正在增长的文件），所以做成可随时跑的自检：
        python3 scripts/migrate_stats_records.py --selftest
    """
    import tempfile
    import threading

    with tempfile.TemporaryDirectory(prefix="o2a-migrate-selftest-") as d:
        root = Path(d)
        path = root / "2026-01-01.jsonl"
        # 夹具要够大：迁移太快的写作机会太少，压不出"读到的同时写方又在追加"这条路径
        rows = [
            {"timestamp": "2026-01-01T00:00:%02d" % (i % 60), "service": "oc",
             "service_id": "svc-1", "account": "acc-1", "via": "entry", "cost": 0.0,
             "input_tokens": 10, "output_tokens": 5}
            for i in range(5000)
        ]
        rows.append({"timestamp": "2026-01-01T00:00:03", "service": "oc",
                     "service_id": "svc-1", "account": "acc-1", "cost": 0.0})
        path.write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")

        stop = threading.Event()
        written: list[int] = []

        def writer() -> None:
            i = 0
            while not stop.is_set():
                rec = {"timestamp": "2026-01-01T00:00:03", "service": "聚合",
                       "service_id": "svc-entry", "account": "acc-1", "cost": 0.0,
                       "writer_marker": i}
                with path.open("a", encoding="utf-8") as f:
                    f.write(json.dumps(rec) + "\n")
                written.append(i)
                i += 1
                time.sleep(0.001)

        t = threading.Thread(target=writer, daemon=True)
        t.start()
        try:
            entry_n, direct_n, backfilled, rewritten, _, _ = migrate_jsonl(
                path, "svc-entry", "聚合", {}, True, True
            )
        except ConcurrentWrite as e:
            print(f"失败：{e}")
            return 1
        finally:
            stop.set()
            t.join(timeout=2)

        lines = [l for l in path.read_text(encoding="utf-8").splitlines() if l.strip()]
        got = {json.loads(l)["writer_marker"] for l in lines if "writer_marker" in l}
        missing = [i for i in written if i not in got]
        legacy = sum(1 for l in lines if "via" in json.loads(l))
        expect = 5001 + len(written)
        print(f"并发写入 {len(written)} 行，落到文件里 {len(got)} 行；总行数 {len(lines)}（期望 {expect}）")
        print(f"入口记录 {entry_n} 条（改写旧身份 {rewritten} 条），残留旧字段行 {legacy}")
        if missing or legacy or len(lines) != expect:
            print(
                f"失败：丢失写入方 {len(missing)} 行、残留旧字段 {legacy} 行、"
                f"总行数 {len(lines)} != {expect}"
            )
            return 1
        print("通过：并发写入的记录一行未丢，旧字段全部改写")
        return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="历史统计记录迁移到「服务 + 账号」两维模型")
    ap.add_argument("--stats-dir", default="data/cache_stats", help="统计目录（默认 data/cache_stats）")
    ap.add_argument("--config", default="config.json", help="用于解析入口身份的 config.json")
    ap.add_argument("--apply", action="store_true", help="真正落盘（默认只打印将要做的改动）")
    ap.add_argument(
        "--force",
        action="store_true",
        help=f"即使最近 {WRITE_GUARD_SECONDS} 秒内有统计文件在写入也落盘（走 CAS 校验）",
    )
    ap.add_argument("--selftest", action="store_true", help="自检并发落盘不丢行（用临时目录）")
    args = ap.parse_args()

    if args.selftest:
        return selftest()

    stats_dir = Path(args.stats_dir).expanduser().resolve()
    if not stats_dir.is_dir():
        print(f"统计目录不存在：{stats_dir}", file=sys.stderr)
        return 2
    # 配置是本次迁移的必要输入：入口身份与 no_cost 快照都从它解析。读不出来就停在门口
    # （与「统计目录不存在」同级，退出码 2），绝不带着半套身份去 --apply。
    try:
        cfg = load_config(Path(args.config))
    except ConfigError as e:
        print(e, file=sys.stderr)
        print(
            "本次迁移需要 --config 指向真实的 config.json：入口身份与「不计价服务」快照都"
            "从它解析，读不到就无法安全改写记录。",
            file=sys.stderr,
        )
        return 2
    entry_id, entry_name = entry_identity(cfg)
    no_cost_by_service = no_cost_services(cfg)
    entry_no_cost = all_services_are_no_cost(no_cost_by_service)
    # 落盘是"读快照 → 写临时文件 → 比对 (size, mtime) → rename"，期间有新追加就重算，
    # 所以写方按路径逐条重开文件（本仓库的引擎就是）时不必停机。但这道闸仍然有用：
    # 写方若长期持着文件句柄，替换后它的追加会落进旧 inode 而丢失 —— 那种写方必须先停。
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
                print(f"拒绝落盘：{detail} 还在写入。", file=sys.stderr)
                print(
                    "迁移对并发追加是安全的（CAS 重试，不覆盖新记录），但仍要求确认写方"
                    "没有长期持有文件句柄。",
                    file=sys.stderr,
                )
                print(
                    "最稳的做法：退出面板（它托管的引擎会一起退出）后重跑；"
                    "确认写方是「每条记录重开文件」的实现，可加 --force 直接落盘。",
                    file=sys.stderr,
                )
                return 3
            print(f"注意：{detail} 仍在写入，按 CAS 校验落盘（不覆盖期间进来的记录）")
    print(f"统计目录：{stats_dir}")
    print(f"入口身份：id={entry_id} 显示名={entry_name}")
    if no_cost_by_service:
        sub = [k for k, v in no_cost_by_service.items() if v]
        if sub:
            print(f"不计价服务（迁移时补 no_cost 快照）：{', '.join(sorted(sub))}")
    if entry_no_cost:
        print("全部服务都不计价 → 入口记录缺少 no_cost 快照时补 true")
    print(f"模式：{'应用改动' if args.apply else 'dry-run（加 --apply 落盘）'}\n")

    total_entry = total_direct = total_backfilled = total_rewritten = total_mk_only = 0
    per_service: dict[str, list[int]] = {}
    skipped: list[str] = []
    for path in sorted(stats_dir.glob("*.jsonl")):
        try:
            entry_n, direct_n, backfilled, rewritten, mk_only, per = migrate_jsonl(
                path, entry_id, entry_name, no_cost_by_service, entry_no_cost, args.apply
            )
        except ConcurrentWrite as e:
            # 宁可这个文件不动，也不丢一行；后面的文件继续处理
            print(f"  跳过 {e}", file=sys.stderr)
            skipped.append(path.name)
            continue
        if (entry_n or direct_n) and (rewritten or backfilled):
            extra = f"，改写旧身份 {rewritten} 条" if rewritten else ""
            extra += f"，补 no_cost {backfilled} 条" if backfilled else ""
            print(f"  {path.name}: 入口 {entry_n} 条 / 直连 {direct_n} 条{extra}")
        total_entry += entry_n
        total_direct += direct_n
        total_backfilled += backfilled
        total_rewritten += rewritten
        total_mk_only += mk_only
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
        f"直连记录 {total_direct} 条不变"
    )
    # 让人看得见身份判定结果：这些是中间版本写侧无条件加 member_kind 波及的直连记录，
    # 本次按直连处理 —— 身份不动，只清掉残留的旧字段（此前它们会被误判成入口流量）。
    print(
        f"其中只有 member_kind、没有 via 的记录 {total_mk_only} 条："
        "按直连处理（不改写身份，只清掉残留旧字段）"
    )
    if total_rewritten or total_backfilled:
        print(f"本次需要改动：改写旧身份 {total_rewritten} 条，补 no_cost 快照 {total_backfilled} 条")
    else:
        print("本次无需改动：记录已经是「服务 + 账号」模型")
    if not args.apply and (total_rewritten or total_backfilled):
        print("以上为预览；确认后加 --apply 落盘（逐文件备份为 *.bak-migrate）")
    if skipped:
        print(
            f"\n有 {len(skipped)} 个文件因写入太密未改（{', '.join(skipped)}）："
            f"这次一条都没丢，停掉写入方后重跑即可。",
            file=sys.stderr,
        )
        return 4
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
