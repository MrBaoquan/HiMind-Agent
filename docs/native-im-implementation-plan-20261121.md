# Agent 原生 IM 实施计划：微信首发、通道可扩展、工作台可选

日期：2026-11-21。用户已确认启动，团队正实现个人微信的首条链路。

架构依据：[ADR-0036](adr/0036-native-im-channels-and-optional-workbench-integration.md)。
验收依据：[A01–A21 场景](native-im-acceptance-scenarios-20261121.md)。
本文件描述目标合同和实施落点，不声称下列新模块、能力 ID 或微信接入已经存在。

## 1. 交付目标与环境

- 私人电脑：不部署 Dashboard、不登录组织账号，个人微信单聊可使用本人 Agent，连续对话、接续桌面会话、执行受控任务并接收结果。
- 办公电脑：保留工作台与钉钉的组织入口；以明确身份和 ID 映射对接 Agent，不把个人微信改造成组织控制面。
- 通用架构：第二个测试通道通过相同注册、消息、身份和投递合同接入；不修改会话、Mission 或执行器的业务语义。
- 当前个人 IM 已接入本人单聊 ChatOnly，并通过外置官方 DeepSeek Harness ACP Provider（`acp.deepseek-harness`）执行；这不是旧内置 DSH 对话入口／运行时。旧入口退役不意味着外置 ACP 缺失或应删除。
- 当前缺口是 ChatOnly 的执行 Provider 固定为外置 DeepSeek Harness，尚不能按 IM 会话选择并固定 Codex、Claude Code、外置 DeepSeek Harness 等执行 Provider。新增 A21 验收此选择、会话回执、桌面接续、权限边界和真实能力差异。
- IM Channel Provider（如 `weixin`）负责消息传输；Execution Provider（如 `acp.deepseek-harness`）负责受管会话执行，两类注册与能力合同互不替代。

## 2. 源码基线与依赖

立项 HEAD 为 `073e5d7fcf69c1bb0bbd7de269098e696ab67ec9`，已记录 208 个既有脏路径（207 个文件哈希、1 个既有缺失路径）；不是干净分支，也不等同于当前安装版。
原始状态、文件哈希和 ADR 索引备份在工作区长任务的 `evidence/r000-contract/`。实施前重新核对动态基线、正在运行的任务和文件所有权。

| 现有基础 | 本任务如何复用／约束 |
| --- | --- |
| `src/agent_core_contracts.rs` | 本地主体、委托身份和统一请求；新增通用通道引用须有版本及兼容方案，不直接破坏严格 v1 Schema |
| `src/session_service.rs`、`src/session_service/requests.rs` | 会话、原生绑定及持久回执；未知送达先对账，不重发 |
| `src/store/local_runs/` | 请求、事件、运行与恢复；新通道记录通过现有正式迁移入口增加 |
| `src/mission/`、`src/app/mission_dispatch.rs` | 长任务、权限、候选、检查和结果；不增加 IM 专用任务引擎 |
| `src/scheduler.rs`、`src/scheduler/` | 复用 occurrence 与 Mission 关联；不增加通道专属定时器 |
| `src/store/connector_credentials.rs`、`connector_state.rs` | 凭据句柄与状态；补实例归属和迁移，组织策略不可按全局类型误撤销个人凭据 |
| `src/app/connector_policy.rs` | 验证组织连接和管理范围，保留既有组织拒绝与本地撤销 |
| `src/notification_channels.rs` | 复用脱敏、失败不影响执行的原则；不把原有只出不进配置当成双向会话存储 |
| `docs/business-integration-protocol.md` | 工作台保持可选 Provider，组织业务事实与本地执行事实分别归属 |

既有协作可靠性长任务继续拥有它的试点、计划、occurrence 和 Mission；本任务不修改其状态、不重发其请求、不复用其未完成项作为微信通过证据。

### 2.1 Mission 与 IM 的结果和通知所有权

