# Agent 分发断开内嵌 DSH Runtime

工作树：C:/Users/mrma6/.codex/worktrees/scheduled-mission/HiMind-Agent。

## 改动和边界

- 默认构建、校验、打包、安装器、部署、GitHub 发布不再接受 RuntimeReleaseDirectory / SkipRuntimeBundle，不加载 Runtime 发布目录、不复制包、不调用 runtime install。
- build-manifest 的 runtime 字段现在必须精确等于 `{schema:"himind.agent-runtime-policy.v1",mode:"external-clients",bundled:false}`。此政策进入 Rust 构建输入、制品与缓存身份。缺字段、null、旧 bundled 收据、未知附加字段均不接受；不能把跳过 Runtime 伪装成校验通过。
- 便携包只有 Agent 和已有支撑资产。自更新 ZIP 只允许四个 Agent EXE 和可选 himind-ai.vsix；旧 Runtime 三项会作为非法额外条目拒绝。release manifest 记录相同 runtime_policy，安装器和发布对校验读取它。
- 本地部署保留官方公钥匹配、冻结源码/产物 hash、四个二进制哈希、进程/健康/版本身份、部署 pin、失败时逐步独立恢复。删除了所有 Runtime 检测、复制、状态指针、安装、回滚和收据写入路径。已有 Runtime 目录不被探测、修改或删除。
- NSIS 不携带 Runtime、不删除旧 Runtime、不运行 Runtime 安装。Agent 空间检查移到停进程和文件写入之前，预算为 512 MB。
- 自更新保留下载源约束、size/SHA-256/RSA-PSS 验证、严格解压、版本目录和旧 Agent 回退。新包由已验证并重新解压的 staged updater 执行，以免已装旧 updater 强制 Runtime 参数。更新参数拒绝旧 bundled 字段。状态中的三项旧路径仅作 decode-only 迁移标记，使旧暂存包失效；不再序列化至 UI 或新收据。
- 历史独立工具 scripts/runtime-bundle.ps1 和其 pinned 资源未删除；默认 Agent 工具链与它断开。没有改 build.rs / tauri.conf.json，因为这两处原本没有 Runtime 复制路径。没有操作用户的官方 DSH 安装。

## 验证

- `cargo test --locked --bin himind-agent-updater -- --test-threads=1`：24/24。含独立 Runtime 内容保留、Agent 复制失败保留旧活动版本、旧 bundled 参数拒绝、健康/路径/版本回归。
- `cargo test --locked --bin himind-agent app::update_manager:: -- --test-threads=1`：14/14。含仅四个 EXE 成功解压、可选 VSIX、旧 bundle 拒绝且不破坏原暂存、严格条目和状态恢复回归。
- `check-build-support.ps1`：22 项通过。包含精确外部政策、null / 旧 bundle / bundled=true / 额外字段拒绝，及缓存/收据/路径/锁/空间门禁。
- `check-deploy-local.ps1`：13 类成功/故障分支通过；每类都验证已有 Runtime 树 hash 不变。涵盖 Agent helper 复制失败、进程停止失败、健康失败、局部复制与独立恢复、旧版本恢复、NoStart、foreign-port、部署 pin 提交失败。
- `check-build-pipeline.ps1`：20 项通过。实际隔离 Rust/npm 构建、不需要 Runtime 输入；含外部政策默认、旧收据拒绝、跨进程复用、源码/公钥/制品破坏、基线防篡改、原生 Git worktree watch、20 次 quick 固定槽、空测试过滤拒绝、源漂移拒绝。修复 fixture 原先遗漏 signing key ID 而未实际嵌入测试公钥的问题。
- `check-external-agent-package.ps1`：6 项通过。运行真实 package.ps1，检查便携包和自更新 ZIP 无 Runtime；真实 makensis 编译；生成临时测试 RSA 公钥后验证签名发布对，并验证无效签名、旧 policy 和包字节篡改被拒绝。
- 全部 scripts/*.ps1 语法解析、所改 Rust 文件 rustfmt、所改文件 diff --check 通过。
- `check-build-cache.ps1`：9 项通过。初次被正在编译的其他 cargo/rustc 正常拒绝清理；等待全机无原生构建窗口后原样复测成功，没有弱化保护。

证据位于 E:/HiMindAgentBuilds/shared-v1/evidence，完整日志：external-agent-updater-tests.log、external-agent-update-manager-tests.log、external-agent-support-check.log、external-agent-deploy-check.log、external-agent-package-check.log、external-agent-pipeline-check.log、external-agent-cache-check.log。隔离 fixture 报告在 external-agent-fixtures 下。

## 交付和未验证

- 没有替换、停止、重启、退出生产 Agent，也没有启动开发 Agent。没有运行安装器、写注册表或修改生产配置。
- 打包 fixture 的 EXE 仅为满足 PE gate 的测试字节、VSIX 为占位资产；从未执行。真实 NSIS 编译证明脚本和资源输入闭合，不是生产安装/界面 e2e。
- 生产四二进制完整构建、整仓 fmt/check/test、真实界面验收由主控在集成产物统一完成。没有本轮生产 pid / 端口 / profile 可以声称为通过证据。
- 原已发布 Agent 的归档解析器强制旧 Runtime 三项，无法自动消费第一份干净 ZIP。第一次切换需要新安装器或受控本地部署；不能发空 Runtime / 假收据冒充兼容迁移。此后新 Agent 走无 Runtime 的严格签名更新。
- 本次仅处理分发链路，主控仍需集成运行时/会话的内置 DSH 退役和项目工作流；调度模块另有独立冻结交接。
