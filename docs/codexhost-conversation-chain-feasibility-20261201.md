# Codex Host / T3 Code 对话与执行器调度参考

日期：2026-12-01。状态：架构评估与实施建议，不代表相关能力已实现或已通过安装版验收。

## 结论

**可行，而且与 HiMind 现有会话架构兼容。** 建议分工借鉴：T3 Code 作为多 provider 后端调度、能力合同和持久运行状态的主参考；Codex Host 作为消息队列、steer/停止退路和桌面对话行为的主参考。由 HiMind 现有 Rust 宿主实现，不直接移植两边 TypeScript 运行时，也不新建第二套会话、Mission 或恢复数据库。

最重要的产品差距是：HiMind 当前把“发送”与“当前执行轮次互斥”。活动轮次期间 `send()` 会拒绝发送，能力快照也将 `supports_message_queue` 固定为 `false`；只有 Codex 在支持时可以显式 steer 当前轮次。Codex Host 可将消息入箱、等待后续轮次，也能在目标轮次仍运行时 steer；需要保留一项重要限制：当前外部 Thread 队列只存在 Host 进程内存，Host 重启会丢失。HiMind 应借鉴其交互语义，并将队列放入自己的持久账本。

建议的统一语义是：**普通发送先进入 HiMind 自己的持久会话队列；“追加到当前轮次”仍是独立操作，只在执行器明确支持原生 steer 时显示。** Host 队列不伪装成每个外部执行器的原生队列能力。

**插件已经是共享底座的消费者，应随本次一起升级。** 最新 Agent 已有 `HiMindConversation` SDK v2、受控插件视图桥接及可选面板，最终复用桌面同一套 managed session、请求/事件账本和 provider adapter。主要工作是扩展现有路径的持久队列、流式预览、按轮结果读取、未知回执对账与刷新续接，不需要从零另建插件对话引擎或 SDK。通用后台 Broker 仍未开放 managed 会话；它与已可用的插件视图提案入口要分别判断。

## 审查范围

Agent 本轮执行 `git fetch origin`，发现原基线 `1bb51cd93847a47ce59e3c18ad30606117224714` 之后新增 5 个提交，包含插件共享创作对话、开发安装修复和微信受管会话。先保存已有 tracked 改动，再以 `git merge --ff-only origin/main` 快进，最后恢复原改动；7 个重叠文件自动合并成功，无未解决冲突。当前 `main`、`HEAD` 与 `origin/main` 均为 **`aeb20857d143b037de27df78fdce46dd85daff03`**，ahead/behind 为 `0/0`。原有未跟踪文件保留；备份 stash `472df1f8b48ace17e222f4e9c6e4db41a2e518f7` 仍在，未删除。本报告依据更新后的提交加当前工作树，不代表已安装产物。

