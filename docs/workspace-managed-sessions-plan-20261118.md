# 工作区受管会话与媒体创作接入

2026-11-18，用户已确认阶段 0–4 开始实施。此计划沿用当前媒体创作长任务，覆盖宿主通用会话和媒体扩展接入。

## 目标与边界

工作区负责创建、继续和管理会话。媒体创作台通过同一会话接口提供项目、选区、版本、修改提案和预览。模型连接沿用推理网关，能力调用沿用 CapabilityGateway，执行事实沿用 LocalRun、Workflow、Job 及其事件与产物引用。

宿主保存通用会话身份、运行时绑定和控制状态。媒体扩展保存 CreativePackage、角色、镜头、Take、Timeline、领域命令和修改校验。

## 阶段 0 基线

源码基线为 `fdfcb8de89ecca4699fad0d92733bfe17a3b0517`，工作区包含既有未提交修改。原始差异和文件哈希见长任务 `evidence/r833-session-foundation-baseline/host-baseline.json` 与 `existing-changes.patch`。以下“源码已有”表示实现路径存在，实机交互仍按阶段验收。

| 范围 | 已有入口 | 已确认的边界 | 后续增量 |
| --- | --- | --- | --- |
| 项目及目录 | [workspace_registry.rs](../src/workspace_registry.rs) | 稳定项目身份、目录角色与项目归属 | 会话固定实际目录及 checkout 引用 |
| 五来源历史 | [session_service](../src/session_service.rs)、[历史适配器](../src/session_history_sources.rs) | 分页、范围、来源状态、快照游标；四个公共只读能力 | 为历史与受管会话建立可追溯关联 |
| 原客户端继续 | [session_history_actions.rs](../src/session_history_actions.rs) | Claude Code、Codex 使用解析后的原生 ID 和目录启动原客户端 | 将原客户端启动与受管交互分别表达 |
| DSH 交互 | [builtin.rs](../src/runtime/builtin.rs)、[交互代理](../src/app/builtin_ai_proxy.rs) | 交互入口、代理、事件投影已存在；active adapter 固定 DSH | 提取可复用控制能力快照，保留原有交互 |
| 会话远程控制 | [builtin_ai_gateway.rs](../src/app/builtin_ai_gateway.rs) | 当前仅接受 himind.builtin；控制能力按探测值返回 | 运行时无关合同与适配器接线 |
| Codex 执行 | [codex.rs](../src/runtime/codex.rs)、[传输](../src/runtime/codex_transport.rs) | 受管 exec/resume、原生会话引用、结果与用量收据 | 长生命周期交互、创建与连续轮次控制 |
| ACP 执行 | [出站 ACP](../src/runtime/acp.rs) | 已有任务执行、权限响应和取消 | 按各客户端协议探测交互和恢复能力 |
| 入站 ACP | [acp.rs](../src/acp.rs) | HiMind 对外的服务端会话协议 | 与出站客户端适配分别维护 |
| 执行事实 | [LocalRunLedger](../src/store/local_runs.rs)、[核心合同](../src/agent_core_contracts.rs) | 运行、事件序号、租约、恢复、outbox | 消息去重、轮次关联和运行时重连对账 |
| 媒体修改 | [计划合同](../../himind-short-video/ui/src/utils/creative-change-plan.ts)、[AI 草稿](../../himind-short-video/plugins/com.himind.media-workbench/media-workbench/creative_ai_draft.go) | 已有计划、差异、版本检查和撤销；短剧应用按分区替换 | 对象级命令、选区上下文、共享会话结果 |

生产探测为 18181 / production / Agent 0.3.92。四个 `workspace.session.*` 历史能力可发现，`ai.text.generate` 与 `media.workbench.*` 返回零匹配。原媒体扩展 0.96.477 的激活登记仍在，目录 ownership 缺字段已在 R832 修复。媒体运行可用性单独记录，阶段 0 不据激活登记推导调用成功。

工程解析能力因当前仓库没有 `.himind/project.json` 返回缺清单错误。源码工作区使用已取得的写租约，工程目标和交付 Workflow 等到有实际解析结果后再绑定。

## 共享身份与控制合同

- 保留现有 `source:native_id` 历史身份和游标口径，受管会话关联原生来源与原生会话 ID。
- 项目、目录、会话、用户轮次、LocalRun 和制作 Job 使用各自稳定身份；关联由显式引用记录。
- 能力快照分别表示历史读取、原客户端启动和受管交互。创建、消息、事件、中断、原生恢复、审批、提问及产物按实际适配结果声明。
- 一个用户轮次可以关联多个运行或制作任务。会话关闭、轮次完成、后台任务完成、质量验收各有独立状态。
- 消息提交记录客户端请求 ID，事件保留稳定 ID 和顺序。恢复先核对已有运行与原生会话，再决定是否发送。
- 扩展提供资源引用、版本、选区和领域工具。宿主承载会话与通用控制；对象级修改由扩展校验及提交。

