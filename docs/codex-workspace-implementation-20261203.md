# Codex 对齐信息架构实施 · 2026-12-03

状态：开发与冻结版本定向验证完成，本机生产部署进行中。

本次按用户明确的 Codex 方向，替代原四模块平级导航。主窗口使用单一项目/会话侧栏，中央保持当前对话，右侧工具区按需打开。普通启动进入对话，显式 Mission 和设置链接仍按原目标打开。

实现内容：
- 主侧栏顶部新对话、搜索；自动化、能力与工具及更多入口紧凑排列。置顶、项目、最近会话占主体，底部固定设置和账号。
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

宿主根：C:/Users/Administrator/.codex/visualizations/2026/12/02/01a235a3-5cca-7eb2-a8be-8184b0c1b68f。

冷Vite首次10秒导航超时已保留c-VO6B2V，调长启动超时后原断言通过。主树大套件在既有PDF预览Promise.try兼容点失败；旧remediation依赖已替换窄窗导航而失败，均不计完整套件成功。本次未改PDF实现，未把夹具当作真实模型、微信网络或生产验收。读屏与200%按用户约定排除。

## 本机生产部署

用户指定scripts/deploy-working-tree.ps1。首次安装使用13个显式定向Rust筛选器，无SkipTests/SkipFrontend；13组42项实际通过、0失败、0忽略，脚本42项检查通过，耗时2301720ms。该入口是本机工作树开发安装，不产生candidate或verified manifest，不用于正式发布。

部署原件：F:/HiMindAgentBuilds/approval-settings-sync-v1/dev-install/20261203T003435-5f5227cf871f。源提交aeb20857d143b037de27df78fdce46dd85daff03，源哈希以本轮result.json为准（前缀5f5227cf871f）。

首次安装版已现场确认单侧栏、恢复原会话、自动化往返、设置四组十二分类，以及Paper跨窗同步。最后恢复用户原Graphite/跟随系统/紧凑/16px。安装版发现列表行尾图标的命中区造成4px横向溢出，补修仅改变history rows的overflow；新12组场景全部通过。

末次补安装原件：F:/HiMindAgentBuilds/approval-settings-sync-v1/dev-install/20261203T011753-6a0676e74300；源码哈希6a0676e74300ce349652ffac0171bbdd78969e49db39211fafe5fd1af5559113。原生694个输入逐项未变，13组42项原始成功日志按SHA-256核对后复用，审计在现有长任务evidence/codex-native-reuse-final.json；末次安装不把这些测试写成本轮新执行。前端构建/check:ui、格式、四程序release构建、源码稳定及安装门禁仍重新执行。

交付门禁复核：当前用户Goal明确要求合法manifest，优先于此前开发安装记录。现有正常开发安装继续完成，随后集中执行合法candidate，再由工作区scripts/deploy-local.ps1消费其verified manifest部署同一产物。旧2026-11-25完整基线的原生累计输入与当前版本不同，不能冒用local仅前端增量准入。升级全量是为补齐完整原生/适配器回归与合法产物身份，未把定向通过当作candidate成功。

最终合法manifest、四EXE哈希、进程/端口、Runtime/MCP与横向滚动修复的实际界面待完成后填写。未完成前不宣称交付。

截图与几何：[评审样张](ui-reviews/codex-workspace-20261203/README.md)。回滚：本轮相关源码写前副本在现有长任务evidence/codex-alignment-baseline；部署脚本保留四程序备份与失败自动恢复。
