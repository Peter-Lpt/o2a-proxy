#!/usr/bin/env bash
# 端到端：经入口真发一条请求，检查落进 JSONL 的记录形态 —— 记录只表达
# 「客户端连的是哪个服务 + 真正用了哪个账号」：service=聚合 / service_id=svc-entry /
# account=acc-1 / account_name=a1，且**不再出现** via / entry_id / member_kind /
# requested_model 这些旁挂维度。
#
# 用法：bash scripts/e2e/entry-record-shape.sh
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录。
# 端口：19010（入口）/ 19011（服务）/ 19099（假上游）。
set -u
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
e2e_init entry-stats

UP=19099
ENTRY=19010

# 假上游：返回一条带 usage 的 chat completion（入口不需要它回 /models）
fake_upstream_start "$UP" --usage 42,3

cat > "$E2E_TMP/config.json" <<JSON
{
  "auth_token": "tok-e2e",
  "cache_stats_enabled": true,
  "cache_stats_dir": "$E2E_TMP/cache_stats",
  "accounts": [
    {"id": "acc-1", "name": "a1", "api_key": "sk-x", "openai_url": "http://127.0.0.1:$UP/v1"}
  ],
  "entry": {
    "enabled": true,
    "listen": true,
    "port": $ENTRY,
    "accounts": ["acc-1"],
    "models": ["m1"]
  },
  "services": [
    {"id": "svc-1", "comment": "s1", "account": "acc-1", "listen_address": 19011,
     "model": "m1", "models": ["m1"], "override_model": false}
  ]
}
JSON
echo '{}' > "$E2E_TMP/auth.json"

"$E2E_BIN" --service svc-entry --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/engine.log" 2>&1 &
E=$!
wait_port 127.0.0.1 "$ENTRY" 60 || echo "  (警告) 入口未监听，见 $E2E_TMP/engine.log"

echo "== 通过入口发一条请求 =="
curl -s -m 10 -o "$E2E_TMP/resp.json" -w 'HTTP %{http_code}\n' \
  -X POST "http://127.0.0.1:$ENTRY/v1/chat/completions" \
  -H "Authorization: Bearer tok-e2e" -H 'content-type: application/json' \
  -d '{"model":"m1","messages":[{"role":"user","content":"hi"}],"stream":false}'
head -c 200 "$E2E_TMP/resp.json"; echo
sleep 0.6

echo "== JSONL 记录 =="
cat "$E2E_TMP"/cache_stats/*.jsonl 2>/dev/null | head -3
# 字段全集检查：该有的必须有、不该有的必须没有。必须在请求落盘之后跑 ——
# 记录文件还不存在时 grep 必然非零，负向检查会变成恒 ✔ 的假通过。
echo "== 字段检查 =="
RECS=("$E2E_TMP"/cache_stats/*.jsonl)
if [ ! -e "${RECS[0]}" ]; then
  bad "没有任何统计记录文件（$E2E_TMP/cache_stats/*.jsonl）"
else
  # 新记录模型：只记「服务 + 账号」——入口流量记成入口服务本身 + 真实转发账号
  for k in '"service":"聚合"' '"service_id":"svc-entry"' '"account":"acc-1"' '"account_name":"a1"'; do
    if grep -q -- "$k" "${RECS[@]}" 2>/dev/null; then ok "应出现 $k"; else bad "缺少 $k"; fi
  done
  # 不再出现旁挂维度字段
  for k in '"via"' '"entry_id"' '"member_kind"' '"requested_model"' '"entry":'; do
    if grep -q -- "$k" "${RECS[@]}" 2>/dev/null; then bad "不应再出现旧字段 $k"; else ok "已移除旧字段 $k"; fi
  done
fi
kill $E 2>/dev/null; fake_upstream_stop
echo "TMP=${E2E_TMP}"
e2e_finish
