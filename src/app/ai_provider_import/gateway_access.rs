//! A grant changes only gateway policy; never a native client's configuration.
use super::{bindings_store, gateway_bindings, import_bindings_path, BINDING_MODE_GATEWAY};
use crate::app::inference_gateway::access_policy;
use crate::Options;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayLegacyCompatibilityInput {
    pub target: String,
    pub enabled: bool,
    pub expected_policy_revision: String,
    pub expected_bindings_revision: String,
    pub expected_route_scope: Option<String>,
}

pub(crate) fn set_gateway_legacy_compatibility(
    options: &Options,
    input: &GatewayLegacyCompatibilityInput,
) -> Result<(), String> {
    let _registry =
        crate::store::ai_registry::lock().map_err(|_| "AI 服务注册锁不可用，未更改安全设置。")?;
    if super::adapter_for(&input.target).is_none() {
        return Err("不支持的 AI 客户端，未更改安全设置。".into());
    }
    let snapshot =
        bindings_store::read(&import_bindings_path(options)).map_err(|e| e.to_string())?;
    if snapshot.revision != input.expected_bindings_revision {
        return Err(
            "客户端绑定已变化，请刷新后再更改安全设置（gateway_binding_revision_conflict）。"
                .into(),
        );
    }
    let grant = if input.enabled {
        snapshot
            .bindings
            .clients
            .get(&input.target)
            .filter(|binding| binding.mode == BINDING_MODE_GATEWAY && binding.gateway.is_some())
            .ok_or("该客户端没有有效网关绑定，不能启用旧客户端兼容。")?;
        let routes = gateway_bindings(options)?;
        let scope = access_policy::scope(&routes, &input.target)
            .ok_or("该客户端没有可用网关路由，不能启用旧客户端兼容。")?;
        if input.expected_route_scope.as_deref() != Some(scope.as_str()) {
            return Err(
                "网关路由已变化，请刷新后再更改安全设置（gateway_route_revision_conflict）。"
                    .into(),
            );
        }
        Some(scope)
    } else {
        None
    };
    access_policy::set_legacy_scope(
        &options.state_path,
        &input.target,
        grant.as_deref(),
        &input.expected_policy_revision,
    )
}

#[derive(serde::Serialize)]
pub(crate) struct GatewayLegacyCompatibilityStatus {
    pub available: bool,
    pub policy_revision: Option<String>,
    pub bindings_revision: Option<String>,
    pub clients: Option<Vec<GatewayLegacyClientStatus>>,
    pub error: String,
}

#[derive(serde::Serialize)]
pub(crate) struct GatewayLegacyClientStatus {
    pub target: String,
    pub display_name: String,
    pub enabled: bool,
    pub granted: bool,
    pub can_enable: bool,
    pub route_scope: Option<String>,
    pub models: Vec<String>,
}

