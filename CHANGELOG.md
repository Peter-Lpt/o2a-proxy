# Changelog

本项目版本格式遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。桌面客户端版本同时记录于
`desktop/package.json`、`desktop/src-tauri/Cargo.toml`、`desktop/src-tauri/tauri.conf.json`（三处保持一致）。

## [Unreleased]

### 聚合范围与桌面导航

- 面板不再预先查询第一个账号。聚合候选按当前勾选手动拉取，入口路由单独刷新。单账号跳过重名检测，取消最后一项不会自动选中全部。账号 ID 与显示名冲突时优先使用 ID。
- 刷新路由前检查配置版本与参与名单。若刷新期间已热重载，旧结果不会覆盖新路由。
- 固定四个页面入口，保留服务选择、服务列表、页面滚动和 Agent 筛选。可以临时查看 Agent 后返回原编辑页继续处理草稿。
- Agent 新增常用时间快捷切换、组合筛选、排行内搜索、趋势柱分项预览和会话明细跳转。宽屏并排展示用量与趋势、排行与费用。来源管理支持搜索和折叠未检测到的来源。

### 配置安全和恢复

- 桌面与引擎共享配置和凭据的跨进程锁、回滚日志和备份校验。保存出错时回滚，重开时恢复未完成事务。旧窗口写入前检查版本，损坏时可从配对备份恢复并保留原件。
- 收紧新建凭据、临时文件和备份权限。面板反馈读写失败和恢复结果，收起敏感字段。Agent 可分别隐藏、暂停采集、清除指定来源索引。
- CI 加入前端单测、浏览器交互回归、引擎本地模拟上游与桌面后端测试。

### Agent 与桌面界面

- 新增自定日期、等长上期对比、日均用量、活跃天数与峰值。输入、输出、缓存读取和写入可分别查看趋势和排行。
- 展开会话与费用可按来源内的匿名会话查看用量。模型费用仅使用能确定归属的本地价格，区分估算值、明确零价与未知，按币种分别排序。可导出筛选后的每日 CSV。
- 未上报字段、旧快照和读取错误有单独提示。并发合并重复事件时按确定的顺序选择记录，索引超过容量时保留已读数据并提示。
- Agent 页新增输入、输出、缓存读写和缓存读取率。支持在 Agent 与模型排行间切换，按单个 Agent 查看模型分布，或固定趋势柱查看时段排行。详见[用量口径](docs/agent-collection.md)。
- 改进本地 Agent 用量索引的加载速度和完整性，去掉单轮 256MB 读取预算并提高事件上限。冷扫同一来源时最多并行读取 4 个文件，20 秒内切回页面可复用汇总，手动刷新可重新扫描。

### 引擎、诊断和发布

- 上游长时间无响应或客户端断开时结束流式读取。修复 Claude 超时和 Responses 明确失败、未完成事件被误记成功的问题。限制流式单行、阻塞发送及重试错误响应体的资源消耗。加载新配置失败时保留原有可用路由。
- 代理异常退出后提供诊断与手动重启。运行中轮转日志，限制查看范围并过滤敏感字段。帮助页可预览并导出不含原始日志、账号、地址和会话的诊断摘要。
- 首次使用可直接进入本地用量或配置账号。上游端点校验拒绝内嵌用户名和密码，账号连接测试改由用户点击触发。凭据切换账号或窗口失焦时重新隐藏。
- 升级彩排默认使用隔离样本。标签发布先复用 CI 并核对版本、内嵌引擎与许可文件。详见[桌面使用指南](docs/desktop-guide.md)与[验收清单](docs/release-readiness.md)。

## [0.5.0] - 2026-12-21

### Agent 与桌面界面

- 新增独立 Agent 页，按本地会话查看时段、模型和缓存用量，可选绑匹配的官方账号。详见[本地采集](docs/agent-collection.md)与[代理归属](docs/agent-routing.md)。
- 支持按来源自动显示、常显或隐藏。Codex、Claude Code 和 DeepSeek Harness 可使用当前 CLI 登录手动查询[官方额度](docs/agent-quota.md)。
- 统计筛选移至顶部，配置分组支持跳转，账号支持搜索与筛选。
- 修复异步统计竞态，调整深浅色主题的文字对比度。

### 代理归属与用量统计

- 代理引擎支持实例请求头和路径前缀，转发前剥离本地标识。统计增加事件、关联 ID、模型、路由与尝试次数等可选快照，兼容旧 JSONL。
- 按账号凭证和端点隔离额度缓存，统计重放区分缺少定价与已知零费用。
- 悬浮窗支持在窗内切换服务，修复小窗口裁切与空状态显示。

## [0.4.0] - 2026-12-21

### 新增（视频 / 语音：通用媒体模型适配）

- **新增入站协议 `api: openai-videos`**：`POST /v1/videos`（创建）、`GET /v1/videos/{id}`
  （查询）、`GET /v1/videos/{id}/content`（内容）。上游 `upstream_api: openai-videos`（默认）
  整包透传，或 `dashscope-videos` 转 DashScope 异步视频任务：创建时补 `X-DashScope-Async: enable`，
  `prompt` / `input_reference.image_url` / `seconds` / `size` 映射到 `input` 与
  `parameters.duration|ratio|resolution`，查询 `GET {origin}/api/v1/tasks/{task_id}`，
  `task_status` 转 OpenAI Video 状态并带 `video_url`。新增 `accounts[].video_url`。
- **新增入站协议 `api: openai-audio`**：`POST /v1/audio/speech`（JSON → 音频二进制）、
  `POST /v1/audio/transcriptions`（multipart，`file` 字段）、`POST /v1/audio/translations`
  （仅 OpenAI 透传）。上游 `openai-audio`（默认）整包透传（transcription 保留原始 multipart
  字节与 Content-Type）；`dashscope-audio` 转 DashScope TTS（`input` → `input.text`、`voice`、
  `response_format`→`format` 等；支持 `audio.url` 下载 / `audio.data` base64）与 ASR
  （`file` → data URI、`prompt` → input_text、`parameters.format/sample_rate/language`，
  响应转 `text` / `verbose_json` / `srt` / `vtt`）。新增 `accounts[].speech_url`、
  `accounts[].transcription_url`。
- **URL 归一化**：`normalize_video_url` / `normalize_speech_url` / `normalize_transcription_url`
  （显式完整 URL 原样保留；`/chat/completions` 换对应后缀、`/v1` base 自动补后缀；空则从
  `openai_url` 推导）。`Account::valid()` 也认只有媒体端点的账号。
- **统一入口**：`Proto::Videos` / `Proto::Audio`；按 `entry.models` 白名单选模型。
  视频入口创建响应的 `video.id` 带 `<服务id>__o2a__` 前缀（查询/内容靠前缀找回成员服务，
  请原样使用）；音频 transcription 从 multipart 的 `model` 字段选服务（别名改写只改 model）。
  非对应协议服务收到媒体路径 400；`/v1/images/edits`、`/v1/videos` 子路径、`/v1/audio/*`
  不认识路径 404。
- **桌面端**：服务 `api` / `upstream_api` 下拉新增视频与音频枚举，媒体 api 才显示上游协议；
  账号页新增 `video_url` / `speech_url` / `transcription_url` 编辑与展示；校验 / 归一化把媒体
  端点计入「至少一个端点」，媒体服务不再被「必须配置 openai_url」误拦，并默认写对应
  `upstream_api`。
- **限制**：视频列表/删除/remix 未接入；`file_id` 不支持（`input_reference.image_url` 可传
  URL/data URL）；视频/语音不支持 `stream`（DashScope TTS 的 `stream_format=sse`、transcription
  `stream=true` 明确拒绝）；`dashscope-audio` 不支持 `/v1/audio/translations`。媒体类 `usage`
  不是统一 token 口径，暂不写入 token 统计。此次**未调用真实模型**，仅本地 mock e2e 与转换单测。
- **验证**：`cargo test --workspace` 全绿、`cargo check --workspace --all-targets` 通过；
  desktop `npm run test:units` 与 `npx vue-tsc --noEmit` 通过。

### 新增（图片生成：通用图片模型适配 `/v1/images/generations`）

- **新增 OpenAI Images 兼容入站协议 `api: openai-images`**（独立端口与统一入口均可用，仅同步非流式）：
  `POST /v1/images/generations`，支持 `prompt`、`image`（单张/多张 URL 或 data URL，图生图用它）、
  `n`、`size`、`response_format`（`url` / `b64_json`）、`negative_prompt`、`seed`、`prompt_extend`、
  `prompt_extend_mode`、`enable_thinking`、`watermark`。`/v1/images/edits`、`/v1/images/variations`
  等 multipart 端点明确 404；非图片服务收到图片路径返回 400 并提示把服务 `api` 设为 `openai-images`，
  不静默当 chat 处理。`stream: true` 与缺 `prompt` 返回 OpenAI `invalid_request_error`。
- **两种上游**：`upstream_api: openai-images`（默认，OpenAI Images 兼容整包透传；`image_url` 留空时
  由 `openai_url` 推导 `/images/generations`）与 `upstream_api: dashscope-images`（转阿里云百炼
  DashScope 原生 `multimodal-generation`，请求按 `prompt`→`{text}`、`image`→`{image}` 块 + `parameters`
  映射（`size` 的 `x`→`*`），响应 `output.choices[].message.content[].image` → `{created,data,usage}`；
  原生错误 `{code,message,request_id}` → OpenAI error）。新增 `accounts[].image_url` 账号字段，
  `Account::valid()` 也认只有图片端点的账号。
- **统一入口**：`Proto::Images`，`/v1/images/generations` 按模型名路由并复用服务级白名单 / 别名 /
  `override_model`；服务未声明 `api=openai-images` 时拒绝。入口 `/` 发现清单同步加该端点。
- **桌面端**：服务 `api` 选项新增 `openai-images`，`upstream_api` 新增 `openai-images` /
  `dashscope-images` 并在图片 api 下显示；账号页新增 `image_url` 编辑与展示、第三类端点徽章；
  保存校验把图片端点计入「至少一个端点」，图片服务不再被「必须配置 openai_url」误拦；保存归一化时
  图片服务缺省 `upstream_api` 写成 `openai-images`（仍是 OpenAI Images 透传）。
