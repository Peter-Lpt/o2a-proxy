# o2a-proxy

Anthropic → OpenAI 协议转换代理：把 Claude Code / Claude Desktop 发出的 Anthropic Messages API 请求转换为 OpenAI 兼容格式，转发给 DashScope、DeepSeek、Kimi 等国内模型服务；同时支持 OpenAI Responses → Chat Completions 的透传（codex 模式，可接 Codex 类客户端）、Anthropic 原生透传（direct 模式，直连 Anthropic 协议端点）与通用图片 / 视频 / 语音模型适配（OpenAI Images / Videos / Audio 入口，可转 DashScope 原生协议）。

## 特性

- **协议转换**：Anthropic Messages API → OpenAI Chat Completions；OpenAI Responses → Chat（codex 模式）；Anthropic 原生透传（direct 模式）
- **流式响应**：完整支持 SSE 流式输出，thinking / tool_calls / usage 逐段透传
- **Rust 引擎**：tokio + axum 单进程多端口、连接池复用、客户端断连即取消上游；单二进制发行，无 Python 运行时依赖
- **多服务配置**：`config.json` 支持任意数量服务，每服务独立端口、独立启停
- **多账号管理**：账号（API Key + OpenAI/Anthropic 端点）与服务分离，多服务可复用同一账号，账号级统计聚合
- **费用与缓存统计**：JSONL 原始记录 + 小时聚合，命中率 / 覆盖率 / 费用估算
- **桌面客户端**（`desktop/`）：托盘图标 + 右键菜单、悬浮看板、统计图表、配置管理、模型列表联想、深/浅/跟随系统主题、全局快捷键（Ctrl+Alt+O 面板 / Ctrl+Alt+F 悬浮窗），跨平台（Windows / macOS / Linux）
- **显式协议声明**：服务配置 `api` 字段声明入口协议（chat / responses / anthropic），消除自动识别误判
- **图片生成**：`api: openai-images` 暴露 `POST /v1/images/generations`（OpenAI Images 兼容），上游可选 OpenAI Images 透传或转 DashScope 原生 multimodal-generation（qwen-image-3.0 等）
- **视频生成**：`api: openai-videos` 暴露 `POST /v1/videos` + `GET /v1/videos/{id}[/content]`，上游可选 OpenAI Videos 透传或转 DashScope 异步视频任务
- **语音合成 / 识别**：`api: openai-audio` 暴露 `POST /v1/audio/speech` 与 `POST /v1/audio/transcriptions`，上游可选 OpenAI Audio 透传或转 DashScope TTS / ASR

## 架构

```mermaid
flowchart LR
    subgraph Client["客户端"]
        CC["Claude Code / Claude Desktop"]
        CX["Codex 类客户端"]
    end
    subgraph Proxy["o2a-proxy（本机）"]
        DESK["desktop/ 桌面客户端<br/>Tauri 2 + Vue 3"]
        ENGINE["o2a-engine（Rust 二进制）<br/>tokio + axum"]
        CORE["crates/ 核心库<br/>o2a-config / o2a-convert / o2a-stats<br/>o2a-quota / o2a-pricing"]
        STATS[("cache_stats/<br/>JSONL + 小时聚合")]
    end
    subgraph Upstream["上游模型服务"]
        DS["DashScope / DeepSeek / Kimi 等<br/>OpenAI 兼容 API"]
    end
    CC -- "Anthropic Messages" --> ENGINE
    CX -- "OpenAI Responses" --> ENGINE
    ENGINE -- "协议转换 / 配置 / 统计" --> CORE
    ENGINE -- "Chat Completions" --> DS
    DESK -- "启停 / 统计 / 配置" --> ENGINE
    DESK -- "读取统计文件" --> STATS
    ENGINE -- "写入统计" --> STATS
```

### 组件说明

| 组件 | 说明 |
|---|---|
| `engine/` | **引擎二进制 `o2a-engine`**：单进程 tokio 事件循环承载所有服务端口，reqwest 连接池复用上游连接，客户端断开立即取消上游 |
| `crates/o2a-convert` | **协议转换**：Anthropic ↔ OpenAI Chat / Responses 互转、整包透传、思考深度映射、流式翻译器 |
| `crates/o2a-config` | **配置模型**：账号/服务体系、config.json / auth.json 加载与旧格式迁移、路径解析、`retry` / `proxy` 块解析 |
| `crates/o2a-retry` | **上游重试**：厂商无关的判定/退避/重放核心 + 千问 429 判据表（按需注入） |
| `crates/o2a-stats` | **缓存统计**：JSONL 记录 + 小时聚合 + 计费重放 + 账号归并 |
| `crates/o2a-quota` | **订阅额度**：适配器注册表（codex / openrouter / opencode-go / zai / local 等 8 个） |
| `crates/o2a-pricing` | **定价**：定价目录解析与费用计算（与桌面端共享同一实现，golden 对齐） |
| `desktop/` | Tauri 2 + Vue 3 桌面客户端：托盘启停、悬浮看板、统计面板、配置编辑器、模型列表联想 |
| `cache_stats/` | 统计数据：`YYYY-MM-DD.jsonl`（原始记录）+ `summary/<服务>/YYYY-MM-DD.json`（小时聚合） |
| `pricing.json` | 模型定价数据，用于费用估算（支持按账号覆盖，见下文） |
| `auth.json` | API Key 独立存放（可选） |

## 安装

桌面用户可先阅读[安装、升级和故障恢复指南](docs/desktop-guide.md)。

### 1. 代理引擎（Rust 二进制，无运行时依赖）

```bash
cargo build -p o2a-engine --release
cp config.example.json config.json
cp auth.example.json auth.json   # API Key 放这里，config.json 不存 Key
# 编辑 auth.json 填入各账号 API Key；编辑 config.json 填账号端点与服务
./target/release/o2a-engine
```

也可以使用环境变量兜底（无 `config.json` 时，单服务）：

```bash
export DASHSCOPE_API_KEY=sk-xxx
export DASHSCOPE_URL=https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions
export PROXY_PORT=11011
./target/release/o2a-engine
```

### 2. 桌面客户端（推荐）

前置：Node.js 18+、pnpm、Rust 工具链；Windows 另需 VS Build Tools（C++）与 WebView2（Win10 20H2+ 自带）。

```bash
cd desktop
pnpm install
pnpm tauri dev      # 开发运行（托盘在系统托盘区）
pnpm tauri build    # 打包（Windows NSIS/MSI、macOS dmg）
```

> **同时运行两个实例**：已移除单实例限制，可同时启动正式版 `o2a-desktop.exe` 与开发版 `pnpm tauri dev`，方便一边使用一边改代码。在 `desktop/` 下执行 `pnpm dev:dual` 可一键先启动正式版、再启动开发版。两个实例共用同一份 `config.json` / 统计数据，代理端口也相同，实际使用时只让其中一个实例启动代理，避免端口冲突。

> **直接用 cargo 构建桌面端**：必须带 `--features custom-protocol`，否则 tauri 的 `build.rs` 会把构建当成开发构建，`generate_context!` 去加载 devUrl（`http://localhost:5174`），双击 exe 只有空白页。即 `cd desktop/src-tauri && cargo build --release --features custom-protocol`。用 `pnpm tauri build` 无需关心（自动带上）。
>
> **桌面端排障日志**：`o2a-desktop.log` 写在 exe 同目录（可用 `O2A_LOG_FILE` 指定路径），级别用 `O2A_LOG` 控制：`off`/`error`/`warn`/`info`（默认）/`debug`/`trace`。窗口/WebView 创建失败、全局快捷键注册失败都会落在这里——release 版没有控制台，这是唯一的排查入口。

客户端自动定位项目根目录，并 spawn `o2a-engine` 二进制（解析顺序：`O2A_ENGINE` 环境变量 > 项目根 > 桌面端可执行文件同目录 > 打包资源目录）；找不到二进制时启动服务会报错（「未找到 o2a-engine 引擎二进制」），没有回退引擎。

