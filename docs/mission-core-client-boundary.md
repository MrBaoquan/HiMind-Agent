# Mission 核心与客户端职责边界

生效：2026-11-22。依据用户确认的统一实现策略；适用于调度侧与个人微信 IM 合流。现有验证入口仍为 [验证策略](validation-policy.md)，本约定不改变生产切换授权。

HiMind Agent 的现有 Mission 详情页是协作任务的主交互入口。ChatGPT、Claude 等客户端通过共享能力桥接到同一 Mission 及其正式结果。协调对话、动态调整和首轮定时任务回链的验收顺序见 [ADR-0037](adr/0037-himind-primary-mission-workbench.md)。

## 2026-11-23 执行器职责补充

用户已确认 [原生执行器与定时 Mission 契约](native-executor-mission-contract.md)：DSH、Codex、Claude Code、OpenCode 同层作为原生执行器，接收目标、工作区、权限模式及验收要求，自行使用原生工具开发和测试。HiMind 继续唯一持有编排、运行记录、工作区租约、结果发布和通知；持有任务状态不意味着必须代替执行器逐条应用文件补丁。

完全访问是正式可选模式，按执行器原生语义实现，不得被定时入口静默收窄为只读或精确文件补丁。新计划在用户已批准且可持久复用的工作区和权限策略内自主执行；未知回执对账、停止和唯一结果归属仍保留。旧 sparse-edits、逐文件确认、仅 diff 检查及旧 r060 恢复约束属于历史实现边界，不能当作新通用定时开发的目标架构。本补充不声称新路径已经实现或通过安装版验收。

## 单写归属

| 范围 | 唯一 owner | 文件/接口归属 |
| --- | --- | --- |
| 执行尝试、未知回执对账、停止、恢复 | 通用 Mission 核心 | `app/mission_dispatch`、`mission`、WorkflowRunner、LocalRun 核心尝试及执行器适配；IM 不能重建同一工作的第二执行引擎。 |
| 工作区、候选和写租约 | 通用 Mission 核心 | workspace lease、candidate、冻结计划/路径和实际 run/step/attempt；消息中的路径或 JSON 不是写授权。 |
| 检查、checkpoint、diff、Artifact 和正式结果 | 通用 Mission 核心 | `mission/completion`、development checkpoint、宿主验证和结果引用；只发布来自同一运行的证据。 |
| occurrence → Mission 关联 | 通用调度/Mission 核心 | 稳定 occurrence、幂等键、冻结目标、关联回执；preauthorized 恢复只恢复原关联，不自动重派。 |
| 通用终态、notification intent/receipt | 通用调度/Mission 核心 | 规范 Mission 终态事件、canonical result、持久发布及通道无关的通知意图、领取和回执；包括现有 webhook 幂等边界，不把传输 ACK 当实际送达。 |
| 配对、发送者身份、授权消息路由、订阅 | 微信 IM | 个人配对、本人验证、scope/修订/撤销/过期、消息授权；不可授予超出核心计划的执行权限。 |
| 微信传输和 channel outbox | 微信 IM | 平台消息 ID、分片、发送预留、unknown/实收、通道入站/出站；只消费共享正式结果，不写第二份 canonical result。 |

同一个 SQLite 文件可有不同模块负责的表，不代表 owner 合并。通用 LocalRun 迁移仍由核心统一集成；微信保留通道表语义。任何跨 owner 修改须在独立集成候选评审，不覆盖任一原工作树的在途内容。

上述 notification intent/receipt 是核心职责合同，不代表 R44 三提交已完成统一发布引擎。IM 消费同一稳定结果/通知引用后负责本人订阅、route、channel outbox 和 provider delivery receipt/unknown 对账；不创建第二份 Mission 执行状态或 canonical result。只有稳定 result/notification ID 与 receipt 合同冻结后，才在隔离候选联合验证结果消费和送达。

## 普通 IM 会话与外置执行器

普通 IM 会话及工作区/Execution Provider 绑定可以独立于 Mission。创建时固定通道与用户身份、个人/组织范围、授权工作区、执行 Provider 和原生 session；切换 Provider 或工作区必须显式，不能借恢复悄悄新建或重派。

当前微信 ChatOnly 使用外置官方 DeepSeek Harness ACP（`acp.deepseek-harness`），不是待退役的 HiMind 内置 DSH 产品入口。当前缺口是按会话选择多个外置 Provider 并持久绑定、路由，不是没有外置 Provider，也不是要求恢复内置入口。该缺口不在 R44 三提交范围。

两边独立推进：IM 负责普通受管会话及多 Provider/权限验收；Mission 继续 Codex HostLaunch、真实执行与恢复，不以 IM 普通会话完成为前提。本职责约定不扩大既有执行、重派或生产切换授权。

## 事实、发布与通道投影

1. `MissionStore` 的 Mission 状态及匹配的原始终态事件是任务状态事实。子任务失败、等待或一次派发失败不能代替 Mission 终态。终态事件的 ID/原始 `occurred_at` 不得在补读时重新生成；另记 reconciliation 观察时间。
2. occurrence 的关联和结果发布由共享调度持久化。R063 的 `scheduled_mission_terminal` 应作为**核心所有的终态投影**合流，与 Mission + occurrence 精确绑定；微信不得在自己的队列里重新计算一份 canonical terminal。已发布结果的引用指向共享持久结果，而不是微信消息或通知回执。
3. `completed` 状态本身不证明检查点、diff 和 Artifact 已发布。`publication_pending`、`unavailable` 和 `available` 必须保留区别；准备记录、空 artifacts、未验证 diff 不能变成可交付成功。
4. 微信可以持久缓存 source terminal/result ID 和结果摘要用于出站去重，但它们是消费投影。未知送达只对账已预留的同一条通道尝试；不能因此调用 Mission 重试、创建新 session 或自动重发旧 prompt。

