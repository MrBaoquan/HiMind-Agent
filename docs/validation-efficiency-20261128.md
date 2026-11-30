# 长任务验证效率调整（2026-11-28）

累计基线：当前 main 的验证工具及既有候选收据 → 风险：验证顺序、Rust 测试缓存输入及其候选消费者 → 执行 PowerShell 语法与现有隔离脚本夹具，复用既有业务证据但不据此声明当前安装通过 → 结束条件：廉价失败先于昂贵检查被拒绝，独立夹具修改不使 Rust 测试失效，运行时/未知输入仍失效，原门禁保留。

本次只改验证工具，不生成或安装新的 Agent 业务候选，不改正在使用的生产实例。原长任务目录由 `codex-r565-installed-acceptance` 持有写租约，本会话保留其状态和历史记录；当前摘要改进的模板落实在 `himind-extensions/skills/long-task-driver`。

## 改动

- 将 PowerShell 语法及独立脚本夹具检查移到前端准备、Rust 测试之前；Explain 同步显示实际顺序，输出保持扁平数组。
- Rust 测试身份升级为 `himind.test-input.v3`：仅排除独立收据覆盖的五个验证驱动。实际执行 harness、嵌入的 `runtime-workspace-permissions.ps1`、build.rs、业务测试夹具和未知输入仍触发失效；工具、前端输出、选择器与串行选项仍参与身份。
- 新增真实小型 Rust/npm 夹具中的失败注入与修复场景，验证语法/独立检查失败先拒绝昂贵步骤，验证驱动修复及后续修改复用未受影响的 Rust 成功原件。

## 验证

执行 `scripts/verify.ps1 -Mode affected -BaseRef HEAD -BuildRoot D:/HiMindAgentBuilds/long-task-efficiency-20261128`，基线 `9f3a771c975cd1f3f2b1b6edaff1a8fa30fc98d8`。选择范围仅为脚本语法及已有五个隔离验证脚本，没有升级至 Agent 业务全量或构建安装候选。

| 本轮执行 | 结果 | 耗时 |
| --- | --- | --- |
| PowerShell 语法 | PASS | 24 ms |
| check-build-cache | PASS | 6.54 s |
| check-build-pipeline | PASS | 124.91 s |
| check-build-support | PASS | 2.20 s |
| check-deploy-local | PASS | 1.51 s |
| check-external-agent-package | PASS | 2.61 s |

整轮 153.05 s。原始结果：`D:/HiMindAgentBuilds/long-task-efficiency-20261128/evidence/20261128T054320855-eb54d122/result.json`。脚本快照 `f2234db1929f55102acaa2cf0d82be83414043c004624400479f9c2f4f56a345`；本报告完成后的说明文字变化不触发业务重验。

首次预检因当前终端 PATH 缺 Rust 工具而拒绝，日志保留于 `D:/HiMindAgentBuilds/long-task-efficiency-20261128-run.log`；使用本机既有 `.cargo/bin` 补齐本进程 PATH 后执行，成功完整输出另存 `long-task-efficiency-20261128-run2.log`。没有修改系统 PATH。

## 限制与交接

- 没有改 Agent Rust/前端业务代码，因此未执行宿主全量 Rust、check:ui、发布编译或部署。隔离夹具不是实际 Agent 安装/业务验收；不据此宣称实际重任务耗时已减少某个比例。
- v3 首次使用会建立新成功证据，不追认 v2 缓存；实际 harness 或未知输入变化仍保守重验。没有降低安装、manifest、失败/unknown 或真实界面门禁。
- 原任务记录由另一活跃会话持租约更新；未改其 state/progress/handoff。`himind-extensions/.himind/acceptance/long-task-efficiency-20261128/task-summary-proposal.json` 保存有界迁移草案；接入前需重新读取最新记录。
- 长任务技能的源码、版本、生产激活及全局 Codex 同步见 `himind-extensions/docs/long-task-efficiency-20261128.md`。本次没有提交、推送或发布。
