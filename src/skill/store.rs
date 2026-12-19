use crate::app::extension_lock::TransientPolicy;
use crate::skill::manifest::{
    load_skill_manifest, validate_skill_package_root, write_skill_package,
};
use crate::skill::resolver::compare_versions;
use crate::skill::types::{SkillManifest, SkillPointer, SkillRecord, SkillScope};
use std::collections::HashSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SkillManagementPolicy {
    #[serde(default = "default_skill_management")]
    pub management: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub assignment_id: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default = "default_policy_true")]
    pub allow_uninstall: bool,
}

fn default_skill_management() -> String {
    "user_managed".to_string()
}

fn default_policy_true() -> bool {
    true
}

pub(crate) const SKILL_SYNC_MODE_COPY: &str = "copy";
pub(crate) const SKILL_SYNC_MODE_SYMLINK: &str = "symlink";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SkillSyncSettings {
    #[serde(default = "default_skill_sync_mode")]
    pub mode: String,
}

fn default_skill_sync_mode() -> String {
    SKILL_SYNC_MODE_COPY.to_string()
}

pub(crate) fn normalize_skill_sync_mode(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        SKILL_SYNC_MODE_COPY => Some(SKILL_SYNC_MODE_COPY),
        SKILL_SYNC_MODE_SYMLINK => Some(SKILL_SYNC_MODE_SYMLINK),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct SkillSeed {
    manifest: SkillManifest,
    readme: &'static str,
}

#[derive(Debug, Clone)]
pub(crate) struct SkillStore {
    root: PathBuf,
    extension_state_root: PathBuf,
}

impl SkillStore {
    pub(crate) fn new() -> Self {
        if let Some(root) = super::target::resolve_candidate_root() {
            return Self::with_root(root.join("store"));
        }
        #[cfg(not(test))]
        let agent_home = crate::store::paths::agent_home();
        // Tests run in parallel inside one process. Each test thread gets one
        // stable store root, so multiple SkillStore::new() calls inside the same
        // test observe the same install/cleanup state while different tests do
        // not collide. HIMIND_AGENT_HOME is process-global and deliberately not
        // used here because parallel tests may flip it.
        #[cfg(test)]
        let agent_home = {
            thread_local! {
                static TEST_HOME: PathBuf = {
                    static NONCE: AtomicU64 = AtomicU64::new(0);
                    let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
                    std::env::temp_dir().join(format!(
                        "himind-agent-test-home-{}-{nonce}",
                        std::process::id()
                    ))
                };
            }
            TEST_HOME.with(PathBuf::clone)
        };
        Self {
            root: agent_home.join("skills"),
            extension_state_root: agent_home.join("data"),
        }
    }

    pub(crate) fn with_root(root: PathBuf) -> Self {
        let extension_state_root = root.join(".extension-state");
        Self {
            root,
            extension_state_root,
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn sync_settings(&self) -> Result<SkillSyncSettings, Box<dyn Error>> {
        let path = self.root.join("sync-settings.json");
        if !path.exists() {
            return Ok(SkillSyncSettings {
                mode: default_skill_sync_mode(),
            });
        }
        let content = fs::read_to_string(path)?;
        let mut settings: SkillSyncSettings =
            serde_json::from_str(content.trim_start_matches('\u{feff}'))?;
        settings.mode = normalize_skill_sync_mode(&settings.mode)
            .unwrap_or(SKILL_SYNC_MODE_COPY)
            .to_string();
        Ok(settings)
    }

    pub(crate) fn sync_mode(&self) -> Result<String, Box<dyn Error>> {
        Ok(self.sync_settings()?.mode)
    }

    pub(crate) fn set_sync_mode(&self, mode: &str) -> Result<SkillSyncSettings, Box<dyn Error>> {
        let mode = normalize_skill_sync_mode(mode).ok_or_else(|| {
            format!("unsupported Skill sync mode: {mode}; expected copy or symlink")
        })?;
        fs::create_dir_all(&self.root)?;
        let settings = SkillSyncSettings {
            mode: mode.to_string(),
        };
        fs::write(
            self.root.join("sync-settings.json"),
            serde_json::to_vec_pretty(&settings)?,
        )?;
        Ok(settings)
    }

    pub(crate) fn bootstrap_builtin_skills(&self) -> Result<(), Box<dyn Error>> {
        fs::create_dir_all(self.root.join("builtin"))?;
        fs::create_dir_all(self.root.join("managed"))?;
        fs::create_dir_all(self.root.join("user"))?;
        fs::create_dir_all(self.root.join("rendered"))?;
        self.retire_removed_skills()?;
        for seed in builtin_skill_seeds() {
            self.ensure_seed(&seed)?;
        }
        Ok(())
    }

    fn retire_removed_skills(&self) -> Result<(), Box<dyn Error>> {
        for skill_id in retired_skill_ids() {
            for scope in ["builtin", "managed", "user"] {
                let skill_root = self.root.join(scope).join(skill_id);
                if skill_root.exists() {
                    fs::remove_dir_all(skill_root)?;
                }
            }
            let clients = std::iter::once("codex").chain(
                crate::skill::clients::DIRECTORY_CLIENTS
                    .iter()
                    .map(|definition| definition.id),
            );
            for client in clients {
                let rendered_root = self.root.join("rendered").join(client).join(skill_id);
                if rendered_root.exists() {
                    fs::remove_dir_all(rendered_root)?;
                }
            }
            // 目录只是技能的一半：台账和来源记录留着，自动更新与依赖解析就会继续把
            // 这门已经下线的技能当成「已安装 vX」，用户机器上于是长期留着一条
            // 「界面里查不到、台账里查得到」的分叉记录。
            let _ = crate::app::extension_lock::remove_at(
                &crate::app::extension_lock::path_for_state_root(&self.extension_state_root),
                "skill",
                skill_id,
            );
            crate::app::extension_source::remove_provenance_at(
                &self.extension_state_root,
                "skill",
                skill_id,
            );
        }
        Ok(())
    }

    pub(crate) fn list_records(&self) -> Result<Vec<SkillRecord>, Box<dyn Error>> {
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        // 开发直挂的 Skill 是本机最新权威，与已安装记录同名时直接取代。
        for record in crate::skill::development::records() {
            if seen.insert(record.manifest.id.clone()) {
                items.push(record);
            }
        }
        for record in self.installed_records()? {
            if seen.insert(record.manifest.id.clone()) {
                items.push(record);
            }
        }
        items.sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
        Ok(items)
    }

    /// Read-only Help discovery isolates each corrupt installed source. It must
    /// not bootstrap bundled Skills, retire sources or change client projections.
    pub(crate) fn help_records(
        &self,
    ) -> Result<(Vec<SkillRecord>, Vec<(String, String)>), Box<dyn Error>> {
        let mut records = crate::skill::development::records();
        let mut seen: HashSet<_> = records
            .iter()
            .map(|record| record.manifest.id.clone())
            .collect();
        let mut issues = Vec::new();
        for scope in ["builtin", "managed", "user"] {
            let root = self.root.join(scope);
            if !root.is_dir() {
                continue;
            }
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                match self.read_skill_record(&entry.path()) {
                    Ok(Some(record)) if seen.insert(record.manifest.id.clone()) => {
                        records.push(record)
                    }
                    Ok(_) => {}
                    Err(error) => issues.push((
                        entry.file_name().to_string_lossy().into_owned(),
                        error.to_string(),
                    )),
                }
            }
        }
        records.sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
        issues.sort();
        Ok((records, issues))
    }

    /// 只列本机已安装记录，不含开发直挂覆盖层。
    fn installed_records(&self) -> Result<Vec<SkillRecord>, Box<dyn Error>> {
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        for scope_root in [
            self.root.join("builtin"),
            self.root.join("managed"),
            self.root.join("user"),
        ] {
            if !scope_root.exists() {
                continue;
            }
            for entry in fs::read_dir(scope_root)?.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                if let Some(record) = self.read_skill_record(&path)? {
                    if seen.insert(record.manifest.id.clone()) {
                        items.push(record);
                    }
                }
            }
        }
        items.sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
        Ok(items)
    }

    pub(crate) fn get_record(&self, skill_id: &str) -> Result<Option<SkillRecord>, Box<dyn Error>> {
        if let Some(record) = crate::skill::development::record(skill_id) {
            return Ok(Some(record));
        }
        self.installed_record(skill_id)
    }

    /// 只查本机已安装记录，不并入开发直挂覆盖层。
    pub(crate) fn installed_record(
        &self,
        skill_id: &str,
    ) -> Result<Option<SkillRecord>, Box<dyn Error>> {
        for scope_root in [
            self.root.join("builtin"),
            self.root.join("managed"),
            self.root.join("user"),
        ] {
            let scope_skill_root = scope_root.join(skill_id);
            if !scope_skill_root.exists() {
                continue;
            }
            if let Some(record) = self.read_skill_record(&scope_skill_root)? {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    pub(crate) fn remove_organization_skill(&self, skill_id: &str) -> Result<bool, Box<dyn Error>> {
        if skill_id.is_empty()
            || !skill_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err("Skill ID 无效".into());
        }
        let root = self.skill_root_for_scope(&SkillScope::Organization, skill_id);
        let existed = root.exists();
        if existed {
            fs::remove_dir_all(&root)?;
        }
        let _ = crate::app::extension_lock::remove_at(
            &crate::app::extension_lock::path_for_state_root(&self.extension_state_root),
            "skill",
            skill_id,
        );
        let clients = std::iter::once("codex").chain(
            crate::skill::clients::DIRECTORY_CLIENTS
                .iter()
                .map(|definition| definition.id),
        );
        for client in clients {
            let rendered = self.rendered_skill_root(client, skill_id);
            if rendered.exists() {
                fs::remove_dir_all(rendered)?;
            }
        }
        // 来源记录跟着资产走：留着会让自动更新把已经卸掉的技能当成待更新项。
        crate::app::extension_source::remove_provenance("skill", skill_id);
        crate::app::extension_icons::clear_user_override_after_uninstall("skill", skill_id);
        Ok(existed)
    }

    pub(crate) fn remove_installed_skill(&self, skill_id: &str) -> Result<bool, Box<dyn Error>> {
        // 开发直挂不是「安装」，卸载动作对它只能是停止直挂，否则界面会残留一个删不掉的技能。
        let development = crate::skill::development::is_development_skill(skill_id);
        if development {
            crate::skill::development::unregister_skill(skill_id)?;
            crate::app::extension_icons::clear_user_override_after_uninstall("skill", skill_id);
        }
        let Some(record) = self.installed_record(skill_id)? else {
            return Ok(development);
        };
        if record.manifest.scope == SkillScope::Builtin {
            return Err("系统内置技能不能卸载".into());
        }
        let root = self.skill_root_for_scope(&record.manifest.scope, skill_id);
        if !root.exists() {
            return Ok(false);
        }
        fs::remove_dir_all(root)?;
        let _ = crate::app::extension_lock::remove_at(
            &crate::app::extension_lock::path_for_state_root(&self.extension_state_root),
            "skill",
            skill_id,
        );
        // 来源记录跟着资产走：留着会让自动更新把已经卸掉的技能当成待更新项。
        crate::app::extension_source::remove_provenance("skill", skill_id);
        crate::app::extension_icons::clear_user_override_after_uninstall("skill", skill_id);
        Ok(true)
    }

    pub(crate) fn apply_management_policy(
        &self,
        skill_id: &str,
        policy: &SkillManagementPolicy,
    ) -> Result<(), Box<dyn Error>> {
        let root = self.skill_root_for_scope(&SkillScope::Organization, skill_id);
        if !root.exists() {
            return Ok(());
        }
        fs::write(root.join("policy.json"), serde_json::to_vec_pretty(policy)?)?;
        Ok(())
    }

    pub(crate) fn management_policy(
        &self,
        skill_id: &str,
    ) -> Result<Option<SkillManagementPolicy>, Box<dyn Error>> {
        let path = self
            .skill_root_for_scope(&SkillScope::Organization, skill_id)
            .join("policy.json");
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&fs::read_to_string(path)?)?))
    }

    pub(crate) fn rendered_skill_root(&self, client_id: &str, skill_id: &str) -> PathBuf {
        self.root.join("rendered").join(client_id).join(skill_id)
    }

    pub(crate) fn skill_version_dir(
        &self,
        scope: &SkillScope,
        skill_id: &str,
        version: &str,
    ) -> PathBuf {
        self.scope_root(scope)
            .join(skill_id)
            .join("versions")
            .join(version)
    }

    pub(crate) fn skill_root_for_scope(&self, scope: &SkillScope, skill_id: &str) -> PathBuf {
        self.scope_root(scope).join(skill_id)
    }

    pub(crate) fn install_organization_package(
        &self,
        package_root: &Path,
        expected_id: &str,
        expected_version: &str,
    ) -> Result<SkillRecord, Box<dyn Error>> {
        self.install_scoped_package(
            package_root,
            expected_id,
            expected_version,
            SkillScope::Organization,
            "商城 Skill 必须使用 organization scope",
        )
    }

    pub(crate) fn install_user_package(
        &self,
        package_root: &Path,
        expected_id: &str,
        expected_version: &str,
    ) -> Result<SkillRecord, Box<dyn Error>> {
        self.install_scoped_package(
            package_root,
            expected_id,
            expected_version,
            SkillScope::User,
            "本地 Skill 必须使用 user scope",
        )
    }

    fn install_scoped_package(
        &self,
        package_root: &Path,
        expected_id: &str,
        expected_version: &str,
        scope: SkillScope,
        scope_error: &str,
    ) -> Result<SkillRecord, Box<dyn Error>> {
        self.bootstrap_builtin_skills()?;
        let manifest = validate_skill_package_root(package_root)?;
        reject_retired_skill(&manifest.id)?;
        if manifest.scope != scope {
            return Err(scope_error.into());
        }
        if manifest.id != expected_id || manifest.version != expected_version {
            return Err("Skill Manifest ID 或版本与发布记录不一致".into());
        }
        let skill_root = self.skill_root_for_scope(&manifest.scope, expected_id);
        let versions_root = skill_root.join("versions");
        fs::create_dir_all(&versions_root)?;
        // 安装台账里的版本号会直接变成目录名。清单校验已经挡了 `..`，这里再按
        // 可信根确认一次落点：技能目录被换成指向别处的联接时同样要被拒。
        let skill_guard = crate::path_guard::TrustedRoot::new(&skill_root)?;
        let mut transaction = crate::app::extension_lock::InstallGuard::begin_at(
            &self.extension_state_root.join("extension-transactions"),
            "skill",
            expected_id,
            expected_version,
            &skill_root,
        )?;
        let staging = skill_root.join(format!("staging-{}", now_stamp()));
        copy_package_tree(package_root, &staging)?;
        transaction.stage("staged")?;
        let version_root =
            skill_guard.ensure_within(&versions_root.join(expected_version), "写入技能版本目录")?;
        if version_root.exists() {
            let existing = crate::skill::manifest::parse_checksums(&fs::read_to_string(
                version_root.join("checksums.sha256"),
            )?)?;
            let incoming = crate::skill::manifest::parse_checksums(&fs::read_to_string(
                staging.join("checksums.sha256"),
            )?)?;
            if existing != incoming {
                let _ = fs::remove_dir_all(&staging);
                // 与插件侧同一套说法：安装失败的提示要同时给发布者和安装者一条出路。
                return Err(format!(
                    "本机已有 v{}，内容与这个来源不一致，不能覆盖。请先卸载本机版本，或改用更高版本",
                    expected_version
                )
                .into());
            }
            fs::remove_dir_all(&staging)?;
        } else if let Err(error) = fs::rename(&staging, &version_root) {
            let _ = fs::remove_dir_all(&staging);
            return Err(error.into());
        }
        let current_pointer = SkillPointer {
            version: manifest.version.clone(),
            path: format!("versions/{}", manifest.version),
            updated_at: now_stamp(),
        };
        let current_path = skill_root.join("current.json");
        if current_path.exists() {
            if let Ok(existing) = fs::read(&current_path) {
                fs::write(skill_root.join("previous.json"), existing)?;
            }
        }
        fs::write(&current_path, serde_json::to_vec_pretty(&current_pointer)?)?;
        transaction.stage("installed")?;
        let record: SkillRecord = self
            .read_skill_record(&skill_root)?
            .ok_or_else(|| -> Box<dyn Error> { "Skill 安装后无法从 Store 读取".into() })?;
        crate::app::extension_lock::record_local_skill_at(
            &crate::app::extension_lock::path_for_state_root(&self.extension_state_root),
            &record.manifest,
            "agent_store",
        )?;
        transaction.stage("lock_committed")?;
        transaction.commit()?;
        prune_skill_versions(&skill_root, TransientPolicy::Remove);
        Ok(record)
    }

    fn scope_root(&self, scope: &SkillScope) -> PathBuf {
        match scope {
            SkillScope::Builtin => self.root.join("builtin"),
            SkillScope::Organization => self.root.join("managed"),
            SkillScope::User => self.root.join("user"),
        }
    }

    fn ensure_seed(&self, seed: &SkillSeed) -> Result<(), Box<dyn Error>> {
        let skill_root = self.skill_root_for_scope(&seed.manifest.scope, &seed.manifest.id);
        let current = skill_root.join("current.json");
        if current.exists() {
            let existing = self.read_skill_record(&skill_root)?;
            if let Some(record) = existing {
                if record.manifest.version == seed.manifest.version {
                    return Ok(());
                }
            }
        }
        self.write_versioned_skill(&seed.manifest, seed.readme)
    }

    fn write_versioned_skill(
        &self,
        manifest: &SkillManifest,
        readme: &str,
    ) -> Result<(), Box<dyn Error>> {
        let skill_root = self.skill_root_for_scope(&manifest.scope, &manifest.id);
        let version_dir = skill_root.join("versions").join(&manifest.version);
        fs::create_dir_all(&version_dir)?;
        write_skill_package(&version_dir, manifest, readme)?;

        let current_pointer = SkillPointer {
            version: manifest.version.clone(),
            path: format!("versions/{}", manifest.version),
            updated_at: now_stamp(),
        };
        let current_path = skill_root.join("current.json");
        if current_path.exists() {
            let previous_path = skill_root.join("previous.json");
            if let Ok(existing) = fs::read_to_string(&current_path) {
                let _ = fs::write(&previous_path, existing);
            }
        }
        fs::create_dir_all(&skill_root)?;
        fs::write(&current_path, serde_json::to_vec_pretty(&current_pointer)?)?;
        Ok(())
    }

    fn read_skill_record(&self, skill_root: &Path) -> Result<Option<SkillRecord>, Box<dyn Error>> {
        let current_path = skill_root.join("current.json");
        let previous_path = skill_root.join("previous.json");
        let current_pointer = read_pointer(&current_path)?;
        let previous_pointer = read_pointer(&previous_path)?;
        let version_root = if let Some(pointer) = current_pointer.clone() {
            skill_root.join(pointer.path)
        } else if let Some(latest) = latest_version_dir(skill_root)? {
            latest
        } else {
            return Ok(None);
        };
        if !version_root.exists() {
            return Ok(None);
        }
        let manifest = load_skill_manifest(&version_root)?;
        let icon = crate::app::extension_icons::resolve_effective_icon(
            "skill",
            &manifest.id,
            &version_root,
            Some(&manifest.icon),
        )
        .ok()
        .flatten();
        let previous_version = previous_pointer.map(|pointer| pointer.version);
        Ok(Some(SkillRecord {
            manifest,
            root: skill_root.to_path_buf(),
            version_root,
            icon,
            current: current_pointer.is_some(),
            previous_version,
            development: false,
        }))
    }
}

