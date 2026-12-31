#!/usr/bin/env bash
# e2e 脚本公共库：统一推导仓库根、准备临时目录、注册清理、记账（✔/✗）、起停假上游。
# 只定义变量与函数，**不替调用方设置 set -e/-u**（由各脚本自己决定）。
#
# 用法约定（每个 e2e 脚本，含 scripts/upgrade-rehearsal.sh）：
#   #!/usr/bin/env bash
#   set -u                                   # 或 set -uo pipefail，脚本自己决定
#   source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
#   e2e_init <tag>                           # 推导 E2E_ROOT / cd / 校验 E2E_BIN / 建临时目录
#   ... 断言一律走 ok / bad ...
#   fake_upstream_start <端口> [参数...]      # 需要假上游时；参数见 fake_upstream.py
#   e2e_finish                               # 打印 RESULT pass=N fail=M，退出码 = fail
#
# 判定契约：脚本自己退出码为 0 **且** 日志里有 `RESULT pass=N fail=M` 且 fail=0。
# run-all.sh 只认这两件事；脚本半路崩掉（没有 RESULT 行）一律算 FAIL。
#
# 环境变量：
#   BIN=<引擎路径>     默认 target/debug/o2a-engine
#   KEEP_TMP=1         结束后保留临时目录（默认清理）
# 可选变量（调用方在 e2e_init 之前设置）：
#   E2E_BIN            覆盖 BIN 的解析结果（彩排用 release 引擎）
#   E2E_BUILD_HINT     找不到 E2E_BIN 时提示的构建命令
#   E2E_ROOT           覆盖仓库根（彩排的 --root）
#   E2E_KEEP_ON_FAIL=1 失败时也保留临时目录（彩排要看引擎日志）

E2E_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
E2E_ROOT="$(cd "$E2E_LIB_DIR/../.." && pwd)"
E2E_FAKE_UPSTREAM="$E2E_LIB_DIR/fake_upstream.py"

E2E_BIN="${BIN:-target/debug/o2a-engine}"
E2E_BUILD_HINT="${E2E_BUILD_HINT:-cargo build -p o2a-engine --offline}"

E2E_TMP=""
E2E_KEEP_TMP="${KEEP_TMP:-0}"
E2E_KEEP_ON_FAIL=0
E2E_PASS=0
E2E_FAIL=0
E2E_UP_PID=""

# ---------------------------------------------------------------- 硬依赖
need_cmd() { # cmd...
  local c
  for c in "$@"; do
    if ! command -v "$c" >/dev/null 2>&1; then
      echo "缺少工具 ${c}（这是本机环境问题，不是引擎问题）" >&2
      exit 2
    fi
  done
}

# ---------------------------------------------------------------- 初始化 / 清理
e2e_init() { # $1 = 临时目录标签 → /tmp/o2a-<tag>.XXXXXX
  local tag="${1:?e2e_init 需要一个临时目录标签}"
  : "${E2E_BIN:=${BIN:-target/debug/o2a-engine}}"
  cd "$E2E_ROOT" || { echo "进不去仓库根：${E2E_ROOT}" >&2; exit 2; }
  # 环境类问题先于引擎问题报出来：缺 nc/curl/python3/jq 时不再伪装成断言失败。
  need_cmd nc curl python3 jq
  if [ ! -x "$E2E_BIN" ]; then
    echo "找不到引擎可执行文件：${E2E_BIN}" >&2
    echo "先构建：${E2E_BUILD_HINT}" >&2
    echo "或指定已有的：BIN=target/release/o2a-engine bash $0" >&2
    exit 2
  fi
  E2E_TMP="$(mktemp -d "/tmp/o2a-${tag}.XXXXXX")" || exit 2
  # Inherited paths or fallback accounts could route isolated tests to live data.
  unset O2A_CONFIG O2A_AUTH O2A_PRICING O2A_PLANS O2A_ROOT DASHSCOPE_API_KEY DASHSCOPE_URL
  unset CACHE_STATS_DIR CACHE_STATS_ENABLED CACHE_STATS_RETENTION_DAYS
  export HOME="$E2E_TMP" NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost
  E2E_PASS=0
  E2E_FAIL=0
  echo "TMP=${E2E_TMP}"
  trap e2e_cleanup EXIT
}

e2e_cleanup() {
  local p
  [ -n "${E2E_UP_PID:-}" ] && kill "$E2E_UP_PID" 2>/dev/null
  # `jobs -p > 文件` 在当前 shell 执行（管道/命令替换会进子 shell，可能看不到作业表）；
  # 兼容那些忘了显式 kill 的引擎进程。
  if [ -n "${E2E_TMP:-}" ] && [ -d "${E2E_TMP:-}" ]; then
    jobs -p > "$E2E_TMP/.jobs" 2>/dev/null || true
    while read -r p; do
      [ -n "$p" ] && kill "$p" 2>/dev/null
    done < "$E2E_TMP/.jobs"
    rm -f "$E2E_TMP/.jobs"
  fi
  if [ "${E2E_KEEP_TMP:-0}" = "1" ]; then return 0; fi
  if [ "${E2E_KEEP_ON_FAIL:-0}" = "1" ] && [ "${E2E_FAIL:-0}" != "0" ]; then return 0; fi
  [ -n "${E2E_TMP:-}" ] && rm -rf "$E2E_TMP"
  return 0
}

# ---------------------------------------------------------------- 端口 / HTTP
wait_port() { # HOST PORT [TRIES]   默认 50 次 × 0.2s = 10s
  local host="$1" port="$2" tries="${3:-50}" i
  for ((i = 0; i < tries; i++)); do
    nc -z "$host" "$port" 2>/dev/null && return 0
    sleep 0.2
  done
  return 1
}

free_port() { # 取一个当前空闲的回环端口
  python3 -c "import socket;s=socket.socket();s.bind(('127.0.0.1',0));print(s.getsockname()[1]);s.close()"
}

code_of() { # URL [curl 参数...]
  local url="$1"; shift
  curl -s -m 5 -o /dev/null -w '%{http_code}' "$url" "$@"
}

# ---------------------------------------------------------------- 记账
ok() { # MSG
  printf '  ✔ %s\n' "$*"
  E2E_PASS=$((E2E_PASS + 1))
}

bad() { # MSG
  printf '  ✗ %s\n' "$*"
  E2E_FAIL=$((E2E_FAIL + 1))
}

hr() { # TITLE
  echo
  echo "================================================================"
  echo "== $1"
  echo "================================================================"
}

e2e_finish() {
  echo
  printf 'RESULT pass=%s fail=%s\n' "$E2E_PASS" "$E2E_FAIL"
  exit "$E2E_FAIL"
}

# ---------------------------------------------------------------- 假上游
fake_upstream_start() { # PORT [fake_upstream.py 参数...]
  local port="${1:?fake_upstream_start 需要端口}"; shift
  python3 "$E2E_FAKE_UPSTREAM" --port "$port" "$@" > "$E2E_TMP/fake_upstream.log" 2>&1 &
  E2E_UP_PID=$!
  wait_port 127.0.0.1 "$port" 25 \
    || echo "  (警告) 假上游未在 127.0.0.1:${port} 监听，见 $E2E_TMP/fake_upstream.log"
}

fake_upstream_stop() {
  [ -n "${E2E_UP_PID:-}" ] || return 0
  kill "$E2E_UP_PID" 2>/dev/null
  wait "$E2E_UP_PID" 2>/dev/null   # 回收，避免 bash 打印 "Terminated" 作业通知
  E2E_UP_PID=""
}
