# P0 Spinner 定时协作试点准入复核

日期：2026-11-21，Asia/Shanghai。卡片：`P0-R23-PILOT-ADMISSION`。现场只读观察窗口：06:55–06:59 +08:00。

## 结论

当前 **不准入新的规划请求、执行或无人值守验收**。已有 schedule、occurrence 和 Mission，必须沿用现有身份；不能重新建立试点来绕过旧回执。最重要的前置项是对账既有 Codex 规划投递，其原始回执明确表示业务完成状态未知。`plan_revision=0` 和零任务不等于从未投递。

本卡只调用已核对 `risk_level=read_only` 的生产能力和本地只读命令，未创建、触发、tick、修改、确认、启用计划，未生成计划，未调用真实推理，未写入原工作区，未构建或部署。本文是准入记录，不是 spinner 任务的完成证据。

## 证据层级与生产身份

| 层级 | 本次能证明的事实 | 不能据此推断 |
| --- | --- | --- |
| 当前生产只读 | 18181 的实际 schedule、occurrence、Mission、assignment、events、registry、lease 和授权状态 | 试点已实际写代码、运行检查或产生结果 |
| 历史生产原件 | r060 的创建、分工和规划失败/不确定回执 | 新恢复代码已经安装，或旧投递可以安全重发 |
| 当前源码 | 主控正在完善完成发布、checkpoint、宿主准入和通知恢复 | 同一 occurrence 的生产恢复通过 |
| 历史 fixture/定向回归 | 对特定输入的防重、恢复和隔离行为 | 无人在电脑旁的真实定时协作闭环 |

生产 health：0.3.93，`channel=local`，嵌入 commit `2853860`，`profile=production`，independent，本地服务正常。Dashboard disabled/not applicable 不作为故障。`127.0.0.1:18181` 实测监听 PID **41948**，其程序为 `C:\Users\mrma6\AppData\Local\HiMindAgent\versions\0.3.93\himind-agent.exe`，SHA-256 **`97118CED0867AE50DB9CBEF84AF5C46CCD6465C2010B29247F076B0CC1E88698`**。另有 0.3.92 stdio MCP companion PID 52836，不应误认为 18181 的宿主。

版本号和短 commit 不能证明此 EXE 包含当前 dirty worktree 的新恢复代码；后续部署必须由主控按验证 manifest、源码清单、四 EXE 哈希和安装版冒烟另行证明。

## 唯一试点身份：继续现有 Mission

| 对象 | 当前事实 |
| --- | --- |
| Schedule | `schedule-extension-build-animation`，名称“扩展构建反馈优化”，mission 类型 |
| 调度状态 | `enabled=false`，cron `0 9 * * *`，`approval_policy=human_confirm` |
| 原工作区 | `wsp-1795004413519-9b6b1566` |
| 项目 | `prj-1795004413519-8af5cde8`，registry 展示名“A19真实推理验收” |
| 工作区根 | `C:/Users/mrma6/Documents/HiMindExtensions/HiMind-Agent` |
| 最新 occurrence | `schedule:manual:spinner-pilot-r060-20261120-1108`，manual，status `created` |
| 对应 Mission | **`mission_1795144311112_4505af49`**，当前 `planned` |
| 更早 occurrence | `schedule:manual:spinner-pilot-r054-20261120`，failed，缺 quality-engineer，没有创建 Mission |
| 预授权 | `schedule.mission.authorization.get` 返回 `null` |

`schedule.occurrences` 返回这两条且 `next_before=null`。没有观察到自动调度成功 occurrence。disabled 计划仍有 `next_run_at` 字段，不能据此判作启用。

历史 r035 渲染脚本提议的另一 schedule ID `pilot-extension-build-feedback-20261120` 已过时，**不得执行该脚本或创建第二个试点**。r054 的失败也不得作为重新创建的理由。

## Mission 当前配置和未完成门槛

`mission.get`：`permission_mode=workspace_write`、`adjustment_mode=confirm_changes`，`read_scope=[]`、`write_scope=[]`、`plan_revision=0`、`plan_sha256=""`、`proposed_tasks=[]`、`tasks=[]`、`confirmation=null`、`budget=null`。这不是已确认的写入授权或可执行计划。

事件补读从 sequence 0 返回 cursor 2、`requires_snapshot=false`，只有 `mission_handoff_received` 和 `mission_roles_assigned`。没有持久化的计划、确认、实现或验证事件；同时，旧规划请求已有不确定回执，不能用事件缺失推断从未原生投递。

