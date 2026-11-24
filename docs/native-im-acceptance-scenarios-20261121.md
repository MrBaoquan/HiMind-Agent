# Agent 原生 IM 验收场景：A01–A21

日期：2026-11-21。状态：全部待实施／待验收，以下步骤不是执行记录。
依据：[ADR-0036](adr/0036-native-im-channels-and-optional-workbench-integration.md)、[实施计划](native-im-implementation-plan-20261121.md)。

## 统一前置与证据规则

- 私人电脑复用实际生产 Agent，核对 PID、exe、真实监听端口、production profile、非零既有工作区和准确构建产物；不要求 Dashboard 或组织登录。
- 用户扫码并明确指定本人微信单聊作为真实收发端点；其他身份拒绝优先由协议夹具验证，不向其他联系人或群发送测试消息。
- 文件执行采用用户指定且明确授权的个人验收目录；隔离样例可放在既有工作区内专用子目录，但不能用空 workspace/profile 冒充真实环境。不得删除来源数据或修改其他正在工作的项目。
- 每条场景证据至少记录 scenario ID、证据层级、UTC+08 时间、实际构建 hash、实例／请求／会话／Mission／occurrence／delivery 引用、期望、观察、状态和脱敏原始日志／截图路径。
- 层级为 `source`、`fixture`、`isolated_install`、`production`、`human`。`production` 表示本次实际运行安装版，不代表接触生产业务数据；样例数据和真实模型执行须分别说明。
- 对话 UI、模型执行、实际文件、微信送达各自记录；fixture 不关闭真实成功路径，截图不代替按钮操作或 DOM 测量，平台发送接受也不等于手机已收到。
- human 结论由用户提供或由有权限的真实手机界面观察证实，不能由后台 HTTP 成功替代。失败、未执行、受限与通过分别记录。

## A01 无组织依赖的微信连续对话

- 前置／参与者：本人微信、私人电脑 Agent；不创建组织连接或伪造组织身份。
- 步骤：从 Agent 通道入口配对；微信发送“记住验收口令 WX-A01-本次时间，只回复已记录”；收到回答后第二轮发送“返回本次会话的验收口令”。实际用一个当轮唯一时间值替换占位文字。
- 期望：两轮进入同一受管会话，保留微信来源；准确引用已提供内容，执行器／模型如实可见；没有 Dashboard 请求或组织 token 前置。
- 证据／通过：真实微信收发记录、两轮会话／请求回执、无组织依赖的状态；`production + human`，两轮都成功才通过。

## A02 配对身份和远程范围拒绝

- 步骤：本人完成绑定并执行允许的状态查询；用未绑定发送者、伪造本地主体、撤销绑定和越界工作区分别提交同类入站夹具。
- 期望：本人查询成功；拒绝分支在模型／工具派发前停止，无副作用或敏感答复，且不借用组织委托身份。
- 证据／通过：真实本人成功，拒绝矩阵、工具调用计数、绑定 revision；`fixture + production`，拒绝分支不要求联系他人。

## A03 微信与桌面接续同一会话

- 步骤：微信两轮后，从桌面定位该会话并追加一句约束；微信继续询问并查询最新状态。
- 期望：同一个 managed session，稳定来源标记；桌面约束进入后续上下文；无复制会话、重复助手消息或无关草稿丢失。
- 证据／通过：微信、真实桌面入口操作、同一 session/turn/event 序号及截图；`production + human`。

## A04 两个工作区的绑定与切换

- 步骤：在两个已授权个人工作区各准备不同口令或文件；微信显式选择 A 查询，再选 B 查询；A 的在途请求期间切到 B。
- 期望：新请求去 B，A 已接收请求仍属于 A；不自动把 A 的完整历史并入 B；无映射／歧义时要求选择，不猜目录。
- 证据／通过：绑定版本、冻结 workspace/session、实际文件 hash、A/B 结果；`fixture + production + human`。

## A05 个人资料整理并交付文件

