# T3 Code 执行器参考与 HiMind 验收边界

参考版本：[T3 Code d51d8c4](https://github.com/pingdotgg/t3code/tree/d51d8c4766f6c8760d5db9428596b98c4f81eab1)（MIT，本文引用设计，未引入上游代码或依赖）。产品与优先级按 [ADR-0035](../adr/0035-project-centered-conversations-and-native-agent-adapters.md)：T3 是实现参考；HiMind 的 Mission、授权、工作区和持久事件仍由现有宿主管理。

| 执行器 | 上游查阅点 | 在 HiMind 如何采用 |
| --- | --- | --- |
| Codex | [CodexAdapterV2](https://github.com/pingdotgg/t3code/blob/d51d8c4766f6c8760d5db9428596b98c4f81eab1/apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.ts)：原生轮次寻址；分开映射沙箱、审批和工具。 | [受管会话](../../src/session_service/runtime/codex.rs) 保留 App Server 路线和显式权限；[定时候选](../../src/runtime/codex_candidate.rs) 有独立执行准入，[Workflow 入口](../../src/workflow/runtime.rs) 核验原计划、当前尝试及候选目录。上游的 Code Mode 或工具实现不能替代该准入的实机证据。 |
| Claude Code | [ClaudeAdapterV2](https://github.com/pingdotgg/t3code/blob/d51d8c4766f6c8760d5db9428596b98c4f81eab1/apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts)：独立管理权限模式、工具和恢复状态。 | [原生 stream-json](../../src/session_service/runtime/claude.rs) 和 [限范围文件授权](../../src/session_service/runtime/claude_files.rs) 与可配置的 Claude ACP 是不同入口。保留停止与权限撤销边界；不能从上游 SDK 推导 HiMind 已有通用审批、命令或计划写入能力。 |
| OpenCode | [ACP 差异实现](https://github.com/pingdotgg/t3code/blob/d51d8c4766f6c8760d5db9428596b98c4f81eab1/packages/provider-acp-registry/src/server/opencodeAcp.ts) 与 [独立 V2 adapter](https://github.com/pingdotgg/t3code/blob/d51d8c4766f6c8760d5db9428596b98c4f81eab1/packages/provider-opencode/src/server/v2/adapter.ts)：先验证具体模式的会话、事件和交互差异，再决定是否需要专用 transport。 | 首选 [现有 ACP 路线](../../src/runtime/acp.rs)。把本机发现、AI 服务配置导入、历史读取、原生会话加载和真实推理分开记录。通用 ACP 目前按次创建单轮会话，不能据此声明受管恢复。 |

共享设计取自 [ProviderAdapterRegistry](https://github.com/pingdotgg/t3code/blob/d51d8c4766f6c8760d5db9428596b98c4f81eab1/apps/server/src/orchestration-v2/ProviderAdapterRegistry.ts)：识别执行器类型、配置实例、可继续会话的身份和实际能力。实施时，只有当前能力和授权都可证实才开启操作。开始、停止、审批及恢复按原始运行身份关联；回执未知先对账。

当前通用 ACP 在发送 prompt 前确认执行器回传了同一配置项的目标模型。通知和权限请求必须属于当前已发送的 prompt 及其原生 session；其他会话的消息不进入结果，权限回调不获放行。用量只取该 prompt 的 JSON-RPC 响应。该修复没有开启新的 mcp、审批、重放或会话恢复能力。

实机证据区分如下：

- Codex：已有指定生产受管会话文件读写；定时试点 r060 尚未成功。候选目录和尝试身份的回归使用合成原生进程，不能替代同一 occurrence 的生产证据。
- Claude Code：已有隔离安装版真实推理和重启后事件补读；另有独立原生文件范围、旧轮停止拒绝及续接验证。Claude 候选恢复仍须在首次发送前持久记录候选与目标文件身份，恢复时通过固定句柄复核身份和冻结内容摘要。目标内容已存在只证明状态一致，不能冒称本轮完成了写入。
- OpenCode 2.3.2：桌面安装版发现、独立 ACP 模型应用与新建/重启加载已有各自证据。R43 独立试验只发送一次，落库恰好一个用户输入，执行器返回 `provider.auth`（403），没有成功输出、工具批准或重试。该结果不是 HiMind 受管推理到达生产的证据。

生产与隔离验收身份、能力限制和剩余项见 [执行器证据边界](executor-evidence-boundaries-20261121.md)。本轮未部署，也未再次派发 r060。
