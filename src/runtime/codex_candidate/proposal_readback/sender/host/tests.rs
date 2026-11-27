use super::*;
use crate::runtime::codex_candidate::proposal_readback::sender::AttestedLaunch;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("proposal-native-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("codex.exe"), b"fixture-native-image").unwrap();
        std::fs::write(
            root.join("codex-code-mode-host.exe"),
            b"fixture-code-mode-image",
        )
        .unwrap();
        Self(root)
    }
    fn source(&self) -> NativeSource {
        NativeSource {
            installation: PinnedInstallation::capture(&self.0.join("codex.exe")).unwrap(),
            version: "codex-cli 0.167.0-fixture".into(),
            bundled: Self::bundled(),
        }
    }
    fn bundled() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"models":[{
            "slug":"gpt-6.1-sol","tool_mode":"code_mode_only",
            "shell_type":"unified_exec","web_search_tool_type":"text"
        }]}))
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn source_pins_both_images_and_their_directory_until_drop() {
    let fixture = Fixture::new();
    let source = fixture.source();
    for image in ["codex.exe", "codex-code-mode-host.exe"] {
        let path = fixture.0.join(image);
        assert!(std::fs::write(&path, b"replacement").is_err());
        assert!(std::fs::remove_file(&path).is_err());
        assert!(std::fs::rename(&path, path.with_extension("replaced")).is_err());
    }
    assert!(std::fs::rename(&fixture.0, fixture.0.with_extension("replaced")).is_err());
    drop(source);
    std::fs::write(fixture.0.join("codex.exe"), b"replacement").unwrap();
    std::fs::write(fixture.0.join("codex-code-mode-host.exe"), b"replacement").unwrap();
}

#[test]
fn source_rejects_missing_companion_wrong_name_and_parent_traversal() {
    let fixture = Fixture::new();
    assert!(PinnedInstallation::capture(Path::new("codex.exe")).is_err());
    assert!(PinnedInstallation::capture(&fixture.0.join("other.exe")).is_err());
    assert!(PinnedInstallation::capture(&fixture.0.join("untrusted/../codex.exe")).is_err());
    std::fs::remove_file(fixture.0.join("codex-code-mode-host.exe")).unwrap();
    assert!(PinnedInstallation::capture(&fixture.0.join("codex.exe")).is_err());
}

#[test]
fn pinned_source_checks_version_before_catalog_on_the_same_pinned_image() {
    let fixture = Fixture::new();
    let executable = fixture.0.join("codex.exe");
    let installation = PinnedInstallation::capture(&executable).unwrap();
    let mut calls = 0;
    // Synthetic probe replies test ordering and pin ownership, not native
    // executable/version qualification. The explicit native test is separate.
    let source = NativeSource::from_pinned_with_probe(installation, |command, limit| {
        calls += 1;
        assert_eq!(Path::new(command.get_program()), executable);
        assert_eq!(command.get_current_dir(), Some(fixture.0.as_path()));
        for image in ["codex.exe", "codex-code-mode-host.exe"] {
            assert!(std::fs::write(fixture.0.join(image), b"replacement").is_err());
        }
        let args = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect::<Vec<_>>();
        match calls {
            1 => {
                assert_eq!(args, ["--version"]);
                assert_eq!(limit, MAX_VERSION);
                Ok(b"codex-cli 0.167.0-alpha.4.1\r\n".to_vec())
            }
            2 => {
                assert_eq!(args, ["debug", "models", "--bundled"]);
                assert_eq!(limit, MAX_CATALOG);
                Ok(Fixture::bundled())
            }
            _ => panic!("native source must not repeat either probe"),
        }
    })
    .unwrap();
    assert_eq!(calls, 2);
    assert_eq!(source.version, "codex-cli 0.167.0-alpha.4.1");
    assert_eq!(
        source.project("gpt-6.1-sol").unwrap().version(),
        source.version
    );
    drop(source);
    for image in ["codex.exe", "codex-code-mode-host.exe"] {
        std::fs::write(fixture.0.join(image), b"replacement").unwrap();
    }
}

