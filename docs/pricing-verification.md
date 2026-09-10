# 定价核验与新模型兼容

核验日期：2026-09-10。页面美元数是 token 费用估算，不等同于订阅额度或供应商账单。

## 已修复

- Astra 缺失 Fast 倍率；GPT-5.6 的 API Fast 价格改为读取逐项 priority 价格，不再使用 2.5 倍订阅额度倍率。
- Sol 普通价格更新为 $4/$20，缓存读 $0.4、写 $5 / MTok；Sonnet 5 更新为 $2/$10，缓存读 $0.2、5m 写 $2.5 / MTok。
- 长上下文以整次输入（含缓存读写）选择档位，然后对整次请求的各 token 桶计价。输出长度不决定输入档位。读取价格表的 128k/200k/256k/272k/350k/512k 等数值阈值，不再仅支持 200k 或只加价超出部分。
- 优先使用逐项 priority 价格，允许输入/输出倍率不同。旧表缺少 priority 长上下文价时，保留其对应的普通长上下文倍率。未提供 priority 的已知旧型号才使用明确的兼容倍率；未知快速模式不再静默按普通价。
- 一小时缓存写入优先使用价格表字段。
- 新模型不再被双向子串匹配到其他型号。仅允许精确名称、供应商前缀别名、规范化名称和日期后缀兼容。
- 离线及在线价格包含所有有完整输入/输出 token 单价的型号，不再用厂商白名单筛掉新模型。旧缓存不覆盖更新的离线快照。在线空表不替换缓存，写入后原子替换文件。
- 缺少价格时保留 token，用全局提示说明费用合计不完整。每日价格更新后重新扫描此前零估价的日志，以补算新出现的型号。
- v9 → v10 清除扫描缓存以重新计价，保留已有事实、归档和快速档时间轴。归档已失去逐请求明细，不能准确追溯补价；不会猜测重写。

## DeepSeek 官方修正

社区表尚未完全反映 V4.1 Flash 别名与峰谷计费。`src-tauri/data/pricing-corrections.json` 按核验起始日期记录规则，应用于模型原名，不强行应用到已有独立定价的云供应商型号。

- 自 2026-09-10 起：Flash 峰时输入 $0.30、缓存命中 $0.006、输出 $1.20 / MTok；Pro 为 $1.32/$0.044/$3.96。
- 峰时为 UTC 周一至周五 01:00–04:00、06:00–10:00，其余半价。
- 官方已公告：2026-09-14 04:00 UTC 起 Pro 路由至 Flash 并按 Flash 价计费。
- 核验日期前保留快照估算，不把新规则倒推到未知历史。供应商再次改价或调整公告时需更新修正文件。

## 维护与边界

运行 `python3 scripts/update-pricing-snapshot.py` 更新内置快照；可传入已经下载的 LiteLLM JSON 做离线更新。保留原始各档字段，避免手动只复制普通输入/输出价。新增型号应由数据驱动，不应为每次发布新增 Rust 分支。

不能保证所有未来模型永远准确：价格表本身可能滞后、改字段或有错误；完全未知的收费机制仍需适配。缺价提示覆盖尚未归档的记录。缓存缺价沿用已有估算比例，第三方自定义价格、额外工具费不属于通用 token 估算。Codex 无逐请求 service tier 的日志仍依赖配置观测时间轴，首次观测前和任务单独切档的历史不能可靠恢复。

验证覆盖：Astra 普通/Fast、272k 阈值及缓存合计、输出不触发阈值、Gemini 整请求加价、未来厂商及新阈值、未知型号/快速模式、非法及免费价格、缺价提示、升级保留时间轴、DeepSeek 峰谷/周末/别名切换；另运行现有真实日志 → 临时数据库聚合测试及前端构建。

## 来源

- [Astra](https://developers.openai.com/api/docs/models/gpt-6-astra)
- [Sol](https://developers.openai.com/api/docs/models/gpt-5.6-sol)
- [OpenAI Fast mode](https://developers.openai.com/api/docs/guides/fast-mode)
- [Claude 定价](https://platform.claude.com/docs/en/about-claude/pricing)
- [Gemini 定价](https://ai.google.dev/gemini-api/docs/pricing)
- [DeepSeek 定价与路由公告](https://api-docs.deepseek.com/quick_start/pricing/)
- [LiteLLM 数据](https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json)

## 订阅账号专项核验（2026-09-10）

之前的 API 修复不能被描述为“订阅计费准确”。[官方订阅速度说明](https://learn.chatgpt.com/docs/agent-configuration/speed) 明确区分两套规则：Astra、GPT-5.6 的 ChatGPT Fast 积分倍率为 2.5；GPT-5.6 API Priority 为 2。API 长上下文计价继续仅用于美元等价估算。

[订阅定价页](https://learn.chatgpt.com/docs/pricing) 列出的 Astra 普通费率为每百万输入 / 缓存输入 / 输出 250 / 25 / 1,250 credits。订阅页没有确认 Astra 的 272K 分档或缓存写入独立积分单价。这不等于证明“订阅永不加价”，因此代码不从 API 的阈值、美元或缓存写入价推算实际订阅积分。套餐内限额还与多种用量因素有关，本地日志不能代替官方账号状态。

本次调整：

- 新用户默认选择 API 等价估算，已有金额来源偏好保留。全局说明随计算 / 自动 / 仅日志模式切换；金额统一标为参考费用。
- 托盘与快捷面板明确按 calculate 数据显示 API 估算，包含归档 calculate 金额，避免混入日志金额后仍称 API 估算。
- 订阅卡片展示配置月费与本地 API 等价估算，不再声称实付、节省或回本，也不按月费比例虚构账号用量分摊。数据尚未加载时显示未知而非零。
- 本地 5 小时活动区间不再称为真实订阅账期或官方重置时间。
- 已有账号额度查询读取官方接口的使用百分比与重置时间；本次没有把 Token 或美元参与该计算。保存官方窗口长度，未知窗口不冒称周额度；补充次窗口重置时间、未查询、查询失败及过期快照提示。这里只显示通用额度快照，独立模型限额、额外 credits 和实际账单请看官方页面。
- 提供[官方用量页](https://chatgpt.com/codex/settings/usage)入口；CLI 也可使用 `/status`。

本次用模拟响应验证额度解析，未发送真实模型探测消息，也未查询或修改实际订阅账单。92 项后端单元测试通过；前端构建通过，浏览器预览验证了金额说明、订阅费用对照和快捷面板。2026-09-10 已构建 release 并安装至 `/Applications/TokBar.app`，安装拷贝后二进制 SHA-256 与构建产物一致；随后修复本地临时签名，严格签名校验及再次启动通过。真实桌面启动、模型统计和手动价格刷新通过；刷新成功获取 3,233 个模型并重算现存日志。数据库迁移至版本 10，完整性检查通过，归档保持 552 条、4,941,638,018 Token、3,981.625509075 美元参考金额。缺少可靠价格的模型正常显示费用不完整提示。旧程序和数据库已备份至 `/private/tmp/tokbar-install-backup-20260910`。

2026-09-10 后续调整：在线缓存仍无 `codex-auto-review`，加载价格表后将缺失的该标识映射至当前 Luna 费率，覆盖普通、Fast、长上下文和缓存价格；独立发布的同名价格优先。该映射用于 API 等价估算，依据 Codex provider 源码的自动审核模型配置：https://github.com/openai/codex/blob/main/codex-rs/model-provider/src/provider.rs 。按用户要求移除主页面金额说明区和状态栏约等于号。新增映射回归测试通过。
