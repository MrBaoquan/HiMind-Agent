# Codex 对齐信息架构实施 · 2026-12-03

状态：先前开发安装记录保留；最新UI整改与常驻全局窄栏在主树实施，尚未部署。用户明确暂不全量，候选与manifest部署暂缓。

最新用户明确确认全局窄栏 + 项目/会话侧栏 + 中央对话 + 按需右栏，替代此前取消外侧轨道的过度判断。下面安装与验证条目是前序历史结果，新结构验收以最新UI整改报告为准。普通启动进入对话，显式 Mission 和设置链接仍按原目标打开。

实现内容：
- 全局窄栏顶部对话、自动化、能力与工具、更多，底部设置/账号；会话侧栏仅新对话、搜索、置顶/最近/项目，可独立折叠。
- 项目行可新建草稿、进入项目管理；项目展开按身份保存，首次仅展开当前项目。会话行保留执行/等待/失败/未读状态及原菜单操作。
- 辅助页面保持会话导航。返回或切换会话保留独立草稿、阅读与工具状态；新对话仅准备草稿，不隐式创建执行器会话。
- 桌面侧栏默认260px，可调220—360px；900px以下使用模态抽屉，支持Escape/回焦和背景隔离。
- 设置保留四组十二项、字段搜索及旧链接；统一分类/表单留白和选中层次。HiMind、Graphite、Paper 的预览呈现相同会话布局，保留明暗、密度、字号和跨窗口同步。

## 参考与采用边界

主要产品参照为官方 Codex 桌面端。T3 Code固定baf8956263d5dfcafb3ce6396144a8edde347389（MIT），读取Sidebar、mainAppLocation、rightPanelStore；Codex Host固定f8a4e6f99f40572d5b9dc09a43c0632d1507b740（LGPL-3.0），读取SidebarRoot、AppFrame、workspace/stores、sidebar-right/stores。借鉴持续会话导航、辅助页返回及会话工具上下文，不复制上游代码。

HiMind沿用自己的Mission、执行器权限、私有通道及结果事实源。导航调整没有新增执行、恢复或正式终态引擎。

## 源码与验证

主工作区F:/WebProjects/项目看板/himind-agent包含其他并行开发。部署从已安装版本的精确冻结源码6c29263ae027开始，仅移植本任务前端差异至F:/HiMindWorkspaces/agent-codex-ia-20261203；694个原生/脚本/合同/集成输入与旧安装基线一致。主树保留其他任务新增的会话搜索及侧会话开发，不夹带到本次安装。

| 本轮实际检查 | 结果 | 原始证据（宿主输出根下） |
| --- | --- | --- |
| TypeScript、生产Vite | 通过 | codex-frozen-build.log、b-B4yI9c |
| check:ui | 通过 | 部署目录frontend-checks.log |
| 单侧栏、辅助页、状态、菜单、草稿、真实鼠标拖宽/重开、窄窗焦点、侧栏无横向滚动 | 12组通过/17组合，0错误 | c-apI0H8/result.json |
| 设置字段搜索、重复定位、分类职责、最小窗口 | 21组通过 | s-fOVI7d/result.json |
| 三风格×两明暗×两密度、对比度、多窗口、存储失败 | 6组通过/12组合 | a-MBVaoe/result.json |
| 首用、未登记目录、草稿冲突与错误保留 | 4组通过 | c-sHfCqO/result.json |
| 结果路径、重试、请求身份、回滚/恢复及引用 | 23场景通过 | codex-frozen-results/result.json |
| 审批状态及辅助页往返、窄窗布局 | 3项通过 | c-31P3wX/result.json |
| 辅助页会话行菜单、窄窗菜单、项目管理入口 | 3项通过 | c-WQGxle/result.json |
| 主树原有私有微信/全局搜索/来源返回/外观同步 | 4/5/4/4组通过 | p-0jxPUN、g-rl8mvk、n-Qt3dlY、a-hIqZ6g |

2026-12-03 10:33—10:34 在用户限定的前端范围内实际复跑：TypeScript通过；导航/草稿12组与17布局通过（c-hewmqC），设置21组通过（s-0LysN9），外观6组与12组合通过（a-BdC0LY），均无页面错误。没有重跑Rust、candidate或安装。四份原件日志分别为codex-scoped-types-final.log、codex-scoped-navigation-final.log、codex-scoped-settings-final.log、codex-scoped-appearance-final.log，汇总见既有长任务evidence/codex-scoped-final-results.json。

宿主根：C:/Users/Administrator/.codex/visualizations/2026/12/02/01a235a3-5cca-7eb2-a8be-8184b0c1b68f。

冷Vite首次10秒导航超时已保留c-VO6B2V，调长启动超时后原断言通过。主树大套件在既有PDF预览Promise.try兼容点失败；旧remediation依赖已替换窄窗导航而失败，均不计完整套件成功。本次未改PDF实现，未把夹具当作真实模型、微信网络或生产验收。读屏与200%按用户约定排除。

## 本机生产部署

用户指定scripts/deploy-working-tree.ps1。首次安装使用13个显式定向Rust筛选器，无SkipTests/SkipFrontend；13组42项实际通过、0失败、0忽略，脚本42项检查通过，耗时2301720ms。该入口是本机工作树开发安装，不产生candidate或verified manifest，不用于正式发布。

