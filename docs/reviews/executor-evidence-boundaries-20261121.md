# 执行器与对话 v0.3 证据边界审计

日期：2026-11-21。源码基线：`28538607975e71401ff3ea3d41c3f756009e1e1f`，含当前既有 dirty changes。本次只读核对源码和已保存原件，不调用模型、不运行构建、不修改生产配置。以下运行证据主要采自 2026-11-20，不代表本轮重新现场验收，也不自动证明与当前累计源码内容一致。

## 结论与证据规则

- Codex 已有生产宿主真实文件读写证据，不能继续只记为文本会话通过。
- Claude Code 已有原生 CLI 受管适配和生产同会话双轮回复；Claude Desktop 没有在本次审计中找到直接适配证据。
- 官方 Harness 已有生产双轮回复；早期“没有生产 ACP 会话 / not_verified”的快照不能覆盖后来的实际执行结果。
- **生产 AiEntry 和指定 Diff 展开已有后续通过；Artifact 修复正项仅在隔离安装通过。** 生产 Artifact 的某条 `passed` 是预期故障复现成功，不是回链成功。
- `source`、`fixture`、`isolated_install`、`production` 分开记录。生产宿主在专用验收目录调用真实执行器，不等于用户 spinner 试点已通过。P0 纵向闭环仍须同一 occurrence 的运行、测试、checkpoint、diff、Artifact、通知和恢复事实。

## 当前实现边界

| 执行器 | 受管会话真实范围 | 定时 Mission / 未开放能力 |
| --- | --- | --- |
| 官方 DeepSeek Harness | `acp.deepseek-harness`；原生 session 绑定与续接、模型读取/切换、事件落账、当前拥有轮次取消。权限为 `read_only`。 | 安装报告明确 `workflow_supported=false`、`agent_run_supported=false`。取消原生权限请求；无命令、图片、通用审批/提问。不可把受管聊天成功记成定时改码支持。 |
| Codex | 默认 `text_suggestions`；新建时可明确选择 `workspace_tools` 或 Windows `workspace_tools_unelevated`，旧绑定保持文本模式；新建后权限不可扩大。原生多轮、事件、轮次中断与续接已实现。 | 受管聊天关闭 MCP、插件、hooks、多 agent、原生审批/提问和原生 Artifact 控制；工具模式限制当前工作区并关闭命令网络。定时 Mission 另走候选执行合同，不等同于聊天权限。已启动命令可能在本轮停止后继续。 |
| Claude Code | `personal.claude` 使用原生 `stream-json` CLI；UUID/native session 续接、事件、当前轮次停止。Windows 通过私有单轮 MCP 读取/替换用户所选文件：最多 8 个、每文件 16 KiB、授权 15 分钟且绑定会话一次消费。 | 无命令、图片和通用原生审批/提问。模型及登录沿用用户 CLI 路由，不能仅凭 Claude Code 名称断言官方 Claude 后端。`personal.claude` 聊天适配与配置化 `acp.claude` Mission 路由分别验收。 |

源码定位（行号为本次审计位置）：

