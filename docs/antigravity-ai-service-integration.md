# Antigravity 使用 HiMind 已有模型服务

本轮实现 Antigravity App 的 Enterprise Gateway 配置适配，复用 HiMind 已注册服务、模型白名单、聚合入口和 OpenAI 网关。**真实 App 模型选择与调用尚未验收，不能据此宣称目标链路已交付。** 隔离启动客户端的命令被自动审批检查拒绝；没有修改生产客户端配置或账号，也没有安装本轮 Agent。

## 客户端与版本边界（2026-12-11 核对）

| 入口 | 公开能力与本机事实 | 本轮范围 |
| --- | --- | --- |
| Antigravity App Enterprise Gateway | [官方文档](https://docs.cloud.google.com/gemini/enterprise/docs/ai-developer-tools/connect-enterprise-gateway)列出 App 2.15.0+、Windows/macOS/Linux，支持 `openai` Chat Completions 和默认 `genai` | 本机安装版 **2.35.2**。适配 2.30+ 用户文件；配置生命周期与网关探针另行验证，App 端未启动验收 |
| App 个人 Gemini BYOK | [模型文档](https://antigravity.google/docs/models/)要求 2.38.0+ 和个人 Google 账号，固定直连 Gemini Developer API，不支持自定义端点 | 与 Enterprise Gateway 是不同模式；不采用 |
| 官方 `agy` | 初始 PATH 与默认安装位置未发现 CLI。官方清单下载 Windows x64 **1.5.28**，校验 SHA-512，实际运行 `--version`、`--help` | 没运行安装器、没改 PATH/登录。企业网关官方平台表只列 CLI macOS/Linux；Windows 的真实调用未验证。App 的共用配置可能影响同机 agy |
| CLI Gemini API 模式 | [认证文档](https://antigravity.google/docs/install/?tab=cli)、[设置](https://antigravity.google/docs/settings?tab=cli#custommodelsconfig-and-gcp)、[JSON Schema](https://antigravity.google/schemas/v1/settings.json)：`modelProvider=gemini`、`GEMINI_API_KEY`、`GOOGLE_GEMINI_BASE_URL`，`customModelsConfig.customModels` 可增加 `/model` 条目 | 备选入口；需要 Gemini 线协议。本轮未实现 Gemini 入站，未冒充已有 App/IDE 能力 |
| IDE 扩展 | 企业网关文档列 VS Code/Visual Studio 经 CLI 1.2.15+；JetBrains/Zed ACP 1.3.0+ 只支持 `genai` | 不自动配置独立 Antigravity IDE 或 IDE 扩展；未现场验证 |
| Web / SDK / `agy acp` | Web 不支持企业网关；SDK 是独立应用接口；ACP 是执行器通信 | 均不能替代 App 模型注册，不属于本轮交付 |

官方 Enterprise Gateway 环境变量为 `AGY_LLM_GATEWAY_URL`、`AGY_LLM_GATEWAY_API_KEY`、`AGY_LLM_GATEWAY_WIRE_PROTOCOL`、可选 `MODELS/HEADERS/CA_CERT`。管理员策略优先于环境变量，环境变量优先于用户文件。官方 URL 描述为 HTTPS；本机环回 HTTP 是否被 App 2.35.2 接受仍须现场证明。仅设置 `GEMINI_API_KEY` 不能配置模型服务。另核对 `%LOCALAPPDATA%/agy/bin/agy.exe` 与 `~/.gemini/bin/agy.exe`，均未发现已有二进制。

## 采用的成熟实现与本地差异

固定参考 [yetone/magpie@531153f25045e445745a3f56ea69efa67ebc7f6c](https://github.com/yetone/magpie/tree/531153f25045e445745a3f56ea69efa67ebc7f6c)，MIT，Copyright 2026 yetone。许可证和采用说明保存在 [third-party/magpie](../third-party/magpie/README.md)，并沿仓库既有 Windows 资源机制内嵌归属。

| 上游逻辑 | 本地模块 | 保留的本地约束 | 验证场景 |
| --- | --- | --- | --- |
| `internal/agent/antigravity.go` 的 gateway/default/list/listSource 保存恢复、同步及 App/agy 共用文件边界 | `src/app/ai_provider_import/antigravity.rs` | 复用当前用户加密快照、客户端事务补偿、来源冲突、期望修订和字段漂移；仅写本机令牌 | 原配置恢复、重复导入、合法模型选择保留、令牌漂移拒绝、失败回滚 |
| `internal/gateway/antigravity_models.go` 的 `list` 目录、默认项优先、已知元数据与 32 条限制 | `src/app/inference_gateway.rs` | 复用当前绑定的服务 ID/模型白名单；未知元数据省略；超过 32 项注册拒绝；不生成推理档位别名 | 目录范围、默认顺序、上限、未知模型拒绝、请求转发 |
| 上游针对 Windows、agy held、switch/restart、WSL 的测试 | 本地定向测试及版本边界说明 | 已读取参考测试，不声称执行上游测试；不迁移旧路径，不修改 WSL 配置，不增加执行器/订阅插件 | 只证明本轮实际执行的场景 |

用户文件字段源自 magpie 固定实现观察，**不是全部都被 Google 公开承诺的稳定配置 API**。本机安装包只读检查确认 App 2.35.2 的 `paths.js` 使用 `.gemini/config/config.json`，语言服务帮助提供独立 `--gemini_dir`。这些事实不等于客户端已加载本轮配置。

另读取 [CC Switch v4.0.52](https://github.com/farion1231/cc-switch/tree/v4.0.52) 的 `agy_config.rs`、`live/project/agy.rs`、`agy_direct.rs`、`agy_editor.rs`、`agy_smoke_tests.rs` 及两份接入设计文档。MIT，Copyright 2025 Jason Young，归属在 [third-party/cc-switch-agy](../third-party/cc-switch-agy/README.md)。采纳其环境覆盖边界、上下文至少为输出上限两倍的发布约束，以及 OpenAI 模式不承诺图片字节传输的规则；没有复制其账号、数据库、MCP/Skills 或执行器层。其私有 `--gemini_dir` 设计仅作为隔离参考，不用于绕过本轮启动拒绝。上游测试未运行。

不同上游观察的 `supportsImages`、thinking/effort 随 App/CLI 版本变化。本轮 App 专用目录采用最小字段，不发布图片或推理档位能力；只发布可确认的上下文和合规输出上限，未知字段省略。文本真实调用通过也不升级为图片/工具/推理能力验收。

## 调用路径与使用入口

在 HiMind「工具接入 → Antigravity App → 模型」选已有 AI 服务或带 `openai-chat` 入口的聚合 Profile，然后使用现有主要操作「使用此服务」。App 当前只写 `~/.gemini/config/config.json`，模型选择继续在 App 内完成。2.15–2.29 的旧 `~/.antigravity/settings.json` 不自动迁移，注册前在 Windows 安装登记信息核对 2.30+；`HIMIND_ANTIGRAVITY_CONFIG` 是隔离验收的显式路径入口。

路径：App → 本机 HiMind `/v1/models` 与 `/v1/chat/completions` → 绑定的 `service_id` / `upstream_model` → 已有 OpenAI Chat 或 Responses 上游。Responses 沿用现有 Chat→Responses 互译。Anthropic-only 服务没有 Chat 入站互译，明确拒绝；不把未知协议改标成兼容协议。

App 配置包含 `gateway.enabled/url/apiKey/wireProtocol=openai`、`models.defaultModelId` 与 `models.listSource`。真实上游密钥仍由 HiMind DPAPI 存储和解密，不写入 App。`/v1/models` 对 Antigravity 令牌同时返回 OpenAI `data` 与 App `list`，两者来自同一绑定白名单；这样保持现有 HTTP 边界丢弃 query 的规则。不会放宽鉴权、Host、Origin、请求大小或流式传输检查。

同步保留仍在白名单里的 App 模型选择和未托管用户设置。网关字段/令牌改变时按现有同步差异确认处理；撤销若发现新的网关选择则拒绝覆盖。原 gateway（可能带用户密钥）、default/list/listSource 在绑定记录中加密保存；撤销恢复原字段、保留其它设置并撤销本机令牌。缺失/损坏快照不猜测删除共享配置。

App 与 agy 共用配置，网关模式不能同时使用 Google 账号模型认证，依赖账号的功能可能不可用。界面在主要操作旁说明此后果，并隐藏直连密钥写入操作。管理员 gateway、`AGY_LLM_GATEWAY_*`、旧 `GEMINI_API_KEY` 或 `GOOGLE_GEMINI_BASE_URL` 覆盖存在时停止写入；不会改用户 shell 环境。

## 验证与剩余现场条件

起始 Git 根：`F:/WebProjects/项目看板/himind-agent`，`main`，HEAD `d08a75ccb3ddbcde823c0574de3fdf84aa6c7659`，领先 origin/main 5 笔，另有 11 个在途前端路径。实施在 `G:/.codex/worktrees/antigravity-himind-import/himind-agent`、`codex/antigravity-himind-import`，未搬用此前只读工作树的提交。

原件位于该工作树 `.himind/reviews/20261211-antigravity-himind/`：`official/` 为官方 HTML/Schema/CLI 清单，`magpie/` 为固定源码和许可证；`plan.json` 为累计影响规划。共享路径触发保守全量回退，本轮按验证策略选择受管 `dev` 槽的编译与模块/调用方检查，没有运行 candidate 或生产安装。

自动审批拒绝的两条命令：运行 `agy models` 并设置独立子进程用户目录；运行已安装 App 语言服务并通过 `--gemini_dir` 指向隔离目录。工具均仅返回 **`blocked by policy`**，没有提供更具体原因，命令未执行。未通过改生产配置、内部 OAuth 令牌、私有数据库或其它启动方式绕过。

实际执行与复用如下，不把不同源码轮次加成一个“全量通过数”：

| 检查 | 本轮结果与原件 | 适用边界 |
| --- | --- | --- |
| Cargo 编译检查 | `check-r6.stderr.txt`，`cargo check --locked --bins` 成功；最终适配器修改由 `test-build-r7.jsonl` 成功编译 | 受管 dev 槽，无安装产物 |
| 导入生命周期模块 | `app-ai_provider_import-tests-final.txt`：256 通过、0 失败、1 默认忽略 | 之后变更集中在 Antigravity 适配器，最终 `antigravity-tests-r7.txt`：10 通过、0 失败、1 默认忽略；包含显式 null、漂移确认同步与撤销 |
| 网关模块 | `app-inference_gateway-tests-final.txt`：270 通过 | 后续只收紧 App catalog 字段，r6 的专用目录与聚合目录调用方各 1 项通过；传输、鉴权、失败恢复逻辑未改，复用该模块原件 |
| 兼容矩阵 / 聚合入口 | `targeted-results-r6.json`：25 / 15 项通过 | 最后两项适配器测试/快照修改未改这两模块 |
| 前端 | `typescript-final.log`、`frontend-build-final.log` 成功；3 个服务注册/路由/聚合检查通过；`browser-final/result.json` 15 个场景通过，含 App 共享网关提示几何检查 | React + Tauri 夹具，已安装 Chrome；不代表原生 App |
| 真实已有服务网关探针 | `live-gateway-r7/result.json`、`models.json`、`response.sse.txt`、`live-gateway-test-r7.txt`：1 通过 | 原服务 `opencode-go`，模型 `deepseek-v4.1-flash`，别名 `opencode-go/deepseek-v4.1-flash`，3.57 秒 |
| 实际 App / IDE / CLI 调用 | 未完成；`approval-blocks.json` | 不计作通过，不用 SDK、夹具或宿主 HTTP 探针替代 |

真实服务探针使用复制到隔离目录的已注册服务加密记录和原服务 ID/模型白名单，发送 `Reply with exactly HIMIND_GATEWAY_OK. Do not use tools.`。目录、非白名单模型拒绝、可读流式响应及 `[DONE]`、撤销后的 401、原配置恢复和加密来源原件未变均通过。它只证明本机网关与上游，不证明 App 目录读取、实际下拉选择或 App 响应展示。生产 AI 服务文件最终 SHA-256 为 `c2f0767beccba920f5982efa6b6501569a61905f9dbab0ded79ba29d3fe38ee0`，与探针前一致。

修复原件保留：默认线程栈导致既有服务删除集成用例栈溢出，沿仓库现有脚本使用进程级 `RUST_MIN_STACK=16777216` 后通过；新增客户端的两处清单断言更新；真实探针发现 `localhost` 识别遗漏，修复并补回归后通过。Playwright 默认浏览器缺失，使用脚本支持的本机 Chrome 路径后通过。未抹除失败日志或修改产品预期以消除失败。

仍需在允许隔离启动的环境完成：App 2.35.2 配置读回 → 真实目录与下拉选择 → 无敏感提示 → HiMind 请求关联的服务/模型及流式响应 → 撤销并重启后原配置恢复。若环境要求登录、授权或策略变更，由用户处理相应现场步骤。源码实现与证据先供审阅，不把尚未执行的现场条件标为通过。
