#!/usr/bin/env bash
# 在临时目录用旧版入口、脱敏凭据、历史记录与本地模拟上游进行升级彩排。
#   默认只生成测试数据，不读取项目根的账号、配置或统计。
#   --root PATH    指定项目根，默认取仓库路径
#   --source PATH  可选脱敏样本目录（含 config.json，禁止使用生产目录）
#   --keep         保留临时测试目录，失败时自动保留
#   BIN=path       指定待测引擎，默认 target/release/o2a-engine
#   ROLLBACK_BIN=path 指定用于回退验证的旧版引擎，默认同版本重启
set -uo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/e2e/lib.sh"

umask 077
sample=""
while [ $# -gt 0 ]; do
  case "$1" in
    --root|--source)
      [ -d "${2:-}" ] || { echo "需要有效目录: $1" >&2; exit 2; }
      location="$(cd "$2" && pwd -P)" || exit 2
      if [ "$1" = "--root" ]; then E2E_ROOT="$location"; else sample="$location"; fi
      shift 2 ;;
    --keep) E2E_KEEP_TMP=1; shift ;;
    -h|--help) sed -n '2,/^set /p' "$0" | sed '/^set /d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "未知参数: $1（--help 查看用法）" >&2; exit 2 ;;
  esac
done

E2E_BIN="${BIN:-$E2E_ROOT/target/release/o2a-engine}"
E2E_BUILD_HINT="cargo build -p o2a-engine --release"
E2E_KEEP_ON_FAIL=1
e2e_init rehearsal
rollback="${ROLLBACK_BIN:-$E2E_BIN}"
[ -x "$rollback" ] || { echo "回退引擎不可用" >&2; exit 2; }
UP_PORT="$(free_port)"
fake_upstream_start "$UP_PORT" --models rehearsal-model --chat-model rehearsal-model --usage 11,3

mkdir -p "$E2E_TMP/cache_stats"
if [ -z "$sample" ]; then
  cat > "$E2E_TMP/config.json" <<'JSON'
{
  "auth_token":"tok-fixture",
  "cache_stats_enabled":true,
  "accounts":[{"id":"acc-1","name":"mock","openai_url":"http://127.0.0.1:1/v1"}],
  "entry":{"enabled":true,"listen":true,"accounts":["acc-1"],"models":["rehearsal-model"]},
  "services":[{"id":"svc-12345678","comment":"legacy","account":"acc-1","model":"rehearsal-model","models":["rehearsal-model"]}]
}
JSON
  echo '{"acc-1":{"type":"api_key","key":"sk-rehearsal-fixture"}}' > "$E2E_TMP/auth.json"
  echo '{"legacy":"svc-12345678"}' > "$E2E_TMP/service_ids.json"
  today="$(date +%Y-%m-%d)"
  echo "{\"timestamp\":\"${today}T00:00:00\",\"service\":\"聚合\",\"service_id\":\"svc-entry\",\"account\":\"acc-1\",\"model\":\"rehearsal-model\",\"input_tokens\":123}" > "$E2E_TMP/cache_stats/$today.jsonl"
