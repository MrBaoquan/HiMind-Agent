# 扩展创作链交付与验收边界

## 本机审批与真实 Codex 验收（2026-12-12）

- **标准模式。** Codex CLI 0.150.1 的真实模型通过私有 Agent 0.3.95 读取创作 Skill 1.4.0，创建并修正问候整理 Skill。RepoCheck 和 ReleasePlan 成功后，两个 Candidate 测试入口及确认记录使用同一 SHA-256 `c086a45efe9339fa93e3595bb5dc988f3e6d0f336846cb5712024606058f725e`，只读发布预览也带回该摘要和预览修订。新增七条可信工作区自动批准，待审和拒绝均为零。工具调用已结束，Codex 在最后总结时流连接中断，因此原件以 MCP 返回和审计事实为准。
- **完全放行。** 同一私有实例通过本机 CLI 开启完全放行并读回有效，经 MCP 激活同一 SHA。激活收据包含 Codex 与 HiMind AI 投影，新 Codex 模型会话读取已投影的 Skill，返回 `["苹果","0","苹果"]`、数量 3 和问候语。成功复验新增一条 `full_access_profile_auto_approved`，人工批准和待审均为零。复验结束后私有实例已恢复标准。已有待审自动继续和后台调度另有跨进程及定向回归。
- **范围授权和业务签批。** 标准模式的持久范围合同绑定可信工作区、候选激活或发布预览的精确参数。撤销会阻止后续执行。业务签批替身验证准备、提交与查询幂等，签批前保持等待，错人和过时版本拒绝，正确签批后只续跑一次。真实组织系统、本人签批入口及权限需在现场验收。
- **制品与现场条件。** 创作 Skill 1.4.1 的源清单与项目 Codex 投影共 16 个文件一致。Go 正式打包生成的本地制品 SHA-256 为 `cd5773854fdbaFC33b381303124e20dcbb67dee3c8459b113b46eba7440b0279`。模型链使用 1.4.0，1.4.1 补写可信工作区入口说明并经归档校验。私有桌面实例的模型服务页显示本机模型数量为零，工作台服务不可用，未发起原生 HiMind 模型请求。测试候选声明 Workbench 目标，远端验收止于只读预览。
- **Help 安装、更新和卸载。** 私有 Agent 依次安装 1.4.0、1.4.1，MCP 搜索及详情每次只返回当前版本的两条条目。使用任务专用桌面构建经能力库确认卸载 1.4.1 后，技能计数从 1 降到 0，包目录移除，帮助中心搜索「扩展创作」显示没有匹配结果。卸载用的较早桌面构建缺少 1.4.1 所需的部分能力，只证明桌面卸载与索引刷新。原件索引见 `evidence/desktop-help-uninstall-and-native-route.json`。
- **撤销后重新开启。** 临时调用、工作流步骤及由完全放行处理的范围审核会记录本次授权标识。撤销、过期或开启新的完全放行后，旧自动批准保留为审计记录，尚未执行的步骤按当前策略重新判断。长期定时合同仍在每次调度重新核对合同及当前姿态。审批定向 87 项、原生执行器处置和调度定向 11 项通过。原件分别见 `evidence/20261212T181540-approval__.log` 和 `evidence/revocation-affected-callers.log`。

模型和激活原件在受管构建根 `authoring-acceptance/real-model-20261212/.acceptance/` 下，分别为 `codex-standard-run/events.jsonl`、`greeting-guide-evidence/` 和 `codex-full-access-1797067027385/`。定向审批与调度、Skill 归档及业务签批替身原件位于下文的本地长任务目录 `evidence/`。生产安装验收引用 `b7fa089` 的历史收据，后续源码的模型验收使用私有验证二进制。

AI 对话是创作入口；内置 `com.himind.extension-development-tools` 1.6.0 提供确定性的生成、校验、构建和打包。源码仓的 RepoCheck/ReleasePlan 与 Agent Candidate、审批和分发分别负责各自事实。帮助中心只展示显式包内用户场景说明并生成安全草稿。

