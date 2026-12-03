# 插件创作对话

Agent 向授权插件视图注入 `window.HiMindConversation` 会话 SDK。SDK 不渲染 DOM，不规定插件的布局、样式、消息排列、交互流程或提案审阅方式。插件使用 React、原生 DOM 或其现有组件系统构建自己的会话界面。Agent 负责创建受管会话、模型路由、持久请求回执、会话事件和停止。插件声明 `conversation.proposals` 权限，并提供自身拥有的只读 `*.conversation.context` 能力。Agent 核验调用窗口、页面来源、当前启用的插件和权限声明。SDK 使用 `invoke_plugin_view_capability`，入口为 `host.plugin-conversation.v1`。其他 Capability、Broker 和 MCP 继续沿用各自权限。

## 会话与本轮上下文

- 受管会话沿用工作区目录与 Agent 项目登记。宿主将扩展视图、对话标识和请求标识分别用于现有的创建与发送回执。一个对话可讨论同目录下的多个业务对象。切换目标会生成新的轮次引用，既有消息里的对象 ID、版本和快照会随原轮保存。
- 插件调用 `window.HiMindConversation.create({workspace, conversationId?})` 创建会话控制器。省略 `conversationId` 时自动分配。调用 `resolve(target)` 取得上下文标签、完整目标和提案 Schema。目标包含 `kind`、`id` 和可选的初始 `version`。插件解析器返回 `schema: himind.plugin-conversation.context.v1`、带版本的同一 `target`、`label`、`data`、`proposal_schema` 和 `proposal_instructions`。每轮发送使用当时解析的目标及版本。
- 解析器只读取指定对象。宿主在打开时核对目标，在发送时按版本重新解析，响应上限为 8 KiB，单轮用户输入上限为 8 KiB。解析器应只返回完成任务所需的摘要，省去本机路径、下载地址和未经用户选定的资产。目标不存在、版本不符和超限会在投递前返回。
- 这批上下文按用户选定的引用在发送时读取。执行器从本轮文本取得快照。交互式工具读取、跨执行器续接和附件传递留在后续批次。

## 执行与提案

- 新对话优先使用已同步的 Codex Agent 网关，其次是已同步的 Claude Code Agent 网关。确定执行器后沿用该受管绑定，路由不可用时显示原因。Codex 使用文本建议模式。Claude Code 发送纯文本，沿用空工具与严格 MCP 配置，每轮经原生回执确认。通用受管会话支持的附件、工具和权限取决于客户端，此入口只提交文本。OpenCode、DeepSeek Harness ACP、外部历史与内置 DSH 均未接入此入口。
- 为每轮生成一次 `requestId`，调用 `send({requestId, target, message})` 持久入队，首次回执为 `queued`。执行器接受后，状态查询带回真实 `turn_id` 和可续接的 `cursor`。可单次调用 `status({requestId, proposalSchema})`，或调用 `observe({requestId, proposalSchema}, {signal, onStatus})` 持续观察。用户请求停止时调用 `stop(requestId)`，随后等待终态。Agent 将完成事件与同一轮的回复匹配。
- `observe` 收到会话变化通知后按原请求回读状态。正在观察同一会话的请求共用宿主等待，宿主按插件、视图及会话校验范围。通知超时或不可用时，SDK 定期回读。取消观察或关闭面板只结束本地等待。
- Codex 可以在当轮请求中提出结构化业务追问。`status` 返回本轮 `questions`，调用 `answerQuestion({requestId, turnId, interactionId, answers})` 提交文本或选项。宿主重新校验对象版本与当前轮次，每个原生请求只提交一次。默认面板会在恢复对话后显示仍有效的追问。提案会话限文本建议和业务澄清，命令审批及敏感输入仍由宿主拒绝。
- 如果 `HiMindConversation.observationError(error)` 识别为投递结果可能不明，保留会话 ID、请求 ID 和原目标，按原标识核对状态。观察上限到达时产生 `observation_timeout`，插件应提示用户核对原请求。插件可用相同 `conversationId` 调用 `restore({after})` 继续观察之前的请求。默认面板按插件视图、目录和 `persistenceKey` 在本地记录会话 ID。未知投递用 `reconcile(requestId)` 核对，停止或失败后的队列用 `resume()` 继续。
- 模型返回 `{schema, text}`，Agent 核验结构和长度。插件把响应与发起它的请求及已冻结目标关联，并自行呈现提案卡片、领域差异和审阅操作。模型输出不能指定能力、路径或写入。Agent 从不提供通用的“采纳”按钮，也不调用业务写接口。应用、版本冲突检测、拒绝和撤销均由插件的领域 API 及其审批策略负责。

