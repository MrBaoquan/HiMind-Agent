//! 托管投影的「目标身份」判定。
//!
//! 收据记录的是「这份投影属于哪个安装目标」，不是一个物理路径。路径会变（技能目录搬家），
//! 目标不会。因此覆盖前要回答三个问题：
//!
//! 1. 还是同一个目标吗？→ 幂等，继续。
//! 2. 只是位置变了（搬家），且托管内容一个字节都没被改过吗？→ 接管：改写收据的目标身份，
//!    记录 `adopted_from`，内容不重渲染。
//! 3. 其余情况 → 拒绝，并说明是「内容被改过」还是「存在副本」。
//!
//! 判定里特意区分**搬家**与**复制**：旧根仍存在时说明还有另一份投影在用同一个技能，
//! 这时接管会让两份投影互相覆盖，必须让用户先删掉一个。

use crate::skill::types::{SkillReceipt, SkillReceiptAdoption};
use std::path::{Path, PathBuf};

/// 当前这次写入的目标身份。
pub(crate) struct TargetIdentity<'a> {
    pub target_kind: &'a str,
    pub workspace_root: Option<&'a Path>,
    pub workspace_id: &'a str,
    pub project_id: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExistingProjection {
    /// 同一个目标：交给幂等判断。
    Same,
    /// 搬家后的旧收据：可以接管。
    Adopt,
    /// 不能接管，附带给人看的原因。
    Reject(String),
}

pub(crate) fn classify(
    receipt: &SkillReceipt,
    identity: &TargetIdentity<'_>,
    content_unchanged: bool,
    client_label: &str,
) -> ExistingProjection {
    if receipt.target_kind != identity.target_kind {
        return ExistingProjection::Reject(format!(
            "{client_label} Skill 托管收据属于其他安装目标，拒绝覆盖"
        ));
    }
    if receipt.workspace_id.as_deref() == Some(identity.workspace_id) {
        return ExistingProjection::Same;
    }
    if !content_unchanged {
        return ExistingProjection::Reject(format!(
            "{client_label} Skill 目录已被修改，不能接管到新的工作区位置"
        ));
    }
    let Some(old_root) = receipt
        .workspace_root
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    else {
        return ExistingProjection::Reject(format!(
            "{client_label} Skill 托管收据缺少工作区记录，无法判断是否可以接管"
        ));
    };
    if let Some(new_root) = identity.workspace_root {
        let same_place = same_path(&old_root, new_root);
        if !same_place && old_root.exists() {
            return ExistingProjection::Reject(format!(
                "{client_label} Skill 存在副本投影（{}），请先删除其中一个再构建",
                crate::skill::target::display_path(&old_root)
            ));
        }
    }
    ExistingProjection::Adopt
}

/// 接管：只改写目标身份与渲染落点，内容、版本、校验和一律保持原样。
pub(crate) fn adopt(
    receipt: &SkillReceipt,
    identity: &TargetIdentity<'_>,
    rendered_root: &Path,
    now: &str,
) -> SkillReceipt {
    let mut adopted = receipt.clone();
    adopted.schema_version = 2;
    adopted.target_kind = identity.target_kind.to_string();
    adopted.workspace_root = identity
        .workspace_root
        .map(|path| path.to_string_lossy().to_string());
    adopted.workspace_id = Some(identity.workspace_id.to_string());
    adopted.project_id = identity.project_id.map(str::to_string);
    adopted.rendered_root = rendered_root.to_string_lossy().to_string();
    adopted.adopted_from = Some(SkillReceiptAdoption {
        workspace_root: receipt.workspace_root.clone(),
        workspace_id: receipt.workspace_id.clone(),
        at: now.to_string(),
    });
    adopted
}