else
  [ "$sample" != "$(pwd -P)" ] || { echo "请使用独立脱敏目录" >&2; exit 2; }
  cp "$sample/config.json" "$E2E_TMP/" || exit 2
  for name in auth.json pricing.json plans.json service_ids.json; do
    if [ -f "$sample/$name" ]; then cp "$sample/$name" "$E2E_TMP/" || exit 2; fi
  done
  for file in "$sample"/data/cache_stats/*.jsonl; do
    if [ -f "$file" ]; then cp "$file" "$E2E_TMP/cache_stats/" || exit 2; fi
  done
  if [ -d "$sample/data/cache_stats/summary" ]; then
    cp -R "$sample/data/cache_stats/summary" "$E2E_TMP/cache_stats/" || exit 2
  fi
fi

# ---------------------------------------------------------------- 只改端口、上游与监听地址
ENTRY_PORT="$(free_port)"
SVC_PORTS=""
for _ in $(seq 1 20); do SVC_PORTS="$SVC_PORTS $(free_port)"; done
python3 - "$E2E_TMP/config.json" "$ENTRY_PORT" "$UP_PORT" "$SVC_PORTS" <<'PY' || exit 2
import json, sys
path, entry_port, up_port = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
svc_ports = [int(x) for x in sys.argv[4].split()]
cfg = json.load(open(path))
def local_only(x):
    if isinstance(x, list):
        for item in x:
            local_only(item)
    elif isinstance(x, dict):
        for k, v in x.items():
            if isinstance(v, str) and (v.startswith(("http://", "https://")) or k.endswith("_url")) and v:
                x[k] = f"http://127.0.0.1:{up_port}/v1"
            else:
                local_only(v)
local_only(cfg)
cfg["cache_stats_dir"] = path.rsplit("/", 1)[0] + "/cache_stats"
if isinstance(cfg.get("entry"), dict):
    cfg["entry"]["port"] = entry_port
    cfg["entry"]["listen_host"] = "127.0.0.1"
for i, svc in enumerate(cfg.get("services") or []):
    if svc.get("kind") == "entry":
        svc["listen_address"] = entry_port
    elif i < len(svc_ports):
        svc["listen_address"] = svc_ports[i]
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
ENTRY_ID="$(python3 - "$E2E_TMP/config.json" <<'PY'
import json, sys
cfg = json.load(open(sys.argv[1]))
hit = next((s for s in (cfg.get("services") or [])
            if str(s.get("kind") or "").strip() == "entry"), None)
print(str((hit or {}).get("id") or "").strip() or "svc-entry")
PY
)"
echo "  入口服务 id：${ENTRY_ID}（显示名以引擎 /status 上报为准）"

# 与引擎启动前的配置内容做基线：第 7 步据此判断引擎有没有改写配置文件（与配置形状无关）
cp "$E2E_TMP/config.json" "$E2E_TMP/config.before-engine.json" || exit 2
for name in auth.json service_ids.json; do
  if [ -f "$E2E_TMP/$name" ]; then cp "$E2E_TMP/$name" "$E2E_TMP/$name.before" || exit 2; fi
done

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
"$E2E_BIN" --service "$ENTRY_ID" --config "$E2E_TMP/config.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/engine.log" 2>&1 &
ENGINE_PID=$!
wait_port 127.0.0.1 "$ENTRY_PORT" 60 || true
if nc -z 127.0.0.1 "$ENTRY_PORT" 2>/dev/null; then ok "入口在 $ENTRY_PORT 监听"; else bad "入口未监听"; fi

TOK="$(python3 -c "import json;print(json.load(open('$E2E_TMP/config.json')).get('auth_token',''))")"
AUTH=(-H "Authorization: Bearer $TOK")

echo "== 2. 运行事实 /health /status =="
CODE="$(curl -s "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/health" -o "$E2E_TMP/health.json" -w '%{http_code}')"
[ "$CODE" = "200" ] && ok "/health 200" || bad "/health ${CODE}"
python3 - "$E2E_TMP/health.json" "$ENTRY_PORT" <<'PY' && ok "/health 报出真实端口与模式" || bad "/health 内容不符"
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("mode") == "entry", d
assert int(d.get("port")) == int(sys.argv[2]), d
PY
curl -s "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/status" -o "$E2E_TMP/status.json"
python3 - "$E2E_TMP/status.json" "$ENTRY_ID" <<'PY' && ok "/status 装载计数正常（含上游名字拉取可见性）" || bad "/status 内容不符"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["entry_id"] == sys.argv[2], d
assert d.get("entry_name"), d
assert d["services"] >= 1 and d["names"] >= 1, d
print("    entry_name=%s services=%s names=%s upstream_total=%s upstream_failed=%s"
      % (d.get("entry_name"), d["services"], d["names"], d.get("upstream_total"), d.get("upstream_failed")))
PY
# 记录里的 `service` 就是引擎上报的 entry_name：拿它做第 4 步的期望值，不另立一套口径。
ENTRY_NAME="$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1])).get("entry_name") or "")' "$E2E_TMP/status.json")"
if [ -n "$ENTRY_NAME" ]; then
  ok "/status 上报 entry_name=${ENTRY_NAME}（记录里的 service 以它为准）"
else
  bad "/status 缺 entry_name（无法核对记录里的 service）"
fi

echo "== 3. /v1/models 与一次本地模拟转发 =="
curl -s "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/v1/models" -o "$E2E_TMP/models.json"
MODEL="$(python3 -c "import json;d=json.load(open('$E2E_TMP/models.json'));print(d['data'][0]['id'])" 2>/dev/null)"
[ -n "${MODEL:-}" ] && ok "/v1/models 列出名字：${MODEL}" || bad "/v1/models 为空"
CODE="$(curl -s "${AUTH[@]}" -X POST "http://127.0.0.1:$ENTRY_PORT/v1/chat/completions" \
  -H 'content-type: application/json' \
  -d "{\"model\":\"$MODEL\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}" \
  -o "$E2E_TMP/resp.json" -w '%{http_code}')"
[ "$CODE" = "200" ] && ok "经入口转发 200" || bad "转发 ${CODE}"

echo "== 4. 新引擎写出的记录形态 =="
REC="$(tail -1 "$E2E_TMP/cache_stats/$(date +%Y-%m-%d).jsonl" 2>/dev/null)"
python3 - "$REC" "$ENTRY_ID" "$ENTRY_NAME" <<'PY' && ok "记录：service=${ENTRY_NAME} / service_id=${ENTRY_ID} / 带转发账号 / 无旧字段" || bad "记录形态不符"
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
  curl -s "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/stats?$q" -o "$E2E_TMP/s.json"
  REQ="$(python3 -c "import json;d=json.load(open('$E2E_TMP/s.json'));print(d.get('daily_total',{}).get('requests','?'))" 2>/dev/null)"
  echo "    ?${q} → requests=${REQ}"
  if [ -z "$sample" ] && [ "$q" = "period=day" ]; then
    [ "$REQ" = 2 ] && ok "历史请求与本次转发各计一次" || bad "历史请求计数不一致"
  fi
done
python3 - "$E2E_TMP/s.json" <<'PY' && ok "未知账号如实返回 0" || bad "未知账号口径不对"
import json, sys
d = json.load(open(sys.argv[1]))
assert d["daily_total"]["requests"] == 0, d
PY

echo "== 6. 优雅关闭 =="
kill -TERM "$ENGINE_PID" 2>/dev/null
for _ in $(seq 1 60); do kill -0 "$ENGINE_PID" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$ENGINE_PID" 2>/dev/null; then bad "SIGTERM 后仍在运行"; kill -9 "$ENGINE_PID"; else ok "SIGTERM 后退出"; fi
grep -q "收到 SIGTERM" "$E2E_TMP/engine.log" && ok "日志有优雅关闭记录" || bad "日志缺关闭记录"
ENGINE_PID=""

echo "== 7. 引擎不改写配置（与启动前内容比对，与配置形状无关）=="
# 不再只认顶层 entry 块：新版面板保存后入口会折进 services[]，那个判据必然误报。
# 基线是引擎启动前的那份配置（已由本脚本改好端口/上游/回环），逐字节比对即可。
BEFORE_SHA="$(shasum -a 256 < "$E2E_TMP/config.before-engine.json" | cut -c1-12)"
AFTER_SHA="$(shasum -a 256 < "$E2E_TMP/config.json" | cut -c1-12)"
if cmp -s "$E2E_TMP/config.before-engine.json" "$E2E_TMP/config.json"; then
  ok "配置文件未被改写（内容一致，sha256 ${BEFORE_SHA}…）"
else
  bad "配置文件被改写（启动前 ${BEFORE_SHA}… ≠ 结束时 ${AFTER_SHA}…）"
fi

if [ -z "$sample" ]; then
  echo "== 8. 用原配置重启并核对回退后的账号与历史统计 =="
  "$rollback" --service "$ENTRY_ID" --config "$E2E_TMP/config.before-engine.json" --auth "$E2E_TMP/auth.json" > "$E2E_TMP/rollback.log" 2>&1 &
  pid=$!
  if wait_port 127.0.0.1 "$ENTRY_PORT" 60 &&
      curl -fsS -m 8 "${AUTH[@]}" "http://127.0.0.1:$ENTRY_PORT/stats?period=day&account=acc-1" |
      jq -e '.daily_total.requests == 2' >/dev/null; then
    ok "回退引擎识别旧账号，历史与新增记录共两条"
  else
    bad "回退后无法读取旧账号记录"
  fi
  kill -TERM "$pid" 2>/dev/null
  for _ in $(seq 1 60); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
  if kill -0 "$pid" 2>/dev/null; then
    bad "回退引擎关闭超时"
    kill -9 "$pid" 2>/dev/null
  fi
  wait "$pid" || bad "回退引擎非正常退出"
  if grep -Fq 'sk-rehearsal-fixture' "$E2E_TMP/"*.log; then bad "日志出现凭据"; else ok "日志未发现测试凭据"; fi
fi
for name in auth.json service_ids.json; do
  if [ -f "$E2E_TMP/$name.before" ]; then
    cmp -s "$E2E_TMP/$name.before" "$E2E_TMP/$name" && ok "$name 未改变" || bad "$name 改变"
  fi
done
echo
fake_upstream_stop
if [ "$E2E_KEEP_TMP" = "1" ] || [ "$E2E_FAIL" != "0" ]; then
  echo "（临时目录：${E2E_TMP}；引擎日志：${E2E_TMP}/engine.log）"
else
  echo "（临时目录已清理；要看引擎日志请加 --keep）"
fi
e2e_finish
