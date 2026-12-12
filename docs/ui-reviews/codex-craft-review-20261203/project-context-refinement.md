# 项目上下文浮层与侧栏收敛 · 2026-12-03

用户指出，项目浮层像未打磨的表单，左下角外部历史入口也没有必要。本批移除对话侧栏的历史按钮及专属弹窗，外部会话历史继续从项目管理访问；项目上下文改为摘要和轻量操作行。本批只修改前端，尚未部署。

## 调整对照

| 位置 | 修改前 | 修改后 |
| --- | --- | --- |
| 项目摘要 | “项目”字段、通用下拉框与路径逐个堆叠 | 32px文件夹底块、项目名称、次要路径形成一组；保留原生选择操作 |
| 打开文件夹、管理项目 | 全宽描边按钮，视觉权重接近 | 34px无描边操作行，15px图标，管理项目带去向箭头；触控行44px |
| 历史范围 | 二选一下拉框占据两行 | “包含子项目会话”开关，仍调用原范围查询；无子项目时不呈现 |
| 浮层表面 | 320px宽、内嵌表单 | 296px宽、5px外内距、单条浅分隔、两级轻阴影；圆角遵循当前风格 |
| 长项目名、目录 | 宽度可被内容撑开 | 显式有界宽度与省略；完整名称/目录保留title；无水平滚动 |
| 对话侧栏左下 | 孤立的“外部历史”图标及页脚占位 | 按钮、空页脚与对话专属历史弹窗一并移除；项目管理中继续可达 |

共性问题是把设置表单、上下文摘要和导航操作赋予相同权重。本次使用信息层级、对齐和操作行解决，未引入新依赖或另造项目数据模型。复用仓库原生select、checkbox、浮层定位、主题令牌和项目管理历史页；没有宣称移植外部项目源码。

## 验证

- `npx tsc --noEmit`通过，4.30秒。
- 项目上下文专项：9组、12组几何测量、0页面错误，26.61秒。覆盖会话目录只读、草稿目录选择和原草稿恢复、项目切换、范围查询、打开文件夹取消、管理项目/外部历史可达、键盘焦点、触控44px，以及三种风格的深浅色。
- 现有导航收敛回归：8组、0页面错误，26.53秒；包括非对话页隐藏侧栏、会话草稿/右栏恢复、搜索、右键菜单和窄窗。
- 现有工作区导航调用方：12组、17组布局、0页面错误，27.25秒。
- 两个改动浏览器脚本语法及本批相关差异空白检查通过。上述检查同时运行；耗时不是累加后的任务耗时。

真实组件由隔离夹具后端供数，在Edge无头浏览器实际渲染并人工核对截图。没有对生产窗口输入、发送消息或检查执行器重连；本批未运行Rust、全量、candidate、构建安装，也不冒称安装版已更新。读屏和200%缩放按用户约定不在验收范围。

专项原件：宿主`p-FPcN2B/result.json`；导航原件`n-PetqiT/result.json`、`c-OidT6z/result.json`。完整输入哈希、命令、原始日志和截图身份见现有长任务的`evidence/round40-delivery.json`。首轮检查暴露的空值类型错误、长内容宽度溢出已修复；夹具初始路由、绘制时序和控件重挂载采集问题已纠正，原失败日志保留，不改写为成功。

数据库分页与规模性能P1–P4仍按独立方案排期，本批不涉及数据库或性能验收。

## 最终截图

![侧栏底部](project-context-refinement/sidebar-without-external-history.png)

![浅色浮层](project-context-refinement/project-context-himind-light.png)

![深色浮层](project-context-refinement/project-context-graphite-dark.png)

![320px长名称](project-context-refinement/project-context-long-320.png)

![目录草稿](project-context-refinement/project-context-draft.png)

![触控](project-context-refinement/project-context-touch.png)

涉及样式：`WorkspaceConversationPanel.css`的`.conversation-header-context-panel`及`.conversation-context-*`；内容由`BuiltinAiProjectConversations.tsx`提供，`ConversationHeaderContext.tsx`负责定位与焦点，`WorkspaceConversationPanel.tsx`移除侧栏入口和页脚。项目管理历史页未修改。
