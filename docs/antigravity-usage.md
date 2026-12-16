# Antigravity 用量与待补价提示

## SPEC（2026-12-16）

- **范围与调用方**　Codex 和 Antigravity 分开统计。总览、趋势、会话与明细、模型、项目、活动区间、快捷面板、菜单栏和缺价提示使用同一统计范围。
- **触发与前置**　启动、日志变更、手动刷新和定价更新沿用现有扫描流程。读取 Antigravity 桌面版、IDE 和 CLI 的会话数据库。
- **输入输出与模型**　从每次生成的元数据读取模型、时间、输入、缓存和输出，复用 UsageRecord、已有 SQLite 表、ScanStats 和定价引擎。金额为美元 API 等价估算，日志模式只用原始金额。
- **状态与失败**　同一生成只计一次。跳过无有效用量的记录，源库忙或损坏时保留上次成功导入的数据并重试。缺价仍保留 Token。单个或整批关闭仅影响本机提示，可在定价设置恢复，新缺价项仍提醒。
- **权限与兼容**　只读原生数据，不接入删除和归档操作。保留原始明细、归档、清理边界和快速档时间轴，旧 Codex 转发的 Antigravity 用量仅在统计时排除。不修改 Tauri 命令和返回结构。
- **可验收结果**　真实源只读对账，临时库验证扫描幂等、价格、缓存和推理不重计、失败重试、升级及归档口径，浏览器预览验证关闭、刷新、恢复与新项提示。

## 统计口径

- 自动扫描 `~/.gemini/` 下 `antigravity`、`antigravity-ide`、`antigravity-cli` 各自的 `conversations/*.db`。可用 `ANTIGRAVITY_DATA_DIR` 指定应用目录或其 `conversations` 目录，多目录用逗号分隔。旧版独立 `.pb` 文件暂不支持。
- 每条 `gen_metadata` 对应一次生成。用 `1.4.11` 的响应 ID 去重，缺失时退回会话 ID 和行号。外层 ID 会被同一轮多次生成共用。时间取 `1.9.4`，缺失时按步骤索引取 `steps.metadata` 的创建时间。步骤和转录文本不额外计量。
- Protobuf 用量字段 `1.4` 内，2 为非缓存输入，4 和 5 为缓存写入和读取，3 为总输出。9 和 10 分别是思考和可见输出，合计应等于 3。字段 1 是模型枚举。该格式来自本机只读核验，参考[社区字段说明](https://github.com/miiiiiiich/agent-walker/blob/main/docs/agy.md)，Google 未提供稳定的本地数据库契约。
- Codex 的 `antigravity/*` 路由由原生来源统计。对未保留路由前缀的旧日志，按 2026-12-16 切换日及以前的 `gemini-3.8-flash-high` 识别旧转发。该规则同时应用于明细和按日归档，不要求原生记录逐条存在。旧归档无路由或响应 ID，无法对这个别名逐条证明来源。其他 Agent 的同名模型照常统计。
- Gemini CLI 按[官方用量字段](https://aistudio.google.com/api-reference/generate-content)拆分已含缓存的输入。若导出记录的总数明确显示缓存独立，则保留该拆分。同文件同会话内，消息覆盖同模型的累计报表，同一消息的流式更新仅保留最后一次。
- v12 使 Gemini CLI 扫描缓存失效。重扫可用日志，不改归档金额。删除和清理仍只适用于原先授权的来源，预览反映实际涉及的完整源文件。

## 估算依据

[Antigravity 模型档位](https://antigravity.google/docs/cli/headless/)反映思考强度，按对应基础模型匹配价格。Gemini 3.1 Pro 对应 `gemini-3.1-pro-preview`，按整次输入选择档位。Gemini 4 Neon、Carbon、Hydrogen、Argon 的离线兜底取自 [Gemini API 标准价](https://aistudio.google.com/docs/pricing)。Gemini 3.6、3.7、3.8 Flash 按 [Google Cloud 公告](https://cloud.google.com/model-garden/pricing)保留截至 2026 年底的优惠价，使用 UTC 2027-01-01 作为切换边界。

参考费用只涵盖可确认的 Token 计价，订阅额度、第三方转发费、缓存存储时长和额外工具费用不在此估算中。忽略提示仅记录本机的模型名，后续价格更新仍会尝试补算。
