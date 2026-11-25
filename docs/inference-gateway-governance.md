# 本机推理网关治理基线

日期：2026-11-25
状态：工作区加固实现；最终 candidate、部署及新代码生产界面验收待完成。

本文描述已通过定向回归与只读复核的工作区合同，不表示正在运行的安装版已包含这些修改；候选及生产验收以机器收据和实际安装身份为准。

## 1. 信任边界

本机推理网关（`src/app/inference_gateway.rs`）只监听 `127.0.0.1`，服务单用户桌面 Agent。
客户端只持有本机令牌，真实 Provider Key 留在 Agent；网关按绑定/Profile 聚合多个上游。

默认必须提供有效本机令牌。旧客户端无令牌兼容默认关闭，只能针对具体客户端和当前有效路由范围显式授权；令牌或完整有效路由发生变化后，旧授权不能自动扩大或复活。未知、损坏及不能一致读取的策略状态按未授权处理；读取旧备份不能恢复被撤销的授权。兼容授权不等于识别本机调用进程。

浏览器 Origin、Host、Sec-Fetch 和简单跨站 POST 在解析/转发边界检查，拒绝路径不访问上游。令牌错误不能降级为无令牌兼容；模型发现仍要求有效令牌。相关代码为 `request_guard.rs`、`access_policy.rs` 和 `ai_provider_import/gateway_access.rs`。

## 2. 直连与网关模式

- **gateway 模式**：客户端配置指向 `http://localhost:<port>`，由网关做协议互译、兼容降级、用量记账。
- **direct 模式**：客户端配置写入真实 Provider 地址与凭据，绕过网关；本机用量不计入台账。

富工具客户端（Codex、Claude Code 等）在 direct 模式下无法获得网关的以下保护：

1. `function_call` / `function_call_output` 历史降级；
2. 工具结果图片/文件移除；
3. `namespace` / `web_search` 扩展工具移除；
4. 400/422 诊断与重试；
5. 本机 request id 与用量归集。

## 3. 直连风险闸门

`src/app/ai_provider_import.rs` 的 `direct_compatibility_warning()` 对富工具客户端始终给出直连风险。
`require_direct_risk_acknowledgement()` 构成后端闸门：

- 风险非空且未显式确认时，`disable_gateway_binding()` 在**改写任何客户端配置之前**返回错误；
- 确认后，绑定簿记写入：
  - `direct_risk_acknowledged_at`
  - `direct_risk_reason`
- 事件日志记录 `直连风险已确认`，作为审计事实。

前端在切换到 direct 前读取 `AIProviderImportStatus.direct_warning` 并弹确认框；确认后才传 `allowDirectRisk=true`。
“停网关并全部解绑”是用户显式整体动作，会记录风险但不再逐客户端二次确认。

## 4. 资源边界

