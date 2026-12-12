# 扩展创作链交付与验收边界

AI 对话是创作入口；内置 `com.himind.extension-development-tools` 1.6.0 提供确定性的生成、校验、构建和打包。源码仓的 RepoCheck/ReleasePlan 与 Agent Candidate、审批和分发分别负责各自事实。帮助中心只展示显式包内用户场景说明并生成安全草稿。

本批沿现有主工作区实施，Agent 起始提交为 `0ad4256217e09972153012cb3a1f6207963cd2ca`，原创扩展仓起始提交为 `cbe62156af7437fadba1d734ee8b99287df27302`。未建 worktree、未改 ECC、未跑全量、未推送或公开发布。原有前端在途修改保留。

| 范围 | 本批已实现与验证 | 尚未证明 |
| --- | --- | --- |
| Plugin / Skill / Workflow | 所选仓规则、生成物命名/targets、真实仓库门禁、不可变候选与权限发布预览 | 真实模型自主完成整个任务 |
| 创作 Skill 1.3.1 | 仓库布局决策、同 SHA 生命周期、来源登记、签名 Catalog 发布指引、三类 Help v2；包与工作区投影一致；Codex CLI 模型实际读取正文和仓库策略 | Agent 安装审批、模型完成候选全链 |
| 发布 | GitHub 权限、签名必需、Workflow lock 资产、下载读回、Catalog 乐观并发与两阶段恢复 | 实际远端 Release/Catalog 及安装资格 |
| Help | Plugin v1 兼容；三类 v2 显式包内索引、载荷/内容摘要、开发来源标识；禁用、更新、损坏、卸载回归 | 批准后安装实例完整读回 |
| HiMind / 外部客户端 | Help 草稿精确核对扩展工作区与会话根；Codex CLI 0.150.1 模型实际发现/调用具体预检；任务专用原生 HiMind 界面读回三个源码工程 | HiMind 模型会话、模型完成候选链及外部客户端绑定导航 |
| Expert / Instruction / Asset Pack | 规范如实保留已有专用生命周期和非执行素材边界 | 未新增统一 MCP Candidate/公开发布或 Help adapter |

定向原件位于工作区 `.himind/long-tasks/20261211-extension-authoring-loop/`。这是本地可审阅证据目录，不随源码提交公开：

- `help-lifecycle-final2.log`：22 个 Help 测试通过，包含三类来源及 Skill/Workflow 实际存储安装、更新、损坏与卸载；Workflow 另验禁用。早期失败揭示缺步骤夹具及冻结摘要缺口，均保留原件。
- `help-types-*.log` 与 `help-callers-*.log`：脚手架 7、Skill manifest 8、MCP Help 1，以及 Skill store 8、Skill authoring 5、Workflow store 31 的受影响调用方检查。重复不累加。
- `help-types-golden-rerun.log`：5 个 Rust 真实生成物通过 Go RepoCheck/ReleasePlan，Skill/Workflow 打包及缺指南拒绝；`help-types-go-*.log` 和 `help-typed-shared-final.log` 保留 Go 模块原件及修复后的成功结果。
- `help-types-ui-browser/result.json`：17 个浏览器夹具场景通过；`help-types-ui-typescript.log` 为类型检查。它们不代表真实安装版 UI。
- `skill-1.3.1-*.log/json`：不可变 Skill 包、正式门禁、Agent 精确归档解析和 15 文件投影哈希。旧 1.2.0/1.3.0 原件不替换。
- `client-read-only-preflight.json` 与 `stdio-acceptance-*/result.json`：区分连接器预检和本轮源码的程序化 stdio 实测，不把它们称作模型驱动的 Codex/HiMind 会话。`latest-stdio-acceptance.json` 是最近程序客户端运行的索引，须与原始 transcript 对照。
- `codex-model-acceptance-summary.json`、`codex-model-1797033283528/events.jsonl`：Codex CLI 0.150.1 模型实际读取 Skill 和 repository-strategy，核对 Git 根，发现能力并调用具体 preflight；结果准确阻断于 `authoring_skill_missing`。此前通用 `system.capability.invoke` 被客户端审批策略拒绝的原件保留。这只证明对话预检，未证明模型开发/候选完成。
- `native-acceptance-binary.json`、`latest-native-onsite.json` 与相应日志：前端生产构建后生成的任务专用原生实例，18497/18498 两监听均归本实例 PID。原生 UI 已绑定验收源码并显示 3 工程。不是正式安装/发行收据；待审批包及持久等待请求见 `installation-approval-pending.json`。
- `release-test-*.log`：发布合同的定向检查及本地 fake GitHub server；不可变 Catalog 冲突只产生 GET，未发生 Release/Catalog 写入。

现场审批来自 Agent 自身的 `review_extension_source` / `review_extension_activation`，入口在 `src/app/system.rs`，通过 `ApprovalManager::request_explicit_capability_approval` 执行。来源审核与业务审批继续有效；不修改审批数据库、不伪造签名/安装事实。先交付上述源码、包、摘要和证据，再在正常审批入口完成需要的人类确认。未经另行授权，远端验收止于只读发布预览。

## 外部客户端的只读预检入口

`system.capability.invoke` 允许路由到不同风险的能力，因此它的 MCP `readOnlyHint` 必须为 false。某些客户端即使允许只读具体工具，也会阻止此通用入口。不要为得到通过而把包装器错误标成只读，或削弱客户端审批。

本轮 Codex CLI 0.150.1 在 never 审批策略下实测：Bootstrap search/describe/activate 可用，但通用 invoke 被客户端拒绝。复验在该次 MCP 进程环境中使用现有 `HIMIND_MCP_DEFAULT_ACTIVATE=extension.authoring.preflight`，使具体预检在初始化工具表中可见；模型随后实际调用只读的 `extension.authoring.preflight` 并收到正常业务阻断结果。配置只属于验收子进程，没有将新 MCP 注册写入生产客户端。使用此入口时仍核对工具 Schema、明确 workspace_root，并保留业务安装/激活审批。

## 发布源码绑定

候选存在不代表源码工程已登记或发布落点已选定。当前预览新增 `source_binding` 与结构化 `blockers`：未登记返回 `distribution_project_unregistered`，已登记目录不可用返回 `distribution_workspace_unavailable`；两者都不会将旧默认 Workbench 目标展示成明确选择。真正发布在共享入口先检查此绑定，再解析候选及凭据、访问目标。

完成正常源登记后，通过 `extension.distribution.target.get` 刷新并核对具体 kind/ID/目标。GitHub 仓库、分支、源码提交号和授权缺失均显示为计划阻断。此修复不代替远端权限、签名或人工发布授权，也不修改已安装客户端。

真实模型曾照旧预检警告推断所有分发都必须连接工作台；源码提示现已明确仅工作台提审需要该连接，GitHub-only 发布按自身仓库、权限和签名合同办理。这是提示文案修正，既有现场模型原件继续保留，不把它回写为新构建验收。
