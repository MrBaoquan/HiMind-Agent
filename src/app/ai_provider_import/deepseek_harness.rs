//! Sources for the managed official ACP connection. Native desktop configuration
//! and native sign-in records remain owned by the separately installed product.
use super::*;
use crate::runtime::acp::deepseek_harness::{runtime_home, Installation, CREDENTIAL_REF, TARGET};

const SOURCE_SCHEMA: u32 = 1;

/// The source is shared across profiles, while its compensation journal is
/// beside the actual binding store. Persist that location before touching the
/// source so launch does not have to guess an Options/state path after restart.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceOwner {
    version: u32,
    bindings_path: PathBuf,
}

fn owner_path(source: &Path) -> PathBuf {
    source.with_extension("transaction-owner.json")
}

/// Must run under the registry lease, before taking any source/binding lock.
fn recover_source_owner(source: &Path) -> Result<Option<SourceOwner>, Box<dyn Error>> {
    let Some(bytes) = read_optional(&owner_path(source))? else {
        // Legacy sources have no journal created by the new write paths.
        return Ok(None);
    };
    let owner: SourceOwner = serde_json::from_slice(&bytes)
        .map_err(|_| "harness_source_owner_invalid: 模型来源归属记录无效，已停止读取和变更")?;
    if owner.version != 1 || !owner.bindings_path.is_absolute() {
        return Err("harness_source_owner_invalid: 模型来源归属记录无效，已停止读取和变更".into());
    }
    client_transaction::recover(&owner.bindings_path)?;
    Ok(Some(owner))
}

fn check_source_owner(
    source: &Path,
    bindings: &Path,
    owner: Option<&SourceOwner>,
) -> Result<PathBuf, Box<dyn Error>> {
    let bindings = std::path::absolute(bindings)?;
    if owner.is_some_and(|owner| owner.bindings_path != bindings)
        && read_optional(source)?.is_some()
    {
        return Err(
            "harness_source_owner_conflict: 模型来源属于另一份注册记录，请从原配置中处理后重试"
                .into(),
        );
    }
    Ok(bindings)
}

fn ensure_source_owner(source: &Path, bindings: &Path) -> Result<(), Box<dyn Error>> {
    let owner = recover_source_owner(source)?;
    let bindings = check_source_owner(source, bindings, owner.as_ref())?;
    if owner.is_some_and(|owner| owner.bindings_path == bindings) {
        return Ok(());
    }
    if let Some(parent) = source.parent() {
        fs::create_dir_all(parent)?;
    }
    // This pointer is intentionally outside the compensation set: rollback and
    // cancellation must leave enough information for the next direct reader.
    crate::store::atomic_file::write_without_backup(
        &owner_path(source),
        &serde_json::to_vec(&SourceOwner {
            version: 1,
            bindings_path: bindings,
        })?,
    )?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisteredSource {
    version: u32,
    route: Value,
    default_model: String,
    models: Vec<String>,
    token_protected: String,
}

pub(crate) struct LaunchSource {
    pub route: Value,
    pub default_model: String,
    pub token: String,
}

pub(crate) fn config_path() -> PathBuf {
    runtime_home().join("source.json")
}

fn read_source() -> Result<Option<RegisteredSource>, Box<dyn Error>> {
    read_source_at(&config_path())
}

pub(crate) fn require_registered_source() -> Result<(), &'static str> {
    match read_source() {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err("DEEPSEEK_CHAT_ONLY_MODEL_SOURCE_REQUIRED"),
        Err(_) => Err("DEEPSEEK_HARNESS_SOURCE_UNAVAILABLE"),
    }
}

fn read_source_at(path: &Path) -> Result<Option<RegisteredSource>, Box<dyn Error>> {
    let _registry = crate::store::ai_registry::lock()?;
    recover_source_owner(path)?;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let source: RegisteredSource = serde_json::from_slice(&bytes)?;
    if source.version != SOURCE_SCHEMA
        || source.route["apiKeyEnv"] != CREDENTIAL_REF
        || !source.route.is_object()
        || !source.models.contains(&source.default_model)
        || !crate::store::credentials::protected_secret_is_current(&source.token_protected)
    {
        return Err("DeepSeek Harness 的受管来源格式无效，请重新注册".into());
    }
    Ok(Some(source))
}

pub(crate) fn launch_source() -> Result<Option<LaunchSource>, Box<dyn Error>> {
    read_source()?
        .map(|source| {
            Ok(LaunchSource {
                route: source.route,
                default_model: source.default_model,
                token: crate::store::credentials::unprotect_secret_for_current_user(
                    &source.token_protected,
                )?,
            })
        })
        .transpose()
}

fn build_source(credential: &AIClientCredential) -> Result<RegisteredSource, Box<dyn Error>> {
    let api = match credential.access.protocol.trim() {
        "openai-chat" => "openai-completions",
        "openai-responses" => "openai-responses",
        "anthropic" => "anthropic-messages",
        _ => return Err("DeepSeek Harness 暂不支持该 AI 服务协议".into()),
    };
    let models = available_models(credential)?;
    let default_model = preferred_model(credential)?;
    let model_catalog = models
        .iter()
        .map(|id| {
            let info = model_metadata_or_known(credential, id);
            let mut model = json!({"id":id});
            if let Some(window) = info.context_window {
                model["contextWindow"] = json!(window);
            }
            if let Some(limit) = info.max_output_tokens {
                model["maxTokens"] = json!(limit);
            }
            model
        })
        .collect::<Vec<_>>();
    let base_url = if credential.access.protocol.trim() == "anthropic" {
        anthropic_base_url(&credential.access.base_url)?
    } else {
        normalized_base_url(&credential.access.base_url)?
    };
    Ok(RegisteredSource {
        version: SOURCE_SCHEMA,
        route: json!({
            "displayName":"HiMind AI 服务", "api":api, "apiKeyEnv":CREDENTIAL_REF,
            "baseURL":base_url, "models":model_catalog
        }),
        default_model,
        models,
        token_protected: crate::store::credentials::protect_secret_for_current_user(
            &credential.api_key,
        )?,
    })
}

