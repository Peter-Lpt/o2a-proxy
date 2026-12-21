# 官方客户端额度查询

在「Agent → 来源与额度 → 官方额度」勾选客户端的「启用」，再点击「查询」。默认关闭，启用后也不会自动查询。自定义日志目录、模型名称、端口、代理账号名均不能证明官方登录身份。CLI 使用系统当前登录态。结果独立于代理账号额度，不涉及 Token 计价，不与其他来源累加。切换登录账号后请等待短期缓存过期再刷新。

|客户端|查询方式|限制与降级|
|---|---|---|
|Codex|官方 CLI 的 `app-server --stdio`，初始化后仅调用 `account/rateLimits/read`|优先读 `rateLimitsByLimitId`，缺失时回退 `rateLimits`，防止同一额度重复展示。主、副窗口分别显示百分比、时间跨度和重置时间。API Key 或未登录可能没有订阅数据。|
|Claude Code|先检查 `auth status`，只接受第一方 Claude.ai 订阅。使用空工作目录、禁用工具、关闭会话持久化，在同一 CLI 进程初始化时验证内置 `/usage` 命令及描述与别名，再请求本地命令结果|不尝试自由文本探测。仅接受标为 `local_command=usage` 的英文会话和周限额字段。命令元数据或输出格式变化时返回不可用。文本重置时间存在时区歧义，保留未知。|
|DeepSeek Harness|官方 `dsh` 的临时 profile 加载官方账号服务，仅调用 `getBalance`。适配 0.1.x 的 platform 服务名和较新的服务名|私有临时 DSH_HOME 只通过文件符号链接引用原始凭据。程序不打开、复制或保存凭据。官方 credentials-local 按原子替换语义写入临时目录。创建链接失败即放弃，Windows 可能需要启用开发者模式。分别显示充值和赠送钱包，USD 与 CNY 各自保留。|
|其他来源|没有可靠的统一官方额度接口|仅提供本地用量。|

查询总时限 15 秒，每个子进程读取输出最多 512 KiB。仅返回规范化数值与更新时间，未知重置为 0。CLI 原始错误、账号信息和终端输出均不写入用量库。查询使用桌面进程继承的网络环境。官方客户端自行管理其登录状态，o2a 不要求账号私钥或复制认证文件。请使用可信的 CLI 安装与 PATH。

## 测试和对照

运行 `cargo test --manifest-path desktop/src-tauri/Cargo.toml agents::quota`。测试覆盖多额度池去重、钱包单位与非法余额、Claude 命令校验和百分比解析、Unix 临时 profile 的符号链接原子替换隔离。未发起付费模型请求。

macOS 另用临时 HOME、空客户端目录及隔离环境进行 CLI 冒烟检查。DSH 0.1.7-rc.2 载入查询 profile 返回 signed-out。Codex 初始化成功，额度请求明确返回需要账号认证。Claude Code 2.1.207 初始化时声明了内置 usage 命令。未使用真实登录态查询订阅或余额，成功响应的数值解析采用脱敏夹具，Windows 尚未实机验证。

## 许可

参考 [VibeBar 126e929](https://github.com/NanmiCoder/VibeBar/tree/126e929aa68a7d1fda0f9198efd640609cced484) 的 CLI 协议和临时 profile 方案，复用 [dsh_balance.mjs](../desktop/src-tauri/src/agents/quota/dsh_balance.mjs)。版权及 MIT 许可见 [VibeBar-LICENSE](../desktop/src-tauri/src/agents/quota/VibeBar-LICENSE)。