/// 安装完成后收掉历史版本目录。
///
/// 保留三类：`current.json` / `previous.json` 指向的两版（回退要用），以及仍被
/// 客户端渲染收据引用的版本——软链接模式下客户端目录里是指回版本目录的链接，
/// 删掉就等于把已装的技能删坏。更早的版本只能重新下载，留着只会让本地目录
/// 随每次升级无限膨胀。
fn prune_skill_versions(skill_root: &Path, transient: TransientPolicy) -> usize {
    let versions_root = skill_root.join("versions");
    // 路径拿不准就整体放弃，宁可留着历史版本，也不能误删还在被引用的版本。
    let Ok(canonical_versions) = versions_root.canonicalize() else {
        return 0;
    };
    let mut keep = ["current.json", "previous.json"]
        .iter()
        .filter_map(|name| read_pointer(&skill_root.join(name)).ok().flatten())
        .map(|pointer| pointer.version)
        .collect::<Vec<_>>();
    if keep.is_empty() {
        return 0;
    }
    for source in crate::skill::hygiene::referenced_render_sources() {
        let Some(parent) = source.parent() else {
            continue;
        };
        if parent.canonicalize().ok().as_deref() != Some(canonical_versions.as_path()) {
            continue;
        }
        if let Some(name) = source.file_name() {
            keep.push(name.to_string_lossy().to_string());
        }
    }
    crate::app::extension_lock::prune_version_dirs(&versions_root, &keep, transient)
}