冻结工作流为 `com.himind.workflow.team-2555c6e1c92fd24a8b6841daca8af7095b19967cb79fb4c8d17d1181f078889a@1.0.0`，SHA-256 `25540136aa99c206e6c1d44f32697ec5738f79257f19d32140c3a272cfbeaa69`，entrypoint `start`。现有工作流有两个必需角色，没有 designer 角色。

| 角色 | 固定专家与内容 digest | 执行器/模型 | 技能 |
| --- | --- | --- | --- |
| implementer | `com.himind.expert.software-engineer@1.0.0`；`sha256:918bd9b650e7774af29d527bf2e1d1872eeabb8df313e93cc8c2f2f015926ae4` | `personal.codex` / `cli:codex:gpt-6.1-sol`；service_id 空 | 无固定 skill |
| reviewer | `com.himind.expert.quality-engineer@1.0.0`；`sha256:ab03268d063acacfc05331bd7a3bbe4ba66f2beda2dab084760016cd849dbe32` | `personal.codex` / `cli:codex:gpt-6.1-sol`；service_id 空 | `quality-verification@1.0.0`；`sha256:ce20ae1d0d17be0323b39de88e88ee2aa040e6231f60795ef847a8e73f751185` |

`mission.assignment.options` 当前两角色 `available`，上述固定版本可用。该冻结工作流列出 personal.codex 和 personal.github-copilot；未列出 Harness/Claude。这是目录可用性，不是本次真实推理成功。生产 activation 只读列表另可见 software-engineer 1.0.0 active，包 SHA `163716466b074cd48d9b98d3521df56181ea01503dc91a6439441d17044608ca`；包 SHA 与专家内容 digest 含义不同，不要求字符串相等。

r035 曾提议 designer/implementer/reviewer 三角色、software-engineer 2.0.0；这与当前已冻结两角色不同。不得自动升级专家、暗中增加角色或把历史提案写成当前配置。若试点确需变更，应明确变更计划并重新固定对应输入。

## 已存在的不确定规划回执：必须先对账