/// Revisions and effective grants are observed under one registry lease.
/// Only the current route fingerprint is exposed for stale-action protection;
/// no credential, persisted old grant or native client configuration is returned.
pub(crate) fn gateway_legacy_compatibility_status(
    options: &Options,
) -> GatewayLegacyCompatibilityStatus {
    let read = || -> Result<GatewayLegacyCompatibilityStatus, String> {
        let _registry = crate::store::ai_registry::lock()
            .map_err(|_| "AI 服务注册锁不可用，安全设置状态未知。")?;
        let snapshot =
            bindings_store::read(&import_bindings_path(options)).map_err(|e| e.to_string())?;
        let policy = access_policy::read(&options.state_path)?;
        let routes = gateway_bindings(options)?;
        let mut targets = snapshot
            .bindings
            .clients
            .iter()
            .filter(|(_, binding)| {
                binding.mode == BINDING_MODE_GATEWAY || binding.gateway.is_some()
            })
            .map(|(client, _)| client.clone())
            .collect::<std::collections::BTreeSet<_>>();
        targets.extend(policy.legacy_clients());
        let clients = targets
            .into_iter()
            .filter_map(|target| {
                let adapter = super::adapter_for(&target)?;
                let selected = routes
                    .iter()
                    .filter(|route| route.client == target)
                    .collect::<Vec<_>>();
                let can_enable = !selected.is_empty()
                    && snapshot
                        .bindings
                        .clients
                        .get(&target)
                        .is_some_and(|binding| {
                            binding.mode == BINDING_MODE_GATEWAY && binding.gateway.is_some()
                        });
                let enabled =
                    can_enable && selected.iter().all(|route| route.allow_legacy_tokenless);
                let granted = policy.has_legacy_grant(&target);
                let route_scope = access_policy::scope(&routes, &target);
                let mut models = selected
                    .iter()
                    .map(|route| route.exposed_model.clone())
                    .collect::<Vec<_>>();
                models.sort();
                models.dedup();
                Some(GatewayLegacyClientStatus {
                    target,
                    display_name: adapter.display_name().into(),
                    enabled,
                    granted,
                    can_enable,
                    route_scope,
                    models,
                })
            })
            .collect();
        Ok(GatewayLegacyCompatibilityStatus {
            available: true,
            policy_revision: Some(policy.revision),
            bindings_revision: Some(snapshot.revision),
            clients: Some(clients),
            error: String::new(),
        })
    };
    read().unwrap_or_else(|error| GatewayLegacyCompatibilityStatus {
        available: false,
        policy_revision: None,
        bindings_revision: None,
        clients: None,
        error,
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::{
        load_import_bindings, save_import_bindings, AIProviderGatewayBinding,
        AIProviderImportBinding, AIProviderImportBindings,
    };
    use super::*;
    use crate::app::inference_gateway as gateway;
    use std::{env, fs, path::PathBuf};

    struct Fixture {
        root: PathBuf,
        options: Options,
        prior_home: Option<std::ffi::OsString>,
        _env: std::sync::MutexGuard<'static, ()>,
    }
    impl Fixture {
        fn new() -> Self {
            let guard = crate::store::paths::test_env_lock();
            let root = env::temp_dir().join(format!(
                "gateway-legacy-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            let prior_home = env::var_os("HIMIND_AGENT_HOME");
            env::set_var("HIMIND_AGENT_HOME", root.join("agent"));
            let mut options = Options::from_env();
            options.state_path = root.join("state.json");
            let mut bindings = AIProviderImportBindings::default();
            for (client, model) in [("codex", "model-a"), ("opencode", "model-b")] {
                bindings.clients.insert(
                    client.into(),
                    AIProviderImportBinding {
                        service: "custom:legacy-fixture".into(),
                        mode: BINDING_MODE_GATEWAY.into(),
                        gateway: Some(AIProviderGatewayBinding {
                            token_protected:
                                crate::store::credentials::protect_secret_for_current_user(
                                    &format!("local-token-{client}"),
                                )
                                .unwrap(),
                            api_key_protected:
                                crate::store::credentials::protect_secret_for_current_user(
                                    "upstream-fixture-key",
                                )
                                .unwrap(),
                            base_url: "http://127.0.0.1:1/v1".into(),
                            protocol: "openai-chat".into(),
                            models: vec![model.into()],
                            default_model: model.into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                );
            }
            save_import_bindings(&options, &bindings).unwrap();
            fs::write(
                root.join("native-client-config"),
                b"private-client-fixture-untouched",
            )
            .unwrap();
            Self {
                root,
                options,
                prior_home,
                _env: guard,
            }
        }
        fn input(&self, target: &str, enabled: bool) -> GatewayLegacyCompatibilityInput {
            let _registry = crate::store::ai_registry::lock().unwrap();
            GatewayLegacyCompatibilityInput {
                target: target.into(),
                enabled,
                expected_route_scope: gateway_bindings(&self.options)
                    .ok()
                    .and_then(|routes| access_policy::scope(&routes, target)),
                expected_policy_revision: access_policy::read(&self.options.state_path)
                    .unwrap()
                    .revision,
                expected_bindings_revision: bindings_store::read(&import_bindings_path(
                    &self.options,
                ))
                .unwrap()
                .revision,
            }
        }
        fn set(&self, target: &str, enabled: bool) {
            set_gateway_legacy_compatibility(&self.options, &self.input(target, enabled)).unwrap();
        }
        fn enabled(&self, target: &str) -> bool {
            let routes = gateway_bindings(&self.options).unwrap();
            let selected = routes
                .iter()
                .filter(|route| route.client == target)
                .collect::<Vec<_>>();
            !selected.is_empty() && selected.iter().all(|route| route.allow_legacy_tokenless)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(value) = &self.prior_home {
                env::set_var("HIMIND_AGENT_HOME", value);
            } else {
                env::remove_var("HIMIND_AGENT_HOME");
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn compatibility_is_explicit_revocable_and_bound_to_current_token_and_routes() {
        let f = Fixture::new();
        let before = fs::read(import_bindings_path(&f.options)).unwrap();
        assert!(!f.enabled("codex"));
        assert!(!f.enabled("opencode"));
        f.set("codex", true);
        assert!(f.enabled("codex"));
        assert!(!f.enabled("opencode"));
        assert_eq!(fs::read(import_bindings_path(&f.options)).unwrap(), before);
        let policy = fs::read_to_string(f.root.join("gateway.json")).unwrap();
        assert!(!policy.contains("local-token") && !policy.contains("upstream-fixture-key"));
        gateway::set_configured_port(&f.options.state_path, 19250).unwrap();
        assert!(f.enabled("codex"));
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings
            .clients
            .get_mut("codex")
            .unwrap()
            .gateway
            .as_mut()
            .unwrap()
            .token_protected =
            crate::store::credentials::protect_secret_for_current_user("new-local-token").unwrap();
        save_import_bindings(&f.options, &bindings).unwrap();
        assert!(!f.enabled("codex"));
        f.set("codex", true);
        assert!(f.enabled("codex"));
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings
            .clients
            .get_mut("codex")
            .unwrap()
            .gateway
            .as_mut()
            .unwrap()
            .models
            .push("new-model".into());
        save_import_bindings(&f.options, &bindings).unwrap();
        assert!(!f.enabled("codex"));
        f.set("codex", true);
        f.set("codex", false);
        assert!(!f.enabled("codex"));
        assert_eq!(
            fs::read(f.root.join("native-client-config")).unwrap(),
            b"private-client-fixture-untouched"
        );
    }

    #[test]
    fn stale_ui_binding_or_policy_revision_cannot_grant_a_different_binding_or_lose_update() {
        let f = Fixture::new();
        let stale = f.input("codex", true);
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings.clients.get_mut("codex").unwrap().updated_at = "changed-by-other-writer".into();
        save_import_bindings(&f.options, &bindings).unwrap();
        assert!(set_gateway_legacy_compatibility(&f.options, &stale)
            .unwrap_err()
            .contains("binding_revision_conflict"));
        assert!(!f.root.join("gateway.json").exists());
        let stale = f.input("opencode", true);
        f.set("codex", true);
        let bytes = fs::read(f.root.join("gateway.json")).unwrap();
        assert!(set_gateway_legacy_compatibility(&f.options, &stale)
            .unwrap_err()
            .contains("policy_revision_conflict"));
        assert_eq!(fs::read(f.root.join("gateway.json")).unwrap(), bytes);
        assert!(f.enabled("codex"));
        assert!(!f.enabled("opencode"));
        f.set("opencode", true);
        assert!(f.enabled("codex") && f.enabled("opencode"));
    }

    #[test]
    fn unreadable_binding_or_policy_and_unresolvable_routes_never_enable_compatibility() {
        let f = Fixture::new();
        let input = f.input("codex", true);
        fs::write(f.root.join("gateway.json"), b"private-corrupt-policy").unwrap();
        assert!(set_gateway_legacy_compatibility(&f.options, &input).is_err());
        assert!(gateway_bindings(&f.options).is_err());
        assert_eq!(
            fs::read(f.root.join("gateway.json")).unwrap(),
            b"private-corrupt-policy"
        );
        fs::write(f.root.join("gateway.json"), b"{}").unwrap();
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings
            .clients
            .get_mut("codex")
            .unwrap()
            .gateway
            .as_mut()
            .unwrap()
            .token_protected = "unreadable-dpapi-fixture".into();
        save_import_bindings(&f.options, &bindings).unwrap();
        assert!(set_gateway_legacy_compatibility(&f.options, &f.input("codex", true)).is_err());
        let input = f.input("opencode", true);
        let before = fs::read(f.root.join("gateway.json")).unwrap();
        fs::write(
            import_bindings_path(&f.options),
            br#"{"clients":{},"schema_version":999}"#,
        )
        .unwrap();
        assert!(set_gateway_legacy_compatibility(&f.options, &input).is_err());
        assert_eq!(fs::read(f.root.join("gateway.json")).unwrap(), before);
    }

    #[test]
    fn actual_gateway_observes_enable_revoke_and_restart_without_touching_native_configuration() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc,
        };
        use std::time::{Duration, Instant};
        let f = Fixture::new();
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        upstream.set_nonblocking(true).unwrap();
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings
            .clients
            .get_mut("codex")
            .unwrap()
            .gateway
            .as_mut()
            .unwrap()
            .base_url = format!("http://{}", upstream.local_addr().unwrap());
        save_import_bindings(&f.options, &bindings).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stop);
        let hits = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&hits);
        let worker = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(8);
            while !done.load(Ordering::Acquire) && Instant::now() < until {
                match upstream.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        observed.fetch_add(1, Ordering::SeqCst);
                        stream
                            .set_read_timeout(Some(Duration::from_secs(1)))
                            .unwrap();
                        let mut bytes = Vec::new();
                        let mut chunk = [0u8; 4096];
                        while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                            let n = stream.read(&mut chunk).unwrap();
                            if n == 0 {
                                break;
                            }
                            bytes.extend_from_slice(&chunk[..n]);
                        }
                        let header_end =
                            bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                        let header = std::str::from_utf8(&bytes[..header_end]).unwrap();
                        let content_length: usize = header
                            .lines()
                            .filter_map(|line| line.split_once(':'))
                            .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                            .map(|(_, value)| value.trim().parse().unwrap())
                            .unwrap_or(0);
                        while bytes.len() < header_end + content_length {
                            let n = stream.read(&mut chunk).unwrap();
                            assert!(n > 0);
                            bytes.extend_from_slice(&chunk[..n]);
                        }
                        let response = r#"{"id":"fixture-chat","model":"model-a","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
                        write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response}", response.len()).unwrap();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        let start = || {
            let options = f.options.clone();
            gateway::InferenceGateway::start(
                Some(0),
                Box::new(move || gateway_bindings(&options)),
                false,
            )
            .unwrap()
        };
        fn request(port: u16, auth: &str, origin: &str) -> String {
            let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let body = r#"{"model":"model-a","messages":[{"role":"user","content":"hi"}]}"#;
            write!(client, "POST /v1/chat/completions HTTP/1.1\r\nhost: localhost:{port}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{auth}{origin}\r\n{body}", body.len()).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            response
        }
        let mut listener = start();
        assert!(request(listener.port(), "", "").starts_with("HTTP/1.1 401"));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        f.set("codex", true);
        assert!(request(listener.port(), "", "").starts_with("HTTP/1.1 200"));
        assert!(request(
            listener.port(),
            "authorization: Bearer local-token-codex\r\n",
            ""
        )
        .starts_with("HTTP/1.1 200"));
        let count = hits.load(Ordering::SeqCst);
        assert_eq!(count, 2);
        let origin = format!("origin: http://localhost:{}\r\n", listener.port());
        assert!(request(listener.port(), "", &origin).starts_with("HTTP/1.1 401"));
        f.set("codex", false);
        assert!(request(listener.port(), "", "").starts_with("HTTP/1.1 401"));
        assert_eq!(hits.load(Ordering::SeqCst), count);
        f.set("codex", true);
        listener.stop();
        listener = start();
        assert!(request(listener.port(), "", "").starts_with("HTTP/1.1 200"));
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        listener.stop();
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
        assert_eq!(
            fs::read(f.root.join("native-client-config")).unwrap(),
            b"private-client-fixture-untouched"
        );
    }
    #[test]
    fn security_status_is_default_off_coherent_and_never_serializes_credentials() {
        let f = Fixture::new();
        let snapshot = gateway_legacy_compatibility_status(&f.options);
        assert!(snapshot.available);
        let rows = snapshot.clients.as_ref().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|row| !row.enabled && !row.granted && row.can_enable));
        let json = serde_json::to_string(&snapshot).unwrap();
        for secret in [
            "local-token",
            "upstream-fixture-key",
            "token_protected",
            "api_key_protected",
        ] {
            assert!(!json.contains(secret));
        }
        let input = GatewayLegacyCompatibilityInput {
            target: "codex".into(),
            enabled: true,
            expected_route_scope: rows
                .iter()
                .find(|row| row.target == "codex")
                .unwrap()
                .route_scope
                .clone(),
            expected_policy_revision: snapshot.policy_revision.unwrap(),
            expected_bindings_revision: snapshot.bindings_revision.unwrap(),
        };
        set_gateway_legacy_compatibility(&f.options, &input).unwrap();
        let enabled = gateway_legacy_compatibility_status(&f.options);
        let row = enabled
            .clients
            .as_ref()
            .unwrap()
            .iter()
            .find(|row| row.target == "codex")
            .unwrap();
        assert!(row.enabled && row.granted && row.can_enable);
        assert_eq!(row.models, vec!["model-a"]);
        assert_eq!(
            enabled.bindings_revision.as_ref().unwrap(),
            &input.expected_bindings_revision
        );
        assert_ne!(
            enabled.policy_revision.as_ref().unwrap(),
            &input.expected_policy_revision
        );
    }

    #[test]
    fn invalidated_grant_remains_visible_and_can_be_revoked_without_a_usable_route() {
        let f = Fixture::new();
        f.set("codex", true);
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings
            .clients
            .get_mut("codex")
            .unwrap()
            .gateway
            .as_mut()
            .unwrap()
            .token_protected = "unreadable-dpapi-fixture".into();
        save_import_bindings(&f.options, &bindings).unwrap();
        let snapshot = gateway_legacy_compatibility_status(&f.options);
        let row = snapshot
            .clients
            .as_ref()
            .unwrap()
            .iter()
            .find(|row| row.target == "codex")
            .unwrap();
        assert!(!row.enabled && row.granted && !row.can_enable);
        f.set("codex", false);
        let snapshot = gateway_legacy_compatibility_status(&f.options);
        assert!(
            !snapshot
                .clients
                .as_ref()
                .unwrap()
                .iter()
                .find(|row| row.target == "codex")
                .unwrap()
                .granted
        );
        f.set("opencode", true);
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings.clients.remove("opencode");
        save_import_bindings(&f.options, &bindings).unwrap();
        let snapshot = gateway_legacy_compatibility_status(&f.options);
        let row = snapshot
            .clients
            .as_ref()
            .unwrap()
            .iter()
            .find(|row| row.target == "opencode")
            .unwrap();
        assert!(!row.enabled && row.granted && !row.can_enable);
        f.set("opencode", false);
        assert!(!gateway_legacy_compatibility_status(&f.options)
            .clients
            .unwrap()
            .iter()
            .any(|row| row.target == "opencode"));
    }

    #[test]
    fn unreadable_security_status_is_unknown_not_confirmed_disabled_or_empty() {
        let f = Fixture::new();
        f.set("codex", true);
        fs::write(
            f.root.join("gateway.json"),
            b"private-invalid-security-fixture",
        )
        .unwrap();
        let status = gateway_legacy_compatibility_status(&f.options);
        assert!(!status.available);
        assert!(status.clients.is_none());
        assert!(status.policy_revision.is_none() && status.bindings_revision.is_none());
        assert!(!status.error.contains("private-invalid-security-fixture"));
        assert!(status.error.contains("gateway_policy"));
        assert_eq!(
            fs::read(f.root.join("gateway.json")).unwrap(),
            b"private-invalid-security-fixture"
        );
    }

    #[test]
    fn even_current_storage_revisions_cannot_authorize_an_unobserved_route_scope() {
        let f = Fixture::new();
        let old = f.input("codex", true);
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings
            .clients
            .get_mut("codex")
            .unwrap()
            .gateway
            .as_mut()
            .unwrap()
            .models
            .push("unobserved-model".into());
        save_import_bindings(&f.options, &bindings).unwrap();
        let mut current = f.input("codex", true);
        current.expected_route_scope = old.expected_route_scope;
        assert!(set_gateway_legacy_compatibility(&f.options, &current)
            .unwrap_err()
            .contains("route_revision_conflict"));
        assert!(!f.root.join("gateway.json").exists());
        let mut missing = f.input("codex", true);
        missing.expected_route_scope = None;
        assert!(set_gateway_legacy_compatibility(&f.options, &missing)
            .unwrap_err()
            .contains("route_revision_conflict"));
        f.set("codex", true);
        assert!(f.enabled("codex"));
    }

    #[test]
    fn real_profile_and_service_updates_require_fresh_scope_without_changing_raw_bindings() {
        use crate::store::{ai_services, gateway_profiles};
        let f = Fixture::new();
        let mut service: ai_services::CustomAIServiceInput = serde_json::from_value(serde_json::json!({
            "id":"scope-service", "display_name":"Scope fixture", "base_url":"http://127.0.0.1:1/v1",
            "protocol":"openai-chat", "model":"model-a", "models":["model-a","model-b"], "api_key":"scope-fixture-key"
        })).unwrap();
        ai_services::upsert(service.clone()).unwrap();
        let mut input: gateway_profiles::GatewayProfileInput = serde_json::from_value(serde_json::json!({
            "id":"scope-profile", "name":"Scope fixture", "entry_protocol":"openai-chat", "default_model":"fixture/stable",
            "routes":[{"exposed_model":"fixture/stable","service_id":"scope-service","upstream_model":"model-a"}]
        })).unwrap();
        let profile = gateway_profiles::save(input.clone()).unwrap();
        let mut bindings = load_import_bindings(&f.options).unwrap();
        bindings
            .clients
            .get_mut("codex")
            .unwrap()
            .gateway
            .as_mut()
            .unwrap()
            .profile_id = profile.id.clone();
        save_import_bindings(&f.options, &bindings).unwrap();
        let before = fs::read(import_bindings_path(&f.options)).unwrap();
        let stale = f.input("codex", true);
        input.expected_revision = profile.revision;
        input.routes[0].upstream_model = "model-b".into();
        gateway_profiles::save(input).unwrap();
        assert_eq!(fs::read(import_bindings_path(&f.options)).unwrap(), before);
        let fresh = f.input("codex", true);
        assert_eq!(
            fresh.expected_bindings_revision,
            stale.expected_bindings_revision
        );
        assert_eq!(
            fresh.expected_policy_revision,
            stale.expected_policy_revision
        );
        assert_ne!(fresh.expected_route_scope, stale.expected_route_scope);
        assert!(set_gateway_legacy_compatibility(&f.options, &stale)
            .unwrap_err()
            .contains("route_revision_conflict"));
        assert!(!f.root.join("gateway.json").exists());
        f.set("codex", true);
        assert!(f.enabled("codex"));
        let stale = f.input("codex", true);
        service.base_url = "http://127.0.0.1:2/v1".into();
        ai_services::upsert(service).unwrap();
        assert_eq!(fs::read(import_bindings_path(&f.options)).unwrap(), before);
        assert_eq!(
            f.input("codex", true).expected_bindings_revision,
            stale.expected_bindings_revision
        );
        assert!(!f.enabled("codex"));
        assert!(set_gateway_legacy_compatibility(&f.options, &stale)
            .unwrap_err()
            .contains("route_revision_conflict"));
        f.set("codex", false);
        assert!(!f.enabled("codex"));
    }
}
