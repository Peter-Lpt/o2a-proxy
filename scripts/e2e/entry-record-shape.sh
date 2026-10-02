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
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
BIN="${BIN:-target/debug/o2a-engine}"
TMP=$(mktemp -d /tmp/o2a-entry-stats.XXXXXX)

KEEP_TMP="${KEEP_TMP:-0}"
cleanup() {
  jobs -p 2>/dev/null | while read -r p; do kill "$p" 2>/dev/null; done
  [ "$KEEP_TMP" = "1" ] || rm -rf "$TMP"
}
trap cleanup EXIT

UP=19099
ENTRY=19010
echo "TMP=$TMP"

# 假上游：返回一条带 usage 的 chat completion
cat > "$TMP/up.py" <<'PY'
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

class H(BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("content-length", 0))
        self.rfile.read(n)
        body = json.dumps({
            "id": "chatcmpl-1", "object": "chat.completion", "model": "m1",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 42, "completion_tokens": 3, "total_tokens": 45},
        }).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass

ThreadingHTTPServer(("127.0.0.1", 19099), H).serve_forever()
PY
python3 "$TMP/up.py" & UP_PID=$!
sleep 0.5

cat > "$TMP/config.json" <<JSON
{
  "auth_token": "tok-e2e",
  "cache_stats_enabled": true,
  "cache_stats_dir": "$TMP/cache_stats",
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
echo '{}' > "$TMP/auth.json"
FAIL=0

"$BIN" --service svc-entry --config "$TMP/config.json" --auth "$TMP/auth.json" > "$TMP/engine.log" 2>&1 &
E=$!
for _ in $(seq 1 60); do nc -z 127.0.0.1 $ENTRY 2>/dev/null && break; sleep 0.2; done

echo "== 通过入口发一条请求 =="
curl -s -m 10 -o "$TMP/resp.json" -w 'HTTP %{http_code}\n' \
  -X POST "http://127.0.0.1:$ENTRY/v1/chat/completions" \
  -H "Authorization: Bearer tok-e2e" -H 'content-type: application/json' \
  -d '{"model":"m1","messages":[{"role":"user","content":"hi"}],"stream":false}'
head -c 200 "$TMP/resp.json"; echo
sleep 0.6

echo "== JSONL 记录 =="
cat "$TMP"/cache_stats/*.jsonl 2>/dev/null | head -3
# 字段全集检查：该有的必须有、不该有的必须没有。必须在请求落盘之后跑 ——
# 记录文件还不存在时 grep 必然非零，负向检查会变成恒 ✔ 的假通过。
echo "== 字段检查 =="
RECS=("$TMP"/cache_stats/*.jsonl)
if [ ! -e "${RECS[0]}" ]; then
  echo "  ✗ 没有任何统计记录文件（$TMP/cache_stats/*.jsonl）"; FAIL=$((FAIL+1))
else
  # 新记录模型：只记「服务 + 账号」——入口流量记成入口服务本身 + 真实转发账号
  for k in '"service":"聚合"' '"service_id":"svc-entry"' '"account":"acc-1"' '"account_name":"a1"'; do
    if grep -q -- "$k" "${RECS[@]}" 2>/dev/null; then echo "  ✔ 应出现 $k"; else echo "  ✗ 缺少 $k"; FAIL=$((FAIL+1)); fi
  done
  # 不再出现旁挂维度字段
  for k in '"via"' '"entry_id"' '"member_kind"' '"requested_model"' '"entry":'; do
    if grep -q -- "$k" "${RECS[@]}" 2>/dev/null; then echo "  ✗ 不应再出现旧字段 $k"; FAIL=$((FAIL+1)); else echo "  ✔ 已移除旧字段 $k"; fi
  done
fi
kill $E 2>/dev/null; kill $UP_PID 2>/dev/null
echo "TMP=$TMP"
exit "${FAIL:-0}"