- Mission 是 Mission 执行、恢复、工作区写租约、checkpoint／验证、occurrence→Mission 关联、terminal/result publication 与通用通知 intent／幂等回执的唯一所有者。一个 occurrence 的最终结果和通用通知只能由 Mission 发布一次；发布失败留在 pending／needs-attention，不重新执行 Mission。
- IM 是通道消费端：只通过 Mission 冻结并发布的只读结果引用及通用通知引用取数，不读取任意产物路径、不写 Mission 结果投影，也不维护第二份 Mission 通知状态机。`mission.result.resolve` 是只读结果 API 候选；正式接线前由 Mission owner 冻结版本化身份与发布可见性合同。
- Mission 通用通知使用稳定 notification ID，不包含微信 endpoint、账号或通道回执。Mission receipt 只证明通用通知 intent 的持久化／发布状态，不证明微信送达。
- IM 根据配对主体、sender、owner scope、订阅、endpoint 与 route generation 重验发送授权；以 notification ID + endpoint generation 唯一预留通道 delivery outbox，并记录 provider request/receipt（accepted／rejected／unknown）。平台 unknown 仅对账原请求，不盲重发、不重新运行 Mission；平台回执不覆盖 Mission receipt。
- 集成次序：Mission owner 先确定 canonical result projection、只读查询和通用通知 ID／receipt；然后 IM 只接订阅授权、结果读取、通道 outbox 与 provider 回执对账。在 Mission 合同未冻结前，IM consumer 保持阻塞，旧隔离 preparation overlay 不迁入累计候选。

## 3. 目标模块与合同

建议新增宿主 `channels` 模块，按 registry、supervisor、ingress、bindings、delivery、rendering 分层；准确文件布局在 M1 冻结。传输实现作为官方受管理适配器交付。

### 3.1 稳定对象

| 对象 | 必须固定的信息与边界 |
| --- | --- |
| ChannelProviderDefinition | 稳定字符串 ID、传输实现版本、宿主协议兼容范围、配置 Schema、通道能力声明；平台不是核心枚举分支 |
| ExecutionProviderDefinition | 稳定执行 Provider ID、运行时／协议版本、可用性、会话绑定要求及 truthful capability 声明；与 ChannelProviderDefinition 分开注册 |
| ChannelInstance | 实例 ID、安装身份、Provider、平台账号引用、配置 generation、管理归属、凭据句柄和运行状态 |
| PrincipalBinding | 实例、外部发送者、本地主体、可用操作／工作区、绑定 revision、有效期和撤销状态；由宿主验证 |
| EndpointBinding | 实例、外部会话／话题、发送者、个人或组织上下文、受管会话和可选活动 Mission；显式切换，不自动合并 |
| InboundRecord | 平台稳定事件 ID、实例、类型、引用、附件句柄、接收序号及去重键；不得仅按正文 hash 去重 |
| AdmittedRequest | 原有 request ID，加绑定 revision、工作区、可选 workbench connection、回复目标及授权摘要 |
| DeliveryRecord | 应用事件／结果引用、目标实例、接收者、消息 part 序号、尝试、平台回执及 unknown 状态；独立于执行 |
| PendingActionBinding | 实际审批／提问／任务 revision／原生 turn、允许操作者、过期时间、单次消费和原决定入口 |
| PersonalChatExecutionBinding | 受管 ChatOnly session、冻结的执行 Provider ID／版本、原生 session receipt 和会话能力快照；后续 turn 不能静默改派 |

实例的管理归属为个人或明确的工作台连接；不为个人 IM 伪造 Dashboard 用户或 Agent 注册身份。
请求提交时冻结上下文引用，执行及出站时重新检查权限、撤销和外发策略；冻结并不绕过后续拒绝。

### 3.2 适配器与宿主边界

- 适配器提供发现信息、交互配置／扫码状态、启动、停止、健康、入站事件、出站提交及回执；数据面和控制面有版本协商。
- 宿主拥有实例租约、单接收者、配置 generation、凭据 broker、绑定、数据库、授权、会话／任务调用、订阅和对账。
- 不要求所有 Provider 支持 Webhook；允许长轮询、WebSocket、Stream 或回调。适配器子进程使用受管理本机 IPC，不能为此开放任意远程 Shell。
- 首版为官方受信适配器；不默认开放任意第三方常驻代码。普通插件 invoke 不足以承载长连接时，先增加服务生命周期合同。
- 能力声明涵盖私聊／群／话题、文本和附件、按钮、编辑、流式、主动发送条件、长度／大小／速率及回执能力；未知能力不可乐观启用。
- 适配器只提出外部身份和事件；本地主体、组织身份、权限与执行器选择由宿主解析，不信任外部消息中的同名字段。
- 不支持原生按钮时，用绑定请求的有限文本动作降级；不把泛化的“确认”应用到不明确的多个 pending。

