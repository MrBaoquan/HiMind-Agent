//! Antigravity Enterprise Gateway. Ported configuration lifecycle from magpie
//! 531153f25045e445745a3f56ea69efa67ebc7f6c (MIT, Copyright 2026 yetone).
//! See third-party/magpie. Account credentials and internal databases are never read.
use super::*;

pub(super) struct AntigravityAdapter;
const WARNING: &str = "重启 Antigravity App 后在模型选择器核对。企业网关使用网关认证，Google 账号功能暂不可用；同机 agy 共用此配置，也会跟随网关。撤销可恢复原配置。";
const OWNED: &[&str] = &[
    "gateway",
    "models.defaultModelId",
    "models.list",
    "models.listSource",
];

fn config_path() -> PathBuf {
    if let Some(path) = env::var_os("HIMIND_ANTIGRAVITY_CONFIG") {
        return path.into();
    }
    // 2.30+ reads only this path; do not silently wire the legacy file on sync.
    user_home().join(".gemini/config/config.json")
}

fn read(path: &Path) -> Result<Value, Box<dyn Error>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(_) => return Err("Antigravity 配置不可读，未更改文件".into()),
    };
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "Antigravity 配置 JSON 无效，未更改文件")?;
    if !value.is_object() || value.get("models").is_some_and(|v| !v.is_object()) {
        return Err("Antigravity 配置须为对象，models 须为对象，未更改文件".into());
    }
    Ok(value)
}

fn pointer(key: &str) -> String {
    format!("/{}", key.replace('.', "/"))
}

fn write_field(root: &mut Value, key: &str, value: Option<&Value>) {
    let (parent, key) = if let Some((parent, key)) = key.split_once('.') {
        if root.get(parent).is_none() {
            root[parent] = json!({});
        }
        (root[parent].as_object_mut().unwrap(), key)
    } else {
        (root.as_object_mut().unwrap(), key)
    };
    if let Some(value) = value {
        parent.insert(key.into(), value.clone());
    } else {
        parent.remove(key);
    }
}

fn tidy(root: &mut Value) {
    if root
        .get("models")
        .is_some_and(|v| v.as_object().is_some_and(|v| v.is_empty()))
    {
        root.as_object_mut().unwrap().remove("models");
    }
}

fn catalog(url: &str) -> String {
    let url = url.trim_end_matches('/');
    format!(
        "{}/v1/models?format=antigravity",
        url.strip_suffix("/v1").unwrap_or(url)
    )
}

fn owned(root: &Value) -> bool {
    let Some(url) = root.pointer("/gateway/url").and_then(Value::as_str) else {
        return false;
    };
    root.pointer("/gateway/enabled") == Some(&json!(true))
        && root
            .pointer("/gateway/wireProtocol")
            .and_then(Value::as_str)
            == Some("openai")
        && root.pointer("/models/listSource").and_then(Value::as_str) == Some(catalog(url).as_str())
        && root
            .pointer("/gateway/apiKey")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        && Url::parse(url).ok().is_some_and(|u| {
            u.scheme() == "http"
                && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        })
}

fn blockers() -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    if env::var_os("HIMIND_ANTIGRAVITY_CONFIG").is_none() {
        let key = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\121a0be4-63bd-531e-acf8-fc3924c7e984")
            .map_err(|_| "未确认 Antigravity App 版本，未写入；本轮自动配置要求 2.30+")?;
        let version: String = key
            .get_value("DisplayVersion")
            .map_err(|_| "Antigravity App 版本不可读，未写入")?;
        let version =
            semver::Version::parse(&version).map_err(|_| "Antigravity App 版本格式未知，未写入")?;
        if version < semver::Version::new(2, 30, 0) {
            return Err("Antigravity App 2.30 以下使用旧配置路径，本轮不自动写入".into());
        }
    }
    // Read only the gateway block of administrator policy; never overwrite it.
    if let Some(data) = env::var_os("ProgramData") {
        let path = PathBuf::from(data).join("Antigravity/admin_settings.json");
        if path.exists() && read(&path)?.get("gateway").is_some() {
            return Err(
                "Antigravity 管理员策略包含 gateway，优先于用户配置；请由管理员核对，未写入".into(),
            );
        }
    }
    // CC Switch v4.0.52 also isolates the older API-key mode variables.
    if env::vars_os().any(|(k, v)| {
        let k = k.to_string_lossy();
        (k.starts_with("AGY_LLM_GATEWAY_")
            || matches!(k.as_ref(), "GEMINI_API_KEY" | "GOOGLE_GEMINI_BASE_URL"))
            && !v.is_empty()
    }) {
        return Err(
            "当前进程存在 Antigravity 网关或 Gemini API 环境覆盖；请核对启动环境后重试，未写入"
                .into(),
        );
    }
    Ok(())
}

