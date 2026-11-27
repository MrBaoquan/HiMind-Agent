# P0 完成恢复 r2 独立审查

日期：2026-11-21。审查卡：`P0-R23-REVIEW`，所有者：`/root/adr35_alignment`，集成者：`/root`。

## 结论

**可以开始准备现有 spinner 试点的具体 `human_confirm` 审阅材料。** 本次未发现阻止该准备工作的剩余源码缺陷；先前列出的完成原子性、待指令延迟完成、repair 验收归属、检查点身份、恢复租约竞争、通知不确定回执及并发投影问题，在当前源码和 r2 定向夹具中均有闭环证据。

这不等于允许执行计划、证明生产闭环或获得部署资格。r2 原件明确为 `production_e2e=false`、`deployable=false`；当前 dirty 源码尚须经过适用的 candidate/安装准入。现有试点仍为 `human_confirm`，不新建替代 occurrence，不把全局放行设置当作任务计划确认。

## 范围、基线与本卡操作

- 仓库：`C:/Users/mrma6/.codex/worktrees/scheduled-mission/HiMind-Agent`；HEAD：`28538607975e71401ff3ea3d41c3f756009e1e1f`。
- 已读取 `AGENTS.md`、[验证策略](../validation-policy.md) 和 `team-agent-orchestration/SKILL.md`。按单写者边界审查，不与集成者竞争源码、构建或状态写入。
- 本批起始既有 255 条 `--untracked-files=all` porcelain 路径，原始基线在 evidence 根的 `git-status-before.txt`。本卡检查时 index 仍无暂存改动；保留现有未暂存与新增文件，不清理、不回退。
- 本卡只读取源码、Git 状态、r2 原始日志和收据、既有审计记录；没有运行 Cargo、编译、测试、模型、生产接口或计划，也没有修改生产状态。本卡唯一新增文件为本报告。
- 重点源码：[completion](../../src/mission/completion.rs)、[Mission store](../../src/mission/store.rs)、[checkpoint](../../src/development_checkpoint.rs)、[dispatch](../../src/app/mission_dispatch.rs)、[scheduled Mission](../../src/scheduler/scheduled_mission.rs)。

## r2 原始证据复核

证据根：`E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/`。本卡复核的是 `runs/r2/` 已终态原件，不是重新执行这些检查。

`result.json` 为 `passed`，结束于 `2026-11-21T06:53:45.6149758+08:00`；其 7 条结果与 `targeted-results.json` 及每份日志结尾一致。6 个测试筛选器都有非零实际匹配，不存在零匹配计通过。

| 受检命令/筛选器 | 通过记录 | 失败 | ignored | 原始日志 | 收据耗时（秒） |
| --- | ---: | ---: | ---: | --- | ---: |
| `cargo test --locked --bin himind-agent scheduled_completion -- --test-threads=1` | 2 | 0 | 0 | `scheduled_completion.log` | 119.59 |
| `development_checkpoint::tests::`（相同 Cargo 参数） | 7 | 0 | 0 | `development_checkpoint__tests__.log` | 9.60 |
| `app::mission_host_checks::tests::`（同上） | 3 | 0 | 1 | `app__mission_host_checks__tests__.log` | 0.98 |
| `app::mission_dispatch::tests::`（同上） | 32 | 0 | 0 | `app__mission_dispatch__tests__.log` | 35.32 |
| `mission::store::tests::`（同上） | 121 | 0 | 0 | `mission__store__tests__.log` | 47.60 |
| `scheduler::`（同上） | 45 | 0 | 1 | `scheduler__.log` | 31.00 |
| `cargo check --locked --bins` | 不计测试数 | 0 个命令失败 | 不适用 | `cargo-check-bins.log` | 72.57 |

合计 **210 次通过记录、0 次测试失败、2 条 ignored；按完整测试名去重后为 208 个通过名称**。`cargo check` 退出码 0，不能加进测试通过数量。两项重复仅为：

