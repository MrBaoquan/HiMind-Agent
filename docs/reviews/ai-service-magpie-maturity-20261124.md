# AI 服务健壮性与 magpie 借鉴评审

日期：2026-11-24（Asia/Shanghai）。性质：源码评审、工作区提交核对及生产界面只读冒烟；不是修复完成报告或可用性 SLA。

## 后续加固状态（2026-11-25，工作区）

以下状态属于原始评审之后的实施，不改写 2026-11-24 的发现、失败日志或生产冒烟历史。实施基线为 `32034531034cff7df748d3f5151c8e5866b61ee5`；magpie 参考仍固定在 `95e6a4180866afde186e0f1a25369388c7fd7e7f`，未引入其可执行程序、账号池或 Agent harness。原报告后文的“当前”和“本轮”均指原始评审时点。

| 原发现 | 工作区实施 | 验收状态与边界 |
| --- | --- | --- |
| F1 / 绑定恢复 | 类型化 Missing/Ready/Recovered/Unreadable；拒绝把读取失败当成可写空目录，保留原件与有效恢复事实 | A1 已接受；不是对任意外部不合作写入者的事务保证 |
| F2 / 完整事务 | Profile/绑定完整跨进程读改写及 revision；客户端配置意图、恢复与补偿 | A2 已接受；跨文件有恢复合同，不宣称一次原子提交全部外部配置 |
| F3 / 删除引用 | 桌面和 Capability 共用应用用例，覆盖未绑定及备用 Profile、直连引用 | A3 已接受；不绕过用例直接删服务存储 |
| F4 / 信任边界 | 默认有效令牌、显式且范围绑定的旧兼容授权、来源/Host/简单跨站 POST 守卫 | 代码与隔离回归经第 42 轮复审；A4 仍待最终候选和新代码真实生产 UI，mocked Tauri 夹具不替代 |
| F5 / 恢复策略 | 封闭失败分类、8 次真实 send/默认 600 秒总预算、有界 Retry-After/退避抖动、generation lease 单探测、成功体首次 Read 后永久禁重放 | A5 已接受（第 53 轮）；本地重试不保证幂等或不计费；保留半开 abandon 的 2 秒保护 |
| F6 / 快照与运输 | 文件 revision 有效快照、按运输身份复用 HTTP Client、实际计数回归 | A6 已接受（第 60 轮）；不声称无文件身份采样，不共享认证/cookie |
| F6 / 背压与生命周期 | 服务/凭据 4 执行、8 等待、500 ms、256 身份桶；固定运输/DNS 实际槽，真实 FIN/RST 和取消回归 | A7 已接受（第 98 轮复核）；不可强停的 OS job 仍占真实槽 |
| F6 / 追踪与诊断 | request id/attempt/排队/首字节/语义 TTFT；有限 worker/队列/日志；独立下游交付事实与用量保留 | A8 已接受（第 98 轮复核）；涵盖语义 TTFT、有限持久化、独立交付事实、共享原期限及实际待决读写取消 |

第 97 轮实际执行 539 次、覆盖 531 个不同测试名，0 失败、0 忽略；其中 8 次为 focused 重复执行，原 523 个测试名保留。735 个输入、原始日志和完整结果经第 98 轮只读复核。两项旧 deadline 断言明确要求原预算耗尽后不新发 503/502，必须有同一 request id 的 Deadline、下游接受字节和 attempt 事实。原生 shutdown 唤醒假设在第 95–96 轮被真实失败和独立小程序推翻，现以实际 Wire 读写取消、原期限与真实 owner 保留替代。第 89/90/93/94/95 轮失败原件保留；编译仍有告警。

共享 Lifetime 从 accept 捕获一次预算；32 个连接槽保留到真实处理闭包退出。下游只对 WouldBlock 做有界间隔等待并重查原期限/取消，部分写偏移与不重放规则保留。服务/凭据准入和已占用 OS job 槽不因调用者离开而虚假释放。

