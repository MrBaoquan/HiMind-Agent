# 会话数据库分页与规模性能实施批次（2026-12-03）

用户已要求纳入当前信息架构长任务。本批独立于 UI 工艺交付：先完成远程同步与可重复基线，再按 P1 → P2 → P3 → P4 推进。当前完成的是 P0 的 SQL 诊断基线与调用方分析；数据库分页、快照改造、原生规模验收仍未完成。不会因这项安排恢复全量、candidate、release 或部署。

## 当前基线与问题

任务累计基线仍为 aeb20857d143b037de27df78fdce46dd85daff03。2026-12-03 main 快进远程 358744434418a5a7f9a150891553f2f579a2a249（feat(environment): 统一外部环境存储与能力归属身份），保留全部本地开发改动。性能原件在现有任务 evidence/round37-catalog-sql-baseline.json 与同名 .log、.py；不是可部署收据。

| 链路 | 已核对实现 | 需要改变 |
| --- | --- | --- |
| 主侧栏 / 完整历史 managed_list | src/session_service.rs → LocalRunLedger::session_catalog → session_catalog_read；无 SQL LIMIT，Rust 消费所有匹配行计算 total 后截页 | 数据库过滤、COUNT 与页读取分离；页外不还原会话绑定/标题，保持返回合同 |
| 项目/工作快照 | app/work_catalog.rs → session_catalog_search_page 首次调用 session_catalog_read(usize::MAX) → 全部 JSON 元数据 → 16MiB 检查 | 不能依靠 legacy LIMIT 修复；快照初建与存储必须有界，保留冻结内容 |
| 项目活动 | WorkspaceProjectOverview.tsx 调 readWorkConversationSnapshot，读完全部200条页后才 setSnapshot | 首页渐进呈现、明确部分覆盖、加载更多及取消/重试 |
| 工作页 | useWorkCatalog.ts 已首取100、显式loadMore | 复用已有逻辑，不重复声称全页阻塞；继续检查合页与覆盖状态 |
| 当前项目对话 | 正文另取100，项目组5、历史24 | 保留不同职责，按身份共享只读缓存、合并重复请求；不共享草稿/权限错误缓存 |
| 状态刷新 | session_work_catalog 用有界返回，但活动判定仍含事件子查询 | P4采样定期刷新耗时与查询计划，避免只优化目录后仍有后台阻塞；不在首批扩展到Mission引擎 |

现有 idx_managed_sessions_project_updated 是 project_id, updated_at DESC（TEXT）。当前 CAST 数值排序、跨表 pinned，以及 (? IS NULL OR …) 过滤使基线全局和项目请求都 SCAN s，并使用临时 B-tree 排序；事件首消息虽用 session_id/sequence 索引，仍对大量行提取 JSON。

## 已实际运行的 P0 SQL 诊断

隔离目录 F:/HiMindAgentBuilds/catalog-scale-v1/tmp/round37-<uuid>，通过仓库 run-python.ps1 使用受管 CPython。采集器从当前 Rust 文件提取实际 SELECT/过滤表达式，从当前 schema 提取所用表和已有索引，不读或写生产数据库。100项目；混合自定义/首消息标题、中文/ÉTÉ路径、置顶、归档、删除、私有排除、每会话4条事件且1%有36条；10万会话含43.2万事件，夹具文件约118.4MiB。

每场景连接重开一次、10次热样本。下表为首次24条、80%深页、Unicode搜索及一个项目过滤。单位ms，p95是10个样本的nearest-rank第10值。

| 会话规模 | 首页p50/p95 | 深页p95 | 搜索p95 | 单项目p95 | 首页应用层读取 / 返回 |
| --- | --- | --- | --- | --- | --- |
| 1,000 | 3.31 / 3.59 | 3.94 | 4.52 | 0.11 | 939 / 24 |
| 10,000 | 46.49 / 49.31 | 53.04 | 54.37 | 2.26 | 9,396 / 24 |
| 100,000 | 564.98 / 628.40 | 568.76 | 570.33 | 24.41 | 93,970 / 24 |

