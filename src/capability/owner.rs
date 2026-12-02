//! 能力归属身份。
//!
//! 能力描述里的 `source` 是「表面归属」：同一个插件包按 `package_role` 注册成 `plugin:<id>`
//! 或 `app:<id>`，远程 provider 还会再把它覆盖成别的形态。依赖判断要回答的是另一个问题：
//! **这份能力由谁拥有**。因此这里的唯一原语是「拥有者 id」，前缀只是展示与分组用的表面。
//!
//! 规则只有一条：比较拥有者 id，不比较前缀。`plugin:com.x`、`app:com.x`、`com.x` 是同一个
//! 拥有者；`builtin` / `agent` / `kernel` 没有独立拥有者，由调用方按内建规则单独处理。

/// 拥有者类别。仅用于发现分组、诊断与展示；**任何依赖判断都不得读取它**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnerKind {
    Plugin,
    Application,
    Mcp,
    Builtin,
    Core,
    Other,
}

impl OwnerKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            OwnerKind::Plugin => "extension",
            OwnerKind::Application => "app",
            OwnerKind::Mcp => "mcp",
            OwnerKind::Builtin => "builtin",
            OwnerKind::Core => "core",
            OwnerKind::Other => "other",
        }
    }
}

const PREFIXES: [&str; 3] = ["plugin:", "app:", "mcp:"];

/// 没有独立拥有者的实现来源：它们随内核发布，身份由内建规则决定。
fn is_builtin_marker(value: &str) -> bool {
    matches!(value, "builtin" | "agent" | "kernel" | "core") || value.starts_with("builtin:")
}

/// 从能力来源取出拥有者 id。返回 `None` 表示「没有独立拥有者」。
pub(crate) fn owner_id_of(source: &str) -> Option<&str> {
    let source = source.trim();
    if source.is_empty() || is_builtin_marker(source) {
        return None;
    }
    if let Some(rest) = source.strip_prefix("mcp:") {
        // mcp 的来源可能带工具段：`mcp:<server>:<tool>`，拥有者是 server。
        return rest.split(':').next().filter(|value| !value.is_empty());
    }
    for prefix in ["plugin:", "app:"] {
        if let Some(rest) = source.strip_prefix(prefix) {
            let rest = rest.split(':').next().unwrap_or("").trim();
            return (!rest.is_empty()).then_some(rest);
        }
    }
    // 没有前缀的裸 id 也当作拥有者（旧数据与外部写入的形态）。
    let value = source.split(':').next().unwrap_or("").trim();
    (!value.is_empty()).then_some(value)
}

/// 把依赖声明的写法归一：`com.x` / `plugin:com.x` / `app:com.x` 都归到 `com.x`。
pub(crate) fn normalize_owner(expected: &str) -> Option<&str> {
    let expected = expected.trim();
    if expected.is_empty() || is_builtin_marker(expected) {
        return None;
    }
    for prefix in PREFIXES {
        if let Some(rest) = expected.strip_prefix(prefix) {
            let rest = rest.split(':').next().unwrap_or("").trim();
            return (!rest.is_empty()).then_some(rest);
        }
    }
    Some(expected)
}

/// 依赖匹配的唯一入口。
pub(crate) fn owner_matches(source: &str, expected: &str) -> bool {
    let Some(expected) = normalize_owner(expected) else {
        return false;
    };
    owner_id_of(source) == Some(expected)
}

pub(crate) fn owner_kind_of(source: &str) -> OwnerKind {
    let source = source.trim();
    if source.starts_with("plugin:") {
        OwnerKind::Plugin
    } else if source.starts_with("app:") {
        OwnerKind::Application
    } else if source.starts_with("mcp:") {
        OwnerKind::Mcp
    } else if is_builtin_marker(source) {
        OwnerKind::Builtin
    } else if source.is_empty() {
        OwnerKind::Other
    } else {
        OwnerKind::Core
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_identity_ignores_the_surface_prefix() {
        for source in [
            "plugin:com.x",
            "app:com.x",
            "com.x",
            "plugin:com.x:manifest",
        ] {
            assert_eq!(owner_id_of(source), Some("com.x"), "{source}");
            assert!(owner_matches(source, "com.x"), "{source}");
            assert!(owner_matches(source, "plugin:com.x"), "{source}");
            assert!(owner_matches(source, "app:com.x"), "{source}");
        }
    }

    #[test]
    fn different_owners_do_not_match() {
        assert!(!owner_matches("app:com.inspiration", "com.other"));
        assert!(!owner_matches("plugin:com.other", "com.inspiration"));
    }

    #[test]
    fn builtin_sources_have_no_independent_owner() {
        for source in ["builtin", "builtin:developer-tools", "agent", "kernel"] {
            assert_eq!(owner_id_of(source), None, "{source}");
            assert!(!owner_matches(source, "com.x"), "{source}");
        }
    }

    #[test]
    fn mcp_owner_is_the_server() {
        assert_eq!(owner_id_of("mcp:filesystem"), Some("filesystem"));
        assert_eq!(owner_id_of("mcp:filesystem:read_file"), Some("filesystem"));
        assert!(owner_matches("mcp:filesystem:read_file", "filesystem"));
    }

    #[test]
    fn kind_is_for_presentation_only() {
        assert_eq!(owner_kind_of("plugin:com.x"), OwnerKind::Plugin);
        assert_eq!(owner_kind_of("app:com.x"), OwnerKind::Application);
        assert_eq!(owner_kind_of("mcp:com.x"), OwnerKind::Mcp);
        assert_eq!(owner_kind_of("builtin"), OwnerKind::Builtin);
        // 类别不同不代表身份不同。
        assert_eq!(owner_id_of("plugin:com.x"), owner_id_of("app:com.x"));
    }

    #[test]
    fn empty_and_unknown_expected_do_not_match() {
        assert!(!owner_matches("plugin:com.x", ""));
        assert!(!owner_matches("plugin:com.x", "   "));
        assert!(!owner_matches("builtin", "builtin"));
    }
}
