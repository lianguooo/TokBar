# Codex 缓存写入核验

核验日期：2026-09-07。客户端：Codex CLI 0.153.4；模型：gpt-6-astra。

## 真实请求结果

使用现有 ChatGPT 登录，向官方 `https://chatgpt.com/backend-api/codex` 发送一条只回复 OK 的最小请求。临时命令配置使用 SSE 以检查 response.completed，不改动用户配置，不修改当前桌面会话。

以下为服务端原始完成响应的 usage，已去除 attribution 中的内部标识；不是测试构造数据：

```json
{
  "input_tokens": 13875,
  "input_tokens_details": {
    "cache_write_tokens": 0,
    "cached_tokens": 0
  },
  "output_tokens": 5,
  "output_tokens_details": {
    "reasoning_tokens": 0
  },
  "total_tokens": 13880
}
```

缓存写入的原始值明确为 0。这证明该次请求的零值并非 TokBar 漏读或 Codex 日志转换丢失。无法从这一结果推断服务端内部没有缓存写入，或所有渠道都不收费；也不能把普通输入擅自当成缓存写入加价。重启软件不会改变服务端报告的数值。

## TokBar 实现与验证

- 读取 Codex 日志的 cache_write_input_tokens，包含累计差分、计数回退和去重处理。
- 普通输入 = 输入总量 − 缓存读取 − 缓存写入；各桶互斥，总 token 不重复累计。
- 缓存写入沿现有缓存创建字段存储、聚合和计费；推理输出不额外重复收费。
- v7/v8 升 v9 仅重建 Codex 可重扫记录，保留其他 Agent 和归档数据；同时清除尚未收到通信边界的派生线程历史计费。
- 非零用量端到端测试用构造日志验证：300 个写入 token 能入库并计费，重复导入不重复计费。测试数据不写入真实数据库。

## 交付边界

本版本修复了 TokBar 对非零写入量的处理。没有修改官方 Codex 客户端或服务端，也没有改变用户的登录、代理或遥测设置。真实页面仍可显示 0，这与上游返回一致，不能承诺产生非零写入数据。

页面美元成本是按日志与模型价格估算的 API 成本，不是 ChatGPT 订阅的实际账单。