部署原件：F:/HiMindAgentBuilds/approval-settings-sync-v1/dev-install/20261203T003435-5f5227cf871f。源提交aeb20857d143b037de27df78fdce46dd85daff03，源哈希以本轮result.json为准（前缀5f5227cf871f）。

首次安装版已现场确认单侧栏、恢复原会话、自动化往返、设置四组十二分类，以及Paper跨窗同步。最后恢复用户原Graphite/跟随系统/紧凑/16px。安装版发现列表行尾图标的命中区造成4px横向溢出，补修仅改变history rows的overflow；新12组场景全部通过。

末次补安装原件：F:/HiMindAgentBuilds/approval-settings-sync-v1/dev-install/20261203T011753-6a0676e74300；源码哈希6a0676e74300ce349652ffac0171bbdd78969e49db39211fafe5fd1af5559113。原生694个输入逐项未变，13组42项原始成功日志按SHA-256核对后复用，审计在现有长任务evidence/codex-native-reuse-final.json；末次安装不把这些测试写成本轮新执行。前端构建/check:ui、格式、四程序release构建、源码稳定及安装门禁仍重新执行。

末次开发安装已PASS：29项脚本检查通过、0失败，耗时1265624ms；独立复核四文件安装哈希、18181监听进程与HTTP身份均匹配，生产0.3.94/connected/Worker online。原件审计evidence/codex-overflow-dev-install-audit.json。用户物理Escape停止Computer Use后提出UIA替代，改用只读Windows UIA RawView读取678节点、八关键控件可见；原生PrintWindow截图已目视确认侧栏底部无横向滚动。证据为evidence/codex-installed-ui-readonly.json与评审目录installed-dev-graphite.png，全程没有注入输入。

合法manifest部署尚未完成。旧2026-11-25完整基线的原生累计输入与当前版本不同，无法通过local仅前端增量准入；本批定向测试和开发安装记录也不能替代candidate。所需的完整候选曾启动，原件F:/HiMindAgentBuilds/approval-settings-sync-v1/evidence/20261203T013912323-d89a5c1a，日志宿主codex-final-candidate.log；该次还遗漏扩展签名公钥与ID，不能作为可部署产物。

用户于2026-12-03 10:32明确暂时不希望全量。已安全停止本任务candidate及所属测试，保留原始日志与SHA，标记USER_ABORTED；中止前观察1789项通过、10项忽略、0项失败，没有完整测试汇总，不计candidate成功。停止前后生产PID111236不变，HTTP online/connected/Worker online；其他任务未停止。原件evidence/codex-user-aborted-full-tests.json。此前完整候选命令已加阻止执行提示，仅保留为历史准备，不会自动重启。

当前允许的开发、定向验证和实际界面检查均已收尾。在用户明确同意恢复前，候选、合法manifest生成及依赖它的部署步骤保持暂缓。恢复时需要显式配置两套生产公钥与ID，按仓库门禁完成候选，再由scripts/deploy-local.ps1消费同一verified manifest部署并复核安装版；没有手改manifest、伪造缓存或降级门禁。B5与原生Goal保持未完成，当前开发安装不冒称verified candidate。

10:37只读复核：安装版主程序SHA-256仍为9fa6ce5524b55ecb877efcc0860605236e77850c6e6cf014a5a5c434545ec0ff，生产PID111236保持在线；中止日志SHA及观察计数未变。本任务十个壳/设置/主题文件与已验证冻结版本逐项相同，无须重复业务测试或安装。

截图与几何：[评审样张](ui-reviews/codex-workspace-20261203/README.md)。回滚：本轮相关源码写前副本在现有长任务evidence/codex-alignment-baseline；部署脚本保留四程序备份与失败自动恢复。

用户追加的[UI二次审查](ui-reviews/codex-craft-review-20261203/README.md)已完成，列出12项布局/工艺问题并保留真实安装截图、41张场景截图与密度/分栏量值。本轮只审查，未修产品代码，未恢复全量或部署；不将原有行为回归通过解释为视觉质量已无问题。



## 最新主树UI整改（未部署）

U01–U12与用户确认的常驻全局窄栏已完成，见[最终报告](ui-reviews/codex-craft-review-20261203/remediation.md)。全局窄栏52/48px、项目会话栏独立折叠、1024px工具临时让位均有定向证据。最终类型检查通过，UI16组23几何/导航12组17布局/外观6组12组合/返回4组/草稿4组通过；同批设置21组按输入复用。原B5与全量候选部署仍暂缓，前序安装记录不能冒称本批已安装。

## 导航个性化与项目分区补充（未部署）

全局业务入口可固定/移除、展示分区CRUD与分配、扁平子项目、稳定项目会话引用及可搜索目录已实施。见[补充交付与性能分批边界](ui-reviews/codex-craft-review-20261203/navigation-personalization.md)。新增12组、原导航12/17、原工艺16/23、偏好6项及类型通过。未改Rust；SQL真正分页、标题索引、项目活动渐进展示另批，未规模性能验收。全量与部署仍暂缓。