### 3. 配置 Claude Code

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:11011
export ANTHROPIC_AUTH_TOKEN=your-auth-token
```

或写入 `~/.claude/settings.json`：

```json
{
  "env": {
    "ANTHROPIC_BASE_URL": "http://127.0.0.1:11011",
    "ANTHROPIC_AUTH_TOKEN": "your-auth-token"
  }
}
```

## 配置说明

### 统一位置（配置 / 密钥 / 定价 / 套餐 / 统计 / 日志）

**默认位置**：六类文件都从**同一个目录**（统一位置）派生，Windows/macOS 一致。开发态 = 项目根；
打包版双击启动 = 系统用户配置目录（Windows `%APPDATA%\com.o2aproxy.desktop\`，macOS `~/Library/Application Support/com.o2aproxy.desktop/`），避免写进 `.app` 包内。

| 文件 | 位置 |
|---|---|
| `config.json` | `<统一位置>/config.json` |
| `auth.json` | 跟随 `config.json` 同目录 |
| `pricing.json` / `plans.json` | `<统一位置>/pricing.json`、`<统一位置>/plans.json` |
| `cache_stats/` | `<统一位置>/data/cache_stats`（配置里写了 `cache_stats_dir` 则以它为准：绝对路径直接用，相对路径基于统一位置） |
| `logs/` | `<统一位置>/logs`（每个服务一份 `proxy_<名字>.log`，追加写；**启动时若超过 5 MB 会轮转一代**为 `.log.1`，不会无限增长） |

**在面板里设置**：「配置」页 →「统一位置」卡片，填一个目录（也可填 `config.json` 文件路径，取其所在目录）→「应用位置」。
该设置写入系统用户配置目录的 `settings.json`（`root` 字段），**配置立即重新加载**；运行中的服务需重启后按新位置读写，
旧位置的统计与日志文件**不会自动迁移**。卡片下方实时列出六类文件当前的实际生效路径。

**环境变量**（优先级高于面板设置）：

| 方式 | 说明 |
|---|---|
| `O2A_ROOT` | **整体覆盖**统一位置（六类全部跟随）；设置后卡片不可编辑 |
| `O2A_CONFIG` / `O2A_AUTH` | 只覆盖 config / auth（指向目录时取目录下同名文件；`O2A_AUTH` 未设时跟随 config 同目录） |
| `O2A_PRICING` / `O2A_PLANS` | 只覆盖定价 / 套餐 |
| `CACHE_STATS_DIR` | 只覆盖统计目录 |
| `o2a-engine --config <路径|目录> [--auth <路径|目录>]` | 命令行指定（等价于写入 `O2A_CONFIG` / `O2A_AUTH`） |

示例（把整套数据放到独立目录）：

```bash
# 桌面端 / 引擎通用：一处覆盖，六类文件全部落到 /etc/o2a-proxy
export O2A_ROOT=/etc/o2a-proxy
o2a-engine                      # 读 /etc/o2a-proxy/config.json
```

> 桌面端启动代理子进程时会把生效位置（`O2A_CONFIG` / `O2A_AUTH` / `O2A_PRICING` / `O2A_PLANS` / `CACHE_STATS_DIR`）
> 显式传给引擎，并把子进程 cwd 设为统一位置，保证两端读写完全一致。

```json
{
  "auth_token": "your-auth-token",
  "cache_stats_enabled": true,
  "cache_stats_dir": "data/cache_stats",
  "cache_stats_retention_days": 30,
  "accounts": [
    {
      "id": "acc-1",
      "name": "DashScope",
      "openai_url": "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions",
      "anthropic_url": ""
    }
  ],
  "services": [
    {
      "comment": "dashscope",
      "account": "acc-1",
      "client": "anthropic",
      "model": "qwen-plus",
      "override_model": true,
      "listen_address": 11011
    }
  ]
}
```

> **Key 默认不写入 `config.json`**：账号 API Key 放在 `auth.json`（见下文）。`accounts[].api_key` 仅作为旧配置兼容保留，新配置不写。

| 字段 | 说明 |
|---|---|
| `auth_token` | 认证令牌（可选，建议生产启用） |
| `cache_stats_enabled` | 是否记录缓存统计 |
| `cache_stats_dir` | 统计目录；**留空默认 `<项目根>/data/cache_stats`**（应用所在位置的相对目录），显式填写时相对路径基于项目根解析 |
| `cache_stats_retention_days` | 统计保留天数；**`0`（或负数）= 保留全部**，不做保留期清理（面板输入框允许填 0） |
| `accounts[].id` | 账号唯一 id（服务引用它，自动生成不可改） |
| `accounts[].name` | 账号显示名 |
| `accounts[].api_key` | 账号 API Key（**旧配置兼容字段，新配置默认不写**，改放 `auth.json`） |
| `accounts[].openai_url` | OpenAI 兼容端点（**base 或完整 chat/completions 地址均可**：`https://api.deepseek.com`、`…/v1`、`…/chat/completions` 都会归一化为完整 chat/completions 地址） |
| `accounts[].anthropic_url` | Anthropic 兼容端点（如 `https://api.anthropic.com/v1/messages`，可留空） |
| `accounts[].image_url` | **图片生成端点**（可选）：填完整 URL（DashScope 原生用 `…/api/v1/services/aigc/multimodal-generation/generation`）；留空则由 `openai_url` 推导（把 `/chat/completions` 换成 `/images/generations`，`/v1` base 自动补后缀）。只配置图片端点的账号也可以使用（不需要文本端点） |
| `accounts[].video_url` | **视频生成端点**（可选）：OpenAI 兼容填 `.../v1/videos`；DashScope 原生填 `.../api/v1/services/aigc/video-generation/video-synthesis`；留空由 `openai_url` 推导 `/videos` |
| `accounts[].speech_url` | **语音合成（TTS）端点**（可选）：OpenAI 兼容填 `.../v1/audio/speech`；DashScope 原生填 `.../api/v1/services/audio/tts/SpeechSynthesizer`（或模型对应的 multimodal-generation 地址）；留空由 `openai_url` 推导 `/audio/speech` |
| `accounts[].transcription_url` | **语音识别（ASR）端点**（可选）：OpenAI 兼容填 `.../v1/audio/transcriptions`；DashScope 原生填 `.../api/v1/services/aigc/multimodal-generation/generation`；留空由 `openai_url` 推导 `/audio/transcriptions` |
| `accounts[].max_tokens` | **账号级最大输出 token**：账号直达/兜底转发时的默认上限。客户端任一上限字段（`max_tokens` / `max_completion_tokens` / `max_output_tokens`）声明时以其为准；**都没声明 = 不注入**，交上游用它自己的缺省输出预算 |
| `accounts[].context_1m` | 账号级 1M 上下文标记（仅用于展示/能力标注，**不影响输出上限**：上下文窗口不等于单次输出预算） |
| `accounts[].thinking_mode` | **账号级思考透传模式**，取值同 `services[].thinking_mode`；缺省 `auto`，按端点与本次请求的模型名推断 |
| `accounts[].pricing` | **账号级计价声明**，结构同 `services[].pricing`（如 `{"mode": "subscription", "plan": "opencode-go"}`）。声明后覆盖按 `quota_source` 的推断，`plan` 会随额度快照一起返回 |
| `services[].comment` | 服务备注（客户端里作为服务名） |
| `services[].account` | 引用的账号 id |
| `services[].api` | **入口协议（推荐显式声明）**：`openai-completions`（pi/常规 Chat）/ `openai-responses`（Codex）/ `anthropic-messages`（Claude Code）/ `openai-images`（图片生成）/ `openai-videos`（视频生成）/ `openai-audio`（语音合成 + 识别）；未声明时回退 `client`/自动识别（旧配置兼容）。账号级 `accounts[].api` 可作为该账号所有服务的默认值 |
| `services[].upstream_api` | **上游原生协议**。Chat/Responses 配合 `api=openai-responses`：`openai-completions`（默认，上游只支持 Chat → 转换）/ `openai-responses`（上游原生支持 Responses，如 DeepSeek 官方 → 整包透传零转换）。媒体协议：`api=openai-images` → `openai-images`（默认，整包透传）/ `dashscope-images`；`api=openai-videos` → `openai-videos`（默认）/ `dashscope-videos`；`api=openai-audio` → `openai-audio`（默认）/ `dashscope-audio`（转 DashScope TTS / ASR） |
| `services[].client` | 客户端类型（旧字段，`api` 未声明时生效）：`anthropic`（Claude Code）/ `openai`（Codex）/ `auto`（按请求自动识别，默认） |
| `services[].model` | 模型（默认覆盖客户端请求的模型） |
| `services[].override_model` | **模型覆盖开关**（默认 `true`）：`true` 时所有请求一律使用服务配置的 `model`（忽略客户端请求里的模型名）；`false` 时忠实透传客户端请求的模型名（缺省才回退服务配置）。`false` 适合客户端自己选模型（如 opencode / pi / hermes 各自指定主、子 agent 模型）的场景 |
| `services[].listen_address` | 监听端口，每服务独立 |
| `services[].context_1m` | 1M 上下文标记（仅标注，不再影响 `max_tokens`） |
| `services[].max_tokens` | 最大输出 token；**未声明 = 不注入**（交上游缺省，避免把上游默认输出预算压小导致长回答被截断） |
| `services[].thinking_mode` | **思考深度透传模式**（默认 `auto`）：`auto`（按上游 URL/模型自动推断）/ `passthrough`（Anthropic 风格 `thinking` 对象原样透传，DeepSeek V3.2 / Kimi K2 / 兼容网关）/ `effort`（`budget_tokens` → `reasoning_effort` 档位，OpenAI 标准）/ `enable_thinking`（布尔开关，DashScope/Qwen 兼容模式）/ `none`（不透传）。见下文「思考深度透传」 |
| `services[].pricing` | **计价模式**（可选，默认按 `pricing.json` 计费）：`none` 表示订阅制（如 opencode token/code plan），按 token 计价无意义——统计记录 cost 恒为 0，桌面端统计面板/热力图隐藏费用展示，仅保留请求数与 token 用量 |

> **账号级默认值的作用范围**：`max_tokens` / `context_1m` / `thinking_mode` / `pricing` 是**账号自身**的属性，
> 作用于「账号下没有可用服务」时由聚合入口合成的**账号直达**转发单元；账号下已有服务时以该服务的同名字段为准（服务级优先）。
> 类型不合法（例如 `pricing` 写成数组）只会被忽略并告警，不会改变其它字段的行为。

### 出网代理（顶层 `proxy`）

**背景**：代理软件不开 TUN 模式时，只有「认系统代理」（Windows WinHTTP/IE、macOS 系统代理）或「认 `*_PROXY` 环境变量」的进程才走代理。
reqwest 属于后者，而它**不读** Windows 的 WinHTTP/IE 设置；代理软件默认也不写环境变量——于是引擎静默直连，
墙外上游必然失败（实测 `opencode.ai` 直连 504 不可达，经代理则可达）。这个块给出的是一条显式、可复现、启动时能打日志的路径。

