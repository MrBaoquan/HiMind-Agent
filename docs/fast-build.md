# 本地快速构建与空间管理

先按 [分层验证策略](validation-policy.md) 选择日常开发、功能、主分支、本机更新或正式发布范围；AI 先读仓库根目录 [AGENTS.md](../AGENTS.md)。本文说明现有脚本与机器配置，不代表每次修改都应运行完整候选构建。纯文档不运行应用构建；小改动可直接选择策略中的定向检查。

支持 Windows x64 开发机。需要 PowerShell 7、Git、Rust MSVC、Visual Studio C++ x64/x86 工具、Windows 10/11 SDK、Node.js 22.6+ 和 npm 9+；不需要 sccache。运行 Rust 验证还需要 64 位 CPython 3.12 或更新版（含 SQLite 标准库）。工具版本差异会使本机验证收据失效并重新执行相关步骤。
每台机器把专用 Git worktree 和构建根放在本地空间充足的固定磁盘；不要在网络盘、云同步目录或多机共享目录中使用可变构建根。不同 worktree 不共享可变源码、`frontend/dist` 或 `node_modules`。

```powershell
# 按这台机器的盘符和可用空间设置；也可以完全使用默认的 LOCALAPPDATA 路径。
$env:HIMIND_BUILD_ROOT = 'D:/HiMindAgentBuilds/shared-v1'
# 每台机器分别配置官方公钥路径，不复制私钥；AI 客户端独立安装。
$env:HIMIND_SIGNING_PUBLIC_KEY_PATH = "$env:LOCALAPPDATA/HiMindAgent/trusted-keys/himind-production-2026.pem"
$env:HIMIND_SIGNING_KEY_ID = 'himind-production-2026'
$env:HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH = "$env:LOCALAPPDATA/HiMindAgent/trusted-keys/himind-extension-production-2026.pem"
$env:HIMIND_EXTENSION_SIGNING_KEY_ID = 'himind-extension-production-2026'
# 在开始较长的构建前确认这台机器的依赖与目标架构。
pwsh -File scripts/check-build-machine.ps1 -BuildRoot $env:HIMIND_BUILD_ROOT
# 只解释影响范围，不安装依赖、不编译。
pwsh -File scripts/verify.ps1 -BaseRef '<任务起始提交>' -Explain
# 默认 affected，检查任务累计差异；按模块选择，不生成可部署产物。
pwsh -File scripts/verify.ps1 -BaseRef '<任务起始提交>'
# 兼容综合检查；包含前端和 Rust，以及无改动时的依赖/dist 完整性。
pwsh -File scripts/verify.ps1 -Mode quick
# 完整功能验证并冻结四个可安装 EXE。Agent 更新公钥按原流程配置。
pwsh -File scripts/build.ps1 -BaseRef '<任务起始提交>'
# 只有 UI/VS Code 适配器/说明变化时，可用新完整基线组合验证。
pwsh -File scripts/build.ps1 -Mode local -BaselineManifest '<完整 candidate verified manifest>'
# 使用同一 verified manifest 打包；打包不会再次编译 Agent。
pwsh -File scripts/package.ps1 -ArtifactManifest '<build-manifest.verified-*.json>' -BuildRoot $env:HIMIND_BUILD_ROOT
# 直接安装返回的 verified manifest；不调用 Cargo/rustc/npm。
pwsh -File scripts/deploy-local.ps1 -ArtifactManifest '<build-manifest.verified-*.json>'
# 开发期：编译当前工作树并直接装到本机；不跑全量、不产生验证收据。
pwsh -File scripts/deploy-working-tree.ps1 -BaseRef '<任务起始提交>' -TestFilter 'api::client::tests'
# 只想看影响面和测试选择，不编译不安装。
pwsh -File scripts/deploy-working-tree.ps1 -BaseRef '<任务起始提交>' -DryRun
# 显示可回收项；Apply 才删除。预算按实际项目大小调整。
pwsh -File scripts/build-cache.ps1 -TargetBudgetBytes 40GB
pwsh -File scripts/build-cache.ps1 -TargetBudgetBytes 40GB -Apply
```

