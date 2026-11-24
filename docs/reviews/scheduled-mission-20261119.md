# 定时计划到协作任务：第一阶段交接

日期：2026-11-19。工作树：C:/Users/mrma6/.codex/worktrees/scheduled-mission/HiMind-Agent。

## 已实现

- 既有 schedule.set/list/delete 增加 kind=mission。target_id 必须是登记工作区 ID；input.project_id 必须与该工作区真实登记归属一致。保存时解析并保留规范化真实目录，派发前再次核对归属和目录。
- 固定人工确认策略，拒绝任意输入字段与 unattended 等未支持策略。自动触发与立即触发都只创建 AwaitingAssignment 草案；未批准路径、未确认任务、未启动执行。后续沿 Mission 指派、生成计划和精确确认。
- 自动身份为 schedule:<id>:utc:<UTC epoch seconds>；手动身份为 schedule:manual:<request_id>。同一个 request_id 只能用于一个计划。重试复用原始冻结输入，不使用编辑后的计划输入。
- SQLite occurrence 持久化后才推进计划 cursor。持久化独立需求、项目/工作区身份、规范化目录、人工确认与权限策略；只保留 Mission 稳定引用，状态从 Mission 读取。
- 全新进程能恢复待派发记录。Mission 已提交但 occurrence 尚未回写时，优先用完整冻结请求查幂等记录；登记后来变化也能链接已创建的原任务。
- 超过 5 分钟的未触发窗口合并为一条 missed 记录至恢复时刻，推进到当前时刻后的下一次 cron，不造成补跑风暴。已落账待派发记录仍按原快照恢复。删除取消未认领 pending，已经认领的创建及既有任务继续；停用不取消已经落账的触发。
- 跨进程短计划锁保护编辑与排期，独立调度 tick/派发锁串行化触发。意图创建不持计划锁。原 workflow/skill 路径采用快照派发和比较后回写，避免覆盖并行编辑。
- 新 scheduled 团队方法支持 Codex、可选 ACP Claude/OpenCode，保留独立 reviewer；不依赖内置 DSH Worker。
- 计划页可选登记项目/目录、填写任务需求与验收标准、看下一次触发与逐次历史；有错误重试、空态、任务深链、历史分页。浏览器连接失败重试保留相同 request_id。

## 接口

- schedule.set：{id?, name?, kind:"mission", target_id:<workspace id>, cron, input:{project_id,title,objective,acceptance_criteria:[],approval_policy:"human_confirm"},enabled?}
- schedule.trigger：{id,request_id}，local_write，走现有 CapabilityGateway 策略。返回 {occurrence,replayed}。
- schedule.occurrences：{id,before?}，read_only，倒序 20 条分页；返回 {occurrences,next_before,observed_at}，created 记录动态附 mission_status 或 mission_unavailable。
- Tauri：list_mission_schedule_occurrences 与 trigger_mission_schedule。后者异步调用 schedule.trigger 的 Gateway。
- 前端 agentApi：missionScheduleHistory、triggerMissionSchedule。SchedulesPage 接收 onLoadWorkspaceRegistry、onLoadMissionHistory、onTriggerMission、onOpenMission、onOpenWorkspaces。

## 原生任务流程

1. 保存计划，触发返回 mission_id，打开协作任务。
2. mission.assignment.options 读取真实专家 pin 与支持的执行器。
3. mission.assignment.apply 保存所有角色，包括 reviewer；本步骤不授权执行。
4. mission.plan.generate 带 expected_plan_revision，生成草案。
5. 审查最新摘要、任务列表与路径，mission.plan.confirm 带 plan_sha256、selected_task_ids、approved_paths、approved_absolute_read_paths、approved_absolute_write_paths、confirmed_by。Gateway 的高风险确认仍生效。确认后 Active，由宿主原有调度启动，不需要额外 resume。

已向主智能体报告：原 generate_mission_plan_sync 硬编码 DSH。主智能体负责把 initial/plan-change/follow-up 规划路由到明确指派的 Codex，并在集成版本验证；本工作树没有修改 mission_commands.rs。

## 验证

- cargo test --locked --bin himind-agent scheduler:: -- --test-threads=1：17 通过，0 失败。包括全新测试进程恢复、两处提交窗口、冻结输入、重复手动触发、删除取消、归属变化、缺 reviewer、过期窗口、非法授权策略和原目标回归。
- 同一次产物直接运行 mission::entry::：3 通过，0 失败，包含 scheduled 方法不依赖内置 DSH 且保留 reviewer 的断言。
- frontend TypeScript --noEmit：通过。
- npm run check:ui：全套通过。最后一处 5 分钟提示文本后再次跑 check-copy 与 TypeScript，通过。
- npm run build：通过；既有大 chunk 提示仍存在。
- 浏览器 fixture：已安装 Edge，无下载。覆盖登记错误重试、空登记管理入口、表单错误聚焦、保存人工策略、空历史、连接中断后同请求重试、真实任务状态呈现和深链回调；无 pageerror。
- fixture DOM 实测：1440×1000 无横向溢出；详情动作命中区均大于等于 24×24。图片是补充证据，不能替代生产 e2e。

浏览器证据：E:/HiMindAgentBuilds/shared-v1/evidence/scheduled-mission-browser/checks.json 和 history.png。
源码文件 SHA-256 清单：同目录 source-manifest.json。
Rust 原始输出在本任务工具记录（scheduler 测试 17 项、intent 3 项），不是另行保存的完整日志。

## 仍需主控集成

- 本分支未做生产真实界面验收、未替换生产二进制、未启动或退出 Agent。必须由统一集成产物验证入口、改动、空态/错误态；没有生产 pid/端口/profile 可作为本轮通过证据。
- cargo check --locked、整仓 cargo fmt --check 留给合并后统一门禁。本分支仅对 scheduler 和 entry 执行 rustfmt。已有源码中存在约 150 条测试编译警告，不冒称已消除。
- 真实试点由新 schedule→Mission 执行，不能由本智能体直接修改 BusyIndicator。已登记 workspace ID 和 project ID 在相邻 pilot JSON 中；不要改名登记。
- 生产试点完成时，回写任务运行、真实差异和结果链接；再评估是否另立范围明确的预授权无人执行策略。目前到点只生成待指派任务。
- schedules.json 或 legacy JSON 损坏/不可读时明确暂停调度，只有 NotFound 才是空表；不自动读备份、不覆写损坏文件。pending 和 dispatching 均保留，修复文件后恢复，幂等生成一个任务。新增两项 Rust 回归通过；fixture 验证首屏读取失败不误报空态。