这些修改缩小了原报告指出的控制面一致性、恢复策略和诊断差距；不能据此声称双方成熟度相同，或给出未经双方运行/压测的吞吐、延迟、可用性分数。magpie 更广的协议、订阅和多账号调度仍不在本任务范围内。HiMind 保留 DPAPI、配置漂移保护、既有 Agent/会话/审批/Workflow 及本机资源硬限额。

运维合同见 [网关治理基线](../inference-gateway-governance.md)。本机原始证据位于工作区上级 `.himind/long-tasks/20261124-agent-ai-service-hardening/evidence/`，以各轮输入清单、原日志和独立复审为准。最终 candidate/release、安装与生产 UI 结果须引用其原始机器收据及实际产物身份；本文不是可部署收据。旧安装版冒烟不能证明本次改动已生效。生产部署、真实配置修改和提交/推送仍遵循任务的授权边界。

部署前仍需：完成累计 A9/A10 复核，运行合法候选构建并冻结同一产物，交付哈希、回滚点与中断影响，取得人工部署批准后复用生产实例进行真实入口、改动和安全错误路径验收。禁止为验收自动创建 development/test Agent、重启生产或改真实来源/凭据/客户端配置。

---

## 结论

**值得借鉴，优先借鉴失败分类、调度与可观测性；不建议把 magpie 整体嵌入 HiMind，或用它替换现有 Agent/会话运行时。**

HiMind 的 AI 服务已经具备桌面应用所需的基础防线：受保护凭据、服务目录的跨进程读改写锁、原子替换和备份恢复、配置漂移预览、有限故障转移、请求资源限制、流中断识别及用量追踪。它不是只有一个 URL 和 API Key 的简单转发器。

但“服务目录 → 聚合 Profile → 客户端登记 → 请求执行”之间的保护不一致：有的入口检查完整，有的入口直接调用存储层；有的文件覆盖完整事务，有的只锁最后写入；有的读取错误明确失败，有的直接当作空目录。这些一致性问题应先于增加供应商数量解决。

就本次审阅的**多账号、多供应商模型网关**而言，magpie 的源代码覆盖了更细的错误语义、配额恢复、排队、路由策略和逐次尝试追踪。该判断不延伸到 HiMind 的 Mission、审批、Workflow、IM 或工程能力，也不代表本轮实测了 magpie 的稳定运行时间或性能。

## 基线、方法与边界

- HiMind：仓库 `HiMind-Agent`，起始 HEAD `073e5d7fcf69c1bb0bbd7de269098e696ab67ec9`，分析包含当前未提交及新增源码。有效工作区清单在验证时冻结并检查内容漂移。
- magpie：2026-11-24 本轮从官方仓库拉取，固定到 `95e6a4180866afde186e0f1a25369388c7fd7e7f`；后续上游变化不自动纳入本报告。
- 实际模型网关是 `src/app/inference_gateway.rs`。当前 `builtin_ai_gateway.rs` / `builtin_ai_proxy.rs` 是退役兼容接口，不能据此判断网关能力已经消失。
- “服务注册”分成服务/凭据/端点/模型目录和外部客户端配置投影两层。这里不是讨论 Nacos/Consul 一类分布式服务发现，不建议为本机目录引入这一类基础设施。
- 本轮没有迁移真实账号、改写真实客户端配置、发送付费模型请求或安装 magpie。源码结论与动态验证分别列示。

## 已有的有效保护