构建根也可用各入口的 `-BuildRoot` 指定；不指定时使用 `%LOCALAPPDATA%/HiMindAgentBuilds/shared-v1`。相对路径按当前 repository 解析，跨机器建议用绝对路径。Agent 使用外部 AI 客户端，构建不再读取或打包内置 DSH Runtime。
脚本只接管带自己 ownership 标记的目录，拒绝已有非空陌生目录。
根下只有 dev/verify 两个固定 target 槽；共享写锁覆盖依赖、编译、验证和制品冻结，冲突时直接说明并退出。
affected/quick 使用开发增量，candidate/local 关闭增量并固定较小调试符号；release 保留 Cargo 默认优化配置。
构建环境仅在当前进程作用域内设置并恢复，Cargo 下载和 npm 缓存、临时文件归该根所有。
固定 Cargo home 不复制用户全局凭据；私有依赖需在该环境中另行配置。
`-UseSccache` 可选，缺失时正常降级，缓存上限 10G。
机器预检会在安装依赖或编译之前检查 Windows x64、PowerShell、Git、Rust host target/format、Node/npm、Visual Studio C++ 工具、Windows SDK 和构建卷空间；缺项时打印安装/配置提示并停止。候选收据必须声明 external-clients 政策，旧 bundled Runtime 收据不可作为新制品的验证证明。

构建根、Cargo/npm 缓存、验证收据、证据和 verified manifest 是本机数据。身份包含 repository、工具链和外部客户端政策；不要在开发机间复制或合并 `HIMIND_BUILD_ROOT`。每台机器独立运行 candidate 验证和构建；要传给另一台机器的是最终 package/installer，而不是带有绝对证据路径的 verified manifest。Git 分支和源码可通过团队正常 Git 流程同步。公钥可单独分发，签名私钥只留在受控签名环境。

## 开发期直接安装

`scripts/deploy-working-tree.ps1` 是开发期的常用入口：编译当前工作树并安装到本机生产目录，不运行完整候选，也不产生验证收据。它不替代正式发布门禁——正式发布前、大功能模块完成或需要对外分发时，仍用 `build.ps1` 生成 candidate，审计后用 `deploy-local.ps1` 安装同一 verified manifest。

安装前门禁：机器与工具链校验；改动脚本的 PowerShell 语法；改动 Rust 文件的 `rustfmt --check`；定向 Rust 测试（测试编译即编译门禁；使用 `-SkipTests` 时由 release 构建承担编译门禁）。定向测试默认取 `verify.ps1 -Explain` 影响计划里的模块选择器，每个筛选器先 `--list` 断言匹配数大于零再单线程执行。影响计划没有定向入口（例如未分类的共享路径）时脚本直接拒绝，必须显式传 `-TestFilter`，或在别处已覆盖后传 `-SkipTests`；不会在零测试状态下静默安装。`-DryRun` 只输出影响面与选择结果。

安装保留 `deploy-local.ps1` 的安全动作：部署锁；停机前证明监听端口属于已安装 Agent；四个二进制先备份；任一步失败自动恢复备份并重启旧版本。装后核验安装哈希、进程与端口身份、版本/渠道/commit、Dashboard Worker、更新签名信任根、Runtime 状态、能力目录和 MCP stdio 边界。
已有实例运行时，开发安装沿用其运行模式。连接模式要求 Dashboard Worker 在线，独立模式要求本地服务在线且 Worker 显示 `not_applicable`。停机前还会核对制品对应的工作树哈希。`-DryRun` 中的 `test_filters` 和 `full_tests` 显示开发安装实际选择的验证范围。

产物与证据写入 `<build-root>/dev-install/<时间戳>-<源码哈希前12位>/`，包含 `build-record.json`、构建与测试日志、`artifacts/` 和 `result.json`；不写入 verified `artifacts/` 区域，不生成可部署 manifest。脚本强制 `HIMIND_BUILD_CHANNEL=local` 并嵌入官方 Agent 更新公钥。开放扩展策略允许省略扩展公钥。配置了扩展公钥时可以继续内嵌，运行时也可以从信任根目录加载。

## Python 环境

在运行 Agent 的 Windows 账户下一次性执行 `uv python install 3.12`，使用 uv 默认受管目录。新开的终端和桌面 Agent 都能发现该目录，不需要改 PATH。直接运行仓库脚本使用同一机器预检；统一入口要求 PowerShell 7.3+，以完整传递 Python 命令行参数：

