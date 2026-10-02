#!/usr/bin/env bash
# 端到端：入口热重载走「服务 diff」—— 配置改端口后 POST /_reload 应真正换绑：
# 新端口开始服务、旧端口释放、/status 上报的监听端口随之变化。
#
# 用法：bash scripts/e2e/entry-reload-port.sh
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录。
# 端口：19030（改前入口）/ 19031（改后入口）/ 19032（服务）。
set -u
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
e2e_init entry-port

OLD=19030
NEW=19031

mkcfg() { # $1 = entry port
  cat > "$E2E_TMP/config.json" <<JSON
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
  echo '{}' > "$E2E_TMP/auth.json"
}

status_of() { curl -s -m 3 -H "Authorization: Bearer tok-port" "http://127.0.0.1:$1/status"; }

mkcfg $OLD
"$E2E_BIN" --service svc-entry --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/engine.log" 2>&1 &
E=$!
wait_port 127.0.0.1 $OLD && ok "初始监听 $OLD" || bad "初始监听 $OLD 未生效"
echo "status($OLD): $(status_of $OLD)"

echo "== 改配置端口 $OLD → $NEW 后 POST /_reload =="
mkcfg $NEW
echo "reload 响应: $(curl -s -m 20 -X POST -H 'Authorization: Bearer tok-port' http://127.0.0.1:$OLD/_reload)"
sleep 1
if nc -z 127.0.0.1 $NEW 2>/dev/null; then ok "新端口 $NEW 已监听"; else bad "新端口 $NEW 未监听"; fi
if nc -z 127.0.0.1 $OLD 2>/dev/null; then bad "旧端口 $OLD 仍监听"; else ok "旧端口 $OLD 已释放"; fi
echo "status($NEW): $(status_of $NEW)"
kill $E 2>/dev/null
echo "TMP=${E2E_TMP}"
e2e_finish