/// The Harness source is Agent-owned. Replacing it must never cancel the old
/// registration before credentials, installation and protocol validation pass.
pub(crate) fn import_registered(
    options: &Options,
    user: &str,
    request: &AIProviderImportRequest,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    import_from_preview(options, user, request, None)
}

pub(crate) fn import_from_preview(
    options: &Options,
    user: &str,
    request: &AIProviderImportRequest,
    expected_revision: Option<&str>,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    import_registered_with_revision(options, user, request, expected_revision, |path, bytes| {
        crate::store::atomic_file::atomic_write(path, bytes)?;
        Ok(())
    })
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, Box<dyn Error>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn registration_revision(
    action: &str,
    service: &str,
    source: Option<&[u8]>,
    bindings: Option<&[u8]>,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"deepseek-harness-registration-v1");
    for field in [
        Some(action.as_bytes()),
        Some(service.as_bytes()),
        source,
        bindings,
    ] {
        hash.update([u8::from(field.is_some())]);
        if let Some(bytes) = field {
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        }
    }
    format!("{:x}", hash.finalize())
}

fn checked_revision(
    expected: Option<&str>,
    action: &str,
    service: &str,
    source: Option<&[u8]>,
    bindings: Option<&[u8]>,
) -> Result<(), Box<dyn Error>> {
    if expected.is_some_and(|expected| {
        expected != registration_revision(action, service, source, bindings)
    }) {
        return Err("配置已在预览后变化，请重新预览并确认。".into());
    }
    Ok(())
}

pub(super) fn plan_registration(
    options: &Options,
    action: &str,
    service: &str,
) -> Result<AIProviderImportPlan, Box<dyn Error>> {
    let _registry = crate::store::ai_registry::lock()?;
    let service = match (action, service.trim()) {
        ("import", "") => "managed",
        ("import", service) => service,
        ("remove", _) => "",
        _ => return Err("不支持的 Harness 登记操作".into()),
    };
    let source_path = config_path();
    let bindings_path = import_bindings_path(options);
    let owner = recover_source_owner(&source_path)?;
    check_source_owner(&source_path, &bindings_path, owner.as_ref())?;
    client_transaction::recover(&bindings_path)?;
    let _source_lock = crate::store::atomic_file::lock(&source_path)?;
    let binding_store = bindings_store::lock(&bindings_path)?;
    let snapshot = binding_store.read()?;
    let source = read_optional(&source_path)?;
    let bindings = read_optional(&bindings_path)?;
    let current_service = snapshot
        .bindings
        .clients
        .get(TARGET)
        .map(|binding| binding.service.clone());
    let mut will_write = Vec::new();
    let mut will_backup = Vec::new();
    for (path, present, touched) in [
        (source_path, source.is_some(), source.is_some()),
        (
            bindings_path.clone(),
            bindings.is_some(),
            current_service.is_some(),
        ),
    ] {
        if action == "import" || touched {
            let path = path.to_string_lossy().into_owned();
            if present {
                will_backup.push(path.clone());
            }
            will_write.push(path);
        }
    }
    Ok(AIProviderImportPlan {
        target: TARGET.into(),
        action: action.into(),
        service: service.into(),
        client_detected: Installation::discover().is_ok(),
        already_imported: source.is_some(),
        will_write,
        will_backup,
        detail: registration_detail(action).into(),
        revision: registration_revision(action, service, source.as_deref(), bindings.as_deref()),
        current_service: current_service.unwrap_or_default(),
    })
}

fn registration_detail(action: &str) -> &'static str {
    if action == "remove" {
        "移除 HiMind 对话的 Agent 模型来源。已保存对话与独立客户端设置会保留。"
    } else {
        "此来源用于 HiMind 中的 Harness 对话，下一轮对话生效。"
    }
}

/// Called with the same file lease held as the write. A newer external edit is
/// deliberately left intact instead of restoring an older encrypted snapshot.
fn restore_if_unchanged(
    path: &Path,
    written: &[u8],
    previous: Option<&[u8]>,
) -> Result<(), Box<dyn Error>> {
    restore_snapshot_if_unchanged(path, Some(written), previous)
}

fn restore_snapshot_if_unchanged(
    path: &Path,
    written: Option<&[u8]>,
    previous: Option<&[u8]>,
) -> Result<(), Box<dyn Error>> {
    let current = read_optional(path)?;
    if current.as_deref() == previous {
        return Ok(());
    }
    if current.as_deref() != written {
        return Err("配置已被其他操作修改，未覆盖新内容；请重新核对模型来源".into());
    }
    match previous {
        Some(bytes) => crate::store::atomic_file::write_without_backup(path, bytes)?,
        None => fs::remove_file(path)?,
    }
    Ok(())
}

#[cfg(test)]
fn import_registered_with(
    options: &Options,
    user: &str,
    request: &AIProviderImportRequest,
    persist_bindings: impl FnOnce(&Path, &[u8]) -> Result<(), Box<dyn Error>>,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    import_registered_with_revision(options, user, request, None, persist_bindings)
}

