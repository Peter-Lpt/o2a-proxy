#!/usr/bin/env bash
# 端到端冒烟：入口是一条普通服务（kind=entry），与普通服务共用同一套启动/重载路径。
#   场景 A  --service svc-entry 启动：/health、/v1/models、/status 可用，未知模型被拦
#   场景 A2 改白名单后 POST /_reload：名字表原地重建
#   场景 B  --entry 兼容路径仍然可用
#   场景 C  裸跑（不给 --service）不启入口，但配置里其它服务照常启动
#
# 用法：bash scripts/e2e/entry-service-smoke.sh
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录翻日志。
# 端口：19010（入口）/ 19011（服务）—— 先被别的东西占着会误判。
set -u
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
e2e_init entry-smoke

mkcfg() { # $1 = entry.models 的 JSON 数组
  cat > "$E2E_TMP/config.json" <<JSON
{
  "auth_token": "tok-smoke",
  "cache_stats_enabled": false,
  "accounts": [
    {"id": "acc-1", "name": "a1", "api_key": "sk-x", "openai_url": "http://127.0.0.1:9/v1"}
  ],
  "entry": {
    "enabled": true,
    "listen": true,
    "port": 19010,
    "accounts": ["acc-1"],
    "models": $1,
    "model": "m1"
  },
  "services": [
    {"id": "svc-1", "comment": "s1", "account": "acc-1", "listen_address": 19011, "model": "m1", "models": ["m1"]}
  ]
}
JSON
  echo '{}' > "$E2E_TMP/auth.json"
}

get() { curl -s -m 3 -H "Authorization: Bearer tok-smoke" "$1"; }
AUTH=(-H "Authorization: Bearer tok-smoke")

echo "== 场景 A：--service svc-entry 启动 =="
mkcfg '["m1"]'
"$E2E_BIN" --service svc-entry --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/a.log" 2>&1 &
A=$!
if wait_port 127.0.0.1 19010; then ok "端口 19010 已监听"; else bad "端口 19010 未监听"; fi
echo "health : $(get http://127.0.0.1:19010/health)"
echo "models : $(get http://127.0.0.1:19010/v1/models)"
echo "status : $(get http://127.0.0.1:19010/status)"
echo "auth401: $(code_of http://127.0.0.1:19010/health)"
echo "未知模型: $(curl -s -m 5 -X POST http://127.0.0.1:19010/v1/chat/completions -H 'Authorization: Bearer tok-smoke' -H 'content-type: application/json' -d '{"model":"nope","messages":[{"role":"user","content":"hi"}]}' | head -c 160)"

echo "== 场景 A2：改白名单 → POST /_reload（入口名字表原地重建）=="
mkcfg '["m1","m2","m3"]'
echo "reload : $(curl -s -m 20 -X POST "${AUTH[@]}" http://127.0.0.1:19010/_reload)"
echo "models : $(get http://127.0.0.1:19010/v1/models)"
kill $A 2>/dev/null; wait $A 2>/dev/null

echo "== 场景 B：--entry 兼容路径 =="
mkcfg '["m1"]'
"$E2E_BIN" --entry --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/b.log" 2>&1 &
B=$!
if wait_port 127.0.0.1 19010; then ok "端口 19010 已监听"; else bad "端口 19010 未监听"; fi
echo "health : $(get http://127.0.0.1:19010/health)"
echo "models : $(get http://127.0.0.1:19010/v1/models)"
kill $B 2>/dev/null; wait $B 2>/dev/null

echo "== 场景 C：裸跑（无 --service）不应启动入口 =="
mkcfg '["m1"]'
"$E2E_BIN" --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/c.log" 2>&1 &
C=$!
sleep 3
echo "19010 入口: $(code_of http://127.0.0.1:19010/health)（000=未监听，符合预期）"
echo "19011 服务: $(code_of http://127.0.0.1:19011/health "${AUTH[@]}")"
grep -c "跳过统一入口" "$E2E_TMP/c.log" | sed 's/^/日志跳过条数: /'
kill $C 2>/dev/null; wait $C 2>/dev/null

echo "== 日志尾部（场景 A）=="
tail -6 "$E2E_TMP/a.log"
echo "（临时目录：${E2E_TMP}；KEEP_TMP=1 可保留）"
e2e_finish
