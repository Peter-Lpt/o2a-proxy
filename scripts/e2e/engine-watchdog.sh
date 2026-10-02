#!/usr/bin/env bash
# 看门狗行为探针：父进程（桌面端）被强杀后，引擎必须自己退出，不能变孤儿占着端口。
#   A. --parent <父 pid>：显式告知父进程 pid
#   B. 不带 --parent：快照当时的实际父进程
#
# 做法：用一个常驻的 wrapper 扮演"桌面端"（它不是我们的子进程就能脱离我们的收割），
# 由它把引擎拉起来并把两边 pid 写进文件；脚本先确认"父进程活着时引擎在跑"，
# 再显式 kill 掉 wrapper，随后轮询引擎是否自己退出（僵尸状态不算活着）。
#
# 用法：bash scripts/e2e/engine-watchdog.sh [引擎路径]
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录。
# 端口：动态取空闲端口；两轮各约 10s。
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
BIN="${BIN:-target/debug/o2a-engine}"
ENGINE="${1:-$BIN}"
TMP="$(mktemp -d /tmp/o2a-wd.XXXXXX)"

KEEP_TMP="${KEEP_TMP:-0}"
cleanup() {
  jobs -p 2>/dev/null | while read -r p; do kill "$p" 2>/dev/null; done
  [ "$KEEP_TMP" = "1" ] || rm -rf "$TMP"
}
trap cleanup EXIT

PORT="$(python3 -c "import socket;s=socket.socket();s.bind(('127.0.0.1',0));print(s.getsockname()[1]);s.close()")"
cat > "$TMP/config.json" <<JSON
{"auth_token":"t","cache_stats_enabled":false,
 "accounts":[{"id":"acc-1","name":"a1","api_key":"k","openai_url":"http://127.0.0.1:1/v1"}],
 "services":[{"id":"svc-1","comment":"s1","account":"acc-1","listen_address":$PORT,"model":"m1","enabled":true,"autostart":true}]}
JSON
echo '{}' > "$TMP/auth.json"

# 扮演桌面端：自己是父进程，起引擎后一直活着（wait），直到被外部杀掉。
#   $1 = pid/日志文件前缀   $2 = self（传 --parent <本进程 pid>）/ snapshot（不传）
cat > "$TMP/wrapper.sh" <<'SH'
#!/bin/sh
prefix="$1"; mode="$2"
echo $$ > "$prefix.wrapper.pid"
case "$mode" in
  self) PARENT_ARG="--parent $$" ;;
  *)    PARENT_ARG="" ;;
esac
# shellcheck disable=SC2086
"$ENGINE" --service svc-1 --config "$CONFIG" --auth "$AUTH" $PARENT_ARG > "$prefix.log" 2>&1 &
echo $! > "$prefix.pid"
wait
SH

# 活着 = 进程存在且不是僵尸（引擎是 wrapper 的子进程，wrapper 死后它被 launchd 收养，
# 我们 kill -0 仍会成功，所以必须看进程状态）。
alive() {
  local st
  st="$(ps -o state= -p "$1" 2>/dev/null | tr -d ' \n')"
  [ -n "$st" ] && [ "${st#Z}" = "$st" ]
}

run_case() { # $1=标签 $2=self|snapshot
  local tag="$1" mode="$2"
  rm -f "$TMP/$tag.pid" "$TMP/$tag.wrapper.pid" "$TMP/$tag.log"
  ENGINE="$ENGINE" CONFIG="$TMP/config.json" AUTH="$TMP/auth.json" \
    sh "$TMP/wrapper.sh" "$TMP/$tag" "$mode" &
  local wpid=$!
  for _ in $(seq 1 50); do [ -s "$TMP/$tag.pid" ] && break; sleep 0.2; done
  local pid; pid="$(cat "$TMP/$tag.pid" 2>/dev/null)"
  echo "  [$tag] 父进程(扮演桌面端) pid=${wpid}，引擎 pid=$pid"

  sleep 2.5
  if alive "$pid"; then
    echo "    ✔ 父进程存活时引擎在跑"
  else
    echo "    ✗ 父进程还活着，引擎就没了（见 $TMP/$tag.log）"
  fi

  local t0; t0=$(date +%s)
  kill "$wpid" 2>/dev/null
  wait "$wpid" 2>/dev/null # 回收 wrapper，避免 bash 打印 "Terminated" 作业通知
  local gone=0
  for _ in $(seq 1 60); do
    alive "$pid" || { gone=1; break; }
    sleep 0.25
  done
  if [ "$gone" = 1 ]; then
    echo "    ✔ 父进程退出后引擎跟随退出（${tag} 用时 $(($(date +%s) - t0))s）"
  else
    echo "    ✗ 父进程已退出但引擎仍在（孤儿进程）"
    kill -9 "$pid" 2>/dev/null
  fi
  grep -q "检测到父进程已退出" "$TMP/$tag.log" 2>/dev/null \
    && echo "    ✔ 日志有跟随退出记录" \
    || echo "    ✗ 日志缺跟随退出记录"
}

run_case A self
run_case B snapshot
echo "（临时目录 ${TMP}）"
