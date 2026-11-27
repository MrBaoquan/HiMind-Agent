# 审批提醒窗口定位修复验收

日期：2026-11-23，Windows 桌面。范围为原生审批提醒的位置、DPI 换算和工作区边界，不调整审批策略或 Mission 状态。

## 基线与修复

- 原任务 HEAD：`28538607975e71401ff3ea3d41c3f756009e1e1f`。接续时已存在大量未提交及新增文件；原始清单保存在下面证据根的 `task-baseline-status.txt`、`task-baseline-numstat.txt`，暂存区为空。
- 本缺陷运行时代码位于 [`src/app/ui.rs`](../../src/app/ui.rs) 的 `setup_approval_popup`、`show_approval_popup`、`fit_approval_popup_axis`。现有其他工作没有清理、回退或重新暂存。
- 旧实现用显示器物理分辨率减去逻辑窗口尺寸，再把结果当作物理坐标，同时未避开任务栏。原生实测旧窗口为 `[2664,1622,3470,2197]`，超出屏幕右侧 398、底部 277 物理像素，超出可用工作区底部 373 物理像素。
- 修复统一以物理坐标计算可用工作区和窗口尺寸；优先主窗口所在屏幕，主窗口不可见时回退到鼠标所在屏幕，再回退主屏。跨屏先移动再调整 DPI 对应尺寸，最终定位后显示。托盘和自动提醒共用入口；过小工作区限制窗口尺寸，无装饰窗口关闭系统额外阴影。
- 不涉及 provider 协议、审批内容、权限规则、任务继续或自动重放。

## 几何和验证证据

证据根：`E:/HiMindAgentBuilds/shared-v1/evidence/approval-popup-install-20261123/`。

| 层级 | 实际覆盖 | 结果和限制 |
| --- | --- | --- |
| Rust 自动测试 | 最终候选 `20261122T175834517-decd59df/rust-tests-ALL.log` | 2,790 通过、0 失败、41 既有 ignored；包含 3 项审批几何回归。该轮原始执行已完成，本次核对复用，没有重复全测 |
| DOM 布局 | 复用 `approval-popup-geometry/dom-geometry.json`，6 个用例 | 精确未改动的 `frontend/public/approval-popup.html`；默认/窄小窗口、按钮命中、焦点路径。标题、正文、尾部内容左右 padding 均 14 CSS px、边界差 0；这是浏览器预览层证据 |
| 完整 debug Agent 原生窗口 | 复用 `approval-popup-geometry/approval-position-index.json` 的主窗显示、隐藏两项真实审批 | 192 DPI；工作区 `[0,0,3072,1824]`，窗口 `[2256,1228,3036,1788]`，右/下间距各 36 物理像素；不是 release 安装版证据 |
| 同制品独立安装 | `isolated/acceptance.json`、`isolated-hidden/`、`isolated-final/` | 四 EXE 哈希及实际服务身份核对通过；最终补测以真实无效目标请求触发审批，窗口截图完整显示三项操作，未批准请求，回执明确未执行副作用 |
| 同制品安装版位置补测 | `isolated-final/window-snapshot.json`、`isolated-final/approval-popup.jpg` | Computer Use 返回屏幕原点 `(2256,1228)`、逻辑尺寸 `390×280`；结合本机已记录 192 DPI，对应右/下各 36 物理像素（18 逻辑像素）。原生 GetWindowRect 来自上一行 debug 证据，不混称本轮新测 |
| 生产安装 | `production-recovery-deploy.log`、`production-final/acceptance.json` | 已通过带回退的仓库部署入口恢复，PID 50624、端口 18181；四 EXE 哈希、健康/build/profile/path、监听进程、能力注册、system.health 调用及外部执行器 Runtime 策略 6 类检查通过 |

生产继续保持用户的“完全放行”。生产无效请求直接返回参数校验错误，没有生成待审批，不因此更改安全设置。生产审批交互本轮未触发；真实弹窗验收来自同 SHA-256 的独立安装版。

DOM 与 debug 原生证据目录：`E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/r80-live-installed-recovery-20261122T224922820/approval-popup-geometry/`。

## 产物身份及交付边界

- 安装版本 `0.3.93`，Agent SHA-256：`5a09ed5050a8c83fce0f50bd725acb02e7df1a52b0a5846e0bb20b1e909828fd`。
- 精确候选、manifest 和全部二进制身份见证据根 `candidate-identity.json`；本次重新读取当前 `src/app/ui.rs` 哈希仍为 `62270f1fecf501276b4dbdfde49e2a5acd1c98ccf3d5c63550fac63a192dc5d5`，与候选一致。
- 制品相对旧生产 R77 含此前已验证的 22 文件批次，不表述成“只部署一个审批文件”。包括已有恢复、通知和构建反馈改动；清单见 `source-delta-from-production.json`，既有独立审查见 `independent-install-review.json`。
- 尚未覆盖：物理多屏混合 DPI、手动托盘点击、生产审批按钮实际决策；负坐标和小工作区有单测，不能当作物理多屏实测。
- 仅确认本缺陷修复及上述安装健康，不宣称整个对话 UI、原 r060 Mission 或自主协作交付完成。

本轮收尾只核对、补测并记录既有定位修复，没有新增业务代码改动，不需要为本报告再次构建或安装。

## 后续安装身份复核（2026-11-23 08:57 +08:00）

原 Mission 恢复验收随后按既有授权将生产切换至 R88 同制品候选。当前 Agent SHA-256 为 `c1fa4c3817260cb8507ce9f21c3a92affc0c41e31be7889349d1e87380fd3e70`，PID 34820、端口 18181；四 EXE、安装路径、健康、Runtime 与能力六类核验通过，部署宿主退出后另取五次同进程在线观测。原二进制备份保留。

证据：`E:/HiMindAgentBuilds/shared-v1/evidence/p0-completion-recovery-20261121/round85-channel-origin-compatibility-20261123/production-r88-deployment-20261123T085702190/` 中的 `operation.json`、`identity/acceptance.json` 与 `post-owner-health.json`。该候选的 `src/app/ui.rs` 仍为上述 `62270f1f…`，保留同一定位修复；本次只有安装身份复核，没有新增弹窗交互或混合 DPI 视觉证据。前文 `5a09ed50…` 是定位修复首次安装的历史身份。

## 用户截图再次复核（2026-11-23 09:11 +08:00）

本轮重新核对用户截图、定位源码、原始几何证据及当前生产进程。当前四个 EXE 均匹配 R88 manifest，验证收据哈希有效；`src/app/ui.rs` 和 `frontend/public/approval-popup.html` 内容哈希均与该安装候选的源码清单一致。生产 PID 34820、端口 18181、健康及路径再次吻合。定位修复已存在，无须重复修改或部署。

当前原生窗口清单未出现审批提醒，因此未重新触发生产审批，也未更改完全放行策略。本轮复用原始日志中的 3 项几何单测成功与 6 项 DOM 场景，不将其表述为本轮新执行。修复后的截图仍来自前述独立安装实测；生产审批交互和物理混合 DPI 多屏仍未覆盖。

本轮只读对账收据：`E:/HiMindAgentBuilds/shared-v1/evidence/approval-popup-install-20261123/position-readback-20261123-current.json`。除本节验收记录外未修改业务代码，既有暂存、未暂存与新增工作保持原状。