- **文档**：README 新增「图片生成（通用图片模型适配）」小节（qwen-image-3.0 的 DashScope 原生配置 +
  curl 示例、两种上游对照、限制）；`config.example.json` 增加 `image_url` 与两种图片服务样例。
- **限制**：图片 `usage` 是图片计数而非 token，目前不写 token 统计。
- **验证**：`cargo test --workspace` 全绿；`cargo check --workspace --all-targets` 通过；
  desktop `npm run test:units` 与 `npx vue-tsc --noEmit` 通过（新增单测覆盖请求/响应转换、路径、
  配置解析、入口 e2e 路由/拒绝/DashScope 转换）。

### 变更（聚合页：状态总览、上游退化可见、保存与重启）

- **页面顶部新增「聚合状态」总览**：状态 / 端口 / 参与账号 / 对外名 / 上游名 / 拉取于 六格，
  不用再翻到底部账号区拼现状。监听中「对外名」直接取引擎上报的 `status.entry.task.names`
  （即 `/v1/models` 真正可路由的候选数），不再用面板缓存估算；未监听时才回退成 `≈N`
  并注明是估算值。监听中为 0 会标黄——名字表空等于入口不可用。
- **上游退化终于可见**：`upstream_cached`（拉取失败、用落盘缓存补名的账号）此前永远不显示——
  提示条只认 `upstream_failed`，而引擎把缓存兜底的账号从 failed 里摘掉了，两者互斥。
  现在合并展示失败与缓存两档（红 / 琥珀），账号行分别标「上游拉取失败」「上游缓存」，
  「上游名」格按 `ready` 变黄；`models_fetched_at` 从 RFC3339 UTC 转本地 `MM-DD HH:mm`。
- **↻ 真的刷新引擎名字表**：新增 Tauri 命令 `refresh_entry_models` → 引擎
  `POST /_refresh_models`，先让入口重拉上游、再拉各账号的前端候选（白名单与重名检测读这份）。
  两步相互独立：引擎刷新失败也会继续拉候选，最后合并成一条提示；按钮加独立 busy 防重入。
- **底部固定动作栏**：脏计数、打开 `config.json`、丢弃、保存并重启 / 停止 / 启动、保存配置。
  保存校验失败时在页首红条逐条列出（不再只有一条 toast），错误项滚动可见。
- **端口不一致会说清楚**：改了端口但进程还在旧端口监听时提示「配置端口是 X，进程还在 Y 上监听」；
  未监听时端口格与接入地址改用配置端口，复制出去的地址不会停在旧端口。
- **重名指定提供方不再暴露内部 id**：下拉改为「不指定 · 都加前缀」+ 该名字的提供方账号名，
  去掉 `allow-custom`（以前会显示 `acc-4` 这种内部键，还会让用户以为可以手填）。
- **修 `modelCache` 非响应式**：`Map` 的写入不触发 computed，点 ↻ 拉取成功后候选列表与重名检测
  仍显示旧值（拉取前「重名 0 处」、拉取后还是 0）。新增 `modelCacheVersion` 版本号，写入即 bump。
- devmock 同步保真：入口端口随保存的配置变化（否则「保存并重启」后端口不一致提示永远消不掉），
  `ENTRY_TASK` 补上 `names` / `upstream_cached`，并与参与账号自洽（一个失败、一个缓存）。
- **白名单多选器已选项置顶**：勾了三个再想取消，此前得在全部候选里翻找。现在下拉把已选项单独成组
  放在最上面（「已选 3」/「其他」，发丝线分隔），打开即可连点取消；主模型仍恒在最上且带「主模型」标。
  只改**展示**顺序：`modelValue` 仍是勾选顺序（即 `/v1/models` 顺序），取消或新增都不会打乱其余已选项的先后。
  搜索/通配前缀照旧生效，两组各自按命中过滤。

### 修复（打包内嵌引擎与 `/_refresh_models` 报 400）

- **面板点 ↻ 报 `400 invalid json`**：端点本身没坏，是 `o2a-proxy.app` 里嵌的引擎太旧
  （10 月 2 日那份，不认 `POST /_refresh_models`，未知 POST 落到聊天处理器解析 JSON）。
  根因是构建命令的 `--target-dir ../../target` 由 Tauri 在 `desktop/` 下执行，解析到了**仓库外**的
  `demo/target`；而平台配置的 `resources` 相对 `src-tauri/` 解析、仍从仓库根 `target/release` 取件——
  新引擎编在 A 处、旧引擎从 B 处打进包，构建全绿却功能对不上。改为 `--target-dir ../target` 后两处同指一处；
  新增单测按两侧各自的 cwd 做词法归一并断言目录一致，构建路径再漂移会先红。
- **刷新失败的提示能照着做**：此前把 ureq 的 `Display` 原样拼进 toast，用户看到的是
  `聚合:11010 · http://127.0.0.1:11010/_refresh_models: status code 400` —— 一条内部 URL。
  现在按状态码翻译并附响应体首行：400/404/405 明确说「该引擎多半是旧版本（不认得 POST /_refresh_models）」
  并提示面板与引擎必须同版本；500 保留引擎自己的错误（如上游超时）；超长响应体只取首行并截断。

### 新增（`/v1/models`：`?shape=` 逃生门、来源标注、落盘缓存、`/_refresh_models`）

- **`?shape=openai|anthropic`（也认 `claude` / `oai`）**：此前形状只看请求头（`anthropic-version`，
  或只带 `x-api-key` 的 Claude Code），而实现文档里早就写着 `?shape=anthropic`
  可用——实际参数被忽略。现在显式参数**优先于**头部启发式，作为误判的逃生门（用 `x-api-key`
  认证的 OpenAI 客户端以前会被判成 Anthropic 形状且无法翻回来）。大小写与 URL 编码都正常，
  未知值降级为启发式并留 debug 日志。
- **入口与单服务端口共用一套渲染（`engine/src/models.rs`）**：两处此前各写一份，入口的 OpenAI 形状
  连 `owned_by` 都没有、`created_at` 每请求现算（客户端把同一模型当成"刚刚上线"）。现在条目元数据
  在**装配期**定型（`ModelMeta`），`created_at` 用进程级一次时间戳，请求期只序列化。单服务端口也因此
  补齐了 Anthropic 形状（Claude Code 指向单服务端口时下拉此前是空的）。
- **`/v1/models` 顶层带 `catalog`（来源/新鲜度自报家门）**：`source`（`upstream` / `degraded`）、
  `stale`、`names`、`upstream_names`，降级时附 `failed_accounts` / `cached_accounts`，并带最近一次
  拉取时间 `fetched_at`。此前 `/status` 里的 `upstream_failed` 在 models 响应里完全看不见——
  客户端以为名字表是完整的。`/status` 同步新增 `upstream_cached` 与 `models_fetched_at`。
- **上游名字落盘缓存 + 离线兜底**：名字表写 `models-cache.json`（与 `pricing.json` 同口径解析路径，
  可用 `O2A_MODELS_CACHE` 覆盖）。某账号本次拉取失败时沿用缓存里的名字并在日志/`catalog` 标注
  「可能已过期」，失败清单里摘掉它（改记 `cached`）；**全失败不写盘**，避免把好名单清空。
  此前「重启 + 上游全挂」会得到空名字表：入口照样绑端口，但 `/v1/models` 空、所有请求 400。
- **`POST /_refresh_models`**：只重拉各账号上游 `/models` 并替换名字表，**不重读配置、不重建转发单元、
  不动端口与连接池**——上游新上模型时比 `POST /_reload` 轻得多（后者会重建每个 `ServiceState`）。
  刷新后名字表为空则**不提交**（宁可留旧表，也不把入口刷成不可用）。需凭证；已列入根路径发现清单。
- **装配期名字表不变式**：装配完成后逐个 `resolve` 校验对外名，内部出现「广告了却不可路由」的名字
  直接 error 日志——结构性消除「`/v1/models` 列出调不通的名字」这类事故（历史上 qoder2api-hub 就栽在
  这里：显示名被原样当上游 key 发出，静默按 auto 路由计费）。
- 验证：`cargo test --workspace` 全绿（引擎 204 单测 + 19 集成），新增 6 例覆盖形状覆盖、catalog
  标注、缓存兜底、缓存不被清空、`/_refresh_models` 生效与鉴权；`cargo clippy --workspace --all-targets`
  与 `cargo fmt --check` 干净。真机冒烟：`--entry` 起桩上游，`?shape=` 双向覆盖生效，`POST
  /_refresh_models` 把 `old-model` 换成 `new-model` 且 `fetched_at` 更新，无 token 401。

### 修复（托盘图标不显示）

- **托盘图标不显示**：真正的失败点是 `Shell_NotifyIconW(NIM_ADD)` 被 UIPI 静默拒绝，
  而非图标资源或托盘菜单。原因是可执行文件或其所在目录被附加了显式完整性标签
  （`icacls <path>` 可见 `Mandatory Label\Medium Mandatory Level:(OI)(CI)(NW)`），
  Windows 在 CreateProcess 时以文件自身的 IL 建令牌，于是进程以 Medium 运行；当
  `explorer.exe` 是 High 时，跨完整性级别的托盘注册会返回 `ERROR_ACCESS_DENIED(5)`。
  `tray-icon` 0.24.2 在该调用失败后只留注释、仍返回 `Ok`（
  `src/platform_impl/windows/mod.rs:153`），应用侧完全静默。
  - `icacls` 只能**设置**完整性级别、无法移除，需用 `SetNamedSecurityInfoW` 配合
    `LABEL_SECURITY_INFORMATION` 把 SACL 的标签项清空；清除后进程回到 High，图标立即出现。
    这一步已脚本化：`desktop/scripts/fix-integrity-label.ps1`（`-Report` 只诊断，
    不带参数则递归清除；同时打印 o2a 进程与 explorer 的实时完整性级别便于对照）。
    这是**环境修复**而非构建步骤——标签通常由外部沙箱/安全软件/磁盘迁移工具加在目录上，
    正常 clone 出来的仓库不会有；若被再次加回，重跑脚本即可。
  - 顺带修掉同源问题：Medium IL 下 WebView2 访问不了用户数据目录，
    `tauri-runtime-wry` 报 `HRESULT(0x80070005) "拒绝访问。"`、窗口建不出来；清标签后一并消失。
