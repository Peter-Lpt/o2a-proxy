#!/usr/bin/env bash
# 端到端真机验证：账号级参数载体 —— accounts[] 的 max_tokens / context_1m /
# thinking_mode，以及「额度查询账号优先」（账号没有服务时也能按账号取额度）。
# 手法：临时目录 config.json + 假上游（python http.server 记录收到的请求体）。
#
# 用法：bash scripts/e2e/account-params.sh
#   BIN=<引擎路径>（默认 target/debug/o2a-engine）；KEEP_TMP=1 保留临时目录。
# 端口全部用 19xxx 段，避开常驻的 11010/11011。
# 本脚本自带通过/失败计数，全部通过才返回 0。
set -u
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
BIN="${BIN:-target/debug/o2a-engine}"
TMP=$(mktemp -d /tmp/o2a-acct-params.XXXXXX)

KEEP_TMP="${KEEP_TMP:-0}"
cleanup() {
  # 显式按 pid 收掉引擎与假上游（${VAR:-} 防 set -u：这两个变量在下面才赋值）
  [ -n "${E_PID:-}" ]  && kill "$E_PID"  2>/dev/null
  [ -n "${UP_PID:-}" ] && kill "$UP_PID" 2>/dev/null
  jobs -p 2>/dev/null | while read -r p; do kill "$p" 2>/dev/null; done
  [ "$KEEP_TMP" = "1" ] || rm -rf "$TMP"
}
trap cleanup EXIT

TOK=tok-acct
echo "TMP=$TMP"

PASS=0; FAIL=0
ok(){ echo "  ✔ $1"; PASS=$((PASS+1)); }
bad(){ echo "  ✗ $1"; FAIL=$((FAIL+1)); }
hr(){ echo; echo "================================================================"; echo "== $1"; echo "================================================================"; }

# ---------------------------------------------------------------- 假上游
cat > "$TMP/up.py" <<'PY'
import json, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1]); OUT = sys.argv[2]

class H(BaseHTTPRequestHandler):
    def _send(self, obj):
        body = json.dumps(obj).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        # fetch_upstream_names 会 GET {openai_url}/models
        self._send({"object": "list", "data": [{"id": "m1", "object": "model"}]})
    def do_POST(self):
        n = int(self.headers.get("content-length", 0))
        raw = self.rfile.read(n)
        with open(OUT, "w") as f:
            f.write(raw.decode("utf-8", "replace"))
        self._send({
            "id": "chatcmpl-1", "object": "chat.completion", "model": "m1",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 42, "completion_tokens": 3, "total_tokens": 45},
        })
    def log_message(self, *a):
        pass

ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
PY

echo '{}' > "$TMP/auth.json"
UP_PID=""; E_PID=""

up_start(){ python3 "$TMP/up.py" "$1" "$2" >/dev/null 2>&1 & UP_PID=$!; disown; sleep 0.4; }
up_stop(){ [ -n "$UP_PID" ] && kill "$UP_PID" 2>/dev/null; UP_PID=""; }
wait_port(){ for _ in $(seq 1 80); do nc -z 127.0.0.1 "$1" 2>/dev/null && return 0; sleep 0.2; done; return 1; }
engine_start(){ # $1=入口端口 $2=配置名
  "$BIN" --service svc-entry --config "$TMP/$2.json" --auth "$TMP/auth.json" > "$TMP/$2.log" 2>&1 &
  E_PID=$!; disown
  wait_port "$1" || echo "  (警告) 入口端口 $1 未监听，见 $TMP/$2.log"
}
engine_stop(){ [ -n "$E_PID" ] && kill "$E_PID" 2>/dev/null; E_PID=""; sleep 0.3; }

# 发一条 Anthropic 形状请求（不带 max_tokens 或带 thinking，由调用方给 body）
post_messages(){ # $1=端口 $2=body
  curl -s -m 25 -o "$TMP/last_resp.json" -w '%{http_code}' \
    -X POST "http://127.0.0.1:$1/v1/messages" \
    -H "Authorization: Bearer $TOK" -H 'content-type: application/json' \
    -H 'anthropic-version: 2023-06-01' -d "$2"
}
jqget(){ jq -r "$1" "$2" 2>/dev/null; }