| 范围 | 已实现 | 源码依据 |
| --- | --- | --- |
| 凭据 | 自定义服务 API Key 由当前 Windows 用户 DPAPI 保护；网关绑定 Debug 隐去真实 Key 和本机令牌 | `src/store/credentials.rs`、`src/store/ai_services.rs::load_secret`、`inference_gateway.rs::GatewayBinding::fmt` |
| 服务目录 | `directory_lock` 跨进程保护读改写；临时文件写入、flush、原子替换；损坏目录保留副本并尝试恢复有效备份 | `ai_services.rs:542`、`:551`、`src/store/atomic_file.rs` |
| 输入 | URL 协议/内嵌凭据/查询串校验；多端点按协议族归一；要求至少一个对话或媒体模型 | `ai_services.rs::validate_base_url_for_save`、`normalize_endpoints_for_save`、`upsert_internal` |
| 客户端登记 | 区分添加来源、修改默认值、模型槽位与配置管理器；有 plan/revision、漂移确认及恢复快照 | `src/app/ai_provider_import/client_source.rs::capabilities/plan/apply`、`src/app/ai_provider_import.rs` |
| 网关资源 | 环回监听；连接上限 32、单客户端在途上限 8；请求和响应体大小限制、连接及请求超时 | `inference_gateway.rs:24-58`、`InferenceGateway::start`、`acquire_request_slot` |
| 切换与流 | 最多 4 条合格候选；5xx 瞬时重试；按路由身份冷却；上游成功体开始消费后不重放；缺协议终止标记视为中断 | `bounded_route_candidates`、`send_with_transient_retry`、`src/store/ai_route_health.rs`、`relay_stream` |
| 兼容与诊断 | Responses 历史/工具/媒体分层收敛；成功观测才记录预降级；request id、失败率和延迟指标 | `send_responses_with_compatibility_fallback`、`src/store/ai_capability_observations.rs`、`docs/inference-gateway-governance.md` |

这些机制应保留。尤其不能因为参考 magpie，就退回明文复制真实凭据给所有客户端，或自动接管客户端原生登录账号。

## 按优先级处理的问题

### F1 / P1：绑定文件读错被当作空配置，恢复语义弱于服务目录

`ai_provider_import.rs:1378` 的 `load_import_bindings` 将读取失败、JSON 损坏均吞掉，返回默认空绑定。`gateway_bindings` 每次使用该结果，因而可能表现为所有客户端令牌突然失效、服务像未登记过一样。后续保存默认结构还可能覆盖原登记信息和恢复快照。

这不是 `ai-services.json` 的同类保护：服务目录已经有有效备份恢复，两者不能混称为“配置都可恢复”。

**建议：**将读取结果明确区分 `Missing / Ready / Recovered / Unreadable`；只有 Missing 是首次使用；Unreadable 禁止写入并保留原字节。把错误状态传给 UI/Capability，必要时让数据面继续使用上一份已验证的内存路由快照。

**验收：**在隔离数据上覆盖截断、全零、无有效备份、权限拒绝、重启与再次保存；确认不会把坏配置解释成“没有来源”，不会覆盖恢复快照。

### F2 / P1：Profile 与绑定簿记没有统一的完整读改写事务

- `gateway_profiles.rs::save/remove` 先 load、再修改、最后 atomic write，未在整个过程持有跨进程锁。
- `ai_provider_import.rs::save_import_bindings` 虽然加了文件锁，但调用方已在锁外读取和修改整份结构；只锁最终替换不能阻止两个进程都基于旧版本写回。
- `client_source.rs::SOURCE_ACTION_LOCK` 是进程内互斥，不能覆盖桌面与 MCP companion 两个进程。

原子替换解决半写文件，不解决丢更新。存在并发更新 A、B 后只剩其中一个修改的交错窗口；本轮为源码推导，未在生产数据制造该交错。

**建议：**提供统一的 `mutate_*` 存储入口，在跨进程锁内重新读取、校验 revision、变更、备份、替换。跨服务/Profile/绑定的操作确定锁顺序；外部配置文件写入采用持久意图和可恢复步骤，不声称多个文件天然原子提交。

**验收：**两个独立进程并发更新不同客户端/不同 Profile，无更新丢失；旧 revision 拒绝；每个外部写入边界崩溃后可重试或明确恢复。

