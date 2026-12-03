# 插件运行时与通信优化：实现与验收边界

本轮所有者为当前 Codex 会话。Agent 累计基线 `aeb20857d143b037de27df78fdce46dd85daff03`，HEAD `358744434418a5a7f9a150891553f2f579a2a249`；未提交的共享改动一起纳入最终构建身份。原始命令、失败记录、截图和输入身份保存在 `.himind/long-tasks/20261202-agent-ia-theme/evidence/`。最终候选、安装结果以该目录的交付记录为准，本文不充当构建收据。

## 已落地的调用链

保留能力网关和 JSON-RPC/stdio。`registry_snapshot.rs` 提供 Arc 快照、插件/能力索引；内容指纹、发现 epoch 和健康时间边界使安装、更新、停用、权限、候选及健康变化失效。快照不代替调用身份、授权和实际执行前的可用性检查。

`scheduler.rs` 提供全局 8、单插件 4、等待队列 128 的有界配额。交互短 burst 与后台 aging 同时约束饥饿，长观察为交互保留槽位。父调用等待 broker 子调用时借出执行槽，根调用预算仍受限；取消和总 deadline 传入嵌套调用。只读合并复用媒体 hook 的进行中请求去重；宿主不引入跨调用者的结果缓存，也不自动重放写操作。取消按真实调用者及请求 ID 生效；排队后重新检查插件状态。

输入上限为 8 MiB，响应保持既有 16 MiB 默认边界。管道先读后异步写、持续排空 stderr；拒绝错误响应 ID。取消/失败回收本次短进程树，正常成功退出继续兼容原有后台 worker。取消也能结束尚在等待的本地审批，不变更全局审批规则。

生产 29 插件现场另发现取消尾延迟：八个观察者最终均取消，但等待 Windows taskkill 树清理达 6.34 秒。身份查找改为现有快照的插件索引，并在昂贵发现前后检查取消；同规模隔离夹具证明仅此改动不足以消除尾延迟。新增显式 `runtime_options.managed_observations`，仅允许 read_only 的 `.watch` 能力，复用既有 OwnedTree 的挂起创建、Job 绑定和句柄终止；Studio 只为 render.watch 声明。该观察进程及后代在返回或取消后全部回收，不用于会产生后台 worker 的旧成功路径。最终效果以 round62 及后续安装实测记录为准，不把首次部署写为完整验收通过。

## 受管常驻的适用范围

本轮实现了可选 `resident-read-only`，仅适用于清单显式声明、broker-free 的四个轻量只读创作台能力。旧插件和其他能力继续单次进程模式，未强迫普通插件常驻。

协议 `himind.plugin-runtime.v1` 握手要求版本、请求 ID 和 `max_inflight=1`；全局最多 8 个 actor，每 actor 等待队列 4。每次仍经过网关授权、输入及插件身份核对；运行时不持有临时 broker token，授权变化不能依赖老进程绕过检查。排队过期、取消、协议错误及进程崩溃会结束本次调用并丢弃进程，不自动重放。空闲 30 秒回收，下一调用重新握手。Windows 进程树由受管 OwnedTree 回收。

选择此范围的证据是同机、同清单、同二进制、同输入的 30 个热样本：网关轻读单次进程 p50/p95 约 86.0/97.0 ms，常驻约 54.9/57.6 ms，均零错误。每请求 97 字节，每响应 6,246 字节。单次模式中进程启动、首读和退出明显大于 Go handler 的处理时间；常驻收益集中在轻读启动开销，不能推算编辑、渲染或整页同比加速。`round55-performance-final.json` 含精确 SHA、原件及分段统计；p50 为中位数，p95 为 nearest rank。

同输入的 24 个注册表夹具加真实创作台：未缓存扫描 p50/p95 约 11.2/13.2 ms，快照约 5.3/6.5 ms。仍需内容指纹核验，未宣称零磁盘开销。早期冻结 before、后续分段和最终身份实验都保留，不将旧轮执行写成本轮。

## 创作台及通用 SDK

真正源码来自 `MrBaoquan/himind-media-studio` main `074795816d890e9a7f6d5f4e3b3e2de1f0a86208`，不是旧 short-video。基线隔离树与原 extensions 角色分支保持不动。优先复用该版本已有 Blob 去重、后台 worker、Agent 授权 Range 和 Tauri/Wry 同 WebView 迁移；没有引入插件之间直接互调或不受管常驻服务。

Go JSON-RPC Scanner 的约 64 KiB 默认边界改为有界 8 MiB。时间轴首次 seed 后发送带 revision/稳定 request ID 的命令与变化字段，保留旧 apply/save；编辑、撤销、草稿及异步结果绑定工作区和项目身份。风格预览并发 3；隐藏 Timeline、Review 和 StyleLibrary 停止初始化、媒体加载和观察，恢复可见后继续。

资源复用签名 `/plugin-media` Range，SDK 校验宿主 origin，旧内联回退受 8 MiB 限制。缩略图、七帧 filmstrip 和波形共享资源路径与有界派生缓存，保留有效票据期间的文件；配额满拒绝新派生，不无限抬高 JSON 限额。

统一 SDK `submitJob` 要求稳定 request ID，`watchJob` 消费增量 journal、游标及有界等待。时间轴 FFmpeg 导出转为受管后台 worker，支持取消、失败、租约中断、显式 resume 和终态查询。取消与发布产物共锁，清理 partial 输出；旧终态不可回退。Windows worker 崩溃会回收其编码器子进程。

项目与产物使用派生索引、50 项页面、generation 重置和前端去重。500 项目/2,000 产物实验首页 p50/p95 约 69.3/208.2 ms、10,468 字节；目录元数据核验仍为 O(n)。这是有界页面工作流，不是数据库 SQL 分页或规模性能已无限解决。

## 实际证据与限制

- `round50-studio-native/result.json`：85,693 字节种子、286 字节后续命令、308 字节响应及幂等；48,419,459 字节真实 MP4 的签名 206、CORS、逐字节核对、篡改拒绝、派生图解码。30 次串行原生媒体首帧 p50/p95 33.3/75 ms，条件为相同 URL、热 HTTP 缓存，不是冷首屏。
- 同目录 `jobs-result.json`：真实 1080p x264 导出 36 秒完成；8 长观察者与 30 交互调用、取消、失败、worker crash 树回收和显式恢复。原 phase02 采集器错误 pressure 标签单列说明，未计作压力通过。
- 同目录 `editor-result.json`：真实 React 媒体解码、轨道命令、undo/redo/save/reload；同 DOM 迁移保持 dirty，拒绝脏刷新。`round52-pilots-native/result.json`：四试点真实本地归档、日志保存、资源库扫描/预览及 CC0 下载。
- `round55-native-host/result.json`：五个最新本地候选包的真实首次打开和同实例往返；这五个单样本不是首屏分位数。
- `round55-content-native` 中早期首屏样本存在 reload 旧文档竞态，仅隐藏/并发阶段有效。最终首屏采集必须等待 timeOrigin 改变并核对实际内容；以 `round56-content-native` 的最终成功记录为准。

模拟桥接、协议夹具、Windows 实测和 Linux 交叉编译分别记录。最终完整回归、合法 candidate、生产安装及安装后插件链路仍由正式脚本与现场证据证明，不能由以上 debug 验收替代。
