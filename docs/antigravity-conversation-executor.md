# Antigravity 客户端执行器接入

本轮将 Google Antigravity CLI 作为 HiMind 项目对话的原生执行器，入口为官方 `agy acp`。已有的「Antigravity App → HiMind AI 服务网关」保持独立；本轮执行器使用 CLI 自己的账号、模型目录、工具和原生会话，不声称它能通过 HiMind 选择任意第三方模型。

## 基线与隔离

2026-12-12 重新 fetch 确认 `origin/main` 为 `0ad4256217e09972153012cb3a1f6207963cd2ca`，本工作树从该提交开始：`G:/.codex/worktrees/antigravity-client-executor/himind-agent`。分支 `codex/antigravity-conversation-executor`。原仓库 `F:/WebProjects/项目看板/himind-agent` 的未提交改动未参与实现。

客户端工作树创建工具已生成真实 Git linked worktree，但 Codex 应用登记失败（`git ls-files failed while locating AGENTS.override.md`），附件接口随后拒绝登记。Git 工作树、分支、HEAD 与隔离源码均已通过 Git 核对；这项 UI 登记限制不等于创建失败。

## 公开协议与本机边界

依据 [Google 官方 ACP 文档](https://antigravity.google/docs/ide/extensions/acp/) 与 [CLI 安装说明](https://antigravity.google/docs/getting-started?tab=cli)，任意 ACP 客户端可在项目目录启动 `agy acp`，通过 stdin/stdout JSON-RPC 使用 ACP v1。服务器名称为 `Antigravity ACP Server`，支持 resume/close、原生模型选项、流式消息、工具更新、权限与取消。

本机 App 为 **2.39.0**；实施前未在 PATH、`%LOCALAPPDATA%/agy/bin` 或 `%USERPROFILE%/.gemini/bin` 找到 CLI。随后仅在任务隔离目录下载官方 Windows x64 **agy 1.5.29**，按官方发布 manifest 核对 SHA-512：

```text
63eefc00e67f8ccde8a0d24abcb1af4a6ebb275f81391ffd2d6393f67048e5368b4bcfa3fcf8eeb73ab219a8ca4ac03fc56eae12ac1154f2507805cc9a0bd4ab
```

没有安装到生产目录、修改 PATH、打开浏览器登录或读取内部账号数据库。隔离进程的 `initialize` 实际返回版本 1.5.29、ACP v1、正确服务器名称与 resume/close 能力；`session/new` 返回 `-32000 Authentication required`。真实账号模型目录、选中模型的实际推理、原生工具开发和真实取消/跨重启恢复仍需登录后验收。

官方文档限制第三方模型仅向列出的 JetBrains、Android Studio、Zed、Xcode 等客户端开放；HiMind 如实声明 `himind-agent` 身份，不冒充其中任一 IDE。当前只承诺读取 CLI 实际返回的模型。未扩展图片、thinking 选择、原生 steering、跨执行器切换、原生历史导入或 Mission/Workflow 的调度能力。

## 接入和权限

调用链：对话页现有执行器菜单 → `acp.antigravity` → 现有 managed ACP owner → 原生 `agy acp` → CLI 账号模型。模型目录来自临时原生会话；选择使用原始模型 ID，发送连接上再次执行并确认 `session/set_config_option`，确认失败时不发送提示词。首次发送沿用现有 create / model.set / inbox admission 顺序，避免空会话和未确认模型发送。

发现按显式 ACP 配置、PATH、Windows 官方目录查找。仅接受 `agy` 原生可执行文件和 `acp` 入口；受控接受公开 `--gemini-dir`、`--app-data-dir`、`--disable-telemetry`，便于独立配置。CLI 1.5.29 实测 `--app-data-dir` 必须为相对目录名，不能填绝对路径；隔离进程同时设置独立 APPDATA/LOCALAPPDATA。没有修改全局 HOME。禁用记录优先，不回退到别的安装；启动身份绑定可执行文件哈希、私密参数/环境摘要与握手版本。

仅开放显式 **完全访问**。不把 cwd 说成文件系统沙箱，拒绝 `workspace_write` 与未确认权限。完全访问允许原生工具读写文件、运行命令；HiMind 对当前活动原生会话的 `allow_once` 请求作单次授权。外来会话、目录探测、停止后的请求或只有永久授权选项时均取消。没有传入 `--dangerously-skip-permissions`。UI 明示该含义。登录提示指向官方 `agy acp --login`。

会话、请求、收据、进程归属、停止、未知结果与恢复都使用现有 LocalRunLedger / inbox / executor binding，不另建执行引擎。只有原生 prompt 成功响应关联到同一 request/turn 后，才将本地派发升级为可证实的接收；取消与未知状态不重放提示词。

## T3 Code / Codex Host 参考

实际读取固定源码及许可证，未复制第三方代码、未运行上游测试，也未引入整个框架：

- T3 Code **d51d8c4766f6c8760d5db9428596b98c4f81eab1**，MIT，Copyright (c) 2026 T3 Tools Inc.：[ProviderAdapterRegistry](https://github.com/pingdotgg/t3code/blob/d51d8c4766f6c8760d5db9428596b98c4f81eab1/apps/server/src/orchestration-v2/ProviderAdapterRegistry.ts)、[OpenCode ACP 差异层](https://github.com/pingdotgg/t3code/blob/d51d8c4766f6c8760d5db9428596b98c4f81eab1/packages/provider-acp-registry/src/server/opencodeAcp.ts)。
- Codex Host **cdd2622bee19a16b549233585604c555d1fc4388**，LGPL-3.0：[external-thread-queue](https://github.com/BytePioneer-AI/codex-host/blob/cdd2622bee19a16b549233585604c555d1fc4388/packages/host-runtime/src/external-thread-queue.ts)、[external-turn-steering](https://github.com/BytePioneer-AI/codex-host/blob/cdd2622bee19a16b549233585604c555d1fc4388/packages/host-runtime/src/external-turn-steering.ts)。

| 上游逻辑 | 本地采用位置 | 必须保留的差异 | 验证场景 |
| --- | --- | --- | --- |
| T3 按实例及真实能力选择 adapter，启动前校验兼容性 | `runtime/acp/managed.rs`、已有 binding 与 owner | Google 官方 ACP 身份、默认实例、全访问限定；不移植 T3 Orchestrator | 握手拒绝、配置/禁用、模型目录和原生会话 |
| T3 将 provider 差异留在协议边界 | 新 Backend 与既有模型投影、权限分支 | 原始 Antigravity 模型 ID、不套 OpenCode 的审批路由或权限配置 | 模型确认失败不派发、当前会话单次授权 |
| Codex Host request/turn 寻址及 unknown delivery 阻止自动重发 | 现有 LocalRunLedger、request inbox、stop/reconcile | 保留 HiMind 的持久化、工作区租约及进程树终止；不引入 LGPL 队列实现 | 首次提交、取消、恢复、收据和现有共享 ACP 回归 |

## 验证与证据

开发验证使用受管 build root `G:/HiMindAgentBuilds/shared-v1` 的 dev 槽与 operation lock，Rust 单线程。定向筛选同时覆盖新增后端、共享 ACP、首次提交、公开 Schema、持久权限与 Mission 目录调用方。没有生成部署候选或修改生产安装。

任务原件目录为本工作树 `.himind/reviews/20261212-antigravity-conversation-executor/`：

- `upstream/`：固定上游源码、许可证、Google 文档、官方安装脚本和 manifest。
- `cli/binary-identity.json`、`version.txt`、`acp-help.txt`、`acp-probe.json`：真实 CLI 原件。`acp-probe-invalid-app-dir.json` 保留初次绝对 app-data-dir 拒绝，后续已使用相对目录纠正。
- `rust-source-identity.json`、`targeted-results.json`、各筛选器 `*-list.log` / `*-tests.log`：命令、非零匹配数、源码哈希、耗时与原始结果。
- `browser/result.json` 和三张截图：真实对话组件，模拟本地服务边界；正常选择/首发/停止、未登录、缺少 CLI 三场景通过，无真实模型调用，1200×850 无横向溢出。
- `frontend-checks.log`：前端全部 check:ui；另执行 TypeScript 与生产构建。

此前累计 affected 入口因缓存/工具身份回退执行了全量主 Rust 测试：4,018 通过、61 忽略、4 失败（4,083 总计）。失败位于 plugin_manager 三项版本清扫和 extension_projects 一项同 ID 工作区对账；一项清扫测试单独复现。未修改这些模块，未用干净基线重跑证明其成因，故本轮不能报告全量通过。原件：`G:/HiMindAgentBuilds/shared-v1/evidence/20261211T161941216-06607760/rust-tests-ALL.log`。后续定向结果单独列示，不覆盖该失败记录。

最终定向结果：12 个非零筛选器去重后 **123 项通过、0 失败、2 项仍忽略**（忽略项是需要另行现场条件的既有 live 测试；官方 CLI 隔离测试另行实际执行通过并纳入 123 项）。筛选器运行合计约 **71.12 秒**，官方 CLI 测试另约 **1.80 秒**；最终测试二进制编译 **39.74 秒**，锁等待与此前失败尝试不计入这两个运行耗时。没有把重复匹配次数当作独立测试数。

最终 Cargo 测试产物 SHA-256：`9EB31DC7353F2E4E0AE8E45E1161141C93A733596EAD29B8781BDCD176D34DE5`。先用 `cargo test --locked --bin himind-agent --no-run --message-format=json` 生成并记录产物，之后在同一受管锁内对该产物逐项 `--list` 与 `--test-threads=1`，避免筛选器间重新编译及身份漂移。已逐文件核验 `rust-source-identity.json` 与最终 Rust 源码一致。`summary.json`、`test-binary.json`、`test-build.jsonl`、`test-build.log`、`official-cli-rust-test.log` 保留确切结果与身份。

保留的中间失败包括前端重建与 Rust 嵌入资源读取重叠（后续已串行重跑）、模拟 ACP peer 未跨进程保存模型（修正夹具后公开入口测试通过）。这些原件不作为最终成功结果。前端类型检查、构建、全部 `check:ui` 与三场景浏览器验收均执行通过；浏览器服务是模拟边界，真实模型调用计数仍为 **0**。