- **托盘注册自检**：启动时用 `TrayIcon::rect()`（内部 `Shell_NotifyIconGetRect`）反查
  真实登记状态。`NIM_ADD` 是投递给 explorer 的跨进程调用，刚 `build()` 完可能还没被
  处理，因此查不到时再延迟 2s 复核一次，只把复核仍失败的情况判为故障。
- **失败原因自动归因**：判为故障时读本进程与 `GetShellWindow()` 所属进程（explorer）
  的 `TokenIntegrityLevel`，两边 IL 一起写进日志。低于 explorer 时直接给出
  「`Shell_NotifyIcon` 被 UIPI 丢弃」的结论与修复脚本路径，而不是只报一句
  「未出现在通知区域」；两边一致时则指向资源管理器异常。实测 Medium 进程读取 High
  explorer 的令牌信息没有问题（`OpenProcess` 只需 `PROCESS_QUERY_LIMITED_INFORMATION`）。
- **托盘 tooltip 初始值**：`TrayIconBuilder::tooltip("o2a-proxy")`，并在 setup 末尾同步
  刷新为真实运行状态（原先只有服务启停时才设置，启动后到第一次操作前通知区域里
  是一条无名空白项）。

### 修复（经代理后长回答被输出上限截断）

- **未声明 `max_tokens` 时不再凭空注入 4096**：旧实现把服务级 `max_tokens` 缺省兜成
  `4096`，并在 `/v1/chat/completions`、Responses→Chat 转换、透传分支里一律补写
  `max_tokens`/`max_output_tokens`。上游（如 workbuddy-proxy）本有自己的缺省输出预算，
  被这个猜出来的小数字压小之后，稍长的回答就会被上游按 `length` 收尾，客户端显示
  「已达到输出 token 上限，回答被截断」。同一请求直连上游不截断、经代理才截断，根因即此。
  - `o2a-config`：`Service.max_tokens` 改为 `Option<i64>`；装载口径为
    「显式 `max_tokens` > `context_1m` 兜底 `1000000` > 未声明（`None`）」，非法值告警后
    按未声明处理。`PROXY_MAX_TOKENS` 未设置同样为 `None`；`entry_service_from_block`
    不再硬编码 `4096`。
  - `o2a-convert`：`convert_request` 与 `responses_to_chat` 仅在服务声明了上限时才写
    `max_tokens`；客户端自带的上限仍然优先。
  - `engine/proxy.rs`：透传分支只在声明了上限时补键，未声明则原样转发。
  - 桌面端：新建服务时 `max_tokens` 不再预填 `4096`（留空 = 未声明）；服务页输入框
    改为「留空 = 交上游缺省」的提示与占位符，避免用户新建服务时被默认值带上 4096。
  - 兼容性：显式配置了 `max_tokens` 的服务行为完全不变。

### 修复（桌面端双击启动后看不到界面）

- **面板一闪而过 / 只剩托盘图标**：`panel_events` 里 `Focused(false)` 会立刻收起面板（托盘弹层语义），
  但 Windows 有前台锁——双击 exe 启动时本进程不是前台进程，`set_focus()` 只能让任务栏闪一下，
  抢不到前台 → 面板 `show()` 后 1ms 内就收到 `Focused(false)` 被当场 hide。现改为「程序化显示后
  1.5s 宽限期内忽略失焦自动收起」（`PANEL_SHOW_GUARD_MS` / `mark_panel_shown` / `panel_show_guarded`），
  用户手动点外部仍然立即收起，热键唤出同样享受宽限期。
- **setup 阶段调 getter 导致双击闪退**：`position_panel` 内部用 `outer_size()` / `current_monitor()`，
  它们在 `tauri-runtime-wry` 里是 getter（`send_user_message` + `rx.recv()`），setup 阶段事件循环尚未
  运行 → `Error::FailedToReceiveMessage`（"failed to receive message from webview"）被 `?` 抛成
  setup hook 错误，进程直接 panic 退出。现在启动路径只用 setter（`show`/`set_focus`），定位推迟到
  事件循环启动后（`spawn_blocking` 延迟 120ms）再按鼠标位置/工作区贴边；`position_panel` 的 Windows
  分支全部改为失败降级（getter 取不到就用 `GetSystemMetrics` 主屏尺寸 + 创建时声明的 430×740 兜底），
  `toggle_panel` 里也不再 `?` 阻断显示。
- **悬浮窗必须在 `panel.show()` 之前创建**：新建 HWND 会抢一次前台，若先 show 再建悬浮窗，
  面板刚可见就被 `Focused(false)` 收起。已把 `create_float_window` 提到 show 之前，并加注释固化顺序。
- **release 构建缺 `custom-protocol` feature → 面板空白**：不启用时 tauri 的 `build.rs` 认为 `cfg(dev)`
  为真，`generate_context!` 去加载 devUrl（`http://localhost:5174`），双击 exe 只能看到空白页
  （或像「没启动」）。`desktop/src-tauri/Cargo.toml` 补上 `[features] custom-protocol = ["tauri/custom-protocol"]`，
  直接用 `cargo build` 时必须显式 `--features custom-protocol`（`npx tauri build` 会自动带上）。
- **新增 `desktop/src-tauri/src/logsetup.rs`**：极简文件 logger + panic hook，写 exe 同目录 `o2a-desktop.log`。
  `tauri-runtime-wry` 把窗口/WebView 创建失败一律走 `log::error!`，而 release 版
  `windows_subsystem = "windows"` 没有控制台、desktop crate 原先也没装 logger，这类失败完全静默，
  表现为「进程活着但没有窗口」。开关：`O2A_LOG` = off | error | warn | info（默认）| debug | trace，
  日志路径可用 `O2A_LOG_FILE` 覆盖。
- **全局快捷键注册失败不再静默**：`Ctrl+Alt+O` / `Ctrl+Alt+F` 被占用时（实测这两个组合在本机已被
  其它程序占用，`RegisterHotKey` 返回 `ERROR_HOTKEY_ALREADY_REGISTERED(1409)`）改为 `log::warn!`
  落盘，并把成功也记一条 `log::info!`，便于用户排查「按了没反应」。

### 修复（聚合页统计恒为「暂无数据」）

- **入口服务 id 被写成前端选择键**：旧版本把 `__entry__`（聚合页的 UI 选择键）写进了
  `services[]` 入口服务的 `id`。前端统计查询在 `entryShape` 里把保留串回退成 `svc-entry`，
  引擎却按 `__entry__` 记日志，按 id、按名都匹配不上——聚合页永远查不到 11010 的流量
  （历史记录同样丢）。四处收口：
  - `o2a-config`：装载与 `normalize_entry_service` 把 `__entry__` / `__all__` 这类保留串
    归一到 `ENTRY_SERVICE_ID`（新增 `is_reserved_service_id` / `RESERVED_SERVICE_IDS`）；
    保存管线的 `canonicalize_entry_shape` 因此会顺手修好磁盘上的脏 id。
  - 命令层 `resolve_service_name`：先判入口身份（id / 保留串 / 显示名）再翻译成当前显示名，
    运行中的旧配置不必等引擎重启就能查到聚合统计。
  - `o2a-stats` 读取层：把那批以保留串为 `service_id` 的历史记录别名到入口当前显示名，
    入口改名后历史统计也不失联。
  - 引擎装载选择 `matches_filter`：入口服务额外接受旧选择键 `__entry__`。旧进程带着旧
    `--service` 过滤器收到新配置（id 已规范化成 `svc-entry`）时精确匹配落空，diff 会停掉
    入口且没有新服务顶上，11010 直接死掉——迁移期必须让旧键继续命中入口。

### 修复（聚合白名单里含 `/` 的模型名被丢弃）

- **`entry.models` 条目本身就是完整模型名时不再「不可解析」**：有些上游按全名发布模型
  （如 `ZHIPU/GLM-5.3-Flash`），旧实现一律把 `/` 前段当账号名/服务名前缀解析，认不出就
  告警并从白名单剔除——`/v1/models` 里少一个模型，客户端调用直接 400。现在前缀认不出时
  先看整串是否为参与账号发布的裸名（`acct_bare`），是则按裸名放行（请求侧 `resolve_raw`
  第 0 步同口径），仍认不出才告警。

### 修复（上游失败不再静默）

- **请求级超时全覆盖**：此前只有 120s 建连超时与 600s 流读间隔，非流式响应体、流式首字节、响应头
  等待都无上限——上游挂死时客户端永久转圈。现在统一为：响应头 120s、流式首字节 120s、
  流读间隔 600s、非流式响应体 300s，失败一律映射为 `UpstreamFailure`（日志、统计 `error` 字段、
  客户端状态码取自同一分类）。日志里那句失实的 `timeout=120s` 也随之删掉。
- **非流式读失败改为 502**：上游返回 200 但连接断开时，`bytes()/text()` 的错误被吞掉，
  客户端收到一个 200 + 空 body。claude 非流式、codex passthrough / responses 非流式、direct 非流式
  四条路径统一改为显式 502 并记统计。
- **流收尾语义统一**：新增 `ChunkTranslator::on_error()`——失败时补齐终止帧（未开块则先补
  `message_start`），客户端拿到的是可解析的错误而不是挂起的流；上游 200 但一个事件都没发
  （空流）不再被当成成功；codex/direct 的流内错误改为按入站协议形状发错误帧（OpenAI 形状 vs
  Anthropic 形状），不再拿 Anthropic 的 `type=error` 去糊 Codex。
- **客户端断连与流内错误都进统计**：claude 断连此前一条记录都不写；codex/direct 把上游读错误记成
  `ok`；direct 在无 usage 的失败下完全不写记录。现在三路都把终态（含 `client disconnected`）写进统计。
- **多模态不再静默丢弃**：Anthropic `image` / `document` 块此前被 `_ => {}` 无声吃掉，
  甚至整条消息消失；现在丢弃会打 WARN（含块类型），不再需要用户自己猜。
- **`/v1/messages/count_tokens` 不再变成一次付费生成**：该端点只是上下文预算查询，此前被当成普通
  Anthropic 请求转发，客户端白花一次调用（最多 4096 输出 token）、用量还写进账单。现在非 Anthropic
  原生上游一律本地估算后返回 `{"input_tokens": N}`（[`o2a_convert::estimate_input_tokens`]）。