## API、身份和授权

| 接口/记录 | 当前状态 | 合同 |
| --- | --- | --- |
| `mission.get`、`mission.events.list` | 已有本机能力 | 读取同一 Mission 的状态/事件；不等价于正式结果已经发布。保持现有 Gateway/MCP 权限。 |
| `mission.result.resolve` / `mission_result_refs.v1` | 共享源码和本地提交 `c0b947c2` 已实现；R063 有兼容增量 | 请求严格包含 `project_id`、`mission_id`、`occurrence_id`；错配/多余参数拒绝或不可用。只读 snapshot；不创建目录/迁移/恢复/发布，不读取任意文件。`available` 只返回已提交且身份一致的 checkpoint/diff/checks/Artifact 引用。 |
| `scheduled_mission_result.v1` | 现有成功发布合同 | 只证明其明确包含的成功结果；不得虚构失败/取消的产物。跨工作区/候选/检查摘要冲突保持不可用。 |
| 核心终态事件/投影与发布扫描 | R062/R063 有隔离实现，尚未合流 | 保留 `(occurrence_id, mission_id, original terminal_event_id, original occurred_at)`；发布补读使用同一身份。冻结扫描上界并循环补扫未发布旧 occurrence，避免持续新增导致饥饿。最终消费接线仍待集成验证。 |
| 微信 channel outbox | 微信所有 | 去重至少绑定订阅修订 + occurrence + 规范终态/发布身份 + part。先持久预留/终结拒绝再推进消费；撤销/过期/换代仍需在实际发送前校验。 |

项目 ID 是归属约束，不是权限令牌。结果 API 当前是本机 Gateway/MCP 读权限，不能被表述为面向任意远程微信用户的授权 API。微信 adapter 必须先验证本人、配对、订阅和项目/目录授权，再调用核心；核心执行仍验证原计划、Mission claim、工作区写租约和实际 WorkflowStepAttempt。通道不能通过修改 result 查询、outbox 或 status 字段获得执行权限。

在共享发布扫描接口和授权 adapter 实际接线前，不宣称存在已完成的通用远程推送 API。新接口如需增加，仍由核心实现事实读取，微信只实现授权与通道映射。

## R062/R063/R064 现状与合流分配

只读核对来源：微信任务 `20261121-agent-native-im-weixin/evidence/`。2026-11-22 核验 R062 五个、R063 八个 source-receipt 路径，实际隔离源摘要全部匹配。历史检查不算本轮重跑或生产验证。

| 现有工作 | 接续分配 |
| --- | --- |
| R062 `terminal.rs`、分页/唯一性及迁移回归 | 归共享核心评审并吸收，不保留微信独立终态生产者。来源 `r062-terminal-result/source-receipt.json`，patch SHA-256 `1e112e9d7c6422c21675337af31439967a5a1099113456cdce4f0ef4132b73ff`。 |
| R063 `result_refs` 只读事务、可选 terminal 表、原事件时间戳 | 归共享核心 reader/API；保留 R44 legacy occurrence/result_json 读兼容。来源 `r063-result-reference/source-receipt.json`，patch SHA-256 `ddd5129b5a5913c3fd5e13547be8fec24c8d499a740ea25e4a2f3cccee353d7f`。不能对已带此增量的候选重复应用旧 c0b947 补丁。 |
| R063 `mission-preparation` | 明确未合流、编译失败、无最终源码/测试收据。交回核心整合，不能把 `scheduled_mission_prepared.v1` / pending / 空产物当正式发布；临时 scheduler/tuple 兼容改动不直接移植。 |
| R064 `preauth-replay` | 明确未合流、定向测试未完成、无最终 patch/receipt。归核心 occurrence→Mission 恢复；冻结授权 + 原 Mission 的只读 handoff replay，不新增执行。 |
| R064 `candidate-handoff-recovery` | 只有 stage 清单，不证明验收通过；核心在明确输入身份后评审。微信停止扩展同类核心 engine，继续其通道 adapter。 |

R062/R063 的 schema/table 必须进入同一 occurrence 数据库的兼容迁移，不另建同名副本库；保留旧记录和原事件身份，不用 reconciliation 时间覆写原时间。不固定新的 LocalRun 迁移号：R44 v8、历史 R037 v14、微信在途 v17、R061 候选 v20 已各有来源；最终集成候选从下一未用编号分配，副本升级后重开两次核验。

## 集成门禁

- 在独立候选合流，保留两边 dirty changes；基于精确源码/锁文件/制品身份记录实际和复用检查。
- 同一 occurrence 与 Mission 只有一份规范终态，成功、失败和取消均可追溯同一原事件；并发、重复扫描和重启不生成新事件身份。
- 微信只消费 `available` 的正式结果引用；pending/冲突不能伪装成功产物。旧 occurrence 延迟发布、至少 33 条跨页仍能被发现。
- 账本副本迁移保持授权、绑定、inbox/outbox、接收 fence、租约和运行序列；未知执行回执不重执行，未知微信回执不重发。
- 合并安装版补验 R037 手机两轮/桌面同会话/跨重启续接，及真实自然定时任务、唯一执行、checkpoint/diff/checks/Artifact 回链和实际送达。
- 新生产制品仍走现有授权、安全窗口、同制品安装和回退流程。本约定及源码/fixture 检查不授予生产切换权限。
