# 定时协作代码候选 P1

本批为可集成实现。v1 已通过 cargo check；新增长路径、跨计划互斥、总时限和实时取消增量待 Root 统一编译与定向回归。

## 合同

- 默认 `human_confirm` 不变。首轮真实 spinner 任务继续人工确认，不在本批直接修改。
- 预授权从同一计划的已确认历史 Mission 提取固定方法、专家内容、Codex 和显式模型。调用方只给相对范围及限额。
- 宿主创建不可变合同，绑定 policy SHA-256/revision。全局审批中心只认用户本人对该精确 subject 的决定；本模块没有批准接口。
- 用户批准后仍需“启用此预授权”。撤销和计划停用立即关闭后续 admission；失败停止自动计划并保留候选。
- 每次触发固定单独候选。冻结 tracked 和非 ignored untracked 源码，包含用户 dirty 内容、记录删除；排除 Git 元数据和 ignored 构建产物。
- 独立 Git 元数据和只读宿主 baseline 副本与源目录分离。原目录不自动应用；运行中源码变化时保留候选待核对。
- 只做固定 diff 格式检查和独立只读复核。模板 npm/cargo 等项目脚本不运行。
- read_paths 为业务策略，不宣称 OS 读取白名单。token 为累计停止阈值；规划最多两次、每次四分钟。无自动修复、增补任务、追加预算或模型回退。
- 合同 max_minutes 覆盖冻结、规划、格式重试、实现和复核。reserve 固定持久 deadline，重启不重置；缺少旧 deadline 时失败关闭。规划累计最多八分钟，同时受更短的合同总时限约束。
- P1 任务串行，禁止模型增添并行资源或执行器配额；普通 Mission 并行规则不变。
- 所有计划按 canonical 源工作区互斥。已有非终态候选，或源目录被手动 Mission workspace_claim 占用时，本次触发明确标记 skipped；不暂停合同、不消耗触发额度，下次按计划重试。源码冻结前后再核对 claim。
- 模型规划不持有计划/dispatch 锁。规划中断后等待人工，避免重复收费调用；已存在 Mission/plan/运行继续复用。

## 自有模块与 API

`src/mission/schedule_authorization.rs`：`CandidatePolicy`、`AuthorizationRef`；`validate`、`validate_plan`、`subject`、`sha256`、`DIFF_CHECK`。

`src/scheduler/authorization.rs`：

- `request(&Value, now:u64) -> Result<Value>`，输入 schedule_id/template_mission_id/read_paths/write_paths/max_tasks/budget/expires_at/max_occurrences。
- `latest(schedule_id,now)`、`get(auth_id,now)`、`enable(auth_id,now)`、`revoke(auth_id)`。
- `active(&AuthorizationRef,now) -> AuthorizationRecord`；复核本人人工事实、当前计划指针、canonical 源目录、expiry 和固定资产。
- `Binding`；`reserve`/`binding`/`save_binding`/`for_mission`/`pending`/`gate`/`verify_source_unchanged`。
- 预留 occurrence 时原子扣次数并拒绝同源跨计划重叠。marker 对应绑定缺失时不回退普通 Mission。
- `Binding` 新增 serde default 的 `planning_started_at: Option<u64>`、`deadline_at: Option<u64>`；`remaining_seconds(binding,now)->Result<u64>` 用于 Root planner/dispatcher/review 超时与取消。
- `ensure_source_idle(root)`、`is_skipped(error)`区分正常重叠跳过与需暂停的失败。

`src/scheduler/candidate.rs`：`prepare(source,storage,occurrence)`、`verify_source_unchanged(binding)`、`write_result(binding)`、`run_diff_check(candidate_root:&Path,timeout:Duration,cancel:&dyn Fn()->Result<bool,Box<dyn Error>>)->HostCheck`。固定 diff 检查接收真实取消和总剩余时间，最多 30 秒；零预算或已取消不启动 Git。受控 Git 指令显式启用 Windows 长路径。

`src/scheduler/mission_runner.rs`：`kick(gateway)` 异步扫描；`fail` 保留候选并暂停自动合同。只持 occurrence 锁，不持 scheduler/dispatch 锁执行模型。

规划的实时 cancel 每次读取同一 Mission 和持久 binding；状态、revision、hash、团队、权限范围、方法、目标、验收、handoff、budget、confirmation 或 scheduling 改变立即停止。不得只检查授权是否 active。

前端新增独立 panel/service/css，统一调用 `invoke_mission_schedule_authorization {operation,input}`。调用方可覆盖 4 个 API props 用于 fixture；`onOpenApprovals` 由主界面导航接入。

## 主智能体共享接线

1. `mission/mod.rs` 声明 `pub(crate) mod schedule_authorization`。
2. Root purpose-bound `ApprovalManager::begin_subject_approval` / `verify_subject_approval`。
3. Root `generate_mission_plan_sync_with_cancel(options,id,Some(revision),cancel)`：计划 prompt 附固定合同；candidate 规划走专用受限 Codex。
4. Root `MissionStore::confirm_scheduled_candidate_plan(id,plan_sha256,authorization_id)`：全任务/完整 snapshot CAS/持久来源；普通确认拒绝 candidate marker。
5. Root dispatcher 每阶段/恢复/取消回调调用 gate，阻止自动增补/repair/budget change；candidate 实现与独立复核走专用 Codex。
6. Root candidate 检查只映射 `run_diff_check`，不调用普通项目 checks；每次候选整合前后调用 `verify_source_unchanged`。
7. Root capability/Tauri 4 个操作已提供；真实 UI 及真实预授权必须用户本人审批，不能使用本开发会话授权代替。

## 验证状态

- TypeScript 检查通过。
- 前端 build 通过；已有 chunk 大小提示。
- Edge 浏览器 fixture 通过：人工计划保存、断线同请求复用、历史/入口、空登记、存储损坏、预授权模板、待审批禁启用、显式 fixture 人工决定后启用/撤销、无横向溢出。
- `check:ui` 最终完整重跑通过；新增“每次总时限”、跨计划 skipped 文案也已覆盖。
- 所属 Rust 模块 rustfmt 通过。最初命令未找到 rustfmt，使用已发现的 stable 工具链绝对路径完成；未变更工具安装或全局 PATH。
- v1 `cargo check --locked --bin himind-agent` 通过。首批 scheduler 测试 20 通过、1 失败、1 专用 worker ignored；失败已定位为 Windows `.git/objects` 长路径，已修但未重跑。
- v2 新测试包括完整预授权 lifecycle/审批不得绕过、源 claim/同源跨计划跳过、额度不消耗、terminal释放、持久总 deadline、规划实时 snapshot 取消、串行资源限制、Git长路径，以及 diff 检查真实取消。待 Root 统一 cargo check 与 `cargo test --locked --bin himind-agent 'scheduler::' -- --test-threads=1`，不能计作通过。没有占用 shared dev 构建锁。
- 未替换、重启或停止生产 Agent；真实生产 e2e 尚未执行。

证据：`E:/HiMindAgentBuilds/shared-v1/evidence/scheduled-preauthorization-*`。浏览器截图/检查位于 `scheduled-preauthorization-browser`，仅为 fixture，不能代替生产验收。

父基线：`.himind/long-tasks/20261119-conversation-mission-dsh-maturity/evidence/r015-preauthorization-baseline/manifest.json`。
