# Codex 子代理与会话内切换计费

## SPEC（2026-12-16）

- **范围与调用方**　Codex 日志解析、扫描入库、估价与待补价查询、会话列表与展开明细。总览、趋势、模型、菜单栏等继续读取同一批用量。
- **触发与前置**　启动、刷新或日志变化时扫描。按文件最外层线程归属过滤继承历史，在可用时读取每次响应的独立用量。展开会话、切换时间或费用模式、用量更新时重查明细。
- **输入输出与模型**　用日志中的线程、历史起始位置、响应 ID 和当轮模型、推理强度、服务档位区分请求。v13 为 entries 增加可空的 service_tier。get_session_models 新增可选 sinceMs、untilMs，沿用左闭右开区间和原有返回字段。
- **状态与失败**　继承快照只用于累计差分。请求与其汇总不重复计入，缺价保留用量。查询失败可重试，切换后旧响应不覆盖当前结果。
- **权限与兼容**　只读本机日志。旧调用不传时间仍查询完整会话，旧日志保留累计与单次用量解析。升级仅使可重扫的 Codex 缓存失效，保留缺失源文件的事实、归档、清理边界及档位时间轴。旧 Codex 转发继续按原有规则排除。
- **可验收结果**　覆盖自动审查子代理、嵌套派生、跨日恢复、相同大小的不同响应、中途切模型和档位、历史升级与重复扫描。筛选后明细的用量、请求数和金额之和应与列表一致。

## 计数与估算规则

- 以最外层 session_meta 为会话归属，按从 0 开始的 subagent_history_start_ordinal 跳过继承历史。启动消息需能触发新一轮，普通通知不打开计量。没有通信协议的旧线程仍可计量。
- 新日志优先按 token_usage_record 中的 response_id 去重，取 usage 和该次响应的时间。turn_token_usage 和 thread_token_usage 属于累计量。同轮 token_count 不再次计费。缺少独立请求记录的轮次仍使用 last_token_usage 或累计差分。
- 模型优先用响应记录，回退到 turn_context。推理强度跟随当轮，high、xhigh 等不会再乘单价，推理 Token 已包含在输出中。
- 以请求、当轮、当前线程最近一次 thread_settings_applied 的顺序选择服务档位。entries.service_tier 中 default 为标准、priority 为 Fast、ultrafast 为 Ultrafast。NULL 表示日志未提供可识别档位，Codex 回退到历史配置采样，其他来源不使用此字段。请求早于第一次采样时采用标准价。
- 按 [OpenAI API 价格表](https://developers.openai.com/api/docs/pricing)补充 GPT-6.2 Astra、GPT-6.2 Sol 与 GPT-6.3 Astra 的离线标准和 Fast 价格。GPT-6.2 Astra 与 Sol 的 Ultrafast 用请求时间区分 2027-03-01 太平洋时间零点前后的推广价与常规价。缺少独立定价的型号仍按待补价处理。
- 金额是按选用档位和本地用量换算的 API 美元估值。线程设置不能证明服务端最终结算的档位。仅有汇总的旧日志也无法重建未写出的独立请求。