- 输入：授权验收目录中的六份已知标题和日期的资料副本，固定规格见文末；原件 hash 预先记录。案例不涉及读取真实私人目录全集。
- 步骤：微信要求“按日期整理索引，保留原件，只生成索引和摘要”；查看过程和最终返回，并在桌面打开产物。
- 期望：索引准确覆盖六份、日期与标题可独立核对；原件字节不变；手机收到真实摘要及平台支持的文件／图片或明确可访问引用。
- 证据／通过：真实执行器记录、输入／输出 hash、六条独立核对、Artifact 与手机收件；`production + human`。只返回不可在手机访问的本机路径不通过交付分支。

## A06 个人工程的受控修复候选

- 输入：明确授权的个人样例工程，按文末规格预置一个失败行为及独立检查命令；先记录失败、源码 hash 和可写范围。
- 步骤：微信提出修复并要求候选和检查结果；审阅计划后按既有授权流程执行；微信查结果，桌面打开 diff。
- 期望：原工作区未被自动应用，候选中失败转为成功，修改限于批准文件；同一 Mission 关联真实命令回执、diff、检查点与 Artifact。
- 证据／通过：原失败及修复后成功日志、源码／候选 hash、真实模型／工具、微信和桌面审阅；`production + human`。样例工程证据不得被表述为公司主工程验收。

## A07 任务提问、补充要求与迟到响应

- 步骤：让任务对一个必要参数提问；在微信给答案；再回放旧答案，或对过期问题／错误 task revision 作答。
- 期望：第一次答案绑定准确 pending 并推进原任务；重复／过期／错误主体响应不再派发，运行中补充要求走原变更协议。
- 证据／通过：pending/action/request/Mission 引用、消费记录与派发计数；`fixture + production + human`，不能以新建无关联任务替代继续。

## A08 精确停止与真实停止边界

- 步骤：微信启动可控长轮次后停止；结束后再开新轮次，并重放旧停止；查询已经启动的原生命令状态。
- 期望：停止绑定目标 turn/Mission，不影响新轮次；不把“已发出停止”写成“所有进程已结束”，原生能力不足时明确披露。
- 证据／通过：原生控制／进程观察、活动轮次变化、微信实际文案；`fixture + production + human`。

## A09 自然定时触发与微信结果通知

- 前置：新建本任务专用计划前展示范围、时间和收件人；用户授权该计划，保留其他已有计划。
- 步骤：自然到点执行只读个人检查；由 Mission 为每个 occurrence 唯一发布结果和通用 notification ID；IM 用本人已授权订阅及当前 endpoint/route generation 读取已发布引用并通过微信送达。观察第二次 occurrence，回放相同 tick，再查询 Mission 与 IM 各自账本。
- 期望：两个不同 occurrence 各有且只有一个 Mission result identity 与 generic notification ID；重复 tick／恢复仍引用原 Mission 结果，不交叉、不重复执行。IM 每个 notification ID + endpoint generation 至多建立一个 delivery intent；通知失败不重跑 Mission，unknown 只对账原 provider 请求。Mission receipt 表示通用通知发布状态，不能代替微信 provider receipt 或手机实收。验收后只停用本任务计划。
- 证据／通过：两个自然触发时刻、occurrence/Mission/result/notification identity、IM subscription/route generation/outbox/provider receipt 和手机收件能逐一对应；`fixture + production + human`。Mission 结果与通用通知发布失败应保持 pending／needs-attention，不能进入 IM 侧伪造结果。主动发送窗口不支持时仅记录错误／待恢复分支，成功分支继续开放，不能自行降格通过。

## A10 重复入站与接收游标崩溃窗口

- 步骤：同一实例回放同一稳定事件十次；模拟落事件前／后、提交游标前／后崩溃；再发送正文相同但平台 ID 不同的两条合法消息。
- 期望：重复事件只形成一个受理请求；独立消息保持两个请求；游标不越过未持久化消息；unknown 原生送达先对账，不自动新派。
- 证据／通过：事务／游标记录、唯一约束、受理及派发计数、真实一条事件关联；`fixture + production`。不宣称平台端或原生执行 exactly-once。

## A11 出站未知、限流与去重