- **`retention_days: 0` 不再删光历史**：原先 `max(0)` 让 cutoff 等于“现在”，启动一次就把全部统计
  文件清空；现在 `<= 0` 表示不清理。
- **锁毒化不再造成永久故障**：21 处 `RwLock/Mutex .. .unwrap()` 改为 `unwrap_or_else(|e| e.into_inner())`
  ——一次 panic 不应让整个服务（或面板统计）之后永远不可用。
- **日志截断不再可能 panic**：14 处 `&err[..len().min(N)]` 换成按字符边界截断的 `upstream::clip`。
- **认证令牌改为常量时间比较**。
- **桌面端提示说实话**：配置保存后“已写入并热加载”不再无条件报成功——`auth_token` / 上游重试 /
  可见模型白名单这三类“需重启生效”的字段有改动时会明确说明。
- **桌面端 Esc 分层**：确认弹层内按 Esc 现在会关闭弹层（此前无响应）；下拉/多选打开时按 Esc
  不再连整个面板一起关掉。
- **连接层失败不再「一次就 502、且只有一句顶层文案」**：上游 `send()` 的 `reqwest::Error` 此前
  被压成 `e.to_string()` 直接落 502——既丢掉了 DNS / TLS / 连接被拒 / 对端 reset 的区别
  （线上只能靠抓包定位），也没有任何重试，一次网络抖动就等于一次客户端失败。现在：
  `UpstreamFailure::Send` 改为 `{ msg, chain }`（客户端文案与统计口径不变，日志改打递归
  `.source()` 链）；`retry.enabled=true` 时**连接层瞬态失败按同一份退避预算重放**
  （`Backoff` / `max_attempts` 与 HTTP 级重试同口径，预算独立计算；`Headers`/`Read`/`FirstByte`
  不重放——它们都发生在响应头之后或已卡满超时，重放只会把下游等待翻倍）。重试关闭时仍是单发 502，
  透传语义不变。

### 变更

- **清理死代码与冗余配置**（全仓，逐项经引用计数确认零消费者）：
  - `desktop/src/transport.ts`：删掉自研 wry 外壳的 HTTP 桥接分支（`window.__O2A_WRY__` /
    `fetch /invoke` / `o2a://event`）、`Host` 联合类型里的 `"wry"`、`WryBridge` 等。那版 Rust 实现
    （原 `crates/o2a-desktop-wry`）早已删除，`host` 恒不为 `"wry"`，整条链路从入口就不可能被走到。
    随之删除 `desktop/src/api.ts` 的 `pickPath`（Rust 侧 `generate_handler!` 里从来没有 `pick_path`
    命令，唯一调用点在 `ServicesView.vue` 的 wry 分支里）。
  - `desktop/src/styles.css`：删 `.seg` / `.seg-btn`（3 条变体）/ `.ms-row .n.meta-sm` /
    `.live-title .live-tag` / `.loc-path` / `.acc-hint-row` 共 7 处零引用样式。
  - `desktop/src/components/Icon.vue`：删 `check` / `edit` / `arrow-up` / `arrow-down` 4 个零使用
    图标分支（`<Icon>` 的 24 个分支里仅此 4 个无人引用）。
  - `engine/tests/entry_cli_e2e.rs`：`Engine.log` 字段仅在 `#[cfg(unix)]` 的 SIGTERM 用例里被读，
    Windows 上恒为 `never read`，改为 `#[cfg(unix)]` 条件字段，消掉全仓唯一一条 clippy 告警。
  - `desktop/scripts/dev-dual.ps1`：去掉对 `o2a-desktop-new.exe` 的探测——该文件已不存在，
    回退分支是幽灵；`.gitignore` 里的 `o2a-desktop-new.exe` / `o2a-desktop.exe.bak` /
    `config.json.bak` / `proxy_*.log` / 重复的 `.pi-subagents/` 一并删除（均被 `*.bak`、`*.log`
    或前一条规则完全覆盖）。
  - `desktop/README.md`：原内容是 Vue 脚手架模板原文（"This template should help get you started…"），
    换成桌面端的实际开发 / 构建 / 脚本 / 排障说明。
  - `README.md` 开发目录树补上漏列的 `crates/o2a-retry`。
- **删除死代码**（`desktop/src-tauri`）：`src/pricing.rs` 是 o2a-pricing crate 的薄转发层
  （34 行，只有一则 re-export 加一条绑定用例）。桌面端的计价调用点在 4440251 把记录级费用
  重放收进 `o2a-stats` 之后全部消失，该模块只剩「re-export 供 tests 用」这一个理由，而
  `Cargo.toml` 里的 `o2a-pricing` 依赖也仅被这一处间接使用。整块删除，`mod pricing;` 与
  该依赖条目一并去掉，桌面 crate 少编一个 workspace crate。
- **非回环监听 + 无凭证的服务拒绝启动**（安全）：`listen_host` 非 `127.0.0.1`/`localhost`/`::1` 且
  `auth_token` 为空时，引擎拒绝绑定并报出修改方式。此前这种服务会把账号额度对同网段开放，
  而面板与账单上看不出异常。
- **上游重试闭包签名**：`retry_upstream` 的 `send` 闭包改为返回 `Result<Response, String>`，
  以便把超时也纳入“可重试的网络抖动”判定。

### 构建 / CI

- **Windows 产物代码签名（消除「无法验证发布者」安全警告）**：新增 `desktop/scripts/sign-windows.ps1`，
  对 exe 做 Authenticode 签名 + DigiCert 时间戳并清除 MOTW。双击时弹出的
  「打开文件 - 安全警告 / 无法验证发布者 / 未知发布者」是 Windows Attachment Manager 对
  「带 MOTW 且未签名的 exe」的拦截，不是程序缺陷；签名缺失是「未知发布者」的直接原因。
  脚本在没有正式证书时会自建 `CN=o2a-proxy Development` 自签名码签名证书（5 年），装入
  **当前用户**的「受信任的根证书颁发机构」+「受信任的发布者」，签名后回读校验应为 `Valid`。
  `desktop/scripts/build-portable.sh` 在组装完绿色目录之后签分发产物
  （`o2a-proxy.exe` + `o2a-engine.exe`；`O2A_SKIP_SIGN=1` 跳过，`O2A_SIGN_THUMBPRINT` 指定正式证书）。
  对正在运行、无法写入的 exe，脚本会自动改用「副本签名 + 重命名热替换」（旧文件留 `*.exe.locked`，
  退出程序后可删，已加入 `.gitignore`）。
  `.gitignore` 补 `*.cer`/`*.pfx`/`*.p12`/`*.pvk`，防止证书私钥误入库。
- CI 新增：`cargo fmt --check`、桌面 `desktop/src-tauri` 的 `cargo test`（此前只有 `cargo check`，
  21 例单测从未真正跑过）、`cargo fmt --check` 与 RustSec `audit` 任务；版本一致性检查补上
  workspace 级 `[workspace.package] version`。


### 新增

- **顶层 `proxy` 块（上游出网代理）**：不开 TUN 时「只有认系统代理或 `*_PROXY` 环境变量的进程
  才走代理」，而 reqwest **不读** Windows WinHTTP/IE 代理设置、代理软件默认也不写环境变量——
  引擎因此静默直连，墙外上游（如 opencode.ai 实测直连 504 不可达）必然失败。现在可在 config 里
  显式指定：`{"proxy": {"enabled": true, "url": "http://127.0.0.1:6789", "no_proxy": []}}`
  （`http://` 与 `socks5://` 都支持）。环境变量优先：`O2A_PROXY_URL` > `HTTPS_PROXY` > `HTTP_PROXY`
  > `ALL_PROXY`（命中即启用）；`no_proxy` 缺省沿用 `NO_PROXY`，并恒自动补上
  `127.0.0.1`/`localhost`/`::1`（本地上游不能被代理吞掉）。生效范围覆盖**所有**上游出网 client：
  各服务转发与统一入口拉 `/models`；启动日志固定打印一行生效结论（关闭/生效/非法回退都明说）。
  关闭或地址非法时完全不参与 reqwest 的代理决策，老配置语义一字不变；改动需重启进程。

- **聚合单位 = 账号（服务不再是前提）**：入口名字表改为「服务发布对外名 ∪ 参与账号上游 `/models`」——
  引擎启动与 `/_reload` 时并发拉取各参与账号的 `/models`（5s 超时、不设 UA，单账号失败只告警并回退
  服务发布名）。账号名下没有（非钉选）服务时，入口为它合成**账号直达服务**（`acct-` 前缀：不进服务名表、
  不占端口），用账号端点 + 密钥直接转发；计价按 `quota_source`（额度型 → 订阅不记价，否则 token 计价）。
  跨账号重名因此不依赖服务即可发现：裸名 400 列出 `账号名/模型名` 候选，前缀写法分流「服务发布 →
  归属服务 / 仅上游 → 账号直达兜底」；桌面「重名检测」/ 候选 / 路由表同口径（上游模型 ∪ 服务发布名）。
  白名单（`entry.models`）条目语义补齐：写裸名 = 各账号都放行（前缀调用或指定提供方），写
  `账号名/模型名` = 只放行该账号；白名单空 = `/v1/models` 列上游模型全集（跨账号同名展开前缀）。
  修复：`entry.providers` 收窄后按 `账号名/模型名` 调用会 panic（集合与收窄后的裸名表不同步）——
  收窄后前缀改为兜底转发，其余账号仍可调用。
  验证：引擎单测 113 例（新增上游合并 / 账号直达 / 白名单门禁 / providers 收窄回归 / `/models` 拉取
  等 6 例）、桌面 cargo test 20 例、vue-tsc 干净；真机冒烟：两账号上游 261+36 模型、14 个跨账号重名，
  裸名 `qwen3.8-flash` 400 歧义候选，`oc-go/…` 与 `dashScope/…`（账号直达）均 200。