#[test]
fn native_version_parser_requires_bounded_single_line_codex_cli_semver() {
    for output in [
        "codex-cli 0.167.0",
        "codex-cli 0.167.0\n",
        "codex-cli 0.167.0-alpha.4.1\r\n",
    ] {
        assert!(
            parse_native_version(output.as_bytes()).is_ok(),
            "{output:?}"
        );
    }
    for output in [
        "",
        "codex 0.167.0",
        "Codex-cli 0.167.0",
        "codex-cli fixture",
        "codex-cli 0.167",
        "codex-cli v0.167.0",
        "codex-cli 0.167.0 trailing",
        "codex-cli 0.167.0\nextra",
        "codex-cli 0.167.0\n\n",
        " codex-cli 0.167.0",
        "codex-cli  0.167.0",
        "warning: codex-cli 0.167.0",
    ] {
        assert_eq!(
            parse_native_version(output.as_bytes()).unwrap_err(),
            REJECTED
        );
    }
    assert_eq!(parse_native_version(&[0xff]).unwrap_err(), REJECTED);
    assert_eq!(
        parse_native_version(&vec![b'x'; MAX_VERSION + 1]).unwrap_err(),
        REJECTED
    );
    if cfg!(windows) {
        assert_eq!(
            parse_native_version(b"codex-cli 0.166.9").unwrap_err(),
            REJECTED
        );
    }
}

#[test]
fn rejected_version_never_probes_catalog_and_releases_the_images() {
    for output in [
        b"codex-cli fixture".to_vec(),
        b"codex-cli 0.167.0\nextra".to_vec(),
        vec![b'x'; MAX_VERSION + 1],
        vec![0xff],
    ] {
        let fixture = Fixture::new();
        let installation = PinnedInstallation::capture(&fixture.0.join("codex.exe")).unwrap();
        let mut calls = 0;
        let result = NativeSource::from_pinned_with_probe(installation, |command, limit| {
            calls += 1;
            assert_eq!(command.get_args().collect::<Vec<_>>(), ["--version"]);
            assert_eq!(limit, MAX_VERSION);
            Ok(output.clone())
        });
        assert_eq!(result.err().unwrap().to_string(), REJECTED);
        assert_eq!(calls, 1);
        assert!(quarantined_installations().lock().unwrap().is_empty());
        for image in ["codex.exe", "codex-code-mode-host.exe"] {
            std::fs::write(fixture.0.join(image), b"replacement").unwrap();
        }
    }
}

#[test]
fn version_probe_ordinary_errors_release_images_without_catalog_probe() {
    for error in [REJECTED, CANCELED, DEADLINE] {
        let fixture = Fixture::new();
        let installation = PinnedInstallation::capture(&fixture.0.join("codex.exe")).unwrap();
        let mut calls = 0;
        let result = NativeSource::from_pinned_with_probe(installation, |command, limit| {
            calls += 1;
            assert_eq!(command.get_args().collect::<Vec<_>>(), ["--version"]);
            assert_eq!(limit, MAX_VERSION);
            Err(error.into())
        });
        assert_eq!(result.err().unwrap().to_string(), error);
        assert_eq!(calls, 1);
        assert!(quarantined_installations().lock().unwrap().is_empty());
        for image in ["codex.exe", "codex-code-mode-host.exe"] {
            std::fs::write(fixture.0.join(image), b"replacement").unwrap();
        }
    }
}

#[test]
fn recovery_rejects_changed_native_images_before_any_probe_callback() {
    let fixture = Fixture::new();
    let source = fixture.source();
    let proof = serde_json::to_value(source.project("gpt-6.1-sol").unwrap().provenance()).unwrap();
    drop(source);
    let calls = std::cell::Cell::new(0);
    for name in ["codex.exe", "codex-code-mode-host.exe"] {
        let path = fixture.0.join(name);
        let original = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"changed-image").unwrap();
        let result = NativeSource::recover_source(&fixture.0.join("codex.exe"), &proof, &|| {
            calls.set(calls.get() + 1);
            Ok(true)
        });
        assert_eq!(result.err().unwrap().to_string(), REJECTED);
        assert_eq!(calls.get(), 0);
        std::fs::write(&path, original).unwrap();
    }
}

