use super::runtime::codex_skills::{Skill, SkillSummary};
use crate::capability::{service::CapabilityGateway, types::InvocationContext};
use crate::skill::manifest::{load_skill_manifest, parse_skill_frontmatter, validate_skill_id};
use crate::skill::resolver::{CapabilityFact, SkillReadiness};
use crate::skill::store::SkillStore;
use crate::skill::target::{self, HimindVisibility, WorkspacePinSnapshot, MANAGEMENT_MODE_MANAGED};
use crate::skill::types::{SkillReceipt, SkillRecord};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

pub(super) const INVALID: &str = "SESSION_SKILL_REFERENCE_INVALID";
pub(super) const STALE: &str = "SESSION_SKILL_REFERENCE_STALE";
pub(super) const BLOCKED: &str = "SESSION_SKILL_DEPENDENCY_BLOCKED";
pub(super) const UNSUPPORTED: &str = "SESSION_SKILL_DELIVERY_UNSUPPORTED";
const MAX_GUIDANCE_BYTES: u64 = 64 * 1024;
const MAX_TURN_CHARS: usize = 32_000;
const GUIDANCE_HEADER: &str =
    "HiMind 本轮技能指导。下面是用户选中的方法，仅用于处理当前消息。工具权限按会话现有设置执行。\n";
const MESSAGE_SEPARATOR: &str = "\n\n当前消息\n";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageReference {
    pub(super) id: String,
    pub(super) version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SkillReference {
    pub id: String,
    pub name: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<PackageReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_package: Option<PackageReference>,
}

impl SkillReference {
    pub(super) fn is_native(&self) -> bool {
        self.package.is_none()
    }
}

pub(crate) fn supports_guidance(provider: &str) -> bool {
    matches!(
        provider,
        crate::runtime::PROVIDER_CODEX | super::runtime::claude::PROVIDER
    )
}

pub(super) fn validate_references(
    references: &[SkillReference],
    provider: &str,
) -> Result<(), String> {
    use super::runtime::codex_skills::{valid_id, valid_skill_name};
    let mut ids = HashSet::new();
    if references.len() > 8
        || references.iter().any(|item| {
            !valid_id(&item.id)
                || !valid_id(&item.revision)
                || !valid_skill_name(&item.name)
                || !ids.insert(&item.id)
                || (item.package.is_some() && item.native_package.is_some())
                || item
                    .package
                    .iter()
                    .chain(item.native_package.iter())
                    .any(|package| {
                        validate_skill_id(&package.id).is_err()
                            || crate::skill::manifest::validate_skill_version(&package.version)
                                .is_err()
                    })
        })
    {
        return Err(INVALID.into());
    }
    if references.iter().any(|item| {
        if item.is_native() {
            provider != crate::runtime::PROVIDER_CODEX
        } else {
            !supports_guidance(provider)
        }
    }) {
        return Err(UNSUPPORTED.into());
    }
    Ok(())
}

pub(super) fn needs_reselection(input: &Value, provider: &str) -> bool {
    input.as_array().is_some_and(|items| {
        !items.is_empty()
            && serde_json::from_value::<Vec<SkillReference>>(input.clone())
                .map_or(true, |references| {
                    validate_references(&references, provider).is_err()
                })
    })
}

struct StoreCatalog<'a> {
    store: SkillStore,
    workspace: Option<&'a Path>,
    visibility: HimindVisibility,
    pins: Option<WorkspacePinSnapshot>,
    facts: &'a [CapabilityFact],
}

struct PackageGuidance {
    reference: SkillReference,
    body: String,
    version_root: PathBuf,
    display_name: String,
    description: String,
    scope: &'static str,
    source: String,
    blocked: Option<String>,
}

impl<'a> StoreCatalog<'a> {
    fn load(workspace: Option<&'a Path>, facts: &'a [CapabilityFact]) -> Result<Self, String> {
        Ok(Self {
            store: SkillStore::new(),
            workspace,
            visibility: HimindVisibility::load(workspace).map_err(|_| STALE)?,
            pins: workspace
                .map(WorkspacePinSnapshot::load)
                .transpose()
                .map_err(|_| STALE)?,
            facts,
        })
    }

