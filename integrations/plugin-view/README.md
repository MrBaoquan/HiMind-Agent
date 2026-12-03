# 插件视图宿主 v1

当前为源码接入，尚未发布。接口与限制见[宿主合同](../../docs/plugin-view-host-contract.md)，原生验收状态见[实施记录](../../docs/plugin-view-host-plan-20261203.md)。

一个页面可以在主窗口与独立窗口之间迁移。Agent保留同一WebView、origin和数据目录；插件继续使用原来的HTML入口、能力桥接、会话SDK和业务任务。迁移不重新加载、不重新提交下载或模型请求。首批原生内嵌实现面向Windows；其他平台保留独立模式。

## 清单

在`contributes.views[]`中选择加入：

```json
{
  "id": "example.main",
  "title": "示例应用",
  "location": "plugin_navigation",
  "entry": "ui/index.html",
  "presentation": { "default": "embedded" }
}
```

`default`仅接受`embedded`或`detached`；`presentation`内不接受其他字段。没有声明的旧视图继续独立打开。用户的显示方式偏好按profile/view保留，当前实例状态优先。桌面快捷方式仍明确打开独立窗口。发布前按实际Agent发行版本更新最低版本；本次试点未发布、未改插件版本或生产扩展根。

## 生命周期

`begin/update/ready/fail`保持兼容。以下新增API均应使用特性检测，宿主不伪造`document.hidden`：

```js
const host = window.HiMindView;
const canEmbed = host?.supported?.includes('embedded');
const off = host?.onVisibilityChange?.(visible => {
  if (visible && !document.hidden) refreshExistingTasks();
});
// 离开界面后暂停UI轮询；后台作业仍归业务服务。
function mayPoll() {
  return !document.hidden && host?.visible !== false;
}
```

`presentation`为当前模式；`visible`为宿主可见状态；订阅`onPresentationChange`与`onVisibilityChange`返回取消订阅函数。原生窗口、系统隐藏与插件自身页签仍需分别处理。媒体播放是否暂停由插件产品逻辑决定。

## 编辑与关闭

```js
// 为不同编辑器分配稳定source；各source合并为整个视图的dirty状态。
await host?.setDirty?.(true, 'entry-editor');
// 保存成功或用户明确取消该编辑器后清除；保存失败不能清除。
await host?.setDirty?.(false, 'entry-editor');
```

宿主阻止dirty视图刷新、显式关闭和相关停用/卸载/回滚；独立窗口的关闭默认收回，保留文档。主窗口工具栏的关闭才结束应用视图。宿主关闭保护不替代插件自己的保存/取消流程，也不保证系统强制终止后的内存恢复；持久草稿仍由插件保存。

`detach()`和`attach()`只请求自己的模式，不接收目标实例ID。宿主统一提供18px图标和32px命中区，触屏扩展至40px；插件无需再添加一排文字切换按钮。名称仅在tooltip和`aria-label`出现。

## 能力调用与取消

新插件可用 `await HiMindView.callCapability(id, input, {signal})`。SDK生成独立请求ID；AbortSignal只取消该视图自己的请求，排队和进程读写使用同一截止时间，嵌套能力继承取消与预算。旧 `invoke_plugin_view_capability` 参数仍兼容。不自动重试写操作，取消返回不代表已提交的外部副作用被撤销；后台作业使用业务作业ID单独取消。

单行请求上限8 MiB，响应默认16 MiB；大媒体使用既有 `/plugin-media?ticket=...` 授权资源与Range，避免Base64搬运。资源签发密钥只注入受信插件进程，不进入页面SDK。插件停用、权限或版本在排队期间变化时拒绝旧调用，要求重新授权。

## 边界

矩形、DPI、原生子容器、Z序、主页面弹层遮挡与迁移回退由Agent处理。插件保留自己的导航和响应式布局，不把内部DOM移入Agent侧栏。`checkpoint`、多实例、任意拖拽停靠和自动淘汰不属于v1。原生失败且无法恢复时返回`PLUGIN_VIEW_RECOVERY_REQUIRED`，不伪称状态已保留。
