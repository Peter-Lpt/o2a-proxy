#!/usr/bin/env bash
# 端到端：未知/不支持路径不再静默 —— 该拒的如实拒、该转的照旧转，
# 日志里留下「未知路径」告警（客户端拿不到 Chat 形状的假 200）。
#
# 用法：bash scripts/e2e/unknown-path.sh
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录。
# 端口：19140（假上游）/ 19141（入口）/ 19142（服务）。
set -u
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
e2e_init path

# 假上游：记录收到的请求路径 + body（截断 120 字节），并回一条最小 chat 响应；
# 还需要它响应 GET {openai_url}/models（回 m1）。
fake_upstream_start 19140 --record "$E2E_TMP/upstream.hits" --record-mode append \
  --record-path --record-limit 120 --models m1 --usage 3,1

cat > "$E2E_TMP/config.json" <<JSON
{"auth_token":"tok-p","cache_stats_enabled":false,
 "accounts":[{"id":"acc-1","name":"a1","api_key":"sk-x","openai_url":"http://127.0.0.1:19140/v1"}],
 "entry":{"enabled":true,"listen":true,"port":19141,"accounts":["acc-1"],"models":["m1"]},
 "services":[{"id":"svc-1","comment":"s1","account":"acc-1","listen_address":19142,"model":"m1","models":["m1"],"override_model":false}]}
JSON
echo '{}' > "$E2E_TMP/auth.json"
"$E2E_BIN" --service svc-entry --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/engine.log" 2>&1 &
E=$!
wait_port 127.0.0.1 19141 50 || echo "  (警告) 入口未监听，见 $E2E_TMP/engine.log"
post() { curl -s -m 8 -o "$E2E_TMP/resp.json" -w '%{http_code}' -X POST "http://127.0.0.1:19141$1" -H "Authorization: Bearer tok-p" -H 'content-type: application/json' -d "$2"; }

# 期望：/v1/embeddings 是入口明确不支持的上游端点族 → 如实 404、不转发；
#       /v1/chat/completions 是已知端点 → 200 并真的打到上游；
#       /custom/llm 是未知路径 → 保持兼容转发（200），但日志要留下告警。
EMB_CODE=$(post /v1/embeddings '{"model":"m1","input":"hi"}')
EMB_BODY=$(head -c 110 "$E2E_TMP/resp.json")
printf '%-28s HTTP %s  %s\n' "POST /v1/embeddings"      "$EMB_CODE" "$EMB_BODY"
CHAT_CODE=$(post /v1/chat/completions '{"model":"m1","messages":[{"role":"user","content":"hi"}]}')
CHAT_BODY=$(head -c 60 "$E2E_TMP/resp.json")
printf '%-28s HTTP %s  %s\n' "POST /v1/chat/completions" "$CHAT_CODE" "$CHAT_BODY"
CUSTOM_CODE=$(post /custom/llm '{"model":"m1","messages":[{"role":"user","content":"hi"}]}')
CUSTOM_BODY=$(head -c 60 "$E2E_TMP/resp.json")
printf '%-28s HTTP %s  %s\n' "POST /custom/llm"          "$CUSTOM_CODE" "$CUSTOM_BODY"

echo "上游收到的请求："; cat "$E2E_TMP/upstream.hits"
WARN="$(grep -c '未知 POST 路径\|未知路径\|未识别的路径\|unknown path' "$E2E_TMP/engine.log" 2>/dev/null || true)"
[ -n "$WARN" ] || WARN=0
echo "未知路径类告警条数：$WARN"
echo "== 判定 =="

if [ "$EMB_CODE" = "404" ]; then
  ok "不支持的 /v1/embeddings 如实 404，未被静默当成 chat 转发"
else
  bad "期望 /v1/embeddings 返回 404（不转发），实际 HTTP $EMB_CODE"
fi
if [ "$CHAT_CODE" = "200" ]; then
  ok "/v1/chat/completions 正常 200（该转的照旧转）"
else
  bad "期望 /v1/chat/completions 200，实际 HTTP $CHAT_CODE"
fi
if grep -q '/v1/chat/completions' "$E2E_TMP/upstream.hits" 2>/dev/null; then
  ok "上游确实收到 /v1/chat/completions（转发链真实贯通）"
else
  bad "上游未收到 /v1/chat/completions（转发没通）"
fi
if [ "$CUSTOM_CODE" = "200" ]; then
  ok "未知路径 /custom/llm 保持兼容转发 200"
else
  bad "期望 /custom/llm 兼容转发 200，实际 HTTP $CUSTOM_CODE"
fi
if [ "$WARN" -ge 1 ]; then
  ok "引擎日志留下未知路径类告警 $WARN 条（不再静默）"
else
  bad "引擎日志没有未知路径类告警（未知路径被静默）"
fi

echo "  $E2E_PASS 项通过 / $E2E_FAIL 项失败"
kill $E 2>/dev/null; fake_upstream_stop
e2e_finish