fn import_registered_with_revision(
    options: &Options,
    user: &str,
    request: &AIProviderImportRequest,
    expected_revision: Option<&str>,
    persist_bindings: impl FnOnce(&Path, &[u8]) -> Result<(), Box<dyn Error>>,
) -> Result<AIProviderImportResult, Box<dyn Error>> {
    client_transaction::run(&import_bindings_path(options), || {
        let _registry = crate::store::ai_registry::lock()?;
        if Installation::discover().is_err() {
            return Err("请先安装官方 DeepSeek Harness".into());
        }
        let service = request.service_source();
        let path = config_path();
        let bindings_path = import_bindings_path(options);
        let owner = recover_source_owner(&path)?;
        check_source_owner(&path, &bindings_path, owner.as_ref())?;
        bindings_store::read(&bindings_path)?;
        if expected_revision.is_some() {
            checked_revision(
                expected_revision,
                "import",
                service,
                read_optional(&path)?.as_deref(),
                read_optional(&bindings_path)?.as_deref(),
            )?;
        }
        let credential = resolve_credential(options, user, "deepseek-harness-import", service)?;
        let source = build_source(&credential)?;
        let bytes = serde_json::to_vec_pretty(&source)?;
        let service_revision = resolve_service_revision(options, user, service);
        ensure_source_owner(&path, &bindings_path)?;
        let _source_lock = crate::store::atomic_file::lock(&path)?;
        let binding_store = bindings_store::lock(&bindings_path)?;
        let snapshot = binding_store.read()?;
        let previous_source = read_optional(&path)?;
        let previous_bindings = read_optional(&bindings_path)?;
        checked_revision(
            expected_revision,
            "import",
            service,
            previous_source.as_deref(),
            previous_bindings.as_deref(),
        )?;
        // Unreadable bookkeeping cannot silently become an empty set of clients.
        let mut bindings = snapshot.bindings;
        if previous_source.is_some()
            && bindings
                .clients
                .get(TARGET)
                .map(|binding| binding.service.as_str())
                != Some(service)
            && !request.replace
        {
            return Err("DeepSeek Harness 已注册其他模型服务，请确认切换来源后重试".into());
        }
        if read_optional(&path)? != previous_source {
            return Err("模型来源已被其他操作修改，请重新核对".into());
        }
        let backup = backup_and_write(&path, &bytes)?;
        let mut written_bindings = None;
        let outcome: Result<(), Box<dyn Error>> = (|| {
            if read_optional(&path)?.as_deref() != Some(bytes.as_slice()) {
                return Err("模型来源已被其他操作修改，请重新核对".into());
            }
            let mut binding = AIProviderImportBinding {
                service: service.into(),
                updated_at: now_rfc3339(),
                verification_status: FILE_VERIFIED.into(),
                service_revision,
                ..Default::default()
            };
            record_applied_fields(options, TARGET, &mut binding);
            let desired = desired_state_for_binding(options, TARGET, &binding);
            mark_binding_applied(&mut binding, &desired);
            let desired = desired_state_for_binding(options, TARGET, &binding);
            apply_desired_state(&mut binding, &desired);
            bindings.clients.insert(TARGET.into(), binding);
            let binding_bytes = serde_json::to_vec_pretty(&bindings)?;
            if read_optional(&bindings_path)? != previous_bindings
                || read_optional(&path)?.as_deref() != Some(bytes.as_slice())
            {
                return Err("模型来源或注册绑定已被其他操作修改，请重新核对".into());
            }
            written_bindings = Some(binding_bytes.clone());
            client_transaction::record(&bindings_path, Some(&binding_bytes))?;
            persist_bindings(&bindings_path, &binding_bytes)?;
            #[cfg(test)]
            crate::store::atomic_file::interruption_point("harness_binding_written");
            if read_optional(&path)?.as_deref() != Some(bytes.as_slice()) {
                return Err("模型来源已被其他操作修改，请重新核对".into());
            }
            // The separately installed client keeps its own provider file.
            // Wire it to the same source so the model is visible there too;
            // a partial write is undone before the source/binding rollback.
            #[cfg(not(test))]
            if let Some(home) = super::deepseek_harness_native::home() {
                let launch = crate::app::ai_clients::launch_spec(options).ok();
                let launcher = launch
                    .as_ref()
                    .map(|value| value.command.as_str())
                    .unwrap_or_default();
                let arguments = launch
                    .as_ref()
                    .map(|value| value.args.as_slice())
                    .unwrap_or_default();
                if let Err(error) = super::deepseek_harness_native::apply(
                    &home,
                    &source.route,
                    &source.models,
                    &source.default_model,
                    &credential.api_key,
                    launcher,
                    arguments,
                ) {
                    let _ = super::deepseek_harness_native::remove(&home);
                    return Err(format!("DeepSeek Harness 客户端配置写入失败：{error}").into());
                }
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            let source_rollback = restore_if_unchanged(&path, &bytes, previous_source.as_deref());
            let binding_rollback = match written_bindings.as_deref() {
                Some(written) => {
                    restore_if_unchanged(&bindings_path, written, previous_bindings.as_deref())
                }
                None => Ok(()),
            };
            return Err(match (source_rollback, binding_rollback) {
                (Ok(()), Ok(())) => format!("模型来源登记失败，原配置与绑定已保留：{error}"),
                (source, binding) => format!(
                    "模型来源登记失败：{error}；恢复来源：{}；恢复绑定：{}",
                    source
                        .err()
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| "已恢复".into()),
                    binding
                        .err()
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| "已恢复".into()),
                ),
            }
            .into());
        }
        Ok(AIProviderImportResult {
            ok: true,
            target: TARGET.into(),
            status: "imported".into(),
            model_count: source.models.len(),
            model: source.default_model,
            config_path: path.to_string_lossy().into_owned(),
            backup_path: backup
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            client_detected: true,
            sync_status: if previous_source.as_deref() == Some(bytes.as_slice()) {
                "file_unchanged"
            } else {
                "file_written"
            }
            .into(),
            verification_status: FILE_VERIFIED.into(),
        })
    })
}