/// 启动巡检：把每个已装技能的 `versions/` 收敛到当前两版，返回删除的目录数。
///
/// 安装完成时的收敛只覆盖刚装过的那一个技能，不再更新技能的历史版本会一直留着。
/// 与安装期不同，巡检传 `TransientPolicy::RemoveStale`：别的线程可能正在安装，
/// 只有确定放旧的暂存残留才会被清掉。
pub(crate) fn sweep_skill_versions() -> usize {
    let store = SkillStore::new();
    let mut removed = 0;
    for scope in ["builtin", "managed", "user"] {
        let Ok(entries) = fs::read_dir(store.root.join(scope)) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let skill_root = entry.path();
            // 没有版本指针的目录不是托管技能（例如用户自己摊开的目录）。
            if !skill_root.join("current.json").is_file() {
                continue;
            }
            removed += prune_skill_versions(&skill_root, TransientPolicy::RemoveStale);
        }
    }
    removed
}

fn copy_package_tree(source: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(target)?;
    for entry in walkdir::WalkDir::new(source) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(source)?;
        let destination = target.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(destination)?;
        } else {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

fn read_pointer(path: &Path) -> Result<Option<SkillPointer>, Box<dyn Error>> {
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(path)?;
    let pointer: SkillPointer = serde_json::from_str(content.trim_start_matches('\u{feff}'))?;
    Ok(Some(pointer))
}

fn latest_version_dir(skill_root: &Path) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let versions_root = skill_root.join("versions");
    if !versions_root.exists() {
        return Ok(None);
    }
    let mut latest: Option<(String, PathBuf)> = None;
    for entry in fs::read_dir(versions_root)?.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(version_name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if latest
            .as_ref()
            .map(|(current, _)| {
                compare_versions(version_name, current) == std::cmp::Ordering::Greater
            })
            .unwrap_or(true)
        {
            latest = Some((version_name.to_string(), path));
        }
    }
    Ok(latest.map(|(_, path)| path))
}