本批沿现有主工作区实施，Agent 起始提交为 `0ad4256217e09972153012cb3a1f6207963cd2ca`，原创扩展仓起始提交为 `cbe62156af7437fadba1d734ee8b99287df27302`。未建 worktree、未改 ECC、未跑全量、未推送或公开发布。原有前端在途修改保留。

2026-12-12 补充：用户明确要求所有本机审核遵从完全放行。修复 `b7fa089` 已经工作区部署脚本安装到本机 0.3.95，生产与原生验收实例均读回永久有效、无待审。106 项定向检查通过、1 项既有辅助用例保持忽略；本机部署另通过 31 项检查。真实 Skill 安装先进入等待，再由另一进程通过正常 profile setter 开启完全放行，安装自动继续；Plugin 安装、禁用、启用及 `loop.demo.run` 实际调用成功，安装后的 Help 条目经 MCP prompts 读取成功。审批原件均标注 `full_access_profile_auto_approved`，未伪造人工批准。它们是实际 CLI/MCP 及实例验收，仍不代替模型自主完成整个候选链。

| 范围 | 本批已实现与验证 | 尚未证明 |
| --- | --- | --- |
| Plugin / Skill / Workflow | 所选仓规则、生成物命名/targets、真实仓库门禁、不可变候选与权限发布预览 | Plugin 和 Workflow 的真实模型候选链 |
| 创作 Skill 1.4.1 | 仓库布局决策、同 SHA 生命周期、来源登记、签名 Catalog 发布指引、三类 Help v2、源包与工作区投影校验；真实 Codex 模型用 1.4.0 完成 Skill 候选链 | 用 1.4.1 重跑真实模型链 |
| 发布 | GitHub 权限、签名必需、Workflow lock 资产、下载读回、Catalog 乐观并发与两阶段恢复 | 实际远端 Release/Catalog 及安装资格 |
| Help | Plugin v1 兼容；三类 v2 显式包内索引、载荷/内容摘要、开发来源标识；禁用、更新、损坏、卸载回归；实际安装的 Plugin 条目经 MCP 读取；Skill 实测更新和桌面卸载 | Plugin 和 Workflow 的实际桌面更新与卸载 |
| HiMind / 外部客户端 | Help 草稿核对扩展工作区与会话根；真实 Codex 模型完成标准模式 Skill 候选链并使用完全放行激活后的同 SHA；私有 HiMind 界面读回三个源码工程 | 原生 HiMind 模型创作和外部客户端绑定导航 |
| Expert / Instruction / Asset Pack | 规范如实保留已有专用生命周期和非执行素材边界 | 未新增统一 MCP Candidate/公开发布或 Help adapter |

定向原件位于工作区 `.himind/long-tasks/20261211-extension-authoring-loop/`。这是本地可审阅证据目录，不随源码提交公开：

