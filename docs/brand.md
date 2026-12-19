# HiMind Agent 品牌标志

**独立思考，共同成事。**
Think independently. Achieve together.

Hi 是人发起对话，Mind 是共同思考，Agent 把商定的目标变成行动。H 和 M 共用两侧竖笔。中央留白表达彼此独立的判断，下方一横连接共同的行动。请保留这道间隙和完整横画。

## 应用

- 标志使用靛蓝 `#344AD4`。应用主题、主要操作、风险和状态色各自沿用现有语义。品牌不占用执行器、插件、用户头像或消息署名。
- 标题栏用 18 px 图标。工作和对话的首次空态用 40 px 图标与中文主张，已有项目、会话和草稿继续显示任务上下文。“关于”显示标志、完整名称、版本、中文主张和检查更新入口。标志寓意只在品牌规范中说明。
- 审批弹窗使用 24 px 标志，审批类型另用独立图形。插件启动签名用 16 px 标志，优先展示插件自己的图标。
- Windows 任务栏与应用可以使用不同主题。托盘按系统任务栏明暗切换墨色或白色，读取不到任务栏主题时使用带底板的彩色图标。

## 资源与验证

前端图形和矢量字标在 [public/brand](../frontend/public/brand/)，共用组件在 [HiMindBrand.tsx](../frontend/src/components/HiMindBrand.tsx)。16、18、20、24 px 图形各自做过光学校正。保留图标自带留白，不再叠加圆角、边线、阴影或遮罩。

[icons/icon.ico](../icons/icon.ico) 是 Windows 程序、安装器及快捷方式共用的 11 档图标，安装器直接复制，禁止从大图等比生成小图。托盘文件在同一目录，深色任务栏复用原透明度。前端定向验证使用 `check-shell-actions.browser.mjs`、`check-conversation-entry-draft.browser.mjs`、`check-plugin-view-shell.browser.mjs`，桌面端覆盖 `app::ui::tray_icon_tests`。本机安装后核对 ICO 和应用内实际显示。