### F3 / P1：删除服务的占用规则因入口而异

桌面命令 `commands.rs::remove_ai_service` 先检查 `profiles_referencing_service`，再检查客户端占用。Capability 分支 `service.rs::AIServiceCustomRemove` 只调用 `ensure_service_not_in_use`；该函数仅匹配绑定的 `service == custom:<id>`，不遍历所有 Profile 引用。

因此，一个未被直接绑定、却仍被聚合 Profile 引用的服务，在桌面入口会拒删，在 Capability 路径存在被删后留下悬空路由的条件。即使某 Profile 已绑定，备用服务也不一定是绑定记录的主 `service` 字段。本轮没有在真实服务上执行删除。

**建议：**把“引用检查 + 删除 + 能力路由清理”集中在应用服务层；Tauri、Capability、IM/Workflow 管理入口共用同一用例。存储层不对外暴露可绕过这些不变量的删除操作。

**验收：**桌面与 MCP 使用同一夹具：未绑定 Profile、已绑定 Profile 的备用服务、普通直连绑定、无引用服务；两个入口应产生相同结果。

### F4 / P1：无令牌兼容分支弱化客户端隔离，缺浏览器来源防线

`inference_gateway.rs::authorize_candidates` 在未解析到令牌时，会用模型名匹配绑定；若模型只命中一个绑定就允许请求。现有测试 `authorize_falls_back_to_model_only_when_unambiguous` 明确验证此行为，因此它是保留的兼容设计，不是“完全没有鉴权代码”。

已提供的未知令牌会被拒绝，`GET /models` 也要求令牌；问题是**不带令牌**的推理分支。当前请求处理链未见 Origin/Host/浏览器来源检查，只监听环回地址降低了远程暴露面，却不能等同于调用者身份校验。

**建议：**默认要求有效客户端令牌；如确有旧客户端需要无令牌兼容，应显式启用、限制范围并在状态中展示。同时加入浏览器 Origin、Host 与简单跨站 POST 的拒绝规则。此处不能只补 CORS 响应头，因为不允许读取响应不等于阻止请求发生。

**比较限制：**magpie 的环回原生客户端同样可以无 key 访问，不能把它描述成“所有本机请求都强制鉴权”。它更值得参考的是 `cors.go::corsGuard` 和 `lan.go::rebound/lanGuard` 对网页来源、DNS 重绑定和远程共享的分层处理。

**验收：**隔离上游计数器证明：缺失/未知/空令牌、恶意 Origin、Origin null、异常 Host 均按声明策略处理；拒绝时上游计数为零；正常客户端不受影响。

### F5 / P2：固定冷却与分层重试缺少全请求预算和失败语义

`ai_route_health.rs` 统一冷却 60 秒；`send_with_transient_retry` 对特定 5xx 固定等待 250 ms；候选切换与 Responses 兼容回退又各有循环。单层有上限不等于整个逻辑请求有统一 deadline/尝试/费用上限。

401/403、429、上游 5xx、代理故障和真实余额耗尽的恢复条件不同。当前固定冷却后，多个并发请求也可能一起重新冲向上游；该状态是短期排序提示，不是完整的 Closed/Open/HalfOpen 熔断器。现有 `REQUEST_TIMEOUT=600s` 是单次上游客户端超时，不能当作整个逻辑请求的总时限。

**建议：**先引入小而明确的 `FailureClass`，结合状态码、有限错误码和可信重置头判断；区分认证、临时限流、额度、兼容性、网络与取消。建立一个贯穿兼容重写、重试和切换的 `AttemptBudget`：总次数、总 deadline、剩余等待时间。对可恢复失败使用有界退避，按需要加抖动，尊重并限制 Retry-After；冷却到期限制探测并发。

首次输出后不得跨路由重放的现有约束继续保留；即使尚未给客户端输出字节，也不要据此宣称上游一定没有处理或计费。

### F6 / P2：数据面每请求重建目录，缺服务级背压和结构化尝试链

