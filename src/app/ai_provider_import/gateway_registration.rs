//! Gateway lifecycle decisions use raw registrations, never decrypted routes.
//! Lock order is registry -> gateway state; resolution happens only on requests.
use super::{load_import_bindings, BINDING_MODE_GATEWAY};
use crate::app::inference_gateway as gateway;
use crate::Options;

struct Registration {
    occupied: bool,
    port: Option<u16>,
    legacy_port: bool,
}

fn registrations(options: &Options) -> Result<Registration, String> {
    let bindings = load_import_bindings(options).map_err(|error| error.to_string())?;
    let mut result = Registration {
        occupied: false,
        port: None,
        legacy_port: false,
    };
    for binding in bindings.clients.values() {
        if binding.mode != BINDING_MODE_GATEWAY && binding.gateway.is_none() {
            continue;
        }
        result.occupied = true;
        let Some(raw) = &binding.gateway else {
            result.legacy_port = true;
            continue;
        };
        let endpoint = raw.gateway_endpoint.trim();
        if endpoint.is_empty() {
            // Legacy records still reserve the configured port.
            result.legacy_port = true;
            continue;
        }
        let parsed =
            url::Url::parse(endpoint).map_err(|_| "网关绑定的本机地址无效，未更改监听端口。")?;
        let local = match parsed.host() {
            Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        let port = parsed.port_or_known_default().filter(|port| *port != 0);
        if !local
            || parsed.scheme() != "http"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !matches!(parsed.path(), "/" | "/v1" | "/v1/")
        {
            return Err("网关绑定的本机地址无效，未更改监听端口。".into());
        }
        let port = port.ok_or("网关绑定的本机端口无效，未更改监听端口。")?;
        if result.port.is_some_and(|previous| previous != port) {
            return Err("网关绑定指向不同端口，请先核对客户端配置；未更改监听端口。".into());
        }
        result.port = Some(port);
    }
    Ok(result)
}

fn start_locked(options: &Options, restart: bool, explicit_port: bool) -> Result<(), String> {
    let raw = registrations(options)?;
    let environment = gateway::environment_port();
    let configured = gateway::configured_port(&options.state_path);
    if raw.legacy_port && raw.port.is_some_and(|port| port != configured) {
        return Err("旧绑定与已记录的网关端口不一致，请先核对客户端配置；未更改监听端口。".into());
    }
    if raw
        .port
        .zip(environment)
        .is_some_and(|(registered, configured)| registered != configured)
    {
        return Err("网关环境端口与已有绑定冲突，请先核对配置；未重启监听。".into());
    }
    let preferred = raw.port.unwrap_or(configured);
    let strict = raw.occupied || environment.is_some() || explicit_port;
    if !restart && strict && gateway::port().is_some_and(|port| port != preferred) {
        return Err("当前网关端口与已有绑定或指定端口不一致，请核对后重启。".into());
    }
    if raw.port.is_some() && environment.is_none() && preferred != configured {
        // Existing client endpoints are authoritative, including a previous
        // fallback that older builds did not persist.
        gateway::set_configured_port(&options.state_path, preferred)?;
    }
    let resolver_options = options.clone();
    let resolver = Box::new(move || super::gateway_bindings(&resolver_options));
    if restart {
        gateway::restart(Some(preferred), resolver, strict)?;
    } else {
        gateway::ensure_started(Some(preferred), resolver, strict)?;
    }
    let actual = gateway::port().ok_or("本机推理网关未启动")?;
    if !raw.occupied && actual != configured {
        // Publish a stable port before a concurrent process may register its
        // first client. The registry lease covers selection and persistence.
        if let Err(error) = gateway::set_configured_port(&options.state_path, actual) {
            gateway::stop();
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn start_registered_gateway(options: &Options, restart: bool) -> Result<(), String> {
    let result = (|| {
        let _registry = crate::store::ai_registry::lock().map_err(|error| error.to_string())?;
        start_locked(options, restart, false)
    })();
    if let Err(error) = &result {
        gateway::report_start_failure(error);
    }
    result
}

pub(crate) fn set_registered_gateway_port(options: &Options, port: u16) -> Result<(), String> {
    let result = (|| {
        let _registry = crate::store::ai_registry::lock().map_err(|error| error.to_string())?;
        let bound = super::clients_bound_to_gateway(options).map_err(|error| error.to_string())?;
        if !bound.is_empty() {
            let clients = bound.join("、");
            return Err(format!(
                "还有工具走网关（{clients}）。改端口会让它们的配置指向死端口，请先切回直连再改。"
            ));
        }
        if gateway::environment_port().is_some_and(|configured| configured != port) {
            return Err("网关端口已由环境变量指定，请先调整环境配置。".into());
        }
        gateway::set_configured_port(&options.state_path, port)?;
        start_locked(options, true, true)
    })();
    if let Err(error) = &result {
        gateway::report_start_failure(error);
    }
    result
}

pub(crate) fn stop_registered_gateway_if_unbound(options: &Options) -> Result<bool, String> {
    let _registry = crate::store::ai_registry::lock().map_err(|error| error.to_string())?;
    let bound = super::clients_bound_to_gateway(options).map_err(|error| error.to_string())?;
    if !bound.is_empty() {
        return Err("网关绑定在停用期间发生变化，已保留监听；请刷新工具列表后重试。".into());
    }
    Ok(gateway::stop())
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::{
        AIProviderGatewayBinding, AIProviderImportBinding, AIProviderImportBindings,
    };
    use super::*;
    use std::{env, ffi::OsString, fs, net::TcpListener, path::PathBuf};

    struct Fixture {
        root: PathBuf,
        options: Options,
        previous: Vec<(&'static str, Option<OsString>)>,
    }
    impl Fixture {
        fn new() -> Self {
            gateway::stop();
            let root = env::temp_dir().join(format!(
                "gateway-registration-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            let previous = vec![
                ("HIMIND_AGENT_HOME", env::var_os("HIMIND_AGENT_HOME")),
                (
                    gateway::GATEWAY_PORT_ENV,
                    env::var_os(gateway::GATEWAY_PORT_ENV),
                ),
            ];
            env::set_var("HIMIND_AGENT_HOME", root.join("agent"));
            env::remove_var(gateway::GATEWAY_PORT_ENV);
            let mut options = Options::from_env();
            options.state_path = root.join("state.json");
            super::super::save_import_bindings(&options, &Default::default()).unwrap();
            Self {
                root,
                options,
                previous,
            }
        }
        fn config(&self) -> PathBuf {
            self.root.join("gateway.json")
        }
        fn bindings(&self) -> PathBuf {
            super::super::import_bindings_path(&self.options)
        }
        fn bind(&self, endpoints: &[(&str, &str)]) {
            let mut bindings = super::super::load_import_bindings(&self.options).unwrap();
            bindings.clients.clear();
            for (index, (mode, endpoint)) in endpoints.iter().enumerate() {
                bindings.clients.insert(
                    format!("client-{index}"),
                    AIProviderImportBinding {
                        service: "custom:missing-service".into(),
                        mode: (*mode).into(),
                        gateway: Some(AIProviderGatewayBinding {
                            token_protected: "unreadable-dpapi-fixture".into(),
                            profile_id: "missing-profile".into(),
                            base_url: "https://upstream.invalid/v1".into(),
                            gateway_endpoint: (*endpoint).into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                );
            }
            super::super::save_import_bindings(&self.options, &bindings).unwrap();
        }
        fn free_port() -> u16 {
            TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        }
        fn start(&self) {
            gateway::set_configured_port(&self.options.state_path, Self::free_port()).unwrap();
            start_registered_gateway(&self.options, false).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            gateway::stop();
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
    fn raw_unresolved_or_abnormal_mode_bindings_reserve_their_actual_port() {
        for mode in ["gateway", "direct"] {
            let fixture = Fixture::new();
            let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = occupied.local_addr().unwrap().port();
            gateway::set_configured_port(&fixture.options.state_path, Fixture::free_port())
                .unwrap();
            fixture.bind(&[(mode, &format!("http://localhost:{port}"))]);
            let bytes = fs::read(fixture.bindings()).unwrap();
            assert!(super::super::gateway_bindings(&fixture.options)
                .unwrap()
                .is_empty());
            assert!(start_registered_gateway(&fixture.options, false).is_err());
            assert!(!gateway::running());
            assert_eq!(gateway::configured_port(&fixture.options.state_path), port);
            assert_eq!(fs::read(fixture.bindings()).unwrap(), bytes);
            assert!(!gateway::status().3.is_empty());
        }
    }

    #[test]
    fn legacy_empty_endpoint_still_fixes_the_configured_port() {
        let fixture = Fixture::new();
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = occupied.local_addr().unwrap().port();
        gateway::set_configured_port(&fixture.options.state_path, port).unwrap();
        fixture.bind(&[("gateway", "")]);
        assert!(start_registered_gateway(&fixture.options, false).is_err());
        assert!(!gateway::running());
        assert_eq!(gateway::configured_port(&fixture.options.state_path), port);
    }

    #[test]
    fn mixed_legacy_and_explicit_ports_refuse_to_guess_a_replacement() {
        let fixture = Fixture::new();
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        gateway::set_configured_port(
            &fixture.options.state_path,
            first.local_addr().unwrap().port(),
        )
        .unwrap();
        fixture.bind(&[
            ("gateway", ""),
            (
                "gateway",
                &format!("http://localhost:{}", second.local_addr().unwrap().port()),
            ),
        ]);
        let config = fs::read(fixture.config()).unwrap();
        assert!(start_registered_gateway(&fixture.options, false).is_err());
        assert!(!gateway::running());
        assert_eq!(fs::read(fixture.config()).unwrap(), config);
    }

    #[test]
    fn fallback_is_persisted_before_first_registration_and_survives_restart() {
        let fixture = Fixture::new();
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let original = occupied.local_addr().unwrap().port();
        gateway::set_configured_port(&fixture.options.state_path, original).unwrap();
        start_registered_gateway(&fixture.options, false).unwrap();
        let actual = gateway::port().unwrap();
        assert_ne!(actual, original);
        assert_eq!(
            gateway::configured_port(&fixture.options.state_path),
            actual
        );
        fixture.bind(&[("gateway", &gateway::url().unwrap())]);
        let bytes = fs::read(fixture.bindings()).unwrap();
        gateway::stop();
        drop(occupied);
        // Reproduce an older build's stale saved preference as well.
        gateway::set_configured_port(&fixture.options.state_path, original).unwrap();
        start_registered_gateway(&fixture.options, false).unwrap();
        assert_eq!(gateway::port(), Some(actual));
        assert_eq!(
            gateway::configured_port(&fixture.options.state_path),
            actual
        );
        assert_eq!(fs::read(fixture.bindings()).unwrap(), bytes);
    }

    #[test]
    fn explicit_environment_conflict_is_rejected_before_any_listener_or_config_change() {
        let fixture = Fixture::new();
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = first.local_addr().unwrap().port();
        let other = second.local_addr().unwrap().port();
        gateway::set_configured_port(&fixture.options.state_path, port).unwrap();
        fixture.bind(&[("gateway", &format!("http://localhost:{port}"))]);
        env::set_var(gateway::GATEWAY_PORT_ENV, other.to_string());
        let config = fs::read(fixture.config()).unwrap();
        let bindings = fs::read(fixture.bindings()).unwrap();
        assert!(start_registered_gateway(&fixture.options, true).is_err());
        assert!(set_registered_gateway_port(&fixture.options, other).is_err());
        assert!(!gateway::running());
        assert_eq!(fs::read(fixture.config()).unwrap(), config);
        assert_eq!(fs::read(fixture.bindings()).unwrap(), bindings);
        fixture.bind(&[]);
        assert!(
            start_registered_gateway(&fixture.options, false).is_err(),
            "an occupied explicit env port must not fall back"
        );
        assert!(!gateway::running());
    }

    #[test]
    fn unreadable_malformed_and_conflicting_registrations_never_authorize_fallback() {
        for endpoints in [
            vec![("gateway", "http://example.invalid:18150")],
            vec![("gateway", "http://localhost:0")],
            vec![("gateway", "http://localhost:18150?private=do-not-log")],
            vec![
                ("gateway", "http://localhost:18150"),
                ("gateway", "http://localhost:18151"),
            ],
        ] {
            let fixture = Fixture::new();
            gateway::set_configured_port(&fixture.options.state_path, Fixture::free_port())
                .unwrap();
            fixture.bind(&endpoints);
            let config = fs::read(fixture.config()).unwrap();
            let bindings = fs::read(fixture.bindings()).unwrap();
            let error = start_registered_gateway(&fixture.options, false).unwrap_err();
            assert!(!error.contains("do-not-log"));
            assert!(!gateway::running());
            assert_eq!(fs::read(fixture.config()).unwrap(), config);
            assert_eq!(fs::read(fixture.bindings()).unwrap(), bindings);
        }
        let fixture = Fixture::new();
        fs::write(fixture.bindings(), b"unreadable-private-fixture").unwrap();
        assert!(start_registered_gateway(&fixture.options, false).is_err());
        assert!(!gateway::running());
        assert!(!fixture.config().exists());
        assert_eq!(
            fs::read(fixture.bindings()).unwrap(),
            b"unreadable-private-fixture"
        );
    }

    #[test]
    fn failed_fallback_persistence_stops_the_unregistered_listener() {
        use std::os::windows::fs::OpenOptionsExt;
        let fixture = Fixture::new();
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        gateway::set_configured_port(
            &fixture.options.state_path,
            occupied.local_addr().unwrap().port(),
        )
        .unwrap();
        let config = fs::read(fixture.config()).unwrap();
        let bindings = fs::read(fixture.bindings()).unwrap();
        let _lease = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(fixture.config())
            .unwrap();
        assert!(start_registered_gateway(&fixture.options, false).is_err());
        assert!(!gateway::running());
        assert_eq!(fs::read(fixture.config()).unwrap(), config);
        assert_eq!(fs::read(fixture.bindings()).unwrap(), bindings);
    }

    #[test]
    fn running_listener_mismatch_is_rejected_and_does_not_replace_current_listener() {
        let fixture = Fixture::new();
        fixture.start();
        let original = gateway::port().unwrap();
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        fixture.bind(&[(
            "gateway",
            &format!("http://localhost:{}", other.local_addr().unwrap().port()),
        )]);
        let config = fs::read(fixture.config()).unwrap();
        assert!(start_registered_gateway(&fixture.options, false).is_err());
        assert_eq!(gateway::port(), Some(original));
        assert_eq!(fs::read(fixture.config()).unwrap(), config);
    }

    #[test]
    fn final_stop_waits_for_registration_then_refuses_to_strand_the_new_binding() {
        use std::sync::mpsc;
        use std::time::Duration;
        let fixture = Fixture::new();
        fixture.start();
        assert!(super::super::clients_bound_to_gateway(&fixture.options)
            .unwrap()
            .is_empty());
        let endpoint = gateway::url().unwrap();
        let options = fixture.options.clone();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            let _registry = crate::store::ai_registry::lock().unwrap();
            ready_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let mut bindings = super::super::load_import_bindings(&options).unwrap();
            bindings.clients.clear();
            bindings.clients.insert(
                "new-client".into(),
                AIProviderImportBinding {
                    mode: "gateway".into(),
                    gateway: Some(AIProviderGatewayBinding {
                        gateway_endpoint: endpoint,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
            super::super::save_import_bindings(&options, &bindings).unwrap();
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let options = fixture.options.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let control = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            result_tx
                .send(stop_registered_gateway_if_unbound(&options))
                .unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            result_rx.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        release_tx.send(()).unwrap();
        assert!(result_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_err());
        writer.join().unwrap();
        control.join().unwrap();
        assert!(gateway::running());
        fixture.bind(&[]);
        assert!(stop_registered_gateway_if_unbound(&fixture.options).unwrap());
        assert!(!gateway::running());
    }

    #[test]
    fn setting_port_and_final_stop_reject_unknown_or_raw_occupied_registrations() {
        let fixture = Fixture::new();
        fixture.start();
        let port = gateway::port().unwrap();
        fixture.bind(&[("direct", &format!("http://localhost:{port}"))]);
        let config = fs::read(fixture.config()).unwrap();
        assert!(set_registered_gateway_port(&fixture.options, Fixture::free_port()).is_err());
        assert!(stop_registered_gateway_if_unbound(&fixture.options).is_err());
        assert_eq!(gateway::port(), Some(port));
        assert_eq!(fs::read(fixture.config()).unwrap(), config);
        fixture.bind(&[]);
        // Remove only this isolated fixture's backup to prove unreadable is not empty.
        let backup = crate::store::atomic_file::backup_path(&fixture.bindings());
        if backup.exists() {
            fs::remove_file(backup).unwrap();
        }
        fs::write(fixture.bindings(), b"bad-private-bindings").unwrap();
        assert!(set_registered_gateway_port(&fixture.options, Fixture::free_port()).is_err());
        assert!(stop_registered_gateway_if_unbound(&fixture.options).is_err());
        assert_eq!(gateway::port(), Some(port));
        assert_eq!(fs::read(fixture.config()).unwrap(), config);
    }
}