### 3.3 ChatOnly 执行 Provider 选择与绑定（A21）

- 从 IM 发起个人 ChatOnly 会话时，宿主只列出已注册且当前可用的 Codex、Claude Code、外置官方 DeepSeek Harness ACP 等执行 Provider，并报告真实安装状态与能力；不可用项须明确拒绝或标为不可选，不能静默回退到其他 Provider。
- 用户选择在受管会话创建时冻结为 `PersonalChatExecutionBinding`，并写入会话／请求回执；所有后续多轮消息使用同一 Provider 与原生 session identity。需更换 Provider 时新建受管会话，或走显式、版本化且审计的迁移，绝不重定向在途请求。
- host-owned create intent/fingerprint 必须覆盖 installation/principal、IM channel instance 与 route generation、host 探测的 execution provider ID／runtime-installation identity／version、ChatOnly policy revision，以及明确的执行 scope（无 workspace，或授权 grant ID／revision／canonical root）。客户端和 IM 消息不可传任意 executable path 或伪造版本；同一 request ID 下任一绑定字段改变都必须稳定冲突，不得启动第二个 native create。
- 创建、每轮派发和桌面恢复都重新校验 owner、route generation、授权 grant 和 provider installation/version；撤销、路径漂移、未知／不可用 Provider 或版本漂移都明确拒绝，不回退或自动新建。
- SQLite 多 Provider 迁移必须保留既有 DeepSeek profiles、外键、唯一约束和不可变保护。历史记录缺少创建时版本时标记 `legacy-unpinned`；不得把当前检测版本伪造为历史版本，也不得在迁移中静默更换 Provider/native session。
- 执行 Provider 的能力声明与 IM 通道能力分开。按钮、附件、流式、停止／恢复、工具和工作区能力按实际注册与会话许可呈现；选择 Provider 不扩大工作区授权、主体权限、组织身份或工具能力。
- 普通 ChatOnly 仍不创建 Mission。需要长期任务状态、恢复、checkpoint 或调度时显式进入既有 Mission/Workflow 路径；Mission 继续是长任务唯一状态机，IM 不复制。
- Codex、Claude Code 与 `acp.deepseek-harness` 分别验收可用性、至少两轮同会话执行、session/turn receipt、桌面打开同一受管会话、权限拒绝和 Provider 能力矩阵。不得把旧内置 DSH 退役解释成移除外置 ACP。

### 3.4 可靠性与数据保护

- 接收事件与接收游标必须有崩溃窗口设计；只有事件可靠落盘后才提交游标／ACK，平台不支持时记录对账边界。
- 按既有会话能力处理串行、排队或 steer；旧通道消息不能停止新轮次，不支持的控制明确返回。
- 复用请求回执；跨渠道去重使用显式同一 request ID，独立的相同文本仍是不同用户请求。
- 出站先落意图；明确拒绝按策略重试，可能已送达的 unknown 不盲重发。完成通知失败不能重跑模型、代码或 Mission。
- 同一账号只能有一个有效接收 lease；MCP companion 只调用宿主服务，不重复登录或轮询。
- 凭据、扫码内容、上下文发送 Token、平台媒体密钥和完整敏感附件不进入普通日志、会话或交付报告；需要持久化的发送上下文由 broker 密封。
- 附件经权限检查、大小／类型限制和受管暂存；出站按用户选择及归属策略发送，不接受任意路径或任意 URL 转发。
- 账户授权过期显示需重新授权，不通过循环扫码、重复发送或偷偷切账号恢复。

## 4. 里程碑与退出条件