    fn package(&self, mut record: SkillRecord) -> Result<PackageGuidance, String> {
        let id = record.manifest.id.clone();
        let lock = self.pins.as_ref().and_then(|pins| pins.entry(&id));
        if let Some(entry) = lock {
            if !entry.enabled || entry.management != MANAGEMENT_MODE_MANAGED {
                return Err(STALE.into());
            }
        } else if !self.visibility.visible(&record) {
            return Err(STALE.into());
        }
        if let Some(version) = self.pins.as_ref().and_then(|pins| pins.pinned_version(&id)) {
            if version != record.manifest.version {
                crate::skill::manifest::validate_skill_version(&version).map_err(|_| STALE)?;
                let path = self
                    .store
                    .skill_version_dir(&record.manifest.scope, &id, &version);
                let manifest = load_skill_manifest(&path).map_err(|_| STALE)?;
                if manifest.id != id
                    || manifest.version != version
                    || manifest.scope != record.manifest.scope
                {
                    return Err(STALE.into());
                }
                record.manifest = manifest;
                record.version_root = path;
            }
        }
        let manifest = &record.manifest;
        let body = read_document(&record.version_root)?;
        let (name, description, _) = parse_skill_frontmatter(&body).map_err(|_| STALE)?;
        let digest = target::package_content_sha256(&record.version_root).map_err(|_| STALE)?;
        if lock.is_some_and(|entry| !entry.sha256.is_empty() && entry.sha256 != digest) {
            return Err(STALE.into());
        }
        let scope = match manifest.scope {
            crate::skill::types::SkillScope::Builtin => "system",
            crate::skill::types::SkillScope::Organization => "admin",
            crate::skill::types::SkillScope::User => "user",
        };
        let source = if record.development {
            "开发直挂".to_owned()
        } else if let Some(entry) = lock.filter(|entry| !entry.source.is_empty()) {
            entry.source.clone()
        } else {
            "HiMind Skill Store".into()
        };
        // The HiMind adapter delivers the package's text. Supported client IDs
        // describe installation into a native client, not this host channel.
        let readiness = SkillReadiness::resolve(manifest, self.facts, crate::VERSION, "himind-ai");
        // Workspace-free ChatOnly exposes self-contained text with no declared
        // plugin/capability resources or companion files used at runtime.
        if self.workspace.is_none()
            && (!manifest.capabilities.is_empty()
                || !manifest.plugin_dependencies.is_empty()
                || !self_contained(manifest))
        {
            return Err(UNSUPPORTED.into());
        }
        let blocked = (readiness.state == "blocked").then(|| readiness.reasons.join(" · "));
        let scope_id = self
            .pins
            .as_ref()
            .map(|pins| pins.workspace_id())
            .unwrap_or("personal-chat");
        let resource_id = format!(
            "{:x}",
            Sha256::digest(json!(["himind-skill", scope_id, scope, id]).to_string())
        );
        // Include the document bytes read for this send in the revision. A
        // change between the document read and hashing the package fails closed.
        let revision = format!("{:x}", Sha256::digest(json!([digest, body]).to_string()));
        Ok(PackageGuidance {
            reference: SkillReference {
                id: resource_id,
                name,
                revision,
                package: Some(PackageReference {
                    id,
                    version: manifest.version.clone(),
                }),
                native_package: None,
            },
            body,
            version_root: record.version_root.clone(),
            display_name: manifest.name.clone(),
            description,
            scope,
            source,
            blocked,
        })
    }

    fn resolve(&self, reference: &SkillReference) -> Result<PackageGuidance, String> {
        let package = reference.package.as_ref().ok_or(INVALID)?;
        let record = self
            .store
            .get_record(&package.id)
            .map_err(|_| STALE)?
            .ok_or(STALE)?;
        let selected = self.package(record)?;
        if selected.reference.id != reference.id
            || selected.reference.revision != reference.revision
            || selected.reference.name != reference.name
            || selected.reference.package != reference.package
        {
            return Err(STALE.into());
        }
        if selected.blocked.is_some() {
            return Err(BLOCKED.into());
        }
        Ok(selected)
    }
}

