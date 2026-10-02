#!/usr/bin/env bash
# 端到端：SIGTERM 与 SIGINT 都走优雅关闭（不是被强杀），退出后端口释放；
# 普通服务与入口服务各验一遍，另验 --entry 兼容路径的废弃告警。
#
# 用法：bash scripts/e2e/engine-signal.sh
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录。
# 端口：19120（入口）/ 19121（服务）。
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
BIN="${BIN:-target/debug/o2a-engine}"
TMP=$(mktemp -d /tmp/o2a-signal.XXXXXX)

KEEP_TMP="${KEEP_TMP:-0}"
cleanup() {
  jobs -p 2>/dev/null | while read -r p; do kill "$p" 2>/dev/null; done
  [ "$KEEP_TMP" = "1" ] || rm -rf "$TMP"
}
trap cleanup EXIT

echo "TMP=$TMP"

cat > "$TMP/config.json" <<JSON
{
  "auth_token": "tok-sig",
  "cache_stats_enabled": false,
  "accounts": [
    {"id": "acc-1", "name": "a1", "api_key": "sk-x", "openai_url": "http://127.0.0.1:9/v1"}
  ],
  "entry": {"enabled": true, "listen": true, "port": 19120, "accounts": ["acc-1"], "models": ["m1"]},
  "services": [
    {"id": "svc-1", "comment": "s1", "account": "acc-1", "listen_address": 19121,
     "model": "m1", "models": ["m1"], "override_model": false}
  ]
}
JSON
echo '{}' > "$TMP/auth.json"

wait_port() { for _ in $(seq 1 50); do nc -z 127.0.0.1 "$1" 2>/dev/null && return 0; sleep 0.2; done; return 1; }
run_case() { # $1=名字 $2=信号 $3=端口 $4...=引擎参数
  local name="$1" sig="$2" port="$3"; shift 3
  "$BIN" "$@" --config "$TMP/config.json" --auth "$TMP/auth.json" > "$TMP/$name.log" 2>&1 &
  local pid=$!
  if wait_port "$port"; then echo "[$name] 监听 ${port} ✔"; else echo "[$name] 监听 ${port} ✗"; fi
  kill -"$sig" "$pid" 2>/dev/null
  local rc=0
  for _ in $(seq 1 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
  if kill -0 "$pid" 2>/dev/null; then echo "[$name] 收到 $sig 后仍在运行 ✗"; kill -9 "$pid"; else wait "$pid"; rc=$?; echo "[$name] 收到 $sig 后已退出（exit=${rc}）"; fi
  grep -q "收到 SIG$sig" "$TMP/${name}.log" && echo "[$name] 日志确认优雅关闭（收到 SIG${sig}）✔" || echo "[$name] 日志缺少关闭记录 ✗"
  sleep 0.3
  if nc -z 127.0.0.1 "$port" 2>/dev/null; then echo "[$name] 端口 $port 未释放 ✗"; else echo "[$name] 端口 $port 已释放 ✔"; fi
}

echo "== 普通服务：SIGTERM / SIGINT =="
run_case svc-term TERM 19121 --service svc-1
run_case svc-int  INT  19121 --service svc-1

echo "== 入口服务：SIGTERM / SIGINT =="
run_case entry-term TERM 19120 --service svc-entry
run_case entry-int  INT  19120 --service svc-entry

echo "== 兼容路径 --entry 的废弃告警 =="
"$BIN" --entry --config "$TMP/config.json" --auth "$TMP/auth.json" > "$TMP/dep.log" 2>&1 &
P=$!
wait_port 19120 && echo "(--entry) 监听 ✔" || echo "(--entry) 监听 ✗"
grep -q "推荐改用 \`--service" "$TMP/dep.log" && echo "(--entry) 废弃告警已打印 ✔" || echo "(--entry) 缺少废弃告警 ✗"
kill -TERM $P 2>/dev/null; wait $P 2>/dev/null
echo "TMP=$TMP"