这是 Python sqlite 执行相同目录 SQL 的诊断，消费循环模拟当前截页。它不是 rusqlite/API/UI 延迟，不把重开连接称为磁盘冷缓存。Python lower不代替Rust Unicode合同验收；tracemalloc仅为Python分配，不含SQLite原生内存/RSS。私有表夹具只含所查询的session_id。原生API、峰值RSS、快照容量和并发变化仍在P4，现阶段不能宣称规模验收通过。

## 实施顺序与结束条件

### P1 · managed_list 真正 SQL 分页（下一实施批次）

范围仅限目录读路径及识别出的调用方。先补合同矩阵，再实现 COUNT 与 LIMIT/OFFSET，同一读事务保证单次页与total一致。按实际参数生成可绑定的谓词（无字符串插值用户输入），避免全用可空OR而无法选索引。无搜索时先选本页有序身份，再读该页标题；COUNT不读取事件或还原完整绑定。默认排序继续 pinned DESC、数值updated_at DESC、session_id ASC；offset兼容不承诺跨请求冻结，新的工作快照继续承担冻结合同。

Unicode标题子串查询保留 Rust str::to_lowercase + contains 的精确语义；不替换成 SQLite ASCII lower/LIKE，不把%/_误当通配符，不静默改成FTS分词。优先评估当前 rusqlite 的 functions API 注册 deterministic Unicode函数，限定目录连接，维持相同标题回退和NULL行为；搜索总数仍可能扫描匹配范围，明确区分“SQL返回有界”与“数据库总工作量有界”。如果测量仍超标，再进入P2标题投影，不能伪称加LIMIT即可消除全扫描。

验收：1/24/200条、首/深/末/空页、精确total和next_cursor、同updated_at/置顶稳定排序、项目含子范围、归档/删除/恢复、私有隔离、Unicode路径别名、空标题/120字符自定义/首消息80字符回退、É/中文/İ/Σ/emoji搜索、参数拒绝。对每种参数组合保存EXPLAIN及SQL行数；无搜索页外不做标题事件JSON读取，应用层页读取不超过limit。旧API响应字段和错误码保持。

### P2 · 标题读取与稳定快照资源上界

先复用现有事件/组织表权威语义，以测量决定索引或持久投影。投影只储安全元数据，幂等增量回填，覆盖历史/新增/改名/清空标题及崩溃重开；不重复保存正文、凭据或建立新会话权限源。索引必须以EXPLAIN、读写代价和磁盘增量选型，不能仅为CAST机械加索引。

工作快照必须冻结成员、标题与排序，不能换成每页读取实时表而沿用旧snapshot_id。优先评估事务内流式生成、磁盘承载的短期只读快照，JSON仅组装请求页；不在进程内先收全量再检查16MiB。初建仍可能O(n)，分开报告首次和后续延迟。保留work:v1旧游标在有效TTL内的兼容，或明确版本/拒绝重取；ledger/scope/query绑定、15分钟TTL、最多8个及现有16/32MiB内存预算继续约束，新磁盘预算单独设定并测试驱逐/重启清理。不得以扩大常量掩盖全量JSON复制。

翻页时重新校验删除和私有归属；omitted计数、next_cursor边界不漂移；删除后不回传被冻结的私有标题。测试新建/重排/改名/删除/转私有/跨ledger和scope/过期/损坏/预算驱逐、低磁盘错误与恢复。不以保留旧快照为由长期持有数据库读事务影响写入。

### P3 · 项目活动渐进呈现与请求复用

复用 useWorkCatalog 的首屏+loadMore 和 mergeWorkConversationPage 的snapshot/total/重叠校验。WorkspaceProjectOverview首批读到即可展示；后续批次可取消、重试、刷新且保留已读结果，显示“已加载/总数、仍有更多”，不能把部分集当全量排序/筛选统计。先允许显式加载更多，避免后台无界自动读完。返回项目活动保留身份、筛选、页码、选择与滚动；切项目/含子范围变化不合并旧快照。

