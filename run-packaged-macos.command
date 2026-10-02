#!/bin/bash
# o2a-proxy 打包版启动器（macOS）
#
# 作用：让打包好的 o2a-proxy.app 使用「项目目录」里的 config.json / auth.json /
#       logs/ / cache_stats，行为与 debug 启动（pnpm tauri dev）完全一致。
#       原理：桌面端所有路径都由「引擎根目录」派生，这里用 O2A_ROOT 把它指回项目根
#       （O2A_ENGINE 指到 .app 内自带的引擎二进制）。
#
# 用法：Finder 里双击本文件；或命令行
#       ./run-packaged-macos.command [--foreground] [--app <路径>] [--root <路径>] [--dry-run]
#   --foreground  前台运行（终端实时打印桌面端与引擎输出，Ctrl+C 退出）
#   --app PATH    指定 .app 路径（默认自动查找构建产物 / /Applications）
#   --root PATH   指定项目根（默认 = 本脚本所在目录）
#   --dry-run     只打印解析出来的路径与启动命令，不真的启动
#
# 环境变量为什么必须显式传：macOS 的 `open` 由 LaunchServices 启动 app，
# 不会继承当前 shell 的环境（实测），所以这里用 `open --env` 逐个传入；
# 老系统不支持 --env 时退化为直接后台启动二进制（同样带全环境）。

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${O2A_ROOT:-$HERE}"
FOREGROUND=0
DRY_RUN=0
APP_OVERRIDE=""

while [ $# -gt 0 ]; do
  case "$1" in
    --foreground|-f) FOREGROUND=1; shift ;;
    --dry-run|-n) DRY_RUN=1; shift ;;
    --app)  APP_OVERRIDE="${2:-}"; shift 2 ;;
    --root) ROOT="${2:-}"; shift 2 ;;
    -h|--help) sed -n '2,/^set /p' "$0" | sed '/^set /d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "未知参数: $1（--help 查看用法）" >&2; exit 2 ;;
  esac
done

die() { echo " $*" >&2; exit 1; }

# ---------- 1. 定位 .app ----------
APP=""
if [ -n "$APP_OVERRIDE" ]; then
  # 显式指定的路径就用它：不存在直接报错，绝不静默改用别的候选（用户会拿到意料外的实例）
  [ -d "$APP_OVERRIDE" ] || die "--app 指定的路径不存在：$APP_OVERRIDE"
  APP="$APP_OVERRIDE"
else
  for c in "$HERE/desktop/src-tauri/target/release/bundle/macos/o2a-proxy.app" \
           "/Applications/o2a-proxy.app" \
           "$HOME/Applications/o2a-proxy.app"; do
    [ -d "$c" ] && { APP="$c"; break; }
  done
fi
[ -n "$APP" ] || die "找不到 o2a-proxy.app。
  先打包：cd desktop && pnpm tauri build
  或用 --app /path/to/o2a-proxy.app 指定。"

BIN="$APP/Contents/MacOS/o2a-desktop"
[ -x "$BIN" ] || die "$APP 结构异常：缺少 $BIN"

# ---------- 2. 校验项目根 ----------
[ -f "$ROOT/config.json" ] || die "项目根里没有 config.json：$ROOT
  o2a-proxy 用它来判定引擎根目录；先用 --root 指定正确路径。"

# ---------- 3. 定位引擎二进制 ----------
ENGINE="$APP/Contents/Resources/o2a-engine"
[ -x "$ENGINE" ] || ENGINE="$ROOT/target/release/o2a-engine"
[ -x "$ENGINE" ] || die "找不到 o2a-engine 引擎二进制。
  重新打包（cd desktop && pnpm tauri build），或先 cargo build -p o2a-engine --release。"

