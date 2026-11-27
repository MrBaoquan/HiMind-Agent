# R73 原尝试接管收据与持久防重派

日期：2026-11-23。基线 HEAD：28538607975e71401ff3ea3d41c3f756009e1e1f。沿用既有 dirty/new 文件，暂存仍为空；本轮没有提交、生产写入、真实执行器调用、构建 candidate 或安装。原始状态与 root 写前备份见本轮证据根。

## 改动与边界

- 新增 mission.attempt.takeover：严格类型、完整 R3 审批目标、真实 InvocationContext 来源。同一 request_id 和完整请求只回读原收据，冲突拒绝。
- 在原 dispatch OS try_lock 内，核对当前确认计划、原 task/run/step/最新 attempt、Canceled 索引与 payload、只读 private proposal 摘要与 implementation purpose，以及精确 source/claim/execution root。任何 owner reservation（包括过期行）、缺失/损坏证据或 claim 冲突均拒绝。
- 只追加事件和其序列元数据，不改 Task/LocalRun、proposal/usage、claim、预算或绝对截止；不声称原生停止，不授予 send/apply/retry 权限，不生成交付或通知。
- 持久 hold 阻断 resume、预算新增、follow-up、plan apply、dispatch admission 和任务完成。MCP follow-up 的检查在已提交请求精确 replay 之后、scheduled admission 取得运行租约之前；共享 mutation 也有同一保护。begin_task_attempt 成功会继续执行，属于 admission，因此同 run 在 hold 后仍拒绝，不属于只读 receipt replay。
- Task 增加可选 attempt_resolution。当前 run 的 unknown 收据在界面显示等待接管与回执待核对，保留占用和预算原因，隐藏虚假的 live spinner 与恢复入口。旧 run 收据不污染当前轮次。没有新增按钮、CSS 设计或执行器协议变更。
- 这是接管保护的第一步，尚无 clear-hold 或经原生旁证解除 API，不是完整恢复或原 r060 已完成。

## 文件归属

核心：src/mission/attempt_takeover.rs、store.rs、contract.rs、mod.rs；调用方 DTO 字面量：mission/export.rs、parallel.rs、app/mission_commands.rs、mission_supervisor.rs。调度保护与共享测试夹具：app/mission_dispatch.rs；新隔离测试：app/mission_dispatch/attempt_takeover_tests.rs。

Gateway/审批：src/capability/service.rs、src/approval/policy.rs。前端：frontend/src/services/agentApi.ts、pages/missionView.ts、MissionExecutionOverview.tsx、scripts/check-task-center-model.mts。上述多个文件在任务前已有较大 dirty 差异，不能把相对 HEAD 的整份 diff 当成本轮新增；各 worker 的 delta patch 与 root 写前备份分别保留。

## 实际验证

- Rust：8 项命令检查全部 exit 0；去重 487 项通过、1 项 ignored、0 失败；含重复模块过滤的实际测试条目 501。逐项命令、数量和耗时见 retry1/rust-results.json。所有 Rust 输入前后哈希一致。
- 接管过滤器：14 通过、0 失败、0 ignored，其中 10 项新增核心用例、3 项审批/注册用例、1 项既有 SVN 用例。夹具只模拟一次保留发送回调，不能推断真实执行器 exactly-once。
- 前端：同轮 worker 实际执行的 5 项检查通过，0 失败/ignored；5 场景、16 项真实 TSX SSR 断言。根组复核四源码哈希及原日志，未把 SSR 当浏览器或安装验收。
- rustfmt 最终检查和定向 git diff --check 通过。编译仍有 warning，本轮未做无关清理。
- 初轮接管 8 通过/2 失败，原始 takeover.log 保留：修复 MCP guard 顺序；修正误将通用 schema 提示性正则当强制执行的测试。非法 ID/空白理由由审批前 typed target gate 和 Store 校验拒绝，没有扩大共享 schema 引擎。
- 初次验证外壳未找到 Cargo（不是 Python 故障）；后续只为子进程补已安装 Rust 工具路径，未修改机器配置。实际 Python 身份为统一入口发现的 CPython 3.12.13，详见 retry1/python-identity.json。
- 独立审查初稿遗漏 admission 外部租约副作用，补充报告已明确纠正并复核最终顺序；不拿旧结论覆盖新失败。

## 参考与未覆盖

T3 Code 固定 d51d8c4766f6c8760d5db9428596b98c4f81eab1，MIT，Copyright 2026 T3 Tools Inc。只参考已读取的精确 attempt 身份、provider 前复核、持久写入 fence 和稳定 outbox ID；未复制代码或新增依赖。不采用缺 live adapter 即视为停止或自动 resend 策略。完整上游→本地→差异→测试映射见 round73-t3-takeover-reference/reference.md。

本轮未验证新能力的安装版审批/真实调用、浏览器 DOM/生产投影、原生 history attestation 或停止证明。原 r060 截止 2026-11-22T18:17:17.3329838+08:00 已过，本轮不续期、不重派、不直接改账本；原四宿主检查、独立 VERIFY、checkpoint/diff/Artifact 与通知的正式闭环仍未完成。goal 保持 active。

审批提醒窗口的位置是另一个已安装验收项，见 approval-popup-position-20261123.md；不能把该安装证据当成本轮 R73 新源码已安装。

证据根：E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/round73-attempt-takeover；总索引 acceptance-index.json。准确安装制品、DPI、边距和多屏未覆盖项仍以上述审批定位报告为准。
