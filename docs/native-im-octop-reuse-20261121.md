# Octop IM 复用决策

日期：2026-11-21。依据：[ADR-0036](adr/0036-native-im-channels-and-optional-workbench-integration.md)。

采用 **参考移植 octop-gateway 的微信协议，以 Rust 薄适配器接入现有 Agent**。不默认依赖完整 Python gateway 包。用户已确认开始实施，并明确要求研究 Octop 来提高效率。

| 已核实来源 | 固定提交 | 用途 |
| --- | --- | --- |
| [TencentCloud/octop-gateway](https://github.com/TencentCloud/octop-gateway) `1.0.4` | `f7b419dc61e62b1387ed8196e94d572097662f75` | MIT；微信 QR、认证头、长轮询、消息别名和发送上下文的协议参考 |
| [TencentCloud/Octop](https://github.com/TencentCloud/Octop) | `30f4aecd2e14e7eeee639b8c6c33c9f404463df8` | MIT；只读比较宿主租约、上下文版本及多通道边界 |

选用 Rust 的原因是当前 Agent 已有 HTTP/TLS、serde、凭据、进程和存储设施；完整 gateway 要求 Python >=3.12 并包含多个平台 SDK。参考薄协议可减少扫码与头字段试错，同时保持宿主掌握执行及持久化。

## 采用与修正

- 借鉴 QR 的 `bot_type=3`、认证头和 API 请求体、snake/camel 响应别名、消息稳定 ID、35 秒轮询以及 context_token 需求。文本优先；媒体协议留到受管附件边界成熟后。
- 上游 cursor 在内存中先推进再投队列；HiMind 要先事务落 inbox，再提交 cursor。上游自动 processor 和内存会话队列不进入 Agent。
- 上游发送 `client_id` 每次随机；HiMind 要由持久 outbox 提供稳定 delivery/client_id/part，网络断开或解析失败标记 unknown，不自动重发或重跑原任务。
- 上游 token 缓存和外部身份默认映射不作为 HiMind 授权；扫码、本人 sender 绑定、组织委托和工作区授权分别验证。context_token 由宿主按实例／发送者密封保存。
- QR 回传的 base URL 同样校验，HTTP 禁止自动重定向；不把原始响应、token 或媒体密钥写入 Debug／普通错误。附件需限制下载大小、媒体类型与路径。
- 保留 [MIT 原文和来源说明](../third-party/octop-gateway/README.md)；发布时还需验证通知文件已进入实际制品。

## 证据边界

上游源文件、固定 blob SHA-256、Windows 检出字节哈希和逐文件行号保存在工作区长任务 `evidence/r001-start/octop/`。上游复用评审基于源码和本地协议夹具。

HiMind 的 Rust 适配器已在私人电脑用本人账号完成扫码、两轮微信对话以及从微信到桌面再回到微信的同会话接续。对应 A01、A03 的人工确认和脱敏账本在长任务 `evidence/r001-start/r038-followup/production-pilot.md`。三次微信回复的手机实收均已确认，旧构建的账本仍记录送达未知。主动发送窗口、上下文有效期、稳定 `client_id` 的平台去重保证和媒体限制仍需按[验收合同](native-im-acceptance-scenarios-20261121.md)分别验证。
