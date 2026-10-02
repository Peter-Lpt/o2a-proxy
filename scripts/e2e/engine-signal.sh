#!/usr/bin/env bash
# 端到端：SIGTERM 与 SIGINT 都走优雅关闭（不是被强杀），退出后端口释放；
# 普通服务与入口服务各验一遍，另验 --entry 兼容路径的废弃告警。
#
# 用法：bash scripts/e2e/engine-signal.sh
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录。
# 端口：19120（入口）/ 19121（服务）。
set -u
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
e2e_init signal

cat > "$E2E_TMP/config.json" <<JSON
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
echo '{}' > "$E2E_TMP/auth.json"

run_case() { # $1=名字 $2=信号 $3=端口 $4...=引擎参数
  local name="$1" sig="$2" port="$3"; shift 3
  "$E2E_BIN" "$@" --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/$name.log" 2>&1 &
  local pid=$!
  if wait_port 127.0.0.1 "$port"; then ok "[$name] 监听 $port"; else bad "[$name] 监听 $port 未生效"; fi
  kill -"$sig" "$pid" 2>/dev/null
  local rc=0
  for _ in $(seq 1 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
  if kill -0 "$pid" 2>/dev/null; then
    bad "[$name] 收到 $sig 后仍在运行"
    kill -9 "$pid"
  else
    wait "$pid"; rc=$?
    ok "[$name] 收到 $sig 后已退出（exit=${rc}）"
  fi
  if grep -q "收到 SIG$sig" "$E2E_TMP/${name}.log"; then ok "[$name] 日志确认优雅关闭（收到 SIG${sig}）"; else bad "[$name] 日志缺少关闭记录"; fi
  sleep 0.3
  if nc -z 127.0.0.1 "$port" 2>/dev/null; then bad "[$name] 端口 $port 未释放"; else ok "[$name] 端口 $port 已释放"; fi
}

echo "== 普通服务：SIGTERM / SIGINT =="
run_case svc-term TERM 19121 --service svc-1
run_case svc-int  INT  19121 --service svc-1

echo "== 入口服务：SIGTERM / SIGINT =="
run_case entry-term TERM 19120 --service svc-entry
run_case entry-int  INT  19120 --service svc-entry

echo "== 兼容路径 --entry 的废弃告警 =="
"$E2E_BIN" --entry --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/dep.log" 2>&1 &
P=$!
wait_port 127.0.0.1 19120 && ok "(--entry) 监听" || bad "(--entry) 监听未生效"
if grep -q "推荐改用 \`--service" "$E2E_TMP/dep.log"; then ok "(--entry) 废弃告警已打印"; else bad "(--entry) 缺少废弃告警"; fi
kill -TERM $P 2>/dev/null; wait $P 2>/dev/null
echo "TMP=${E2E_TMP}"
e2e_finish