#[test]
fn native_source_is_bound_to_selected_images_bundle_model_and_projected_bytes() {
    let fixture = Fixture::new();
    let source = fixture.source();
    let projected = source.project("gpt-6.1-sol").unwrap();
    let proof = projected.provenance();
    assert_eq!(proof.executable_sha256, digest(b"fixture-native-image"));
    assert_eq!(proof.companion_sha256, digest(b"fixture-code-mode-image"));
    assert_eq!(proof.bundled_sha256, digest(&source.bundled));
    assert_eq!(proof.catalog_sha256, digest(projected.bytes()));
    assert_ne!(proof.bundled_sha256, proof.catalog_sha256);
    assert!(source.project("not-approved").is_err());
    assert!(projected
        .pin_command(&Command::new("codex"), "gpt-6.1-sol")
        .is_err());
    let command = Command::new(fixture.0.join("codex.exe"));
    assert!(projected.pin_command(&command, "other-model").is_err());
    assert!(projected.pin_command(&command, "gpt-6.1-sol").is_ok());
}

#[test]
fn command_policy_retains_native_pins_and_fingerprints_provenance() {
    let images = Fixture::new();
    let sender = super::super::tests::Fixture::new();
    let source = images.source();
    let catalog = source.project("gpt-6.1-sol").unwrap();
    std::fs::write(sender.0.join("models.json"), catalog.bytes()).unwrap();
    let template = sender.command("early");
    let mut command = Command::new(images.0.join("codex.exe"));
    command.args(template.get_args());
    command.env("CODEX_EXEC_SERVER_URL", "none");
    let qualification = super::super::qualification::Verified::test_strict(
        catalog.version(),
        &source.installation.executable_sha256,
    );
    let wrong = super::super::qualification::Verified::test_strict(
        "codex-cli 0.168.0",
        &source.installation.executable_sha256,
    );
    for environment in [None, Some("http://remote.invalid")] {
        match environment {
            Some(value) => {
                command.env("CODEX_EXEC_SERVER_URL", value);
            }
            None => {
                command.env_remove("CODEX_EXEC_SERVER_URL");
            }
        }
        assert!(policy::CommandPolicy::capture_native(
            &command,
            "gpt-6.1-sol",
            &catalog,
            &qualification
        )
        .is_err());
    }
    command.env("CODEX_EXEC_SERVER_URL", "none");
    assert!(
        policy::CommandPolicy::capture_native(&command, "gpt-6.1-sol", &catalog, &wrong,).is_err()
    );
    let attested =
        policy::CommandPolicy::capture_native(&command, "gpt-6.1-sol", &catalog, &qualification)
            .unwrap();
    let ordinary = policy::CommandPolicy::capture(&command, "gpt-6.1-sol").unwrap();
    let mut config = super::super::tests::fixture_config();
    config["model_catalog_json"] = serde_json::json!(sender.0.join("models.json"));
    config["projects"] =
        serde_json::json!({sender.0.to_str().unwrap():{"trust_level":"untrusted"}});
    let launch = AttestedLaunch {
        workspace: sender.0.to_str().unwrap(),
        instance_id: "source-instance",
        native_provider: "fixture",
        model: "gpt-6.1-sol",
    };
    let a = policy::fingerprint(&config, &launch, &attested).unwrap();
    let b = policy::fingerprint(&config, &launch, &ordinary).unwrap();
    assert_ne!(a, b);
    drop(catalog);
    drop(source);
    assert!(std::fs::write(images.0.join("codex.exe"), b"changed").is_err());
    assert!(std::fs::write(images.0.join("codex-code-mode-host.exe"), b"changed").is_err());
    drop(attested);
    std::fs::write(images.0.join("codex.exe"), b"changed").unwrap();
}

