# P0 真实试点的候选准入审查（2026-11-21）

本卡 `P0-R23-CANDIDATE-PLAN` 仅审查累计输入、原始证据和构建准入；没有启动 Cargo、npm、构建、安装或生产修改。主控负责后续执行。研发重心是自主协作任务可靠性，不新增产品页面，也不扩展对话 UI 范围。

## 基线与结论

- 任务基线为 `28538607975e71401ff3ea3d41c3f756009e1e1f`；当前源码含大量既有已跟踪和新增改动，未清理、暂存或回退。
- 已读取 [AGENTS.md](../../AGENTS.md)、[验证策略](../validation-policy.md)、[构建操作说明](../fast-build.md)，并核对 [验证选择器](../../scripts/verification-plan.ps1) 和 [构建流水线](../../scripts/build-pipeline.ps1)。
- 当前累计差异涉及 Rust、共享合同、存储、进程、调度、租约、根依赖与构建脚本，超出 `local` 仅前端/适配器/说明文件的准入范围。定向开发结果不可部署。
- 建议源码及本轮文档收敛后集中运行一次 `candidate + build`，消费其同一 verified manifest；不先重复一轮开发全测，不拆成 candidate 验证后又重跑构建。运行中冻结仓库写入，追加运行证据只放受管构建根。

```powershell
pwsh -File scripts/build.ps1 -Mode candidate `
  -BaseRef 28538607975e71401ff3ea3d41c3f756009e1e1f `
  -BuildRoot E:/HiMindAgentBuilds/shared-v1
```

该命令仍须通过机器、工具、信任公钥、Runtime 策略及共享锁检查；不得添加 Skip 参数或修改收据。当前采用 `external-clients` Runtime 策略，不能把“不打包 Runtime”解释为可省略外部执行器的实际发现与版本检查。

## 已有证据的准确计数

原始本轮定向记录位于 `E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/runs/r2/`，结果为 `production_e2e=false`、`deployable=false`。本卡复核了原始日志中的用例名和 `targeted-inputs.json`；其中登记的 9 个输入 SHA-256 与审查时工作树全部匹配。

| 筛选器 | 通过执行次数 | 失败 | ignored | 说明 |
| --- | ---: | ---: | ---: | --- |
| `scheduled_completion` | 2 | 0 | 0 | 两项同样包含在 store 筛选器中 |
| `development_checkpoint::tests::` | 7 | 0 | 0 | 检查点与冻结输入回归 |
| `app::mission_host_checks::tests::` | 3 | 0 | 1 | ignored 是中断测试 worker helper |
| `app::mission_dispatch::tests::` | 32 | 0 | 0 | r1 的 Python 环境失败修正后定向复跑 |
| `mission::store::tests::` | 121 | 0 | 0 | 包含两项 scheduled_completion |
| `scheduler::` | 45 | 0 | 1 | ignored 是预授权 worker helper |
| 合计 | 210 | 0 | 2 | **208 个唯一通过用例名**，不是 210 个唯一用例 |

重复名为 `mission::store::tests::scheduled_completion_after_pending_instruction_uses_frozen_evidence` 和 `mission::store::tests::scheduled_completion_is_atomic_and_recovers_only_frozen_evidence`。`cargo check --locked --bins` 另有 exit 0，仅计编译检查，不计测试通过。Rust 使用 `--test-threads=1`。

两份已检查的历史流水线记录：

| 证据目录（均在构建根 `evidence/` 下） | 结果与身份 | 对本轮的限制 |
| --- | --- | --- |
| `20261120T085409470-5ed3f49f` | `candidate`、PASS、`full_tests=true`；source hash `3c35b206d0833a2905a9c142352e55be759ab8916213b0088ede320e77245d2c`；原始 ALL 日志 2,413 passed、0 failed、26 ignored（Agent 2,358，其他 bin 21+10+24） | 当前至少 21 个原清单内非文档文件已变化，另有新增输入；不可作为当前完整 Rust 覆盖 |
| `20261120T095511215-9440241d` | `local`、PASS、`full_tests=false`；source hash `81c10cacee1a36b15ccff75dfc525ab36cd76a447b173ebfe91e40a88eceeee6` | 当前至少 19 个原清单内非文档文件已变化，包含 P0 Rust；不可链式作为新 local 基线 |

这两项数量是对原清单中已登记文件的哈希复核，不声称包含清单外所有新增文件。`state/rust-tests-ALL.json` 当前指向上述完整候选的原始步骤收据；相同 HEAD、版本号或 state 指针不表示当前输入匹配。

## 自动覆盖、调用方与复用

已保存的本轮 `verify-explain.log` 将累计差异判定为全量 Rust、前端、VS Code 集成及五项构建脚本夹具。新 candidate 应承担这些覆盖；无需在它之前逐个重复以下广泛调用方测试：

- `mission`、`app::mission_commands`/dispatch/host、Workflow runner/runtime/store/preflight；
- `store::local_runs` 与 durable request/event/checkpoint、共享合同、审批、MCP/capability 公共入口；
- workspace resolver/lease、worktree identity、development checkpoint，以及 runtime process/owned tree/执行器与 helper bin。