# ==========================================================================
hr "1. 账号直达不再被截断到 4096（accounts[].max_tokens = 123456）"
UP1=19100; P1=19101
up_start $UP1 "$TMP/s1.body"
cat > "$TMP/s1.json" <<JSON
{
  "auth_token": "$TOK",
  "cache_stats_enabled": true,
  "cache_stats_dir": "$TMP/s1/stats",
  "accounts": [
    {"id": "acc-1", "name": "a1", "api_key": "sk-x",
     "openai_url": "http://127.0.0.1:$UP1/v1", "max_tokens": 123456}
  ],
  "entry": {"enabled": true, "listen": true, "port": $P1,
            "accounts": ["acc-1"], "models": ["m1"]},
  "services": [
    {"id": "svc-1", "comment": "s1", "account": "acc-1", "listen_address": 19301,
     "model": "m1", "models": ["m1"], "override_model": true}
  ]
}
JSON
engine_start $P1 s1
BODY='{"model":"m1","messages":[{"role":"user","content":"hi"}],"stream":false}'
CODE=$(post_messages $P1 "$BODY")
echo "  入站 /v1/messages（无 max_tokens）→ HTTP $CODE"
echo "  上游收到的请求体: $(cat "$TMP/s1.body" 2>/dev/null | head -c 300)"
MT=$(jqget '.max_tokens' "$TMP/s1.body")
echo "  上游 max_tokens = $MT"
if [ "$MT" = "123456" ]; then
  ok "账号直达用账号级 max_tokens=123456（不是 4096）"
else
  bad "期望上游 max_tokens=123456，实际 '$MT'"
fi
# 对照：显式带 max_tokens 时以客户端为准
post_messages $P1 '{"model":"m1","max_tokens":7,"messages":[{"role":"user","content":"hi"}],"stream":false}' >/dev/null
MT2=$(jqget '.max_tokens' "$TMP/s1.body")
if [ "$MT2" = "7" ]; then ok "客户端显式 max_tokens=7 时以客户端为准"; else bad "客户端显式 max_tokens 未生效，实际 '$MT2'"; fi
engine_stop; up_stop

# ==========================================================================
hr "2. context_1m 兜底（不写 max_tokens，声明 context_1m = true）"
UP2=19102; P2=19103
up_start $UP2 "$TMP/s2.body"
cat > "$TMP/s2.json" <<JSON
{
  "auth_token": "$TOK",
  "cache_stats_enabled": true,
  "cache_stats_dir": "$TMP/s2/stats",
  "accounts": [
    {"id": "acc-2", "name": "a2", "api_key": "sk-x",
     "openai_url": "http://127.0.0.1:$UP2/v1", "context_1m": true}
  ],
  "entry": {"enabled": true, "listen": true, "port": $P2,
            "accounts": ["acc-2"], "models": ["m1"]},
  "services": [
    {"id": "svc-2", "comment": "s2", "account": "acc-2", "listen_address": 19302,
     "model": "m1", "models": ["m1"], "override_model": true}
  ]
}
JSON
engine_start $P2 s2
CODE=$(post_messages $P2 "$BODY")
echo "  入站 /v1/messages（无 max_tokens、未写 max_tokens）→ HTTP $CODE"
echo "  上游收到的请求体: $(cat "$TMP/s2.body" 2>/dev/null | head -c 300)"
MT=$(jqget '.max_tokens' "$TMP/s2.body")
echo "  上游 max_tokens = $MT"
if [ "$MT" = "1000000" ]; then ok "context_1m=true 兜底为 1000000"; else bad "期望上游 max_tokens=1000000，实际 '$MT'"; fi
engine_stop; up_stop

# ==========================================================================
hr "3. 思考参数按账号声明生效（thinking_mode）"
UP3=19104; P3=19105
up_start $UP3 "$TMP/s3a.body"
cat > "$TMP/s3a.json" <<JSON
{
  "auth_token": "$TOK",
  "cache_stats_enabled": true,
  "cache_stats_dir": "$TMP/s3a/stats",
  "accounts": [
    {"id": "acc-3", "name": "a3", "api_key": "sk-x",
     "openai_url": "http://127.0.0.1:$UP3/v1", "thinking_mode": "passthrough"}
  ],
  "entry": {"enabled": true, "listen": true, "port": $P3,
            "accounts": ["acc-3"], "models": ["m1"]},
  "services": [
    {"id": "svc-3", "comment": "s3", "account": "acc-3", "listen_address": 19303,
     "model": "m1", "models": ["m1"], "override_model": true}
  ]
}
JSON
engine_start $P3 s3a
TH_BODY='{"model":"m1","messages":[{"role":"user","content":"hi"}],"stream":false,"thinking":{"type":"enabled","budget_tokens":2048}}'
CODE=$(post_messages $P3 "$TH_BODY")
echo "  声明 thinking_mode=passthrough → HTTP $CODE"
echo "  上游收到的请求体: $(cat "$TMP/s3a.body" 2>/dev/null | head -c 400)"
PASS_TH=$(jqget 'if .thinking then (.thinking|tostring) else "MISSING" end' "$TMP/s3a.body")
echo "  上游 thinking = $PASS_TH"
if [ "$PASS_TH" != "MISSING" ]; then
  ok "账号声明 passthrough → 上游出现 thinking 字段（原样透传 type/budget）"