fn probe(script: &str) -> Command {
    let mut command = process::hidden_command(process::resolve_executable("node").unwrap());
    command.args(["-e", script]);
    command
}

#[test]
fn native_probe_bounds_output_and_does_not_retry_failed_processes() {
    for _ in 0..12 {
        let bytes = bounded_probe(
            &mut probe("process.stdout.write('native')"),
            &|| Ok(false),
            Duration::from_secs(5),
            32,
        )
        .unwrap();
        assert_eq!(bytes, b"native");
    }
    for script in ["process.stdout.write('x'.repeat(33))", "process.exit(29)"] {
        let error = bounded_probe(
            &mut probe(script),
            &|| Ok(false),
            Duration::from_secs(5),
            32,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), REJECTED);
    }
}

#[test]
fn native_version_probe_rejects_output_over_the_version_limit() {
    let error = bounded_probe(
        &mut probe("process.stdout.write('codex-cli 0.167.0'+'x'.repeat(256))"),
        &|| Ok(false),
        Duration::from_secs(5),
        MAX_VERSION,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), REJECTED);
}

#[test]
fn unproven_probe_shutdown_retains_image_pins_and_blocks_new_discovery() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            quarantined_installations()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clear();
        }
    }
    let fixture = Fixture::new();
    let _reset = Reset;
    assert!(quarantined_installations().lock().unwrap().is_empty());
    let installation = PinnedInstallation::capture(&fixture.0.join("codex.exe")).unwrap();
    let mut calls = 0;
    let result = NativeSource::from_pinned_with_probe(installation, |command, limit| {
        calls += 1;
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--version"]);
        assert_eq!(limit, MAX_VERSION);
        Err(STOP.into())
    });
    assert_eq!(result.err().unwrap().to_string(), STOP);
    assert_eq!(calls, 1);
    assert!(std::fs::write(fixture.0.join("codex.exe"), b"changed").is_err());
    assert!(std::fs::write(fixture.0.join("codex-code-mode-host.exe"), b"changed").is_err());
    assert_eq!(
        NativeSource::discover(&|| Ok(false))
            .err()
            .unwrap()
            .to_string(),
        STOP
    );
}

#[test]
fn catalog_probe_stop_retains_images_after_pinned_version_was_qualified() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            quarantined_installations()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clear();
        }
    }
    let fixture = Fixture::new();
    let _reset = Reset;
    assert!(quarantined_installations().lock().unwrap().is_empty());
    let installation = PinnedInstallation::capture(&fixture.0.join("codex.exe")).unwrap();
    let mut calls = 0;
    let result = NativeSource::from_pinned_with_probe(installation, |command, limit| {
        calls += 1;
        if calls == 1 {
            assert_eq!(command.get_args().collect::<Vec<_>>(), ["--version"]);
            assert_eq!(limit, MAX_VERSION);
            return Ok(b"codex-cli 0.167.0-fixture".to_vec());
        }
        assert_eq!(calls, 2);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["debug", "models", "--bundled"]
        );
        assert_eq!(limit, MAX_CATALOG);
        Err(STOP.into())
    });
    assert_eq!(result.err().unwrap().to_string(), STOP);
    assert_eq!(calls, 2);
    for image in ["codex.exe", "codex-code-mode-host.exe"] {
        assert!(std::fs::write(fixture.0.join(image), b"replacement").is_err());
    }
    assert_eq!(
        NativeSource::discover(&|| Ok(false))
            .err()
            .unwrap()
            .to_string(),
        STOP
    );
}