| 阶段 | 可交付增量 | 前置与退出条件 |
| --- | --- | --- |
| M0 真实协议与环境基线 | 当前生产身份、已有工作区、微信账号可用性、QR／文本收发／主动发送限制矩阵、依赖复用结论 | 先只读探测；真实账号由用户扫码并指定本人测试端点。平台不可用时保留失败证据，不伪造完成、不自动替换为桌面点击桥接 |
| M1 核心通道合同 | registry、消息／实例／绑定／能力模型、凭据与持久化迁移、宿主管理租约、测试 Provider | 合同冻结后证明第二 Provider 仅增加适配与注册；A10–A16、A19 的 source/fixture 基础通过 |
| M2 微信纵向接入 | 官方微信适配器、Agent 管理入口、配对、两轮对话、桌面同会话、错误恢复 | 经过真实微信＋当前生产 Agent；A01–A04、A18–A19 成功／拒绝／错误分支有证据 |
| M2b ChatOnly 执行 Provider 选择 | 个人会话创建时由 IM 选择 Codex、Claude Code 或外置 DeepSeek Harness ACP；冻结 Provider、版本和原生会话回执 | A21 fixture 验证选择／不可用拒绝／多轮绑定／能力差异／权限；真实可用 Provider 还须 `production + human` 续接桌面同一会话；不创建第二会话库或 Mission 状态机 |
| M3 个人执行闭环 | 资料整理、受控代码候选、Mission 提问／停止、产物返回、定时订阅 | 复用既有执行器与计划合同；A05–A09 实际闭环，A10–A12 补真实恢复证据 |
| M4 组织边界兼容 | 个人／组织隔离、旧格式兼容、WorkItem→Mission 映射与命令／结果投影核对 | 本机完成 fixture；办公电脑有环境时完成 A17，未实连不计生产通过；如需改 Dashboard，先在该仓按同一合同落 ADR／实现 |
| M5 交付审计 | 静态门禁、实际产物、生产 UI 和微信验收、证据索引、回退说明 | A01–A21 达标且所需 human 证据齐；检查与产物身份一致，实例保持运行 |

M0 中传输复用候选包括独立 `octop-gateway` 微信实现；记录精确版本／提交、许可证、供应链哈希、运行时体积和实际协议能力后决定。依赖选择不得引入第二套 Harness、会话数据库或调度器。
长任务的个人闭环里程碑和全部合同完成分别汇报；办公环境未验证时可以汇报个人里程碑通过，但全任务 A17 仍开放。

### 4.1 可直接领取的实施包

下表是执行顺序和最小交付边界；每包可分若干轮，但一轮只推进一个有证据的增量。实际文件名由对应合同评审冻结，不把建议名称当成已有 API。

| 包 | 前置 | 主要落点与可审阅产出 | 退出证据 |
| --- | --- | --- | --- |
| W00 协议与源码基线 | 启动实施 | 重读当前身份／dirty 状态；固定微信候选版本、许可证和哈希，列出扫码、文本、媒体、主动通知的实际限制；记录 Dashboard 版本待办公核对项 | M0 基线表，必要成功分支可行性；不可用时保留具体失败，不进入虚假闭环 |
| W01 通道公共合同 | W00 | registry、provider/instance/binding/envelope/capability 版本；检查所有旧 source/envelope 调用方，给出迁移兼容矩阵 | 合同样例、旧格式读取与身份拒绝的定向测试；A02/A13/A16 的基础 |
| W02 持久收发与租约 | W01 | 正式 store 迁移、inbox/游标提交边界、outbox/unknown、凭据归属、supervisor 与 MCP 单接收者委托 | A10/A11/A15/A19 夹具与崩溃窗口断言，不调用真实收件人 |
| W03 测试 Provider 与共享会话 | W02 | 第二测试适配器注册，接入 session_service、回执、workspace/endpoint 绑定；冻结核心 hash 后验证适配器新增差异 | A03/A04/A14 的源码与夹具证据；核心中无平台名称分支 |
| W04 微信接入与管理入口 | W03 | 微信受管理适配器，配置／扫码／绑定／健康与错误 UI；实现本人授权后的两轮真实对话 | A01–A04/A18/A19 的生产界面和本人微信证据 |
| W03b ChatOnly 执行 Provider 选择 | W04；W03 的受管会话合同 | IM 会话创建时选择并冻结 Codex、Claude Code 或外置 `acp.deepseek-harness`；会话回执和桌面续接；能力及权限重验 | A21：三类 Provider 的注册／可用性矩阵，选择后多轮固定到同一 managed session，桌面续接，权限拒绝，无静默 Provider 回退；实机可用项须有人验收 |
| W05 个人任务与交互动作 | W04 | 复用 Mission／原生控制和 Artifact，接入准确 pending 问题／停止；结果订阅只消费 Mission 稳定只读 API | A05–A08 实际资料、候选检查、桌面 diff 与手机收件；不自动应用候选。Mission API 未冻结前不另建 IM 结果状态 |
| W06 调度通知与恢复 | W05 + Mission 发布合同 | Mission owner 完成唯一 occurrence 结果／通用通知发布和恢复合同；IM 消费稳定 ID，执行订阅与 route 授权、微信 outbox 和 provider 回执对账；补真实适配器恢复与能力降级 | A09–A13/A15 的所需真实成功和错误证据；Mission receipt 与微信 provider receipt 分层核对 |
| W07 组织兼容 | W01；办公实连需 W05 | 本机验证连接／策略隔离及旧合同；办公仓核对 WorkItem→Mission 映射，必要变更先落对应 ADR | A16 本机夹具；A17 办公环境实际钉钉／工作台／Agent 链路，分别记录 |
| W08 同版本交付审计 | W04–W07 所需产出 | 汇总迁移、构建、门禁及生产证据，下一轮独立复核 | A20，全部必要成功分支和 human 项可追溯；个人里程碑与完整任务分开判定 |