pub(crate) fn cancel_registration(
    options: &Options,
    expected_revision: Option<&str>,
) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
    client_transaction::run(&import_bindings_path(options), || {
        let _registry = crate::store::ai_registry::lock()?;
        let source_path = config_path();
        let bindings_path = import_bindings_path(options);
        ensure_source_owner(&source_path, &bindings_path)?;
        client_transaction::recover(&bindings_path)?;
        let _source_lock = crate::store::atomic_file::lock(&source_path)?;
        let binding_store = bindings_store::lock(&bindings_path)?;
        let snapshot = binding_store.read()?;
        let previous_source = read_optional(&source_path)?;
        let previous_bindings = read_optional(&bindings_path)?;
        checked_revision(
            expected_revision,
            "remove",
            "",
            previous_source.as_deref(),
            previous_bindings.as_deref(),
        )?;
        let mut bindings = snapshot.bindings;
        let binding_update = bindings
            .clients
            .remove(TARGET)
            .map(|_| serde_json::to_vec_pretty(&bindings))
            .transpose()?;
        let mut backup_path = String::new();
        if let Some(source) = previous_source.as_deref() {
            let backup = crate::store::atomic_file::backup_path(&source_path);
            crate::store::atomic_file::write_without_backup(&backup, source)?;
            if read_optional(&source_path)? != previous_source {
                return Err("模型来源已被其他操作修改，请重新预览。".into());
            }
            remove_client_file(&source_path)?;
            backup_path = backup.to_string_lossy().into_owned();
            #[cfg(not(test))]
            if let Some(home) = super::deepseek_harness_native::home() {
                let _ = super::deepseek_harness_native::remove(&home);
            }
        }
        if let Some(bytes) = binding_update.as_deref() {
            let update = (|| -> Result<(), Box<dyn Error>> {
                if read_optional(&bindings_path)? != previous_bindings
                    || read_optional(&source_path)?.is_some()
                {
                    return Err("模型来源或登记簿记已变化，请重新预览。".into());
                }
                client_transaction::record(&bindings_path, Some(bytes))?;
                crate::store::atomic_file::atomic_write(&bindings_path, bytes)?;
                #[cfg(test)]
                crate::store::atomic_file::interruption_point("harness_binding_written");
                Ok(())
            })();
            if let Err(error) = update {
                let source_rollback =
                    restore_snapshot_if_unchanged(&source_path, None, previous_source.as_deref());
                let binding_rollback =
                    restore_if_unchanged(&bindings_path, bytes, previous_bindings.as_deref());
                return Err(match (source_rollback, binding_rollback) {
                    (Ok(()), Ok(())) => error,
                    (source, binding) => format!(
                        "模型来源移除失败：{error}。来源恢复：{}。登记簿记恢复：{}。",
                        source
                            .err()
                            .map(|error| error.to_string())
                            .unwrap_or_else(|| "已恢复".into()),
                        binding
                            .err()
                            .map(|error| error.to_string())
                            .unwrap_or_else(|| "已恢复".into()),
                    )
                    .into(),
                });
            }
        }
        Ok(AIProviderImportCancelResult {
            ok: true,
            target: TARGET.into(),
            status: "not_imported".into(),
            changed: previous_source.is_some() || binding_update.is_some(),
            client_detected: Installation::discover().is_ok(),
            detail: registration_detail("remove").into(),
            backup_path,
        })
    })
}

pub(crate) struct DeepSeekHarnessAdapter;