- `mission::store::tests::scheduled_completion_after_pending_instruction_uses_frozen_evidence`
- `mission::store::tests::scheduled_completion_is_atomic_and_recovers_only_frozen_evidence`

它们分别出现在 `scheduled_completion` 和完整 `mission::store::tests::` 两次过滤中。

208 是测试名称数，不是 208 个独立业务场景：`restart_completion_publication_child`、`restart_dispatch_child` 在普通父进程运行时，缺少专用环境变量会提前返回并显示 `ok`。真正的子进程路径由以下父用例触发并断言退出成功：

- `tracked_completed_publication_recovers_across_processes_and_leases_exactly_once`：`current_exe`、`--exact`、`HIMIND_COMPLETION_RESTART_FIXTURE=publish`，分别覆盖检查点文件发布前/后中断；子进程断言原租约失效、首次补发成功、再次 reconcile 不变、只有一份文件，保留原 provenance。
- `committed_occurrence_survives_restart_and_never_executes_without_confirmation`：`current_exe`、`--exact`、`HIMIND_SCHEDULE_RESTART_TEST=dispatch`；父进程核对冻结 objective、同一 Mission、无确认、无任务自动执行及不重复入队。

两条 ignored 的真实含义也已核实：

- `app::mission_host_checks::tests::host_check_interruption_worker`：由通过的父用例 `interrupted_host_checks_are_not_replayed_before_reviewer_start` 使用 `--exact --ignored` 启动。父级要求退出码 86、一次 side effect，以及两次重新 admission 均为 `NeedsAttention`；ignored 本身不另计通过。
- `scheduler::authorization::tests::preapproval_worker`：由通过的父用例 `isolated_preapproval_lifecycle_and_authority_rejection_paths` 使用 `--ignored --exact`、专用 Agent home/registry 和 `HIMIND_SCHEDULE_PREAUTH_TEST=yes` 启动。子级断言该标志，父级要求进程成功；不是跳过整个预授权生命周期。

r1 的 7 个 dispatch 失败日志仍保留；r2 只在测试进程 PATH 前置 bundled Python 3.12.14，未修改全局环境或放宽业务门禁。`app::mission_dispatch` 源码哈希与 r1 相同；r2 中原 7 项均实际显示 `ok`。本卡没有重新运行 Python 诊断。

## 输入身份和复用边界

`run-targeted.ps1` 在受管构建根取得锁，调用现有工具链/环境函数，串行使用 `--test-threads=1`；开始记录以下 9 个输入，结束前逐项再验哈希。本卡再次计算后 9 项全部相符，HEAD 也相同。

| 输入 | r2 SHA-256（本卡复核相同） |
| --- | --- |
| `src/mission/completion.rs` | `d51fd4c98ad4fde55f7f0d870234df95b6e3205525ef73fea5e69806032df48d` |
| `src/mission/store.rs` | `e08b43c80b0cfa4188628a65875e06b82d6278f3d7fdfeca74dc00569df6c665` |
| `src/mission/mod.rs` | `5d6e0f8cef13fe736bb3670102880b9f3973f6d7ae0b17d91db33485d9f2aaab` |
| `src/app/mission_dispatch.rs` | `f79af1bc529b00330c92282b8b079a6c8db71d3af025547945c23d5ac974f4a8` |
| `src/app/mission_host_checks.rs` | `6f27858efa31b8803c20813ac6269da01ce73358e10b1c3d3d698524ad4e504f` |
| `src/scheduler/scheduled_mission.rs` | `bcc8a5fc1aac4af849fb9d65cc2b26ea354f78fe942e9e27df922dabf7391ef4` |
| `src/development_checkpoint.rs` | `75145888213e3025f333a8649c6fc04e5d61eaae3623c5006a0690174239e970` |
| `Cargo.toml` | `952d62a807e89f67f80225d887b036018993724ceaf97d477a6c7a24a4368a39` |
| `Cargo.lock` | `64e80e4a13a704df7113c48aef21de81658a665dda07a2428de91cb5b2d85101` |