```powershell
pwsh -NoProfile -File scripts/run-python.ps1 --version
pwsh -NoProfile -File scripts/run-python.ps1 -c "import sqlite3; print(sqlite3.sqlite_version)"
```

解释器选择顺序为：显式的 `HIMIND_HOST_PYTHON`、`UV_PYTHON_INSTALL_DIR` 指定的绝对目录、uv 默认目录（`%APPDATA%/uv/python`）、PATH 中的真实解释器。两个 uv 目录都先检查 Python 3.12 的版本链接，再按补丁版本从高到低检查已安装目录。无人值守任务应使用显式路径或受管目录；查找无需执行 uv，`python`、`python3` 和仓库验证使用同一选择顺序。显式设置失效时先修复该路径，或去掉设置以恢复自动发现。Windows Store 占位符不参与选择；验证和运行脚本不下载或安装 Python。

如果交互终端的裸 `python` 或 `python3` 命中 Store 占位符，且 uv 的用户 bin 目录已在该别名前面，可运行 `uv python install 3.12 --default --no-registry`，让 uv 创建用户级启动器。不要加 `--force` 覆盖其他安装的启动器，也不需要禁用 Store 别名。仓库命令仍使用上面的统一入口，避免依赖终端的 PATH、uv 启动器或 Codex 客户端随版本变化的 Python 路径。

预检实际运行 64 位 CPython 3.12+ 并查询 SQLite；构建收据记录解释器和运行库哈希。统一入口、构建验证和 Agent 宿主检查清除继承的 `PYTHON*` 设置，再启用 UTF-8、禁止写字节码缓存，并排除用户 site-packages。这样 `PYTHONINSPECT` 不能掩盖失败退出码，`PYTHONOPTIMIZE` 不能关闭断言，外部路径或编码设置也不会改变检查。设置只作用于命令进程及其子进程。Windows Agent 的预检计入检查时限，支持取消，失败时不会启动项目脚本。Python 脚本启动子解释器时用 `sys.executable`。

构建根、Cargo/npm 缓存、验证收据、证据和 verified manifest 是本机数据。身份包含 repository、工具链和 Runtime 位置；不要在开发机间复制或合并 `HIMIND_BUILD_ROOT`。每台机器独立运行 candidate 验证和构建；要传给另一台机器的是最终 package/installer，而不是带有绝对证据路径的 verified manifest。Git 分支和源码可通过团队正常 Git 流程同步。公钥可单独分发，签名私钥只留在受控签名环境。

构建签名环境变量：HIMIND_SIGNING_PUBLIC_KEY_PATH、HIMIND_SIGNING_KEY_ID、HIMIND_EXTENSION_SIGNING_PUBLIC_KEY_PATH、HIMIND_EXTENSION_SIGNING_KEY_ID。
本地安装默认读取 AgentHome/trusted-keys 下的官方公钥；公钥内容必须与产物记录匹配。
可使用 `-AgentHome <独立目录> -LocalPort <空闲端口> -StatePath <独立状态>` 隔离安装，显式传入两个公钥路径。
独立 AgentHome 默认使用 build-acceptance profile，避免共享生产 WebView/单实例资源。
安装前核验四个 EXE、公钥、外部客户端政策、合法完整或 local 组合验证及原始证据；逐卷计算复制、备份和回滚空间，再停旧进程。
部署不安装、预热或删除用户已有 Runtime；官方 AI 客户端由用户独立维护。
部署保留 EXE 备份；失败自动恢复文件、active-version 和原有可用性。
成功部署会固定 current/previous manifest 引用；重复安装同一产物保留原 previous。

