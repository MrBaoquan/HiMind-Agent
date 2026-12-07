# 对话扩展验收

Agent 基线为本地 main 的 9dcb0d28f7664dfac7b24c60066c624d4b842f52。构建目录和桌面数据根为 G:/HiMindAgentBuilds/conversation-native-extensions，桌面 profile 为 conversation-native-extensions，API 端口 18482，WebView2 端口 9493。原生窗口经 UI Automation 核对，交互由该窗口的 WebView2 执行。健康回执中的提交号是构建时 HEAD。编译输入和验收程序身份见 [源码哈希](evidence/final-source-hashes.txt)、[实际桌面进程](evidence/desktop-restart.txt) 和 [健康回执](evidence/desktop-health.json)。

## 实际桌面和执行器

| 项目 | 结果与证据 |
| --- | --- |
| Claude Code 项目会话 | 2.1.251，实例 personal.claude。会话 managed:27e4ee2a-b335-4298-a12e-18a9f2ce911c 使用操作需审批模式，收到 Skill Store 的 com.himind.skill.work-log v0.9.2，回执来源 native_replay。模型只生成草稿。桌面提交经 Gateway 审批后保存，打开回执读取持久化日志 wl-68cb402b2bf5。[会话事件](evidence/desktop/claude-durable-readback.json) · [日志回执](evidence/desktop/log-readback-claude-code.json) · [桌面截图](evidence/desktop/log-opened-claude-code.png) |
| Codex 真实目录 | app-server 0.171.0-alpha.13.2。项目投影与 Skill Store 同一包、同一版本锁和内容确认后合并。另一条同名个人技能保留。选中引用返回 native_package 0.9.2。[目录及引用](evidence/desktop/codex-native-catalog.json) · [桌面截图](evidence/desktop/codex-native-picked.png) |
| Codex 模型前置 | 安装处的 CLI 0.150.1 和桌面绑定的 0.171.0-alpha.13.2 均报告未登录。真实桌面建立了 Codex 会话，发送失败并可编辑原消息，账本没有原生 turn 或接收回执。Codex 无第二份真实日志。[登录检查](evidence/codex-native-preflight.txt) · [执行器和空账本](evidence/desktop/codex-failed-request.json) · [桌面发送](evidence/desktop/codex-unauthenticated-desktop.json) |
| 个人无项目文字技能 | 独立个人所有者测试夹具调用真实 Claude Code 模型，workspace_ref 和 project_id 均为 null。返回 HIMIND_TEXT_SKILL_READY，接收证据为 native_replay，工具事件为 0。个人入口沿用既有 ChatOnly 所有者权限。现场未绑定真实微信通道，未跑微信配对或个人通道桌面回接。[命令和原生回执](evidence/rust-personal-native.txt) |
| 同名、版本、切换 | 真实 Codex 目录保留同名不同来源。草稿跨刷新保留 v0.9.2，测试工作区的锁改为未安装版本后拒绝投递，编辑恢复原文和原引用。新对话草稿从 Claude 切换 Codex 保留同一指导，Codex 原生引用切至 Claude 提示重选。[同名选项](evidence/desktop/codex-native-picker-options.json) · [版本变化](evidence/desktop/skill-version-draft-restored.json) · [切换](evidence/desktop/skill-draft-executor-switch.json) |
| 依赖、权限、队列与重复提交 | 隔离 profile 禁用工作日志插件后，技能列出缺少能力与插件的原因，选择被拒。恢复插件后可选。未绑定会话的写入、错实例、错访问模式以及改参重用同一请求均被拒。真实 Claude 活动轮次中双击提交，账本只接收一次 v0.9.2 指导并完成回复。[依赖](evidence/desktop/skill-dependency-disabled.json) · [权限及幂等](evidence/desktop/scope-and-permission.json) · [真实队列](evidence/desktop/claude-queued-guidance.json) |
| Workflow 审阅、启动与产物回链 | 从对话打开仅针对隔离数据的日报流程，按现有表单审阅参数并预检，真实 Workflow Runner 成功执行 work-log.report.render。将输出 work-log-report 连回 Claude 回复并从事件反查来源运行和产物。[审阅](evidence/desktop/workflow-review.png) · [预检](evidence/desktop/workflow-preflight.png) · [原产物](evidence/desktop/workflow-report-output.json) · [回链事件](evidence/desktop/workflow-artifact-backlink.json) · [来源](evidence/desktop/workflow-artifact-source.json) |
| 模型侧通道 | 用真实 Agent MCP stdio 进程验证已激活的 work-log.entry.read，读回同一条持久化日志。未激活的写入调用被拒。此证据是 MCP 协议客户端的直接验证。Claude 项目轮次由用户审阅后通过桌面宿主写日志。[命令](evidence/mcp-stdio-work-log.txt) · [帧原件](evidence/mcp-stdio-work-log.json) |

日报导出复用扩展源提交 dd0685727a6ffb8a1138b18f46062decd2331e28 的 daily-work-log v0.10.7 中 WL-REPORT、work-log.report.render 和原产物 Schema。为隔离测试移除了上游素材和 AI 摘要依赖。原完整包预检查缺少已选主对话 AI 服务，独立的素材采集派生流程在插件调用 workspace.session.sources 时返回 HTTP 409。[原包预检](evidence/desktop/workflow-daily-original-preflight.json) · [采集失败原件](evidence/desktop-workflow-run.txt) · [日报测试包](evidence/workflow-report-package.txt)

## 定向回归与范围

- Rust 的受影响范围包含会话技能、Codex 原生引用和事件、Claude、个人聊天、工作日志工具的授权、Capability Gateway 以及 Workflow 产物。补跑了已有请求恢复、执行器切换、队列、首轮接收和 MCP 测试。运行单线程。Windows 的 Gateway 大目录测试使用 RUST_MIN_STACK=16777216，初次默认栈溢出的命令有原件。[影响计划](evidence/verify-impact-final.txt) · [Rust](evidence/rust-targeted-final.txt) · [队列与切换](evidence/rust-queue-switch.txt) · [请求恢复](evidence/rust-recovery.txt) · [附加适配器](evidence/rust-additional-adapters.txt)
- 前端类型检查及构建完成。浏览器定向夹具在 1440 px 和 360 px 下各通过 5 项，已有模型断言和 Workflow 提交的 4 项浏览器断言通过。旧 Harness 浏览器断言于基线与任务分支同时超时。旧 v0.3 浏览器检查在任务分支导航处、基线截图处分别中断。[构建](evidence/frontend-build-scope-final.txt) · [定向夹具](evidence/browser-native-extensions-scope-final.txt) · [当前](evidence/browser-managed.txt) · [基线](evidence/base-browser-managed.txt) · [v0.3 当前](evidence/browser-v03.txt) · [v0.3 基线](evidence/base-browser-v03.txt)
- Codex App Server 结构化 skill 项、两轮恢复和旧轮次隔离由 Rust 协议夹具验证。凭据就绪后的真实 Codex 模型收件、第二份工作日志、微信桌面回接、原工作日志完整 Workflow 及生产安装留待现场条件齐备。生产安装、main 合入及推送另行安排。
