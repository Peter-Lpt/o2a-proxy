#!/usr/bin/env bash
# 端到端：入口热重载走「服务 diff」—— 配置改端口后 POST /_reload 应真正换绑：
# 新端口开始服务、旧端口释放、/status 上报的监听端口随之变化。
#
# 用法：bash scripts/e2e/entry-reload-port.sh
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录。
# 端口：19030（改前入口）/ 19031（改后入口）/ 19032（服务）。
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
BIN="${BIN:-target/debug/o2a-engine}"
TMP=$(mktemp -d /tmp/o2a-entry-port.XXXXXX)

KEEP_TMP="${KEEP_TMP:-0}"
cleanup() {
  jobs -p 2>/dev/null | while read -r p; do kill "$p" 2>/dev/null; done
  [ "$KEEP_TMP" = "1" ] || rm -rf "$TMP"
}
trap cleanup EXIT

OLD=19030
NEW=19031
echo "TMP=$TMP"

mkcfg() { # $1 = entry port
  cat > "$TMP/config.json" <<JSON
{
  "auth_token": "tok-port",
  "cache_stats_enabled": false,
  "accounts": [
    {"id": "acc-1", "name": "a1", "api_key": "sk-x", "openai_url": "http://127.0.0.1:9/v1"}
  ],
  "entry": {"enabled": true, "listen": true, "port": $1, "accounts": ["acc-1"], "models": ["m1"]},
  "services": [
    {"id": "svc-1", "comment": "s1", "account": "acc-1", "listen_address": 19032,
     "model": "m1", "models": ["m1"], "override_model": false}
  ]
}
JSON
  echo '{}' > "$TMP/auth.json"
}
wait_port() { for _ in $(seq 1 50); do nc -z 127.0.0.1 "$1" 2>/dev/null && return 0; sleep 0.2; done; return 1; }
status_of() { curl -s -m 3 -H "Authorization: Bearer tok-port" "http://127.0.0.1:$1/status"; }

mkcfg $OLD
"$BIN" --service svc-entry --config "$TMP/config.json" --auth "$TMP/auth.json" > "$TMP/engine.log" 2>&1 &
E=$!
wait_port $OLD && echo "初始监听 $OLD ✔" || echo "初始监听 $OLD ✗"
echo "status($OLD): $(status_of $OLD)"

echo "== 改配置端口 $OLD → $NEW 后 POST /_reload =="
mkcfg $NEW
echo "reload 响应: $(curl -s -m 20 -X POST -H 'Authorization: Bearer tok-port' http://127.0.0.1:$OLD/_reload)"
sleep 1
if nc -z 127.0.0.1 $NEW 2>/dev/null; then echo "新端口 $NEW 已监听 ✔"; else echo "新端口 $NEW 未监听 ✗"; fi
if nc -z 127.0.0.1 $OLD 2>/dev/null; then echo "旧端口 $OLD 仍监听 ✗"; else echo "旧端口 $OLD 已释放 ✔"; fi
echo "status($NEW): $(status_of $NEW)"
kill $E 2>/dev/null
echo "TMP=$TMP"
