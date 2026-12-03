# Codex 对齐会话工作区 · 2026-12-03

本组使用真实 React 组件与隔离夹具后端，视口 1440×900 / 360×760；没有调用真实模型。官方 Codex 为主要产品参照；T3 与 Codex Host 已固定源码研究，未复制上游代码。

| 场景 | 证据 |
| --- | --- |
| HiMind 浅/深 | [浅色](himind-light-compact.png) · [深色](himind-dark-compact.png) |
| Graphite 浅/深 | [浅色](graphite-light-compact.png) · [深色](graphite-dark-compact.png) |
| Paper 浅/深 | [浅色](paper-light-compact.png) · [深色](paper-dark-compact.png) |
| 窄窗主侧栏 | [360 px 抽屉](sidebar-360.png) |
| 设置与主题 | [Graphite 深色](settings-graphite-dark.png) |

主侧栏默认260px，可调220—360；900px以下抽屉。会话与输入沿用同一列，辅助页保持项目与会话导航，右栏按会话保存。完整12种外观与5个窗口宽度几何、原始截图/场景、输入哈希在宿主 c-apI0H8/result.json；本目录保留[几何与场景结果](workspace-geometry.json)副本，12组场景、17种布局均通过，包含真实鼠标拖宽及列表无横向滚动。设置12外观及对比度在 a-MBVaoe/result.json。实际安装版证据另列，不把本组当作安装验收。



安装版过程记录：首次部署的单侧栏、辅助页返回和Paper跨窗同步已在实际WebView确认，原件位于宿主codex-production-native/。末次滚动条修复的开发安装已通过文件/健康检查；[只读原生窗口截图](installed-dev-graphite.png)已确认列表底部无横向滚动，UIA RawView读取678节点。该截图对应开发安装，合法manifest安装后另核对。合法candidate与manifest部署进展见[实施记录](../../codex-workspace-implementation-20261203.md)。