## 阶段与验收

| 阶段 | 交付 | 验收 |
| --- | --- | --- |
| 0 | 覆盖表、生产探测、既有改动快照、共享合同 | 来源与运行能力有分别可核对的证据，未验证项明确 |
| 1 | 复用宿主的受管会话接口，接通 DSH 与一个外部执行器 | 创建、两轮发送、事件、定向停止、支持的继续及异常分支 |
| 2 | 媒体创作台接入同一服务 | 工作区与创作台定位同一会话，选区/版本正确，对话与手工编辑可交替 |
| 3 | 消息投递、事件补载、任务关联和恢复 | 重复请求、忙碌输入、断线、重启、迟到停止均有可核对结果 |
| 4 | 更多执行器、worktree 管理、变更审查和文本交接 | 按适配器能力矩阵通过真实场景，保留原生来源和结果血缘 |

第一项代码增量提取已在 DSH 控制网关使用的能力快照合同，保持现有序列化行为，通过第二种运行时样例验证合同独立性。后续每项控制方法接入真实入口后再计入支持能力。

### 阶段 1 服务入口增量（R842）

共享 `session_service` 已增加四个能力；原有历史来源与读取能力保持原合同。

| 能力 | 输入 | 返回与边界 |
| --- | --- | --- |
| `workspace.session.managed.create` | 已存在的绝对 `workspace_root`，可选 `project_id` | 仅 DSH；项目必须与登记表实际归属一致；工作区须唯一匹配活跃控制通道。创建后返回持久化的独立 `managed:<uuid>`、原生 ID 与历史别名 |
| `workspace.session.managed.get` | `session_id` | 读取本机绑定；不存在时明确报错 |
| `workspace.session.managed.list` | 可选 `limit`、`cursor` | 默认 100、上限 200；cursor 为受限数字偏移；并发新增或更新时不保证跨页快照一致 |
| `workspace.session.managed.send` | `session_id`、`content` | 内容最多 32,000 字符，保留首尾空白；按保存的工作区与 DSH 原生 ID 投递，返回经校验的接受回执；回执不代表模型执行完成 |

创建和发送暂未实现持久化请求去重及跨运行时/本地数据库事务恢复。能力元数据维持 `idempotency=not_guaranteed`、`retryPolicy=never`；外部创建成功而本地登记失败时仍存在待对账窗口，不应自动重试。

本轮覆盖 loopback HTTP 协议、存储、工作区匹配、参数拒绝与 Schema 测试；尚未安装到生产，也未接入页面。真实 DSH 创建/多轮/停止/恢复、公开入口完整成功路径和外部执行器验收继续开放，A19/A20 不因这些夹具通过而关闭。

### 公开入口集成与会话控制（R844–R846）

R844 已从公开 `session_service::invoke` 经过真实登记表加载、加密的跨进程控制发现、cookie 认证 HTTP 和 SQLite，覆盖创建两个会话、分页查询、首会话两轮投递及第二会话独立投递。项目归属错误、重复或离线控制通道、错误回执均有拒绝证据；这些仍是协议夹具。

R846 增加两个只接受稳定 `session_id` 的入口，共用发送路径的持久绑定解析及工作区控制选择：

| 能力 | 风险 | 行为与边界 |
| --- | --- | --- |
| `workspace.session.managed.snapshot` | `read_only` | 从运行时列表解析目标原生会话报告的 `asOfSeq`，读取最多 200 条消息；缺目标序列时拒绝读取，不借用其他会话的位置。返回有限快照，不声明实时事件或完整历史 |
| `workspace.session.managed.interrupt` | `network_write` | 将停止请求发给绑定的 DSH 原生会话。回执表示请求被接受，不代表执行已停止；当前仅按会话定向，尚无按轮次的迟到停止保护 |

两者均拒绝不支持的 provider、缺工作区绑定、控制通道重复或离线及畸形回执。下一步需要将本地事件接入现有运行事实存储，并在 Independent 模式验证。现有 `BuiltinAiEventSync` 在控制面不可用时返回空观察器，不能据 Dashboard 同步代码推导本地受管事件已可用。

### 本地事件记录与续读（R848）

LocalRun SQLite schema v4 在原数据库增加 `managed_session_events`，保存已登记会话的运行时观察，不制造 LocalRun。运行时来源、原生会话及稳定事件 ID 用于定位和去重；相同 ID 的不同内容拒绝。数据库事务分配每会话持久递增序号，原提供方序列和时间单独保留，缺失时不伪造。

新增 `workspace.session.managed.events`：输入稳定 `session_id`、可选 `cursor` 和 `limit`，每页默认100、最多200。返回 `events`、绑定该会话的续读 `cursor` 与 `has_more`。空页保留当前位置，追加后可继续读取；不依赖运行时在线。