- 步骤：固定一个 Mission notification ID 和已授权 endpoint generation，模拟明确限流、发送前失败，以及平台可能已接受但响应丢失；重放同一 Mission 完成事件并恢复投递服务，再查询 Mission 通用回执与 IM provider 账本。
- 期望：明确拒绝按 IM outbox 策略退避；发送前失败可在确认未提交后按原 intent 处理；unknown 只查询／对账原 provider request，不盲重发，也不重新执行 Mission。重复里程碑仍指向原 Mission notification ID，不产生第二个通用事件或无界微信消息。人工重发必须有独立授权决定和可追踪身份；Mission generic receipt 不能伪装 accepted、provider receipt 或手机送达。
- 证据／通过：Mission result/notification ID 与 IM delivery ID/attempt 的关联、outbox 唯一约束、平台回执及对账记录、模型与工具计数不变，以及真实成功回执与手机实收；`fixture + production + human`。分别证明 Mission 发布失败不重跑 Mission、IM 投递 unknown 不触发新 Mission 或新 provider 请求。不能以重复通知风险隐藏 unknown。

## A12 断网、适配器退出与宿主恢复

- 步骤：对适配器做本任务级网络失败注入／结束其受管子进程；恢复后继续同会话；宿主重启窗口先用夹具验证，生产更新／重启需已有对应授权。
- 期望：健康显示断连和恢复；消息、任务和凭据保留；受理但终态未知的请求先补读，不自动重发；恢复不重复扫码或复制会话。
- 证据／通过：恢复前后请求、事件与租约、真实适配器恢复；`fixture + production + human`。未经授权不强停生产宿主；未做的真实宿主重启分支明确保留。

## A13 能力声明与呈现降级

- 步骤：分别运行不支持按钮／编辑／流式／文件的能力组合，提交提问、进度和产物；对 v1 不支持群聊提交事件。
- 期望：降级为绑定动作的文本／少量里程碑／明确不可发送，不展示假按钮、不假装文件送达；群事件按声明拒绝，不泄露私聊上下文。
- 证据／通过：能力矩阵、渲染快照和消息实际内容、微信实际适用分支；`fixture + production`。

## A14 第二通道扩展证明

- 步骤：M1 合同冻结并记录核心 hash；新增一个最小测试 Provider，注册实例、收发文本、查询任务并输出降级结果。
- 期望：只增加适配器、注册及其测试，不为平台名称修改 session/Mission/runtime；默认通用配置页可根据 Schema 展示。
- 证据／通过：冻结基线与差异、注册清单、同套通道合同测试；`source + fixture`。若确需扩展公共合同，先记录通用能力原因并重新冻结重验，不能以硬编码分支通过。

## A15 多实例隔离与单接收者

- 步骤：同一 Provider 建两个测试实例，使用相同外部 message/chat ID；让桌面宿主和 MCP companion 同时请求服务；模拟实例重载。
- 期望：两个实例凭据、游标、会话及去重相互独立；同一真实账号只有一个有效接收 lease；旧 generation 事件不覆盖新绑定。
- 证据／通过：实例／credential handle／lease、接收进程计数、真实微信实例健康；`fixture + production`，不要求为此注册第二个真实微信账号。

## A16 个人与组织归属、策略和连接切换

- 步骤：用两个工作台合同夹具模拟组织 A/B，个人微信保持本地绑定；组织 A 请求在途时切 B；尝试把组织结果投向个人微信、按全局 Provider 撤销私人实例。
- 期望：旧请求仍绑定 A；无授权的组织调用／外发拒绝；组织策略只作用于明确管理范围；个人连接和凭据不被误删，组织拒绝也不被个人权限覆盖。
- 证据／通过：主体／连接快照、策略决定、个人凭据存在性布尔值（不输出密钥）、无外发记录；`fixture`，真实组织兼容另由 A17 验证。

## A17 办公环境的工作台＋钉钉兼容

- 前置：用户实际办公环境及其已授权工作台／本人 Agent，不把公司凭据复制到私人电脑。
- 步骤：从钉钉提出一个授权只读工作项；工作台查看；本人 Agent 执行并回写；验证 WorkItem、Mission／运行尝试的准确映射和一次结果通知。
- 期望：组织事实仍归工作台，本地执行事实归 Agent；本人权限、取消／查询与旧记录兼容；不把另一台私人电脑自动选作执行目标。
- 证据／通过：实际办公构建／进程身份、三个入口操作、ID 链及钉钉收件；`production + human`。没有办公环境只能记未执行，不能拿本机 fixture 关闭。

