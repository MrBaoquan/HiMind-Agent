//! Reversible registry removal. Project files and execution ledgers keep their owners.
use super::*;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemovalInput {
    pub project_id: String,
    pub expected_revision: String,
    /// Empty means retain the children as root projects.
    #[serde(default)]
    pub child_parent_id: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RemovalPreview {
    pub revision: String,
    pub project: RegistryProject,
    pub paths: Vec<RegistryWorkspace>,
    pub children: Vec<RegistryProject>,
    pub child_parent_id: String,
    pub blockers: Vec<String>,
    pub rollback_revision: Option<String>,
    pub applied_revision: Option<String>,
}

fn plan(
    registry: &Registry,
    input: &RemovalInput,
) -> Result<(Registry, RemovalPreview), Box<dyn Error>> {
    if registry.revision() != input.expected_revision {
        return Err("WORKSPACE_REGISTRY_CHANGED: 请刷新后重新预览".into());
    }
    let project = registry
        .project(&input.project_id)
        .ok_or(ERR_PROJECT_NOT_FOUND)?
        .clone();
    if !input.child_parent_id.is_empty() {
        if registry.project(&input.child_parent_id).is_none() {
            return Err(ERR_PROJECT_NOT_FOUND.into());
        }
        if registry
            .scope_ids(&project.id, true)
            .contains(&input.child_parent_id)
        {
            return Err("PARENT_CYCLE: 请选择当前项目及其后代之外的项目".into());
        }
    }
    let paths = registry.workspaces_of(&project.id);
    let children = registry.children(&project.id);
    let mut next = registry.clone();
    delete_project(&mut next, &project.id, true)?;
    for child in &children {
        next.project_mut(&child.id)
            .ok_or(ERR_PROJECT_NOT_FOUND)?
            .parent_id = input.child_parent_id.clone();
    }
    Ok((
        next,
        RemovalPreview {
            revision: registry.revision(),
            project,
            paths,
            children,
            child_parent_id: input.child_parent_id.clone(),
            blockers: Vec::new(),
            rollback_revision: None,
            applied_revision: None,
        },
    ))
}

fn execution_blockers(preview: &RemovalPreview) -> Result<Vec<String>, Box<dyn Error>> {
    let leases = crate::workspace_lease::list(&serde_json::json!({}))?;
    let mut blockers = Vec::new();
    for lease in leases["leases"].as_array().into_iter().flatten() {
        let root = lease["workspace_root"].as_str().unwrap_or_default();
        let project = lease["project_id"].as_str().unwrap_or_default();
        if project == preview.project.id
            || preview.paths.iter().any(|path| {
                normalize_path(root)
                    .is_ok_and(|root| is_under(&root, &path.path) || is_under(&path.path, &root))
            })
        {
            blockers.push(format!("目录正在使用：{root}"));
        }
    }
    let missions = crate::mission::MissionStore::open_default()?;
    for path in &preview.paths {
        if let Some((mission_id, _, _)) = missions.workspace_claim(&path.path)? {
            blockers.push(format!("协作任务占用目录：{mission_id} · {}", path.path));
        }
    }
    Ok(blockers)
}

pub(crate) fn preview(input: &RemovalInput) -> Result<RemovalPreview, Box<dyn Error>> {
    let registry = Registry::load()?;
    let (_, mut preview) = plan(&registry, input)?;
    preview.blockers = execution_blockers(&preview)?;
    Ok(preview)
}

pub(crate) fn apply(input: &RemovalInput) -> Result<RemovalPreview, Box<dyn Error>> {
    let path = registry_path();
    apply_at(&path, input)
}

fn apply_at(path: &Path, input: &RemovalInput) -> Result<RemovalPreview, Box<dyn Error>> {
    let _lock = atomic_file::lock(path)?;
    let current = Registry::load_from(path)?;
    let (mut next, mut preview) = plan(&current, input)?;
    preview.blockers = execution_blockers(&preview)?;
    if !preview.blockers.is_empty() {
        return Err(format!("PROJECT_IN_USE: {}", preview.blockers.join("\n")).into());
    }
    next.updated_at = now_iso();
    atomic_file::atomic_write(
        &hierarchy::snapshot_path(path, &preview.revision)?,
        &serde_json::to_vec_pretty(&current)?,
    )?;
    atomic_file::atomic_write(path, &serde_json::to_vec_pretty(&next)?)?;
    preview.rollback_revision = Some(preview.revision.clone());
    preview.applied_revision = Some(next.revision());
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_rechecks_leases_preserves_files_and_restores_only_unchanged_registry() {
        let temp = std::env::temp_dir().join(format!(
            "himind-removal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&temp).unwrap();
        let workspace = temp.join("workspace");
        fs::create_dir(&workspace).unwrap();
        let sentinel = workspace.join("keep.txt");
        fs::write(&sentinel, "retained").unwrap();
        let root = normalize_path(&workspace.to_string_lossy()).unwrap();
        let mut registry = Registry::default();
        let project = upsert_project(
            &mut registry,
            ProjectInput {
                name: "Removal".into(),
                ..Default::default()
            },
        )
        .unwrap();
        bind_path(
            &mut registry,
            BindInput {
                project_ref: project.id.clone(),
                path: root.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let path = temp.join("registry.json");
        atomic_file::atomic_write(&path, &serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
        let input = RemovalInput {
            project_id: project.id.clone(),
            expected_revision: registry.revision(),
            child_parent_id: String::new(),
        };
        // A lease acquired after the preview must still block the apply.
        let lease = crate::workspace_lease::acquire(
            &serde_json::json!({"workspace_root":root,"owner_client":"removal-test","mode":"read"}),
        )
        .unwrap();
        assert!(apply_at(&path, &input)
            .unwrap_err()
            .to_string()
            .contains("PROJECT_IN_USE"));
        assert_eq!(
            Registry::load_from(&path).unwrap().revision(),
            input.expected_revision
        );
        crate::workspace_lease::release(
            &serde_json::json!({"lease_id":lease["lease"]["lease_id"]}),
        )
        .unwrap();
        let applied = apply_at(&path, &input).unwrap();
        assert!(Registry::load_from(&path)
            .unwrap()
            .project(&project.id)
            .is_none());
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "retained");
        assert!(apply_at(&path, &input)
            .unwrap_err()
            .to_string()
            .contains("WORKSPACE_REGISTRY_CHANGED"));
        let after = applied.applied_revision.unwrap();
        hierarchy::restore_at(&path, &input.expected_revision, &after).unwrap();
        let restored = Registry::load_from(&path).unwrap();
        assert_eq!(restored.projects, registry.projects);
        assert_eq!(restored.workspaces, registry.workspaces);
        assert!(
            hierarchy::restore_at(&path, &input.expected_revision, &after)
                .unwrap_err()
                .to_string()
                .contains("WORKSPACE_REGISTRY_CHANGED")
        );
        assert_eq!(fs::read_to_string(sentinel).unwrap(), "retained");
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn removal_preserves_children_and_other_paths_and_rejects_changed_preview() {
        let mut registry = Registry::default();
        let parent = upsert_project(
            &mut registry,
            ProjectInput {
                name: "Parent".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let child = upsert_project(
            &mut registry,
            ProjectInput {
                name: "Child".into(),
                parent_id: ParentField::Set(parent.id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        for (id, path) in [(&parent.id, "F:/parent"), (&child.id, "F:/child")] {
            bind_path(
                &mut registry,
                BindInput {
                    project_ref: id.clone(),
                    path: path.into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let input = RemovalInput {
            project_id: parent.id.clone(),
            expected_revision: registry.revision(),
            child_parent_id: String::new(),
        };
        let (next, preview) = plan(&registry, &input).unwrap();
        assert_eq!(preview.paths.len(), 1);
        assert_eq!(preview.children.len(), 1);
        assert!(next.project(&parent.id).is_none());
        assert!(next.project(&child.id).unwrap().parent_id.is_empty());
        assert_eq!(
            next.workspaces_of(&child.id),
            registry.workspaces_of(&child.id)
        );
        assert!(next.validate().is_empty());
        assert!(plan(&next, &input)
            .unwrap_err()
            .to_string()
            .contains("WORKSPACE_REGISTRY_CHANGED"));
        assert!(plan(
            &registry,
            &RemovalInput {
                child_parent_id: child.id,
                ..input
            }
        )
        .unwrap_err()
        .to_string()
        .contains("PARENT_CYCLE"));
    }
}