`BuiltinAiEventSync` 的本地观察器现已在 Independent 模式运行，同时保留可选 Dashboard 上传。只保存现有 DSH 安全投影中的可见内容、工具标签、审批/提问标识；不保存原始帧或工具参数。未绑定会话返回未登记结果，不自动创建绑定。迁移、并发序号、去重冲突、跨页续读、离线读取及观察器重建后的稳定事件去重已有本地测试。

边界仍开放：观察器依赖真实浏览器 WebSocket 流量，没有独立订阅；旧事件未自动回填；会话绑定前事件不保留；本地写入失败目前记录日志，没有持久重试与缺口修复；审批/提问重放的轮次对账、真实运行关联、迟到停止保护与真实 DSH 验收尚未完成。

### 被动历史补读与对账（R850–R852）

已核对本机安装的 DSH `0.2.2-rc.1.himind.1` 公开 Schema 和实现：`session/follow` 打开快照后跟随事件；`session/observeEvent` 只有就绪及后续事件，ready 不证明会话存在；`session/events` 返回固定 `cursor` 下的历史页，使用排他 `beforeSeq` 向前翻页。当前 follow 严格请求 Schema 没有客户端续读游标字段，不据方法描述猜测恢复参数。

新增 `workspace.session.managed.reconcile`，输入已有稳定 `session_id`，风险为 `local_write`。通过既有工作区控制选择和 cookie 认证被动调用 `session/events`，不发送 prompt、不激活会话。第一页固定提供方日志位置，后续固定 `throughSeq`，校验分页严格递减、页内序号递增及日志位置一致；所有页面校验完成后从最旧事件重建安全投影，再用既有稳定事件 ID 去重落盘。可补录绑定前事件和此前本地写入失败后仍在提供方历史中的事件，不创建虚构 LocalRun。

每页最多200条消息预算、响应最多2 MiB；每次最多16页、10,000条原始事件和16 MiB响应总量。超预算、缺字段、重复或逆序事件、重叠分页、日志位置变化和离线均明确失败，不返回完整成功。`through_sequence` 是提供方位置，与本地 arrival-order 游标分开。`projected_events` 包含已存在的去重记录，并非新增计数。读取失败前不落盘；写入失败可能留下已提交前缀，整次重试用稳定事件 ID 去重。相同事件 ID 内容冲突仍报错，不覆盖已有记录。

本轮没有自动后台订阅、持久提供方续读检查点或保留清理策略；每次补读从历史尾部回溯至开头，因此超出本次预算的长会话会失败，不能宣称已支持任意长度恢复。恢复范围限于可持久化安全投影，cursorless assistant stream、审批/提问的待响应状态、原始推理或工具参数不由历史补读还原。协议夹具不替代真实 DSH 或页面验收，A19/A20继续开放。

### 后续实施顺序（更新）

先完成事件独立订阅/补载与轮次关联，再补请求持久去重、创建异常对账及迟到停止保护；这些基本可靠性进入阶段1收尾，阶段3继续做完整恢复加固。随后交付工作区页面与首个外部执行器、媒体创作台接入、更多执行器/worktree/审查。新宿主能力的真实验收须在合法候选安装后进行，当前本地构建不替代生产验收。

## 验证与运行

Rust 使用仓库受管构建环境，进程内测试采用 `--test-threads=1`。纯合同迁移验证输入兼容和输出等价。涉及界面或可见状态时构建对应产物，在生产实例验证入口、正常路径及空态或错误态，记录实例身份和截图。

首阶段按 Windows 本机、Independent 模式规划。生产实例的安装替换和启停沿用用户授权边界。工期在首条纵向链路验证后按实际增量建立。

### 独立事件、请求恢复及 Codex 接入（R854–R869）

DSH 已增加宿主独立订阅、断线补读与持久源检查点；安全事件与检查点在 LocalRun 同一事务更新。请求 ID、指纹、投递状态与回执持久化，不确定请求先对账，已确认外部创建只补本地登记。DSH 原生 cancel 不支持原子轮次条件，带 expected_turn_id 时明确拒绝。

personal.codex 使用已验证版本的 app-server stdio，通过受保护的跨进程工作区控制器复用原生线程。当前提供文字建议，禁用会话工具及插件，不写用户全局配置。创建、恢复、快照、实时安全投影、原生 threadId+turnId 中断已接共享服务；不支持的审批/提问/产物控制保持关闭。

工作区增加“对话”页签。managed.list 可按 project_id/include_children/workspace_root 查询，保留 sessions 字段并新增 summaries；标题只来自安全用户消息。桌面使用同一能力网关，消息投递前保存客户端请求 ID，未知结果不重发。send 接受回执增加 provider_request_id 与可用的原生 turn_id，便于关联已落地消息。

R866跨进程夹具56项、R868服务57项及5个UI夹具场景通过；完整最终候选与真实production验收尚待执行。当前源码支持不等于已安装支持，A19/A20仍开放。
