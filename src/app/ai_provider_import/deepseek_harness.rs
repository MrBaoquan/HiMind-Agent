//! Sources for the managed official ACP connection. Native desktop configuration
//! and native sign-in records remain owned by the separately installed product.
use super::*;
use crate::runtime::acp::deepseek_harness::{runtime_home, Installation, CREDENTIAL_REF, TARGET};

const SOURCE_SCHEMA: u32 = 1;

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

fn read_source_at(path: &Path) -> Result<Option<RegisteredSource>, Box<dyn Error>> {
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
        AIProviderImportPlan {
            target: TARGET.into(),
            action: action.into(),
            service: String::new(),
            client_detected: status.client_detected,
            already_imported: status.state == "imported",
            will_write: vec![status.config_path.clone()],
            will_backup: vec![status.config_path.clone()],
            detail: if action == "remove" {
                "撤销 HiMind 对话的模型来源，后续对话改用官方凭据；现有会话内容保留。"
            } else {
                "仅为 HiMind 的 Harness 对话登记来源；凭据受本机账号保护，下一轮对话生效。"
            }
            .into(),
        }
    }

    fn import(
        &self,
        options: &Options,
        user: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        if Installation::discover().is_err() {
            return Err("请先安装官方 DeepSeek Harness".into());
        }
        let credential = resolve_credential(options, user, "deepseek-harness-import", service)?;
        let source = build_source(&credential)?;
        let path = config_path();
        let _lock = crate::store::atomic_file::lock(&path)?;
        let backup = backup_and_write(&path, &serde_json::to_vec_pretty(&source)?)?;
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
            ..Default::default()
        })
    }

    fn cancel(
        &self,
        _options: &Options,
        _restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        let path = config_path();
        let _lock = crate::store::atomic_file::lock(&path)?;
        let changed = match fs::remove_file(&path) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        Ok(AIProviderImportCancelResult {
            ok: true,
            target: TARGET.into(),
            status: "not_imported".into(),
            changed,
            client_detected: Installation::discover().is_ok(),
            detail: "已撤销 HiMind 对话模型来源；官方客户端设置和历史保留。".into(),
            backup_path: String::new(),
        })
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