```json
{
  "_readme_proxy": "可选。开启后所有上游请求（含统一入口拉 /models）都经该代理发出。",
  "proxy": {
    "enabled": true,
    "url": "http://127.0.0.1:6789",
    "no_proxy": []
  }
}
```

| 字段 | 说明 |
|---|---|
| `proxy.enabled` | 缺省 `false`：完全不参与 reqwest 的代理决策（保留原生 `*_PROXY` 语义，老配置行为一字不变） |
| `proxy.url` | 代理地址，`http://` 与 `socks5://` 都支持（Clash 的 mixed-port 两种协议都吃）；漏写 scheme 会被补成 `http://` |
| `proxy.no_proxy` | 不走代理的目标（域名/后缀/IP/CIDR）；缺省沿用 `NO_PROXY` 环境变量，且**恒**自动补 `127.0.0.1` / `localhost` / `::1`（本地上游不能被代理吞掉） |

- **环境变量优先**：`O2A_PROXY_URL` > `HTTPS_PROXY` > `HTTP_PROXY` > `ALL_PROXY`（含小写写法）——任一命中即视同启用，`proxy.url` 可留空。
- **生效范围**：各服务转发的上游 client + 统一入口拉 `/models` 的一次性 client；启动日志固定打印一行结论
  （`[proxy] 上游出网代理: …` / `未配置上游出网代理：直连` / 非法地址按直连处理）。
- **非法地址**（如 `http://`）只告警并按直连处理，不会让服务起不来；**改动需重启进程**。

> 与 Clash 的关系：TUN 开启时流量本来就被路由进内核（引擎走不走代理端口都可达）；关掉 TUN 只留 mixed-port 时，
> 才必须靠这个块——此时 `proxy.url` 填 Clash 的 `mixed-port`（Clash 默认 7890，本机配置为 6789）。

> **兼容**：旧格式（`services[].openai_base_url` / `openai_api_key` 内嵌，`mode` 字段）读取时自动迁移为账号结构，无需手动改配置。

### 思考深度透传（thinking_mode）

客户端请求里的"思考深度"参数按入口协议有两种形态：Anthropic 的 `thinking: {type, budget_tokens}`（token 预算）与 OpenAI 的 `reasoning: {effort}` / `reasoning_effort`（low/medium/high 档位）。两者不同构（预算 vs 档位），代理按服务级 `thinking_mode` 映射到上游：

| thinking_mode | 上游收到的参数 | 适用上游 |
|---|---|---|
| `auto`（默认） | 按上游 URL/模型名推断：dashscope/qwen → `enable_thinking`；deepseek/kimi/moonshot → `thinking` 原样（含 `budget_tokens`）；其他 OpenAI 兼容网关 → `reasoning_effort` | 无需配置，覆盖主流 |
| `passthrough` | `thinking: {type, budget_tokens}` 原样透传 | DeepSeek V3.2 / Kimi K2 Thinking / 接受 Anthropic 风格 thinking 的中转网关 |
| `effort` | `reasoning_effort`（`budget_tokens` ≥8192 → high，≥2048 → medium，其余 → low；enabled 无预算时 medium 兜底） | OpenAI 标准档位的端点 |
| `enable_thinking` | `enable_thinking: true/false` | DashScope / Qwen 兼容模式 |
| `none` | 不透传（模型默认行为） | — |

各入口 × 上游组合的处理方式：

| 入口 | 上游 | 思考深度处理 |
|---|---|---|
| `anthropic-messages` | OpenAI Chat | 按 thinking_mode 转换（上表） |
| `anthropic-messages` | Anthropic（direct 透传） | **整包透传**，`thinking` 原样保留 |
| `openai-responses` | OpenAI Chat | `reasoning: {effort}` / `reasoning_effort` → 按 thinking_mode 转换 |
| `openai-responses` | Responses（整包透传） | **原样保留** |
| `openai-completions` | OpenAI Chat | **整包透传**，`reasoning_effort` 等字段原样保留 |

> 思考**内容**（上游 `reasoning_content` → Anthropic `thinking` 块 / Responses `reasoning` item）与推理 token 统计（`reasoning_tokens`）已在响应方向完整透传，不受 `thinking_mode` 影响。

### 入口协议（api 字段，推荐显式声明）

不同客户端使用不同协议：pi 常规用 `openai-completions`（Chat）、Codex 新 CLI 用 `openai-responses`、Claude Code 用 `anthropic-messages`。在服务上显式声明 `api` 后不再做请求体猜测（自动识别在部分客户端下不可靠）：

```json
{
  "services": [
    { "comment": "pi 直连", "account": "acc-3", "api": "openai-completions", "model": "deepseek-v4-flash", "listen_address": 11012 },
    { "comment": "Claude Code", "account": "acc-2", "api": "anthropic-messages", "model": "claude-4", "listen_address": 11013 }
  ]
}
```

| api 值 | 入口 | 行为 |
|---|---|---|
| `openai-completions` | Chat Completions | **整包透传**（请求/响应零转换，直连上游，仅缺 model 时注入服务配置） |
| `openai-responses` + `upstream_api: openai-responses` | Responses | **整包透传**（上游原生支持 Responses，如 DeepSeek 官方 `/v1/responses`，零转换） |
| `openai-responses`（默认 upstream=chat） | Responses | 转 Chat 发送上游，响应转回 Responses 事件 |
| `anthropic-messages` | Anthropic Messages | 账号有 anthropic 端点 → 透传（direct）；只有 openai 端点 → 转换发送（claude） |
| `openai-images` | Images `/v1/images/generations` | 同步非流式图片生成：OpenAI Images 兼容透传，或转 DashScope 原生协议（见下节） |
| `openai-videos` | Videos `/v1/videos` | 异步视频任务：OpenAI Videos 兼容透传或转 DashScope 视频任务（创建 / 查询 / 内容） |
| `openai-audio` | Audio `/v1/audio/speech`、`/v1/audio/transcriptions` | 语音合成 / 语音识别：OpenAI Audio 透传，或转 DashScope TTS / ASR；`/v1/audio/translations` 仅 OpenAI 透传 |
| 未声明 | — | 回退旧 `client` 字段；无 client 时按请求自动识别（兼容旧配置） |

> **developer 角色规范化**：Chat/Responses 整包透传前，会把 OpenAI 特有的 `developer` 角色统一降级为 `system`（chat 的 `messages` 与 responses 的 `input` 消息项都会处理）。多数非 OpenAI 上游（DeepSeek / Kimi / Qwen 等）的角色枚举不含 `developer`（DeepSeek 只认 `system / user / assistant / tool` 等），不降级会直接 400（典型报错：`unknown variant developer`）。`system` 是所有上游都接受的通用角色，语义与 OpenAI 换名前的发送方式一致，且不影响 `reasoning_effort` / `thinking` 等字段；未含 developer 角色时请求体保持字节级原样透传。

> **模型列表拿不到协议**：`/models` 接口只返回模型 id，不含协议类型（同一中转账号下多种协议的模型可能并存），所以协议必须在配置中显式声明——这正是 pi 中 `provider.api` 的做法。桌面客户端「服务配置」里也已提供 `api` 下拉。

### 图片生成（通用图片模型适配，api=openai-images）

除对话外，也支持同步图片生成。入站固定为 OpenAI Images 兼容的 `POST /v1/images/generations`（JSON、非流式）；
单服务端口与统一入口都可用。服务必须显式声明 `api: "openai-images"`（其它 api 的服务收到该路径会 400 并提示改 api）。

| 上游协议 upstream_api | 上游 | 行为 |
|---|---|---|
| `openai-images`（默认） | OpenAI Images 兼容（OpenAI / 百炼 compatible-mode / 其它中转） | **整包透传**；`image_url` 留空时由 `openai_url` 推导 `/images/generations` |
| `dashscope-images` | 阿里云百炼 DashScope 原生 multimodal-generation | `prompt` → `input.messages[0].content` 的 `{text}` 块，`image` → 若干 `{image}` 块，其余参数转 `parameters`（size 的 `x` → `*`）；响应 `output.choices[].message.content[].image` → `data[].url` / `data[].b64_json` |

请求字段：`model`（必填，或由 override_model 使用服务主模型）、`prompt`（必填非空）、`image`（可选：URL 或
data URL 字符串 / 字符串数组，图生图/编辑用）、`n`、`size`、`response_format`（`url` / `b64_json`）、
`negative_prompt`、`seed`、`prompt_extend`、`prompt_extend_mode`、`enable_thinking`、`watermark`。
`dashscope-images` 只转发上述 DashScope 支持的字段（未识别的 OpenAI 字段丢弃）；OpenAI 透传时整包转发。

**qwen-image-3.0（DashScope 原生协议）示例**：

```json
{
  "accounts": [
    {
      "id": "acc-img",
      "name": "qwen-image",
      "image_url": "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
    }
  ],
  "services": [
    {
      "comment": "qwen-image-3.0",
      "account": "acc-img",
      "api": "openai-images",
      "upstream_api": "dashscope-images",
      "model": "qwen-image-3.0",
      "listen_address": 11020
    }
  ]
}
```

（API Key 照常放 `auth.json` 或 `accounts[].api_key`。你账号专属域名下的
`…/api/v1/services/aigc/multimodal-generation/generation` 可原样填入 `image_url`。）

调用（任何 OpenAI Images 客户端等价）：