else
  bad "账号声明 passthrough 但上游请求体没有 thinking 字段"
fi
engine_stop; up_stop

UP4=19106; P4=19107
up_start $UP4 "$TMP/s3b.body"
cat > "$TMP/s3b.json" <<JSON
{
  "auth_token": "$TOK",
  "cache_stats_enabled": true,
  "cache_stats_dir": "$TMP/s3b/stats",
  "accounts": [
    {"id": "acc-4", "name": "a4", "api_key": "sk-x",
     "openai_url": "http://127.0.0.1:$UP4/v1"}
  ],
  "entry": {"enabled": true, "listen": true, "port": $P4,
            "accounts": ["acc-4"], "models": ["m1"]},
  "services": [
    {"id": "svc-4", "comment": "s4", "account": "acc-4", "listen_address": 19304,
     "model": "m1", "models": ["m1"], "override_model": true}
  ]
}
JSON
engine_start $P4 s3b
CODE=$(post_messages $P4 "$TH_BODY")
echo "  对照组（不声明 thinking_mode）→ HTTP $CODE"
echo "  上游收到的请求体: $(cat "$TMP/s3b.body" 2>/dev/null | head -c 400)"
AUTO_TH=$(jqget 'if .thinking then (.thinking|tostring) else "MISSING" end' "$TMP/s3b.body")
AUTO_EF=$(jqget '.reasoning_effort // "MISSING"' "$TMP/s3b.body")
echo "  上游 thinking = $AUTO_TH ; reasoning_effort = $AUTO_EF"
if [ "$AUTO_TH" = "MISSING" ] && [ "$PASS_TH" != "MISSING" ]; then
  ok "对照组无 thinking 字段，行为与声明 passthrough 明显不同"
else
  bad "对照组与声明组没有体现差异（thinking=${AUTO_TH}）"
fi
if [ "$AUTO_EF" != "MISSING" ]; then
  ok "对照组走 auto 推断 → 上游出现 reasoning_effort=$AUTO_EF"
else
  bad "对照组 auto 推断既无 thinking 也无 reasoning_effort"
fi
echo "  --- 两组请求体对比 ---"
echo "  [passthrough] $(jq -c '{model,max_tokens,thinking,reasoning_effort}' "$TMP/s3a.body" 2>/dev/null)"
echo "  [auto/对照]   $(jq -c '{model,max_tokens,thinking,reasoning_effort}' "$TMP/s3b.body" 2>/dev/null)"
engine_stop; up_stop

# ==========================================================================
hr "4. 额度可以被查到（账号优先，账号没有任何服务）"
UP5=19108; P5=19109
up_start $UP5 "$TMP/s4.body"
cat > "$TMP/s4.json" <<JSON
{
  "auth_token": "$TOK",
  "cache_stats_enabled": true,
  "cache_stats_dir": "$TMP/s4/stats",
  "accounts": [
    {"id": "acc-q", "name": "aq", "api_key": "sk-x",
     "openai_url": "http://127.0.0.1:$UP5/v1", "quota_source": "none"}
  ],
  "entry": {"enabled": true, "listen": true, "port": $P5,
            "accounts": ["acc-q"], "models": ["m1"]},
  "services": []
}
JSON
engine_start $P5 s4
echo "  config 里 services = []（该账号没有任何服务）"
CODE=$(curl -s -m 20 -o "$TMP/s4.quota.json" -w '%{http_code}' \
  -H "Authorization: Bearer $TOK" "http://127.0.0.1:$P5/quota?account=acc-q")
echo "  GET /quota?account=acc-q → HTTP $CODE"
echo "  响应前 200 字符: $(head -c 200 "$TMP/s4.quota.json" 2>/dev/null)"
if grep -q 'account not found' "$TMP/s4.quota.json" 2>/dev/null; then
  bad "仍返回 account not found（账号优先未生效）"
else
  ok "不再返回 account not found（账号优先生效）"
fi
# 对照：不存在的账号仍应报 account not found（确认接口本身在判账号）
curl -s -m 20 -o "$TMP/s4.quota_missing.json" \
  -H "Authorization: Bearer $TOK" "http://127.0.0.1:$P5/quota?account=acc-nonexistent" >/dev/null
if grep -q 'account not found' "$TMP/s4.quota_missing.json" 2>/dev/null; then
  ok "不存在的账号仍返回 account not found（对照，接口确实按账号判定）"
else
  bad "不存在的账号未返回 account not found，对照异常: $(head -c 120 "$TMP/s4.quota_missing.json")"
fi
engine_stop; up_stop

# ==========================================================================
hr "汇总"
echo "  $PASS 项通过 / $FAIL 项失败"
echo "  TMP=$TMP"
[ "$FAIL" -eq 0 ]
