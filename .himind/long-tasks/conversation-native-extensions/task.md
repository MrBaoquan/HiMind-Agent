# HiMind 对话原生支持扩展体系

## 目标与验收

- A1 当前会话的使用能力与 $ 入口，按执行器实例、工作区、访问模式发现技能。保留 Codex 原生引用，支持 Claude Code 或 OpenCode 的可移植指导和个人无项目文字技能。
- A2 复用 Skill Store、启用、锁版、依赖与授权。逐轮固定身份、版本、投递方式，覆盖同名、切换、失效、权限、队列、恢复和重试。
- A3 插件经 Capability Gateway，Workflow 走既有审阅、预检、审批、运行和产物。保留会话、工作项和 Mission 草稿。界面分辨指导、实际接收和工具执行。
- A4 用独立 profile 跑两个真实执行器整理并保存测试工作日志并回开，验证可复用 Workflow 的参数与结果。记录协议夹具、真实执行和产品安装的各自证据。
- A5 执行 Rust、前端、桌面定向回归，交付独立分支与本地提交，保存命令原件与接续记录。

## 基线与授权

- 执行所有者为本 Codex 会话，原生 Goal 已确认启动。
- Agent 基于本地 main 9dcb0d28f7664dfac7b24c60066c624d4b842f52。
- 工作树 G:/.codex/worktrees/conversation-native-extensions/himind-agent，分支 codex/conversation-native-extensions。
- 构建根 G:/HiMindAgentBuilds/conversation-native-extensions，测试用独立数据。
- 已授权定向验收与本地 Git 提交。生产安装、合入 main 和推送另行安排。
- 真实执行器前置不可取得时完成可独立交付项，记录缺失的现场步骤和具体原因。未指定 token 预算。