- 入站 body 默认 64 MiB（环境变量 `HIMIND_AGENT_GATEWAY_INBOUND_MIB` 可覆盖，范围 32–512 MiB）。
- 出站 body 预算 24 MiB；fallback 改写后会再次检查，超出则拒绝而不是继续发送。
- 非流式上游响应最多 32 MiB，超出返回 502，不再静默截断成非法 JSON。
- 上游错误体最多读取 1 MiB，避免错误页拖垮内存。
- 图片解码前检查像素数，超过 4000 万像素只保留原图引用，不做解码预览。
- 连接上限 32；单客户端并发请求上限 8（`MAX_INFLIGHT_PER_CLIENT`），超限返回 429 并计入失败用量。
- 长流式请求会持续占用并发槽，防止一个失控客户端挤占其他客户端。
- 每逻辑请求最多 8 次真实上游发送、默认总预算 600 秒；兼容改写、重试和候选切换共用预算。成功响应的首次读取（即使读取为空或失败）永久关闭重放权，不能用“尚未向客户端输出”推断上游未执行或未计费。
- 每服务及凭据身份最多 4 个实际执行、8 个 FIFO 排队，排队最多 500 ms，且受原请求剩余预算约束；身份桶最多 256。取消会移除等待者，本机拥塞不惩罚 Provider，也不授予跨供应商切换权。
- accept 仅捕获一次单调开始时间与预算，同一 Lifetime 进入 monitor 和 handler；调度延迟不会获得新窗口。monitor 约每 25 ms 扫描，属于轮询周期而非硬实时 SLA；deadline 不发布 caller-cancelled，后续清理不覆盖首个停止原因。
- 下游读写经私有非阻塞边界；仅对 WouldBlock 以最多 10 ms 的等待间隔重查同一取消信号及原期限，不依赖 shutdown 中断待决同步 I/O。部分写立即返回以推进偏移，永久错误不重试；10 ms 是调度间隔而非硬实时 SLA。
- 期限关闭 socket 不代表任意 CPU、resolver 或 OS I/O 已停止。真实 handler owner 退出之前继续占用 32 个连接槽之一；不可中断的工作不会通过“账面释放槽位”增加实际并发。
- 满容量响应只有固定、有界内容；accept 最多做一次显式非阻塞 write，不重试、不 flush。可能只发送部分 503 或直接关闭，不能承诺完整错误响应已送达。
- HTTP 运输使用固定共享执行器（2 个 I/O worker、最多 4 个 blocking worker、64 个实际 poller）；DNS 最多 4 个实际 OS job、无等待队列。取消调用方不能提前释放仍在运行的 DNS job 槽。

## 5. 可观测性

每个请求生成独立 request id，结构化事实贯穿 route、attempt、用量和最终结果。诊断不保存完整 prompt、明文 Key、本机令牌、任意上游错误文本或携带凭据的 URL；路由标识使用分帧散列，错误使用封闭枚举。

- `data/ai-usage-local.jsonl` 保留原 token/平台计费字段及 request id；上游没返回的 token 不估算。完整缓冲读取的数字用量不因下游写失败丢失；中断流只保留已观测数字并标记可能不完整。
- `logs/ai-gateway-traces.jsonl` 记录最多 8 个 attempt、64 个决策事件，包含排队/等待、headers 耗时/状态、失败分类、body 字节、首字节、TTFT 和最终 outcome；溢出与 observer 收集损失显式计数。
- `logs/ai-gateway-events.jsonl` 是网关封闭事件专用 sink，原有公共日志系统不被全局替换。
- `status` 是本机逻辑响应状态，`last_upstream_status` 是最后上游状态；下游另记本机接受字节、write/flush 次数及首个失败操作/类型。成功 write/flush 不证明对端应用已收到，晚来的 200 标签不能覆盖已记录的交付失败。
- `write_calls` / `flush_calls` 统计 Recorder 层的 Write/flush 调用，内部 WouldBlock 等待不冒充成功写入，也不作为逐次原生系统调用计数。
- observer 竞争或中毒时不等待；request id 与下游事实独立保留最小终态，详细 attempt 可能缺失。取消/deadline/panic 的最终状态不依赖 observer 写入成功。

TTFT 是本机解析到首个完整、有效的文本或工具 delta 的时间，不是收到 headers、role、usage、keepalive、半截 JSON 或任意首字节的时间，也不是 Provider 内部生成时钟或客户端接收时间。非流式完整缓冲使用 `buffered_response_complete_ms`，不伪称 token 到达。

trace、events、用量和能力观测共用 1 个实际持久化 worker、64 个 try-send 队列；无 caller-runs、无每请求线程。单记录最多 64 KiB、元数据有长度界限；文件锁等待最多 250 ms、排队超过 2 秒丢弃并计数。启动时捕获目标 home，队列 job 不跟随后续环境变量漂移。trace/events 各保留 8 MiB 加上一份；用量超阈值仅读取最近 16 MiB 的完整尾行，不为备份再次全读超大原件。

这些记录是有限 best-effort 诊断，不是持久事务或计费收据；队列满、超龄、I/O/锁错误、进程退出或发布竞争会丢记录。不可强停的文件 I/O 仍占唯一实际 worker 槽，不能衍生无限工作线程。用量概览的控制面 `read_all` 未因此获得有界全账本内存保证。

