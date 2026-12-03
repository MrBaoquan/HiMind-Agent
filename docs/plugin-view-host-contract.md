# 插件视图宿主合同 v1

源码已接入，2026-12-03，尚未发布或安装验收。消费者为主窗口PluginViewSurface与插件HiMindView，提供者为Agent插件宿主。定义由Agent持有，插件不可指定他人实例、窗口或权限。与[实施方案](plugin-view-host-plan-20261203.md)共同审阅；接入示例见[SDK指南](../integrations/plugin-view/README.md)。

## UI

常驻控制只显示18px图标，命中区32px：弹出用ExternalLink，收回用PanelLeftClose，聚焦用Focus，刷新用RotateCw，关闭用X。使用中性色、悬停底块、键盘焦点环。操作名称仅title/aria-label，不显示按钮文字；加载用统一指示，失败保留就近短提示及图标重试。菜单中必要操作可读命名，不用大段说明替代交互。

具体插件打开后展示真实内容，不显示重复应用介绍卡。目录可收起，页头保留名称及图标操作。独立窗口收回使用同一图标语义。不能仅换图标却仍刷新页面、复制实例或清空草稿。

## 身份与返回状态

状态字段包含plugin_id、view_id、instance_id、presentation（embedded/detached）、visible、dirty、closed及supported数组。instance_id由宿主创建，单profile/plugin/view复用同实例；未注册/来源不符/停用的调用拒绝。entry与URL不由插件或前端随意传入。Windows支持双模式；其他平台当前仅独立模式，以实际supported为准。

主视图调用plugin_view_host请求：open、state、place、detach、attach、focus、reload、close。参数为request对象，action为动作名。open携plugin_id/view_id；place携instance_id与bounds（整数x/y/width/height，null表示隐藏）；其余携instance_id。矩形需非负、尺寸大于零，裁剪于宿主客户区内。可信主视图身份先校验。额外字段、任意URL或容器参数由反序列化拒绝。

插件调用plugin_view_self请求只允许读取自身状态、detach、attach、dirty、close；由实际调用WebView取得实例，不接收目标ID。legacy window action按实际容器处理，embedded下不允许拖动、最大化或最小化主窗口。

open与focus不reload，reload为显式动作。迁移期间相互冲突操作返回PLUGIN_VIEW_BUSY；过期实例返回PLUGIN_VIEW_UNAVAILABLE；非法身份返回PLUGIN_VIEW_IDENTITY；未适配返回PLUGIN_VIEW_PRESENTATION_UNSUPPORTED；dirty拒绝刷新或关闭时返回PLUGIN_VIEW_DIRTY。迁移失败恢复来源容器、bounds、auto-resize与可见性；原生回退也失败则返回PLUGIN_VIEW_RECOVERY_REQUIRED，不宣称切换成功。

## 生命周期

HiMindView保留begin/update/ready/fail，增加可选presentation/visible/dirty/supported、onPresentationChange/onVisibilityChange、setDirty(value,source)、detach/attach。dirty按source聚合、串行同步；任一编辑器未保存时不能由其他编辑器清除。模式/可见性变更由宿主通知，插件报告只影响自身。隐藏时不改变document.hidden，插件结合系统与宿主可见性决定UI轮询；后台任务仍归业务服务。

迁移复用WebView，无reload。关闭独立容器收回并保留实例；明确close需处理dirty。任务、会话和下载ID不随容器改变。恢复打开与无损切换必须区分；需重建时明确恢复结果，不伪称内存状态保留。

## 兼容

既有open_plugin_view保持独立打开入口，限可信主页面与设置页面；新入口仅对声明presentation的视图启用内置。清单采用presentation:{default:"embedded"|"detached"}；省略即旧模式。SDK新字段采用特性检测，不要求插件维护两套页面。本地候选四试点与创作台已提升普通patch版本，最低Agent为0.3.94，经官方候选流程在隔离环境激活；尚未远端发布。版本和包SHA以任务的round54-plugin-packages.json为准，生产安装结果另行核验。