pub(super) fn check_registration(
    options: &Options,
    request: &AIProviderImportRequest,
) -> Result<(), Box<dyn Error>> {
    let bindings = load_import_bindings(options)?;
    if let Some(binding) = bindings.clients.get("antigravity") {
        if binding.service != request.service_source() && !request.replace {
            return Err("Antigravity 已注册其他模型服务，请显式切换或先撤销".into());
        }
        let report = managed_field_drift(&AntigravityAdapter, options, binding);
        if matches!(report.verdict, DriftVerdict::Drifted(_)) {
            return Err(
                "Antigravity 托管字段已变化；请通过同步差异确认后更新，未覆盖外部修改".into(),
            );
        }
    } else if owned(&read(&config_path())?) {
        return Err("Antigravity 存在来源未知的本机网关配置，未覆盖；请先核对原绑定".into());
    }
    blockers()
}

fn fields(root: &Value) -> ManagedFields {
    let mut fields = ManagedFields::default();
    if root.get("gateway").is_some() {
        fields = fields.with_segment("gateway");
    }
    for key in [
        "gateway.enabled",
        "gateway.url",
        "gateway.wireProtocol",
        "models.list",
        "models.listSource",
    ] {
        // Picker choices are client-owned after registration. The original
        // default is still kept in the encrypted cancellation snapshot.
        fields = fields.with_key(
            key,
            root.pointer(&pointer(key))
                .map(Value::to_string)
                .unwrap_or_else(|| "<absent>".into()),
        );
    }
    if let Some(key) = root.pointer("/gateway/apiKey").and_then(Value::as_str) {
        fields = fields.with_key(
            "gateway.apiKey",
            format!("sha256:{:x}", Sha256::digest(key.as_bytes())),
        );
    }
    fields
}

