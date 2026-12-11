# 扩展创作链交付与验收边界

AI 对话是创作入口；内置 `com.himind.extension-development-tools` 1.6.0 提供确定性的生成、校验、构建和打包。源码仓的 RepoCheck/ReleasePlan 与 Agent Candidate、审批和分发分别负责各自事实。帮助中心只展示显式包内用户场景说明并生成安全草稿。

本批沿现有主工作区实施，Agent 起始提交为 `0ad4256217e09972153012cb3a1f6207963cd2ca`，原创扩展仓起始提交为 `cbe62156af7437fadba1d734ee8b99287df27302`。未建 worktree、未改 ECC、未跑全量、未推送或公开发布。原有前端在途修改保留。

| 范围 | 本批已实现与验证 | 尚未证明 |
| --- | --- | --- |
| Plugin / Skill / Workflow | 所选仓规则、生成物命名/targets、真实仓库门禁、不可变候选与权限发布预览 | 真实模型自主完成整个任务 |
| 创作 Skill 1.3.1 | 仓库布局决策、同 SHA 生命周期、来源登记、签名 Catalog 发布指引、三类 Help v2；包与工作区投影一致 | 当前客户端热加载和安装审批 |
| 发布 | GitHub 权限、签名必需、Workflow lock 资产、下载读回、Catalog 乐观并发与两阶段恢复 | 实际远端 Release/Catalog 及安装资格 |
| Help | Plugin v1 兼容；三类 v2 显式包内索引、载荷/内容摘要、开发来源标识；禁用、更新、损坏、卸载回归 | 批准后安装实例完整读回 |
| HiMind / 外部客户端 | Help 草稿精确核对扩展工作区与会话根；外部 MCP 隐藏无法证明绑定的开发任务 Prompt | 真实模型会话、外部客户端绑定导航 |
| Expert / Instruction / Asset Pack | 规范如实保留已有专用生命周期和非执行素材边界 | 未新增统一 MCP Candidate/公开发布或 Help adapter |

定向原件位于工作区 `.himind/long-tasks/20261211-extension-authoring-loop/`。这是本地可审阅证据目录，不随源码提交公开：

- `help-lifecycle-final2.log`：22 个 Help 测试通过，包含三类来源及 Skill/Workflow 实际存储安装、更新、损坏与卸载；Workflow 另验禁用。早期失败揭示缺步骤夹具及冻结摘要缺口，均保留原件。
- `help-types-*.log` 与 `help-callers-*.log`：脚手架 7、Skill manifest 8、MCP Help 1，以及 Skill store 8、Skill authoring 5、Workflow store 31 的受影响调用方检查。重复不累加。
- `help-types-golden-rerun.log`：5 个 Rust 真实生成物通过 Go RepoCheck/ReleasePlan，Skill/Workflow 打包及缺指南拒绝；`help-types-go-*.log` 和 `help-typed-shared-final.log` 保留 Go 模块原件及修复后的成功结果。
- `help-types-ui-browser/result.json`：17 个浏览器夹具场景通过；`help-types-ui-typescript.log` 为类型检查。它们不代表真实安装版 UI。
- `skill-1.3.1-*.log/json`：不可变 Skill 包、正式门禁、Agent 精确归档解析和 15 文件投影哈希。旧 1.2.0/1.3.0 原件不替换。
- `client-read-only-preflight.json` 与 `stdio-acceptance-*/result.json`：区分连接器预检和本轮源码的程序化 stdio 实测，不把它们称作模型驱动的 Codex/HiMind 会话。`latest-stdio-acceptance.json` 是最近程序客户端运行的索引，须与原始 transcript 对照。
- `release-test-*.log`：发布合同的定向检查及本地 fake GitHub server；不可变 Catalog 冲突只产生 GET，未发生 Release/Catalog 写入。

现场审批来自 Agent 自身的 `review_extension_source` / `review_extension_activation`，入口在 `src/app/system.rs`，通过 `ApprovalManager::request_explicit_capability_approval` 执行。来源审核与业务审批继续有效；不修改审批数据库、不伪造签名/安装事实。先交付上述源码、包、摘要和证据，再在正常审批入口完成需要的人类确认。未经另行授权，远端验收止于只读发布预览。