```bash
curl http://127.0.0.1:11020/v1/images/generations \
  -H 'Content-Type: application/json' \
  -d '{"model":"qwen-image-3.0","prompt":"一只坐在窗台上的橘猫","size":"1024x1024","prompt_extend":true}'
```

返回 OpenAI Images 兼容形状：`{"created":…,"data":[{"url":"…"}],"usage":{…图片计数…}}`；
`response_format: "b64_json"` 时 `data[].b64_json` 为无前缀 Base64。DashScope 原生错误
`{code,message,request_id}` 会转成 OpenAI `{"error":…}`（HTTP 502）。OpenAI Images 兼容上游
（如百炼 compatible-mode 的 `/compatible-mode/v1/images/generations`）则设 `upstream_api: "openai-images"`，
`image_url` 直接填该地址，或留空由 `openai_url` 推导。

限制：

- 仅同步非流式；`stream: true` 会 400。
- 只支持 `POST /v1/images/generations`。`/v1/images/edits`、`/v1/images/variations` 等 multipart 端点未接入，
  会 404；图生图/编辑请用 generations 的 `image` 字段。
- 入口聚合：服务声明 `api: "openai-images"` 后即可通过统一入口 `/v1/images/generations` 按模型名调用；
  未声明该 api 的服务收到图片路径会被 400 拒绝，不静默当 chat 处理。
- 图片 `usage` 是图片计数而非 token，目前**不写入 token 统计**。

### 视频生成（api=openai-videos）

入站固定为 OpenAI Videos 兼容协议：`POST /v1/videos`（创建，JSON）、`GET /v1/videos/{id}`（查询）、
`GET /v1/videos/{id}/content`（内容）。服务必须显式声明 `api: "openai-videos"`。

| 上游协议 upstream_api | 上游 | 行为 |
|---|---|---|
| `openai-videos`（默认） | OpenAI Videos 兼容 | **整包透传**；`video_url` 留空时由 `openai_url` 推导 `/videos` |
| `dashscope-videos` | 阿里云百炼 DashScope 异步视频任务 | 创建时补 `X-DashScope-Async: enable`，转到 `…/api/v1/services/aigc/video-generation/video-synthesis`；`prompt` → `input.prompt`，`input_reference.image_url` → `input.image_url`，`seconds` → `parameters.duration`，`size` → `parameters.ratio` / `parameters.resolution`；`seed`、`watermark`、`prompt_extend` 及 `input` / `parameters` 额外字段透传；查询走 `GET {origin}/api/v1/tasks/{task_id}` |

请求常用字段：`model`、`prompt`（必填）、`input_reference`（`image_url` 可传 URL / data URL；
DashScope 不支持 `file_id`）、`seconds`、`size`。模型特有字段可放在 `input` / `parameters` 里透传给
DashScope。状态映射：`PENDING` → `queued`、`RUNNING` → `in_progress`、`SUCCEEDED` → `completed`、
`FAILED` / `CANCELED` / `UNKNOWN` → `failed`；成功时响应额外带 `video_url`。

**视频统一入口**：入口创建响应里的 `video.id` 会带 `<服务id>__o2a__` 前缀，用于后续
`GET /v1/videos/{id}` / `/content` 回查成员服务（入口的 GET 没有 `model` 可用）。
请原样使用入口返回的 id；单服务端口返回的 id 无前缀。

```json
{
  "accounts": [{
    "id": "acc-video", "name": "video",
    "video_url": "https://dashscope.aliyuncs.com/api/v1/services/aigc/video-generation/video-synthesis"
  }],
  "services": [{
    "comment": "qwen-video", "account": "acc-video",
    "api": "openai-videos", "upstream_api": "dashscope-videos",
    "model": "你的视频模型名", "listen_address": 11021
  }]
}
```

限制：

- 只支持上面的创建 / 查询 / 内容三个端点；列表、删除、remix 未接入（会 404）；`stream: true` 会 400。
- DashScope 视频是异步任务：创建后需轮询 `GET /v1/videos/{id}` 到 `completed`，再取 `/content` 或 `video_url`。
- 视频 `usage` 是时长/分辨率等计数而非 token，目前**不写入 token 统计**。

### 语音合成 / 语音识别（api=openai-audio）

入站为 OpenAI Audio 兼容：`POST /v1/audio/speech`（JSON → 音频二进制）、
`POST /v1/audio/transcriptions`（multipart/form-data，`file` 字段）；`POST /v1/audio/translations`
仅支持 OpenAI Audio 兼容上游透传。服务必须显式声明 `api: "openai-audio"`。

| 上游协议 upstream_api | 上游 | 行为 |
|---|---|---|
| `openai-audio`（默认） | OpenAI Audio 兼容 | **整包透传**；`speech_url` / `transcription_url` 留空时由 `openai_url` 分别推导 `/audio/speech`、`/audio/transcriptions`；transcription 保留原始 multipart 字节和 Content-Type |
| `dashscope-audio` | DashScope TTS / ASR | speech：`input` → `input.text`、`voice`、`response_format` → `format`、`instructions` → `instruction`、`speed` → `rate`；TTS 支持 URL 下载或 base64 `data` 结果并返回音频字节。transcription：`file` → `input_audio.data` 的 data URI，`prompt` → `input_text`，从文件名 / Content-Type 判断 `parameters.format`，可带 `sample_rate`、`language` |

DashScope 语音识别结果会转成 OpenAI 文本格式：支持 `response_format` = `json`（默认，`{"text":…}`）、
`text`、`srt`、`vtt`、`verbose_json`（含 segments / words，时间从毫秒换算为秒）。
`dashscope-audio` 下 `/v1/audio/translations` 会 400；`stream_format: "sse"`（TTS）和
transcription 的 `stream: "true"` 不支持（400）。`openai-audio` 透传时使用上游原始响应与 Content-Type。

```json
{
  "accounts": [{
    "id": "acc-audio", "name": "audio",
    "speech_url": "https://dashscope.aliyuncs.com/api/v1/services/audio/tts/SpeechSynthesizer",
    "transcription_url": "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
  }],
  "services": [{
    "comment": "qwen-audio", "account": "acc-audio",
    "api": "openai-audio", "upstream_api": "dashscope-audio",
    "model": "你的音频模型名", "listen_address": 11022
  }]
}
```

限制：语音类 `usage` 口径随上游而异，目前**不写入 token 统计**；multipart 请求的 `model`
字段用于入口选服务（transcription 需带 `model` 表单字段）。

### 统一入口（聚合）：一个端口接 Claude Code / pi / Codex

多个服务可以只开**一个端口**（`config.json` 顶层 `entry` 块，缺省 `http://127.0.0.1:11010`）。
客户端照常用自己协议的标准路径访问，入口按请求体里的 `model` 字段选服务：

| 客户端 | 路径 | 入站协议 |
|---|---|---|
| Claude Code、pi（anthropic provider） | `/v1/messages`（含 `/count_tokens`） | Anthropic Messages |
| pi（openai provider）、任意 OpenAI SDK | `/v1/chat/completions` | OpenAI Chat |
| Codex | `/v1/responses` | OpenAI Responses |
| 图片客户端（OpenAI Images 兼容） | `/v1/images/generations` | OpenAI Images |
| 视频客户端（OpenAI Videos 兼容） | `/v1/videos`、`/v1/videos/{id}`、`/v1/videos/{id}/content` | OpenAI Videos |
| 语音客户端（OpenAI Audio 兼容） | `/v1/audio/speech`、`/v1/audio/transcriptions`、`/v1/audio/translations` | OpenAI Audio |

**上游协议自动适配**：不同账号可能说不同协议，入口按「入站协议 × 该服务声明的上游协议」选链路；
服务自身已经支持的组合一字不改（与独立端口直连语义等价，差分测试保护）：

| 服务声明 | Anthropic 入站 | Chat 入站 | Responses 入站 |
|---|---|---|---|
| `api: anthropic-messages` + anthropic 端点 | Direct 透传 | 转 Chat 上游 | 转 Chat 上游 |
| `api: openai-completions` | Claude 转换 | Chat 透传 | Responses→Chat 转换 |
| `api: openai-responses` + `upstream_api: openai-responses` | 400（无 Anthropic→Responses） | 400（无 Chat→Responses） | Responses 透传 |
| 未声明 `api`（auto） | 与独立端口一致 | 与独立端口一致 | 与独立端口一致 |

接不了的组合直接 400 并说明原因，**不会静默改写模型名**（入口路径的模型策略缺省 `reject`，不做 clamp）。


