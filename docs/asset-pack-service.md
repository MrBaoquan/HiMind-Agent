# Agent 素材包服务

实现目标：Agent 0.3.94。当前任务的构建、安装与真实界面验收状态以工作区
`.himind/long-tasks/20261126-agent-asset-pack-service/` 的证据为准。

素材包是版本化资源制品。Agent 负责发现、资源定位、完整性、版本、打包与安装；
消费插件负责解释模板、渲染、当前来源授权和项目确认。品牌不是插件，每个品牌无需注册工具。

```mermaid
flowchart TD
  UI[市场 / 我的能力 / 扩展开发] --> G[Capability Gateway]
  AI[AI 客户端] --> G
  C[消费插件的每次调用 Broker] --> G
  G --> A[Agent 内置 asset.pack 服务]
  A --> I[用户级安装目录]
  A --> W[已登记工作区资源目录]
  A --> M[现有素材包目录协议]
  C --> D[领域渲染 / 项目审批 / 来源权限]
```

## 服务位置与适用场景

- 封面品牌：主副标题版式、字体、印章、色彩和预览由品牌包携带；视频封面工具解析并渲染。
- 创作模板：分镜、动画模板、图表和提示词由素材包保存；创作台按资源角色与运行时选用。
- 多工具品牌：同一包可同时声明封面、字幕或文档资源。工具只读取自己理解的资源。
- AI 与工作流：先搜索和描述，固定版本、资源与摘要，再交由对应工具执行。
- 团队分发：本地 `.hmpack` 交付、导入和并存管理；不另建市场服务器。

本服务不管理原始媒体下载、知识库检索、模型配置或项目审批。
安装和预览不执行包内脚本，也不表示取得再分发授权。

## 三个用户入口

| 入口 | 用途 |
| --- | --- |
| 市场 → 素材包 | 搜索本地可用资源及既有目录，查看预览、工具和许可证，导入或安装 |
| 我的能力 → 素材包 | 查看实际安装的版本、内容摘要，按版本卸载 |
| 扩展开发 → 选择工作区 → 素材包 | 校验清单与预览、生成制品、验证实际候选归档 |

同一 `AssetPackPanel` 使用同一 Gateway；素材包不进入可执行扩展类型，不注册包内能力。
开发入口按工作区来源查询，已安装相同版本不会隐藏源码中的素材包。

三个入口的类型页签使用同一 `ExtensionSearch` 控件，搜索固定在页签下方。同一页面共用关键词，切换类型保留关键词并仅过滤当前类型；离开页面后由页面生命周期重置。素材包面板消费所在页面的搜索状态，不再显示第二个搜索框。清空按钮及非输入法组合状态下的 Esc 均清空并保留输入焦点；独立工作流等入口保持自己的本地搜索。
待发布目录项显示“尚未开放下载”；它们不冒充可安装制品。

## 协议与存储

- 沿用 `himind.asset-pack.v1`，资源包含 `id/type/path/role/runtime`。
- `.hmpack` 是 ZIP，根 `package.json` 使用 `himind.asset-package.v1`，声明每个文件大小与 SHA-256。
- 默认安装路径：`%LOCALAPPDATA%/HiMindAgent/asset-packs/<id>/<version>`。
- `HIMIND_ASSET_PACK_HOME` 可覆盖安装根；不改变已有项目里的固定版本引用。
- 只读扫描已登记扩展工作区的 `asset-packs` 与 `style-packs`，支持按需传 `workspace_root`。
- 旧 `style-pack.json` 文件夹只读投影为兼容资源；发布需要完整清单与预览，不自动改写源码。
- 目录沿用 `himind.asset-catalog.v1`，读取共享目录及工作区 `catalog/asset-packs.json`，兼容 `HIMIND_ASSET_CATALOG`。

新安装保留 `package.json`、`install.json`，有来源凭据时保留 `rights-provenance.json`。
旧安装没有 `package.json` 时，只读核对 `install.json` 指向的原始归档 SHA-256，再用其文件清单核验。
原始归档缺失或不匹配时显示核验失败，不补写或静默信任安装内容。

## 能力接口

实际 Schema 以 `system.capability.describe` 为准。