历史原件位于长任务目录 `C:\Users\mrma6\Documents\HiMindExtensions\.himind\long-tasks\20261119-conversation-mission-dsh-maturity\evidence\r060-pilot-mission\`：

- `mission-plan-request.json`：原 `mission.plan.generate` 针对本 Mission、revision 0，旧请求没有 `request_id`。
- `mission-plan-generate-retry-error.json`：2026-11-20 11:24:10 +08:00 的 retry 返回 HTTP 400。
- `mission-plan-curl-response.txt`：真实正文为 `Codex receipt recovered; prior business completion is unknown; refusing duplicate provider execution`。
- `mission-get-after-generate.json` / `mission-events-list-after-generate.json`：当时仍没有可审阅计划。

源码 `src/app/mission_commands.rs::mission_plan_run_id` 保留旧请求的 run ID 形式。此请求对应待对账标识为 **`mission-plan-mission_1795144311112_4505af49-0`**。下一步只读定位 local_runs、事件、原生 session/thread 和真实 completion 输出；有完整可验证输出才评估恢复，缺失或不完整则保留未知状态并转明确人工接管。**不能通过新 request_id、新 Mission、新 occurrence、resume 或再推理规避防重护栏。**

r062 的 request_id 与格式跟进回归是源码/测试证据，未证明旧生产 run 业务已完成，也不是对旧未知投递的授权。本文之后的对账只写到受管证据目录，避免与主控 candidate 输入冻结竞争。

## 项目解析、工作区和 dirty 基线

| 位置 | HEAD / 分支 | 本卡观察时 dirty |
| --- | --- | --- |
| 真实试点源仓 | `073e5d7fcf69c1bb0bbd7de269098e696ab67ec9`，main | 208 路径：暂存 0、未暂存 119、新增 89 |
| 当前实施 worktree | `28538607975e71401ff3ea3d41c3f756009e1e1f`，detached | 257 路径：暂存 0、未暂存 144、新增 113 |

这是本卡快照，不是实时锁或可复用构建身份。两位置并不相同，不能把本 worktree 的 UI 或恢复改动假定已存在于真实试点源仓。不得 reset、clean、stash、覆盖或回退既有 dirty。

`workspace.registry.resolve` 对原工作区精确匹配原项目/工作区 ID，warnings 为空；其 `writable=false` 是 registry/capability 投影，本卡没有执行 OS 写入探针。`engineering.workspace.lease.list` 当时为 `[]`，不代表后续自动拥有租约。

`engineering.project.resolve` 当前失败，原因是原工作区 `.himind/project.json` 不存在。registry 已解析不等于 engineering Project/Target/Environment 合同完整。主控应先确认此纵向链路是否依赖该工程清单；如需要，用受控方式补足/解析正确目标后再继续，不应跳过解析直接写原工作区。

当前 source 已有 `BusyIndicator.tsx`，使用 LoaderCircle；`frontend/styles.css` 有 `.busy-indicator { animation: spin .8s linear infinite; }`，同时存在全局 `prefers-reduced-motion` 规则将动画压缩到 `.01ms` 和 1 次。`ExtensionDevelopmentPage.tsx` 的构建按钮已有 BusyIndicator。以上只是源码线索，**尚未诊断用户看到的卡顿根因，也未验证当前安装版动画**。

## 最小可审阅试点范围

沿用用户指定的“agent 仓库构建扩展时动画反馈优化”，先查真实 ExtensionDevelopment 构建入口、BusyIndicator、样式覆盖及构建事件时序；范围优先局限于真实反馈路径。不得为了产出 diff 预设一定要改 CSS，先证明静止/卡顿的触发条件。主控新恢复代码、试点功能改动和用户原 dirty 应有可区分的来源。

可审阅计划应明确：

1. 对当前生产同场景录制/采样：点击构建立即进入忙碌，长操作持续给出可辨认反馈；按钮忙碌状态、阶段文本和终态一致。
2. 成功、受控失败和一次明确重试都可识别；不能静止 spinner 冒充进展，不能通过无证据自动重复真实构建/模型写入掩盖失败。
3. 检查主线程阻塞与状态刷新，验证交互仍响应；减少动态效果时保留清楚的文本/阶段语义，并明确用户期望与项目规范，不能仅凭组件注释决定系统动效策略。
4. 实现与复核是独立执行/回执，固定两个角色、实际执行器、模型、范围、required_checks、预算和终止条件。
5. 在独立 candidate/worktree 获取 lease 后写入，冻结原 source commit 与 dirty 摘要；不自动回写用户主仓，结果以真实 diff/检查点供审阅。
6. 类型检查、相关组件/浏览器与真实安装版同场景证据全部绑定本 occurrence/Mission；输出检查结果、checkpoint、diff、Artifact/backlink 和通知回执，不以 fixture 截图代替真实生产结果。

## 准入顺序和关闭条件

| 门槛 | 当前状态 | 最小下一步 / 所有者 |
| --- | --- | --- |
| 旧规划回执对账 | 阻断：未知业务完成 | 本卡只读继续查旧 run 和原生输出；证据不足就人工接管，禁止重发 |
| 新恢复守卫验证与安装 | 主控实施中，本文未验当前制品 | 主控完成定向回归、集成和要求的 candidate；按 manifest 部署同一产物并验真实安装版 |
| 工程目标与原 dirty | registry 精确，engineering manifest 缺失 | 主控明确 Project/Target/Environment、原 source 身份与隔离来源 |
| Worktree / lease | 当前未观察到有效 lease | 真实执行前建立隔离 worktree 和绑定该 Mission 的租约；不直接写原仓 |
| 可审阅计划 | revision 0，计划空 | 在旧回执获得确定结论后，走受支持的明确恢复/人工接管路径产出具体计划 |
| 首次任务确认 | confirmation null，human_confirm | 用户通过该任务的具体计划确认；全局“完全放行”不替代此门槛 |
| 无人值守定时授权 | authorization null，schedule disabled | 不自动启用；确认模板和冻结边界后另行建立受限调度授权 |
| 同一 occurrence 的真实纵向验收 | 未发生 | schedule→解析→隔离/lease→真实执行器→事件→检查→checkpoint→diff/Artifact→通知及中断恢复，保留同一身份原件 |

本卡可以关闭的是“当前试点准入事实与安全下一步已明确”，不是 P0 试点或 ChatGPT/Codex UI 对齐。三条既有启用 workflow 计划不在此卡修改范围。当前没有自动定时成功、真实 spinner 修改、测试、检查点或生产 Artifact 通知可用于关闭用户的 P0 完成条件。

## 本卡验证

文档变更按 `docs/validation-policy.md` 的说明文件规则检查差异、空白和路径；没有运行 Cargo/npm、candidate 或安装验收。生产读取均先核对实际能力风险合同。继续的只读对账证据目录：`E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/pilot-reconciliation/`。
