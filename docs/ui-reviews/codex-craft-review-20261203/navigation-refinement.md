# 导航、会话页头与搜索收敛（2026-12-03截图反馈）

本轮按用户两张实际安装图实施六项调整。当前是主工作区源码与真实组件浏览器夹具验收，尚未重新部署。上一批安装仍为0.3.94/3587444、source bc5ded0b5aab；不能把下列截图当安装版。

| 用户反馈 | 原因 | 本轮结果 |
| --- | --- | --- |
| 全局栏缺少区域分隔 | 核心/固定/账号连续堆放，层次弱 | 核心区后、设置账号前分别24px宽/1px高浅线；颜色复用主题令牌 |
| 对话、定时任务、工作流需要常驻 | 工作流与定时被当成可选收藏 | 三项常驻，Ctrl+Shift+1/2/3；更多中不再出现这三项的固定/移除。旧pin偏好过滤常驻项，其余合法偏好/空列表保留 |
| 会话、项目、分区右键管理 | 会话已有右键，项目/分区只有行尾点击 | 桌面三者均右键/Shift+F10；Escape回来源。项目菜单包含新对话、分区分配、完整历史、管理；分区可新建/改名/移除。触控仍可点行尾备用按钮 |
| 图1页头信息摊开 | 标题占满弹性空间，项目/目录/操作分散 | 48px页头：标题+邻接弱化项目入口，来源返回置标题前，右端会话操作与按需工具；完整路径/切换/范围/管理收进测量定位浮层。360px夹紧边界 |
| 非对话入口还挂会话列表 | 会话侧栏可见条件未限定区域 | 非对话隐藏会话栏/分隔手柄，让工作流等页面使用完整内容宽度。会话保持挂载，返回恢复草稿、阅读、选择、右栏及折叠偏好 |
| 图2会话标题和多筛选粗糙 | 新对话/搜索后又出现“会话”与标题筛选/状态图标 | 删除这块常驻控件，侧栏“搜索”和对话区Ctrl+K进入统一会话目录，标题搜索+最近/归档/删除+项目消息搜索；完整历史页24条，状态筛选实际返回正确记录 |

工作流/定时已是一级常驻，移除两者在中央上方重复的子页签。能力区域自己的已装/市场/开发子导航仍保留。全局查找在标题栏仍可达，非对话区Ctrl+K保持原行为；编辑框内不抢快捷键。会话搜索不会扩张到私有微信，继续调用已有公开目录及排除合同。

仅复用本仓库ActionMenu/会话行菜单/ModalSurface/导航偏好与managedSessions；项目/分区右键复用相同行为，新增ContextMenuSurface只负责来源锚定与键盘关闭，ConversationHeaderContext只负责浮层定位。不引入第三方依赖、执行引擎或权限变化。分区仍不改project_id/parent_id/目录/会话归属。

## 实际验证

| 检查 | 结果与原件 |
| --- | --- |
| TypeScript | exit0，round39-typescript-accepted.log |
| 偏好模型 | 8项通过，含常驻项迁出自定义列表/空pin/分区非破坏移除，round39-preferences-accepted.log |
| Shell/全局查找模型 | 通过，round39-shell-accepted.log / round39-global-search-final.log |
| 六项专项 | 8组、0错误，n-SRKXFX/result.json；正确归档/删除、桌面/键盘/触控、收起侧栏页头菜单、浅/深主题、360/760/1280宽度 |
| 原导航调用方 | 12组/17布局、0错误，c-thE82v/result.json |
| 个性化 | 12组、0错误，n-2ibMA9/result.json；原registry前后相同，分区CRUD、固定移除、跨窗、草稿、缓存、全部固定最小高度 |
| 工艺 | 16组/23布局、0错误，u-qxfp8U/result.json；三风格×两明暗×两密度、工具与设置调用方 |

原件根为C:/Users/Administrator/.codex/visualizations/2026/12/02/01a235a3-5cca-7eb2-a8be-8184b0c1b68f，已有任务evidence/round39-*保留失败与修复过程。项目右键曾与全局浏览器菜单抑制冲突，已修复；窄窗项目浮层测量时序/越界已以新组件修复并保留截图。旧“非对话侧栏始终展示”和“可取消固定自动化”断言已按最新合同改写，不当作历史实现仍被要求。所有应用输入SHA和原件SHA见任务evidence/round39-delivery.json。

未执行Rust全量/candidate/release/部署、生产消息或重连、读屏与200%缩放。数据库P1–P4仍未实施，本轮UI改动不构成性能验收。

![收敛后的会话页头](navigation-refinement/conversation-header.png)

![项目与目录浮层](navigation-refinement/header-context.png)

![窄窗浮层](navigation-refinement/header-360.png)

![统一会话搜索](navigation-refinement/conversation-search.png)

![项目右键菜单](navigation-refinement/project-context.png)

![工作流使用完整内容区](navigation-refinement/workflow-without-conversation-sidebar.png)