`route` 每次调用 resolver；`gateway_bindings` 遍历每个客户端/Profile/route，并多次 `load_secret`。后者再次读取、解析和校验整个服务目录。路由数量增长时会放大文件锁、磁盘读取和 DPAPI 解密成本。上游发送路径也会重新创建 reqwest Client，连接池的长期复用受到限制。这是源码成本分析，本轮未压测或给出耗时倍数。

当前全局/客户端并发限制保护了宿主，但不能表达某个 Provider/账号只能承受两三个并发；阻塞上游请求也未见贯穿全链路的客户端取消上下文。日志有 request id，却缺一份统一的每次尝试记录，难以解释“为什么选它、等了多久、换过谁”。

**建议：**控制面发布带 revision 的不可变路由快照，数据面持有一次快照完成请求；配置变化时重新验证并原子切换。按端点/代理等运输身份复用 HTTP Client。引入每服务/账号的并发额度、有限队列和等待上限，保留全局硬上限；请求取消传递到排队和上游调用。以 request id 关联各 attempt 的原因、TTFT、排队/耗时、降级动作与最终结果，诊断不记录明文凭据或完整 prompt。

## 与 magpie 的成熟度对比

下表是指定提交的源码能力比较，不是跑分；“更完整”表示实现和边界场景更广，不能代替真实运行验收。

| 维度 | HiMind 当前状态 | magpie 在固定提交中的实现 | 判断 |
| --- | --- | --- | --- |
| 服务建模 | 一个服务承载账号凭据、多协议端点、模型与媒体能力 | Provider、多个 KeyAccount、订阅 Account、协议端点及模型组 | HiMind 对少量 API 服务足够；多账号再抽象账号池，避免提前复制全部复杂度 |
| 注册与恢复 | 来源机制矩阵、revision、漂移确认、字段恢复已有；跨文件/跨进程一致性待补 | Agent 字段 get/set、wiring/drift/unwire；provider/lastgood 区分损坏与不存在 | 借鉴统一状态语义及契约测试；HiMind 已有机制无需推倒重写 |
| 协议覆盖 | Chat/Responses/Anthropic 及若干定向互译、媒体适配 | 另有 Gemini 入口/上游及大量客户端特化 | magpie 兼容面更宽；只按真实客户端需求移植协议用例 |
| 故障处理 | 固定冷却、有界局部重试和候选切换 | failure 分类、按账号/模型/额度恢复、Retry-After、patience、部分供应商的抖动退避 | 最值得借鉴，先移植小型策略内核 |
| 背压 | 全局 32、单客户端 8，超限拒绝 | Provider/Key/Account 的 lanes，配置化 queue limit/wait，等待支持取消 | magpie 更细；不能照搬其 0 表示无界队列/等待的默认语义 |
| 路由与解释 | 顺序 Profile、健康优先、request id/用量/失败延迟 | 多种账号路由和 Group，Route/Tries、Queued、TTFT、fallback 原因及 route-events | 先补可解释追踪，再决定是否需要智能/加权路由 |
| 凭据落盘 | Windows 当前用户 DPAPI | `Provider.Key` 序列化到 providers.json，写入权限 0600；订阅凭据有各自路径 | 保留 HiMind 的 DPAPI；不能从一个 Provider 字段推断所有订阅凭据的存储方式 |
| 安全边界 | 环回+客户端令牌，但有模型名兼容分支 | 环回原生调用可无 key；网页来源、Host、远程共享与 gateway key 有专门守卫 | 借鉴来源守卫，不能简单声称 magpie 一概更严格 |
| 回归验证 | 已有真实 TCP 截断、超限、SSE、故障切换、配置中断测试 | 大量按具体失败语义组织的 gateway/provider 回归文件 | 借鉴场景矩阵；本轮没有执行 magpie 测试，不以文件数量冒充通过率 |

## 借鉴方式与实施顺序

