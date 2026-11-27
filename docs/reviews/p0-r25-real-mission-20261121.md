# R25：真实 Mission 准入、失败对账与定向验证

日期：2026-11-21。工作树基线为 `28538607975e71401ff3ea3d41c3f756009e1e1f`，已有暂存、未暂存及新增内容继续保留。本记录描述实际证据，不构成 P0 完成或新安装版验收。

## 已发生的生产事实

- R24 已按明确授权安全切换。生产端口 `18181`、Agent SHA-256 `73ab8f30bd52a3fafe04d6e08087001c56861d6294f34d35f4b4ffbde2d3e689`；安装身份、备份和回退制品见外部证据根的 `round25-production/installed-identity.json`。
- 原试点仅使用 occurrence `schedule:manual:spinner-pilot-r060-20261120-1108` 和 Mission `mission_1795144311112_4505af49`，没有再次触发计划或创建替代 Mission。
- 独立候选准备与同请求重放已有生产证据；源仓库的工作区、index 和新增文件指纹保持不变。
- r1 计划摘要为 `468d5c6206cf578a02c3276adcf3bf2a5640cd71ad1036e43eb0d5b38f977f9f`。用户在当前对话明确确认实施并要求后续自主处理；宿主已登记该确认，并只派发一个实现轮次。
- 唯一 run `workflow_run_mission_mission_1795144311112_4505af49_build-feedback-fix` 启动后约两秒以退出码 1 失败。原生 session、完成事件与最终文本均未观察到；Mission 进入 `waiting`，候选前后指纹相同。不能把这些事实解释为实现成功，亦不能仅凭目录未变就认定模型请求从未发送。
- 原确认脚本在写成功后错误比较了路径顺序；保存的请求、响应与重新读取的确认完全一致。已保留原始失败，并通过独立读取完成对账，没有重发确认。

## 当前源码与安装版的区别

R25 的只读结果解析、计划历史查询纯度、逐条恢复异常隔离、计划审阅信息和窄窗修复属于当前源码；不能描述成 R24 安装版已经具备这些行为。R24 的完整候选及生产安装证据也不能替代 R25 的新制品门禁。

定向证据如下，均为实际执行或明确标注的独立复核：

| 范围 | 结果 | 证据边界 |
| --- | --- | --- |
| R25 Rust r2 | 114 个唯一测试通过、0 失败、1 个辅助入口忽略；bins 编译检查通过 | source/fixture；不是部署收据 |
| 查询与结果引用独立审查 | 11 项登记输入全部匹配；隐式写入阻断关闭 | 不打开 Artifact 文件，不校验其字节；不是跨库原子快照 |
| 前端最终定向检查 | 8 项通过、0 失败、0 忽略、0 历史复用；245 个输入稳定 | TypeScript、copy、令牌、17 项 helper 和相关浏览器场景 |
| 真实 r060 长计划几何 | 1440、1024、768、360、320px 的内部横向溢出及越界均为 0px | 使用真实计划快照，不是安装版页面验收 |
| Codex stderr 诊断接线 | 53 项通过、0 失败、8 项既有 ignored | 包含真实 fixture 子进程与同 run 拒绝重发；不调用真实模型 |
| Codex 有效策略与成功收据 r3 | Codex 57 项、候选工作区 6 项通过；0 失败，8 项既有 ignored | 包含实际 WorkflowRunner/LocalRun 成功结果持久化及模型同名字段覆盖防护；source/fixture |
| 受影响 Workflow 调用方 r2 | runtime 42 项、runner 48 项通过；0 失败，4 项既有 ignored | 原始日志单独保留；在条件 shell 默认值补丁前执行，后续候选仍须覆盖最终源码 |
| 真实 Codex 合成只读 marker r2 | 1 项通过、0 失败、0 忽略，约 42 秒 | 本机原生执行器、完整 terminal/marker/usage/receipt，source untouched；不是原 r060 的代码任务或生产安装验证 |

源码增加固定 stderr 分类到失败 provenance，仅保存分类标签，不保存任意 CLI stderr、提示词、凭据或请求地址。分类本身不授予自动重发权限。

## 启动故障与待完成项

官方 `initialize` / `config/read` 的两次只读探针均报告两个未知 native-user 配置键。最终执行启用了严格配置校验，而旧探针没有收集该警告。这已证明配置预检存在盲点，但原执行的 stderr 未被保留，因此原始根因仍需进一步证据，不能把其他并发会话的认证错误归给此 run。

受限兼容方案保留严格默认、native provider 与凭据归属；完整警告集合、来源、二进制身份和全部有效策略未经核实前继续拒绝。不会通过修改用户全局配置、替换 HOME 或直接移除门禁来使任务通过。

受限兼容补丁已在独立静态审查后集成。首次合成 marker 被有效策略校验拒绝；后续精确只读探针证明是 native 的 shell `set` 和 `exclude` 原值为 `null`，而非路径规范化或只读模式导致。最终实现仅在 discovery 证明缺省时追加进程级 `{}` / `[]`；已有非空排除规则原样保留，非空环境注入继续拒绝。初次四行固定默认方案可能覆盖既有排除列表的自审发现和失败证据均保留。条件默认值修订后，真实原生 marker 收到完整成功结果。这证明当前源码路径可执行，不能补造原失败 run 的根因或送达状态。