**名字解析优先级（顺序即契约）**：⓪ 整串命中真实模型名 → ① `账号名/模型名` → ② `服务名/模型名` → ③ 服务名整串
（钉选式按服务调用；非钉选式返回"是服务名而不是模型名"）。也就是说**模型名不会被服务名抢占**：
即使某个服务正好叫这个名字，只要它是某个参与账号发布的模型名，就按模型路由（跨账号同名仍 400 并列出候选）。
含 `/` 的模型名（如 `openai/gpt-4o`）也按整串优先匹配，不会被前缀切成别的名字。
**模型名**：名字来源 = 参与账号服务发布的对外名 ∪ 该账号的上游 `/models`（引擎启动与 `/_reload` 时并发拉取，
单账号失败只告警并回退服务发布名，失败清单在日志里按账号列全、不再只打一行「某账号失败」）；
`entry.upstream_timeout_ms` 配置这次拉取的超时（毫秒，缺省 5000，夹取到 500..60000，非法值告警并回退默认）。
拉取结果在入口 `/status` 可见：`upstream_total`（本次发起拉取的账号数）、`upstream_failed`（失败的账号显示名数组）、
`upstream_names`（成功拉到的上游模型名去重总数）。有账号拉取失败时，只命中唯一账号的裸名仍按既有语义路由，
但会逐名告警「该名字可能也由这些账号提供，本次未取到列表」，需要明确指定时用 `账号名/模型名`；没有任何参与账号 /
账号都没有可用服务且上游列表也没取到时，装配会打一条 error 写清原因（入口仍会绑端口，但 `/v1/models` 为空、请求 400）。
`override_model: true` 的钉选式服务只用服务名调用。
入口 `/v1/models` 列出可解析的名字（白名单非空时按配置顺序列出可解析条目并补入主模型，否则列出钉选服务名、服务发布名和参与账号的上游模型，
跨账号同名展开成 `账号名/模型名`）；非钉选服务的服务名不列（发它会被判成
「是服务名而不是模型名」），但 `服务名/模型名` 这种命名空间写法仍可用。
同账号多服务同名模型自动归并（账号对该名只提供一次，不算重名）；跨账号重名在「配置」页的聚合视图做重名体检
（写入 `entry.providers`，提供方 = 账号）收窄，或改用 `账号名/模型名` 调用（`服务名/模型名` 仍可精确到具体服务）。
**账号没有服务也参与**：入口为它合成「账号直达」服务（不占端口、不进服务名表），用账号端点 + 密钥直接转发 ——
聚合的单位是账号，服务只是策略与计价的载体。

**聚合就是一条服务**：磁盘上的规范形状是 `services[]` 里 `kind: "entry"` 的一条服务，字段与普通服务一一对应 ——
`accounts`↔`members`、`listen`↔`autostart`、`port`↔`listen_address`，另有 `models` / `model` /
`override_model` / `providers` / `auth_token` / `enabled`。它可以自定义 `id` 与显示名（默认 `svc-entry` / 「聚合」），
并和普通服务共用同一套端口、账号与名字空间校验。
顶层 `entry` 块是历史写法、仍可作为**输入**（引擎加载期会把它编译成同一条服务），
但桌面端保存时会把它折进 `services[]` 并删掉块本身 —— 磁盘上只保留一种形状。
「聚合」页编辑的就是这条服务（面板内部维护一份镜像，读入时从服务派生、保存时同步回服务）。

#### 从旧构建升级

旧引擎不认 `services[]` 里的 `kind: "entry"`，所以**面板与引擎要同版本升级**。步骤：

0. **先彩排**（可选但推荐）：`scripts/upgrade-rehearsal.sh` 默认使用隔离的模拟配置与临时统计目录、
   全套空闲端口与本地假上游跑一遍 —— 验证新引擎能直接吃旧形状配置、服务与模型正常、
   经入口转发成功、写出的记录是新形态、`/stats` 口径正确、能优雅关闭，且不改写你的 `config.json`。
   （它启动前会断言端口空闲并拒绝 11010/11011/11012，不会碰到你在跑的服务。）
1. **退出面板**（它会带走自己托管的引擎子进程），确认端口已释放。
2. **同时替换面板与引擎**为同一版本。打包版现在是一条命令：
   `cd desktop && pnpm tauri build` —— 构建前会先把引擎编成 release（产物固定在项目根的
   `target/release/o2a-engine`，即使外部设置了 `CARGO_TARGET_DIR` 也不例外），再由平台配置
   （`tauri.macos/windows/linux.conf.json`）把它放进 `o2a-proxy.app/Contents/Resources/o2a-engine`。
   启动器 `./run-packaged-macos.command` 会把项目根与引擎路径**显式传给 app** —— macOS 的 `open`
   不继承终端环境，脚本内部用 `open --env` 传入，老系统退化为直接后台启动；加 `--dry-run` 可先核对路径。
3. **打开面板并保存一次配置**：聚合会被折进 `services[]` 并删除顶层 `entry` 块，
   磁盘上只剩一种形状。保存前会校验 `config.json` / `auth.json` / `service_ids.json` 能否解析，
   任一份损坏就**拒绝保存**并提示恢复路径（不会写出半截配置）。
4. **批处理旧统计**（旧记录可能带 `via` 等旁挂字段、或缺少 `no_cost` 快照）：

   ```bash
   # 先预览（默认 dry-run，不改任何文件）
   python3 scripts/migrate_stats_records.py --stats-dir data/cache_stats --config config.json
   # 落盘；逐文件备份为 *.bak-migrate（同名已存在时顺延 .2/.3…，每次都留下当时的快照）
   python3 scripts/migrate_stats_records.py --stats-dir data/cache_stats --config config.json --apply
   ```

   落盘是原子替换 + CAS 校验：读快照之后、替换之前若有新记录追加进来就重算，不会覆盖掉
   并发写入的行，所以引擎在跑时也能直接跑。唯一要小心的是"长期持有文件句柄"的写方（本仓库的
   引擎每条记录按路径重开，不属于这种）；最近 60 秒内有文件被写过会提醒，`--force` 表示确认。
   脚本是幂等的：中途若又跑了旧引擎（它仍会按旧形态写记录），重跑一次即可兜住。
   自检这条性质：`python3 scripts/migrate_stats_records.py --selftest`（临时目录里跑，
   一边按 1 行/毫秒追加一边迁移，验证一行不丢）。

5. **回滚**：`*.bak-migrate` 是旧统计的原文件副本；配置的 `*.bak` 是上一次保存的内容
   （两者都由保存/迁移时自动留下）。只有在确实要让面板重新生成服务 id 时才删除
   `service_ids.json` —— 代价是历史统计的 id 归属丢失，不可逆。

**升级旧统计**：旧记录可能带 `via` 等旁挂字段、也可能缺 `no_cost` 快照，用
`scripts/migrate_stats_records.py` 一次批处理即可（默认 dry-run，`--apply` 落盘且逐文件备份为
`*.bak-migrate`）：改写服务身份、并把 `no_cost` 快照补成"写入当时的计价模式"（记录里有非零费用
就是当时在计价，不会按今天的订阅配置抹成 0）。

**统计记录口径**：一条记录只表达两件事 —— 客户端实际连接的**服务**与真正转发用的**账号**。
经入口的流量直接记成入口服务本身（`service`/`service_id` = 入口服务的显示名 / id，默认「聚合」/`svc-entry`），
`account` / `account_name` 是真实转发账号，因此按服务视图里**入口只有一行**、与直连服务平级，
合计就是各行之和（不再有"聚合行是成员行子集"的重复计数）。历史记录若带旧的 `via` / `entry_id` 等旁挂字段，
可用 `scripts/migrate_stats_records.py` 做一次批处理（默认 dry-run，`--apply` 落盘并逐文件备份）。

**参与账号**。聚合服务的 `members`（旧配置为 `entry.accounts`）留空时，全部已配置的账号参与。
面板保存账号 ID，手写配置也支持显示名。若显示名与另一个账号的 ID 冲突，优先按 ID 选择。
命令行 `--entry-accounts` 仅在配置未指定账号时作回退。只选一个账号时跳过跨账号重名检测，保留原来设置的提供方规则。

在「配置 → 聚合」中，勾选账号只更新本次编辑的候选范围。切换账号时先勾选新账号，再取消旧账号。
面板会保留最后一个有效勾选，避免回到全部参与。要恢复全部账号，请明确选中「全部账号参与」。

| 操作 | 请求范围 |
| --- | --- |
| 打开面板、切到聚合配置、修改勾选 | 从本地服务声明和缓存生成候选，不主动请求上游模型列表 |
| 拉取候选 | 只请求当前勾选且已配置 OpenAI 端点与密钥的账号，更新面板候选 |
| 入口启动、热重载 | 按生效的参与名单装配路由，拉取这些账号的模型列表 |
| 刷新路由 | 仅刷新运行中的入口。若名单有未保存修改，请先保存或丢弃修改。若其他窗口已改动配置，请重新读取 |

独立服务的模型查询与「账号」页手动连接测试各自独立。账号没有服务也能通过「账号直达」参与聚合。

**聚合层模型白名单（`entry.models`）与主模型（`entry.model` + `entry.override_model`）**。
白名单非空时，入口按勾选顺序列出能解析的名字并补入主模型。留空时不额外限制，跨账号同名可以用 `账号名/模型名` 消歧。
白名单按目标判定，裸名、`账号名/模型名`、`服务名/模型名` 可以指向同一条目。
**写裸名 = 各账号都放行**（用前缀调用或指定提供方），写 `账号名/模型名` = 只放行该账号；**没被任何服务发布的
名字按账号归属兜底**：落到该账号配置顺序第一个非钉选服务（没有则落到账号直达服务），并跳过该服务自己的
`models` 判定（别名与协议适配照旧）；多账号都能兜底时要求写成 `账号名/模型名`（不猜，错误信息会列出候选）。
`override_model: true` 时客户端模型名被忽略、一律钉到 `entry.model`；关闭时主模型只在客户端
没传模型名时兜底。主模型恒放行，不必重复写进 `entry.models`。

**接 Claude Code 固定发送的模型名**（`claude-haiku-4-5` 等后台功能模型）：给对应服务的 `models_map`
加一个含 `claude` 的别名键即可（别名本就是「接客户端固定名字」的机制，零新增配置）。入口 `/v1/models`
对 Anthropic 客户端返回 Anthropic 形状，而 Claude Code 只保留 id 含 `claude` / `anthropic` 的条目 ——
所以别名键同时决定它在下拉里看不看得见。

