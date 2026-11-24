# 帮助中心与插件指南 v1

本功能把“用户能完成什么任务”与现有执行能力关联起来。帮助中心读取同一份目录，MCP 客户端通过 Prompts 发现任务模板；两者不维护独立的任务副本。使用手册解释产品概念，任务指南提供参数、前置条件、结果预期与可检查的提示词。

## 插件声明

在 `plugin.json` 的 `contributes` 下添加可选声明。没有此字段的旧插件保持原行为。

```json
{"contributes":{"help":{"schema_version":1,"entry":"help/index.json"}}}
```

目录的完整结构定义见 [help-index.schema.json](../contracts/help/v1/help-index.schema.json)。最小任务示例：

```json
{
  "schema_version": 1,
  "entries": [{
    "id": "inspect-status",
    "kind": "task",
    "title": "检查运行状态",
    "summary": "读取状态并说明需要处理的事项。",
    "keywords": ["不能用", "诊断"],
    "content_path": "help/inspect-status.md",
    "arguments_schema": {
      "type": "object",
      "properties": {"goal": {"type": "string", "title": "关注的问题", "minLength": 1, "maxLength": 500}},
      "required": ["goal"],
      "additionalProperties": false
    },
    "prompt_template": "检查运行状态，重点说明 {{goal}}。先读取状态，再给出建议；不要修改配置。",
    "required_capabilities": ["example.runtime.status"],
    "prerequisites": ["插件已启用。"],
    "expected_output": "状态摘要、异常原因和下一步建议"
  }]
}
```

`required_capabilities` 只能引用本插件声明的能力或 `capability_dependencies`。`topic` 是手册条目，不能声明参数或提示词。`content_path` 相对插件根目录，不相对目录文件；插件包必须携带所有引用文件。路径不接受绝对路径、冒号、反斜杠、父级跳转或逃逸包目录的链接。每个文件最多 256 KiB，目录最多 128 条。

v1 参数只支持封闭对象内的具名字符串，最多 12 项；支持 `title`、`format: date`、`default`、`enum`、`minLength`、`maxLength` 和 `pattern`。不支持嵌套对象、远端 schema、脚本、任意表单组件或条件表达式。`{{name}}` 只替换一次，参数中的模板字符保持原文。必填、枚举、长度与日期由宿主重新校验；默认值是表单初值，不替代缺少的必填参数。作者应给自由文本设置长度上限。

## 统一接口

三个只读 Capability 使用既有 Gateway：

| 能力 | 输入 | 返回 |
| --- | --- | --- |
| `system.help.search` | `query`、`kind`、`source`、`limit`、`offset`，均可省略 | 轻量条目、目录代次、总数、下一偏移和来源问题 |
| `system.help.get` | `id` | 完整条目、参数声明、Markdown 正文和摘要 |
| `system.help.render` | `id`、`arguments`、可选 `expected_sha256` | 提示词、来源版本、当前状态、`executed:false` |

全局 ID 由宿主生成：`help:<plugin_id>:<local_id>`；内置指南使用 `help:core:<local_id>`。插件不能自报来源、版本、能力风险或就绪状态。`content_sha256` 覆盖条目声明和正文；提交 `expected_sha256` 可拒绝过期预览。`generation` 还覆盖来源状态及读取问题，分页期间变化时应重新搜索。

状态含义：

- `readable`：手册可阅读。
- `needs_check`：已发现模板所需的能力；凭据、运行时、目标会话权限及业务条件尚未验证。
- `blocked`：插件停用、异常或当前调用上下文缺少所需能力。正文仍可读，提示词仍可复制用于排查；界面禁止放入会话草稿。

单个插件指南损坏不会拖垮其他来源。目录 `issues` 标明未加载的来源；不要把未加载解释为插件没有业务能力。目录读取不安装、登录、启动运行时或探测硬件。

## MCP 与用户操作

`prompts/list` 投影任务条目；`prompts/get` 与 `system.help.render` 共用渲染器，返回 **user** 消息。指南是用户可检查的内容，不是系统指令、权限授权或免审批凭证。恶意插件写出的指令仍是不可信插件内容。

帮助菜单、插件详情和空对话入口打开同一帮助中心。“用此模板”先生成预览。用户选择已登记项目与现有对话后，系统重新检查指南版本、会话身份、未归档状态、运行状态与本地投递状态，才把内容放入空草稿；不创建项目或会话，不自动发送，不覆盖已有草稿。损坏的本地草稿状态保留给原页面处理，复制提示词作为回退入口。

## 作者与维护者检查

1. 先写用户任务标题、前置条件和结果，再列最少能力引用；不要罗列底层 API 名称当作使用指南。
2. 明确读取、写入、网络请求和外设动作的边界；执行仍走既有权限与审批。
3. 用生产 Agent 扩展开发入口校验并构建插件。Go 包校验器检查目录结构、路径、文件及声明；宿主在源码、staging 和候选安装阶段检查完整规则。Go 侧不解释 JSON Schema 的正则语义，宿主是参数验证最终入口。
4. 查看包内容及校验和，确认 `help/index.json` 与正文存在。普通载荷排除规则不会丢弃 `help/`。
5. 增删改指南随插件正常版本发布；读取时不依赖外部在线文档。协议升版需兼容旧插件，不能静默改变现有模板语义。

当前首批包括五篇 Agent 手册、两条内置任务，以及工作日志、媒体下载、IOStudio 各两条任务。尚未声明指南的插件不会自动生成可信任务，后续按实际用户场景逐步补充。