- **聚合可选参与账号 + 聚合层模型白名单 / 主模型**：`entry` 块新增 `accounts` / `models` / `model` / `override_model`
  四项，全部缺省安全（不写 = 行为与之前一致）。
  `accounts` = 参与聚合的账号（id 或显示名），留空 = 全部参与；未勾选账号的服务不再被入口装载，
  桌面端只把勾选项传给 `--entry-accounts`，引擎侧 `entry.accounts` 优先于命令行、且随 `/_reload` 热生效。
  `models` = 聚合层模型白名单，非空时即入口的**权威对外名集合**：`/v1/models` 原样返回它（条目
  顺序即返回顺序）、白名单外的模型名一律 400 + 最接近候选；已发布的名字按**解析后的目标**判定
  （裸名 / `账号名/模型名` / `服务名/模型名` 算同一条目）；没被任何服务发布的名字按**账号归属**
  兜底（`Route::Passthrough`：落到该账号配置顺序第一个非钉选服务，转发副本清空服务级 `models`
  以跳过 `apply_model_policy` 的二次拦截），多账号都能兜底时要求写成 `账号名/模型名`。
  `model` + `override_model` 语义对齐服务层：开 = 客户端模型名被忽略、一律钉到主模型，
  关 = 主模型只兜底空模型名；主模型恒放行。桌面端「聚合」页新增参与账号勾选与「模型白名单 /
  主模型 / 覆盖客户端模型」卡片：候选列表取**参与账号的上游模型列表**（点 ↻ 拉取，与服务页共用
  modelCache；进入页面静默预热），只出模型名、不出服务名，并提示无法归属的条目与被挡的钉选服务。
- **聚合单位 = 账号**：引擎 `EntryState` 名字表按账号归并（`acct_bare`，裸名归属服务 = 配置顺序第一个
  提供该名字的服务），同账号多服务同名模型不再判重名；跨账号同名才算重名，消歧用 `账号名/模型名`，
  `entry.providers` 提供方改为账号 id/显示名（兼容旧服务值，自动折算账号）。桌面端聚合配置重名检测、
  候选与文案同步账号化。
- **统一入口（聚合）—— 一个端口 + 一份凭证，接入 Claude Code / pi / Codex**：`config.json` 顶层新增可选
  `entry` 块（`enabled` / `port` / `listen` / `auth_token` / `providers`），缺省关闭、老配置行为一字不变。
  启用后 `o2a-engine --entry` 装载全部启用服务但**不绑定各自端口**，只在入口端口（缺省 11010）监听，
  按请求体 `model` 字段选服务（服务名精确 → `服务名/模型名` 最长前缀 → `账号名/模型名` 最长前缀 → 唯一裸名，
  歧义与未知名 400 + 候选）。
  新增**入站协议适配**：同一端口同时服务 `/v1/messages`（Anthropic）、`/v1/chat/completions`（Chat）、
  `/v1/responses`（Responses），并按各账号的上游协议自动选链路（Anthropic 原生 Direct 透传、Anthropic↔Chat
  双向转换、Responses↔Chat 转换、Responses 原生透传）；服务自身已支持的组合保持独立端口语义（差分测试保护），
  无法适配的组合 400 并说明原因。入口路径的模型策略**缺省 reject**（不再把白名单外的名字静默 clamp 成主模型）。
  `/v1/models` 对 Anthropic 客户端返回 Anthropic 形状（Claude Code 的网关模型发现要求）；入口另提供
  `/quota`、`/pricing-meta`、`/status`、`/health` 与 `POST /_reload`（按磁盘配置重建名字表，端口不变）。
- **桌面端「聚合」配置并入「配置」页**：顶部服务标签点「聚合」即选中，配置页显示其详情（端口 / 凭证 / 随应用
  自动监听 / 启停 / 概览 / 聚合账号 / 重名检测 / 三客户端接入片段）；启用开关就在该页（后改为不再在「配置 · 全局」重复一份）。
  聚合以「构造出来的服务」与真实服务同列展示（不可拖拽/删除/克隆），顶部服务条、悬浮窗观测目标、统计页按服务
  全部自动包含它；托盘新增「启动 / 停止 聚合 :端口」项，tooltip 不再把聚合算成服务。

- **opencode.ai 会话归因（`x-opencode-session`）**：上游为 opencode.ai（zen / zen/go）的服务
  现在会为每个请求注入会话归因头，注入链（首个命中即止，`engine/src/proxy.rs`
  `opencode_session_headers`）：① 客户端自带 `x-opencode-session` 原样透传（连同
  `x-opencode-client`，如 pi 以 opencode provider 配置时发自己的 uuidv7 会话 id）→
  ② 亲和类头 `x-session-affinity`/`X-Session-Id`/`session_id` 转换（opencode CLI 指向
  自定义 provider 的默认行为）→ ③ 请求体会话字段：Anthropic `metadata.user_id`
  （Claude Code JSON 串内取 `session_id`）/ OpenAI `prompt_cache_key`（Codex）/ `user` →
  ④ 内容指纹 `o2a-<service-id>-<sha256(model+system+首轮user)前16hex>`（客户端零配合时
  按对话打散：同会话逐轮恒定、不同会话隔离）→ ⑤ 兜底 `o2a-<service-id>`。语义依据为
  opencode 网关开源实现（sst/opencode `packages/console/app/src/routes/zen/util/handler.ts`）：
  `stickyId = x-opencode-session ?? workspaceID ?? ip`，按 `modelId/stickyId` 把会话钉到固定
  上游账号（prompt cache 亲和），未命中按 stickyId 末 4 字符散列选取；不带头时同账号
  全部匿名流量共享一个桶。归因头经 `Service::extra_upstream_headers`（运行时字段，配置
  恒为空）随每请求克隆流向 `upstream_headers`（claude/codex 全分支）与
  `upstream_direct_headers`（direct 透传），非 opencode 账号零注入。`engine/src/tests.rs`
  `oc_session` 矩阵 9 项契约测试。

### 聚合：统一入口成为一等服务

- **入口按服务装载、启动、热重载、上报**：引擎把配置里的 `entry` 块编译成一条 `kind: "entry"` 服务
  （id 默认 `svc-entry`），此后走与普通服务完全相同的路径 —— `--service <入口 id>` 启动、`/_reload`
  按服务 diff 生效、`/status` 上报**真实监听端口**与装载计数、`/health` 同口径。`--entry` 保留为兼容
  开关并提示改用服务方式。
- **记录只记「服务 + 账号」**：经入口的请求记成入口服务本身（`service`/`service_id` = 入口服务），
  `account`/`account_name` 是真实转发账号；删掉 `via`/`entry`/`entry_id`/`member_kind`/`requested_model`
  这些旁挂维度。统计视图因此"入口就是一行"，与直连服务平级、合计不再重复计数。
- **配置层收口（聚合就是一条服务）**：保存配置时把顶层 `entry` 块折进 `services[]` 的入口服务并删除
  块本身（字段一一对应：`accounts`↔`members`、`listen`↔`autostart`、`port`↔`listen_address`）；
  两种形状都能读，磁盘上只写一种。**旧引擎不认这个形状，面板与引擎需同版本升级**。
- **入口端口也提供 `/stats`**（口径 = 该入口名下全部账号；支持 `?account=` 与 `period=hour|day|all`），
  与普通服务端口同一套 API。
- **名字与白名单语义**：模型名不会被服务名抢占；白名单按"解析后的目标"判定（`账号名/模型名` 条目
  也放行该目标的裸名调用）；`providers` 收窄只影响裸名归属，账号前缀仍落到真正发布者；
  `/v1/models` 只列能调通的名字；纯 Anthropic 账号也能贡献上游模型名。
- **可观测与安全**：`/status` 暴露上游名字拉取的成功/失败清单（含失败账号显示名），拉取超时可配
  （`entry.upstream_timeout_ms`）；入口鉴权改常量时间比较；不支持的端点族直接 404；其它未知 GET 如实
  404（不再返回 200 摘要）；非 GET/POST 方法一律 405 且不转发。

### 统计与计价

- **月度累计改按「追加顺序」**（JSONL 文件名字典序 → 文件内行序），不再用时间戳判定先后 ——
  同一秒内的多条记录此前互不可见，突发并发时额度少冲抵（费用偏高）。
- **记录里的 `no_cost` 快照优先**：读取重放不再只看服务配置，订阅/免费账号的历史记录不会被按量重算
  （此前引擎 `/stats` 与面板的同一批记录能差两个数量级）。
- **账号级计价全面生效**：`pricing.json` 的 `accounts` 段按账号 id 或**显示名**做键都能命中；
  `accounts[].pricing` 的计价模式（订阅/免费）对账号直达流量生效并写入快照。
- **跨月区间按各自月份的累计重放**；月累计前缀和缓存按月保留（跨月长区间不再反复重算整月）。
- 口径记录（**未改行为**，要改需先确认）：`free_quota` 实际语义是"额度内按全价、额度用尽后 0"
  （与直觉相反，双端一致）；tier 的 `request` 分量（按次计费）目前不参与计价（双端一致）。
- 新增 `discount` 的费用效果用例（此前 golden 只覆盖了它换算出来的 note 文案）。

### 稳定性与运维

- **并发启动只 spawn 一次**：`start_service` / `start_entry` 的「检查 → 探测端口 → spawn → 登记」
  加同一把锁。此前并发调用（连点两次启动、自动启动与点击撞上）会各起一个进程，后登记的句柄覆盖
  先登记的 → 先那个变成**失管的监听进程**（面板停不掉、端口不释放）。
- **启动前注册关闭信号**：SIGTERM 处理器此前在绑定端口之后才安装，启动瞬间收到信号会被默认处置强杀。
- **父进程看门狗有测试覆盖**：面板退出后引擎自行退出（防孤儿进程）；`--parent 1` 按"无父进程"处理。
- **日志启动时轮转**：超过 5 MB 轮转一代为 `.log.1`（此前 append 写、永不轮转）。
- **服务 id 登记表原子写**：损坏时拒绝保存并给出恢复路径（避免所有服务换一批 id、历史统计失联）。
- 引擎统一 SIGTERM/SIGINT 优雅关闭；HTTP 客户端断连等终态一律留下统计记录。

### 打包与升级工具

- `pnpm tauri build` 之前会先把引擎编成 release（产物固定在项目根 `target/release/`，
  即使外部设置了 `CARGO_TARGET_DIR` 也对得上），再由平台配置放进 `.app/Contents/Resources/`。
