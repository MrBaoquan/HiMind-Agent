# 原尝试纯历史观察：R74 retry1 源码与夹具验收

日期：2026-11-23。基线 HEAD `28538607975e71401ff3ea3d41c3f756009e1e1f`，原有 dirty/new 保留，暂存仍为空；本轮无提交。证据根：`E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/round74-native-history-only/`。本轮仅 source/fixture；未构建 candidate、未安装、未在生产调用新能力、未读取真实原生历史。

## 实现与权限边界

- `mission.attempt.history.v1` 严格九字段，Gateway 能力最低 R2 且显式审批，typed gate 先于审批且目标包含完整字段。caller 不能提交路径、原生 session、host/stopped/authorized 声明。
- `MissionStore::existing_for_attempt_history` 只解析路径；raw readonly snapshot 核对已确认计划、当前 Running Task、Canceled LocalRun、最新唯一实现 attempt、proposal binding、原模型、无 owner reservation 和唯一精确 workspace claim。
- sealed `RetainedAttemptHistory` 不持有执行租约或 send/apply permit。资源仅 open_existing/native_attempt_directory(recovery=true)，缺失、冲突、损坏不创建、迁移、修复或换 layout；当前仅支持 run 与确认候选同根的既有布局。
- 私有 HostLaunch 恢复内核保留执行路径 gate，核对原 descriptor v4/SHA、固定原 EXE/companion/provenance、catalog、features、servers、qualification 和同进程 config；不会发现新 EXE 替代原来源。
- 只允许初始化/config 核验及 `thread/read(includeTurns=false)`、`thread/turns/list(limit=2,itemsView=full)`；服务器交互请求关闭连接。不发 prompt，不 start/resume/interrupt，不恢复 usage，不应用文件。
- 返回前重查 basis；变化时拒绝旧成功摘要。仅返回五态、turn ID、proposal SHA；`automatic_retry_allowed=false`、`native_stop_proven=false` 恒成立。不清除 R73 hold，不修改 Task、LocalRun、claim、预算、截止或发布状态。

## 命令与去重结果

9 条接受命令全部 exit 0：**5 条 REUSED、4 条 EXECUTED**。不是所有命令在 retry1 重跑。按每条结果的精确 `log` 和 `log_sha256` 读取原始日志，去重为 **803 passed / 0 failed / 18 ignored**。17 项新增测试逐项实际匹配且全部 `ok`，ignored 不计为通过。

| 命令 | 来源 | passed / failed / ignored |
| --- | --- | --- |
| bins | REUSED | 编译检查（不是测试计数） |
| history | REUSED | 123 / 0 / 0 |
| codex-candidate | REUSED | 173 / 0 / 12 |
| mission | REUSED | 326 / 0 / 1 |
| mission-dispatch | REUSED | 57 / 0 / 0 |
| workflow-runner | EXECUTED | 61 / 0 / 5 |
| workflow-runner-repeat | EXECUTED | 61 / 0 / 5 |
| capability-service | EXECUTED | 71 / 0 / 0 |
| approval-policy | EXECUTED | 24 / 0 / 0 |

两次完整 WorkflowRunner 均 61 passed / 0 failed / 5 ignored，66 个测试名称及状态完全一致，并与初轮完整 runner 的测试集合相同。repeat 不重复计入 unique 总数。

初轮 runner 的 **55 passed / 6 failed / 5 ignored、exit 101** 保留在 `verification/workflow-runner.log`，SHA-256 `c6b3da544c54dd4fa4b60dc39b1e648c1adcae11e008ba3f3753ec946b28b28d`；不混入接受的通过日志。6 项失败共同原因为受管测试 home 中旧 caller binding 指向另一份 fixture ledger。只读诊断未改 7 份 DB，不删除或绕过 fail-closed 生产绑定。详见相邻 `round74-runner-failure-review/review-20261123T035907144/REPORT.md`。

最小修复仅在 6 个失败测试开头加 test_env_lock 和 Windows-only codex_test_support::Environment，共 18 行，无删除。逐个移除这 18 行能精确恢复保存的初轮 `runner.rs.before`；生产前缀 SHA-256 `07b525a04cbe18473e223a9a826d548e3c8d8228dde61705cd1c9797f999f0ad` 不变。非 Windows 的等价隔离未经测试。

复用条件：379 个 Rust 输入中仅 runner.rs 的上述测试设置变化，其他 Rust 和全部构建上下文不变，工具/Python 身份相同；retry1 开始和结束均核对输入，无漂移。新增测试覆盖 strict schema/审批、脱敏摘要、历史 RPC 白名单、原 descriptor/instance/config/thread/workspace/provider 拒绝路径及 plan/model/step/binding/claim 冲突、缺失资源不创建、basis 漂移。这些是隔离夹具，不能推断真实执行器验收。

## 独立复核

保留 addendum-01 对 17 个 history 源码输入的复核；最终 **addendum-02** 对 runner 修复及 4 个依赖的 5 文件增量复核。执行收尾时读取并核对最终 manifest、当前源码、保存快照和 retry1 中央输入；所有内容稳定且无未解决静态阻断。动态最终证据：`../round74-native-history-only-independent-review/addendum-02/ADDENDUM.md`、`source-manifest.json`、`review-checks.json`。没有把 addendum-01 冒充最终增量复核。

固定 T3 参考 `d51d8c4766f6c8760d5db9428596b98c4f81eab1`（MIT / T3 Tools Inc.）仅用于精确 attempt/provider-before-recovery/persistent-fence 原则；未复制代码或引入依赖。映射见相邻 `round74-history-attestation-reference/reference.md` 和 `round73-t3-takeover-reference/reference.md`。

## 真实事实、限制和下一步

本轮只读 observer 报告确认原 r060 Mission waiting/cursor51、原 r77 run Canceled、result publication_pending；原 descriptor v4 SHA `257047dc65d128df7c3ff6886bf9db6a5732a8c398270135100894bdc8cd8f87` 和 catalog 在原位置。公开 API 没有完整 receipt/native session/input/turn，不能据 descriptor 消除 unknown。报告：相邻 `round74-original-observer/observer-20261123T033047634/REPORT.md`。

原 `mission_sparse_apply_v1 / phase=intent` 仍未对账。未来 native completed 也不能证明宿主文件应用发生或未发生，必须独立对账 journal/文件/checkpoint。原绝对截止 `2026-11-22T18:17:17.3329838+08:00` 已过，未续期、重派、apply、释放 hold 或创建替代 Mission。

未覆盖：新能力 candidate、隔离安装、生产调用、真实原生历史；同 attempt 的应用对账/hold 解除；实际恢复执行、四项宿主检查、独立 VERIFY、checkpoint、diff、Artifact、通知闭环；其他资源布局及非 Windows 平台。原生观察启动固定 CLI 的 version/models/features 和多次 config-only probe，native profile 可能有启动副作用，不能称为零副作用；未补 Job 全后代退出证明，不能产生 native stop proof。

下一步由主任务按合法 candidate/准确制品/隔离安装门禁推进；本收尾脚本没有构建、安装、原生调用或恢复操作。原 P0 Mission 和整体产品目标仍未完成；IM/R44 仍暂停。审批定位既有安装制品及 UI 验收只按原报告复用，不构成本轮生产能力证明。