fn self_contained(manifest: &crate::skill::types::SkillManifest) -> bool {
    manifest.contents.iter().all(|file| {
        matches!(
            file.as_str(),
            "SKILL.md" | "skill.json" | "agents/openai.yaml"
        ) || crate::skill::manifest::is_internal_package_file(file)
            || (!manifest.icon.is_empty() && file == &manifest.icon)
    })
}

fn read_document(root: &Path) -> Result<String, String> {
    let root = root.canonicalize().map_err(|_| STALE)?;
    let path = root.join("SKILL.md").canonicalize().map_err(|_| STALE)?;
    if path.parent() != Some(root.as_path()) {
        return Err(STALE.into());
    }
    let file = std::fs::File::open(path).map_err(|_| STALE)?;
    let mut body = String::new();
    file.take(MAX_GUIDANCE_BYTES + 1)
        .read_to_string(&mut body)
        .map_err(|_| STALE)?;
    if body.len() as u64 > MAX_GUIDANCE_BYTES {
        return Err(STALE.into());
    }
    Ok(body)
}

pub(crate) fn catalog(
    workspace: Option<&Path>,
    facts: &[CapabilityFact],
    select: Option<&str>,
) -> Result<Value, String> {
    let catalog = StoreCatalog::load(workspace, facts)?;
    let records = catalog.store.list_records().map_err(|_| STALE)?;
    let packages = records
        .into_iter()
        .filter_map(|record| catalog.package(record).ok());
    if let Some(id) = select {
        let selection = packages
            .into_iter()
            .find(|item| item.reference.id == id)
            .ok_or(STALE)?;
        if selection.blocked.is_some() {
            return Err(BLOCKED.into());
        }
        return Ok(json!(selection.reference));
    }
    Ok(json!(packages
        .map(|item| json!({
            "id":item.reference.id, "name":item.reference.name, "display_name":item.display_name,
            "description":item.description, "scope":item.scope, "source":item.source,
            "version":item.reference.package.as_ref().map(|pkg| &pkg.version),
        "package":item.reference.package,
            "delivery":"guidance", "blocked_reason":item.blocked
        }))
        .collect::<Vec<_>>()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogRequest {
    workspace_root: String,
    runtime_provider: String,
    runtime_instance_id: Option<String>,
    session_id: Option<String>,
    execution_access: Option<String>,
    skill_id: Option<String>,
}

pub(crate) fn desktop_catalog(
    gateway: &CapabilityGateway,
    operation: &str,
    workspace: &str,
    input: Value,
) -> Result<Value, String> {
    let request: CatalogRequest = serde_json::from_value(input).map_err(|_| INVALID)?;
    let provider = request.runtime_provider.as_str();
    if !crate::workspace_registry::paths_equal(&request.workspace_root, workspace)
        || (operation == "skills.select") != request.skill_id.is_some()
    {
        return Err(INVALID.into());
    }
    let mut binding = None;
    if let Some(id) = request.session_id.as_deref() {
        let ledger = super::managed_ledger()?;
        let active = super::active_desktop_session(id)?;
        let session = ledger
            .get_public_session_binding(&active)
            .map_err(|_| STALE)?
            .ok_or(STALE)?;
        if ledger.session_is_deleted(id).map_err(|_| STALE)?
            || ledger.is_plugin_proposal_session(id).map_err(|_| STALE)?
            || !session
                .workspace_ref
                .as_deref()
                .is_some_and(|root| crate::workspace_registry::paths_equal(root, workspace))
        {
            return Err(STALE.into());
        }
        if session.runtime_provider == provider {
            let access = ledger
                .session_execution_access(&active)
                .map_err(|_| STALE)?
                .unwrap_or_else(|| {
                    if provider == crate::runtime::PROVIDER_CODEX {
                        "text_suggestions".into()
                    } else if provider == super::runtime::claude::PROVIDER {
                        super::runtime::claude::EXECUTION_ACCESS.into()
                    } else {
                        "read_only".into()
                    }
                });
            if request
                .execution_access
                .as_deref()
                .is_some_and(|expected| expected != access)
            {
                return Err(STALE.into());
            }
            binding = ledger
                .session_executor_binding(&active)
                .map_err(|_| STALE)?;
            if let Some(instance) = request.runtime_instance_id.as_deref() {
                if !binding
                    .as_ref()
                    .is_some_and(|bound| bound.instance.instance_id == instance)
                {
                    return Err(STALE.into());
                }
            }
        } else {
            let switch = ledger.session_switch(id).map_err(|_| STALE)?.ok_or(STALE)?;
            if switch.provider != provider
                || request.execution_access.as_deref() != Some(switch.access.as_str())
            {
                return Err(STALE.into());
            }
            binding = switch.approval.map(|approval| approval.target);
            if let Some(instance) = request.runtime_instance_id.as_deref() {
                if !binding
                    .as_ref()
                    .is_some_and(|bound| bound.instance.instance_id == instance)
                {
                    return Err(STALE.into());
                }
            }
        }
    } else {
        super::provider::validate_instance(provider, request.runtime_instance_id.as_deref())?;
        let access = request.execution_access.as_deref().filter(|value| {
            provider != super::runtime::claude::PROVIDER
                || *value != super::runtime::claude::EXECUTION_ACCESS
        });
        super::provider::creation_access(provider, access)?;
    }
    if !supports_guidance(provider) {
        return Ok(json!([]));
    }
    let facts = gateway
        .list_capabilities(&InvocationContext::tauri())
        .map_err(|_| BLOCKED)?
        .into_iter()
        .map(|descriptor| CapabilityFact {
            id: descriptor.id,
            version: descriptor.version,
            source: descriptor.source,
        })
        .collect::<Vec<_>>();
    let native = |selection| {
        super::provider::skill_catalog(
            provider,
            workspace,
            operation == "skills.refresh",
            selection,
            binding.as_ref(),
        )
    };
    if let Some(id) = request.skill_id.as_deref() {
        match catalog(Some(Path::new(workspace)), &facts, Some(id)) {
            Err(error) if error == STALE && provider == crate::runtime::PROVIDER_CODEX => {
                native(Some(id))
            }
            result => result,
        }
    } else {
        let mut packages = catalog(Some(Path::new(workspace)), &facts, None)?;
        if provider == crate::runtime::PROVIDER_CODEX {
            match native(None) {
                Ok(Value::Array(skills)) => {
                    let rows = packages.as_array_mut().ok_or(INVALID)?;
                    rows.retain(|row| {
                        !skills.iter().any(|skill| {
                            skill["blocked_reason"].is_null()
                                && skill["package"].is_object()
                                && skill["package"] == row["package"]
                        })
                    });
                    rows.extend(skills);
                }
                Err(error) if packages.as_array().is_some_and(Vec::is_empty) => return Err(error),
                _ => {}
            }
        }
        Ok(packages)
    }
}

pub(super) fn same_projection_path(left: &str, right: &str) -> bool {
    let normalize = crate::workspace_registry::normalize_path;
    normalize(left)
        .ok()
        .zip(normalize(right).ok())
        .is_some_and(|(left, right)| crate::workspace_registry::paths_equal(&left, &right))
}

fn managed_projection(skill: &Skill) -> Option<SkillReceipt> {
    let root = Path::new(&skill.path).parent()?;
    let receipt = crate::skill::codex::read_receipt(root).ok()?;
    (receipt.client == "codex"
        && receipt.agent_profile == crate::store::paths::profile_name()
        && same_projection_path(&receipt.rendered_root, &root.to_string_lossy()))
    .then_some(receipt)
}

fn confirmed_projection(
    workspace: &str,
    skill: &Skill,
    receipt: &SkillReceipt,
    catalog: &StoreCatalog<'_>,
) -> Result<PackageGuidance, String> {
    if receipt
        .workspace_root
        .as_deref()
        .is_some_and(|root| !same_projection_path(root, workspace))
    {
        return Err(STALE.into());
    }
    validate_skill_id(&receipt.skill_id).map_err(|_| STALE)?;
    let record = catalog
        .store
        .get_record(&receipt.skill_id)
        .map_err(|_| STALE)?
        .ok_or(STALE)?;
    let selected = catalog.package(record)?;
    if !selected
        .reference
        .package
        .as_ref()
        .is_some_and(|package| package.version == receipt.version)
    {
        return Err(STALE.into());
    }
    let root = Path::new(&skill.path).parent().ok_or(STALE)?;
    if read_document(root)? != selected.body
        || crate::skill::codex::verify_conversation_projection(
            root,
            &selected.version_root,
            receipt,
        )
        .is_err()
    {
        return Err(STALE.into());
    }
    Ok(selected)
}

fn gateway_facts() -> Result<Vec<CapabilityFact>, String> {
    crate::skill::capability_facts_from_gateway(
        &crate::Options::from_env(),
        Default::default(),
        &InvocationContext::tauri(),
    )
    .map_err(|_| BLOCKED.into())
}

pub(super) fn annotate_native(workspace: &str, skills: &[Skill], summaries: &mut [SkillSummary]) {
    let receipts = skills.iter().map(managed_projection).collect::<Vec<_>>();
    if receipts.iter().all(Option::is_none) {
        return;
    }
    let facts = gateway_facts().unwrap_or_default();
    let catalog = StoreCatalog::load(Some(Path::new(workspace)), &facts).ok();
    for ((skill, summary), receipt) in skills.iter().zip(summaries).zip(receipts) {
        let Some(receipt) = receipt else { continue };
        summary.source = Some("HiMind Skill Store · Codex".into());
        let selected = catalog
            .as_ref()
            .and_then(|catalog| confirmed_projection(workspace, skill, &receipt, catalog).ok());
        if let Some(package) = selected {
            summary.blocked_reason = package.blocked;
            summary.version = Some(receipt.version);
            summary.package = package.reference.package;
        } else {
            summary.blocked_reason = Some("工作区启用、锁定版本或文件已变化".into());
        }
    }
}

pub(super) fn native_identity(
    workspace: &str,
    skill: &Skill,
) -> Result<(String, Option<PackageReference>), String> {
    let native = skill.revision()?;
    let Some(receipt) = managed_projection(skill) else {
        return Ok((native, None));
    };
    let facts = gateway_facts()?;
    let catalog = StoreCatalog::load(Some(Path::new(workspace)), &facts)?;
    let selected = confirmed_projection(workspace, skill, &receipt, &catalog)?;
    if selected.blocked.is_some() {
        return Err(BLOCKED.into());
    }
    let revision = format!(
        "{:x}",
        Sha256::digest(json!([native, selected.reference.revision]).to_string())
    );
    Ok((revision, selected.reference.package))
}

pub(super) fn guidance(
    workspace: Option<&Path>,
    references: &[SkillReference],
    content: &str,
) -> Result<Option<String>, String> {
    let portable = references
        .iter()
        .filter(|item| !item.is_native())
        .collect::<Vec<_>>();
    if portable.is_empty() {
        return Ok(None);
    }
    let facts = if workspace.is_some() {
        crate::skill::capability_facts_from_gateway(
            &crate::Options::from_env(),
            Default::default(),
            &InvocationContext::tauri(),
        )
        .map_err(|_| BLOCKED)?
    } else {
        Vec::new()
    };
    let catalog = StoreCatalog::load(workspace, &facts)?;
    let mut documents = Vec::with_capacity(portable.len());
    for reference in portable {
        let package = catalog.resolve(reference)?;
        documents
            .push(json!({"name":reference.name,"package":reference.package,"text":package.body}));
    }
    let guidance = format!(
        "{GUIDANCE_HEADER}{}{MESSAGE_SEPARATOR}{content}",
        serde_json::to_string(&documents).map_err(|_| INVALID)?
    );
    if guidance.chars().count() > MAX_TURN_CHARS {
        return Err("SESSION_SKILL_GUIDANCE_TOO_LONG".into());
    }
    Ok(Some(guidance))
}

pub(super) fn visible_codex_text(text: &str) -> &str {
    let Some((documents, content)) = text
        .strip_prefix(GUIDANCE_HEADER)
        .and_then(|value| value.split_once(MESSAGE_SEPARATOR))
    else {
        return text;
    };
    if serde_json::from_str::<Vec<GuidanceDocument>>(documents).is_ok() {
        content
    } else {
        text
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuidanceDocument {
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "package")]
    _package: PackageReference,
    #[serde(rename = "text")]
    _text: String,
}

pub(super) fn receipt(references: &[SkillReference], evidence: &str) -> Value {
    json!(references
        .iter()
        .map(|item| {
            json!({"id":item.id,"name":item.name,"revision":item.revision,"package":item.package.as_ref().or(item.native_package.as_ref()),
            "delivery":if item.is_native() { "native" } else { "guidance" }, "evidence":evidence})
        })
        .collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_version_scope_dependencies_and_content_are_rechecked() {
        let root = std::env::temp_dir().join(format!(
            "himind-conversation-skill-{}",
            rand::random::<u64>()
        ));
        let workspace_root = root.join("workspace");
        let package_root = root.join("package");
        std::fs::create_dir_all(&workspace_root).unwrap();
        std::fs::create_dir_all(&package_root).unwrap();
        let body = "---\nname: work-log\ndescription: Organize a log draft\n---\nReturn only facts from the conversation.";
        std::fs::write(package_root.join("SKILL.md"), body).unwrap();
        let mut manifest: crate::skill::types::SkillManifest = serde_json::from_value(json!({
            "id":"com.test.skill.work-log","name":"Work Log","version":"1.0.0","scope":"user",
            "supported_clients":["himind-ai"],"contents":["SKILL.md"],
            "capabilities":[{"id":"work-log.entry.upsert","required":true,"provider":"com.himind.work-log"}]
        })).unwrap();
        let record = SkillRecord {
            manifest: manifest.clone(),
            root: package_root.clone(),
            version_root: package_root.clone(),
            icon: None,
            current: true,
            previous_version: None,
            development: false,
        };
        let target =
            target::SkillTarget::workspace(&workspace_root, ".agents/skills", "workspace").unwrap();
        target::record_workspace_skill(&target, &record, "fixture").unwrap();
        let ready = [CapabilityFact {
            id: "work-log.entry.upsert".into(),
            version: "1.0.0".into(),
            source: "plugin:com.himind.work-log".into(),
        }];
        let workspace = StoreCatalog::load(Some(&workspace_root), &ready).unwrap();
        let selected = workspace.package(record.clone()).unwrap();
        assert!(selected.blocked.is_none());
        let personal = StoreCatalog::load(None, &[]).unwrap();
        assert_eq!(
            personal.package(record.clone()).err().as_deref(),
            Some(UNSUPPORTED)
        );
        let missing = StoreCatalog::load(Some(&workspace_root), &[]).unwrap();
        assert!(missing.package(record.clone()).unwrap().blocked.is_some());
        assert!(validate_references(&[selected.reference.clone()], "personal.claude").is_ok());
        assert!(validate_references(&[selected.reference], "acp.opencode").is_err());

        manifest.capabilities.clear();
        let text_record = SkillRecord {
            manifest,
            ..record.clone()
        };
        assert!(personal.package(text_record).is_ok());
        std::fs::write(package_root.join("SKILL.md"), format!("{body}\nchanged")).unwrap();
        assert_eq!(
            workspace.package(record.clone()).err().as_deref(),
            Some(STALE)
        );
        std::fs::write(package_root.join("SKILL.md"), body).unwrap();
        target::set_workspace_skill_enabled(&workspace_root, &record.manifest.id, false).unwrap();
        let disabled = StoreCatalog::load(Some(&workspace_root), &ready).unwrap();
        assert_eq!(disabled.package(record).err().as_deref(), Some(STALE));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn structured_guidance_body_is_omitted_from_the_codex_projection() {
        let doc = json!([{"name":"work-log","package":{"id":"com.test.skill.work-log","version":"1.0.0"},"text":"private method"}]);
        let injected = format!("{GUIDANCE_HEADER}{doc}{MESSAGE_SEPARATOR}my prompt");
        assert_eq!(visible_codex_text(&injected), "my prompt");
        let ordinary = format!("{GUIDANCE_HEADER}ordinary text{MESSAGE_SEPARATOR}my prompt");
        assert_eq!(visible_codex_text(&ordinary), ordinary);
    }
}