- `run-packaged-macos.command` 用 `open --env` 把项目根与引擎路径**显式传给 app**
  （macOS 的 `open` 不继承终端环境，此前默认路径下 app 会按默认位置找配置）；新增 `--dry-run` 便于核对。
- 新增 `scripts/upgrade-rehearsal.sh`：用真实配置与统计的**副本**、全套空闲端口与本地假上游，
  在升级前先跑一遍完整链路（11 项断言，含"新引擎直接吃旧形状配置""不改写 config.json"）。
- 新增 `scripts/migrate_stats_records.py`：把旧记录改成新形态并补 `no_cost` 快照
  （默认 dry-run，`--apply` 逐文件备份，幂等）。

### 测试

- 引擎二进制端到端集成测试 15 例（真实进程：启动 / 热重载换端口 / 记录形态 / 账号级参数与计价 /
  方法门禁 / 未知路径 / 看门狗 / SIGTERM / 入口 `/stats` 等）。
- 面板侧把入口形状与统计归因抽成纯模块并加 Node 用例（`entryShape` / `serviceAttribution`），
  与既有的 `quotaScope` / `accountDefaults` 一起由 `pnpm test:units` 跑。

### 变更
- **统计页用量拆分跟视图走：「全部」按服务、「聚合」按账号**：聚合的调度单位是账号（同一账号可挂多个
  成员服务），再按服务拆只会把一个账号的量拆成几行。新增后端 `byAccount` 聚合（记录自带 `account`：
  同一账号的多个服务合并，展示名按 `config.json` 的 `accounts` 解析，量降序），「聚合」视图下卡片标题与
  行改为「按账号」（原来的「聚合」合计行去掉——总数已在卡头）；实时调用流同样在「聚合」视图下显示
  账号名（全部视图仍是服务名）。两处都做了半升级兼容：后端没给 `byAccount` 时用量卡回退按服务、
  实时调用卡只看「有进程在跑」而不依赖 `status.services` 里那条聚合伪服务行，不会整块消失。
- **聚合全链路按账号收口（第 2 轮）**：
  - **实时调用行首标签统一按账号**（面板统计页 + 悬浮窗的「全部」与「聚合」视图；单服务视图仍是服务名）；
    卡片改为数据驱动：当天有记录就显示（停机后历史仍可看），在跑但无请求时显示占位。
  - **入口概览不再漏账号直达流量**：概览改用 `byAccount` 汇总（旧后端回退按参与服务行），
    所以“请求 / 命中率 / tokens / 费用”与统计页「聚合」视图同源同数；悬浮窗聚合视图改按记录层
    `via=entry` 过滤（以前按参与服务名过滤，把“参与但没服务”的账号直达流量整块漏掉）。
    聚合账号卡改为账号级：每个账号一行（账号级用量 + 名下服务端口/运行态）；没服务的账号标「账号直达」。
  - **聚合页可直接启用**：入口开关只放在聚合页（「配置 · 全局」里那个重复勾选框已去掉），
    服务栏的「聚合」标签常驻（未启用时弱化显示），顶栏聚合电源键在未启用时直接切到聚合页
    （以前只切页面，落在服务的配置页）。
  - **无效配置可发现可清理**：`entry.accounts` 里已不存在的账号 → 概览「无效账号」告警 + 一键清理；
    `providers` 里已无对应重名的条目 → 赋以“不生效”提示 + 一键清理；勾选账户支持 id 或显示名匹配
    （手写 config 用显示名时不再出现“界面未勾选但引擎已参与”）；取消到空时会提示
    “未勾选 = 全部账号参与”。
  - **口径修正**：聚合视图的额度卡只看参与账号（以前会显示未参与账号的额度）；「全部」视图的按服务卡片里，
    账号直达的伪服务行不再显示成 `:?`，改标「账号直达（无独立端口）」。
  - 概览「路由表」行在上游模型列表未拉取时给出告警 + 一键 ↻（数字偏小希望一眼能看出）。
- **界面文案精简**：聚合页只留一行必需的说明，名字解析 / 白名单 / 主模型的长解释腾空（细节改为 hover 提示或看 README）；
  服务页字段后面的括注改成 hover 提示（只保留「需重启生效」这类必要信息）；统计页图表注释与空态文案压缩；
  用量拆分卡的“按服务 / 按账号”说明行删掉（标题已说明）。
- **聚合 `/v1/models` 只列能调的名字**：`EntryState.candidates` 以前把所有服务显示名都当对外名
  列入，但入口对非钉选服务的服务名会直接 400（「是服务名而不是模型名」）—— 等于在模型列表里
  挂一批调不通的名字（Claude Code 下拉会原样显示）。未启用白名单时现在只列模型对外名（含
  `账号名/模型名` 消歧形式）+ 钉选式（`override_model`）服务名；启用白名单后则由 `entry.models`
  说了算（原样列出）。非钉选服务名仍可直接发送，错误文案不变。

- **桌面端统计页「范围」卡片新增模型占比环形图**：日历右侧原先空着的位置补上环形图（Top 4 单独成段，
  再多的合并为「其他」），环心显示该口径总量，下方标出占比最大的模型（色点 + 名字 + 占比，颜色与环上第一段
  对应）。鼠标悬浮展开每个模型各自的消耗与占比，悬浮哪一行（或哪一段弧）就高亮哪一段（其余压暗），环心同步
  切成该模型的数值与占比；常态不占额外高度（卡片高度与改造前一致），仅剩一个模型时不渲染（占比恒 100%，
  无信息量），日历自动回到居中。数据直接复用 `get_stats` 的 `byModel`（已按服务与模型过滤）。

- **桌面端「范围」维度由「请求」改为「Token」**：token 消耗比请求次数更能反映用量，日历维度按钮改为
  「Token / 费用」，热力图深浅、环的占比、悬浮明细三处同源（口径 = input + cache_read + output，与顶部 KPI 一致）。
  为支持按天着色，`get_daily` 的每日数据新增 `tokens` 字段；订阅制服务无价格时固定在 Token 维度。

- **桌面端「范围」日历细节**：打开日历 / 翻月 / 切服务时先按当月形状铺出空白格子再上色（不再先空一块再跳
  出来），并去掉「点两次同一天 = 单选该天」提示；环的重心与月历格子对齐（在网格内垂直居中，而非整列居中）。

- **桌面端「统一位置」设置（配置/密钥/定价/套餐/统计/日志一处设定）**：原先面板只能改 `config.json`/`auth.json`
  的位置，`pricing.json`/`plans.json`/`cache_stats`/`logs` 仍各自绑定「引擎根目录」（其中日志目录根本没有任何
  设置项）。现引入统一位置 `base_dir`，六类文件全部由它派生：`<base>/config.json`、`<base>/auth.json`、
  `<base>/pricing.json`、`<base>/plans.json`、`<base>/data/cache_stats`、`<base>/logs`。面板「配置」页的
  「配置文件位置」卡片升级为「统一位置」，填目录（或 `config.json` 文件路径 → 取所在目录）即六类同时切换，
  卡片实时列出六类实际生效路径与来源标签（环境变量 / UI 设置 / 绿色版默认 / 默认位置）。优先级：
  `O2A_ROOT`（整体覆盖，设置后卡片置灰）> UI 设置（`settings.json` 的 `root` 字段）> 绿色版持久目录 > 引擎根；
  单项环境变量 `O2A_CONFIG`/`O2A_AUTH`/`O2A_PRICING`/`O2A_PLANS`/`CACHE_STATS_DIR` 仍可覆盖对应项并在卡片上提示。
  运行时切换后配置立即重载，运行中的服务需重启才按新位置读写；旧位置的日志/统计文件不做迁移。桌面端 spawn
  引擎时以统一位置为 cwd，并把定价/套餐/统计路径显式传给引擎，两端解析基准一致。旧的 `config` 字段设置继续兼容。

- **上游自动重试（可配置）**：新增独立重试模块 `crates/o2a-retry/src/retry.rs`（指数退避+抖动、`Retry-After`
  优先、厂商无关判定框架）+ `crates/o2a-retry/src/qianwen.rs`（千问平台 429 判据表：`Throttling.RateQuota`/
  `AllocationQuota`/`BurstRate`/`Concurrency` 等自愈型限流值得重试，`CommodityNotPurchased`/
  账单逾期/免费额度耗尽等计费资源型不重试）。`codex`/`claude`/`direct` 七处透传分支统一接入：
  透传时记录可重试判定日志（含 status/category/code/建议退避）、缺失时补标准 `Retry-After` 头；
  配置 `retry` 块（`enabled`/`max_attempts`/`base_ms`/`max_ms`，缺省关闭）开启后，在首字节下发前
  对可重试错误按退避重放上游，预算耗尽/不可重试则原样透传。

- **桌面端启动即返回（事件驱动）**：`start_service` 不再同步等待验证窗口（旧固定 1.2s），spawn 后立即返回；监视线程识别引擎 stdout 的「代理启动」就绪标记（失败：进程未就绪即退出 → `proxy-start-failed` 事件附日志尾部；运行后退出 → `proxy-stopped` 事件），前端 toast + 刷新状态。`start_all`/autostart 随之从 N×1.2s 串行降为即时返回；启动验证兜底保留端口探测（python 回退引擎不打印标记时可用）。跨平台：BufReader 逐行读、TcpStream 探测、线程模型在 Windows/macOS/Linux 语义一致
- **引擎全量重写为 Rust**：原 Python 引擎（`o2a/` 包，asyncio + aiohttp）整体替换为 `o2a-engine` 二进制（tokio + axum），无 Python 运行时依赖。HTTP 契约、协议转换语义、JSONL 统计格式、config/auth 双向兼容性逐项对齐；定价与桌面端共用同一实现（golden 对齐）。
- **启动性能**：单服务冷启动从 ~1.2s 降至 ~0.1s（二进制直启，无解释器/导入开销）
- **移除 Python 实现**：`o2a/`、`proxy.py`、`proxy_async.py`、`cache-stats.py`、`tests/`（pytest）、`requirements.txt` 及相关脚本；CI 的 python-tests job 改为 `cargo test --workspace` + clippy
- **桌面端**：优先 spawn `o2a-engine` 二进制（`O2A_ENGINE` > 项目根 > 贴身目录 > `target/release/`），不再依赖系统 Python；找不到二进制时保留旧 Python 引擎回退（过渡期）

### 修复