记录工具为 Rust/Cargo 1.99.1、bundled Python 3.12.14；目标为 `E:/HiMindAgentBuilds/shared-v1/slots/dev/target`。这份定向收据不是全量源码/工具 manifest：未完整记录所有传递调用方、测试夹具、Node/Git/SDK 的内容身份。因此只能支持其实际定向结果和这 9 项稳定性，不得导入成完整 candidate、正式发布或安装收据。后续跨输入复用仍须按验证策略补齐身份。

关键收据摘要：

| 原件 | SHA-256 |
| --- | --- |
| `runs/r2/result.json` | `db4e5d5ab0bab8887d875f2a7b366b59fe730aa3788968bc1391151af12e9d70` |
| `runs/r2/targeted-results.json` | `225a089620c56a74ae8f9e1e21474a5b9e6396f2c928ba2ceb86f5a6794417df` |
| `runs/r2/targeted-inputs.json` | `cef22193087674c45a2e9433590c4bbce887adc7899c3ff3b1494b72140e39c6` |
| `runs/r2/app__mission_dispatch__tests__.log` | `46acdc0fb824b95a24a928172fdf0d78189ffb0e5d837649a29377a10999dc91` |
| `runs/r2/scheduler__.log` | `4904e21a9ee923050737bcba44561b1f1f5846be93cb9f3699ddd028bd9ceb3f` |

## 前述问题闭环复核

以下“通过”限于源码审查加 r2 夹具，均非生产通过。

| 问题 | 当前实现与拒绝边界 | r2 证据 |
| --- | --- | --- |
| Completed 早于结果证据持久化 | `record_verification_result_with_checkpoint` 使用 Immediate 事务：最后任务验证通过后，同事务写入 `scheduled_completion_prepared` 与状态；无 checkpoint 则回滚任务完成、claim 删除和事件。文件发布在事务外，只用冻结值。 | 两个 `scheduled_completion_*`；重启发布父用例覆盖文件前/后两个中断窗口。 |
| pending instruction 另一路完成绕过冻结证据 | 即使当前有待处理指令，最终任务事务仍先冻结 preparation。`maybe_complete_mission_tx` 必须载入并精确校验原 preparation 后才能完成；计划哈希变化不能重用。 | `scheduled_completion_after_pending_instruction_uses_frozen_evidence` 实际检查变更 plan 后拒绝，再恢复正确 plan 才完成。 |
| repair 祖先误标旧失败 verifier 为成功 | `completion::prepare` 沿 completed repair 链查找相同 `evidence_refs` 的有效 leaf，输出 `verified_by_task_id` 和该 leaf 的真实 `verification_run_id`；不改写历史失败 run。 | store 完成夹具将原 verifier 设为 `old-failed-review`，检查结果引用 `accepted-repair-review`。该特定断言仍是合成 MissionView，不是真实修复执行。 |
| 相同 tree 不同 Mission 的检查点冲突 | scheduler checkpoint ID 纳入原 Mission `session_id`；`publish_prepared` 用新有效 write lease 校验项目/目标和当前 worktree 身份，再发布原 checkpoint；保留 `created_at`、原 `created_by` 和文件字节，冲突文件拒绝替换。 | checkpoint 7 项，包括 distinct receipts、cross leases、exact replay、changed worktree rejection；scheduler 重启父用例。 |
| 通知 send 与回执之间崩溃会重发 | 外发前以精确 JSON CAS durable claim `dispatching` 并增加 attempt ledger；send 后只完成同一 attempt 回执。`dispatching`/`uncertain`/`handed_off` 均不会自动 resend。 | `notification_send_observes_committed_claim_and_cannot_send_twice`、`notification_lost_receipt_keeps_uncertain_attempt_without_automatic_resend`。 |
| 回执 CAS 冲突覆盖并发结果或重复 send | finish 重新读取并只合并本 attempt 回执；投影 CAS 失败也重读最新 JSON，保留已发布结果和新状态。 | receipt CAS、new-status receipt、stale projection、completion CAS 对应用例均实际 `ok`。 |
| 正常租约竞争误发 needs_attention | 仅已知 write lease busy / invocation busy 转为 `completion_publication.pending`、下次 tick 重试，暂不发终态通知；损坏证据/身份/权限错误仍需接管。 | `completion_publication_only_retries_known_write_lease_contention`、completion recovery 与 binding 拒绝用例。 |
| superseded 的同状态通知永久受抑制 | `apply_terminal_notification` 仅保留非 `superseded` 的同状态 marker；恢复终态时生成新的 pending marker。 | `pending_terminal_notification_is_superseded_when_status_is_not_terminal` 检查恢复 `candidate_ready` 后 `pending`、新时间戳 9000。 |
| 错绑定的冻结结果先落文件 | recovery 在获取发布租约/写文件前校验 occurrence、Mission、project，以及完整 preparation；缺少冻结准备不从 Completed 和当前文件重建成功证据。 | `completion_binding_is_checked_before_checkpoint_publication`、`completed_mission_without_frozen_preparation_is_never_reconstructed`。 |