## 首批适配

| 插件 | 上下文 | 结果与回跳 |
| --- | --- | --- |
| 创作台 | 单个创作稿的版本、创作目标、受众、平台和时长 | 插件自有侧边对话显示当前稿件及每条请求的来源版本。「审阅改动」打开现有草稿预览。用户确认后应用，过期版本会被拒绝。撤销恢复应用前的目标并创建恢复版本。 |
| 媒体资源库 | 当前关键词和至多五条本地资源库匹配结果的标题与类型。摘要哈希用作版本 | 「使用检索词」校验原关键词、提案和摘要版本，再回填到媒体库。用户可进一步编辑或搜索。 |

现有 AI 粗剪使用时间线版本、转写、视频片段和媒体引用。首批复用通过素材检索验证，粗剪与收藏偏好的联动暂未接入。UI 能力由各插件逐步建设，两个插件可共享相同的上下文、会话、发送回执、事件状态及停止协议，同时使用各自界面呈现项目、素材和提案。

旧版插件使用 `HiMindConversation.open`。SDK v3 以 `create` 提供会话控制。`capabilities.queue`、`capabilities.restore`、`capabilities.resultCursor` 描述共享队列和恢复能力。业务提案与宿主能力继续使用 v1 协议。对于旧宿主，调用方通过检查 `HiMindConversation?.create` 提示当前版本是否支持插件对话。

## 可选的默认面板

插件视图可按需导入 `/_himind/conversation-v1/panel.mjs`，路径以当前插件 ID 和视图 ID 为前缀。模块只在插件调用挂载函数时渲染界面。它复用 `HiMindConversation`，因此仍需声明 `conversation.proposals` 权限和实现只读上下文能力。

```js
const viewPath = location.pathname.split('/').slice(0, 3).join('/');
const {mountConversationPanel} = await import(viewPath + '/_himind/conversation-v1/panel.mjs');
const panel = mountConversationPanel(container, {
  title: '素材对话',
  getTarget: () => currentAsset
    ? {kind: 'asset', id: currentAsset.id, version: currentAsset.version, label: currentAsset.name}
    : null,
  reviewLabel: '审阅提案',
  onReview: ({schema, text, target, requestId}) => openAssetReview({schema, text, target, requestId}),
});
```

- 插件决定入口、容器、展开和关闭。可传 `onClose` 显示收起按钮，调用 `focusInput()` 在展开时聚焦。目标变化时调用 `refreshTarget()` 刷新标签和提案按钮。卸载调用 `dispose()` 释放 DOM 和观察，运行中的会话继续由 Agent 管理。
- `workspace` 可显式传入，默认使用插件视图的工作区。每轮在发送时读取 `getTarget()`。该函数返回 `{kind, id, version?, label?}` 或 `null`。展示用的 `label` 保留在组件本地。插件可传 `emptyTargetMessage` 和 `onMissingTarget`，指引用户选择上下文。
- 面板恢复最近 30 轮并显示预览、结果、提案、排队和核对状态。排队项可编辑或取消，当前轮可以停止。`edit({requestId, revision, message})` 仅更新队列中的用户输入和消息版本。
- 省略 `onReview` 时只展示回复及提案文本。提供回调时，用户点击才交付原轮的提案和版本。插件需在处理前重新校验领域格式和版本。回调失败可抛出面向用户的说明。
- `inputLabel`、`placeholder`、`sendLabel`、`proposalTitle` 与 `reviewLabel` 可按场景配置。容器可用 `--himind-chat-surface`、`--himind-chat-text`、`--himind-chat-muted`、`--himind-chat-accent`、`--himind-chat-border`、`--himind-chat-radius` 等变量继承插件主题。插件也可直接接入 SDK 自行渲染。