impl AIClientAdapter for AntigravityAdapter {
    fn id(&self) -> &'static str {
        "antigravity"
    }
    fn display_name(&self) -> &'static str {
        "Antigravity App"
    }
    fn status(&self, options: &Options) -> AIProviderImportStatus {
        let path = config_path();
        let result = read(&path);
        let registered = load_import_bindings(options)
            .ok()
            .is_some_and(|b| b.clients.contains_key(self.id()));
        let imported = result.as_ref().is_ok_and(owned) || registered;
        let detected = path.exists()
            || env::var_os("LOCALAPPDATA").is_some_and(|d| {
                PathBuf::from(d)
                    .join("Programs/antigravity/Antigravity.exe")
                    .is_file()
            });
        let model = result
            .as_ref()
            .ok()
            .and_then(|v| v.pointer("/models/defaultModelId"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let models = load_import_bindings(options)
            .ok()
            .and_then(|bindings| {
                bindings
                    .clients
                    .get(self.id())
                    .and_then(|binding| binding.gateway.as_ref())
                    .map(|g| {
                        if g.profile_id.is_empty() {
                            g.models.clone()
                        } else {
                            crate::store::gateway_profiles::get(&g.profile_id)
                                .map(|p| {
                                    p.routes
                                        .into_iter()
                                        .filter(|r| r.enabled)
                                        .map(|r| r.exposed_model)
                                        .collect()
                                })
                                .unwrap_or_default()
                        }
                    })
            })
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| {
                if imported && !model.is_empty() {
                    vec![model]
                } else {
                    vec![]
                }
            });
        AIProviderImportStatus {
            target: self.id().into(),
            state: if result.is_err() { "error" } else if imported { "imported" } else { "not_imported" }.into(),
            client_detected: detected,
            detail: result.err().map(|e| e.to_string()).unwrap_or_else(|| if imported { WARNING.into() } else { "Antigravity App 2.30+ 企业网关；选择已有 AI 服务后注册，App 2.15–2.29 与独立 IDE 配置本轮不自动写入。".into() }),
            config_path: path.to_string_lossy().into(),
            models: if imported {models} else {vec![]},
            warning: if imported { WARNING.into() } else { String::new() },
            ..Default::default()
        }
    }
    fn plan(&self, action: &str, status: &AIProviderImportStatus) -> AIProviderImportPlan {
        let mut plan = plan_for(self.id(), action, status);
        if action == "import" {
            plan.will_write.push(
                "配置本机 Enterprise Gateway 与模型目录；App 与同机 agy 共用，重启后使用网关认证"
                    .into(),
            );
        }
        if action == "remove" {
            plan.will_write
                .push("恢复注册前 gateway、默认模型、list 与 listSource，保留其他设置".into());
        }
        plan
    }
    fn owned_snapshot(&self, _options: &Options) -> Option<Value> {
        let path = config_path();
        let root = read(&path).ok()?;
        let saved = OWNED
            .iter()
            .filter_map(|k| {
                root.pointer(&pointer(k))
                    .map(|v| (k.to_string(), v.clone()))
            })
            .collect::<serde_json::Map<_, _>>();
        let protected = crate::store::credentials::protect_secret_for_current_user(
            &Value::Object(saved).to_string(),
        )
        .ok()?;
        Some(json!({"protected": protected, "existed":path.exists(), "path":path}))
    }
    fn import(
        &self,
        _options: &Options,
        user_id: &str,
        service: &str,
    ) -> Result<AIProviderImportResult, Box<dyn Error>> {
        blockers()?;
        // Never permit a direct import, including callers bypassing the public dispatcher.
        let credential = gateway_override_for(service).ok_or("Antigravity 只允许经本机网关注册")?;
        if credential.access.protocol != "openai-chat" {
            return Err("Antigravity 需要 openai-chat 入口".into());
        }
        let _ = user_id;
        let models = available_models(&credential)?;
        if models.len() > 32 {
            return Err(
                "Antigravity 当前客户端目录最多 32 条；请在聚合入口选择不超过 32 个模型".into(),
            );
        }
        let path = config_path();
        let mut root = read(&path)?;
        let model = root
            .pointer("/models/defaultModelId")
            .and_then(Value::as_str)
            .filter(|m| models.iter().any(|v| v == m))
            .map(str::to_string)
            .unwrap_or(preferred_model(&credential)?);
        let gateway_url = credential
            .access
            .base_url
            .trim_end_matches('/')
            .strip_suffix("/v1")
            .unwrap_or(credential.access.base_url.trim_end_matches('/'));
        // Same-owned sync retains user-added gateway settings, never the previous gateway's headers.
        if !owned(&root) {
            root["gateway"] = json!({});
        }
        for (key, value) in [
            ("enabled", json!(true)),
            ("url", json!(gateway_url)),
            ("apiKey", json!(credential.api_key)),
            ("wireProtocol", json!("openai")),
        ] {
            root["gateway"][key] = value;
        }
        write_field(&mut root, "models.defaultModelId", Some(&json!(model)));
        write_field(&mut root, "models.list", None);
        write_field(
            &mut root,
            "models.listSource",
            Some(&json!(catalog(gateway_url))),
        );
        if self.owned_snapshot(_options).is_none() {
            return Err("Antigravity 原配置快照不可用，未写入".into());
        }
        let text = format!("{}\n", serde_json::to_string_pretty(&root)?);
        let backup = backup_and_write(&path, text.as_bytes())?;
        if read(&path)? != root {
            return Err("Antigravity 配置读回不一致".into());
        }
        Ok(AIProviderImportResult {
            ok: true,
            target: self.id().into(),
            status: "imported".into(),
            model_count: models.len(),
            model,
            config_path: path.to_string_lossy().into(),
            backup_path: backup
                .map(|p| p.to_string_lossy().into())
                .unwrap_or_default(),
            client_detected: self.status(_options).client_detected,
            ..Default::default()
        })
    }
    fn cancel(
        &self,
        options: &Options,
        restore: Option<&Value>,
    ) -> Result<AIProviderImportCancelResult, Box<dyn Error>> {
        let path = config_path();
        let mut root = read(&path)?;
        let mut changed = false;
        if let Some(saved) = restore {
            if saved.get("path").and_then(Value::as_str) != Some(path.to_string_lossy().as_ref()) {
                return Err("Antigravity 配置路径已变化，未恢复到其他文件".into());
            }
            // Refuse to overwrite a later gateway selection, including token changes.
            if let Some(binding) = load_import_bindings(options)?.clients.get(self.id()) {
                let current = fields(&root);
                let applied: Option<ManagedFields> = binding
                    .applied_fields
                    .clone()
                    .and_then(|v| serde_json::from_value(v).ok());
                if applied.as_ref().is_some_and(|v| {
                    v.keys
                        .iter()
                        .filter(|(k, _)| {
                            k.starts_with("gateway.")
                                || matches!(k.as_str(), "models.listSource" | "models.list")
                        })
                        .any(|(k, v)| current.keys.get(k) != Some(v))
                }) {
                    return Err(
                        "Antigravity 网关字段已被外部修改，撤销未覆盖新配置；请先核对差异".into(),
                    );
                }
            }
            let plain = crate::store::credentials::unprotect_secret_for_current_user(
                saved
                    .get("protected")
                    .and_then(Value::as_str)
                    .ok_or("Antigravity 恢复快照缺失")?,
            )
            .map_err(|_| "Antigravity 恢复快照不可解密")?;
            let previous: Value =
                serde_json::from_str(&plain).map_err(|_| "Antigravity 恢复快照无效")?;
            let mut original_gateway = previous
                .get("gateway")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or(json!({}));
            if let (Some(original), Some(current)) = (
                original_gateway.as_object_mut(),
                root.get("gateway").and_then(Value::as_object),
            ) {
                for (key, value) in current {
                    if !matches!(key.as_str(), "enabled" | "url" | "apiKey" | "wireProtocol")
                        && !original.contains_key(key)
                    {
                        original.insert(key.clone(), value.clone());
                    }
                }
            }
            for key in OWNED {
                let value = if *key == "gateway"
                    && original_gateway.as_object().is_some_and(|v| !v.is_empty())
                {
                    Some(&original_gateway)
                } else {
                    previous.get(*key)
                };
                write_field(&mut root, key, value);
            }
            tidy(&mut root);
            changed = true;
        } else if owned(&root) {
            return Err("Antigravity 缺少原配置快照，未猜测删除共享网关；请核对后手动恢复".into());
        }
        let backup = if changed {
            backup_and_write(
                &path,
                format!("{}\n", serde_json::to_string_pretty(&root)?).as_bytes(),
            )?
        } else {
            None
        };
        if changed
            && restore
                .and_then(|v| v.get("existed"))
                .and_then(Value::as_bool)
                == Some(false)
            && root.as_object().is_some_and(|o| o.is_empty())
        {
            remove_client_file(&path)?;
        }
        Ok(AIProviderImportCancelResult {
            ok: true,
            target: self.id().into(),
            status: if changed { "cancelled" } else { "not_imported" }.into(),
            changed,
            client_detected: self.status(options).client_detected,
            detail: "已恢复 Antigravity 注册前配置；重启 App 与 agy 生效".into(),
            backup_path: backup
                .map(|p| p.to_string_lossy().into())
                .unwrap_or_default(),
        })
    }
    fn managed_fields(&self, _: &Options) -> Option<ManagedFields> {
        read(&config_path()).ok().map(|v| fields(&v))
    }
    fn current_managed_fields(
        &self,
        _: &Options,
    ) -> Result<Option<ManagedFields>, ManagedFieldsError> {
        if !config_path().exists() {
            return Ok(None);
        }
        read(&config_path())
            .map(|v| Some(fields(&v)))
            .map_err(|_| ManagedFieldsError::Unparseable("Antigravity 配置不可读".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture {
        root: PathBuf,
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
        options: Options,
    }
    impl Fixture {
        fn new() -> Self {
            let root = env::temp_dir().join(format!(
                "himind-antigravity-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            let vars = [
                ("HIMIND_AGENT_HOME", root.join("agent")),
                ("HIMIND_ANTIGRAVITY_CONFIG", root.join("client/config.json")),
            ];
            let previous = vars.iter().map(|(k, _)| (*k, env::var_os(k))).collect();
            for (k, v) in vars {
                env::set_var(k, v);
            }
            let mut options = Options::from_env();
            options.state_path = root.join("state.json");
            Self {
                root,
                previous,
                options,
            }
        }
        fn write(&self, text: &str) {
            fs::create_dir_all(config_path().parent().unwrap()).unwrap();
            fs::write(config_path(), text).unwrap();
        }
        fn request(&self) -> AIProviderImportRequest {
            AIProviderImportRequest {
                target: "antigravity".into(),
                service: "custom:fixture".into(),
                replace: false,
            }
        }
        fn register(&self) -> AIProviderImportResult {
            let mut credential = AIClientCredential {
                access: serde_json::from_value(json!({})).unwrap(),
                api_key: "local-fixture-token".into(),
                model_metadata: BTreeMap::new(),
            };
            credential.access.base_url = "http://127.0.0.1:18181".into();
            credential.access.protocol = "openai-chat".into();
            credential.access.model = "fixture-a".into();
            credential.access.models = vec!["fixture-a".into(), "fixture-b".into()];
            let _override = set_gateway_override("custom:fixture", credential);
            super::super::import(&self.options, "", &self.request()).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            for (key, value) in &self.previous {
                match value {
                    Some(v) => env::set_var(key, v),
                    None => env::remove_var(key),
                }
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn antigravity_restore_preserves_user_config_and_encrypts_original_key() {
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        let original = json!({"gateway":{"enabled":true,"url":"https://previous.invalid","apiKey":"original-sensitive-key","wireProtocol":"genai","customHeaders":{"X-Cost":"old"}},"models":{"defaultModelId":"previous","list":[{"modelId":"previous"}],"listSource":"https://previous.invalid/models","other":true},"userSettings":{"theme":"dark"}});
        f.write(&original.to_string());
        let result = f.register();
        assert!(result.ok);
        assert_eq!(result.verification_status, FILE_VERIFIED);
        let current = read(&config_path()).unwrap();
        assert!(owned(&current));
        assert!(current.pointer("/gateway/customHeaders").is_none());
        assert!(current.pointer("/models/list").is_none());
        assert_eq!(current["userSettings"], original["userSettings"]);
        let binding = fs::read_to_string(import_bindings_path(&f.options)).unwrap();
        assert!(!binding.contains("original-sensitive-key"));
        assert!(!binding.contains("local-fixture-token"));
        let before = fs::read(config_path()).unwrap();
        f.register();
        assert_eq!(fs::read(config_path()).unwrap(), before);
        super::super::cancel(&f.options, "antigravity").unwrap();
        assert_eq!(read(&config_path()).unwrap(), original);
    }
    #[test]
    fn antigravity_cancel_restores_absence_and_preserves_later_unowned_settings() {
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        f.register();
        super::super::cancel(&f.options, "antigravity").unwrap();
        assert!(!config_path().exists());
        f.write("{}");
        f.register();
        let mut root = read(&config_path()).unwrap();
        root["later"] = json!(42);
        root["gateway"]["laterOption"] = json!(true);
        f.write(&root.to_string());
        super::super::cancel(&f.options, "antigravity").unwrap();
        let root = read(&config_path()).unwrap();
        assert_eq!(root["later"], 42);
        assert_eq!(root["gateway"]["laterOption"], true);
        assert!(root.pointer("/gateway/apiKey").is_none());
    }
    #[test]
    fn antigravity_conflicts_and_token_drift_fail_before_writing() {
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        f.register();
        let mut request = f.request();
        request.service = "custom:other".into();
        assert!(check_registration(&f.options, &request).is_err());
        let mut root = read(&config_path()).unwrap();
        root["gateway"]["apiKey"] = json!("later-token");
        f.write(&root.to_string());
        let before = fs::read(config_path()).unwrap();
        assert!(check_registration(&f.options, &f.request()).is_err());
        assert!(super::super::cancel(&f.options, "antigravity").is_err());
        assert_eq!(fs::read(config_path()).unwrap(), before);
        let plan = sync_plan(&f.options, "antigravity").unwrap();
        assert_eq!(plan.sync_state, SYNC_STATE_CONFLICT);
        assert!(!plan.detail.contains("later-token"));
    }
    #[test]
    fn antigravity_invalid_config_and_failed_transaction_leave_original_bytes() {
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        f.write("{bad-json");
        assert!(AntigravityAdapter.owned_snapshot(&f.options).is_none());
        assert!(AntigravityAdapter
            .current_managed_fields(&f.options)
            .is_err());
        assert_eq!(fs::read_to_string(config_path()).unwrap(), "{bad-json");
        f.write("{\"user\":true}");
        let original = fs::read(config_path()).unwrap();
        let outcome: Result<(), Box<dyn Error>> =
            client_transaction::run(&import_bindings_path(&f.options), || {
                backup_and_write(&config_path(), b"{\"changed\":true}")?;
                Err("fixture_failure".into())
            });
        assert!(outcome.is_err());
        assert_eq!(fs::read(config_path()).unwrap(), original);
    }
    #[test]
    fn antigravity_protocol_boundaries_and_default_retention() {
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        f.register();
        let mut root = read(&config_path()).unwrap();
        root["models"]["defaultModelId"] = json!("fixture-b");
        f.write(&root.to_string());
        assert!(
            check_registration(&f.options, &f.request()).is_ok(),
            "normal picker choice is not configuration drift"
        );
        f.register();
        assert_eq!(
            read(&config_path()).unwrap()["models"]["defaultModelId"],
            "fixture-b"
        );
        assert_eq!(
            gateway_proxy_protocol("antigravity", "openai-responses").unwrap(),
            "openai-chat"
        );
        assert!(gateway_proxy_protocol("antigravity", "anthropic").is_err());
        assert!(disable_gateway_binding(&f.options, "", "antigravity", true).is_err());
    }

    #[test]
    fn antigravity_rejects_direct_and_oversized_catalog_before_writing() {
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        f.write("{\"user\":true}");
        let original = fs::read(config_path()).unwrap();
        assert!(AntigravityAdapter
            .import(&f.options, "", "custom:fixture")
            .is_err());
        let mut credential = AIClientCredential {
            access: serde_json::from_value(json!({})).unwrap(),
            api_key: "fixture-local-token".into(),
            model_metadata: BTreeMap::new(),
        };
        credential.access.base_url = "http://127.0.0.1:18181".into();
        credential.access.protocol = "openai-chat".into();
        credential.access.model = "model-0".into();
        credential.access.models = (0..33).map(|i| format!("model-{i}")).collect();
        let _override = set_gateway_override("custom:fixture", credential);
        let error = AntigravityAdapter
            .import(&f.options, "", "custom:fixture")
            .unwrap_err();
        assert!(error.to_string().contains("32"));
        assert_eq!(fs::read(config_path()).unwrap(), original);
    }

    #[test]
    fn antigravity_recognizes_the_existing_gateway_localhost_address() {
        let root = json!({"gateway":{"enabled":true,"url":"http://localhost:18181","apiKey":"local-fixture","wireProtocol":"openai"},"models":{"listSource":"http://localhost:18181/v1/models?format=antigravity"}});
        assert!(owned(&root));
        let mut remote = root.clone();
        remote["gateway"]["url"] = json!("http://remote.invalid:18181");
        assert!(!owned(&remote));
    }

    #[test]
    fn antigravity_legacy_environment_override_and_catalog_drift_are_not_silent() {
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        f.register();
        let previous = env::var_os("GOOGLE_GEMINI_BASE_URL");
        env::set_var("GOOGLE_GEMINI_BASE_URL", "https://override.invalid");
        let rejected = blockers().is_err();
        match previous {
            Some(v) => env::set_var("GOOGLE_GEMINI_BASE_URL", v),
            None => env::remove_var("GOOGLE_GEMINI_BASE_URL"),
        };
        assert!(rejected);
        let mut root = read(&config_path()).unwrap();
        root["models"]["list"] = json!([{"modelId":"external"}]);
        f.write(&root.to_string());
        let original = fs::read(config_path()).unwrap();
        assert!(super::super::cancel(&f.options, "antigravity").is_err());
        assert_eq!(fs::read(config_path()).unwrap(), original);
    }

    #[test]
    fn antigravity_restore_distinguishes_explicit_null_from_absent_fields() {
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        let original = json!({"gateway":null,"models":{"defaultModelId":null,"list":null,"listSource":null},"plugins":[]});
        f.write(&original.to_string());
        f.register();
        super::super::cancel(&f.options, "antigravity").unwrap();
        assert_eq!(read(&config_path()).unwrap(), original);
    }

    #[test]
    fn antigravity_profile_sync_requires_drift_consent_and_restores_original() {
        use crate::app::inference_gateway as gateway;
        let _lock = crate::store::paths::test_env_lock();
        let f = Fixture::new();
        crate::store::ai_services::upsert(serde_json::from_value(json!({"id":"fixture","display_name":"Fixture","base_url":"http://127.0.0.1:9/v1","protocol":"openai-chat","model":"fixture-a","models":["fixture-a","fixture-b"],"api_key":"synthetic-upstream-key"})).unwrap()).unwrap();
        let profile=crate::store::gateway_profiles::save(serde_json::from_value(json!({"id":"fixture","name":"Fixture","entry_protocol":"openai-chat","default_model":"fixture/fixture-a","routes":[{"service_id":"fixture","upstream_model":"fixture-a","exposed_model":"fixture/fixture-a"},{"service_id":"fixture","upstream_model":"fixture-b","exposed_model":"fixture/fixture-b"}]})).unwrap()).unwrap();
        gateway::stop();
        struct Stop;
        impl Drop for Stop {
            fn drop(&mut self) {
                gateway::stop();
            }
        }
        let _stop = Stop;
        let opts = f.options.clone();
        gateway::ensure_started(Some(0), Box::new(move || gateway_bindings(&opts)), false).unwrap();
        gateway::set_configured_port(&f.options.state_path, gateway::port().unwrap()).unwrap();
        let original = json!({"gateway":{"url":"https://previous.invalid","apiKey":"previous-secret"},"sidecars":["keep"]});
        f.write(&original.to_string());
        enable_gateway_profile_binding(
            &f.options,
            "",
            "antigravity",
            &profile.id,
            Some("custom:fixture"),
        )
        .unwrap();
        let mut root = read(&config_path()).unwrap();
        root["models"]["defaultModelId"] = json!("fixture/fixture-b");
        f.write(&root.to_string());
        assert_ne!(
            sync_plan(&f.options, "antigravity").unwrap().sync_state,
            SYNC_STATE_CONFLICT
        );
        let token = root["gateway"]["apiKey"].clone();
        root["gateway"]["apiKey"] = json!("external-token");
        f.write(&root.to_string());
        let before = fs::read(config_path()).unwrap();
        let plan = sync_plan(&f.options, "antigravity").unwrap();
        assert_eq!(plan.sync_state, SYNC_STATE_CONFLICT);
        assert!(sync_binding(&f.options, "", "antigravity", Some(&plan.desired_revision)).is_err());
        assert_eq!(fs::read(config_path()).unwrap(), before);
        sync_binding_with_drift_consent(
            &f.options,
            "",
            "antigravity",
            Some(&plan.desired_revision),
            true,
        )
        .unwrap();
        let root = read(&config_path()).unwrap();
        assert_eq!(root["gateway"]["apiKey"], token);
        assert_eq!(root["models"]["defaultModelId"], "fixture/fixture-b");
        assert_eq!(AntigravityAdapter.status(&f.options).models.len(), 2);
        super::super::cancel(&f.options, "antigravity").unwrap();
        assert_eq!(read(&config_path()).unwrap(), original);
    }

    /// Opt-in real provider probe. This deliberately does not impersonate the App.
    #[test]
    #[ignore = "requires an explicitly selected encrypted service copy and live model"]
    fn antigravity_live_gateway_routes_existing_service() {
        use crate::app::inference_gateway as gateway;
        use crate::store::gateway_profiles::{GatewayModelRouteInput, GatewayProfileInput};
        let _lock = crate::store::paths::test_env_lock();
        let source = PathBuf::from(
            env::var_os("HIMIND_ANTIGRAVITY_LIVE_SERVICE_FILE")
                .expect("explicit service copy required"),
        );
        let id =
            env::var("HIMIND_ANTIGRAVITY_LIVE_SERVICE_ID").expect("explicit service id required");
        let model = env::var("HIMIND_ANTIGRAVITY_LIVE_MODEL").expect("explicit model required");
        let evidence = PathBuf::from(
            env::var_os("HIMIND_ANTIGRAVITY_LIVE_EVIDENCE")
                .expect("explicit evidence path required"),
        );
        fs::create_dir_all(&evidence).unwrap();
        let original_source = fs::read(&source).unwrap();
        let f = Fixture::new();
        fs::create_dir_all(crate::store::paths::agent_home()).unwrap();
        fs::write(
            crate::store::paths::agent_home().join("ai-services.json"),
            &original_source,
        )
        .unwrap();
        let service = crate::store::ai_services::list()
            .unwrap()
            .into_iter()
            .find(|s| s.id == id)
            .expect("selected service exists");
        assert!(
            service.models.contains(&model) || service.model == model,
            "live model must be in existing allowlist"
        );
        let alias = format!("{id}/{model}");
        let profile = crate::store::gateway_profiles::save(GatewayProfileInput {
            expected_revision: String::new(),
            id: "antigravity-acceptance".into(),
            name: "Antigravity isolated acceptance".into(),
            entry_protocol: "openai-chat".into(),
            entry_protocols: vec!["openai-chat".into()],
            default_model: alias.clone(),
            enabled: true,
            routes: vec![GatewayModelRouteInput {
                exposed_model: alias.clone(),
                service_id: id.clone(),
                upstream_model: model.clone(),
                enabled: true,
            }],
        })
        .unwrap();
        gateway::stop();
        struct Stop;
        impl Drop for Stop {
            fn drop(&mut self) {
                gateway::stop();
            }
        }
        let _stop = Stop;
        let resolver_options = f.options.clone();
        gateway::ensure_started(
            Some(0),
            Box::new(move || gateway_bindings(&resolver_options)),
            false,
        )
        .unwrap();
        let original = json!({"models":{"defaultModelId":"previous-model"},"userSettings":{"fixture":"preserve"}});
        f.write(&original.to_string());
        let result = enable_gateway_profile_binding(
            &f.options,
            "",
            "antigravity",
            &profile.id,
            Some(&format!("custom:{id}")),
        )
        .unwrap();
        assert!(result.ok);
        assert_eq!(result.verification_status, FILE_VERIFIED);
        let config = read(&config_path()).unwrap();
        assert!(owned(&config));
        assert_eq!(config["models"]["defaultModelId"], alias);
        let url = gateway::url().unwrap();
        let token = config["gateway"]["apiKey"].as_str().unwrap();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap();
        let catalog: Value = client
            .get(format!("{url}/v1/models?format=antigravity"))
            .bearer_auth(token)
            .send()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(catalog["list"][0]["modelId"], alias);
        assert_eq!(catalog["data"].as_array().unwrap().len(), 1);
        fs::write(
            evidence.join("models.json"),
            serde_json::to_vec_pretty(&catalog).unwrap(),
        )
        .unwrap();
        let routes = gateway_bindings(&f.options).unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].service, format!("custom:{id}"));
        assert_eq!(routes[0].upstream_model, model);
        let denied = client
            .post(format!("{url}/v1/chat/completions"))
            .bearer_auth(token)
            .json(
                &json!({"model":"not-in-allowlist","messages":[{"role":"user","content":"Hello"}]}),
            )
            .send()
            .unwrap();
        assert!(!denied.status().is_success());
        let response=client.post(format!("{url}/v1/chat/completions")).bearer_auth(token).header("user-agent","HiMind-acceptance/antigravity-gateway-probe").json(&json!({"model":alias,"messages":[{"role":"user","content":"Reply with exactly HIMIND_GATEWAY_OK. Do not use tools."}],"stream":true,"reasoning_effort":"low"})).send().unwrap();
        let status = response.status();
        let raw = response.text().unwrap();
        fs::write(evidence.join("response.sse.txt"), &raw).unwrap();
        assert!(
            status.is_success(),
            "upstream gateway status {status}; safe evidence saved"
        );
        let content = raw
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|v| {
                v.pointer("/choices/0/delta/content")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect::<String>();
        assert!(
            content.contains("HIMIND_GATEWAY_OK"),
            "readable expected reply missing; safe evidence saved"
        );
        assert!(raw.contains("[DONE]"));
        super::super::cancel(&f.options, "antigravity").unwrap();
        assert_eq!(read(&config_path()).unwrap(), original);
        let revoked = client
            .get(format!("{url}/v1/models"))
            .bearer_auth(token)
            .send()
            .unwrap();
        assert_eq!(revoked.status().as_u16(), 401);
        assert_eq!(fs::read(&source).unwrap(), original_source);
        fs::write(evidence.join("result.json"),serde_json::to_vec_pretty(&json!({"kind":"gateway_probe_not_app_acceptance","service_id":id,"upstream_model":model,"selected_alias":alias,"entry_protocol":"openai-chat","upstream_protocol":routes[0].protocol,"config_read_back":true,"stream_readable":true,"done_marker":true,"unknown_model_rejected":true,"revoke_status":401,"original_config_restored":true,"encrypted_source_unchanged":true})).unwrap()).unwrap();
    }
}
