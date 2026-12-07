# 官方交互参考与实现映射

2026-12-04 查阅，保留抓取原件和 SHA-256。以下四项为官方文档观察，交互实机证据来自本地原型与产品夹具。

| 上游 | 本地采用 | HiMind 语义与验证 |
|---|---|---|
| LangSmith Studio 官方仓库 `0502659d311541583bda96826703641e2d669bbf`（文档仓 MIT），`src/langsmith/studio.mdx` 与 `use-studio.mdx`。Chat mode 用于对话和行为，Graph mode 用于结构和执行状态调试。 | `MissionTeamPanel` 以协调对话进入，四视图共享 Mission。 | 沿用 Mission 协调服务和批准计划。检查后台完成时不主动切换当前阅读视图。 |
| Langfuse Agent Graphs 官方仓库 `f37f303a888be1a75eb4f704c421f52b0b22383d`（文档仓 MIT），`content/docs/observability/features/agent-graphs.mdx`。Aggregated 合并同名步骤，Expanded 展开真实调用。 | `MissionTaskGraph` 聚合原始交付与返工，同一任务的实际运行展开在时间线。 | 按 `repair_of` 和宿主身份关联；同名任务独立。验证返工、无步骤事件和不完整历史。 |
| GitHub Actions 官方文档 `707d9c9489fffe7a9bc294cc372767a62030bfed`（文档 CC BY 4.0），`content/actions/how-tos/monitor-workflows/use-the-visualization-graph.md`。线表示依赖，图标表示状态，点击 job 进入日志。官方 run logs 说明失败步骤展开与逐步耗时。 | 图节点进入任务详情，从已归属时间记录进入既有运行详情。 | 只画真实 `depends_on`，时间取宿主原始事件。验证并行汇合、缺失依赖和失败证据。 |
| Linear 官方 Issue properties 文档及 Issue relations 小节（抓取正文 SHA-256 `6D042F8C2A8C03820A04E4E403E2263BE0B3F9C13F1D0E04DEB42993E73AF1C7`）。属性包括状态、指派、优先级与 blocking/blocked/related 关系。官方页面未给公开提交或再发布许可。 | 节点详情展示状态、负责人、真正的等待关系和就近导航。 | 只读图形。依赖变更使用原有协调提案；验证过期提案、窄窗关闭和回焦。 |

- [LangSmith Studio](https://docs.langchain.com/langsmith/studio)
- [Langfuse Agent Graphs](https://langfuse.com/docs/observability/features/agent-graphs)
- [GitHub Actions visualization graph](https://docs.github.com/en/actions/how-tos/monitor-workflows/use-the-visualization-graph)
- [GitHub Actions run logs](https://docs.github.com/en/actions/how-tos/monitor-workflows/use-workflow-run-logs)
- [Linear Issue properties](https://linear.app/docs/issue-property#issue-relations)

## 图形依赖

npm 可复查的版本与解包尺寸为 React Flow `@xyflow/react@12.10.2`（MIT，1,190,274 B，React/ReactDOM >=17），ELK `elkjs@0.11.0`（EPL-2.0，8,137,099 B），Dagre `@dagrejs/dagre@2.0.4`（MIT，829,564 B，提供 types）。这些是 npm 包解包尺寸，打包后增量在定向构建量测。

[React Flow 手册](https://reactflow.dev/learn) 和 [ELK 示例](https://reactflow.dev/examples/layout/elkjs) 的布局能力适用于拖动与编辑画布。本次采用 Dagre 的有向图布局以及原生 HTML 按钮与滚动容器。固定版本与传递依赖在 npm lock 中，许可证随依赖分发。节点选择、缩放与浏览位置由 Mission 视图持有。图形不参与调度，计划校验仍归宿主。

## 评审入口

打开 [交互原型](prototype.html)，切换并行、前置失败、独立验收、回执待核对、授权待决或空事件。原型使用本地夹具。顶部可记录并复制评审意见。