```bash
# Claude Code（Anthropic 协议）
export ANTHROPIC_BASE_URL=http://127.0.0.1:11010
export ANTHROPIC_AUTH_TOKEN=<config.json 顶层 auth_token>
export ANTHROPIC_MODEL=wb/deepseek-v4.1-flash
export ANTHROPIC_DEFAULT_HAIKU_MODEL=claude-haiku-4-5   # 指向某个别名键

# pi / OpenAI 兼容客户端
#   base_url = http://127.0.0.1:11010/v1
#   api_key  = <config.json 顶层 auth_token>
#   model    = wb/deepseek-v4.1-flash

# Codex（~/.codex/config.toml）
#   model = "wb/deepseek-v4.1-flash"
#   model_provider = "o2a"
#   [model_providers.o2a]
#   name = "o2a"
#   base_url = "http://127.0.0.1:11010/v1"
#   env_key = "O2A_API_KEY"
#   wire_api = "responses"
```

「聚合」配置（顶部服务标签选中「聚合」后，在「配置」页展示）会把地址、凭证与三类客户端片段直接列出来（可一键复制），
另有启用开关、参与账号勾选、模型白名单与主模型、概览、聚合账号表与重名检测。聚合标签常驻：未启用时弱化显示，
点进去勾选「启用聚合」并保存即可（全局配置里不再重复放同一个开关）。概览与聚合账号表都是**账号口径**：
每个参与账号一行（含“没有服务、靠账号直达转发”的账号），数字与统计页「聚合」视图同源（记录层按服务 = 入口、账号 = 真实转发账号归集）；
页面会提示已不存在的参与账号和失效的提供方引用。只选一个账号或候选列表尚未拉齐时，不会把有效的多账号规则标成多余。
实时调用流的行首标签按账号显示（单服务视图为服务名）。

### 配置改动的生效时机

保存配置后引擎会收到一次热重载：**能就地生效的一律热加载**，只有真正持有系统资源（监听 socket）或跨请求缓存的设置才需要重启进程。
桌面端保存后的提示以这张表为准。

| 配置项 | 生效时机 | 说明 |
|---|---|---|
| `services[].model` / `override_model` / `models` / `models_map` / `client` / `api` / `upstream_api` / `thinking_mode` / `pricing` | 热加载 | 每个请求现读服务配置 |
| `services[].account` / `accounts[]`（端点、额度来源、账号级转发默认值） | 热加载 | 同上；统计里的账号归属以新配置为准（历史记录保留原账号 id） |
| `accounts[].api_key`（`auth.json`） | 热加载 | 鉴权每请求现读；改完立即按新 Key 访问上游 |
| 顶层 `auth_token` / `services[].auth_token` | 热加载 | 接入鉴权每请求现读，改完立即生效（**不是**"重启后生效"） |
| `entry.*`（参与账号、白名单、主模型、重名收窄、凭证） | 热加载 | 入口名字表整体重建 |
| `entry.port` / `services[].listen_address` / `listen_host` | 换端口重启 | 入口与普通服务同一套 diff：先在新端口起、再停旧端口，短暂双监听 |
| 顶层 `retry`（重试设置） | 重启进程 | 启动时解析一次并注入各服务实例 |
| 顶层 `proxy`（出网代理） | 重启进程 | 启动时解析一次并注入各服务与统一入口的上游 client |
| `cache_stats_*` | 重启进程 | 统计目录与保留期在进程启动时确定 |
| `pricing.json` / `plans.json` | 热加载 | 保存后一并触发定价缓存清理 |

> 入口（聚合）与普通服务走同一套重载语义：它是一条服务，`entry.port` 变更同样会**真正换绑**，
> 不需要手动停启。

**诚实边界**：

- 入口由**一个引擎进程**承载 —— 进程不在就没有端口（聚合配置视图与托盘都能手动启停）。
- 白名单为空的服务在入口下**不再接受任意模型名**：这是相对独立端口的一次收紧，只有原本「透传任意名」的服务受影响。
- 单独改服务端口需要重启聚合进程（`entry.port` 变更同理）；参与账号、模型白名单、主模型 / 覆盖开关、
  服务集合、凭证、重名指定的变更会随保存 / `POST /_reload` 生效（端口不变）。
- 启用白名单后，「聚合」页会提示可能受限的钉选服务。入口会跳过无法解析的条目并在日志中说明原因。面板候选取决于已拉取的数据，实际对外名称请查看入口的 `/v1/models`。

### Codex 接入（Responses 协议）

Codex CLI 通过 **Responses API** 与模型交互（`wire_api = "responses"`），且 **DeepSeek 官方原生支持 Responses**（`base_url = https://api.deepseek.com`）。两种接入方式：

**A. Codex → DeepSeek 官方（零转换透传，推荐）**：上游原生支持 Responses，配 `upstream_api: "openai-responses"` 直接透传：

```json
{
  "services": [
    { "comment": "codex-ds", "account": "acc-3", "api": "openai-responses", "upstream_api": "openai-responses", "model": "deepseek-v4-flash", "listen_address": 11013 }
  ]
}
```

Codex 侧 `~/.codex/config.toml`（参考 DeepSeek 官方接入文档，仅把 base_url 指向 o2a）：

```toml
model = "deepseek-v4-flash"
model_provider = "o2a-ds"
[model_providers.o2a-ds]
name = "o2a-ds"
base_url = "http://127.0.0.1:11013"
wire_api = "responses"
experimental_bearer_token = "qs-cc"
```

**B. Codex → 中转（仅支持 Chat，如 opencode.ai）**：默认 `upstream_api` 即可，o2a 自动做 Responses→Chat→Responses 转换：

```json
{ "comment": "codex-oc", "account": "acc-2", "api": "openai-responses", "model": "deepseek-v4-flash-free", "listen_address": 11014 }
```

> 同一账号可开多个服务（不同端口）分别服务不同客户端协议：pi 用 `openai-completions`（透传）、Codex 用 `openai-responses`（透传或转换）、Claude Code 用 `anthropic-messages`。

> **兼容**：旧格式（`services[].openai_base_url` / `openai_api_key` 内嵌，`mode` 字段）读取时自动迁移为账号结构，无需手动改配置。

### 密钥独立存放（auth.json，推荐）

对齐 pi 的 `auth.json` 模式：敏感 API Key 默认不写入 `config.json`，统一放 `auth.json`，键可为账号 `id` 或 `name`（值支持 `{type, key}` 或纯字符串），已加入 `.gitignore`：

```json
{
  "acc-1": { "type": "api_key", "key": "sk-your-api-key" },
  "oc-zen": { "type": "api_key", "key": "public" }
}
```

**加载优先级（向后兼容）：** `auth.json`（按 id → name） > `config.json` 的 `accounts[].api_key` > 旧 `services[].openai_api_key` 内嵌。`auth.json` 不存在或账号缺失时无缝回退旧配置，零破坏迁移。桌面客户端保存配置时也会自动把账号 Key 分流写入 `auth.json`，`config.json` 保持不含 Key。

### 费用口径：记录是快照，展示按当前价目表重算

- 记录里的 `cost` 是**写入当时**按当时累计算出的快照；`no_cost` 是当时"是否计价"的快照
  （订阅制/免费账号为 `true`，此时 `cost` 为 0）。
- 界面与 API 展示费用时**一律按当前 `pricing.json` 逐条重算**（分时价、阶梯、额度都按当前规则）。
  因此**改了价目表，历史数字会随之变化**；`no_cost` 为 `true` 的记录始终按 0 处理。
- 累计口径（`free_quota` / `cumulative_tier` 的依据）：**同一账号、同一自然月内按追加顺序排在
  本条之前的全部记录**（JSONL 文件名字典序 → 文件内行序），不用时间戳判定先后 —— 时间戳只有
  秒精度，同一秒内的多条会互不可见，突发并发时累计偏小、额度少冲抵（费用偏高）。

### 月度额度与阶梯计价（`free_quota` / `cumulative_tier`）

`pricing.json` 的模型条目除 `tiers` 外还支持两个按"当月累计用量"生效的修饰符，累计口径为
**同账号、同自然月、按追加顺序排在本条之前的全部记录 token 之和（不区分模型与协议）**：

> 追加顺序 = JSONL 文件名（日期）字典序 → 文件内行序；**不用时间戳判定先后**（时间戳只有秒精度，
> 同一秒内的多条会互不可见，突发并发时累计偏小、额度少冲抵）。同账号的历史记录里，
> 失败记录（tokens 通常为 0）与其它服务的记录同样占位计入 —— 与写入侧完全同一口径。

| 字段 | 作用 | 语义 |
|---|---|---|
> 另有一个 `request` 分量（按次计费）：公式里有 `requests × request_price`，但**调用侧从不传请求数**
> （历史 Python 实现同样如此），因此当前**不参与计价**；要用按次计费需要先确认口径。

| `free_quota` | 按当月剩余额度**等比例缩放**本次价格 | `剩余 = max(0, 额度 - 已用)`；`ratio = min(1, 剩余 / 本次 tokens)`；本次价格 × `ratio`。即**额度内按全价、额度用尽后为 0 元**；累计未知（0）时按全价 |
| `cumulative_tier` | 按当月累计用量**分档覆盖**价格 | 命中第一个 `累计 <= upto` 的档位，用该档的 `override` 价格表；没有 `upto` 的档位作为兜底 |