fn same_path(left: &Path, right: &Path) -> bool {
    let normalize = |path: &Path| {
        path.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase()
    };
    normalize(left) == normalize(right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn receipt(workspace_root: &str, workspace_id: &str) -> SkillReceipt {
        SkillReceipt {
            schema_version: 1,
            skill_id: "com.example.skill".to_string(),
            version: "0.1.0".to_string(),
            client: "claude".to_string(),
            agent_profile: "production".to_string(),
            source_root: "C:/store/versions/a".to_string(),
            rendered_root: format!("{workspace_root}/.claude/skills/com.example.skill"),
            rendered_at: "1".to_string(),
            render_mode: "copy".to_string(),
            target_kind: "workspace".to_string(),
            workspace_root: Some(workspace_root.to_string()),
            workspace_id: Some(workspace_id.to_string()),
            project_id: None,
            adopted_from: None,
            files: vec!["SKILL.md".to_string()],
            checksums: BTreeMap::new(),
        }
    }

    fn identity<'a>(root: &'a Path, id: &'a str) -> TargetIdentity<'a> {
        TargetIdentity {
            target_kind: "workspace",
            workspace_root: Some(root),
            workspace_id: id,
            project_id: None,
        }
    }

    fn missing_dir() -> PathBuf {
        std::env::temp_dir().join(format!("himind-adopt-missing-{}", std::process::id()))
    }

    #[test]
    fn same_target_is_idempotent() {
        let root = missing_dir();
        let existing = receipt("C:/workspace/old", "sha256:old");
        let decision = classify(&existing, &identity(&root, "sha256:old"), true, "Claude");
        assert_eq!(decision, ExistingProjection::Same);
    }

    #[test]
    fn moved_projection_is_adopted_when_content_is_intact() {
        let root = missing_dir();
        let existing = receipt("C:/workspace/old-that-is-gone", "sha256:old");
        let decision = classify(&existing, &identity(&root, "sha256:new"), true, "Claude");
        assert_eq!(decision, ExistingProjection::Adopt);
    }

    #[test]
    fn modified_projection_is_never_adopted() {
        let root = missing_dir();
        let existing = receipt("C:/workspace/old-that-is-gone", "sha256:old");
        let decision = classify(&existing, &identity(&root, "sha256:new"), false, "Claude");
        assert!(
            matches!(decision, ExistingProjection::Reject(reason) if reason.contains("已被修改"))
        );
    }

    #[test]
    fn copy_is_refused_while_the_old_root_still_exists() {
        let old_root = std::env::temp_dir();
        let new_root =
            std::env::temp_dir().join(format!("himind-adopt-new-{}", std::process::id()));
        let existing = receipt(&old_root.to_string_lossy(), "sha256:old");
        let decision = classify(
            &existing,
            &identity(&new_root, "sha256:new"),
            true,
            "Claude",
        );
        assert!(matches!(decision, ExistingProjection::Reject(reason) if reason.contains("副本")));
    }

    #[test]
    fn missing_workspace_record_is_refused() {
        let root = missing_dir();
        let mut existing = receipt("C:/workspace/old-that-is-gone", "sha256:old");
        existing.workspace_root = None;
        let decision = classify(&existing, &identity(&root, "sha256:new"), true, "Claude");
        assert!(
            matches!(decision, ExistingProjection::Reject(reason) if reason.contains("缺少工作区记录"))
        );
    }

    #[test]
    fn adoption_rewrites_identity_and_keeps_content() {
        let new_root = PathBuf::from("C:/workspace/new");
        let existing = receipt("C:/workspace/old", "sha256:old");
        let adopted = adopt(
            &existing,
            &identity(&new_root, "sha256:new"),
            Path::new("C:/workspace/new/.claude/skills/com.example.skill"),
            "42",
        );
        assert_eq!(adopted.schema_version, 2);
        assert_eq!(adopted.workspace_id.as_deref(), Some("sha256:new"));
        assert_eq!(adopted.workspace_root.as_deref(), Some("C:/workspace/new"));
        assert_eq!(adopted.checksums, existing.checksums);
        assert_eq!(adopted.files, existing.files);
        let trace = adopted.adopted_from.expect("adoption record");
        assert_eq!(trace.workspace_id.as_deref(), Some("sha256:old"));
        assert_eq!(trace.at, "42");
    }
}