个人实施主链为 W00→W01→W02→W03→W04→W03b→W05→W06。W07 的办公实连不阻塞私人电脑的开发主链，但仍是完整合同的未完成项。

## 5. 操作与源文件所有权

- 按用户确认的团队分工实施。共享合同、迁移和宿主接线由主集成者负责，成员只写其登记的独占文件。
- 开始实施先记录当前 HEAD、dirty 哈希和目标文件，与在途协作任务核对。不要覆盖同一文件内他人的修改；无法安全分离则保留并报告。
- 初始修改以新增通道模块为主。核心公共合同变化先审调用方，再增量接入；已有对话、MCP、Workflow、工作台能力均需兼容回归。
- 组织环境代码和账户保持在办公环境；私人电脑不复制公司凭据或搭空工作台冒充组织实连。
- 接口、fixture 和桌面生产证据分层记录，不把纯 transport echo 或第二测试 Provider 当成真实 AI 功能验收。

## 6. 验证、构建与生产界面

每个增量遵循 [验证策略](validation-policy.md) 和工作区更严格的门禁：`npm run check:ui`、`cargo fmt --check`、`cargo check --locked`；按受影响模块补 Rust／集成／浏览器测试。新测试必须证明身份、状态机、恢复或用户结果等行为，不能只镜像实现。

共享存储／权限／进程合同变更分析全部调用方，无法界定时扩大验证。所有结果记录匹配数量、退出码、源码／工具身份和原始日志；已有失败不被重命名为忽略。

实际修改宿主后构建前端和 Agent，消费合法 verified manifest 安装同一产物；替换生产宿主前说明影响并沿用已有部署授权。仅修改扩展时只构建／刷新该扩展，不另起 Agent。
生产验收复用现有实例，从真实入口操作，覆盖入口、正常、空态与错误态，记录 PID、exe、端口、`profile=production`、已有非零工作区和产物 hash；无真实 DOM 几何则明确未验证。
不为增加调试端口自动重启，不创建空 workspace/profile/state 冒充生产，不动真实 AI 服务来源或其他账号配置。验收后保持 Agent 运行。

## 7. 授权、预算与接续

用户已确认按 ADR 和验收契约实施，并明确要求审查 Octop 的可复用逻辑。执行上限为 60 轮／720 分钟，无 token 预算；这不是交付工期承诺。
原生目标已建立。每轮推进一项可验证增量，里程碑完成后下一轮只读复核证据。同一外部条件连续阻塞三轮时才将目标设为 blocked。

真实配对由用户交互完成；仅向明确指定的本人验收端点发送测试回复。新增组织接入、其他接收者、凭据迁移、付费、提交／推送／发布和超出授权的生产替换另按实际权限处理，不把立项当成这些动作的授权。
超过预算、不足授权或协议无法满足必要成功分支时记录明确原因；不得把平台限制自行改成验收成功。原生目标的暂停、阻塞和完成遵循当时工具实际合同，不照搬不支持的状态值。

工作区执行状态位置：`.himind/long-tasks/20261121-agent-native-im-weixin/`。`task.md` 是验收与范围的契约入口，`state.json`、`progress.md` 和 `handoff.md` 供跨会话接续。
