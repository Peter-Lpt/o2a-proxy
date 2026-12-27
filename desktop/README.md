# o2a-proxy 桌面客户端

Tauri 2 + Vue 3 + TypeScript。Rust 后端在 `src-tauri/`（托盘、进程管理、统计聚合），前端在 `src/`（主面板 / 悬浮窗 / 图表）。整体说明见仓库根 `README.md`。

## 开发

```bash
pnpm install
pnpm tauri dev          # 前端热更新 + Rust 后端
pnpm dev:dual           # 先起正式版 o2a-desktop.exe，再起开发版，两实例共用配置
```

## 检查与构建

```bash
pnpm build              # vue-tsc --noEmit && vite build
pnpm test:units         # 面板纯逻辑单测（node 直接跑 src/stores/*.test.ts）
cd src-tauri && cargo test --features custom-protocol
```

> 生产构建必须启用 `custom-protocol` feature，否则 `generate_context!` 会把包当成 dev 版去连 `http://localhost:5174`，双击 exe 只会白屏。

## 脚本

| 脚本 | 用途 |
| --- | --- |
| `scripts/build-portable.sh` | 打包绿色版 |
| `scripts/sign-windows.ps1` | Windows 代码签名 |
| `scripts/fix-integrity-label.ps1` | 诊断 / 清除路径上的显式完整性标签（`-Report` 只诊断） |
| `scripts/dev-dual.ps1` | `pnpm dev:dual` 的实现 |

## 排障

托盘图标不显示时，先看程序日志里是否有「托盘图标未出现在通知区域」的告警，再用 `scripts/fix-integrity-label.ps1 -Report` 确认 exe 与所在目录没被外部工具加过 `Mandatory Label\Medium …`——进程完整性低于 explorer 时 `Shell_NotifyIconW` 会静默失效。细节见根 `CHANGELOG.md`。


### Agent 页视觉回归（可选）

先运行 `pnpm build`，再执行 `pnpm test:agent-ui`。需要 Node.js 22+ 和本机 Chrome/Chromium；
macOS 默认使用 Google Chrome，可通过 `CHROME_BIN` 指定可执行文件，
通过 `AGENT_UI_OUTPUT` 指定截图与 JSON 输出目录（默认系统临时目录）。

测试只读本地构建产物，通过随机回环端口和独立浏览器配置使用 45 个合成活跃来源，
覆盖渐进加载、固定时段、模型筛选、列表展开、页面恢复、浅深色与 430/360/320px 窗口。
不启动 Tauri、代理服务或真实 Agent；不查询真实账户或读取真实会话记录。