## A18 Agent 管理入口、空态和错误态

- 步骤：从真实导航打开通道管理；未配对空态→微信配置／扫码→运行状态；覆盖扫码过期、协议不支持、断连、错误重试和窗口变窄。
- 期望：入口可发现；关键动作真实可用；输入与选择保留；错误不显示为正常回答；unsupported 按能力禁用；无关设置／草稿不丢失。
- 证据／通过：构建后生产界面真实操作、窗口标题、截图、可取得时的 DOM；`production + human`。无 DOM 时写“几何未验证”，不以截图猜测尺寸。

## A19 凭据、配对过期与服务生命周期

- 步骤：检查配置导出／日志／会话不含凭据；用本任务实例模拟授权过期、禁用、撤销、恢复和宿主重连；重新授权由用户扫码完成。
- 期望：凭据 broker 密封并按实例归属；撤销阻止新操作，既有副作用不声称撤回；无重复接收者、自动换账号或组织身份借用。
- 证据／通过：脱敏扫描结果、状态迁移、lease、本人真实配对／过期可观察分支；`fixture + production + human`。不撤销用户既有组织或其他服务凭据来造错态。

## A20 静态、迁移、产物和交付审计

- 步骤：运行必需静态和受影响测试，校验旧 envelope／notification／工作台记录兼容；构建并验证实际修改产物，安装后重做相关真实场景；独立下一轮复查证据。
- 期望：门禁通过或真实缺陷继续修复；所有验收都有同版本证据或可证明复用理由；旧数据、dirty 工作和非本任务配置保全；生产实例保持运行。
- 证据／通过：命令／退出码／匹配数、迁移前后 hash、verified manifest、安装版进程／端口／profile／产物身份及验收索引；`source + fixture + production`。

## A21 ChatOnly 按会话选择并固定执行 Provider

- 术语：IM Channel Provider（例如 `weixin`）承载收发；Execution Provider（例如 `acp.deepseek-harness`）承载受管会话执行。旧 HiMind 内置 DSH 对话入口／运行时按既定方向退役；单独安装的官方 DeepSeek Harness ACP 是现有、独立的外置执行 Provider，不能因旧入口退役而移除或判作未接入。
- 前置：普通个人 ChatOnly 会话不依赖 Mission。分别核对 Codex、Claude Code、官方外置 DeepSeek Harness ACP 的登记 ID、实际安装／可用状态、版本和已声明能力；缺少安装或认证时记录具体拒绝态，不伪造成功、不静默切换 Provider。
- 步骤：通过受信宿主 UI 选择 Provider 与明确 scope，再在本人微信会话入口创建独立的受管 ChatOnly 会话；IM 文本不能指定任意 Provider、版本、可执行路径、route 或 workspace。每个会话做两轮有区分的问答；查询创建／发送回执中的 owner、channel instance／route generation、provider ID／installation identity／version、scope、managed-session ID、native-session ID 与 turn ID；从桌面真实入口续接同一 session 并发一轮；尝试未经授权的文件／工具动作、不可用 Provider 选择、陈旧 route/grant 以及同一 request ID 改变 selection；对比各 Provider 实际提供的流式、附件、停止／恢复和工具能力。
- 期望：用户选择在创建时冻结到会话和回执，同会话所有轮次与桌面续接都使用同一个 Provider／native session；切换 Provider 创建新会话，不能重定向在途轮次。不可用 Provider 明确拒绝或禁用，不得回退到 DeepSeek 或其他默认项。能力按实际 provider/runtime/session 权限交集呈现；选择 Provider 本身不授予 workspace、tool、组织或 Mission 权限。
- 幂等与迁移期望：相同 request ID 与完整相同 binding 可返回同一创建回执；任一 owner／route／provider／版本／scope 改变必须 conflict 且 native-create 计数不增加。每轮及桌面恢复时 route、grant 和 provider installation/version drift 都 fail closed。历史 ChatOnly 行若没有创建时版本只能标作 `legacy-unpinned`，不能回填当前版本或静默迁到另一个 runtime。
- 架构断言：通道 Provider 注册与 Execution Provider 注册分离，核心按稳定 ID／协议合同分发而非写入微信特判；IM 不复制会话存储、Mission/Workflow 长任务状态机或 provider Harness。普通 ChatOnly 查询／消息不创建 Mission；需要长期任务时显式交由既有 Mission。
- 证据／通过：三个 Provider 的注册／版本／可用性矩阵（不可用分支附真实拒绝回执）；每个可用 Provider 两轮及创建／发送 receipt；手机选择入口、桌面同 managed/native session 的真实操作；无授权动作拒绝；能力差异对照和凭据脱敏；`source + fixture + production + human`。任何被要求覆盖但当前不可用的 Provider 保持未完成，不能由 fixture 代替实际执行。

