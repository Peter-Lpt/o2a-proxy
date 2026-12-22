# Agent 本地用量

打开 Agent 页或点击刷新时，桌面端读取本机已有会话，按本地时区汇总。2 分钟内再次打开页面复用上次汇总，手动刷新会强制重新扫描。读取不需要启动代理。索引位于应用数据目录的 `data/agents/local`。此页不合并代理日志，也不通过模型名推测账号。

在「来源与额度 → 来源显示」选择自动、常显或隐藏。自动显示有历史用量的来源，即使所选时段内没有活动。隐藏后从图表、模型选项与合计中移除，仍会进行本地扫描。偏好保存在当前设备。

| 来源 | 用户目录下的默认位置 | 读取范围 |
| --- | --- | --- |
| Codex | `.codex/sessions` | 会话用量事件 |
| Claude Code | `.claude/projects` | 消息用量 |
| DeepSeek Harness | `.dsh/sessions` | 会话帧 |
| Pi、Oh My Pi | `.pi/agent/sessions`、`.omp/agent/sessions` | Pi 格式会话 |
| Hermes | `.hermes/state.db` | SQLite 用量 |
| Antigravity | `.gemini/antigravity/conversations` | 兼容的 DB 步骤元数据，可能缺少模型名 |
| ZCode | `.zcode/cli/db/db.sqlite` | model_usage |
| WorkBuddy | `.workbuddy/projects` 或 `.WorkBuddy/projects` | JSONL 中的用量字段 |
| 豆包工作 | `Library/Application Support/vibebar/doubaowork-usage.sqlite` | 依赖 [VibeBar](https://github.com/NanmiCoder/VibeBar) 已保存的输入量，输出和缓存未知。可用 O2A_VIBEBAR_HOME 指定库所在目录 |
| OpenClaw | `.openclaw/agents` | 各 Agent 的 sessions 日志 |
| OpenCode | `.local/share/opencode/opencode.db` | 消息用量 |
| Gemini CLI | `.gemini/tmp` | chats 中的 JSON 或 JSONL |
| Kimi Code | `.kimi-code/sessions` | wire.jsonl 用量事件 |
| Qwen Code | `.qwen/projects` | chats 日志 |

目录存在只说明找到来源。已删除的会话、未记录 Token 的客户端和不兼容的文件版本可能导致统计不完整。Token 合计包含已知的输入、输出和缓存读写，不能直接换算为账单。

展开来源可标注匹配的官方账号。标注不修改客户端登录。详见[官方额度](agent-quota.md)与[代理记录](agent-routing.md)。
