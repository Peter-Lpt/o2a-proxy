#!/usr/bin/env bash
# 一键跑完 scripts/e2e/ 下的端到端验证脚本（每个脚本会真起引擎进程 + 假上游）。
#
# 用法：
#   cargo build -p o2a-engine --offline            # 先有二进制
#   bash scripts/e2e/run-all.sh                    # 跑全部
#   REHEARSAL=1 bash scripts/e2e/run-all.sh         # 末尾再跑一次升级彩排（需要 release 引擎）
#   BIN=target/release/o2a-engine bash scripts/e2e/run-all.sh
#
# 判定（统一契约，不认识别的信号）：脚本退出码为 0 **且** 日志里有
# `RESULT pass=N fail=M` 且 fail=0。脚本半路崩掉、没走到 e2e_finish 时缺 RESULT 行，算 FAIL。
# 计数直接从 RESULT 行解析，不再 grep 输出里的 ✗（彩排汇总行过去恒含 ✗ 字符，正是旧判定的坑）。
# 端口：各脚本固定使用 19xxx 段（19010/19011/19030-19032/19099/19120/19121/19140-19142），
# 与常驻的 11010/11011 不冲突；这些端口被别的程序占着会误判。
set -uo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
cd "$E2E_ROOT"
BIN="${BIN:-target/debug/o2a-engine}"
LOG_DIR="${LOG_DIR:-$(mktemp -d /tmp/o2a-e2e.XXXXXX)}"
mkdir -p "$LOG_DIR"

if [ ! -x "$BIN" ]; then
  echo "找不到引擎可执行文件：$BIN"
  echo "先构建：cargo build -p o2a-engine --offline"
  echo "或指定已有的：BIN=target/release/o2a-engine bash scripts/e2e/run-all.sh"
  exit 2
fi

scripts=(
  scripts/e2e/entry-service-smoke.sh
  scripts/e2e/entry-record-shape.sh
  scripts/e2e/entry-reload-port.sh
  scripts/e2e/engine-signal.sh
  scripts/e2e/unknown-path.sh
  scripts/e2e/account-params.sh
  scripts/e2e/engine-watchdog.sh
)
if [ "${REHEARSAL:-0}" = "1" ]; then
  scripts+=(scripts/upgrade-rehearsal.sh)
fi

echo "引擎  : $BIN"
echo "日志  : $LOG_DIR"
echo

pass=0
failed=()
for s in "${scripts[@]}"; do
  name="${s##*/}"; name="${name%.sh}"
  printf '▶ %-22s ' "$name"
  start=$(date +%s)
  BIN="$BIN" bash "$s" > "$LOG_DIR/$name.log" 2>&1
  rc=$?
  dur=$(( $(date +%s) - start ))
  # 唯一判据：RESULT 行 + 退出码。缺 RESULT 行 = 没跑到 e2e_finish。
  res="$(grep -m1 -E '^RESULT pass=[0-9]+ fail=[0-9]+$' "$LOG_DIR/$name.log" 2>/dev/null || true)"
  n_pass=""; n_fail=""
  if [ -n "$res" ]; then
    n_pass="${res#RESULT pass=}"; n_pass="${n_pass%% fail=*}"
    n_fail="${res##*fail=}"
  fi
  if [ "$rc" -eq 0 ] && [ -n "$res" ] && [ "$n_fail" = "0" ]; then
    printf 'PASS  (%ss, %s/%s)\n' "$dur" "$n_pass" "$((n_pass + n_fail))"
    pass=$((pass + 1))
  else
    if [ -z "$res" ]; then why="无 RESULT 行"; else why="fail=${n_fail}"; fi
    printf 'FAIL  (%ss, exit=%s, %s)\n       → %s\n' "$dur" "$rc" "$why" "$LOG_DIR/$name.log"
    failed+=("$name")
  fi
done

echo
echo "总账：通过 $pass / 共 ${#scripts[@]}"
if [ "${#failed[@]}" -gt 0 ]; then
  echo "未通过：${failed[*]}"
  echo "（日志目录：${LOG_DIR}；删掉它即可，不影响仓库）"
  exit 1
fi
echo "日志目录：${LOG_DIR}（删掉即可，不影响仓库）"