用量聚合继续提供 `failures`、`failure_rate`、`avg_latency_ms`、`p95_latency_ms` 和最近失败列表；未增加独立诊断页面或声称每个指标已在 UI 展示。

## 6. 运行时能力观测

`ai_capability_observations.rs` 记录“兼容回退后上游成功”的事实：

- key = Provider（未知 Provider 带 host）+ 协议 + 能力名；
- 至少累计 2 次成功回退，后续请求才会提前降级，避免一次偶发 400 造成永久降级；
- 观测 7 天后过期，Provider 修复后不会永久被预降级；
- 预降级处理 Responses 入口的 `reasoning_history` / `tool_result_media` / `tool_history` / `unsupported_tools`；
- 观测写入 `ai-capability-observations.json`，最多 128 条；
- 请求只读 captured Destination 上的 128 项 try-lock view；冷加载与成功更新经同一个有限 worker，前台不等文件 I/O 或 cache 锁。cold、竞争、中毒和发布丢失均计数，安全空回退不禁用常规兼容重试。
- 文件读取最多 256 KiB + 1 字节，并验证 schema、身份、feature、数量与时间；完整 cooperative lease 覆盖读改写。坏文件、过大文件和未来 schema 保留原件并拒写，不把读取失败当成可写空状态。
- 发布在文件 I/O 之外；竞争时可能保留旧 view，7 天有效期仍约束使用，未承诺跨进程实时 view 一致性。中毒 view 在重启前保持安全空。
- 状态接口继续返回 `capability_observations`；现有 list 错误仍可能被命令映射为空，不能声称新增了可见的读取错误态。

## 7. 凭据脱敏

- `GatewayBinding` 不再派生 `Debug`，自定义 `Debug` 把 `api_key` 与 `token` 输出为 `<redacted>`。
- `redact_message` 对面向用户的既有诊断识别 `x-api-key:`、`api-key:`、`authorization:` 及裸 `sk-...` 令牌；它不代替日志生产者的封闭字段合同。
- trace/events 生产者不传入原始 reqwest 错误、完整上游正文、URL、凭据或 prompt。测试覆盖真实 producer → 捕获路径 → 实际 sink，不能用已退役的 cfg(test) 字符串 helper 冒充生产日志证明。

## 8. 多路由健康切换

- 同一 `exposed_model` 允许配置多条上游路由；“别名 + 服务 + 上游模型”完全相同仍会被拒绝。
- `ai_route_health` 在进程内记录路由健康，键为服务（凭据）+ 规范化端点 + 上游模型 + 协议，不把 API Key 写入状态：
  - 认证默认冷却 5 分钟，额度默认 15 分钟，限流默认 30 秒，暂时/网络失败默认 2 秒，超时默认 5 秒；有效 Retry-After 可延长，最多 15 分钟。
  - Closed/Open/HalfOpen 与 generation lease 限制过期恢复只有一个实际探测；排序只观察，不预占探测槽。成功 headers 不足以判健康，须结算完整响应或明确不属于健康失败的拒绝。
  - 本机取消、deadline、拥塞或下游交付失败只 abandon；已半开的 abandon 仍保留 2 秒保护，不把本机故障计成 Provider 故障。不同凭据或协议独立。
  - 注册表最多 256 条；不淘汰实际在途/探测或尚未过期冷却。它是进程内有界恢复状态，非分布式健康服务。
- `gateway_bindings` 在同模型组内按健康状态稳定排序，健康路由优先；
  发送阶段还会在同一请求内按候选顺序切换（见第 10 节）。
- 这是快速失败切换，不持久化；重启后重新探测。

## 9. 媒体缓存回收

- 存储页提供「清理推理媒体缓存」：保留最近 30 天且最多 2000 个文件。
- 只删除 `media-inbox` 下的自动外置原图/预览，并同步清理
  `capability = inference.media-normalize` 的登记记录。
- 用户生成的其它媒体（`image.generate` 等）不受影响。

## 10. Responses 协议兼容方言语义