每步明确 EXECUTED / REUSED / FAILED。evidence/<运行>/result.json 含本轮状态，REUSED 的 source 指向原始成功执行及 SHA-256。
源码含脏文件按内容哈希；锁文件、工具/构建参数、公钥内容、前端 dist、外部客户端政策改变会使相关结果失效。纯测试身份排除说明文件与提交号；提交号仍记录在来源中，且继续使嵌入该身份的二进制重建。
依赖和冻结产物亦校验内容。失败不进入缓存；中途源码变更使整轮失败。
candidate 覆盖 Rust 完整测试、前端 check:ui 和 VSCode 扩展测试；affected 按累计改动及调用方选择，纯说明不启动应用工具链，UI 不自动运行 Rust。构建脚本走隔离夹具；未知改动扩大检查，Rust 工具链变化扩大 Rust 测试。quick 仍检查前端和 Cargo，不是最轻入口；先 Explain，避免把名称当作耗时承诺。
格式检查限变更的 Rust 文件（affected 显式基线包括累计变更，无变更时检查 build.rs），不声称清除了历史全仓格式差异。
安装、健康、取消恢复等现场检查必须重新执行，不从历史收据推断当前可用。
旧 -SkipTests/-SkipIntegration/-SkipDependencyInstall 可用于开发构建，但不会生成允许部署的完整验证 manifest。
普通 affected/quick 结果仍不能部署。local 仅允许前端、VS Code 适配器、docs、README/AGENTS/CLAUDE 和 Copilot 入口变化；工具、配置、外部客户端政策和 local 渠道必须与完整基线一致。基线须有源码清单；旧格式收据先补一次 candidate。Rust/脚本/公共合同等变化拒绝 local；不支持 local 链式基线或 Skip。
local 核验当前前端/适配器检查（按输入身份执行或复用）、格式与二进制构建，明确 `full_tests=false` 并引用完整基线的 Rust 覆盖。旧 Rust 用例未在新 UI 上全量重跑，相关 UI/安装现场场景需要补验。只有 deploy-local 接受该收据，package/release 不接受。无需新产物的检查结束后停止，不为纯说明提交重新安装。
GitHub 发布脚本可用 -ArtifactManifest/-BuildRoot 消费 release-channel verified manifest，并把同一外部客户端政策传给安装包；它会校验 release channel、版本和制品收据，拒绝夹带旧 Runtime 条目。公开发布仍需配置发布签名；本机 unsigned package 只作打包验证，不是可发布签名产物。

回收默认保留最近两个制品、所有 current/previous pins、被 local pin 引用的完整基线、最近使用的 target 槽及全部证据。
超预算缓存可重建，Apply 会清空对应缓存目录；固定 target 总量仍超预算时会明确报告保留部分超标。
预算是回收策略而非文件系统硬配额。应定期运行回收；证据、隔离实例和未完成 staging 不自动删除，以便故障调查。
Plan/Apply 使用同一写锁，并检查遗留原生进程、路径归属和目录链接；不涉及源码、生产目录或别的项目。
回滚代码：还原本分支构建脚本和 build.rs；旧候选/备份不受缓存清理影响。无需变更全局工具配置。

可重复检查：check-build-machine.ps1、check-build-support.ps1、check-build-pipeline.ps1、check-build-cache.ps1、check-deploy-local.ps1。
除机器预检外，其余四个夹具检查接受 FixtureRoot，建议放在空间充足且有正常执行权限的受管盘。pipeline 检查使用真实小型 Rust/npm 工程，覆盖跨提交复用、累计差异、local 准入及拒绝，不能代替实际 Agent 安装验证。
本机实测结果与来源见本任务 .himind/long-tasks/20261116-fast-build-storage-optimization；不把小工程耗时当成 Agent 性能。

本机隔离实测（Windows x64、Rust 1.97.1、Node 22.18.0；观测到其他任务并行编译）：完整 Agent 候选 1,098s，包含 Rust 全测 474s 和 release 构建 528s；无改动候选 36.7s，8 个阶段均从哈希核对过的成功收据复用；Rust 单文件变更 360s，UI 变更 477s（前端重建 1.8s）。这轮完整验证覆盖 2,162 个 Rust 测试通过、VS Code 10 项测试通过、前端检查通过。另一次 513s 冷 release 编译只作为编译耗时记录；该操作最终因并发源码漂移失败，且没有安装，不能计作冷候选通过。

以下是退役前 bundled Runtime 版本的历史测量，不是当前 external-clients 包的验收：首次隔离安装 39.5s，重复安装 30.1s；使用同一 verified manifest 的本机打包通过，四个 EXE 和 Runtime SHA-256 与冻结制品一致。仅 package/check 脚本末次修复使用定向验证，没有为此重跑 Rust 全测；完整候选来自 `agent-candidate-result.json`，安装/回滚/拒绝证据分别在 `agent-install-*-result.json`，打包在 `agent-package-validation.json`。verify target 实测约 4.55 GB；全部实际路径、耗时、并行采样说明见本机 evidence/agent-measurements.json。Windows 卷采样包含并行任务，不代表本任务进程峰值。