同一 r060 的显式恢复审查发现四个准入缺口：普通 waiting 下 pause 没有持久意图；human scheduler 未从自动 follow-up 候选中排除；Store 禁止 scheduled follow-up；原生准入仅接受原确认选集。当前生产仍保持 waiting，不能直接追加预算后用新 task ID 绕过。恢复修复范围限制为旧实现 run 已终止、候选仍与初始准备快照完全一致、原计划与全部任务边界不变时，持久登记一次显式 continuation；部分修改或核验失败恢复不属于该首版能力。

安装版现场只读观察为 `prefers-reduced-motion=false`、页面可见、无设备模拟。本次观察没有触发构建，也没有覆盖构建期间的动画，不能推翻用户报告的静态 spinner。最终仍须在修复候选和真实安装版中实际测量旋转、响应、成功/失败及重试。

尚未完成：安全恢复后的实际代码修改、四条宿主检查、独立质量复核、同 occurrence 的 checkpoint/diff/Artifact/通知、客户端回链和新候选生产验收。P0-3 至 P0-6 保持未完成。

## 显式继续执行的实际定向结果

仅允许原失败实现完全未改变准备快照时继续的补丁，已通过独立安全复核并守卫集成。它持久保存普通 waiting 下的人工暂停意图，排除 human scheduler 的自动 follow-up，复用严格 R3 的完整请求审阅，在同一事务保存新任务和宿主 continuation receipt。新任务完整继承原父任务的模型、专家、权限和检查；原确认选集、旧失败及不确定送达均保留。部分修改和独立审阅失败不在首版继续范围内。

首轮真实测试发现暂停事件 ID 使用 `<mission_id>:<sequence>`，普通任务 ID 校验错误拒绝了该格式。专用校验与公开 Schema 已修正，仍要求当前 Mission 前缀和正整数规范序号，并补充非法格式回归。第二轮发现新增测试引用了未直接依赖的 regex；已改用仓库现有 jsonschema 校验器，没有新增依赖。两轮失败原件保留。

最终分组组合覆盖 **260 个唯一测试通过、0 个当前失败、4 个既有辅助 ignored**，全部二进制编译检查通过；r3 与 r4 的十三项源码/依赖输入完全一致。八项 continuation 回归包括真实 WorkflowRunner/runtime 到合成原生子进程的实现、候选实际修改、随后只读独立核验，以及旧 run 和原始脏源保持。此证据不是真实模型或安装版验收。

r3 的 Workflow runner 组曾有六项失败：固定合成请求 ID 在共享测试计量缓存中仍绑定上轮进程的临时账本。只读 SQLite 诊断已保存原绑定；在受管构建根的独立测试 profile 中，原样五十二项匹配得到 48 pass / 4 ignored，未更改业务代码或放宽生产回执校验。完整 candidate 前会在构建锁内封存旧测试计量目录的全部原件和哈希，让标准验证使用新的废弃性测试状态；不触碰生产缓存。

源码、定向 fixture 与真实安装仍分层。当前尚无 R25 verified manifest，完整 candidate、隔离公开 API 的继续准入、生产安全切换、真实 r060 修改及 spinner 动效验收均未完成。

## 原始证据索引

外部证据根：`E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/`。

- `round25-production/r060-execution-r1/confirmation-summary-reconciled.json`
- `round25-production/r060-execution-r1/run-first.json`
- `round25-production/r060-execution-r1/production-motion-preference.json`
- `round25-rust-focused-r2/result.json`
- `round25-scheduler-integration-review/final-review/HANDOFF.md`
- `round25-integrated-frontend/final-live/result.json`
- `round25-integrated-frontend/final-live/geometry-summary.json`
- `round25-codex-diagnostics/result.json`
- `round25-production/r060-codex-failure-audit/config-read-probe.json`
- `round25-native-compat-tests-r3/result.json`
- `round25-native-compat-tests-r2/result.json`
- `round25-native-marker/result.json`（原失败保留）
- `round25-native-marker-r2/result.json`
- `round25-native-policy-mismatch/HANDOFF.md`
- `round25-workflow-provenance-test/HANDOFF.md`
- `round25-production/r060-recovery-readonly-1045/summary.json`
- `round25-scheduled-continuation-security-review/HANDOFF.md`
- `round25-scheduled-continuation-integration/after.json`
- `round25-event-id-fix/after-schema-validator.json`
- `round25-continuation-native-tests-delta/primary-integration.json`
- `round25-scheduled-continuation-combined.json`
- `round25-scheduled-continuation-tests-r3/result.json`（历史重复状态失败保留）
- `round25-scheduled-continuation-tests-r4/result.json`
- `round25-production-maintenance-security-review/HANDOFF.md`

长任务的任务契约、状态与团队看板位于 `C:/Users/mrma6/Documents/HiMindExtensions/.himind/long-tasks/20261119-conversation-mission-dsh-maturity/`，后续恢复以实际新证据更新，不能复用本文件中的待完成状态作为当前事实。