## 尚未关闭的门禁

1. **当前制品和安装身份。** r2 不可部署。`current-production-identity.json` 仅记录 06:40 的旧生产 0.3.93、PID 41948、EXE SHA `97118ced0867ae50db9cbef84af5c46ccd6465c2010b29247f076b0cc1e88698`，并明确不验证当前 dirty 源码。不能因短 commit 相同推断当前源码已安装。
2. **真实纵向任务。** r2 scheduler 恢复夹具会在隔离库中 seed 绑定与 host verification 事件；真实 Git/SQLite/租约/文件和子进程已运行，但没有调用真实 planner/executor，也没有真实 spinner 开发、测试、diff 或用户通知。因此未完成用户“不在电脑旁完成一次真实小改动”的验收。
3. **外部通知。** 本轮通知 callback 夹具证明宿主 durable claim 与不重发；`handed_off` 不证明用户收到消息，更不承诺外部渠道 exactly-once。丢回执保留不确定性并要求人工对账，这是安全边界，不能改成自动重发。
4. **结果回链。** 本轮证明 checkpoint artifact 文件和历史/最新结果读取相符，不能替代真实 occurrence 的 diff、测试原始日志、Artifact backlink 或 ChatGPT/Claude 接手。既有 [执行器证据审计](executor-evidence-boundaries-20261121.md) 中的历史生产与隔离结果继续分层。
5. **恢复操作的现场证据。** 受控进程重启和宿主检查中断已有夹具；生产轮次停止、暂停/恢复、原生审批/待提问和人工接管仍需按所选执行器真实合同选取现场场景，不从 r2 推断全部支持。

## 具体试点准备准入

结合 [团队看板](p0-team-orchestration-20261120.md) 和 [试点草案](scheduled-mission-20261119-pilot.json)，应继续对账现有 `schedule-extension-build-animation` 和 r060 已计划 Mission `mission_1795144311112_4505af49`，不新建重复任务。本卡未访问生产状态，因此这些 ID 是已保存材料中的候选身份，提交确认前必须现场只读重核。

准备材料至少应冻结并可供逐项审阅：项目/工作区及隔离 worktree、该 occurrence/Mission/plan 哈希、准确读写路径、执行器与真实权限、实现与独立复核分工、测试命令和范围外输出目录、预算、停止/恢复策略、checkpoint/diff/产物位置和通知渠道。对 dirty 源工作区必须保留原改动并证明候选隔离。

执行前由集成者完成合法当前制品与安装准入、安全窗口核对，再使用**同一既有 Mission**请求具体 `human_confirm`。确认后按同一 occurrence 收集触发→workspace→租约/worktree→实际执行器→事件→测试→checkpoint→diff/Artifact→通知的事实；失败或中断先对账，不无证据重发或重改。本报告不代替该确认、不启动计划、不执行模型。

本卡结束条件已达到：原始计数、helper 进程、输入稳定性和前述问题闭环已独立复核；门禁与证据层级已明确。交由集成者审阅本报告并更新看板，未自动合并或提交任何源码。
