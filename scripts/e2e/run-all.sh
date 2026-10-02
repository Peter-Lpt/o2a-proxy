#!/usr/bin/env bash
# 一键跑完 scripts/e2e/ 下的端到端验证脚本（每个脚本会真起引擎进程 + 假上游）。
#
# 用法：
#   cargo build -p o2a-engine --offline            # 先有二进制
#   bash scripts/e2e/run-all.sh                    # 跑全部
#   REHEARSAL=1 bash scripts/e2e/run-all.sh         # 末尾再跑一次升级彩排（需要 release 引擎）
#   BIN=target/release/o2a-engine bash scripts/e2e/run-all.sh
#
# 判定：脚本自身退出码 + 输出里是否出现「✗」。通过与否逐条汇总，末尾给出总账。
# 端口：各脚本固定使用 19xxx 段（19010/19011/19030-19032/19099/19120/19121/19140-19142），
# 与常驻的 11010/11011 不冲突；这些端口被别的程序占着会误判。
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
BIN="${BIN:-target/debug/o2a-engine}"
LOG_DIR="${LOG_DIR:-$(mktemp -d /tmp/o2a-e2e.XXXXXX)}"

if [ ! -x "$BIN" ]; then
  echo "找不到引擎可执行文件：$BIN"
  echo "先构建：cargo build -p o2a-engine --offline"
  echo "或指定已有的：BIN=target/release/o2a-engine bash scripts/e2e/run-all.sh"
  exit 2
fi

scripts=(
  entry-service-smoke.sh
  entry-record-shape.sh
  entry-reload-port.sh
  engine-signal.sh
  unknown-path.sh
  account-params.sh
  engine-watchdog.sh
)

echo "引擎  : $BIN"
echo "日志  : $LOG_DIR"
echo

pass=0
failed=()
for s in "${scripts[@]}"; do
  name="${s%.sh}"
  printf '▶ %-22s ' "$name"
  start=$(date +%s)
  BIN="$BIN" bash "scripts/e2e/$s" > "$LOG_DIR/$name.log" 2>&1
  rc=$?
  bad=$(grep -c '✗' "$LOG_DIR/$name.log" 2>/dev/null || true)
  [ -n "$bad" ] || bad=0
  dur=$(( $(date +%s) - start ))
  if [ "$rc" -eq 0 ] && [ "$bad" -eq 0 ]; then
    printf 'PASS  (%ss)\n' "$dur"
    pass=$((pass+1))
  else
    printf 'FAIL  (%ss, exit=%s, 异常标记 %s 处)\n       → %s\n' "$dur" "$rc" "$bad" "$LOG_DIR/$name.log"
    failed+=("$name")
  fi
done

if [ "${REHEARSAL:-0}" = "1" ]; then
  printf '▶ %-22s ' "upgrade-rehearsal"
  start=$(date +%s)
  bash scripts/upgrade-rehearsal.sh > "$LOG_DIR/upgrade-rehearsal.log" 2>&1
  rc=$?
  dur=$(( $(date +%s) - start ))
  if [ "$rc" -eq 0 ]; then
    # 彩排的汇总行是「✔ N 项通过 / ✗ M 项失败」，数字与 `/` 之间隔着中文，
    # 用 `[0-9]*/[0-9]*` 去匹配只会捞到那个孤立的 `/`。这里按中文标记各取一次。
    ok_n="$(grep -o '✔ [0-9][0-9]* 项通过' "$LOG_DIR/upgrade-rehearsal.log" | tail -1 | grep -o '[0-9][0-9]*')"
    bad_n="$(grep -o '✗ [0-9][0-9]* 项失败' "$LOG_DIR/upgrade-rehearsal.log" | tail -1 | grep -o '[0-9][0-9]*')"
    printf 'PASS  (%ss, %s/%s)\n' "$dur" "${ok_n:-?}" "$(( ${ok_n:-0} + ${bad_n:-0} ))"
    pass=$((pass+1))
  else
    printf 'FAIL  (%ss, exit=%s)\n       → %s\n' "$dur" "$rc" "$LOG_DIR/upgrade-rehearsal.log"
    failed+=("upgrade-rehearsal")
  fi
fi

echo
total=$(( ${#scripts[@]} + (${REHEARSAL:-0} == 1 ? 1 : 0) ))
echo "总账：通过 $pass / 共 $total"
if [ "${#failed[@]}" -gt 0 ]; then
  echo "未通过：${failed[*]}"
  echo "（日志目录：${LOG_DIR}；删掉它即可，不影响仓库）"
  exit 1
fi
echo "日志目录：${LOG_DIR}（删掉即可，不影响仓库）"