上游即使声称支持 Responses，也可能对历史 `input[].type = "reasoning"` 返回泛化 400。网关只在真实 4xx 后先移除这些不可重放的推理条目并重试，保留普通消息、function call/output、工具定义和顶层 reasoning 配置；这属于协议收敛，不按 Provider 名称分支。详见 [ADR 0034](adr/0034-inference-protocol-and-route-isolation.md)。

## 11. 同请求路由切换

- 首次写出前，网关会按候选顺序尝试同一上游协议的路由：直通路径要求 Provider 与上游模型一致；Responses→Chat 转译路径允许不同服务、账号和上游模型，并为每个候选独立转换、映射模型和执行兼容规则。跨线协议的备用仍不会接收另一种协议已序列化的负载。
- 401/403/408/429/5xx 或网络失败会切换到下一条候选；成功响应、400/422 不会切换；
- 每条候选最多再尝试一次可恢复的暂时失败/限流；有界退避与抖动尊重 Retry-After，过长等待抑制本地重试，不能把它截短后提前发送。兼容改写、候选切换均通过同一个实际 send 入口，共享最多 8 次发送和原始总 deadline；候选最多 4 条。
- 认证、额度、限流、无效请求、兼容、网络、超时和取消分开分类。不会根据任意错误 message 猜测额度耗尽；仅检查有界、结构化错误码。成功响应首次读取后永久不重放，首次客户端输出不是唯一边界。
- 所有候选都失败时才把最后一个失败返回客户端。
- 路由健康状态是进程内状态，Agent 重启后从健康开始。
- 能力观测是保守预降级；若 Provider 行为再次变化，7 天后观测过期并重新探测。

流式翻译器（Responses/Anthropic/Chat 四向）区分成功、失败与截断：

- 上游流内 `error` / `response.failed` 必须向客户端发出失败事件；
- 失败后不得再合成 `response.completed`；
- `finish_reason=length` 映射为 `response.incomplete`；
- 失败请求按 502 记用量，不按 HTTP 200 记成功；
- Chat SSE 在完整事件边界上已出现非空 `finish_reason` 时，允许上游随后直接 EOF，无需额外 `[DONE]`；半截 JSON、未完成事件或空终态仍然失败。

## 12. 控制面一致性与数据面复用

- 绑定存储区分 Missing/Ready/Recovered/Unreadable；坏文件不当首次空配置，保留原件/有效恢复事实。服务、Profile、绑定的完整读改写在跨进程 lease 下重读及比较 revision；外部客户端配置通过意图和恢复步骤处理，不宣称跨文件天然原子。
- 桌面和 Capability 删除共用应用用例，检查所有 Profile 主/备用服务和直连引用，避免绕过入口留下悬空路由。
- 有效路由快照按文件原生身份/revision 复用，身份不确定时回到权威读取或明确失败，绝不把未知 revision 当命中；策略/健康在静态缓存之后应用。未变配置的读取/DPAPI 次数已有计数回归，未宣称零文件系统采样。
- HTTP Client 按端点/代理等运输身份复用；认证按请求附加，不共享客户端凭据/cookie。借用中的 Client 不因 cache 淘汰失效。

## 13. 验收

```powershell
cargo test --locked --bin himind-agent app::inference_gateway:: -- --test-threads=1
cargo test --locked --bin himind-agent direct_risk -- --test-threads=1
cargo test --locked --bin himind-agent rich_tool_direct_override_has_explicit_warning -- --test-threads=1
npm run build   # frontend
```

以上为检查范围示例，执行前须按 `docs/validation-policy.md`、`docs/fast-build.md` 使用受管构建根、operation 锁与隔离数据。最终完整 candidate/release 及新代码生产 UI 验收须独立完成；旧安装版冒烟和 mocked Tauri 浏览器夹具不能替代。

加固依据和固定 magpie 提交的原始比较见 [2026-11-24 评审](reviews/ai-service-magpie-maturity-20261124.md)。只借鉴小型策略和失败契约，不引入另一套 Agent、分布式服务发现或无需求账号池。