主侧栏5/历史24/当前项目100的请求按用途保留，但同scope/params/revision的重复请求可合并，缓存有容量、失效与跨窗口规则。项目真实parent_id、目录绑定、草稿、右栏和私有微信合同不变。补延迟第2页、500页数据、快速切项目、失败/过期/取消与返回浏览器场景。

### P4 · 原生规模与UI闭环

在独立受管dev环境，用实际LocalRunLedger/schema/rusqlite执行1k/10k/100k；另设标题缺失/事件重、长标题、不同项目分布和深页数据。每个关键场景至少30热样本，预热和连接重开分开；记录OS/CPU/内存/磁盘、SQLite和工具版本、源码哈希、seed、查询计划、DB步数/返回行/标题提取次数、进程峰值RSS、p50/p95和原始样本。冷磁盘只在可控方法下测量，不清系统缓存影响其他任务。规模生成和计时不进日常默认测试。

初始工程目标（尚未达到）：10万会话下managed_list首24条含准确total热p95≤200ms、深页≤300ms；Unicode搜索≤500ms或明确记录扫描成本及后续索引项；无搜索标题还原≤页大小；工作快照首次p95≤1000ms、后续页≤100ms、堆上元数据在原16/32MiB预算内且不随页外完整对象增长；浏览器收到首响应后≤100ms呈现首屏，不等待所有页。1k基线退化超过20%且绝对增加超过5ms需定位。首轮原生基线若证明预算不合理，记录测量和取舍，不能改数字后宣称通过。

完整首屏链路还测session_work_catalog五秒刷新，区分目录IO、快照创建、IPC、React渲染与背景轮询；项目/会话当前状态不可用时保持unknown语义。测试期间执行归档/删除/改名/新增/转私有，核对不重复/漏项及授权再验证。最终报告分别列SQL诊断、原生API、浏览器夹具和安装版观察，未经合法部署不宣称生产改善。

## 成熟实现与复用选择

本批参考 rusqlite 仓库固定0.32.1（Cargo.lock；MIT，已读本机crate LICENSE及src/functions.rs官方示例），现有features为backup/bundled。上游create_scalar_function/FunctionFlags → P1目录连接Unicode匹配 → 必须保留Rust Unicode lower与子串语义 → 非ASCII/空值/特殊字符与旧结果逐项等价验证。当前只完成API适用性评估，尚未启用functions、引入或移植代码，不能称已集成。

本仓库现有session_catalog_snapshot的冻结/权限再校验 → P2有界资源实现 → 保留scope/ledger/TTL/omitted；现有useWorkCatalog与mergeWorkConversationPage → P3渐进读取 → 保留取消/去重/失败与返回。无需引入新客户端或第二目录系统。FTS与普通LIKE未采用：不能等价于现有任意Unicode标题子串合同。T3 Code/Codex是导航交互依据，本批数据库决策不声称读取其未核对的存储实现。

## 定向验证与部署边界

P1/P2选择store::local_runs::session_catalog::tests::、session_catalog_snapshot::tests::、相关channel_session_profiles私有排除、session_service managed_list调用方与app::ui::work_catalog::tests::；匹配数必须大于0，Rust --test-threads=1。P3选择TypeScript、check:work-pagination、项目活动与工作页/导航调用方浏览器，不全前端重复扫。若新增投影/迁移影响其他写入者，先分析session_events、binding注册和组织更新等所有写入方，再扩大定向集；覆盖仍不可界定时记录具体缺口，用户未恢复前不启动全量。

P0已完成SQL诊断，原生规模计时和P1/P2/P3/P4实现保持未完成。每批继续现有task/progress/state记录，不另建审批系统或定时任务。B5安装依然因缺合法manifest且用户暂不全量而暂缓；禁止用本基线或普通affected结果替代构建部署门禁。