1. **先修控制面不变量：**F1/F2/F3。统一应用用例、类型化存储状态、跨进程读改写与 revision。无需引入新的调度产品。
2. **明确请求信任策略：**F4。默认令牌边界与浏览器来源保护一起设计，旧客户端兼容必须可见、可关闭。
3. **补可靠性策略内核：**F5。`FailureClass → RetryDecision/Rest → AttemptBudget`，使用可注入时钟，先支持已有服务，不先做复杂智能路由。
4. **发布路由快照并解释每次选择：**F6。先减少每请求重建和解密，再做服务级背压、取消、逐 attempt 追踪。
5. **以需求驱动扩展：**只有实际出现多账号、Gemini、加权选择等需求，再扩展账号池和协议适配。不要顺手引入另一个 Agent harness、会话库、审批引擎或全量订阅认证插件系统。

magpie 的 `internal/filelock/filelock.go` 也展示了不能照抄的取舍：等待超过 10 秒或文件系统不支持锁时会继续无锁执行。对于 HiMind 服务配置写入，应明确失败或返回可重试忙状态，而不是把“未获得锁”静默降级成成功写入。

源码复用需保留上游 MIT 许可和归属。本轮仅研究，没有复制 magpie 实现进入生产代码。值得长期积累的是兼容夹具与失败契约，而不是同步整份不断增长的网关代码。

## 验证与交付记录

### 本轮检查

- `git diff --check`：通过。
- 原工作区 325 个文件纳入提交清单；另外排除 28 个测试临时文件（SQLite、fake CLI、会话 scratch），未删除这些文件。本报告作为第 326 个文件一并提交。
- 暂存后检查新增文件时，发现 `docs/adr/0036-native-im-channels-and-optional-workbench-integration.md` 和 `frontend/src/pages/managedConversationUiState.ts` 存在多余 EOF 空行；本轮仅移除这些末尾空行，`git diff --ignore-blank-lines` 确认没有其他内容变化。业务源码未作功能修改，前述测试结果按此等价性复用。
- 对纳入文件做凭据特征和私钥头扫描，未发现匹配；该扫描不是全面秘密检测证明。
- `npm run check:ui`：通过。
- `npm run build`：通过（含 TypeScript 与 Vite）；存在大于 500 kB 的 chunk 提示，不冒充无警告。
- `cargo fmt --check`：通过。
- `cargo check --locked --bins`：通过；有既有编译警告。
- 改动的 PowerShell 脚本：语法解析通过。
- `scripts/check-build-support.ps1`、`scripts/check-build-pipeline.ps1`、`scripts/check-deploy-local.ps1`：隔离夹具回归通过。部署脚本测试只控制自身探针和夹具，不安装或替换生产 Agent。
- `cargo test --locked --bins -- --test-threads=1` 首轮：主程序 2,624 通过、7 失败、26 忽略。首个失败是本轮命令遗漏构建公钥变量，触发 `test build has no embedded update key`；其余 6 项均因同一把签名环境锁中毒而失败。首轮日志完整保留在仓库外 `../.codex-temp/agent-cargo-tests-20261124.log`，不把这轮记为通过。
- 按 `docs/fast-build.md` 补齐更新/扩展的公钥路径及 Key ID（仅使用公钥，没有修改生产配置或业务代码），重新编译并定向复跑受影响模块：`app::system::tests::` 27、`app::trust::tests::` 3、`app::workflow_manager::tests::` 9、`workflow::store::tests::` 31，共 70 项全部通过，包含首轮失败的 7 项。
- 其余三个二进制测试：launcher 21、MCP bridge 10、updater 24，共 55 项全部通过。复跑原始输出见 `../.codex-temp/agent-cargo-recheck-20261124.log`。
- 相同业务源码下，首轮未受签名环境影响的成功项与上述复跑组合，覆盖 2,686 个不同测试通过、26 个既有忽略项；不是在同一环境下从头再跑一次全量，也没有生成可部署 candidate 收据或宣称 `full_tests=true`。
- 其他 worktree 的 candidate 正在/曾经执行，本轮未停止或重启它；其源码与本工作区不同，未把那份全测收据算成本工作区已通过。

