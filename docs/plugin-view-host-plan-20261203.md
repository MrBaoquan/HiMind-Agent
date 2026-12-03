# 插件视图内置、独立及切换方案

日期：2026-12-03。状态：首批源码已实现，定向验证推进中；未发布、未部署，真实Agent插件业务验收尚未完成。

建议由 Agent 维护一个插件视图宿主：业务页面与视图身份保持不变，宿主负责将它显示在主窗口或独立窗口。首批四个实际插件验证后再形成稳定扩展合同。切换以迁移同一个 WebView 为目标，不能用重新加载页面冒充无损切换。

这里的“内置”指界面嵌入主窗口。插件仍属于原外部扩展，独立版本、构建和分发；不复制进Agent，也不改变已有built-in/external唯一身份规则。

## 源码更新与基线

- Agent：当前工作树基于 `358744434418a5a7f9a150891553f2f579a2a249`，其中包含其他并行开发；本方案不接管这些修改。
- Extensions：已 `git fetch origin --prune`，`origin/main` 更新至 [b43c49499ff43bd509e28c80f8f61f2126df1071](https://github.com/MrBaoquan/himind-extensions/commit/b43c49499ff43bd509e28c80f8f61f2126df1071)。
- 原 `F:/WebProjects/himind-extensions` 在 `codex/character-assets`，有未提交修改且与主线分叉。未切换、覆盖、stash或合并它。
- 最新主线隔离检出：`F:/WebProjects/himind-extensions-plugin-view-host`。它是 Git worktree，不是另一份生产扩展配置；没有修改生产的扩展仓库根或安装插件。
- 最新主线六个插件声明了 UI：tech-radar、work-log、media-downloader、media-library、media-toolkit、media-studio。IOStudio当前没有view；原工作树未提交的角色插件不作为主线试点。

同步与清单原件：现有长任务 `evidence/round45-extension-update-and-inventory.json`。实际安装仍是第43轮，本批及第44轮源码未因本方案部署。

## 用户体验

1. 点击已适配的固定插件图标，进入主窗口的实际应用内容；再次点击聚焦原实例，不刷新页面、不重复初始化。
2. 插件应用目录保留搜索、全部、最近和固定。具体应用有自身导航时，默认收起目录二级栏，释放宽度；目录可独立展开。首批保留插件原有业务导航，不自动搬运其 DOM，也不同时强制展示两套列表。
3. 内置页头提供插件名称、打开方式和更多；主要切换动作只显示弹出图标，独立窗口提供收回图标；名称仅在tooltip/aria-label出现。不先做拖拽停靠、任意分栏、多级标签或布局编辑器。
4. 已在独立窗口的实例，从固定图标进入时聚焦该窗口。应用目录提供明确的“收回主窗口”；不会偷偷再建一个内置副本。
5. 收回后主窗口激活插件区域；独立窗口关闭默认收回主窗口但不抢主窗口当前焦点，后台任务继续。显式“关闭应用”才进入保存/关闭流程。
6. 切到对话、设置或其他应用，内置视图隐藏并保留状态。后台下载、AI作业等继续由原业务服务持有，不随视图隐藏、收回或关闭重启。
7. 内置/独立偏好按profile与插件view持久化；现存窗口的实际状态优先，不因首次迁移覆盖明确偏好。桌面快捷方式明确按独立窗口意图打开。
8. 未适配旧插件继续独立打开并明确标识。内置失败提供错误与独立打开操作；失败回退不自动重发插件业务请求。

设置页与插件采用相同导航语言，但第一方设置仍由主应用组件承载，无须经过插件桥接。本批不捆绑设置页迁移。

## 首批插件与验证目的

以下版本来自更新后的固定主线，不是已安装版本或可用性验收结论。

| 插件与版本 | 真实view | 用它沉淀的能力 | 必须保留的状态 |
| --- | --- | --- | --- |
| 开源热榜 0.6.5 | `com.himind.tech-radar` / `tech-radar.archive` | 最小阅读路径、筛选、外链、不同宽度及旧插件兼容 | 期次、分组、页签、滚动；再次打开不reload |
| 工作日志 0.21.7 | `com.himind.work-log` / `work-log.timeline` | 复杂导航、编辑、未保存状态和关闭保护 | 日期、当前视图、日志/计划草稿、未保存表单、选中项目 |
| 媒体下载 0.2.12 | `com.himind.media-downloader` / `media.downloader.main` | 运行中任务、隐藏后轮询节流、恢复查询、目录选择和浮层 | 链接草稿、任务ID、筛选、详情；不重新开始下载 |
| 媒体资源库 2.18.17 | `com.himind.media-library` / `media-library.browse` | 媒体预览、文件引用、插件会话SDK、AI作业和弹层复杂场景 | 当前库、选中素材、检索、编辑草稿、会话/作业ID；不重投模型 |

实施顺序为热榜 → 日志 → 下载 → 资源库。media-toolkit和media-studio先保留旧路径作为兼容对照。原生层用最小测试页面先证明迁移，再用上述真实页面验证，不能只做四个静态截图。

## 当前实现与可复用部分

| 已读取实现 | 现状 | 采用方式 |
| --- | --- | --- |
| `src/app/ui.rs::open_plugin_view` | 每view创建独立WebviewWindow；已有窗口再次打开会reload | 保留旧入口签名作为兼容适配，改由统一宿主找实例，reload成为显式动作 |
| `src/app/plugin_view_shell.rs`、`integrations/plugin-view/shell.js/css` | 宿主注入加载壳、标题栏、主题检测、视口补偿与窗口动作 | 依据承载模式控制外壳；内置隐藏独立标题栏、取消其高度补偿，独立恢复 |
| `src/app/commands.rs`的插件context、capability、close和schedule引用接口 | 从WebviewWindow label推导插件身份 | 改为来自实际调用WebView的受管实例身份，兼容旧window映射 |
| `integrations/plugin-view/conversation.js` | 顶层页面注入会话SDK，权限受原插件合同限制 | 保持顶层WebView及原SDK，不用iframe失效的桥接替身 |
| `frontend/src/pages/PluginApplicationsPage.tsx`、Shell/固定入口 | 目录内页只显示详情，具体打开走窗口命令 | 目录选中转为激活实际视图，保持原固定键和使用统计 |
| `NativeWorkspaceBrowser.tsx`与`src/app/ui/workspace_browser_native.rs` | 已处理原生child视图矩形、DPI、可见性和部分模态遮挡 | 借鉴边界与坐标实现；插件执行继续用现有Capability Gateway，不能复制一套浏览器IPC放开权限 |

官方依赖源码已检查：Tauri `2.11.2` 的 `Webview::reparent/set_bounds/show/hide`、`Window::add_child`；tauri-runtime-wry `2.11.2` 的 `WebviewMessage::Reparent`；Wry `0.55.1` 的 Windows `WebViewExtWindows::reparent`。许可证均为 `Apache-2.0 OR MIT`。采用方式是直接复用已依赖API，不移植上游源码；版本固定于当前Cargo.lock。

上游逻辑 → 本地插件宿主模块 → 必须保留的差异 → 验证：官方WebView迁移 → 拟新增 `plugin_view_host` → 原插件身份/权限/数据源不变 → 原生往返、失败回退、关闭和焦点；已有浏览器bounds → 拟新增前端 `PluginViewSurface` → 插件矩形只能由可信主页面指定 → DPI/遮挡/切页回归。T3/Codex只作为已有产品方向参考，本轮没有读取新实现或移植其代码。

## 技术路线与第一道验证

优先选择**独立的原生插件WebView，在主窗口与独立承载窗口之间迁移**。同一个页面保留DOM、JS内存、表单、滚动及进行中的观察连接。后台任务始终使用原业务ID，不随显示方式迁移。

当前Tauri对 `Window::add_child` 使用 `unstable` feature；普通WebviewWindow相关迁移也受它限制。虽然底层已有实现，但本仓尚未验证这条原生组合。H0先决定是否在局部启用该feature，而不是直接改所有插件。

H0必须证明：

- 主窗口已有WebView时可创建插件child视图，焦点/输入法/Tab/原生对话框正常。
- 同一WebView弹出再收回20次，document实例标记、草稿、滚动不变，不触发reload；两个不同插件的实例互不覆盖。
- 移动中请求只完成一次，能力调用身份在新旧容器保持一致；过期navigation与已销毁实例拒绝调用。
- 迁移失败时，实际视图、管理器记录和前端所见状态可恢复。官方API并不承诺业务级原子性，本地必须核对成功后才提交宿主状态，失败后核验真实归属。
- 主窗口全局搜索、设置/关于弹层、菜单及系统对话框不会被child视图盖住；打开遮挡层先隐藏/协调原生视图，关闭后恢复。不能用CSS z-index解决原生兄弟WebView的层级。
- 关闭独立承载窗时先处理回收，再销毁空容器；不让OS窗口销毁带走仍需保留的view。

若H0证明当前组合不可靠，保留独立模式并报告具体阻断；备选是checkpoint重建，明确标注“恢复打开”及插件支持范围，不冒充无损迁移。原生浏览器的直接Wry路径可作实现比较，但不默认复制一套新IPC或引入自研窗口系统。

## 宿主实例与状态

建议分离三个对象：

- **视图定义**：plugin_id/view_id/entry、版本、支持的展示模式。
- **视图实例**：宿主生成的实例ID、profile、真实WebView标签、文档来源、navigation generation、业务上下文和生命周期。
- **承载容器**：主窗口中的内容矩形，或独立窗口ID；容器变化不改变视图实例身份。

首批每个profile/plugin/view默认单实例。多实例和不同工作区是后续显式合同，不能把“内置＋弹出”解释为自动复制第二个实例。

状态迁移：`embedded-visible ↔ embedded-hidden`，`embedded → detaching → detached`，`detached → attaching → embedded`。迁移请求串行、带操作ID且可重试，重复点击聚焦当前/正在迁移的实例。pending状态不接受相互冲突的操作。失败恢复来源容器并就近显示错误；插件卸载/禁用与主窗口关闭必须走统一清理。

隐藏不等于卸载，容器关闭不等于结束后台业务。内存驻留有预算：首批允许保留少量最近实例；未声明checkpoint或仍有未保存草稿的实例不自动淘汰。出现资源压力先说明/显式关闭，不能为节省内存丢状态。

## 桥接、权限与存储合同

- 所有插件调用仍通过 `invoke_plugin_view_capability`，宿主从实际调用WebView取身份，核对实际WebView、启用状态和document URL/path；文档generation/checkpoint尚未单独实现。不能信任插件传来的plugin_id、window label或容器ID。
- 全部插件入口使用同一身份校验，包括context、会话SDK、capability、窗口动作与辅助接口。保持本插件能力、external_capabilities白名单、原权限与审批；从独立移到主窗口不能获得主窗口命令权限。
- 主页面的打开/定位/矩形/切换命令只允许可信主视图调用；插件最多请求自己的弹出/收回/关闭，不得控制其他窗口、其他插件或主窗口。
- 当前资源是 `plugin-ui://localhost/<plugin>/<view>/...`，Windows对应plugin-ui.localhost。路径区分不等于独立origin存储隔离；首批保持已有origin、profile及数据根以保留localStorage，权限靠受管身份核对。若改origin或data directory，需要独立迁移方案，不能顺带清空旧草稿。
- 保留插件会话、任务/下载、模型提交的幂等键。迁移不发送业务请求、不重复初始化，也不把隐藏页当新会话。
- 原window命令改为作用于调用实例的容器；内置模式调用旧close只关闭该应用，不关闭主窗口。无意义的minimize/maximize/drag明确不支持，不能映射到主窗口。

## 扩展声明与SDK演进

已增加可选`presentation`声明，同步Agent与扩展tooling校验，权威接口见[宿主合同](plugin-view-host-contract.md)：

```json
{ "presentation": { "default": "embedded" } }
```

`default`接受embedded/detached，省略presentation保留旧模式。源码试点已选择加入，发布版本与最低Agent版本未修改；发行前按真实Agent验收结果放开。平台支持以宿主返回的supported为准。location/quick_access继续只控制入口。

保留 `HiMindView.begin/update/ready/fail`。添加可选宿主扩展：读取模式/可见性/可用尺寸，订阅presentation/visibility变化，报告dirty状态，请求弹出/收回，以及可选的versioned checkpoint。宿主生成实际身份，SDK只能读取，不能自报授权上下文。接入指南给出特性检测，旧宿主继续工作。

宿主负责通用加载壳、主题通知、尺寸与生命周期。插件负责自身布局、草稿语义和可选恢复；隐藏页停止无用UI轮询、媒体按产品策略暂停，原后台任务继续。不要伪造 `document.hidden`；SDK提供真实宿主可见性，插件同时考虑系统可见性。媒体下载的desktop.js已经依赖宿主viewport坐标，需要重点适配高度补偿和浮层原点。

首批不要求插件把导航接入主侧栏。未来需要时用声明式导航及选择事件贡献；不查询并搬运插件DOM到主窗口。

## 分批实施与结束条件

| 批次 | 内容 | 结束条件 |
| --- | --- | --- |
| H0 原生可行性 | 固定现有Tauri/Wry，最小隔离程序验证同实例迁移、失败与遮挡 | 上述原生事实均有证据；否则保留独立并报告阻断 |
| H1 Agent宿主 | 实例注册/身份桥接、内置surface、独立容器、可逆切换、原入口兼容 | 热榜在真实Agent中往返可用，插件不能调用其他身份或关闭主窗口 |
| H2 编辑与运行 | 工作日志、媒体下载接入生命周期和关闭保护 | 未保存状态保留，隐藏轮询受控，原任务继续且不重复提交 |
| H3 复杂应用 | 媒体库文件/媒体/AI/会话SDK与弹层 | 预览/编辑/任务ID及权限均保持，内置/独立链路一致 |
| H4 合同与推广 | 清单校验/脚手架/SDK指南、其余旧插件兼容和偏好迁移 | 双模式是通用能力，四插件无专用宿主分支；按版本逐步放开 |

开发默认类型检查、宿主状态/拒绝路径及受影响Rust模块定向测试（先list非零、单线程）；Go/JS只跑修改插件及tooling调用方的有关测试。共享IPC变化需要重新分析全部调用方，不把窗口样例当完整覆盖。继续遵守用户暂不Rust全量/candidate约束，无法界定范围时先报告覆盖缺口，不绕过门禁。

浏览器负责布局、生命周期和消息模拟；原生宿主负责真实WebView迁移、DPI、多显示器、焦点、文件选择和overlay层级。真实插件用隔离profile/数据根及本地样本，先验证已有任务读取；不为测试窗口迁移自动创建付费模型或网络下载。确需真实业务启动时单独列明具体样本与幂等断言。

主窗口与独立窗口均覆盖：打开/聚焦/隐藏/重开、弹出/收回、关闭与dirty、进程异常恢复、插件升级/停用/移除、主窗口退出、连续操作、屏幕/DPI/最小宽、主题、键盘与菜单、context/会话/外部能力拒绝路径。流转矩阵每一步核验实例、业务ID、请求计数和状态，而不是只看截图。

## 本轮交付边界

已完成远程更新、隔离检出、六view清单核对、四试点源码审查、已有宿主及官方迁移API调查和本方案。只改说明与任务记录，没有启用unstable、修改业务代码、构建、安装、发布或执行插件业务。代码和插件适配按H0开始；第44轮UI及原数据库分页性能计划继续保留，不因本方案丢弃。