- Harness 官方安装报告与只读合同：[报告:17](../../src/runtime/acp/deepseek_harness.rs)、[overlay:140](../../src/runtime/acp/deepseek_harness.rs)；受管运行 [reconcile:203、close_unknown:343、session/resume:368](../../src/session_service/runtime/deepseek_harness.rs)。失联对账返回 `complete_at_snapshot=false`，将未知宿主活动记为 `unknown`，不证明完整原生事件补读。
- 旧内置 DSH [probe:712](../../src/runtime/deepseek_harness.rs) 已退役；[subscription 生产 transport 拒绝回归:549](../../src/session_service/runtime/subscription.rs) 不再重连。历史订阅/检查点夹具不能移记为官方 ACP 的现有能力。
- Codex [权限合同:13–53](../../src/session_service/runtime/codex_access.rs)、[能力快照:350](../../src/session_service/runtime/codex.rs)、[未支持原生交互请求关闭失败:172](../../src/session_service/runtime/codex_rpc.rs)。[图片授权:49、93](../../src/session_service/runtime/codex_images.rs) 绑定会话且一次消费。
- Claude [原生启动:38](../../src/session_service/runtime/claude_wire.rs)、[文件授权:12、65](../../src/session_service/runtime/claude_files.rs)、[所选文件私有 MCP:12](../../src/session_service/runtime/claude_mcp.rs)、[失联未知状态与停止守卫:139–166、305](../../src/session_service/runtime/claude.rs)。
- Mission 默认支持 `personal.codex`，`acp.claude` 为可选配置：[团队方法:104–105](../../src/mission/entry.rs)；[路由:133–219](../../src/workflow/runtime.rs)。定时 Codex [候选限制:21、322](../../src/runtime/codex_candidate.rs) 禁用 apps/plugins/多 agent/Skill 自动发现等，使用受限 shell；Windows 显式 unelevated。它不提供读取路径 allowlist，命令网络限制不等于模型服务断网。
- 共享请求 [requests:1、75、279](../../src/session_service/requests.rs) 持久化意图与回执，不确定发送先对账而非盲重发；仍需真实 occurrence 验收。

## 已保存的真实执行器证据

| 证据 | 已证明 | 不应推导 |
| --- | --- | --- |
| [Codex r064 verified-result.json](<E:/HiMindAgentBuilds/shared-v1/evidence/r064-codex-production-read-write/verified-result.json>)（行 3–18、75） | `production / 0.3.93 / 2853860 / PID 41948`，`workspace_tools_unelevated`；专用验收目录读取 `input.txt` 并生成摘要相同的 `output.txt`，输入未改；两组工具事件和 `turn.completed`。早期 `result.json` 只是未完成采样，以随后 verified 结果为准。 | spinner 试点、普通 workspace_tools 后端或所有停止/恢复情形已通过。 |
| [Claude r057 receipt](<E:/HiMindAgentBuilds/shared-v1/evidence/r057-claude-current-production/receipt.json>)、[首轮结果](<E:/HiMindAgentBuilds/shared-v1/evidence/r057-claude-current-production/result.json>)、[双轮结果](<E:/HiMindAgentBuilds/shared-v1/evidence/r057-claude-current-production/context-result.json>)（行 3–8） | 生产 `personal.claude` 绑定原生 session；同会话双轮精确回复、完成数为 2，`no_tool_events=true`。 | 官方 Claude 模型后端、Claude Desktop、生产文件写入、Mission Claude 执行已通过。 |
| [Harness r057 custom 结果](<E:/HiMindAgentBuilds/shared-v1/evidence/r057-harness-current-production/custom-result.json>)、[模型目录](<E:/HiMindAgentBuilds/shared-v1/evidence/r057-harness-current-production/model-metadata.json>)、[官方账户接续结果](<E:/HiMindAgentBuilds/shared-v1/evidence/r057-harness-current-production/official-account-context-result.json>)（行 2–10） | 生产既有 `himind-agent` 路由首轮成功；同会话切到 `deepseek-account/deepseek-flash` 后成功，完成数为 2。 | 生产工具、取消、恢复及所有来源认证均已通过。 |
| [Harness 官方账户生命周期](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/harness-source-transaction-20261120/account-lifecycle-3b263c521d/result.json>)、[宿主重启续接](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r051-retirement-continuity/harness-after-host-restart.json>) | 隔离官方客户端有双轮、工具更新、原生取消、重新启动后同会话续接；文件未变。重启记录明确 `production_e2e=false`。 | 当前生产已覆盖上述完整生命周期。 |

DSH 退役仍有维护尾项：[r064 只读预检](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r064-dsh-retirement-preflight/REPORT.md>) 记录旧 Node/MCP 服务仍驻留，且至少一条 MCP 路由返回旧版本。产品入口退役、官方 ACP 保留、旧进程清退应分别验收；没有安全退出证据前不宣称清退完成，不删除旧 homes、历史和回退资料。