- **点「聚合启动」把全部服务都起了（级联）**：桌面端已按新语义传 `--entry`，但部署的 `o2a-engine.exe` 是旧
  产物（不认识 `--entry`，而 `parse_args` 对未知参数静默忽略）→ 引擎退回普通模式，一次把全部服务端口都绑了。
  现聚合子进程新增「起错模式」防呆：就绪标记只认「统一入口启动」，一旦 stdout 出现逐服务绑定标记「代理启动」
  立即杀掉该进程（端口随之释放）并报错提示引擎二进制过旧，避免再次静默级联。
- **Windows 启停点击后长时间无反馈（1.3~2.3s，且面板发卡）**：Windows 上连未监听的回环端口不返回 RST
  而是丢弃 SYN，`port_open` 的 connect 探测必须烧满 200ms 超时（实测 205ms/端口；macOS/Linux 立即 RST，
  ~0.2ms）。`get_status` 串行探测 5 个未运行服务即 1.04s，且全程持有 `children` 互斥锁，启停/托盘都排在
  锁后；托盘菜单还在每次轮询无条件重建。现改为三处：
  ① Windows 走 `GetExtendedTcpTable(TCP_TABLE_OWNER_PID_LISTENER)` 查系统监听表（实测 288µs/端口，
  5 个端口 1.44ms vs 原 1025ms），不再受 accept 队列占满导致的「在跑却显示未跑」误判影响；查询失败或
  host 非 IP 字面量时回退 connect 探测。新增 `desktop/src-tauri/src/win_tcp.rs`，结构体字段顺序照 SDK
  `tcpmib.h`（v4 行 24 字节、v6 行 56 字节，remote 字段在 `dwOwningPid` 之前，漏写会步长错位）。
  ② `get_status_impl` 锁内只取快照、随即放锁，端口探测与 `/status` 请求全部移到锁外。
  ③ 托盘菜单按「服务 id + 名称 + 运行态」签名变化才重建（原先每 3s 无条件重建一次）。
  结果：Windows 点击启停的反馈延迟 ~1.3~2.3s → ~5ms。

- **服务列表视图锁死无法收起**：`useListView` 原为 `listMode || 服务数 > 6`，服务多于 6 个时该式恒真，
  点切换按钮只翻转 `listMode`、永远盖不过自动规则，列表一直展开关不上。现改为纯手动切换
  （默认标签栏，偏好存 localStorage），自动展开规则删除；`Ctrl+K` 快速跳转仍会按需拉出列表。
- **direct 透传丢弃同级端点路径后缀**：`anthropic_url` 写成完整端点（如 `http://h/v1/messages`）时，入站路径一律
  按该字面地址转发，同级端点 `/v1/messages/count_tokens` 因此被上游当成普通对话处理。现入站路径与基址路径同源时
  把剩余后缀拼回目标地址（`http://h/v1/messages/count_tokens`），不同源或基址带 query 时退回原行为，且只在
  路径边界拼接（`/v1/mess` + `ages` 这类半截匹配不拼）。
- **打包版引擎定位兜底资源目录**：`resolve_engine_binary` 新增资源目录（macOS `Contents/Resources`）候选。
  此前打包版若以项目根为 cwd 启动，`find_root` 会按开发态判定引擎根 = 项目根，而项目根并无 `o2a-engine`
  （引擎只在资源目录里），导致「未找到 o2a-engine 引擎二进制」，且 autostart 路径静默失败、日志文件为空。

- **桌面端退出后代理端口残留**：引擎 watchdog 原先在启动瞬间快照 `getppid()`，若桌面端在引擎
  初始化期间就退出，快照会记成 1（被 launchd 收养的孤儿），之后 `getppid()` 恒等于 1，
  watchdog 永不触发，服务进程与端口残留。现桌面端 spawn 引擎时显式传 `--parent <自身 PID>`
  （PID 在 spawn 前确定，无竞态），父进程退出后 `getppid()` 变为 1 与该 PID 不等即自动关闭；
  `--parent` 仅接受大于 1 的 PID，非法值按未传处理。命令行独立运行（未传 `--parent`）时仍取
  快照，但快照为 1 视为 systemd/launchd/nohup 正常收养（无法与孤儿区分）并跳过 watchdog，
  不再误杀独立部署。
- **实时列表 key 冲突修复**：悬浮窗列表与应用内「实时调用」在同秒内出现多条相同记录（如同一秒内
  连续报错）时，旧 key 公式（`时间戳_服务_输出_tokens_错误`）会让多条记录的 key 完全相同，
  Vue keyed diff 丢映射后这些节点被钉在旧位置不再移动，表现为部分行（多为旧错误行）永远停在
  列表顶端、看似未按时间排序。key 改为拼接 `input/cache_read/cache_write/output/duration_ms`
  等字段保证唯一，两条列表已实测恢复严格时间倒序（最新在前）。
- **实时列表只显示当天记录**：悬浮窗列表与应用内「实时调用」不再出现昨天的错误条目。
  新增 `desktop/src/format.ts` 统一口径 `todayLiveRecords()`（按 `timestamp` 日期段过滤当天
  + 完整 ISO 时间戳字符串倒序，最新在前），悬浮窗列表/迷你走势与面板 `livePool`（列表、
  走势、近5min 汇总）全部同源；后端 `get_live` 额外按 `timestamp` 日期过滤，防当天 jsonl
  残留跨天写入的旧记录（轮询暂停/缓存残留时也不会串日）。时间列恒为 `HH:mm:ss`，
  移除原先「非当天加 MM-DD 前缀」的兼容分支。
- **/v1/models 主模型恒在列**：白名单（`models`/`models_map`）未含主模型时，`/v1/models` 仍返回主模型并置首
  （`default=true`，`required` 随 `override_model`），已作为别名目标时不重复暴露上游名；
  `model_policy` 任何策略（含 `reject`）均恒放行对主模型的请求。

### 价格架构完善

- **费用结果增强**：`CostResult` 增加 `complete/currency/rule_id/source/updated_at/approximate`
  （Python 内部 API 返回；UI 默认不切换 `—`，避免存量回归）；`CacheStats._calc_cost` 与 Rust
  `recalc_cost` 均传入 `service_id`，服务级定价真正生效；`pricing_extra.batch` 注入
  `meta.batch=true`，batch modifier 可应用；free_quota/cumulative 累计口径继续以共享 golden 固化。
- **历史价格规则**：`pricing.json` v3 `rules`（事件时间区间 + 最具体 scope 优先 + 重叠校验）；
  同一模型不同日期命中不同规则；有 rules 未命中时 fail-closed 返回 `complete=false`；
  新增 `pricing_fingerprint` 与 `GET /pricing-meta`；`POST /pricing-reload` 显式清缓存热加载；
  Python `/stats` 改为从 JSONL 按事件时间派生费用（summary 仅作旧数据回退）。
- **套餐目录**：新增 `plans.json` 套餐目录（included/overage/free_tier/windows/version）；
  `services[].pricing.plan` 在 `/quota` 快照中补全套餐名、额度与超额定义。
- **第三方配额适配**：新增 `declarative`、`opencode-go`、`zai`（含 `glm-coding-plan` 别名）
  与 OpenRouter credits 模式；失败降级 local 并标 stale；mock 单测覆盖。
- **订阅消耗展示**：OpenCode Go 适配器升级为 Cookie + 工作区页（rolling/weekly/monthly），
   新增 ChatGPT / Codex 订阅适配器（chatgpt.com wham/usage + OAuth token/refresh）；引擎 /quota
   真正接入 aiohttp session，provider 适配器不再因缺 session 静默降级；桌面「全部」视图新增
   「订阅额度」网格，所有订阅账号用量集中一处显示，单服务保持原额度卡；额度卡支持展开/收缩与手动刷新（带加载动画），上下边距调整；Rust `/quota` 转发补接入凭证，移除 `[stats-diag]` 调试日志。
- **双端一致性**：`pricing/golden/cases.json` 新增 v3 历史规则、scope 精确优先、batch、
  完整性用例；pytest 与 cargo test 全绿。

## [0.3.0] - 2026-08-28

安全鉴权、服务身份 id 化、
模型白名单、定价引擎 v2、订阅额度、配置热加载与统计/面板体验重构。

### 安全

- **引擎接入层鉴权**：`services[].auth_token`（服务级，顶层 `auth_token` 全局兜底）非空时，
  所有路径校验 `Authorization: Bearer` / `x-api-key`，`/health` 恒放行探活；未配置凭证的
  服务启动时打安全警告。401 错误体同时兼容 Anthropic / OpenAI 客户端解析。

### 架构（服务身份 id 化）

- **services[].id**（`svc-<8hex>` 随机，终生不变）：缺失时惰性生成写回（自动备份）。
  `--service`、桌面端启停、children 表、统计记录（新增 `service_id` 字段，`service`
  显示名保持原样）、summary 目录（id 优先 + 旧名双查）、前端选中态/标签栏/运行态/
  删除判定全链路换 id——**改名不再误停服务、历史统计不丢、改名瞬间不回绑**。
- 新字段：`order` / `enabled`（停用不装载、不参与 start_all）/ `autostart`（App 启动自动拉起）。
- 一次性迁移脚本 `scripts/migrate_service_ids.py`（`--dry-run` + 备份 + summary 改名 +
  可选 JSONL `service_id` 回填）。

### 新能力

- **服务级模型白名单**：`models`（对外可见白名单，留空不限制）、`models_map`（对外名→上游名
  别名，统计记对外名）、`model_policy`（clamp 强转主模型 / reject 400 列出可用 / passthrough
  透传）；`/v1/models` 返回白名单全集（default/required 标记）。
- **pricing 字段升级（§2.3）**：除 `""` / `"none"` 外支持对象 `{"mode": "token"|"subscription"|"free"}`。
- **配置热加载**：`POST /_reload`（带接入凭证）或 SIGHUP 触发；按 id diff——新增启动、删除停机、
  host/port 变化换绑重启，其余字段（模型/白名单/凭证等）**原地生效**；重载期间请求 503 + Retry-After；
  先起新后停旧，失败回滚不留半加载；桌面端保存配置自动触发热加载。