| 能力 | 输入与结果 |
| --- | --- |
| `asset.pack.list/search/versions` | 可按关键词、类型、角色、运行时、来源筛选；返回精确版本、摘要、来源、冲突与完整性 |
| `asset.pack.describe` | `pack_id/version`，冲突时需 `content_sha256` |
| `asset.pack.resolve` | 精确包引用 + `resource_id`，可指定运行时；返回受控资源路径 |
| `asset.pack.read` | 同上，返回资源 base64；上限 10 MiB |
| `asset.pack.validate` | 精确包引用；检查清单、资源、入口和可解码预览 |
| `asset.pack.package` | 精确包引用、工作区与新输出路径；来源资源还需当前消费域提供 `source_rights` |
| `asset.pack.candidate.test` | 实际 `package_path`，可固定包身份及摘要；临时解包核验，不安装、不执行 |
| `asset.pack.install` | `.hmpack` 路径，可固定包身份与归档摘要；校验后原子安装 |
| `asset.pack.uninstall` | 包 ID、精确版本与内容摘要；只移除该安装版本 |
| `asset.pack.catalog.list/install` | 目录状态查询；安装需已发布 HTTPS 制品及有效 SHA-256 |

标准 `market.search/installed/install.plan/install` 支持 `kind=asset_pack`，
复用上述目录与安装器。安装计划绑定来源、版本、制品摘要和落点。
当前不做远端目录同步或公共发布。

## 版本与完整性规则

同版本同内容安装幂等，同版本不同内容拒绝覆盖，更新发布新版本。版本可并存。
缺失固定版本绝不回退到最新版本。同 ID/版本不同来源内容显示冲突；
只有明确的内容摘要可选择来源，不能根据工作区优先级静默覆盖交付身份。

`content_sha256` 是有序文件路径、大小和文件摘要组成的包内容摘要，排除安装元数据与构建目录。
它与 `.hmpack` 的 `package_sha256`、封面引擎原有 `template_sha256` 分别保留。
安装和候选验证拒绝越界路径、链接、重名、未声明文件、摘要差异与保留元数据；
上限为单文件 1 GiB、展开总量 4 GiB、50,000 文件。

消费插件逐项声明 `asset.pack.*` 的实际操作 ID，通过每次调用注入的 broker URL/token 请求。
`asset` 已登记为 ADR-0119 的宿主领域，`asset.pack.*` 在统一命名规则中限定为 `local`，
与封面渲染等消费方领域能力分开。该登记不扩大插件通配授权。
没有 broker 或宿主失败时明确报错，不退回私有扫描目录。`asset.*` 通配符不能授予素材包管理权。
插件依赖数量上限 64，仍核验每条允许范围与重复项。

## 消费者迁移

视频封面工具 0.2.1 与创作台 0.96.483 要求 Agent 0.3.94。
创作台旧 `media.workbench.asset.*` 的通用管理操作转发宿主；
领域物化、素材包创作、当前来源权限和项目确认仍由创作台完成。
旧私有安装辅助代码仅保留兼容测试路径，不再作为运行时回退。

封面项目引用保留：`pack_id/pack_version/style_id/brand_id/template_sha256/engine_version`，
新增 `pack_content_sha256`。旧项目未保存新字段时保持兼容；已有模板摘要继续校验。
刷新与升级不写回旧项目引用，用户重新选择时才采用新版本。

皖美拾光 1.0.0 的 editorial-gold 与艺路繁华 1.0.0 的 ink-gold、jade-mist、
burgundy-silk、slate-poetry 沿用原包。3:4 视频铺底，主标题最多 30 字、副标题 40 字，
各最多两行、不截断；当前任务不重新设计品牌包内容。

## 验证与部署边界

单元测试覆盖只读旧安装、篡改与冲突、精确版本、候选归档、运行时拒绝、
卸载保留其他版本和项目输出，以及来源凭据不授予新的再分发权限。
Go 消费者通过鉴权 broker 合同夹具验证，夹具不是生产 Agent E2E。

宿主候选必须完成正式构建门禁后，取得生产替换确认；之后复核实际进程、
端口、profile、版本与摘要，完成三个真实入口及两个消费工具的界面验收。
新宿主生效前不激活依赖它的插件。回滚先恢复旧消费者，再恢复宿主，保留原数据与包版本。
