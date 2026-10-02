#!/usr/bin/env bash
# 升级彩排：用「真实配置 + 真实统计副本」在新构建上跑一遍完整链路。
#
# 目的：升级前先确认——新引擎能直接吃旧形状的配置（顶层 `entry` 块，不要求先保存）、
#      服务与模型列表正常、经入口转发成功、写出的记录是新形态、`/stats` 口径正确、
#      能优雅关闭，而且**不会改写你的 config.json**。
#
# 安全性：全程只用空闲端口，且启动前断言这些端口确实空闲（绝不碰 11010/11011 等生产端口）；
#        上游地址被改成本地假上游，不会真的调用外部 API；统计目录是副本；
#        所有服务（含入口）的 listen_host 一律强制为 127.0.0.1 —— 真实 auth_token 与真实
#        账号密钥只会出现在回环地址上，绝不用随机端口对外监听。
#
# 用法：
#   scripts/upgrade-rehearsal.sh [--root <项目根>] [--keep]
#     --root PATH  项目根（默认：脚本所在目录的上一级）
#     --keep       结束后保留临时目录（失败时一律保留现场，否则引擎日志就没法看了）
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
KEEP="${KEEP_TMP:-0}"
while [ $# -gt 0 ]; do
  case "$1" in
    --root) ROOT="${2:-}"; shift 2 ;;
    --keep) KEEP=1; shift ;;
    -h|--help) sed -n '2,/^set /p' "$0" | sed '/^set /d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "未知参数: $1（--help 查看用法）" >&2; exit 2 ;;
  esac
done

BIN="$ROOT/target/release/o2a-engine"
[ -x "$BIN" ] || { echo "找不到 release 引擎：$BIN" >&2
  echo "先构建：cargo build -p o2a-engine --release" >&2; exit 2; }
[ -f "$ROOT/config.json" ] || { echo "项目根里没有 config.json：$ROOT" >&2; exit 2; }

TMP="$(mktemp -d /tmp/o2a-rehearsal.XXXXXX)"
pass=0; fail=0
ok()  { echo "  ✔ $*"; pass=$((pass + 1)); }
bad() { echo "  ✗ $*"; fail=$((fail + 1)); }
freeport() { python3 -c "import socket;s=socket.socket();s.bind(('127.0.0.1',0));print(s.getsockname()[1]);s.close()"; }

cleanup() {
  [ -n "${ENGINE_PID:-}" ] && kill "$ENGINE_PID" 2>/dev/null
  [ -n "${UP_PID:-}" ] && kill "$UP_PID" 2>/dev/null
  # 失败时保留现场（引擎日志是排障的唯一线索）；只有通过且没要求 --keep 才清理。
  # 此前从不清理也不认 --keep：每跑一次都在 /tmp 留一份 o2a-rehearsal.*。
  if [ "$KEEP" = "1" ] || [ "${fail:-0}" != "0" ]; then
    return 0
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

# ---------------------------------------------------------------- 假上游
UP_PORT="$(freeport)"
cat > "$TMP/up.py" <<PY
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"data": [{"id": "rehearsal-model"}]}).encode()
        self.send_response(200); self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_POST(self):
        n = int(self.headers.get("content-length", 0)); self.rfile.read(n)
        body = json.dumps({"id": "c1", "object": "chat.completion", "model": "rehearsal-model",
          "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
          "usage": {"prompt_tokens": 11, "completion_tokens": 3}}).encode()
        self.send_response(200); self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self, *a): pass
ThreadingHTTPServer(("127.0.0.1", $UP_PORT), H).serve_forever()
PY
python3 "$TMP/up.py" & UP_PID=$!
sleep 0.5