HiMind 依据当前 `himind-agent` 工作树审查。相关会话 UI、服务和部分运行时源文件存在未提交改动；结论描述当前源码，不等于某个已安装版本或生产版本。已在隔离目录浅克隆上游默认分支：Codex Host `cdd2622bee19a16b549233585604c555d1fc4388`（2026-12-01），T3 Code `2e424655e3cdc0e0d8337807d97cd1e6de90bf53`（2026-12-01）。对照 [Codex Host external queue](https://github.com/BytePioneer-AI/codex-host/blob/cdd2622bee19a16b549233585604c555d1fc4388/packages/host-runtime/src/external-thread-queue.ts)、[external steering](https://github.com/BytePioneer-AI/codex-host/blob/cdd2622bee19a16b549233585604c555d1fc4388/packages/host-runtime/src/external-turn-steering.ts)、[T3 ProviderAdapterRegistry](https://github.com/pingdotgg/t3code/blob/2e424655e3cdc0e0d8337807d97cd1e6de90bf53/apps/server/src/orchestration-v2/ProviderAdapterRegistry.ts)、[ProviderSessionManager](https://github.com/pingdotgg/t3code/blob/2e424655e3cdc0e0d8337807d97cd1e6de90bf53/apps/server/src/orchestration-v2/ProviderSessionManager.ts) 和 [Orchestrator](https://github.com/pingdotgg/t3code/blob/2e424655e3cdc0e0d8337807d97cd1e6de90bf53/apps/server/src/orchestration-v2/Orchestrator.ts)。

Codex Host 的直接子代理 Session 与 HiMind 的用户会话不是同一领域对象。本报告借鉴的是持久 Session、消息入箱、队列编辑/移除、当前轮次 steer、取消和冷恢复等链路语义，不将子代理父子关系硬套到 HiMind 项目会话树中。

## 上游差异与适配选择

| 维度 | Codex Host 最新版 | T3 Code 最新版 | HiMind 应采用的部分 |
| --- | --- | --- | --- |
| 产品运行模型 | 扩展并控制 Codex Desktop 的 Thread，同时经 Harness adapters 运行 Claude Code、Pi、OpenCode 等外部执行器；与 Desktop/Host 集成边界较紧。 | 自有控制面；Orchestrator 持有 Thread、Run、ProviderSession 和事件投影，通过 ProviderAdapterRegistry 运行原生 provider。 | 保留 HiMind 自有 Tauri/Rust 服务和 managed session 身份，借鉴 T3 的 provider-neutral 后端边界。 |
| 外部执行器能力 | Session 暴露动态能力。Steer 优先走当前 provider 原生能力；未收下且结果明确时可停止当前轮并开始新轮；结果未知不自动重试。 | capabilities 显式描述 native resume、active steering、interrupt-restart steering、queued messages、terminal 状态质量等，行为留给各 adapter。 | 用 T3 的分项能力合同建模；参照 Codex Host 的目标 turn 校验和 steer 交付体验。未知送达维持 HiMind 的 ledger 对账原则。 |
| 队列 | 有 add/list/update/delete/reorder/start，完成后可自动推进；失败、中断、未知结果会暂停。外部队列当前是进程内 `Map`，Host 重启即丢失。 | `queued-run` 是 Orchestrator 投影状态的一部分，命令带稳定 ID 和 receipt；队列有排序、编辑、取消、恢复、转 steer 等操作，集成测试覆盖持久状态重放。 | 队列应由 HiMind `LocalRunLedger` 持久化；采用 Codex Host 的清晰 UI 操作和暂停语义，借鉴 T3 的 durable command / replay 设计。 |
| Session 生命周期 | provider 适配器管理原生 Harness Session；Host 维护 Thread/Turn、队列和交付状态。 | ProviderSessionManager 显式 open/get/close/release/detach，Orchestrator 以 providerSession/providerThread/providerTurn 关联 Run，并处理模型切换、handoff 和重启恢复。 | T3 更接近 HiMind 的多 provider 执行生命周期；仍要复用 HiMind 自己的 Mission、WorkflowRunner、LocalRun 与权限合同。 |
| 定时调度 | 外部执行器计划复用 Codex Desktop 官方 Automation，只支持本地、个人、固定聊天；Codex Desktop 必须打开。不是独立 occurrence scheduler。 | 被审查的 Orchestration V2 主体是 Thread/Run 编排，不提供与 HiMind Mission 等价的 occurrence、预算、租约、独立复核和结果发布合同。 | 两者都不替代 HiMind Mission。保留 HiMind 调度权威，仅复用 provider session/turn 适配和交互链路。 |

这也修正了“严格借鉴”的边界：**照搬 Codex Host 的队列实现会丢失 HiMind 已有的持久化保证；照搬 T3 Orchestrator 会重复建设 HiMind 的 Mission/Workflow 与账本。** 应借鉴行为与 contracts，再在 HiMind 现有责任边界内实现。

审查依据包括 Codex Host 的 [队列协议与重启边界](https://github.com/BytePioneer-AI/codex-host/blob/cdd2622bee19a16b549233585604c555d1fc4388/docs/architecture/external-thread-queue.md)、[steer 选择与未知回执语义](https://github.com/BytePioneer-AI/codex-host/blob/cdd2622bee19a16b549233585604c555d1fc4388/docs/architecture/external-thread-steering.md) 和 [定时任务边界](https://github.com/BytePioneer-AI/codex-host/blob/cdd2622bee19a16b549233585604c555d1fc4388/apps/wiki/en/docs/agents/schedules.md)；T3 的 [provider capability contract](https://github.com/pingdotgg/t3code/blob/2e424655e3cdc0e0d8337807d97cd1e6de90bf53/packages/contracts/src/orchestrationV2.ts)、[command/event receipts](https://github.com/pingdotgg/t3code/blob/2e424655e3cdc0e0d8337807d97cd1e6de90bf53/apps/server/src/orchestration-v2/CommandReceiptStore.ts) 和 [replay recovery tests](https://github.com/pingdotgg/t3code/blob/2e424655e3cdc0e0d8337807d97cd1e6de90bf53/apps/server/src/orchestration-v2/testkit/OrchestratorReplayRecovery.integration.test.ts)。本次读取源码与测试，不运行上游测试套件。

固定提交的根许可证分别为 Codex Host **LGPL-3.0**、T3 Code **MIT**。本轮仅对照源码、设计和行为，没有复制实现。后续直接移植前仍需核对所选文件及依赖的许可和归属要求。

## 现状与发现

### 高：运行中无法排队

- **层：** 对话交互 / 控制命令。**置信度：0.99。**
- HiMind UI 在 `WorkspaceConversationPanel.tsx:768-775` 拒绝活动轮次中的普通发送；状态能力快照在 `session_service.rs:323-330` 明确返回 `supports_message_queue: false`。这对普通对话是直接可见的流程缺口。
- 当前 Codex steer 是有边界的原生操作：以当前 `expected_turn_id` 锁定目标轮次，核对后才调用 `turn/steer`。应保留为独立能力，不把它降格成“发送时碰巧追加”。参见 `requests.rs:317-381` 与 `runtime/codex.rs:1046-1122`。
- **建议：** 增加 HiMind 持有的持久 inbox 和 FIFO dispatcher。活动轮次期间按发送入队；只有用户明确选择且 provider 能力确认时才 steer。

### 中：待核对请求不是会话队列

- **层：** 持久化 / 发送恢复。**置信度：0.98。**
- 当前 UI 的 `localStorage` 记录 create/send/steer 请求身份，用于页面重载后继续核对未知投递；真正的请求账本已在 `LocalRunLedger`。它是恢复线索，不是可排序、可编辑、可移除的消息 inbox。参见 `WorkspaceConversationPanel.tsx:60-71,420-442` 与 `requests.rs:194-315`。
- **建议：** 为队列项建立独立、宿主持久的身份和状态。浏览器本地存储仅保留草稿与视图偏好，不作为派发权威。

### 中：实时更新依赖短间隔轮询

- **层：** 事件传输 / UI 状态同步。**置信度：0.95。**
- UI 通过事件游标读取会话事件，活动轮次大约每 300ms 再查一次、空闲时约每秒轮询；读取事件有历史游标与分页支持。参见 `WorkspaceConversationPanel.tsx:553-615`。持久事件日志已经提供了恢复和补读的可靠基础，但轮询不应成为未来队列确认、运行状态和消息事件的唯一推送方式。
- **建议：** 在现有事件日志上加桌面事件订阅；订阅断开后按 sequence cursor 补读，保留轮询作为降级路径。事件仍以持久日志为事实来源。

### 中：不同执行器的恢复能力不能假设一致

- **层：** provider 生命周期。**置信度：0.96。**
- 受管会话已有稳定 `managed session_id`，绑定 provider 原生 Session、工作区和项目，并有请求去重、事件投影和未知送达对账；这是可复用的强底座，见 `runtime/control.rs:5-19`、`requests.rs:1-4,576-650`。
- Codex 原生支持目标轮次 steer；Claude、Harness 和 OpenCode 的会话、停止、恢复能力各异。ACP Workflow 与交互会话的恢复合同也不相同。统一队列可以由 HiMind 实现，原生 steer、interrupt、resume 必须继续按 provider 能力暴露。
- **建议：** 后端返回结构化 capability snapshot，至少区分 `host_queue`、`native_steer`、`interrupt`、`resume` 和附件能力。未声明、已过期或现场不可确认时 fail closed。

## 架构判断

HiMind 目前的调用链是：

```text
WorkspaceConversationPanel
  -> managedSessions (Tauri command client)
  -> invoke_managed_session / session_service
  -> LocalRunLedger + request ledger + event ledger
  -> provider adapter (Codex / Claude / ACP)
```

该边界适合演进。建议只在 `session_service` 与 provider adapter 之间增加 **ConversationCoordinator**，由它持有每个 managed session 的队列、串行派发、消息状态和恢复规则：

```text
Conversation UI
  -> typed session / inbox commands
  -> ConversationCoordinator
  -> durable session inbox + request/event ledger
  -> provider adapter + verified capability snapshot
```

队列和外部运行时要分层：HiMind 的 inbox 接受一条消息，只表示“宿主已持久接收”；provider 回执才表示“已交给执行器”；原生事件才表示“执行器开始/结束”。三个阶段应分别展示。消息的 `inbox_item_id`、宿主 `request_id`、provider request ID 和 native `turn_id` 不能互相替代。

Mission/Workflow 继续负责定时计划、occurrence、attempt、权限授权、预算、独立复核和产物发布。普通会话队列属于 `managed session`，不把每条聊天消息转成 Mission，也不让 Mission 直接派发 UI 消息。

## 插件对话底座：当前可用范围与收益

### 最新版已具备的底座

新增提交 `49453db` 已实现插件创作对话。本次核对的实际路径是：

```text
插件自有 UI / 可选默认面板
  -> window.HiMindConversation（SDK v2）
  -> invoke_plugin_view_capability / host.plugin-conversation.v1
  -> 校验真实窗口、文档来源、已启用插件、conversation.proposals
  -> plugin_conversation：上下文解析、请求命名空间、会话归属
  -> workspace.session.managed.create/send/request.get/events/interrupt
  -> 共享 session_service / LocalRunLedger / provider adapters
```

| 层 | 当前实现 | 对本次改造的影响 |
| --- | --- | --- |
| 公共会话服务 | Gateway 注册 managed 会话能力，桌面和插件桥接最终进入同一 `session_service`、请求/事件账本。见 [service.rs](../src/capability/service.rs) 和 [managed_sessions.rs](../src/app/managed_sessions.rs)。 | 队列和派发协调应放在此公共层，两端共享状态；无需新建执行引擎。 |
| 受控插件桥接 | [commands.rs](../src/app/commands.rs) 校验实际窗口 label、文档来源与已启用插件；[plugin_view_shell.rs](../src/app/plugin_view_shell.rs) 仅向声明 `conversation.proposals` 的视图注入 SDK。 | 已有可用入口，不是“插件 UI 无法调用 managed 会话”。首批扩展这个入口，不直接放开所有 managed 能力。 |
| 插件会话适配 | [plugin_conversation.rs](../src/app/plugin_conversation.rs) 要求唯一只读 `*.conversation.context` resolver；按 plugin/view/conversation/request 派生 SHA-256 回执键，并用创建回执定位所属会话。Gateway 保留该请求命名空间供内部桥接使用。 | 可信身份、请求去重与上下文版本已有基础；新增 inbox/events/reconcile/restore 必须延续同一归属校验。 |
| 插件 SDK | [conversation.js](../integrations/plugin-view/conversation.js) 已提供 `create/resolve/send/status/observe/stop`，`create` 可接收固定 conversationId。`observe` 每秒轮询，最多 180 次；AbortSignal 只停止观察。 | 扩展已有 SDK 的能力合同、游标和恢复接口，避免再造一个平行客户端。SDK v2、桥接 v1 与业务提案 Schema 是不同版本面。 |
| 可选默认面板 | [panel.mjs](../integrations/plugin-conversation/panel.mjs) 由插件主动挂载，可继承主题、指定目标及审阅回调；插件仍可自行设计 UI。它在内存保存本视图最近 30 轮，活动轮次期间隐藏发送。 | 更新可选面板即可让采用它的插件获得新交互；自有 UI 需主动接入新 SDK 状态。无需强制所有插件采用桌面对话页。 |
| 当前执行范围 | [插件创作对话说明](plugin-conversation.md) 与宿主代码一致：优先已同步的 Codex Agent 网关，其次 Claude Code，创建后固定 provider；Codex 为文本建议，Claude 空工具，不传每轮文件 grant。 | 当前是受控提案对话，尚无 SDK 执行器/模型选择、OpenCode/Harness、附件或交互工具。共享底座升级不会自动增加这些权限与能力。 |
| 通用后台 Broker | [plugin.rs](../src/capability/plugin.rs) 的 `validate_broker_capability_pattern` 仍未允许 `workspace.session.managed.*`，但已有部分历史、来源配置与 registry 能力。 | 此限制不否定上述特殊视图入口。后台插件自主发起会话属于后续单独设计，不是首批必须放开的前提。 |

关键实现：`commands.rs` 的 `invoke_plugin_view_capability`（约 6846 行）；`plugin_conversation.rs` 的 `request_key/resolve_context/owned_session/invoke`；`service.rs` 的 `SESSION_REQUEST_NAMESPACE_RESERVED`（约 4710 行）；SDK `create/observe` 与面板 `sendTurn/watchTurn/dispose`。行号随未提交工作树可能变化。

文档列出创作台、媒体资源库两个首批消费者；本轮未核验其实际消费源码或真实执行，不把文档声明写成端到端验收通过。

### 缺口与共享收益（按优先级）

| 优先级 | 当前行为与机制 | 本次实施能带来的收益 | 置信度 |
| --- | --- | --- | --- |
| 高 | `status` 固定读取 `events direction=latest limit=100`，`terminal_result` 仅在该页匹配回复与终态。长轮次或旧轮次滚出此页后，可能缺失回复、提案或持续 checking。 | 共享按 request/turn 定位的结果投影和游标补读，避免结果正确性依赖“最新 100 条”。需加入跨页、超过 100 事件和多轮历史回归。 | 0.99（机制已确认，现场发生率未测） |
| 高 | `status` 对非 accepted 回执直接返回原状态；没有调用已有 `request.reconcile`，创建回执不明确时 `owned_session` 也无法定位会话。 | 经受控桥接核对同一创建/发送请求，明确区分投递未知、执行中和已完成；重连不盲重发。不能把 indeterminate 当作可重新发送的失败。 | 0.98 |
| 中 | 默认面板有 active 就拒绝 send，共享服务 `supports_message_queue=false`。 | 复用同一持久 inbox：运行中也能提交下一条、查看顺序、取消未派发项；桌面与插件不会各自维护 FIFO。 | 0.99 |
| 中 | SDK observe 只有 running/checking 与最终结果；未暴露桌面包装层的活动文本 preview。 | 共享活动预览与终态事件，减少长时间空等；终态替换预览，掉线后按持久游标补读。 | 0.99 |
| 中 | SDK 允许固定 conversationId，但默认面板每次挂载重新 create，未保存恢复标识，也没有历史/恢复发现接口。 | 按 plugin/view/conversation 的宿主记录恢复会话与待核对请求；刷新或重开后继续原对话。不能只恢复 DOM 或仅缓存消息文本。 | 0.99 |
| 中 | 当前路由为 Codex 优先、Claude 兜底，绑定后不切换；SDK 无模型与执行器选择合同。 | 公共能力目录可先提供真实路由、模型及支持范围，后续按插件用途增加选择。首批保持提案约束，避免承诺桌面所有 provider 都能直接用于插件。 | 0.98 |

成熟度判断：**已有可用的提案对话最小闭环，共享后端基础成立；长会话结果定位、恢复和交互连续性尚未成熟。** 收益来自提升同一公共底座并扩展现有桥接，不能只在桌面添加队列按钮后宣称插件已同步获得体验。

最新代码还增加了 [channel_work_queue.rs](../src/store/local_runs/channel_work_queue.rs) 的 IM inbox/outbox 与接收租约。它按 channel instance、generation、外部事件和投递目标恢复通道工作，不等于 managed session 可编辑的轮次队列。可借鉴其事务、去重、租约与未知投递处理；保留通道账本负责收发、会话 inbox 负责执行顺序的分层，避免为桌面/插件伪造 channel 身份或重复派发。personal IM/Mission 是否消费新协调层需逐入口分析，不能在本次无条件迁移。

### 共享责任与插件接入方式

```mermaid
flowchart TD
    Desktop[桌面对话页] --> DesktopBridge[桌面会话适配]
    Plugin[插件自有 UI / 可选面板] --> SDK[现有 HiMindConversation SDK]
    SDK --> Bridge[现有受控插件桥接：身份、上下文、提案约束]
    DesktopBridge --> Service[共享 session_service]
    Bridge --> Gateway[现有 managed Capability Gateway]
    Gateway --> Service
    Service --> Coordinator[拟新增 ConversationCoordinator]
    Coordinator --> Ledger[现有请求和事件账本 + 拟新增持久 inbox]
    Coordinator --> Providers[现有原生 provider adapters]
```

图中仅 Coordinator 与持久 inbox 是新增目标；不把通用后台 Broker 画成当前可用的 managed 路径。建议保留以下责任：

1. **宿主统一调度。** session/turn 身份、请求去重、排队、派发、能力、预览、停止和恢复属于共享服务。同一会话的桌面与插件操作进入同一并发 fence；插件无需启动 CLI 或自建队列。
2. **插件保留领域逻辑。** 入队时冻结业务 target、version、snapshot、proposal_schema、可信来源与执行配置；派发前版本已变化则暂停并提示更新上下文，不悄悄重读新内容替代原请求。提案应用前还需插件校验版本。审阅、应用、撤销仍用领域 API。
3. **恢复沿原归属校验。** 当前创建回执绑定 plugin/view/conversation；增加发现/恢复接口时由宿主定位，并校验 workspace 和所属来源。共享目录不是合并会话的依据；插件不能仅凭一个 session_id 接管用户桌面对话。桌面查看已有插件会话与插件加入任意桌面会话是不同能力。
4. **权限维持用途边界。** `conversation.proposals` 继续只生成文本建议，不因调用共享 Coordinator 自动升级为工作区开发或完全访问。未来需要开发型插件会话时另建明确授权合同；桌面用户已选择的 full_access 仍按执行器原生语义执行，二者不能混用。
5. **保留可信调用身份。** 当前视图为 `source=Tauri, principal=plugin-view:<id>`，不能仅靠 Tauri 来源识别主桌面，更不能信任 SDK 自报 plugin ID。队列记录可信来源和授权依据，派发时复核插件禁用或授权撤销；新 request/事件/游标/产物查询都沿原会话校验。
6. **观察与执行分离。** `dispose` 或 AbortSignal 只结束插件观察；用户点击停止才按原 request/expected_turn_id 中断。预览可为临时态，终态以持久事件为准；不能承诺每个 token 都持久保存。通用后台 Broker 若后续开放，应另处理调用期 token 与长期执行寿命，不缓存过期 token 续用。

### API 与 SDK 的兼容策略

- 以现有 managed 合同增加版本化 inbox 操作（拟议 `inbox.enqueue/list/update/cancel`），由桌面与受控桥接共同消费。现有 `.send` 和 SDK `send` 的 provider 接受回执不能无提示变成“仅已入队”；旧 send 与新 enqueue 必须共享派发锁，不能绕过已有队列。
- 扩展已有 `HiMindConversation`，提供能力发现、队列、事件游标、按轮结果、受控 reconcile 和恢复。新增能力使用显式版本/特性检查；当前 SDK v2 已替换旧 open API，不能再靠同名不同语义强制升级所有插件。
- 结果投影保留同一 request、native turn、业务 target/version 和提案 schema，避免客户端换一个 schema 核对时混淆领域结果。对账必须查原请求，不通过重新 resolve/send 试探是否投递成功。
- 默认面板消费新状态，自有 UI 用 SDK 自由组合；不依赖整个 `WorkspaceConversationPanel.tsx`，也不把桌面 Tauri 文件选择器、凭据或任意路径授权塞入插件 SDK。
- 首批只扩展 `host.plugin-conversation.v1` 或其显式新版受控操作；**不要求放开整个 `workspace.session.managed.*` Broker 白名单**。后台自主会话、任意 provider 与附件作为独立范围评估。

### 纳入后续功能实施的验收

- 一个现有插件与桌面查看/控制同一插件所属 managed session：活动轮、队列、终态一致；并发发送唯一排序、不重复 turn，旧 send 不能抢过排队项。
- 超过 100 条事件、跨页回复/终态、旧轮次结果仍能准确查询；结果不能错配到其他 turn 或提案 schema。
- 创建或发送回执未知、窗口刷新、面板重开、宿主重启分别用原 conversation/request 恢复或对账；关闭观察不取消任务，不新建 request 重发未知投递。
- 插件预览可见，终态替换预览；断线补读不重复，超过 observe 等待上限不等于执行失败。
- 身份冒充、跨插件/视图/request/cursor、无声明权限、禁用/撤销与派发竞争分别验证；原请求命名空间不能由普通外部调用冒用。
- 入队后业务 revision 改变时明确 stale/暂停；提案应用再次核验，保留插件自身编辑、审阅与撤销链路。
- 现有 send/stop、文本提案权限、主题接入与媒体 SDK 保持兼容；纯历史消费者无需获得发送权限。

宿主已有请求归属、上下文过期/超限、终态同轮匹配、提案结构四个 Rust 单测；它们未覆盖上述完整跨端队列和恢复场景。本轮读取这些测试，未执行 Rust 或真实插件链路。

## 建议的消息状态与行为

持久状态至少区分：`queued`、`dispatching`、`accepted`、`running`、`succeeded`、`failed`、`canceled` 和 `delivery_unknown`。状态变更同时记录 session、inbox item、request、turn 与 provider 身份。

- 普通发送：入队并返回 durable `inbox_item_id`。该回执不声称 provider 已接受。
- 空闲会话：dispatcher 按 FIFO 取下一项，同一会话最多一个派发/执行轮次。
- 正在运行：普通发送入队；显式“追加到当前轮次”仅在原生 steer 可用且目标 active turn 精确匹配时调用。
- 修改或删除：只允许改动尚未开始派发的队列项；操作与派发竞争时由宿主原子裁决。
- 停止：请求中断当前 turn，并暂停后续派发；未派发队列保留，显式继续后再推进。失败和未知结果也暂停队列。用户取消一个队列项不停止正在运行的 turn。
- 回执未知：进入 `delivery_unknown` 并阻止同一队列继续越过该项。先查询/对账原 request；不创建新 request、不自动重新发送。
- 恢复：窗口重载或会话切换读取后端 inbox 快照和事件游标。宿主重启后只续接 provider 明确支持的原生 Session；能力不足时显示“需要恢复/核对”，不静默新建 Session。

Codex Host 的队列操作也包括编辑、移除和有条件的 steer；其取消会保留待处理 inbox 项。可参考 `commands.ts:465-569` 和 `continuation.ts:249-331`。HiMind 可以实现同样的用户语义，同时保持自己的持久账本和 provider adapter。

## 可行性评估

| 能力 | 可行性 | 判断 |
| --- | --- | --- |
| 会话历史、模型/执行器选择、活动状态与取消 | 高 | 当前已有会话身份、provider 绑定、请求/事件日志及受管 UI。 |
| UI 级持久 FIFO 队列 | 高 | 与 native provider 无关，主要工作是 LocalRunLedger schema、原子派发/编辑/删除和 Tauri commands。 |
| Codex 原生 steer | 高 | 已实现，但必须保留当前 turn 身份复核、请求账本和未知回执保护。 |
| Claude、OpenCode、Harness 的 steer/resume | 中或低，逐 provider 评估 | 不能因共享 ACP 或同一菜单就推定原生语义相同；不支持时 Host queue 仍可工作。 |
| 跨重启继续派发与 exactly-once | 中 | 宿主可以保证本地幂等和不盲重发；外部执行器若没有幂等 receipt，未知送达无法承诺 exactly-once，必须保留不确定状态并对账。 |
| 事件订阅与断线补读 | 高 | 现有持久事件游标可做 source of truth，增加 Tauri 推送和 reconnect replay。 |

## 实施成本

按一名熟悉 HiMind Rust/Tauri 栈的高级工程师估算；这是工程人日，不含等待真实执行器账号、用户体验评审及发行排期。

| 范围 | 粗估 | 覆盖 |
| --- | --- | --- |
| 持久队列首个纵向切片 | 10–15 人日，约 2–3 周 | LocalRunLedger 迁移、同会话 FIFO/并发 fence、enqueue/edit/remove/list、Codex adapter、队列 UI 与必要浏览器/Rust 回归。 |
| 多 provider 对话调度达到可验收状态 | 再加 10–20 人日，约 2–4 周 | Claude/OpenCode/Harness 能力拆分、取消/恢复差异、未知投递边界、重启恢复、provider-by-provider fixture 与真实执行器验收。 |
| 现有插件桥接、SDK 与默认面板升级 | 再加 2–4 人日 | 接入共享队列、事件/按轮结果、受控对账与刷新恢复，保持现有提案权限与 send 回执兼容；迁移一个现有消费者。 |
| 插件定向回归与真实消费者验收 | 再加 2–4 人日 | 双端同会话并发、跨页结果、未知回执、生命周期、业务版本及身份/权限拒绝路径。 |
| 直接替换为完整 T3 Orchestrator | 不建议按局部功能估算；至少数月级 | 会引入 Effect/TS 运行时、T3 event/projection 模型及新的线程/Run/ProviderSession owner，与 HiMind Mission、WorkflowRunner、LocalRun 职责重叠。 |

首个可见改进可先限定为“运行中可排队 + Codex 原生 steer + 持久恢复”，预计 2–3 周级别。跨执行器达到类似菜单宽度不等于行为等价；是否增加 ACP provider 必须以该 provider 的真实取消、恢复和输入接纳证据决定。

按最新版已有桥接和 SDK，将一个现有提案插件纳入首批，粗估在队列纵向切片上增加 **4–8 人日**，总计 **14–23 人日**；共享合同从第一阶段设计，交付可分批。该范围包括定向回归和一个消费者接入，不包括通用后台 Broker、插件任意 provider/附件、开发型插件授权或完整聊天 UI 包。以上为源码审查后的低置信度工程量，尚无开发实测，不是日历工期承诺；真实消费者若需额外业务迁移应另计。完整通用聊天 UI 包可后续增加约 3–5 人日，不作为共享底座首批前置条件。

## 实施顺序

1. **冻结桌面与插件共享合同。** 定义 inbox item、队列顺序、各阶段回执、能力快照及未知送达语义；同时明确旧 send 兼容、插件身份/访问范围及模型/预览公共接口。不改变既有 Mission、Workflow、外部历史和 provider 权限合同。
2. **实现 Rust 持久队列。** 为同一 session 建立并发 fence 与 FIFO；支持 query、edit、remove、dispatch claim、interrupt-retains-inbox。迁移兼容现存 LocalRun 数据；历史 localStorage 不自动转成队列，以免重复派发。
3. **接入 provider adapter。** Host queue 统一由 Coordinator 执行；Codex steer 继续走原生 `turn/steer`。为每个 provider 明确验证 interrupt、resume 和未知送达处理，不支持则显式拒绝对应原生动作。
4. **接入事件同步。** 持久写入队列/派发/运行/终态事件，以游标订阅和补读驱动 UI，避免只靠计时轮询推断状态。
5. **更新对话 UI。** 运行中发送默认进入待处理列表；消息可编辑/移除；显示队列顺序和明确状态；Codex steer 使用独立轻量图标操作及 tooltip；停止后待处理项仍可见。
6. **按 provider 逐步验收。** 先用合成 adapter 覆盖并发和崩溃边界，再依次在真实执行器上验证排队、steer、停止、重启、未知投递、事件补读和会话归属。fixture 结果不能代替真实执行器证据。
7. **升级现有插件消费者。** 扩展已有 HiMindConversation SDK 和可选默认面板，再迁移创作台或媒体资源库中的一个真实消费者，完成双端同会话、跨页结果、权限拒绝、断线/刷新恢复和业务 revision 验收。插件合同/授权设计从步骤 1 开始，不等桌面完成后再另建服务；真实消费者实现与现场结果需另采证。

## 验收条件

- 活动轮次中普通发送能立即得到持久队列回执，刷新、切换会话和重启 UI 后不丢失。
- 同一 session 的消息严格 FIFO 且同一时刻只有一个 active dispatch；不同 session 可独立运行。
- 队列中的未派发项可编辑/删除；派发已开始后拒绝编辑，并保留清晰状态。
- 停止只作用于被确认的当前 turn；队列保留且暂停后续派发；不支持原生 interrupt 的 provider 不显示可用状态。
- Codex steer 仅对当前 active turn 提供，旧 turn、已停止 turn 和未知状态全部拒绝。
- 模拟 transport 在“持久 reservation 后、外部发送后、回执落账前”分别崩溃时，恢复不会重复投递未知 request。
- 事件订阅断线后从最后 durable sequence 补读，不丢失、不重复显示终态事件。
- 每个 provider 的真实身份、模型、权限、session 和事件都落在同一条 managed session 记录下；不能从另一个项目、workspace 或 session 读入排队项。

## 不在本次结论范围内

本次执行代码同步、定向静态检查与报告修订，未启动新模型会话或派发执行器任务。已有 Codex 交互会话真实证据不证明队列或插件链路已通过；Mission 的同一 occurrence 生产闭环仍按 [Mission 核心与客户端边界](mission-core-client-boundary.md) 和 [原生执行器 Mission 契约](native-executor-mission-contract.md) 独立验收。

本轮主动编辑仅限本报告；Git 快进带入上游实现，恢复原有本地改动，没有另外实施队列或修改功能代码。静态检查用于发现明显合并问题，不代表此次拉取的全部 Rust、运行时或安装产物已验收。

| 本轮检查 | 结果与边界 |
| --- | --- |
| Git 同步与恢复 | HEAD/origin/main 均为 aeb20857d143b037de27df78fdce46dd85daff03，ahead/behind 0/0，无未解决冲突，原改动已恢复，备份 stash 保留。 |
| 前端类型检查 | 在 frontend 运行 `node_modules/.bin/tsc.cmd --noEmit`，退出码 0；约 3.5 秒，仅证明当前工作树类型检查通过。 |
| 插件 SDK / 默认面板语法 | `node --check integrations/plugin-view/conversation.js` 和 `node --check integrations/plugin-conversation/panel.mjs` 均退出码 0；不计作行为测试。 |
| 累计验证规划 | `pwsh -NoProfile -File scripts/verify.ps1 -BaseRef 1bb51cd93847a47ce59e3c18ad30606117224714 -Explain` 退出码 0，read_only=true。它将上游拉取、本地累计 Rust/UI 改动及未分类 .archify 输入判为 full_tests_required=true；本轮未去掉 Explain 启动全测。 |
| 报告核对 | 核对本地引用、空白、冲突标记及实际实现入口；以最终检查输出为准。 |
| 未执行 | Rust 编译/单测、前端生产构建、安装部署、真实插件 E2E 和真实执行器任务。当前任务为同步与可行性分析，这些留待功能实施及合并/安装验收。 |