candidate 自动包含前端构建（含 TypeScript）、`check:ui`、完整串行 Rust 测试、VS Code 测试、变更 Rust 格式检查及四个 release EXE 冻结。它按影响选择 `powershell-syntax`、`check-build-support.ps1`、`check-build-pipeline.ps1`、`check-build-cache.ps1`、`check-deploy-local.ps1`、`check-external-agent-package.ps1`。这些构建脚本门禁无需在 candidate 外手工重复同一输入。

允许流水线按内容/工具/选项/输出身份自动复用原始成功步骤。当前审查没有运行工具身份探测，也没有声明某一旧步骤必定可复用；具体 EXECUTED/REUSED 以新收据为准。原始日志、收据或输出损坏时必须重跑，不能手工补缓存。纯测试可跨提交按输入身份复用，带嵌入提交身份的 EXE 必须按精确构建身份验收。

## candidate 之外的补充门禁

`check:ui` 不包含以下浏览器脚本。浏览器夹具验证与真实安装版验收必须分开记录。

| 场景 | 执行入口（工作目录 `frontend/`） | 本轮选择 |
| --- | --- | --- |
| 定时协作入口、断线同 request 重试、human_confirm、登记范围、预授权表单、状态与深链 | `node scripts/check-scheduled-mission.browser.mjs` | P0 相关；核对当前脚本、fixture、生产组件输入后执行或引用匹配原证据，输出放受管 `SCHEDULE_EVIDENCE` |
| 协作任务创建/指派与深链 | `npm.cmd run check:mission-assignment-browser` | P0 调用方；当前输入未被后续原证据覆盖时补跑 |
| 结果重试、请求回执、人工复核后编辑草稿 | `node scripts/check-conversation-results-retry.browser.mjs` | 受影响时定向补；不能把 fixture 成功当作真实执行器重试成功 |
| 受管会话、内置入口退役、Harness 模型设置与 v0.3 | 相应 `check-managed-conversation`、`check-builtin-retirement`、`check-harness-model-settings`、`check-conversation-v03` 浏览器脚本 | P2/P1 已有证据仅在对应输入和运行身份匹配时复用，不为本轮无关改动扩大全套 UI 验收 |

最近 local 清单中的 `frontend/package.json`、managed browser、workspace conversation fixture、Settings.css、Panel.css/tsx 已与当前不同。因此必须比较后续 v0.3 原始证据的输入身份，不能仅引用该 local 收据声称 UI 当前覆盖。涉及本轮布局变化时另存真实 DOM 几何和截图；本卡不产生新的几何验收结论。

## 安装与首条真实试点的结束门槛

1. 新 candidate 为 PASS，合法 verified manifest 包含四个 EXE 及原始证据；构建输入冻结且无 source drift。先用同一 manifest 隔离安装，核对实际 EXE 哈希、路径/进程/端口、HTTP/MCP 构建身份、健康、Runtime 策略和外部执行器版本，再按已有安全窗口授权切生产。
2. 在登记的 Agent 工作区执行“构建扩展时动画反馈优化”，按已经确认的任务/预授权合同选择执行器与写入范围。不得由全局“完全放行”推导绕过任务级 `human_confirm` 或扩大写权限；不得触碰主工作树既有 dirty changes。
3. 同一次定时 occurrence 必须形成可追踪的真实链路：项目/工作区解析 → 独立 worktree/租约 → 原生执行器 → 持久事件/回执 → 测试 → 冻结检查点 → 真实 diff/产物 → 通知与结果回链。记录 schedule/occurrence/mission/run/session/request/checkpoint/artifact 的关联身份。
4. 验证不确定回执只对账、同请求不重复发送、停止旧轮次不影响新轮次、断线补读、暂停/恢复、失败后依据持久证据重试；不能以“状态变绿”或 fixture 推断未重复执行。恢复后保留实际执行器会话和写入次数证据。
5. 用户能在常用客户端查看或接手真实工作区、检查点、diff、测试和产物；分别标明原生 session 恢复、有限历史/文件引用交接、新建 session，不声称迁移隐藏上下文。
6. 已有后续生产 AiEntry/Diff 正证据可作为历史边界来源；Artifact 历史基线曾仅复现包哈希失败，隔离修复不替代新的生产成功回链。对本轮新产物必须重新验真。执行器及 UI 证据边界见 [独立审查](executor-evidence-boundaries-20261121.md)。

## 本卡交付与尚未覆盖

本卡只新建本文件，保留其余工作树内容。实际完成的是策略/源码阅读、JSON/原始日志审计、用例去重、9 项输入哈希核对及文档链接/空白检查。没有本卡 Cargo/npm/浏览器运行，没有安装或模型调用；新 candidate、浏览器补充选择、真实纵向试点、生产恢复和 Artifact 成功回链均由主控继续，不能在本报告中记为通过。