- `help-lifecycle-final2.log`：22 个 Help 测试通过，包含三类来源及 Skill/Workflow 实际存储安装、更新、损坏与卸载；Workflow 另验禁用。早期失败揭示缺步骤夹具及冻结摘要缺口，均保留原件。
- `help-types-*.log` 与 `help-callers-*.log`：脚手架 7、Skill manifest 8、MCP Help 1，以及 Skill store 8、Skill authoring 5、Workflow store 31 的受影响调用方检查。重复不累加。
- `help-types-golden-rerun.log`：5 个 Rust 真实生成物通过 Go RepoCheck/ReleasePlan，Skill/Workflow 打包及缺指南拒绝；`help-types-go-*.log` 和 `help-typed-shared-final.log` 保留 Go 模块原件及修复后的成功结果。
- `help-types-ui-browser/result.json`：17 个浏览器夹具场景通过；`help-types-ui-typescript.log` 为类型检查。它们不代表真实安装版 UI。
- `skill-1.3.1-*.log/json`：不可变 Skill 包、正式门禁、Agent 精确归档解析和 15 文件投影哈希。旧 1.2.0/1.3.0 原件不替换。
- `client-read-only-preflight.json` 与 `stdio-acceptance-*/result.json`：区分连接器预检和本轮源码的程序化 stdio 实测，不把它们称作模型驱动的 Codex/HiMind 会话。`latest-stdio-acceptance.json` 是最近程序客户端运行的索引，须与原始 transcript 对照。
- `codex-model-acceptance-summary.json`、`codex-model-1797033283528/events.jsonl`：Codex CLI 0.150.1 模型实际读取 Skill 和 repository-strategy，核对 Git 根，发现能力并调用具体 preflight；结果准确阻断于 `authoring_skill_missing`。此前通用 `system.capability.invoke` 被客户端审批策略拒绝的原件保留。这只证明对话预检，未证明模型开发/候选完成。
- `native-acceptance-binary.json`、`latest-native-onsite.json` 与相应日志保留旧任务实例；`latest-native-onsite-full-access.json`、`native-full-access-health.json`、`native-full-access-profile.json` 为更新后的 b7fa089 实例与永久放行读回。原有三个源码工程和已安装 Skill 保留。
- `full-access-complete-*.log`、`full-access-verified-native_abandon_approval_tests.log`、`full-access-callers-*.log` 为审批及直接调用方定向原件，零匹配和旧合同失败日志不算通过。`latest-full-access-runtime.json` 指向真实自动安装/启用/调用/MCP Help 的 `result.json`、逐命令输出和实际审批记录。安装收据为受管构建根 `dev-install/20261212T004810-a836ed13b3e3/result.json`，属于工作区开发部署，非完整候选或发行收据。
- `release-test-*.log`：发布合同的定向检查及本地 fake GitHub server；不可变 Catalog 冲突只产生 GET，未发生 Release/Catalog 写入。

现场审批来自 Agent 自身的 `review_extension_source` / `review_extension_activation`，入口在 `src/app/system.rs`，通过 `ApprovalManager::request_explicit_capability_approval` 执行。有效完全放行覆盖来源安装、启用及已有待审请求；其他档位保留正常人工或拒绝策略。授权通过正式 setter 设置，不直接修改审批事实，不伪造签名或安装。文件校验、实际凭据、工作台权限仍须满足。未经另行授权，远端验收止于只读发布预览。

## 外部客户端的只读预检入口

`system.capability.invoke` 允许路由到不同风险的能力，因此它的 MCP `readOnlyHint` 必须为 false。某些客户端即使允许只读具体工具，也会阻止此通用入口。不要为得到通过而把包装器错误标成只读，或削弱客户端审批。

本轮 Codex CLI 0.150.1 在 never 审批策略下实测：Bootstrap search/describe/activate 可用，但通用 invoke 被客户端拒绝。复验在该次 MCP 进程环境中使用现有 `HIMIND_MCP_DEFAULT_ACTIVATE=extension.authoring.preflight`，使具体预检在初始化工具表中可见；模型随后实际调用只读的 `extension.authoring.preflight` 并收到正常业务阻断结果。配置只属于验收子进程，没有将新 MCP 注册写入生产客户端。使用此入口时仍核对工具 Schema、明确 workspace_root，业务安装/激活按有效本机审批策略执行。

## 发布源码绑定

候选存在不代表源码工程已登记或发布落点已选定。当前预览新增 `source_binding` 与结构化 `blockers`：未登记返回 `distribution_project_unregistered`，已登记目录不可用返回 `distribution_workspace_unavailable`；两者都不会将旧默认 Workbench 目标展示成明确选择。真正发布在共享入口先检查此绑定，再解析候选及凭据、访问目标。

完成正常源登记后，通过 `extension.distribution.target.get` 刷新并核对具体 kind/ID/目标。GitHub 仓库、分支、源码提交号和授权缺失均显示为计划阻断。此修复不代替远端权限、签名或人工发布授权，也不修改已安装客户端。

真实模型曾照旧预检警告推断所有分发都必须连接工作台；源码提示现已明确仅工作台提审需要该连接，GitHub-only 发布按自身仓库、权限和签名合同办理。这是提示文案修正，既有现场模型原件继续保留，不把它回写为新构建验收。