fn now_stamp() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| format!("{}-{}", value.as_millis(), sequence))
        .unwrap_or_else(|_| format!("0-{}", sequence))
}

fn builtin_skill_seeds() -> Vec<SkillSeed> {
    Vec::new()
}

pub(crate) fn reject_retired_skill(id: &str) -> Result<(), Box<dyn Error>> {
    if retired_skill_ids().contains(&id) {
        return Err(format!("Skill {id} 已退役，不可安装或启用").into());
    }
    Ok(())
}

pub(crate) fn retired_skill_ids() -> &'static [&'static str] {
    &[
        "com.himind.skill.environment-doctor",
        "com.himind.skill.image-delivery-preflight",
        "com.himind.skill.engineering-workflow-orchestrator",
        "com.himind.skill.dev-workflow-orchestrator",
        "com.himind.skill.develop-himind-plugins",
        "com.himind.skill.develop-himind-skills",
        "com.himind.skill.develop-himind-workflows",
        "com.himind.skill.develop-himind-conventions",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store_root() -> PathBuf {
        std::env::temp_dir().join(format!(
            "himind-skill-store-test-{}-{}",
            std::process::id(),
            now_stamp()
        ))
    }

    fn write_checksums(root: &Path, entries: &[(&str, char)]) {
        let content = entries
            .iter()
            .map(|(path, digit)| format!("{}  {path}\n", digit.to_string().repeat(64)))
            .collect::<String>();
        fs::write(root.join("checksums.sha256"), content).unwrap();
    }

    fn lock_entry(id: &str) -> crate::app::extension_lock::ExtensionLockEntry {
        crate::app::extension_lock::ExtensionLockEntry {
            asset_kind: "skill".to_string(),
            asset_id: id.to_string(),
            version: "1.0.3".to_string(),
            source_id: "local-test".to_string(),
            source: "local:local-test".to_string(),
            repository: String::new(),
            reference: String::new(),
            catalog_path: String::new(),
            source_commit: String::new(),
            artifact_url: String::new(),
            artifact_id: String::new(),
            sha256: String::new(),
            dependencies: Vec::new(),
            agent_profile: "test".to_string(),
            updated_at: now_stamp(),
        }
    }

    #[test]
    fn retired_authoring_skills_are_removed_without_removing_the_new_entry() {
        let root = test_store_root();
        let store = SkillStore::with_root(root.clone());
        let retired = retired_skill_ids()
            .iter()
            .copied()
            .filter(|id| id.starts_with("com.himind.skill.develop-himind-"))
            .collect::<Vec<_>>();
        assert_eq!(retired.len(), 4);
        let active = crate::extension_authoring::AUTHORING_SKILL_ID;
        for id in retired.iter().copied().chain(std::iter::once(active)) {
            fs::create_dir_all(root.join("managed").join(id)).unwrap();
            fs::create_dir_all(root.join("rendered/codex").join(id)).unwrap();
        }
        store.bootstrap_builtin_skills().unwrap();
        for id in retired {
            assert!(!root.join("managed").join(id).exists());
            assert!(!root.join("rendered/codex").join(id).exists());
            assert!(reject_retired_skill(id).is_err());
        }
        assert!(root.join("managed").join(active).is_dir());
        assert!(reject_retired_skill(active).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retires_removed_builtin_skill_seed() {
        let root = test_store_root();
        let store = SkillStore::with_root(root.clone());
        let retired_builtin = root
            .join("builtin")
            .join("com.himind.skill.environment-doctor");
        let retired_managed = root
            .join("managed")
            .join("com.himind.skill.image-delivery-preflight");
        fs::create_dir_all(&retired_builtin).unwrap();
        fs::create_dir_all(&retired_managed).unwrap();
        fs::write(retired_builtin.join("legacy.txt"), "retired").unwrap();
        fs::write(retired_managed.join("legacy.txt"), "retired").unwrap();
        store.bootstrap_builtin_skills().unwrap();
        let records = store.installed_records().unwrap();
        assert!(records.is_empty());
        assert!(!retired_builtin.exists());
        assert!(!retired_managed.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn retiring_a_skill_clears_its_ledger_entry_and_provenance() {
        let root = test_store_root();
        let store = SkillStore::with_root(root.clone());
        let retired = "com.himind.skill.image-delivery-preflight";
        let kept = "com.himind.skill.keep-me";
        let retired_managed = root.join("managed").join(retired);
        fs::create_dir_all(&retired_managed).unwrap();
        fs::write(retired_managed.join("legacy.txt"), "retired").unwrap();

        // 台账与来源记录是「已安装」的第二、第三份事实。只删目录，用户机器上就会
        // 长期留着一条界面里查不到、自动更新与依赖解析却仍然认得的记录。
        let state_root = store.extension_state_root.clone();
        let mut lock = crate::app::extension_lock::ExtensionLockFile::default();
        lock.entries
            .insert(format!("skill:{retired}"), lock_entry(retired));
        lock.entries
            .insert(format!("skill:{kept}"), lock_entry(kept));
        fs::create_dir_all(&state_root).unwrap();
        fs::write(
            crate::app::extension_lock::path_for_state_root(&state_root),
            serde_json::to_vec_pretty(&lock).unwrap(),
        )
        .unwrap();
        let provenance = state_root.join("extension-provenance");
        fs::create_dir_all(&provenance).unwrap();
        for id in [retired, kept] {
            fs::write(provenance.join(format!("skill-{id}.json")), "{}").unwrap();
        }

        store.bootstrap_builtin_skills().unwrap();

        let remaining: crate::app::extension_lock::ExtensionLockFile = serde_json::from_slice(
            &fs::read(crate::app::extension_lock::path_for_state_root(&state_root)).unwrap(),
        )
        .unwrap();
        assert!(!remaining.entries.contains_key(&format!("skill:{retired}")));
        assert!(remaining.entries.contains_key(&format!("skill:{kept}")));
        assert!(!provenance.join(format!("skill-{retired}.json")).exists());
        assert!(provenance.join(format!("skill-{kept}.json")).exists());
        assert!(!retired_managed.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sync_mode_defaults_to_copy_and_persists_supported_values() {
        let root = test_store_root();
        let store = SkillStore::with_root(root.clone());
        assert_eq!(store.sync_mode().unwrap(), SKILL_SYNC_MODE_COPY);
        assert_eq!(
            store.set_sync_mode(SKILL_SYNC_MODE_SYMLINK).unwrap().mode,
            SKILL_SYNC_MODE_SYMLINK
        );
        assert_eq!(store.sync_mode().unwrap(), SKILL_SYNC_MODE_SYMLINK);
        assert!(store.set_sync_mode("junction").is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn prefers_current_pointer_over_latest_version() {
        let root = test_store_root();
        let store = SkillStore::with_root(root.clone());
        let skill_root = store.skill_root_for_scope(&SkillScope::Builtin, "demo.skill");
        let current_version = "2.0.0";
        let previous_version = "1.0.0";
        let current_manifest = SkillManifest {
            contributes: Default::default(),
            icon: String::new(),
            id: "demo.skill".to_string(),
            name: "Demo".to_string(),
            author: String::new(),
            categories: vec![],
            version: current_version.to_string(),
            scope: SkillScope::Builtin,
            description: String::new(),
            release_notes: "测试版本指针。".to_string(),
            min_agent_version: "0.2.0".to_string(),
            supported_clients: vec!["codex".to_string()],
            capabilities: vec![],
            plugin_dependencies: vec![],
            risk_summary: String::new(),
            contents: vec!["skill.json".to_string(), "SKILL.md".to_string()],
        };
        let previous_manifest = SkillManifest {
            version: previous_version.to_string(),
            ..current_manifest.clone()
        };
        write_skill_package(
            &skill_root.join("versions").join(current_version),
            &current_manifest,
            "# Demo",
        )
        .unwrap();
        write_skill_package(
            &skill_root.join("versions").join(previous_version),
            &previous_manifest,
            "# Demo",
        )
        .unwrap();
        fs::create_dir_all(&skill_root).unwrap();
        fs::write(
            skill_root.join("current.json"),
            serde_json::to_vec_pretty(&SkillPointer {
                version: current_version.to_string(),
                path: format!("versions/{current_version}"),
                updated_at: now_stamp(),
            })
            .unwrap(),
        )
        .unwrap();
        let record = store.read_skill_record(&skill_root).unwrap().unwrap();
        assert_eq!(record.manifest.version, current_version);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_different_content_for_existing_organization_version() {
        let root = test_store_root();
        let store = SkillStore::with_root(root.clone());
        let package = root.join("package");
        let manifest = SkillManifest {
            contributes: Default::default(),
            icon: String::new(),
            id: "com.himind.skill.immutable-test".to_string(),
            name: "Immutable Test".to_string(),
            author: String::new(),
            categories: vec![],
            version: "1.0.0".to_string(),
            scope: SkillScope::Organization,
            description: String::new(),
            release_notes: "测试不可变版本。".to_string(),
            min_agent_version: crate::VERSION.to_string(),
            supported_clients: vec!["codex".to_string()],
            capabilities: vec![],
            plugin_dependencies: vec![],
            risk_summary: "read_only".to_string(),
            contents: vec!["skill.json".to_string(), "SKILL.md".to_string()],
        };
        write_skill_package(&package, &manifest, "# First").unwrap();
        write_checksums(&package, &[("SKILL.md", 'a')]);
        store
            .install_organization_package(&package, &manifest.id, &manifest.version)
            .unwrap();
        write_skill_package(&package, &manifest, "# Changed").unwrap();
        write_checksums(&package, &[("SKILL.md", 'b')]);
        let error = store
            .install_organization_package(&package, &manifest.id, &manifest.version)
            .unwrap_err();
        assert!(error.to_string().contains("内容与这个来源不一致"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn accepts_existing_version_when_manifest_layout_differs_but_content_matches() {
        let root = test_store_root();
        let store = SkillStore::with_root(root.clone());
        let package = root.join("package");
        let manifest = SkillManifest {
            contributes: Default::default(),
            icon: String::new(),
            id: "com.himind.skill.repackaged-test".to_string(),
            name: "Repackaged Test".to_string(),
            author: String::new(),
            categories: vec![],
            version: "1.0.0".to_string(),
            scope: SkillScope::Organization,
            description: String::new(),
            release_notes: "测试等价重打包。".to_string(),
            min_agent_version: crate::VERSION.to_string(),
            supported_clients: vec!["codex".to_string()],
            capabilities: vec![],
            plugin_dependencies: vec![],
            risk_summary: "read_only".to_string(),
            contents: vec!["skill.json".to_string(), "SKILL.md".to_string()],
        };
        write_skill_package(&package, &manifest, "# Same").unwrap();
        write_checksums(&package, &[("SKILL.md", 'a'), ("skill.json", 'b')]);
        store
            .install_organization_package(&package, &manifest.id, &manifest.version)
            .unwrap();
        write_skill_package(&package, &manifest, "# Same").unwrap();
        let rewritten = [("skill.json", 'B'), ("SKILL.md", 'A')]
            .iter()
            .map(|(path, digit)| format!("{}  {path}\n", digit.to_string().repeat(64)))
            .collect::<String>();
        fs::write(package.join("checksums.sha256"), rewritten).unwrap();
        store
            .install_organization_package(&package, &manifest.id, &manifest.version)
            .expect("同一内容的重打包版本必须可重装");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn removes_installed_skill_from_the_agent_store() {
        let root = test_store_root();
        let store = SkillStore::with_root(root.clone());
        let package = root.join("package");
        let manifest = SkillManifest {
            contributes: Default::default(),
            icon: String::new(),
            id: "com.himind.skill.remove-test".to_string(),
            name: "卸载测试".to_string(),
            author: String::new(),
            categories: vec![],
            version: "1.0.0".to_string(),
            scope: SkillScope::User,
            description: String::new(),
            release_notes: String::new(),
            min_agent_version: String::new(),
            supported_clients: vec!["himind-ai".to_string()],
            capabilities: vec![],
            plugin_dependencies: vec![],
            risk_summary: String::new(),
            contents: vec!["skill.json".to_string(), "SKILL.md".to_string()],
        };
        write_skill_package(&package, &manifest, "# Remove test").unwrap();
        store
            .install_user_package(&package, &manifest.id, &manifest.version)
            .unwrap();

        assert!(store.get_record(&manifest.id).unwrap().is_some());
        assert!(store.remove_installed_skill(&manifest.id).unwrap());
        assert!(store.get_record(&manifest.id).unwrap().is_none());
        assert!(!store.remove_installed_skill(&manifest.id).unwrap());

        let _ = fs::remove_dir_all(root);
    }
}