#[test]
fn config_probe_stop_failure_retains_both_images_until_host_exit() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            quarantined_installations()
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clear();
        }
    }
    let fixture = Fixture::new();
    let _reset = Reset;
    assert!(quarantined_installations().lock().unwrap().is_empty());
    let result = fixture.source().finish_config_probe(Err(
        crate::runtime::codex_candidate::CONFIG_PROBE_STOP_FAILED.into(),
    ));
    assert_eq!(
        result.err().unwrap().to_string(),
        crate::runtime::codex_candidate::CONFIG_PROBE_STOP_FAILED
    );
    assert!(std::fs::write(fixture.0.join("codex.exe"), b"changed").is_err());
    assert!(std::fs::write(fixture.0.join("codex-code-mode-host.exe"), b"changed").is_err());
    assert_eq!(
        NativeSource::discover(&|| Ok(false))
            .err()
            .unwrap()
            .to_string(),
        STOP
    );
}

#[test]
fn config_probe_rejection_after_proven_shutdown_releases_images() {
    let fixture = Fixture::new();
    assert!(fixture
        .source()
        .finish_config_probe(Err("configuration rejected".into()))
        .is_err());
    assert!(quarantined_installations().lock().unwrap().is_empty());
    std::fs::write(fixture.0.join("codex.exe"), b"changed").unwrap();
    std::fs::write(fixture.0.join("codex-code-mode-host.exe"), b"changed").unwrap();
}

#[test]
fn probe_deadline_reaps_descendant_holding_stdout_before_returning() {
    let fixture = Fixture::new();
    let marker = fixture.0.join("child-pid.txt");
    let marker_json = serde_json::to_string(&marker).unwrap();
    let child = format!("require('fs').writeFileSync({marker_json},String(process.pid));process.stdout.write('ready');setInterval(()=>{{}},10);setTimeout(()=>process.exit(0),10000);");
    let child_json = serde_json::to_string(&child).unwrap();
    let script = format!(
        "const cp=require('child_process'),fs=require('fs');const child=cp.spawn(process.execPath,['-e',{child_json}],{{detached:true,windowsHide:true,stdio:['ignore','inherit','ignore']}});child.on('error',()=>process.exit(29));setInterval(()=>{{if(fs.existsSync({marker_json}))process.exit(0);}},10);"
    );
    let saw_live_child = std::cell::Cell::new(false);
    let error = bounded_probe(
        &mut probe(&script),
        &|| {
            if std::fs::read_to_string(&marker)
                .ok()
                .and_then(|text| text.parse::<u32>().ok())
                .is_some_and(crate::mcp_ipc::process_is_alive)
            {
                saw_live_child.set(true);
            }
            Ok(false)
        },
        Duration::from_secs(3),
        32,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), DEADLINE);
    assert!(
        saw_live_child.get(),
        "fixture must prove descendant started before testing cleanup"
    );
    let pid = std::fs::read_to_string(marker)
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!(!crate::mcp_ipc::process_is_alive(pid));
}

#[test]
fn native_probe_is_cancellable_and_has_a_deadline() {
    let error = bounded_probe(
        &mut probe("setInterval(()=>{},10)"),
        &|| Ok(false),
        Duration::from_millis(100),
        32,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), DEADLINE);
    let start = Instant::now();
    let error = bounded_probe(
        &mut probe("setInterval(()=>{},10)"),
        &|| Ok(start.elapsed() > Duration::from_millis(100)),
        Duration::from_secs(5),
        32,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), CANCELED);
    let mut missing = Command::new("must-not-start-invalid-native");
    assert_eq!(
        bounded_probe(&mut missing, &|| Ok(true), Duration::from_secs(5), 32)
            .unwrap_err()
            .to_string(),
        CANCELED
    );
}

#[test]
#[ignore = "Explicit local native catalog probe; no model invocation"]
fn actual_native_source_projects_bundled_model_without_inference() {
    assert_eq!(
        std::env::var("HIMIND_PROPOSAL_SOURCE_NATIVE_TEST").as_deref(),
        Ok("1")
    );
    let source = NativeSource::discover(&|| Ok(false)).unwrap();
    println!("native_version={}", source.version);
    let projected = source.project("gpt-6.1-sol").unwrap();
    catalog::validate(projected.bytes(), "gpt-6.1-sol").unwrap();
    println!(
        "native_source={}",
        serde_json::to_string(&projected.provenance()).unwrap()
    );
}