# ---------------------------------------------------------------- 复制真实文件
cp "$ROOT/config.json" "$TMP/config.json"
cp "$ROOT/auth.json" "$TMP/auth.json" 2>/dev/null
[ -f "$ROOT/pricing.json" ] && cp "$ROOT/pricing.json" "$TMP/pricing.json"
# plans.json 与 pricing.json 同目录、同属读取端依赖（订阅计划链路），漏掉它这条链路就没被覆盖
[ -f "$ROOT/plans.json" ] && cp "$ROOT/plans.json" "$TMP/plans.json"
[ -f "$ROOT/service_ids.json" ] && cp "$ROOT/service_ids.json" "$TMP/service_ids.json"
mkdir -p "$TMP/cache_stats"
cp "$ROOT"/data/cache_stats/*.jsonl "$TMP/cache_stats/" 2>/dev/null
cp -R "$ROOT/data/cache_stats/summary" "$TMP/cache_stats/summary" 2>/dev/null

# ---------------------------------------------------------------- 只改端口、上游与监听地址
ENTRY_PORT="$(freeport)"
SVC_PORTS=""
for _ in $(seq 1 20); do SVC_PORTS="$SVC_PORTS $(freeport)"; done
python3 - "$TMP/config.json" "$ENTRY_PORT" "$UP_PORT" "$SVC_PORTS" <<'PY'
import json, sys
path, entry_port, up_port = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
svc_ports = [int(x) for x in sys.argv[4].split()]
cfg = json.load(open(path))
cfg["cache_stats_dir"] = path.rsplit("/", 1)[0] + "/cache_stats"
if isinstance(cfg.get("entry"), dict):
    cfg["entry"]["port"] = entry_port
    cfg["entry"]["listen_host"] = "127.0.0.1"  # 真实 auth_token 只留在回环上
for i, svc in enumerate(cfg.get("services") or []):
    if i < len(svc_ports):
        svc["listen_address"] = svc_ports[i]
    # 安全：彩排带着真实 auth_token 与真实账号密钥，监听地址一律钉回环，
    # 否则用户配置里的非回环 listen_host 会让彩排在随机端口上对外提供服务。
    svc["listen_host"] = "127.0.0.1"
for acc in cfg.get("accounts") or []:
    if acc.get("openai_url"):
        acc["openai_url"] = f"http://127.0.0.1:{up_port}/v1"
    if acc.get("anthropic_url"):
        acc["anthropic_url"] = f"http://127.0.0.1:{up_port}"
json.dump(cfg, open(path, "w"), ensure_ascii=False, indent=2)
print("  入口端口:", entry_port, "服务端口:", [s.get("listen_address") for s in cfg.get("services") or []])
print("  listen_host 已全部强制为 127.0.0.1（仅本机可达）")
PY

# 入口**服务 id**随用户配置变化：新版形状取 services[] 里 kind=entry 那条，旧形状用引擎的固定 id。
# 显示名不在这里猜 —— 它以引擎 /status 上报的 entry_name 为准（见第 2 步）：显示名有一条
# 「comment → model → mode」的兜底链，脚本自己再实现一遍迟早与引擎不同口径而误报失败。
ENTRY_ID="$(python3 - "$TMP/config.json" <<'PY'
import json, sys
cfg = json.load(open(sys.argv[1]))
hit = next((s for s in (cfg.get("services") or [])
            if str(s.get("kind") or "").strip() == "entry"), None)
print(str((hit or {}).get("id") or "").strip() or "svc-entry")
PY
)"
echo "  入口服务 id：${ENTRY_ID}（显示名以引擎 /status 上报为准）"

# 与引擎启动前的配置内容做基线：第 7 步据此判断引擎有没有改写配置文件（与配置形状无关）
cp "$TMP/config.json" "$TMP/config.before-engine.json"

# 自我保护：断言要用的端口确实空闲，且绝不与常见生产端口重合
python3 - "$ENTRY_PORT" $SVC_PORTS <<'PY' || { echo "端口校验失败，放弃彩排" >&2; exit 2; }
import socket, sys
ports = [int(p) for p in sys.argv[1:]]
for p in ports:
    if p in (11010, 11011, 11012):
        raise SystemExit(f"拒绝使用疑似生产端口 {p}")
    s = socket.socket()
    try:
        s.bind(("127.0.0.1", p))
    except OSError as e:
        raise SystemExit(f"端口 {p} 不可用：{e}")
    finally:
        s.close()
PY

# ---------------------------------------------------------------- 彩排
echo "== 1. 新引擎按旧配置形状启动（引擎先升级、面板尚未保存）=="
"$BIN" --service "$ENTRY_ID" --config "$TMP/config.json" --auth "$TMP/auth.json" > "$TMP/engine.log" 2>&1 &
ENGINE_PID=$!
for _ in $(seq 1 60); do nc -z 127.0.0.1 "$ENTRY_PORT" 2>/dev/null && break; sleep 0.2; done
if nc -z 127.0.0.1 "$ENTRY_PORT" 2>/dev/null; then ok "入口在 $ENTRY_PORT 监听"; else bad "入口未监听"; fi

TOK="$(python3 -c "import json;print(json.load(open('$TMP/config.json')).get('auth_token',''))")"
AUTH=(-H "Authorization: Bearer $TOK")

echo "== 2. 运行事实 /health /status =="
CODE="$(curl -s "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/health" -o "$TMP/health.json" -w '%{http_code}')"
[ "$CODE" = "200" ] && ok "/health 200" || bad "/health ${CODE}"
python3 - "$TMP/health.json" "$ENTRY_PORT" <<'PY' && ok "/health 报出真实端口与模式" || bad "/health 内容不符"
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("mode") == "entry", d
assert int(d.get("port")) == int(sys.argv[2]), d
PY
curl -s "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/status" -o "$TMP/status.json"
python3 - "$TMP/status.json" "$ENTRY_ID" <<'PY' && ok "/status 装载计数正常（含上游名字拉取可见性）" || bad "/status 内容不符"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["entry_id"] == sys.argv[2], d
assert d.get("entry_name"), d
assert d["services"] >= 1 and d["names"] >= 1, d
print("    entry_name=%s services=%s names=%s upstream_total=%s upstream_failed=%s"
      % (d.get("entry_name"), d["services"], d["names"], d.get("upstream_total"), d.get("upstream_failed")))
PY
# 记录里的 `service` 就是引擎上报的 entry_name：拿它做第 4 步的期望值，不另立一套口径。
ENTRY_NAME="$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1])).get("entry_name") or "")' "$TMP/status.json")"
[ -n "$ENTRY_NAME" ] || bad "/status 缺 entry_name（无法核对记录里的 service）"

echo "== 3. /v1/models 与一次真实转发 =="
curl -s "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/v1/models" -o "$TMP/models.json"
MODEL="$(python3 -c "import json;d=json.load(open('$TMP/models.json'));print(d['data'][0]['id'])" 2>/dev/null)"
[ -n "${MODEL:-}" ] && ok "/v1/models 列出名字：${MODEL}" || bad "/v1/models 为空"
CODE="$(curl -s "${AUTH[@]}" -X POST "http://127.0.0.1:$ENTRY_PORT/v1/chat/completions" \
  -H 'content-type: application/json' \
  -d "{\"model\":\"$MODEL\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}" \
  -o "$TMP/resp.json" -w '%{http_code}')"
[ "$CODE" = "200" ] && ok "经入口转发 200" || bad "转发 ${CODE}"

echo "== 4. 新引擎写出的记录形态 =="
REC="$(tail -1 "$TMP/cache_stats/$(date +%Y-%m-%d).jsonl" 2>/dev/null)"
python3 - "$REC" "$ENTRY_ID" "$ENTRY_NAME" <<'PY' && ok "记录：service=${ENTRY_NAME} / service_id=${ENTRY_ID} / 带真实账号 / 无旧字段" || bad "记录形态不符"
import json, sys
line = sys.argv[1] if len(sys.argv) > 1 else ""
assert line.strip(), "没有新记录"
r = json.loads(line)
assert r["service"] == sys.argv[3] and r["service_id"] == sys.argv[2], r
assert r.get("account"), r
assert not any(k in r for k in ("via", "entry", "entry_id", "member_kind", "requested_model")), r
print("   ", json.dumps({k: r[k] for k in ("service", "service_id", "account", "model") if k in r}, ensure_ascii=False))
PY

echo "== 5. 入口 /stats（含账号口径）=="
for q in "period=day" "period=day&account=acc-none"; do
  curl -s "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/stats?$q" -o "$TMP/s.json"
  REQ="$(python3 -c "import json;d=json.load(open('$TMP/s.json'));print(d.get('daily_total',{}).get('requests','?'))" 2>/dev/null)"
  echo "    ?${q} → requests=${REQ}"
done
python3 - "$TMP/s.json" <<'PY' && ok "未知账号如实返回 0" || bad "未知账号口径不对"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["daily_total"]["requests"] == 0, d
PY

echo "== 6. 优雅关闭 =="
kill -TERM "$ENGINE_PID" 2>/dev/null
for _ in $(seq 1 60); do kill -0 "$ENGINE_PID" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$ENGINE_PID" 2>/dev/null; then bad "SIGTERM 后仍在运行"; kill -9 "$ENGINE_PID"; else ok "SIGTERM 后退出"; fi
grep -q "收到 SIGTERM" "$TMP/engine.log" && ok "日志有优雅关闭记录" || bad "日志缺关闭记录"
ENGINE_PID=""

echo "== 7. 引擎不改写配置（与启动前内容比对，与配置形状无关）=="
# 不再只认顶层 entry 块：新版面板保存后入口会折进 services[]，那个判据必然误报。
# 基线是引擎启动前的那份配置（已由本脚本改好端口/上游/回环），逐字节比对即可。
BEFORE_SHA="$(shasum -a 256 < "$TMP/config.before-engine.json" | cut -c1-12)"
AFTER_SHA="$(shasum -a 256 < "$TMP/config.json" | cut -c1-12)"
if cmp -s "$TMP/config.before-engine.json" "$TMP/config.json"; then
  ok "配置文件未被改写（内容一致，sha256 ${BEFORE_SHA}…）"
else
  bad "配置文件被改写（启动前 ${BEFORE_SHA}… ≠ 结束时 ${AFTER_SHA}…）"
fi

echo
echo "== 汇总：✔ ${pass} 项通过 / ✗ ${fail} 项失败 =="
if [ "$KEEP" = "1" ] || [ "$fail" != "0" ]; then
  echo "（临时目录：${TMP}；引擎日志：${TMP}/engine.log）"
else
  echo "（临时目录已清理；要看引擎日志请加 --keep）"
fi
[ "$fail" = "0" ] || exit 1