# ---------- 4. 提示已运行的同款实例 ----------
RUNNING="$(pgrep -f "$BIN" 2>/dev/null || true)"
if [ -n "$RUNNING" ]; then
  echo "打包版已在运行（pid: $(echo "$RUNNING" | tr '\n' ' ')）。"
  echo "已运行的实例不会采用新的环境变量，需要先退出再启动。"
  if [ "$DRY_RUN" = "1" ]; then
    echo "[dry-run] 只列出以上实例，不执行退出动作（不会 pkill）。"
  elif [ -t 0 ]; then
    printf "退出它并重新启动？[y/N] "
    read -r ans
    case "$ans" in
      y|Y|yes|YES) pkill -f "$BIN" 2>/dev/null; sleep 1 ;;
      *) echo "已取消。"; exit 0 ;;
    esac
  else
    die "请先从托盘菜单退出，或手动 pkill。"
  fi
fi

if pgrep -f "target/debug/o2a-desktop" >/dev/null 2>&1; then
  echo "⚠ 检测到 debug 实例仍在运行：两边共用同一份 config.json 与日志，"
  echo "  同一个服务的端口只能由一边启动，请只在一侧点「启动」。"
fi

# ---------- 5. 生效路径（与 debug 一致） ----------
export O2A_ROOT="$ROOT"
export O2A_ENGINE="$ENGINE"
# 需要 debug 级引擎日志时取消下一行注释
# export RUST_LOG=debug

CONFIG="${O2A_CONFIG:-$ROOT/config.json}"
echo "启动 o2a-proxy（打包版）"
echo "  app      : $APP"
echo "  config   : $CONFIG"
echo "  auth     : ${O2A_AUTH:-$(dirname "$CONFIG")/auth.json}"
echo "  logs     : $ROOT/logs"
echo "  stats    : 由 config.json 的 cache_stats_dir 决定（默认 $ROOT/data/cache_stats）"
echo "  engine   : $ENGINE"

# ---------- 6. 启动 ----------
if [ "$FOREGROUND" = "1" ]; then
  [ "$DRY_RUN" = "1" ] && { echo "[dry-run] 前台启动：$BIN"; exit 0; }
  exec "$BIN"
fi

# `open` 不会继承当前环境，必须用 --env 显式传入（否则 app 找不到项目根与引擎，
# 面板会显示成空配置）。支持性现场探测，老系统退化为直接后台启动。
OPEN_ARGS=(--env "O2A_ROOT=$ROOT" --env "O2A_ENGINE=$ENGINE")
[ -n "${O2A_CONFIG:-}" ] && OPEN_ARGS+=(--env "O2A_CONFIG=$O2A_CONFIG")
[ -n "${O2A_AUTH:-}" ] && OPEN_ARGS+=(--env "O2A_AUTH=$O2A_AUTH")
[ -n "${RUST_LOG:-}" ] && OPEN_ARGS+=(--env "RUST_LOG=$RUST_LOG")
# 注意：脚本开了 pipefail，而 `open --help` 自身返回非零（未识别的选项），
# 直接放进 if 管道会被它的状态带成"不支持"。先把输出取下来再判断。
OPEN_HELP="$(open --help 2>&1 || true)"
if printf '%s' "$OPEN_HELP" | grep -q -- "--env"; then
  if [ "$DRY_RUN" = "1" ]; then
    echo "[dry-run] open ${OPEN_ARGS[*]} $APP"
    exit 0
  fi
  open "${OPEN_ARGS[@]}" "$APP" || die "open 失败"
  echo "已拉起（环境已显式传入），托盘/菜单栏可见；本终端窗口可关闭。"
else
  if [ "$DRY_RUN" = "1" ]; then
    echo "[dry-run] 该系统 open 不支持 --env，将直接后台启动：$BIN"
    exit 0
  fi
  echo "该系统 open 不支持 --env，改为直接后台启动（环境同样带入）"
  nohup "$BIN" >/dev/null 2>&1 &
  disown 2>/dev/null || true
  echo "已拉起，托盘/菜单栏可见；本终端窗口可关闭。"
fi