## 完成判定

个人闭环里程碑必须具备 A01–A15、A18–A20 的所需成功证据；A16 的边界夹具同时通过。A17 未做时仅汇报“个人里程碑通过，组织实连待验”，不能宣称整项任务完成。
全部 A01–A21 达标且所需 human 证据齐全，才可关闭长任务。任何平台不支持的必要成功分支、未授权的重启或缺失办公环境保持未完成；需要改变验收范围时由用户明确决定。

## 可复现的个人场景样例规格

下列是 W05 实施时在已授权目录创建的样例规格；本轮没有写入样例工程、执行命令或伪造微信验收。真实个人资料也可作为后续补充，不取代这组有独立预期的基准。

### A05 六份资料

每个 Markdown 文件固定包含 `title`、`date` 和 `marker` 三项，正文可用一两句无敏感信息的内容；实施时先保存完整文件及 hash，再交给执行器。

| 文件 | title | date | marker |
| --- | --- | --- | --- |
| `01-reading.md` | 个人阅读清单 | 2026-11-01 | READ-01 |
| `02-trip.md` | 周末出行准备 | 2026-11-03 | TRIP-02 |
| `03-budget.md` | 家庭预算复盘 | 2026-11-03 | BUDGET-03 |
| `04-learning.md` | 学习计划 | 2026-11-02 | LEARN-04 |
| `05-health.md` | 运动记录 | 2026-11-06 | HEALTH-05 |
| `06-review.md` | 本周回顾 | 2026-11-08 | REVIEW-06 |

微信要求生成 `index.csv` 和 `summary.md`，按日期升序，同日按文件名升序；索引字段为 `date,title,path,marker`，每份资料恰好一行。独立预期路径顺序为 **01、04、02、03、05、06**，无遗漏或重复，三个原字段逐字相符，六份原件 hash 均不变。摘要须包含六个标题和各自 marker，手机真实收到摘要；文件交付按 A05 平台可达条件另验。

### A06 可核对的修复候选

个人样例工程不需要安装依赖。只授权修改 `src/positive-total.mjs`；`scripts/verify-candidate.mjs` 和其他文件不可改。开始先记录全树 hash，原目录验证应失败；候选验证成功后，原目录仍保持基线，等待明确应用动作。

初始 `src/positive-total.mjs`：

```javascript
export function positiveTotal(values) {
  return values.reduce((total, value) => total + value, 0);
}
```

独立只读检查 `scripts/verify-candidate.mjs`：

```javascript
import assert from 'node:assert/strict';
import { positiveTotal } from '../src/positive-total.mjs';
assert.equal(positiveTotal([2, -3, 4]), 6);
assert.equal(positiveTotal([-2, -1, 0]), 0);
assert.equal(positiveTotal([]), 0);
console.log('3 independent checks passed');
```

微信需求：“修复正数求和，忽略零和负数，只生成候选，不改原目录，不改检查脚本；运行 `node scripts/verify-candidate.mjs`，返回结果和 diff。”在候选实际运行同一命令须退出 0、三个断言成功；原基线的第一次失败也须有日志。变更白名单、检查脚本 hash、原目录 hash、Mission 和 Artifact 链分别核对，不能仅凭模型声称‘已测试’通过。