impl AIClientAdapter for DeepSeekHarnessAdapter {
    fn id(&self) -> &'static str {
        TARGET
    }

    fn display_name(&self) -> &'static str {
        "DeepSeek Harness"
    }

    fn status(&self, _options: &Options) -> AIProviderImportStatus {
        let detected = Installation::discover().is_ok();
        match read_source() {
            Ok(Some(source)) => AIProviderImportStatus {
                target: TARGET.into(),
                state: "imported".into(),
                client_detected: detected,
                config_path: config_path().to_string_lossy().into_owned(),
                models: source.models,
                detail: "HiMind 对话已登记模型来源；下一轮会话生效，独立客户端由官方程序配置。"
                    .into(),
                ..Default::default()
            },
            Ok(None) => AIProviderImportStatus {
                target: TARGET.into(),
                state: "not_imported".into(),
                client_detected: detected,
                config_path: config_path().to_string_lossy().into_owned(),
                detail: "为 HiMind 中的官方 Harness 对话登记模型来源；不更改独立客户端设置。"
                    .into(),
                ..Default::default()
            },
            Err(_) => AIProviderImportStatus {
                target: TARGET.into(),
                state: "invalid_config".into(),
                client_detected: detected,
                config_path: config_path().to_string_lossy().into_owned(),
                detail: "受管模型来源无法读取，请检查本机配置后重新注册。".into(),
                ..Default::default()
            },
        }
    }

    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        super::plan_for(TARGET, action, status)
    }

    fn import(
        &self,
        options: &Options,
        user: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        import_registered(
            options,
            user,
            &AIProviderImportRequest {
                target: TARGET.into(),
                service: service.into(),
                replace: false,
            },
        )
    }

    fn cancel(
        &self,
        options: &Options,
        _restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        cancel_registration(options, None)
    }

    fn managed_fields(&self, options: &Options) -> Option<ManagedFields> {
        self.current_managed_fields(options).ok().flatten()
    }

    fn current_managed_fields(
        &self,
        _options: &Options,
    ) -> Result<Option<ManagedFields>, ManagedFieldsError> {
        Ok(Some(
            match read_source()
                .map_err(|_| ManagedFieldsError::Unparseable("受管模型来源无法解析".into()))?
            {
                Some(source) => ManagedFields::default()
                    .with_segment("official-harness-source")
                    .with_key("route", source.route.to_string())
                    .with_key("default_model", source.default_model)
                    .with_key("credential", secret_placeholder()),
                None => ManagedFields::default(),
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RegistrationFixture {
        root: PathBuf,
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
        options: Options,
    }

    impl RegistrationFixture {
        fn new() -> Self {
            let root = env::temp_dir().join(format!(
                "harness-registration-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            Self::at(root)
        }

        fn at(root: PathBuf) -> Self {
            fs::create_dir_all(&root).unwrap();
            let mut previous = Vec::new();
            for (key, path) in [
                ("HIMIND_AGENT_HOME", root.join("agent")),
                ("LOCALAPPDATA", root.join("local")),
                ("ProgramFiles", root.join("programs")),
                ("USERPROFILE", root.join("native")),
            ] {
                previous.push((key, env::var_os(key)));
                env::set_var(key, path);
            }
            let mut options = Options::from_env();
            options.state_path = root.join("state.json");
            let installation = root.join("local/Programs/DeepSeek Harness");
            for relative in [
                "DeepSeek Harness.exe",
                "resources/app.asar",
                "resources/runtime/cli/bin/dsh.cmd",
            ] {
                let path = installation.join(relative);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, b"installation fixture; never executed").unwrap();
            }
            fs::create_dir_all(root.join("native/.dsh")).unwrap();
            fs::write(root.join("native/.dsh/settings.json"), b"native-owned").unwrap();
            Self {
                root,
                previous,
                options,
            }
        }

        fn credential(model: &str) -> AIClientCredential {
            AIClientCredential {
                access: crate::api::ai::AIUserCredential {
                    status: "active".into(),
                    base_url: "http://127.0.0.1:48123".into(),
                    model: model.into(),
                    models: vec![model.into()],
                    protocol: "openai-chat".into(),
                    active_entitlement_id: String::new(),
                    active_personal_connection_id: String::new(),
                    created_at: String::new(),
                    updated_at: String::new(),
                    rotated_at: String::new(),
                    model_metadata: BTreeMap::new(),
                },
                api_key: "synthetic-harness-registration-secret".into(),
                model_metadata: BTreeMap::new(),
            }
        }

        fn request(service: &str) -> AIProviderImportRequest {
            AIProviderImportRequest {
                target: TARGET.into(),
                service: service.into(),
                replace: true,
            }
        }

        fn register(&self, service: &str, model: &str) -> AIProviderImportResult {
            let _override = set_gateway_override(service, Self::credential(model));
            super::super::import(&self.options, "", &Self::request(service)).unwrap()
        }

        fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
            (
                fs::read(config_path()).unwrap(),
                fs::read(import_bindings_path(&self.options)).unwrap(),
            )
        }

        fn journal(&self) -> PathBuf {
            import_bindings_path(&self.options).with_extension("transaction.json")
        }

        fn crash(&self, mode: &str, point: &str) {
            let status = std::process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::ai_provider_import::deepseek_harness::tests::harness_crash_process_helper",
                    "--test-threads=1",
                ])
                .env("HIMIND_HARNESS_COMMIT_ROOT", &self.root)
                .env("HIMIND_HARNESS_COMMIT_MODE", mode)
                .env("HIMIND_CONFIG_INTERRUPT", point)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(86), "{mode}: {point}");
        }

        fn assert_native_unchanged(&self) {
            assert_eq!(
                fs::read(self.root.join("native/.dsh/settings.json")).unwrap(),
                b"native-owned"
            );
            assert!(!self.root.join("native/.dsh/.credentials.yaml").exists());
        }
    }

    impl Drop for RegistrationFixture {
        fn drop(&mut self) {
            for (key, value) in &self.previous {
                if let Some(value) = value {
                    env::set_var(key, value);
                } else {
                    env::remove_var(key);
                }
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    #[cfg(windows)]
    fn harness_crash_process_helper() {
        let Ok(root) = env::var("HIMIND_HARNESS_COMMIT_ROOT") else {
            return;
        };
        let fixture = std::mem::ManuallyDrop::new(RegistrationFixture::at(root.into()));
        match env::var("HIMIND_HARNESS_COMMIT_MODE").as_deref() {
            Ok("read") => {
                launch_source().unwrap();
            }
            Ok("cancel") => {
                cancel_registration(&fixture.options, None).unwrap();
            }
            _ => {
                fixture.register("custom:next", "next-model");
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn direct_launch_recovers_exact_custom_binding_owner_after_every_write_boundary() {
        for mode in ["import", "cancel"] {
            for point in [
                "client_intent_saved",
                "client_file_written",
                "harness_binding_written",
                "client_before_commit",
            ] {
                let fixture = RegistrationFixture::new();
                fixture.register("custom:old", "old-model");
                let original = fixture.snapshot();
                fixture.crash(mode, point);
                assert!(fixture.journal().exists());
                // No binding read (or Options inference) precedes this launch.
                let source = launch_source().unwrap().unwrap();
                assert_eq!(source.default_model, "old-model");
                assert_eq!(source.token, "synthetic-harness-registration-secret");
                assert_eq!(fixture.snapshot(), original);
                assert!(!fixture.journal().exists());
                let owner: SourceOwner =
                    serde_json::from_slice(&fs::read(owner_path(&config_path())).unwrap()).unwrap();
                assert_eq!(owner.bindings_path, import_bindings_path(&fixture.options));
                fixture.assert_native_unchanged();
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn direct_launch_recovery_can_restart_and_initial_failure_keeps_owner_without_source() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let original = fixture.snapshot();
        fixture.crash("import", "harness_binding_written");
        fixture.crash("read", "client_recovery_file_restored");
        assert!(fixture.journal().is_file());
        assert_eq!(launch_source().unwrap().unwrap().default_model, "old-model");
        assert_eq!(fixture.snapshot(), original);
        assert!(!fixture.journal().exists());
        cancel_registration(&fixture.options, None).unwrap();
        let previous_bindings = fs::read(import_bindings_path(&fixture.options)).unwrap();
        fixture.crash("import", "client_file_written");
        assert!(launch_source().unwrap().is_none());
        assert!(owner_path(&config_path()).is_file());
        assert!(!config_path().exists());
        assert_eq!(
            fs::read(import_bindings_path(&fixture.options)).unwrap(),
            previous_bindings
        );
        assert!(!fixture.journal().exists());
        drop(fixture);
        let initial = RegistrationFixture::new();
        assert!(!owner_path(&config_path()).exists());
        initial.crash("import", "client_file_written");
        assert!(launch_source().unwrap().is_none());
        assert!(owner_path(&config_path()).is_file());
        assert!(!config_path().exists());
        assert!(!import_bindings_path(&initial.options).exists());
        assert!(!initial.journal().exists());
    }

    #[test]
    #[cfg(windows)]
    fn source_owner_blocks_cross_profile_takeover_and_recovers_old_owner_first() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let original = fixture.snapshot();
        let owner_bytes = fs::read(owner_path(&config_path())).unwrap();
        fixture.crash("cancel", "harness_binding_written");
        assert!(!config_path().exists());
        let mut other = fixture.options.clone();
        other.state_path = fixture.root.join("another-profile/state.json");
        let _override =
            set_gateway_override("custom:next", RegistrationFixture::credential("next-model"));
        let plan = plan_registration(&other, "import", "custom:next");
        assert!(plan
            .unwrap_err()
            .to_string()
            .contains("harness_source_owner_conflict"));
        assert_eq!(fixture.snapshot(), original);
        assert!(!fixture.journal().exists());
        assert!(
            import_registered(&other, "", &RegistrationFixture::request("custom:next"))
                .unwrap_err()
                .to_string()
                .contains("harness_source_owner_conflict")
        );
        assert!(cancel_registration(&other, None)
            .unwrap_err()
            .to_string()
            .contains("harness_source_owner_conflict"));
        assert_eq!(fs::read(owner_path(&config_path())).unwrap(), owner_bytes);
        assert!(!import_bindings_path(&other).exists());
        cancel_registration(&fixture.options, None).unwrap();
        import_registered(&other, "", &RegistrationFixture::request("custom:next")).unwrap();
        assert_eq!(
            launch_source().unwrap().unwrap().default_model,
            "next-model"
        );
        let owner: SourceOwner =
            serde_json::from_slice(&fs::read(owner_path(&config_path())).unwrap()).unwrap();
        assert_eq!(owner.bindings_path, import_bindings_path(&other));
    }

    #[test]
    #[cfg(windows)]
    fn invalid_source_owner_refuses_launch_preview_and_mutation_without_overwriting() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let original = fixture.snapshot();
        let _override =
            set_gateway_override("custom:next", RegistrationFixture::credential("next-model"));
        for bytes in [
            b"{broken-private-value".to_vec(),
            serde_json::to_vec(&json!({"version":2,"bindings_path":import_bindings_path(&fixture.options)})).unwrap(),
            br#"{"version":1,"bindings_path":"relative.json"}"#.to_vec(),
            serde_json::to_vec(&json!({"version":1,"bindings_path":import_bindings_path(&fixture.options),"unknown":true})).unwrap(),
        ] {
            fs::write(owner_path(&config_path()), &bytes).unwrap();
            assert!(launch_source().is_err());
            assert!(plan_registration(&fixture.options, "remove", "").is_err());
            assert!(cancel_registration(&fixture.options, None).is_err());
            let error = import_registered(&fixture.options, "", &RegistrationFixture::request("custom:next")).unwrap_err().to_string();
            assert!(error.contains("harness_source_owner_invalid"));
            assert!(!error.contains("private-value"));
            assert_eq!(fixture.snapshot(), original);
            assert_eq!(fs::read(owner_path(&config_path())).unwrap(), bytes);
        }
    }

    #[test]
    #[cfg(windows)]
    fn direct_launch_preserves_external_source_edit_and_retains_recovery_journal() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        fixture.crash("import", "harness_binding_written");
        let bindings = fs::read(import_bindings_path(&fixture.options)).unwrap();
        let external = serde_json::to_vec(
            &build_source(&RegistrationFixture::credential("external-model")).unwrap(),
        )
        .unwrap();
        fs::write(config_path(), &external).unwrap();
        assert!(launch_source().is_err());
        assert_eq!(fs::read(config_path()).unwrap(), external);
        assert_eq!(
            fs::read(import_bindings_path(&fixture.options)).unwrap(),
            bindings
        );
        assert!(fixture.journal().exists());
    }

    #[test]
    #[cfg(windows)]
    fn legacy_source_reads_and_adapter_mutations_use_registered_owner_and_bookkeeping() {
        let fixture = RegistrationFixture::new();
        assert_eq!(
            require_registered_source(),
            Err("DEEPSEEK_CHAT_ONLY_MODEL_SOURCE_REQUIRED")
        );
        fs::create_dir_all(config_path().parent().unwrap()).unwrap();
        fs::write(
            config_path(),
            serde_json::to_vec(
                &build_source(&RegistrationFixture::credential("old-model")).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(require_registered_source(), Ok(()));
        assert_eq!(launch_source().unwrap().unwrap().default_model, "old-model");
        assert!(!owner_path(&config_path()).exists());
        let _override =
            set_gateway_override("custom:old", RegistrationFixture::credential("old-model"));
        import_registered(
            &fixture.options,
            "",
            &RegistrationFixture::request("custom:old"),
        )
        .unwrap();
        DeepSeekHarnessAdapter
            .import(&fixture.options, "", "custom:old")
            .unwrap();
        assert_eq!(
            load_import_bindings(&fixture.options).unwrap().clients[TARGET].service,
            "custom:old"
        );
        assert!(owner_path(&config_path()).is_file());
        DeepSeekHarnessAdapter
            .cancel(&fixture.options, None)
            .unwrap();
        assert!(launch_source().unwrap().is_none());
        assert_eq!(
            require_registered_source(),
            Err("DEEPSEEK_CHAT_ONLY_MODEL_SOURCE_REQUIRED")
        );
        assert!(!load_import_bindings(&fixture.options)
            .unwrap()
            .clients
            .contains_key(TARGET));
        assert!(owner_path(&config_path()).is_file());
        fixture.assert_native_unchanged();
    }

    #[test]
    #[cfg(windows)]
    fn registration_plan_lists_both_files_and_only_existing_backups() {
        let fixture = RegistrationFixture::new();
        let plan =
            super::super::plan_with_service(&fixture.options, TARGET, "import", "custom:first")
                .unwrap();
        let files = [config_path(), import_bindings_path(&fixture.options)]
            .map(|path| path.to_string_lossy().into_owned());
        assert_eq!(plan.will_write, files);
        assert!(plan.will_backup.is_empty());
        assert!(plan.client_detected);
        assert!(!Path::new(&plan.will_write[0]).exists());
        assert!(!Path::new(&plan.will_write[1]).exists());
        let request = RegistrationFixture::request("custom:first");
        let _credential = set_gateway_override(
            "custom:first",
            RegistrationFixture::credential("first-model"),
        );
        import_from_preview(&fixture.options, "", &request, Some(&plan.revision)).unwrap();

        let removal = super::super::plan(&fixture.options, TARGET, "remove").unwrap();
        assert_eq!(removal.will_write, files);
        assert_eq!(removal.will_backup, files);
        assert_eq!(removal.current_service, "custom:first");
        assert!(!serde_json::to_string(&removal)
            .unwrap()
            .contains("synthetic-harness-registration-secret"));
        cancel_registration(&fixture.options, Some(&removal.revision)).unwrap();
        assert!(!config_path().exists());
        assert!(crate::store::atomic_file::backup_path(&config_path()).is_file());
        assert!(!load_import_bindings(&fixture.options)
            .unwrap()
            .clients
            .contains_key(TARGET));
        fixture.assert_native_unchanged();
    }

    #[test]
    #[cfg(windows)]
    fn registration_confirmation_rejects_scope_and_detects_both_files_drifting() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let import = plan_registration(&fixture.options, "import", "custom:next").unwrap();
        let remove = plan_registration(&fixture.options, "remove", "").unwrap();
        let old = fixture.snapshot();
        let mut source = old.0.clone();
        source.push(b'\n');
        fs::write(config_path(), &source).unwrap();
        let _credential =
            set_gateway_override("custom:next", RegistrationFixture::credential("next-model"));
        let request = RegistrationFixture::request("custom:next");
        let error = import_from_preview(&fixture.options, "", &request, Some(&import.revision))
            .unwrap_err();
        assert!(error.to_string().contains("重新预览"));
        assert_eq!(fixture.snapshot(), (source, old.1.clone()));
        fs::write(config_path(), &old.0).unwrap();
        let mut bindings = load_import_bindings(&fixture.options).unwrap();
        bindings.clients.insert(
            "opencode".into(),
            AIProviderImportBinding {
                service: "custom:other".into(),
                ..Default::default()
            },
        );
        save_import_bindings(&fixture.options, &bindings).unwrap();
        let held = fixture.snapshot();
        let error = cancel_registration(&fixture.options, Some(&remove.revision)).unwrap_err();
        assert!(error.to_string().contains("重新预览"));
        assert_eq!(fixture.snapshot(), held);

        let new_remove = plan_registration(&fixture.options, "remove", "").unwrap();
        let error = import_from_preview(&fixture.options, "", &request, Some(&new_remove.revision))
            .unwrap_err();
        assert!(error.to_string().contains("重新预览"));
        assert_eq!(fixture.snapshot(), held);
        cancel_registration(&fixture.options, Some(&new_remove.revision)).unwrap();
        assert_eq!(
            load_import_bindings(&fixture.options).unwrap().clients["opencode"].service,
            "custom:other"
        );
        fixture.assert_native_unchanged();
    }

    #[test]
    #[cfg(windows)]
    fn harness_replacement_validates_before_touching_existing_registration() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let previous = fixture.snapshot();

        let mut credential = RegistrationFixture::credential("new-model");
        credential.access.protocol = "unsupported".into();
        {
            let _override = set_gateway_override("custom:new", credential);
            let error = super::super::import(
                &fixture.options,
                "",
                &RegistrationFixture::request("custom:new"),
            )
            .unwrap_err();
            assert!(error.to_string().contains("协议"));
            assert_eq!(fixture.snapshot(), previous);
        }
        let error = super::super::import(
            &fixture.options,
            "",
            &RegistrationFixture::request("custom:missing"),
        )
        .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(fixture.snapshot(), previous);

        fs::remove_file(
            fixture
                .root
                .join("local/Programs/DeepSeek Harness/DeepSeek Harness.exe"),
        )
        .unwrap();
        let error = super::super::import(
            &fixture.options,
            "",
            &RegistrationFixture::request("custom:new"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("安装官方"));
        assert_eq!(fixture.snapshot(), previous);
        fixture.assert_native_unchanged();
    }

    #[test]
    #[cfg(windows)]
    fn harness_binding_write_failure_rolls_back_replacement_and_same_source_sync() {
        use std::os::windows::fs::OpenOptionsExt;
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let previous = fixture.snapshot();
        // A real Windows sharing violation at atomic replacement, after source
        // installation, exercises disk failure without changing fixture content.
        let bindings_lease = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(import_bindings_path(&fixture.options))
            .unwrap();
        for service in ["custom:new", "custom:old"] {
            let _override =
                set_gateway_override(service, RegistrationFixture::credential("new-model"));
            let error =
                super::super::import(&fixture.options, "", &RegistrationFixture::request(service))
                    .unwrap_err();
            assert!(error.to_string().contains("原配置与绑定已保留"));
            assert_eq!(fixture.snapshot(), previous);
        }
        {
            let _override =
                set_gateway_override("custom:old", RegistrationFixture::credential("sync-model"));
            assert!(super::super::sync_binding(&fixture.options, "", TARGET, None).is_err());
            assert_eq!(fixture.snapshot(), previous);
        }
        drop(bindings_lease);
        {
            let _override =
                set_gateway_override("custom:old", RegistrationFixture::credential("sync-model"));
            let result = super::super::sync_binding(&fixture.options, "", TARGET, None).unwrap();
            assert_eq!(result.model, "sync-model");
            assert_eq!(read_source().unwrap().unwrap().default_model, "sync-model");
            assert_eq!(
                load_import_bindings(&fixture.options).unwrap().clients[TARGET].service,
                "custom:old"
            );
        }
        fixture.register("custom:new", "new-model");
        assert_eq!(read_source().unwrap().unwrap().default_model, "new-model");
        assert_eq!(
            load_import_bindings(&fixture.options).unwrap().clients[TARGET].service,
            "custom:new"
        );
        fixture.assert_native_unchanged();
    }

    #[test]
    #[cfg(windows)]
    fn harness_initial_registration_failure_removes_uncommitted_source() {
        let fixture = RegistrationFixture::new();
        let _override =
            set_gateway_override("custom:new", RegistrationFixture::credential("new-model"));
        let error = import_registered_with(
            &fixture.options,
            "",
            &RegistrationFixture::request("custom:new"),
            |_, _| Err("injected binding persistence failure".into()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("原配置与绑定已保留"));
        assert!(!config_path().exists());
        assert!(!import_bindings_path(&fixture.options).exists());
        fixture.assert_native_unchanged();
    }

    #[test]
    #[cfg(windows)]
    fn harness_reported_failure_after_binding_write_restores_both_files() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let previous = fixture.snapshot();
        let _override =
            set_gateway_override("custom:new", RegistrationFixture::credential("new-model"));
        let error = import_registered_with(
            &fixture.options,
            "",
            &RegistrationFixture::request("custom:new"),
            |path, bytes| {
                crate::store::atomic_file::atomic_write(path, bytes)?;
                Err("injected failure after binding replacement".into())
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("原配置与绑定已保留"));
        assert_eq!(fixture.snapshot(), previous);
        fixture.assert_native_unchanged();
    }

    #[test]
    #[cfg(windows)]
    fn harness_replacement_requires_consent_and_preserves_other_clients() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let mut bindings = load_import_bindings(&fixture.options).unwrap();
        bindings.clients.insert(
            "unrelated-client".into(),
            AIProviderImportBinding {
                service: "custom:unrelated".into(),
                ..Default::default()
            },
        );
        save_import_bindings(&fixture.options, &bindings).unwrap();
        let previous = fixture.snapshot();
        let _override =
            set_gateway_override("custom:new", RegistrationFixture::credential("new-model"));
        let mut request = RegistrationFixture::request("custom:new");
        request.replace = false;
        assert!(super::super::import(&fixture.options, "", &request).is_err());
        assert_eq!(fixture.snapshot(), previous);
        request.replace = true;
        super::super::import(&fixture.options, "", &request).unwrap();
        let bindings = load_import_bindings(&fixture.options).unwrap();
        assert_eq!(bindings.clients[TARGET].service, "custom:new");
        assert_eq!(
            bindings.clients["unrelated-client"].service,
            "custom:unrelated"
        );
        fixture.assert_native_unchanged();
    }

    #[test]
    #[cfg(windows)]
    fn harness_rollback_preserves_newer_external_source_and_binding_edits() {
        let fixture = RegistrationFixture::new();
        fixture.register("custom:old", "old-model");
        let _override =
            set_gateway_override("custom:new", RegistrationFixture::credential("new-model"));
        let newer_source = serde_json::to_vec(
            &build_source(&RegistrationFixture::credential("external-model")).unwrap(),
        )
        .unwrap();
        let newer_bindings = br#"{"clients":{"external-client":{"service":"custom:external"}}}"#;
        let error = import_registered_with(
            &fixture.options,
            "",
            &RegistrationFixture::request("custom:new"),
            |path, _| {
                fs::write(config_path(), &newer_source)?;
                fs::write(path, newer_bindings)?;
                Err("injected concurrent edit and binding failure".into())
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("未覆盖新内容"));
        assert_eq!(fs::read(config_path()).unwrap(), newer_source);
        assert_eq!(
            fs::read(import_bindings_path(&fixture.options)).unwrap(),
            newer_bindings
        );
        fixture.assert_native_unchanged();
    }

    #[test]
    fn registration_serializes_route_and_protected_credential_without_changing_native_config() {
        let mut credential = AIClientCredential {
            access: crate::api::ai::AIUserCredential {
                status: "active".into(),
                base_url: "http://127.0.0.1:48123".into(),
                model: "probe".into(),
                models: vec!["probe".into()],
                protocol: "openai-chat".into(),
                active_entitlement_id: String::new(),
                active_personal_connection_id: String::new(),
                created_at: String::new(),
                updated_at: String::new(),
                rotated_at: String::new(),
                model_metadata: BTreeMap::new(),
            },
            api_key: "synthetic-harness-source-secret".into(),
            model_metadata: BTreeMap::new(),
        };
        let source = build_source(&credential).unwrap();
        let text = serde_json::to_string(&source).unwrap();
        assert!(!text.contains(&credential.api_key));
        assert_eq!(source.route["apiKeyEnv"], CREDENTIAL_REF);
        assert_eq!(source.route["api"], "openai-completions");
        assert_eq!(source.route["baseURL"], "http://127.0.0.1:48123");
        assert_eq!(source.models, vec!["probe"]);
        assert_eq!(
            crate::store::credentials::unprotect_secret_for_current_user(&source.token_protected)
                .unwrap(),
            credential.api_key
        );
        credential.access.protocol = "unsupported".into();
        assert!(build_source(&credential).is_err());
    }

    #[test]
    fn malformed_source_fails_closed() {
        let root =
            std::env::temp_dir().join(format!("himind-harness-source-{}", rand::random::<u64>()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("source.json");
        assert!(read_source_at(&path).unwrap().is_none());
        fs::write(&path,r#"{"version":1,"route":{},"default_model":"probe","models":["probe"],"token_protected":"raw-secret"}"#).unwrap();
        assert!(read_source_at(&path).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
