# 能力归属身份与管理投影迁移（设计）

状态：待评审
范围：`src/capability/types.rs`、`src/skill/resolver.rs`、`src/workflow/preflight.rs`、
`src/app/plugin_manager.rs`、`src/app/extension_source.rs`、`src/mission/assignment.rs`、
`src/skill/{copilot,codex}.rs`（收据）。

## 1. 要解决的两个问题

**P1 前缀被当成了身份。** 能力的 `source` 是「表面归属」：插件包 `package_role=application`
时注册为 `app:<id>`，否则 `plugin:<id>`（[service.rs:11294](../src/capability/service.rs)）。
依赖检查却把它当身份用，硬编码 `plugin:<id>` 做等值匹配，于是：

- application 角色的插件，工作流预检永远认为「未安装」；
- 技能里 `provider: <插件 id>` 的依赖永远判 missing。

**P2 投影收据把「位置」当成了「目标」。** 托管投影的收据记录 `workspace_id = sha256(路径)`。
目录一旦搬家（本次：技能从 `himind-extensions/skills/` 搬到 `himind-short-video/skills/`），
旧收据与新区间对不上，保护条款拒绝覆盖；而删掉收据又会走「不是托管目录」分支。结果是
只能手工删整份投影——把一次可自愈的迁移变成了人工事故。

## 2. 设计原则

1. **身份与表面分离**：依赖只比「谁拥有这份契约」，不比展示前缀。前缀可以变（plugin/app/
   未来的 connector），身份不变。
2. **身份从契约来，不从名字来**：`contract_source` 已经是 `plugin:<id>:manifest`，它描述
   契约归属；`source` 只用于发现分组与 UI 展示。
3. **位置不是身份**：托管目标用注册表里的稳定 `(project_id, workspace_id)`；路径只在没有
   项目身份时作为兜底指纹。
4. **保护不可削弱，但必须可自愈**：内容被改过就拒绝；只是位置变了就「收养」并留痕。
5. **旧数据只读兼容**：`source` 字符串和 v1 收据都不迁移、不重写，除非发生收养。

## 3. P1：能力归属身份

### 3.1 模型

```rust
pub(crate) enum OwnerKind { Plugin, Application, Mcp, Builtin, Core, Other }

impl CapabilityDescriptor {
    /// 契约归属的稳定身份：优先解析 contract_source，退化为剥掉 source 的已知前缀。
    pub(crate) fn owner_id(&self) -> Option<&str>;
    pub(crate) fn owner_kind(&self) -> OwnerKind;
    /// 依赖匹配的唯一入口。`expected` 允许写成 `id` / `plugin:id` / `app:id`。
    pub(crate) fn owned_by(&self, expected: &str) -> bool;
}
```

实现要点：

- `owner_id`：`contract_source` 形如 `plugin:<id>:manifest` → 取中间段；`builtin` → `None`（内建
  身份由 `builtin:`/`agent` 规则单独处理，保持现有语义）；`mcp:<id>:*` → 取 `<id>`。
- `owner_kind`：顺带给出，供发现分组/诊断使用；**任何依赖判断都不得读它**——角色不是身份。
- `owned_by`：把 `expected` 归一化（剥前缀）后与 `owner_id` 比较；同时保留现有「内建插件」的
  等价规则（`builtin_plugin_entry`）。

### 3.2 调用点收敛（7 处）

| 文件 | 现在 | 改为 |
| --- | --- | --- |
| `skill/resolver.rs:371` | `actual == plugin:{expected}` | `capability.owned_by(expected)` |
| `workflow/preflight.rs:343` | `source == plugin:{id}` | `available.iter().any(\|c\| c.owned_by(id))` |
| `app/plugin_manager.rs:324` | `dependency_owner = plugin:{id}` | 记录 `owner_id` + `owner_kind`，展示时再拼前缀 |
| `app/extension_source.rs:846/1698` | 同上 | 同上 |
| `mission/assignment.rs:101` | `source: plugin:{id}` | 归一化 id |

**不做的事**：不在每个调用点加 `|| source == app:{id}`。那只是把同一处判断复制成七份，
下一种前缀出现时再错七次。

### 3.3 兼容

`source` 字符串保持原样（持久化数据、UI、日志都依赖它）；`contract_source` 已经是现状，不新增
字段。等于零数据迁移。

## 4. P2：托管投影的目标身份

### 4.1 收据 v2（只加字段，不改名）