- **订阅额度**：`o2a/quota/` 适配器注册表（local / local-rolling-5h / manual / openrouter，
  失败降级 local 并标 stale，1.5s 超时永不阻塞主流程）+ 引擎 `GET /quota?account=<id>`；
  桌面端 `QuotaCard`（多窗口进度条，>80% 琥珀 / >90% 红）。

### 定价引擎 v2

- `o2a/pricing/`（Python）与 `desktop/src-tauri/src/pricing.rs`（Rust）同构模块：v1 兼容映射、
  覆盖链（服务级 > 账号级 > 模型级）、modifier 管道；**共享 golden fixtures**（pytest 与
  cargo test 跑同一份 `pricing/golden/cases.json`），双实现零漂移。
- 新生效的定价维度（pricing.json 存量字段此前未读取）：`discount`（限时折扣，qwen3.7-max 费用减半）、
  `output_thinking`（思考输出单价）、多档 `tiers[].range`（上下文阶梯，300K+ 请求按高档计价）、
  `free_quota`（月度免费额度冲抵）。新增 modifier：schedule（峰谷/周末）、cumulative_tier（累计阶梯）。

### 桌面端

- 服务列表视图（>6 服务自动启用）：搜索 / 状态筛选 / 排序 / 批量启停删除 / 行内操作 / 今日用量。
- 服务管理增强：克隆（自动空闲端口）、`listen_host` UI、端口冲突保存前报错、外部端口占用预检、
  脏状态（切页确认 + 保存按钮高亮）、删除撤销（Toast 动作，5s 内存回滚）。
- 改名体验：comment 草稿提交 + 行内校验（空名/重名/非法字符红字不写回）、「保存并重启」单服务按钮。
- 统计/面板：单一心跳轮询（自适应降频 5s→15s）、区间下拉修复（预设与自定义分离、取值集统一可记忆）、
  Toast 动作/手动关闭、SelectBox 搜索（非 custom 模式、键盘流）、Ctrl+K 服务跳转、Esc 关面板。
- Rust 统计缓存单槽 → 多槽（cap 32），悬浮窗与"全部"视图不再互相顶掉。
- 托盘菜单新增逐服务启停（随运行态自动重建：○ 启动 / ● 停止）。
- addService 默认值修复（模型留空必填 +「新服务-N」）、migrateAccounts id 查重。

### 兼容性

- 存量 config.json / pricing.json **零迁移可用**（id 惰性补齐、pricing 双格式、定价 v1 映射零行为变更）。
- 桌面端启停与统计接口同时接受 id 与 comment（老脚本一个版本周期内兼容）。

## [未发布]

### 修复（桌面端 · 悬浮窗）

- **实时列表不再有跨天/旧记录排前**：列表此前依赖 `Date.parse` 与 jsonl 行序，解析异常或写进程时钟抖动时，旧记录（如昨天的错误）可能插到更新的正常请求前面，且时间列只显示时分秒难以分辨跨天。现在前后端都按完整时间戳（零填充 ISO 字符串，字典序即时间序）严格倒序，前端不再用 `Date.parse`；非当天记录的时间列自动加 `MM-DD` 前缀（如 `08-25 16:10`），昨天的数据一眼可辨且始终排在今天之后。`get_live` 短时缓存 key 纳入日期，跨天不会命中旧缓存。
- **服务下拉在小窗口里选不到后面的服务**：下拉菜单原为固定 `max-height: 220px` 且被
  悬浮窗窗口边界裁剪，服务多时超出窗口底部的选项点不到，必须拉高窗口才能选择。
  SelectBox 现按窗口剩余空间收敛菜单高度（内部滚动选择），下方空间不足且上方更宽裕时
  自动向上翻转；窗口缩放时实时重算定位。主面板所有下拉同步受益。

### 变更（桌面端 · 统计面板）

- **按模型过滤扩大到整页统计**：统计页「按模型过滤」此前只影响"按模型"分组卡片；现在过滤在记录层统一施加，
  KPI 卡（请求 / 错误 / Token / 命中率 / 费用）、性能条（耗时 / 首字 / 速度）、图表序列（逐分钟 / 逐日）、
  按服务拆分、区间汇总与同比基线（prevAgg）均随所选模型收窄口径；实时调用列表 / 迷你走势 / 近 5 分钟汇总在前端同步过滤。
  - `get_stats` 命令与 Rust `stats::get_stats` 新增 `model` 参数，TTL 缓存键纳入该参数；
    返回体新增 `models`（当前区间模型全集，不受过滤影响，供下拉框切换）与 `model` 回显字段。
  - 切换服务 / 时间区间仍会重置模型过滤；日历热力图保持全量口径（定位用导航组件，不参与过滤）。

## [0.2.0] - 2026-08-19

目录结构整理 + 代码收拢为 Python 包（行为等价重构，默认统计目录路径有变化）。

### 结构变化

- **Python 逻辑收拢为 `o2a/` 包**：`engine.py`（原 `proxy_async.py`）、`convert.py`（协议转换）、`config.py`（账号/服务/配置）、`stats.py`（缓存统计与计费）、`base.py`（日志/常量/项目根定位）
- **根目录兼容 shim**：`proxy.py` / `proxy_async.py` 改为 re-export 兼容层——桌面端路径探测（`find_root`）、绿色版组装、旧导入方式（`import proxy` / `import proxy_async`）全部不受影响；新增 `python -m o2a` 入口
- **脚本收拢**：`start-proxy.sh` / `cache-summary.sh` 移入 `scripts/`（`cache-stats.py` 保留在根目录）
- **测试收拢**：三个 `test_*.py` 移入 `tests/`（新增 `conftest.py` 注入项目根；CI 与 pytest 双路径均可运行）
- **运行时数据分离**：统计默认目录由 `cache_stats/` 改为 `<项目根>/data/cache_stats`；运行日志收拢到 `logs/`（均为运行时生成，已入 .gitignore）
- **.gitignore 修正**：`o2a-proxy.exe` → `o2a-desktop.exe`，新增 `data/`、`logs/`、`.pi-subagents/`、`.pytest_cache/`、`vite-dev.*.log`
- **桌面端适配**：`default_stats_dir` 同步为 `root/data/cache_stats`；绿色版打包（`build-portable.sh`）与 Tauri 资源（`tauri.conf.json`）增加 `o2a/` 包目录

### 行为说明

- 配置加载优先级、统计语义、协议转换逻辑均未变化；`cache_stats_dir` 显式配置时仍以项目根解析相对路径
- 已有历史统计数据可手动迁移：`cache_stats/*` → `data/cache_stats/`

## [0.1.1] - 2026-08-12

协议审计专项修复（30 项问题，含 3 个流式终止缺陷，均已在真实引擎上实证复现并修复）。

### 修复（客户端挂起 / usage 错乱）

- **流式终止兜底**：claude 流上游 EOF 无 `[DONE]` 时补发 `message_delta` / `message_stop`（含 thinking / 工具块闭合），并补 `record_stats`；`STREAM_TIMEOUT` 收尾同步补统计与工具块闭合
- **Responses 转换流终止**：`[DONE]` / EOF 时 flush `_ResponsesStreamTranslator._finish()` 补发 done 事件与 `response.completed`（此前无 finish_reason 的流永不结束）
- **completed usage 修复**：`response.completed` 延迟到流结束发射（usage 尾块先到达），usage 不再为 null；`_finish` / `complete` 幂等化

### 修复（映射与语义丢失）

- `tool_choice="any"`（Anthropic 必须调用）→ 单工具绑定 / 多工具 `required`，dict 形式不再静默丢弃
- DeepSeek 顶层 `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens` 计入缓存读，命中率统计不再失真
- Responses 格式 `output_tokens_details.reasoning_tokens` 读取（推理 token 不再恒 0）
- 非 200 上游错误体原样透传（去掉 `[:300]` 截断，429 `Retry-After` 等错误码信息不再丢失）
- `max_tokens` 统一 131072 封顶（`convert_request` 与 `_responses_to_chat` 两条转换路径，避免 1M 上下文默认值触发上游 400）

### 修复（中低危与稳定性）

- 三个流式 handler（passthrough / codex / direct）异常时发流内 `error` event，客户端不再挂起到自身超时
- 流式 `stop_reason` 映射带 `has_tool_calls`；对外 usage 补 `reasoning_tokens` 字段
- thinking 块不再被空/`null` 的 `reasoning_content` 提前关闭（分段思考拆块问题）
- 工具调用块去重开块（网关重复带 id 不再产生错位新块）；无 id 首块参数缓冲，杜绝孤儿空 id 块
- `assemble()` 按交付顺序输出（工具先于文本时 output 数组顺序与 output_index 一致）
- direct 透传遵循 `override_model` / `max_tokens` 默认值契约，并转发客户端 `anthropic-beta` 头
- `instructions` 与 input 中已有 system 消息合并，不再产生双 system
- 空 content 消息跳过（纯 thinking 块不再让部分上游 400）；缺 `tool_use_id` 的 tool_result 跳过
- 与 tool_result 交错的文本块按出现顺序冲刷为 user 消息（不再乱序合并）
- `reasoning_content` → Responses `reasoning` item（流式 / 非流式）
- passthrough 流已开始后异常不再返回新的错误响应头；无 OpenAI 端点的 codex 请求返回友好 400
- Responses 转换失败返回明确错误，不再静默回退为 Chat 结构错位响应；非流式 content 为 list 时转纯文本
- 统计归因使用实际生效模型（`override_model=false` 时不再错记为服务默认模型）

### 测试

- `test_codex_direct.py` 重构为 pytest（anyio 插件）可运行，新增 6 个流式终止形态回归用例（三种上游终止行为 × claude / responses 路径）
- 全量 14 个用例通过（pytest 与 `python test_codex_direct.py` 双路径）

## [0.1.0] - 2026-08-02

初始版本：Anthropic → OpenAI 协议转换代理（Python aiohttp 引擎 + Tauri 2 / Vue 3 桌面客户端）。

- 协议转换：Anthropic Messages → Chat Completions；OpenAI Responses → Chat（codex 模式）；Anthropic 原生透传（direct）
- 流式响应：SSE 逐段透传，thinking / tool_calls / usage 支持
- 多服务多账号配置、费用与缓存统计（JSONL + 小时聚合）、桌面客户端（托盘 / 悬浮窗 / 统计面板 / 配置管理）