## 对话 v0.3 分层状态

| 层级 | 可确认状态与限制 |
| --- | --- |
| source / 认可规范 | [规范](../conversation-ui-spec.md) 与[认可参考](../ui-reviews/conversation-v03/README.md)已入库；设置、宽输入器、图片粘贴、主题和结果组件源码存在。规范第 55–60 行要求实际安装版验收，源码存在不能关闭生产门。 |
| fixture | [browser-edge-r4 geometry](<E:/HiMindAgentBuilds/shared-v1/evidence/conversation-v03-browser-edge-r4/geometry.json>) 第 2、7 行明确为 `isolated frontend fixture`，composition 为浏览器合成事件；有 Clipboard、草稿隔离、单轮授权和多宽度几何，不等同 Windows 原生 IME 或真实执行器权限。 |
| isolated_install | [installed-r5 报告](<E:/HiMindAgentBuilds/shared-v1/evidence/conversation-v03-installed-r5/installed-review-r4.md>) 第 3–5、61–66 行：真实 Tauri WebView2，`conversation-v03-installed / 0.3.93 / 2853860`，EXE SHA `7554e0f2e136f142743abb5191075227975e3f6221586a79f8d6813d886edb4d`。记录空态、设置、粘贴、生成/停止、reload，以及 320/360/420/768/1024/1440。图片和后续文字请求在接受后停止，未证明完整图片推理；未操作生产 18181。 |
| 最终候选 | 已有候选/隔离制品和验收工具；本报告未将其成功收据与当前累计 dirty 源码完整内容身份重新核对，因此不作“当前最终候选通过”结论。版本号和短 commit 相同不足以代替 manifest、源码清单及 EXE 摘要。 |
| production | 指定旧生产版 AiEntry 和 Diff 展开已有后续通过，但完整 v0.3 视觉/交互矩阵仍无生产关闭证据；Artifact 修复成功仍仅 isolated。 |

生产 UI 原件的正确解释：

1. [r061 AiEntry](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r061-production-review-runner/live-codex-project/AiEntry.result.json>) 第 7、12–13 行：从真实导航进入登记项目选择和共享面板，`production_e2e=true / passed`，2026-11-20 13:57 +08:00。此前定位器失败原件保留，后续通过可关闭这一指定入口故障。
2. [r061 DiffReview](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r061-production-review-runner/live-diff-review/DiffReview.result.json>) 第 7、12–15 行：指定既有 patch 展开，看到差异和结果位置动作，`production_e2e=true / passed`，13:58 +08:00。不能推导新 P0 occurrence 已产出 diff。
3. [Artifact 生产基线](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r065-conversation-p0/production-artifact-runner/baseline-0393-confirmed/ArtifactBacklink.result.json>) 第 8–11 行：`artifact-backlink-0393-reproduced` 记录因历史 workflow 包摘要变化无法打开。这里的 `passed` **仅表示预期故障复现**。
4. [Artifact 修复正项](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r065-conversation-p0/production-artifact-runner/isolated-installed-positive-r2/ArtifactBacklink.result.json>) 第 6、17、22 行：实际打开隔离目录，`production_e2e=false / scope=isolated`；旧日志中的 “Production verified” 不能改变证据层级。[负项](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r065-conversation-p0/production-artifact-runner/isolated-installed-negative/ArtifactBacklink.result.json>)证明篡改摘要被拒绝，也属于隔离安装。[说明与包/产物摘要](<C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r065-conversation-p0/production-artifact-runner/README.md>)保留原始限制。

## 主控接续建议

先修正验收矩阵中的过时结论，再继续 P0 真实纵向链路。复用上述原件时明确采样时间、运行身份、源码身份及用例范围；P0-3 至 P0-6 仍待 spinner 同一 occurrence 的生产事实。UI 维持 P2 v0.3 收尾，不以本报告或历史局部通过宣称完整 ChatGPT/Codex 对齐。