```json
{
  "schema_version": 2,
  "client": "claude",
  "skill_id": "com.himind.cover-title-assistant",
  "version": "0.1.0",
  "target_kind": "workspace",
  "workspace_id": "sha256:…",
  "project_id": "…",
  "rendered_root": "...",
  "checksums": { "...": "..." },
  "adopted_from": { "workspace_id": "sha256:2fa8…", "at": "…" }
}
```

关键取舍：**保留扁平的 `workspace_id`，只新增可选字段**，不做嵌套改名。旧版本 Agent 读到 v2
收据时仍能反序列化出 `workspace_id` 并正常工作（未知字段被忽略），只有新版本才看 `project_id`
和 `adopted_from`。这样「装了新构建」不会让「回退到旧构建」把投影当成非托管目录。

- `project_id` / `workspace_id` 优先取自工作区注册表：位置变了但项目没变时 id 不变；
- 未注册的目录（测试、临时目录）回落到 `sha256(path)`，与今天一致；
- v1 收据照读；只有在发生收养时才写成 v2。

### 4.2 收养（adoption）算法

覆盖前判断顺序：

```
if 目录没有收据           → 拒绝（不是托管目录）
if skill_id / client 不符 → 拒绝（别人的技能）
if target.kind 不符       → 拒绝（换了投放类型）
if workspace_id 不符:
    if 收据的 managed 文件校验和全部未被修改:
        → 收养：以新 target 重写收据，记录 adopted_from
    else
        → 拒绝（内容已被改过，不能静默接管）
if 已存在且校验和一致      → 幂等，不写盘
```

配套地，`source_root` 从「权威」降级为「来源线索」：**不再参与覆盖判断**。它记录的是
「这份投影最初从哪个版本目录渲染而来」，跨 profile（development → production）时会变，本就不该
阻断生产侧重建。真正决定能不能覆盖的是：内容是否被改过 + 是不是同一个技能同一个目标。

### 4.3 搬家预防

构建/扫描工作区时跳过点投影目录（`.claude`、`.cline`、`.codebuddy`、`.gemini`、`.github`、
`.kiro`、`.opencode`、`.workbuddy`、`.agents`）。搬目录时就不会把旧收据一起搬走。

## 5. 测试矩阵

P1（表驱动，`plugin` / `app` / 无前缀 三态 × 命中/未命中）：

- application 角色插件的能力，`owned_by("com.x")` 为真；
- 依赖写成 `plugin:com.x`、`app:com.x`、`com.x` 三种写法都能命中同一份能力；
- 内建插件仍按 `builtin` 规则命中（不回归）；
- 无关插件不命中；
- 工作流预检：application 插件存在时不再报 `plugin.unavailable`；
- 技能预检：8 条 application provider 依赖全部 `ready`。

P2：

- 收据 v1 + 路径变化 + 内容未改 → 收养成功，收据变 v2，`adopted_from` 有值；
- 收据 v1 + 路径变化 + 内容被改 → 仍然拒绝；
- 收据 v2 + 目标不变 + 内容一致 → 幂等（不写盘）；
- 不同 client / 不同 skill → 拒绝；
- 搬家后首次构建：投影重建，无人工清理。

## 6. 落地顺序与验收

1. 加 `owner_id/owner_kind/owned_by` + 单测；
2. 收敛 7 个调用点 + 预检/解析测试；
3. 收据 v2 读取、收养算法、`source_root` 去权威化 + 测试；
4. 构建/扫描跳过点目录 + 测试；
5. 重编译安装 → 清一次现有陈旧投影 → 重跑全量构建，期望 14/14。

**回滚**：第 1–2 步是纯读路径改判，回滚只需回退文件；第 3 步写的 v2 收据是**加字段**，旧代码
仍能反序列化并按 v1 语义工作（只是不认 `project_id`），因此不需要数据回滚。

## 7. 影响与风险

- 收敛后 application 角色插件第一次真正可用；此前它们只是「能力注册了但流程看不见」，属于
  静默降级，修复会让若干工作流/技能突然从「不可用」变成「可用」，需要在交付说明里点明。
- 收养会把「拒绝覆盖」变成「自动接管」；边界严格限定为「同一技能、同一客户端、同一目标类型、
  托管文件未被修改」，且留痕。若产品上不接受自动接管，可退化为「报错附一键接管入口」。
- 依赖匹配改为身份比较后，`mission/assignment.rs` 等处的字符串若曾被持久化，需要一次性兼容
  （读旧值归一化，写新值归一化）。