> ⚠️ `free_quota` 的语义与"每月前 N tokens 免费、超出后按量计价"**相反**：用量越大价格越低，用满额度后当月不再计费。
> 这与历史 Python 实现逐项一致（同一提交引入、双端同构），属于既有口径而非移植偏差；未确认是产品本意，
> 因此保持现状并在此写明。**要表达"前 N 免费、超出按量"，请用 `cumulative_tier`**：
> 低档位把价格覆盖为 0、超出档位给正常价，效果等价且无需改代码。

**注意**：账号级条目（`accounts.<id>.models.<model>`）是**整体替换**而不是与全局条目合并 ——
账号条目里漏写 `free_quota` / `cumulative_tier` 就会静默失效（沿用全局价目表时不会继承这两个修饰符）。

### 模型价格按账号配置（pricing.json 的 accounts 段）

不同账号同一模型价格可能不同（如免费中转 vs 官方付费）。在 `pricing.json` 顶层加 `accounts` 段即可覆盖，键可为账号 `id` 或 `name`，结构与全局模型一致（`tiers[]`，CNY/百万 token）：

```json
{
  "accounts": {
    "acc-2": {
      "models": {
        "deepseek-v4-flash-free": { "tiers": [{ "input": 0, "output": 0 }] }
      }
    },
    "acc-3": {
      "models": {
        "deepseek-v4-flash": { "tiers": [{ "input": 1, "output": 2, "cache_hit": 0.02, "cache_miss": 1 }] }
      }
    }
  },
  "deepseek": { "models": { "deepseek-v4-flash": { "tiers": [{ "input": 1, "output": 2 }] } } }
}
```

**查找优先级：** `pricing.json["accounts"][账号 id/name][模型]` > 全局按模型名（provider 段）。未配置时价格为 0，与旧行为一致。计费同时生效于代理引擎与桌面统计面板（历史记录读取时按当前定价重算）。

### 订阅额度（OpenCode Go / ChatGPT Codex / GLM / OpenRouter）

订阅制服务（`services[].pricing` 为 `"none"` 或 `{"mode": "subscription"}`）不按 token 计费，
统计页费用卡自动隐藏，并改为在 **同一处** 展示该账号的订阅消耗 / 余量：

- 单个服务选中时：服务所属账号的额度卡直接显示在 KPI 下方；
- 「全部」视图时：所有订阅账号的额度卡集中成一张「订阅额度」网格，不再需要逐个服务切换。

额度数据由引擎 `GET /quota?account=<账号id>` 统一提供，支持以下适配器：

| 适配器 | 自动识别 / 显式 `quota_source` | 取数方式 | 展示窗口 |
|---|---|---|---|
| `opencode-go` | 域名 `opencode.ai` / `opencode-go` | 账号端点 `{base}/usage`（实际网关返回 rolling/weekly/monthly）；Cookie + 工作区页兜底 | rolling / weekly / monthly |
| `codex` | 域名 `chatgpt.com` / `codex`、`gpt`、`openai-codex` | `chatgpt.com/backend-api/wham/usage`（OAuth） | 5h 滚动 / 每周 / 余额 |
| `zai` | 域名 `bigmodel.cn`、`z.ai` / `glm-coding-plan` | 供应商 balance / plan 接口 | 余额 |
| `openrouter` | 域名 `openrouter.ai` / `openrouter` | `/api/v1/key` 或 credits | 余额 |
| `local` / `local-rolling-5h` | 默认 / 任意 | 本地 JSONL 聚合 | 请求数 / token 窗口 |

OpenCode Go 与 ChatGPT/Codex 都是订阅 OAuth 会话，平台没有公开的“API Key → 用量”接口。
可在账号配置里提供额度源（手动编辑 `config.json` 的 `accounts[].quota`）：

```json
{
  "accounts": [
    {
      "id": "acc-ocgo",
      "name": "OpenCode Go",
      "openai_url": "https://opencode.ai/zen/go/v1",
      "quota_source": "opencode-go",
      "quota": {
        "cookie": "auth=fe26...; oc_locale=zh",
        "workspace_id": "wrk_0123...",
        "url": "https://api.opencode.ai"
      }
    },
    {
      "id": "acc-chatgpt",
      "name": "ChatGPT Codex",
      "openai_url": "https://chatgpt.com/backend-api",
      "quota_source": "codex",
      "quota": {
        "token_file": "~/.codex/auth.json"
      }
    }
  ]
}
```

`codex` 适配器还可直接使用 `quota.access_token` / `quota.refresh_token`；`token_file` 支持
Codex CLI（`~/.codex/auth.json`）、pi（`~/.pi/agent/auth.json`）与 OpenCode
（`~/.local/share/opencode/auth.json`）三种常见的 OAuth 存储结构。额度查询失败会自动降级为
本地统计并标记 `stale`，不影响统计页与代理主流程。

### 转换矩阵（client × 账号端点）

| client | 账号只有 OpenAI 端点 | 账号只有 Anthropic 端点 | 双协议端点 |
|---|---|---|---|
| `anthropic`（Claude Code） | Anthropic→OpenAI 转换发送 | Anthropic 原生透传 | 透传 |
| `openai`（Codex） | Responses→Chat 透传 | **报错**（无 OpenAI 端点） | 透传 |
| `auto` | 按请求路径/格式自动识别 | 同左 | 同左 |

> 上表"报错"那格：引擎返回 400 并说明"账号没有 OpenAI 端点，无法接 /v1/chat/completions"。
> 面板在**保存时**就会拦住这个组合（提示补 `openai_url` 或改客户端形状），不必等运行时才发现；
> 端到端用例也钉住了"被拒绝的请求不会转发到上游"。缺少的转换是 chat→Anthropic 请求方向，
> 需要时再实现。

## 统计与费用

- **口径**：`缓存命中率 = 缓存读 / (缓存读 + 输入)`，对齐 Anthropic 官方定义
- **记录文件**：`cache_stats/YYYY-MM-DD.jsonl`（每次请求一条，路径由 `cache_stats_dir` 配置或 `CACHE_STATS_DIR` 环境变量决定）
- **聚合文件**：`cache_stats/summary/<服务>/YYYY-MM-DD.json`（逐小时汇总，含费用）
- **命令行查看**：`curl -H "Authorization: Bearer <token>" http://127.0.0.1:<port>/stats?period=day`
  （`hour` / `day` / `all`）。**聚合端口同样提供 `/stats`**：口径 = 该入口名下全部账号的汇总，
  与桌面端「聚合」视图一致；普通服务端口则是"该服务"的口径。费用一律按当前 `pricing.json` 逐条重算，
  记录里的 `no_cost` 快照（订阅制/免费账号写入的 `true`）优先于服务配置

- **Agent 用量**：按来源、模型和日期查看本地会话，支持趋势、时段排行、费用估算与 CSV 导出。[使用说明](docs/agent-collection.md)
- **桌面客户端**：统计页提供当前小时 / 今日 / 本月对比、逐小时 / 逐日图表、按模型分组统计、实时调用流，代理停止时历史数据仍可查看（直接读文件）。实时调用的行首标签按账号显示（单服务视图显示服务名），卡片当天有记录就展示。「按模型过滤」作用于整页统计——KPI 卡、性能条（耗时 / 首字 / 速度）、图表序列、用量拆分（「全部」看服务 / 「聚合」看账号）与实时调用流都会随所选模型收窄口径；下拉选项始终列出区间内全部模型。

> 费用为估算值，实际以平台账单为准。

## 支持平台

理论上支持所有 OpenAI 兼容的模型服务（DashScope、DeepSeek、Kimi、OpenAI 等），只需配置 `openai_base_url` 与 `openai_api_key`。

## 开发

```text
o2a-proxy/
├── engine/                  # o2a-engine 引擎二进制（tokio + axum）
├── crates/                  # 核心库
│   ├── o2a-config/          # 配置模型 / 路径解析 / 旧格式迁移
│   ├── o2a-convert/         # 协议转换（Anthropic ↔ OpenAI Chat / Responses）+ 流式翻译
│   ├── o2a-stats/           # 统计（JSONL / 聚合 / 计费重放）
│   ├── o2a-quota/           # 订阅额度适配器
│   ├── o2a-retry/           # 上游重试（退避 / 判定）
│   └── o2a-pricing/         # 定价（与桌面端共享实现）
├── pricing/                 # 定价 golden fixtures（双端共享）
├── scripts/                 # 升级彩排 / 统计迁移 / 端到端验证脚本
├── config.example.json      # 配置模板
├── pricing.json             # 模型定价
├── desktop/                 # Tauri 2 + Vue 3 桌面客户端
│   ├── src-tauri/           # Rust 后端（托盘 / 进程管理 / 统计聚合）
│   ├── src/                 # Vue 前端（面板 / 悬浮窗 / 图表）
│   └── scripts/             # 打包脚本（build-portable）
├── cache_stats/             # 统计数据（运行时生成，不提交）
└── logs/                    # 运行日志（运行时生成，不提交）
```

测试：

```bash
cargo test --workspace               # 引擎全量测试（转换矩阵 / 流式状态机 / 契约测试 / golden）
cd desktop/src-tauri && cargo test   # 桌面端 Rust 单测（进程管理 / 统计聚合 / 模型列表）
cd desktop && pnpm test:units        # 面板纯逻辑单测（聚合形状 / 统计归因 / 额度范围 / 账号默认值）

# 端到端：真起引擎进程 + 本地假上游，7 个脚本跑完给总账（改完引擎先 cargo build -p o2a-engine）
bash scripts/e2e/run-all.sh
REHEARSAL=1 bash scripts/e2e/run-all.sh   # 末尾再跑一次升级彩排（复用指定的引擎）
```