### 真实生产界面冒烟

生产实例通过进程、监听端口与 `/health` 交叉核验：PID `26440`，`profile=production`，端口 `18181`，版本 `0.3.93`，health 构建标记 `073e5d7`；程序位于 `%LOCALAPPDATA%/HiMindAgent/versions/0.3.93/himind-agent.exe`。复用其已有 WebView2 调试端口 `19281`，未重启或部署宿主。

| 页面 / 操作 | 期望 | 实际 |
| --- | --- | --- |
| 主窗口账号菜单 → 设置 → AI 连接 | 真实入口可达 | 从 `HiMind Agent` 主窗口打开设置（复核时设置窗标题为 `HiMind Agent 设置`），显示工具接入、AI 服务、模型网关、能力路由、运行环境 |
| AI 服务页 | 读取已有目录 | 已展示本机 AI 服务及管理入口，保留真实配置 |
| 新增 AI 服务空表单 → 选择模型 | 阻止缺凭据推进 | 显示“请先填写「API Key」。”、字段 invalid 和定位链接；取消后关闭，没有保存 |
| 模型网关页 | 展示已存在的聚合配置 | 显示 1 个聚合入口及协议、模型、默认模型信息；未点停用/删除/编辑保存 |

截图与 DOM 回执保存在仓库外 `../.codex-temp/`：`agent-ai-services-production-20261124.png`、`agent-ai-service-validation-20261124.png`、`agent-ai-gateway-production-20261124.png`、`agent-ai-production-e2e-20261124.json`。实际读取了模型网关 Tab 的 DOM 几何，未进行全页元素几何审计。

这些结果证明既有生产安装版上的只读路径和表单拒绝路径。没有核验它的全部未提交源码内容身份，因此不能声称它已验收本次所有会话、IM、计划或帮助中心改动；本次提交也不等于发布新二进制。生产实例保持运行。

### 未执行与影响范围

- 不删除真实来源造空态，不执行接入/分发/取消分发/断开，不修改真实 AI 工具配置；真正“无服务”空态、上游错误、并发冲突与凭据损坏需要隔离场景验证。
- 不在真实模型请求上验证 F4，不为演示问题产生费用。
- 未运行 magpie 程序、Go 测试、跨平台验收或双方压力对照；没有吞吐、时延、可用性量化结论。
- 本轮不修复 F1–F6，不进行协议迁移或依赖替换；这些是有证据的后续工程建议。
- 本轮不部署、不推送 Git 远程，也不接受其他 worktree 的改动作为本次提交范围。

## magpie 可追溯来源（固定提交）

所有链接固定至本轮审阅的源码版本：

- [Provider、KeyAccount、协议端点与调度字段](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/provider/provider.go)
- [失败分类与恢复状态](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/gateway/routing.go)
- [候选计划、Retry-After 和有限重试](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/gateway/fallback.go)
- [供应商特定抖动退避](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/gateway/qwen_plan_busy.go)
- [账号/密钥并发队列与取消](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/gateway/concurrency.go)
- [每次路由尝试与追踪](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/gateway/trace.go)
- [网页来源守卫](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/gateway/cors.go)、[环回/远程/Host 边界](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/gateway/lan.go)
- [有效备份与不可读状态](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/lastgood/lastgood.go)、[解析缓存](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/filememo/filememo.go)
- [跨进程锁及失败时取舍](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/filelock/filelock.go)
- [损坏服务文件拒写测试](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/internal/provider/store_unreadable_test.go)
- [MIT 许可](https://github.com/yetone/magpie/blob/95e6a4180866afde186e0f1a25369388c7fd7e7f/LICENSE)