> 引擎契约测试用内置 mock 上游验证 SSE 事件序列与端点行为，不产生真实调用。
> `scripts/e2e/` 覆盖的是测试拿不到的那部分：真进程的启动/热重载换端口/信号关闭/看门狗跟随退出/
> 记录落地形态；固定用 19xxx 段端口，不碰常驻的 11010/11011，失败时日志留在 `/tmp/o2a-e2e.*`。

## 常见问题

### Q: 双击 exe 弹出「打开文件 - 安全警告：无法验证发布者」？

这是 Windows 的 **Attachment Manager** 在拦一道，不是程序本身报错，也不是杀毒软件：

- 触发条件是「文件带 **MOTW**（Mark-of-the-Web，即 `Zone.Identifier` 备用数据流）」**且**「exe 没有
  Authenticode 数字签名」。凡是从浏览器/微信/QQ 下载、或经网络共享拷来的 exe 都会带 MOTW，
  对话框里的「发送方」字段就是 MOTW 的痕迹；程序未签名 → 发行商显示「未知发布者」。
- 从本机构建目录直接拷出来的文件通常不带 MOTW，所以「自己编译自己双击」不会看到它。

两种解法：

```powershell
# 1) 只是本次要跑：解除单个文件的封锁（去掉 MOTW，不改二进制）
Unblock-File .\o2a-desktop.exe
# 批量：
Get-ChildItem .\*.exe | Unblock-File

# 2) 根治：给产物做代码签名（发行商显示为证书主体）
.\desktop\scripts\sign-windows.ps1
#   已有正式代码签名证书（OV/EV）时传指纹：
.\desktop\scripts\sign-windows.ps1 -Thumbprint <证书指纹>
```

`sign-windows.ps1` 的行为：没有现成证书时自动创建自签名码签名证书
（`CN=o2a-proxy Development`，5 年有效），装进**当前用户**的「受信任的根证书颁发机构」+
「受信任的发布者」，然后对产物做 SHA256 签名并加 DigiCert 时间戳，最后清掉 MOTW 并回读校验
（`Get-AuthenticodeSignature` 应为 `Valid`）。`desktop/scripts/build-portable.sh` 已把这一步
接在组装绿色目录之后，签的是真正分发的 `o2a-proxy.exe` + `o2a-engine.exe`
（`O2A_SKIP_SIGN=1` 可跳过，`O2A_SIGN_THUMBPRINT` 可指定正式证书）。

若目标 exe 正在运行（Windows 不允许写入正在执行的 exe），脚本会自动签同目录的副本再重命名替换，
原文件改名成 `*.exe.locked`（已被 `.gitignore` 屏蔽），退出程序后可删。

> 自签名证书**只在本机受信任**。要把产物发给别人，要么买正式证书，要么让对方先把脚本导出的
> `.cer`（默认落在 `%TEMP%\o2a-codesign.cer`）导入「受信任的发布者」。
> 证书/私钥导出文件（`*.cer`/`*.pfx`/`*.p12`/`*.pvk`）已在 `.gitignore` 中屏蔽，**绝不可入库**。

### Q: 程序启动了，但通知区域里没有托盘图标？

先看 exe 同目录的 `o2a-desktop.log`。如果里面有

```
WARN o2a_desktop_lib: 托盘图标未出现在通知区域…
```

或 `INFO o2a_desktop_lib: 托盘图标已注册到通知区域` 之外还提到完整性级别，多半是
**可执行文件或它所在的目录被加了显式完整性标签**：

```powershell
icacls .\o2a-desktop.exe        # 输出里有 `Mandatory Label\…Medium…` 行即为命中
```

Windows 在 `CreateProcess` 时按文件自身的完整性级别建令牌，于是进程以 Medium 运行；
当 `explorer.exe` 是 High 时，跨完整性级别的 `Shell_NotifyIconW(NIM_ADD)` 会被 UIPI
静默丢弃（`tray-icon` 0.24.2 在该调用失败后仍返回 `Ok`，应用侧看不到错误）。同源的
还有 Medium 进程访问不了 WebView2 用户数据目录，日志里会出现
`HRESULT(0x80070005) "拒绝访问。"`。

`icacls` 只能**设置**完整性级别、没有移除语法，用仓库里的脚本清：

```powershell
# 只诊断（打印带标签的文件 + o2a 进程与 explorer 的实时完整性级别）
powershell -NoProfile -ExecutionPolicy Bypass -File .\desktop\scripts\fix-integrity-label.ps1 -Report
# 递归清除仓库根下的显式标签，然后重启程序
powershell -NoProfile -ExecutionPolicy Bypass -File .\desktop\scripts\fix-integrity-label.ps1
```

这是**环境修复**，不是构建步骤：标签通常由外部沙箱 / 安全软件 / 磁盘迁移工具加在目录上，
正常 clone 出来的仓库不会有；若被再次加回，重跑脚本即可。

### Q: 为什么缓存命中率是 0？

部分模型不支持缓存，或请求内容没有重复。缓存命中率只在有缓存读时才有意义。

### Q: 如何切换模型？

修改 `config.json` 的 `model` / `override_model` 后重启代理；桌面客户端里也可直接编辑并保存。

### Q: 模型列表怎么来的？

客户端按服务 API 地址请求 `…/models` 端点获取，同一地址缓存复用；仅用于输入联想，不影响实际转发。

### 配置陷阱：保存时拦下 vs 运行时的表现

"能配出来"不等于"能跑通"。下表是几类常见组合的**保存时校验**与**运行时的实际行为**对照，
排查时先看这一栏，再去翻 `/status` 与日志：

| 情形 | 面板保存时 | 运行时（引擎） |
|---|---|---|
| 服务未绑定有效账号 / 主模型 `model` 为空 | 拦下 | 该服务不装载 |
| 端口与其它服务或聚合端口相同 | 拦下（含聚合端口） | 后绑定者失败并退出 |
| 服务备注 `comment` 重复 | 拦下 | 按该名字调用会走到歧义/候选逻辑（校验本应避免） |
| 聚合显示名与服务备注重名 | 拦下 | — |
| 聚合参与账号不存在 / `providers` 指向非已配置账号 | 拦下 | 该账号不参与；该条目不生效（引擎告警） |
| `entry.models` 里含空条目 | 拦下 | 空条目被忽略 |
| 账号没有任何端点（`openai_url` / `anthropic_url` 都空） | 拦下 | 账号不可用 |
| `client: openai` 但账号没有 `openai_url` | 拦下（提示补端点或改形状） | 400「账号没有 OpenAI 端点」 |
| `api` 与 `upstream_api` 都是 `openai-responses` | 保存提示（仅 Responses 客户端可接入） | Chat / Anthropic 入站 400 |
| 账号只有 Anthropic 端点、`client: auto` | 不拦 | Anthropic 客户端正常；**Chat 客户端 400** |
| `entry.models` 里的名字在运行时调不通 | 不拦 | 装配时剔除并告警，`/v1/models` 不列它 |
| 聚合没有任何可调用的对外名 | 不拦 | error 日志；`/v1/models` 为空、请求全 400 |
| 某参与账号的上游 `/models` 拉取失败 | 不拦 | `/status.upstream_failed` 列出该账号；裸名可能退化（有告警） |
| 服务已从配置删除、历史记录仍在 | 不拦 | 统计页该行标为「历史（已不在配置中）」 |
| `config.json` / `auth.json` / `service_ids.json` 内容损坏 | 拦下（拒绝保存，提示从 `.bak` 恢复） | 账号可能加载不到；请先修复文件 |

两个排障工具：`scripts/upgrade-rehearsal.sh`（用内置模拟数据与本地假上游检查升级链路，可用 `--source` 指定脱敏副本，
不碰你的数据与端口）、`scripts/migrate_stats_records.py`（旧统计批量迁移，默认 dry-run）。

## 安全说明

桌面保存会同时管理配置、凭据及相应备份。请把 `.txn` 事务文件、`.bak` 和 `.damaged-*` 副本都按密钥保护，不要把它们发到问题追踪系统。发生异常时，先保留整个数据目录和所有隐藏文件，再按[故障恢复指南](docs/desktop-guide.md)操作。诊断摘要与本地用量 CSV 是不同的导出，后者会包含模型和日期。


- **不要提交 `config.json`**：包含 API Key，已加入 `.gitignore`
- **建议启用 `auth_token`**：生产环境保护代理接口
- **限制访问**：默认只监听 `127.0.0.1`，不要暴露到公网
- **非回环监听必须有凭证**：服务级 `listen_host` 写成 `0.0.0.0` 等非回环地址、同时未设 `auth_token` 时，
  引擎**拒绝启动该服务**（否则同网段任何人都能用这个账号的额度）。要对外提供服务就填一个 `auth_token`，
  或把它拴在反向代理后面。
- **`/v1/messages/count_tokens` 本地回答**：该端点是上下文预算查询，不是生成请求。上游为 OpenAI chat 时
  没有对应端点，引擎按请求体本地估算后直接返回 `{"input_tokens": N}`（ASCII 约 4 字符/token、CJK 约
  1 字符/token，计入 system 与 tools schema）；上游为 Anthropic 原生（`api: anthropic-messages`）时照旧
  透传，由上游给出准确值。

## 许可证

MIT License
