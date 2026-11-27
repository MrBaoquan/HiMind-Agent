//! A frozen launcher file, not an assertion about authentication or the adapter
//! hidden behind node/npx/a script. Peer identity remains an initialize fact.
use super::AcpProfile;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::Read, path::PathBuf};

pub(crate) struct Executable {
    path: PathBuf,
    sha256: String,
}

impl Executable {
    pub(super) fn workflow_binding(
        &self,
        profile: &AcpProfile,
        provider: &str,
        workspace: &std::path::Path,
    ) -> Result<crate::store::local_runs::session_executor::SessionExecutorBinding, String> {
        use crate::store::local_runs::session_executor::*;
        let binding = SessionExecutorBinding {
            schema_version: BindingSchema::V1,
            instance: ExecutorInstance {
                provider_id: provider.into(),
                instance_id: provider.into(),
                execution_type: ExecutionType::Acp,
                configuration_source: if profile.source.is_empty() {
                    "acp_runtime_profile".into()
                } else {
                    profile.source.clone()
                },
                configuration_sha256: format!(
                    "{:x}",
                    Sha256::digest(
                        serde_json::to_vec(&(profile, workspace))
                            .map_err(|_| "WORKFLOW_EXECUTOR_BINDING_INVALID")?
                    )
                ),
                executable: self.path.clone(),
                executable_sha256: self.sha256.clone(),
                executable_hash_scope: ExecutableHashScope::LauncherFileOnly,
            },
            version: ExecutorVersion {
                configured: (!profile.version.is_empty()).then(|| profile.version.clone()),
                reported_name: None,
                reported_version: None,
                source: None,
            },
            observed_at: chrono::Utc::now().to_rfc3339(),
        };
        binding.validate(provider)?;
        Ok(binding)
    }

    pub(crate) fn capture(program: &str) -> Result<Self, String> {
        let path = super::resolve_executable(program)
            .map_err(|_| "ACP_EXECUTABLE_UNAVAILABLE")?
            .canonicalize()
            .map_err(|_| "ACP_EXECUTABLE_UNAVAILABLE")?;
        if !path.is_absolute() || !path.is_file() {
            return Err("ACP_EXECUTABLE_UNAVAILABLE".into());
        }
        let sha256 = file_hash(&path)?;
        Ok(Self { path, sha256 })
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }

    /// No PATH re-resolution, fallback, installer or replacement is allowed.
    /// This catches observed drift, not an OS sandbox or an atomic file lock.
    pub(crate) fn validate(&self) -> Result<(), String> {
        let canonical = self
            .path
            .canonicalize()
            .map_err(|_| "ACP_EXECUTABLE_CHANGED")?;
        if canonical != self.path
            || file_hash(&self.path).map_err(|_| "ACP_EXECUTABLE_CHANGED")? != self.sha256
        {
            return Err("ACP_EXECUTABLE_CHANGED".into());
        }
        Ok(())
    }

    pub(super) fn observation(
        &self,
        profile: &AcpProfile,
        provider: &str,
        run_id: &str,
        pid: u32,
    ) -> Value {
        // Exact launch-local configuration is bound by a digest. Never persist
        // arguments, environment values or a dump of a credential-bearing profile.
        let configuration_sha256 = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(profile).expect("ACP profile is serializable"))
        );
        json!({
            "schema_version":"runtime_launch.v1",
            "provider_id":provider,
            "instance_id":provider,
            "run_id":run_id,
            "execution_type":"acp",
            "configuration_source":profile.source,
            "configuration_sha256":configuration_sha256,
            "configured_executable":profile.executable,
            "configured_version":profile.version,
            "executable":self.path,
            "executable_sha256":self.sha256,
            "executable_hash_scope":"launcher_file_only",
            "pid":pid,
            "started_at":chrono::Utc::now().to_rfc3339(),
        })
    }
}

fn file_hash(path: &std::path::Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|_| "ACP_EXECUTABLE_UNREADABLE")?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|_| "ACP_EXECUTABLE_UNREADABLE")?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "acp-launch-{}-{}-{} 目录",
                std::process::id(),
                super::super::unix_millis(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn executable(&self) -> PathBuf {
            let path = self.0.join("launcher.exe");
            std::fs::write(&path, b"synthetic launcher one").unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn launch_file_binding_is_canonical_and_never_substitutes_a_missing_program() {
        let fixture = Fixture::new();
        let file = fixture.executable();
        let bound = Executable::capture(file.to_str().unwrap()).unwrap();
        assert_eq!(bound.path(), file.canonicalize().unwrap());
        bound.validate().unwrap();
        std::fs::remove_file(file).unwrap();
        std::fs::write(fixture.0.join("alternative.exe"), b"synthetic launcher one").unwrap();
        assert_eq!(bound.validate().unwrap_err(), "ACP_EXECUTABLE_CHANGED");
        assert!(Executable::capture(fixture.0.to_str().unwrap()).is_err());
    }

    #[test]
    fn same_path_same_length_replacement_is_rejected_by_content() {
        let fixture = Fixture::new();
        let file = fixture.executable();
        let bound = Executable::capture(file.to_str().unwrap()).unwrap();
        std::fs::write(&file, b"synthetic launcher two").unwrap();
        assert_eq!(bound.validate().unwrap_err(), "ACP_EXECUTABLE_CHANGED");
        let replacement = Executable::capture(file.to_str().unwrap()).unwrap();
        assert_ne!(bound.sha256, replacement.sha256);
    }

    #[test]
    fn launch_observation_binds_configuration_without_exposing_arguments_or_environment() {
        let fixture = Fixture::new();
        let file = fixture.executable();
        let bound = Executable::capture(file.to_str().unwrap()).unwrap();
        let mut profile = AcpProfile {
            executable: file.to_string_lossy().into_owned(),
            args: vec!["PRIVATE_ARGUMENT".into()],
            env: std::collections::BTreeMap::from([("PRIVATE_KEY".into(), "PRIVATE_VALUE".into())]),
            version: "configured-only".into(),
            permission_policy: "deny".into(),
            source: "fixture".into(),
        };
        let value = bound.observation(&profile, "acp.synthetic", "original-run", 123);
        assert_eq!(value["run_id"], "original-run");
        assert_eq!(value["executable_hash_scope"], "launcher_file_only");
        for secret in ["PRIVATE_ARGUMENT", "PRIVATE_KEY", "PRIVATE_VALUE"] {
            assert!(!value.to_string().contains(secret));
        }
        assert!(value.get("detected_version").is_none());
        profile.args.push("different".into());
        assert_ne!(
            value["configuration_sha256"],
            bound.observation(&profile, "acp.synthetic", "original-run", 123)
                ["configuration_sha256"]
        );
        let original = bound
            .workflow_binding(&profile, "acp.synthetic", &fixture.0)
            .unwrap();
        assert_eq!(original.instance.executable, bound.path);
        assert_eq!(
            original.version.configured.as_deref(),
            Some("configured-only")
        );
        assert_eq!(original.version.reported_version, None);
        let serialized = serde_json::to_string(&original).unwrap();
        for secret in ["PRIVATE_ARGUMENT", "PRIVATE_KEY", "PRIVATE_VALUE"] {
            assert!(!serialized.contains(secret));
        }
        profile
            .env
            .insert("PRIVATE_KEY".into(), "changed-value".into());
        assert_ne!(
            original.instance.configuration_sha256,
            bound
                .workflow_binding(&profile, "acp.synthetic", &fixture.0)
                .unwrap()
                .instance
                .configuration_sha256
        );
        assert_ne!(
            original.instance.configuration_sha256,
            bound
                .workflow_binding(&profile, "acp.synthetic", &fixture.0.join("other"))
                .unwrap()
                .instance
                .configuration_sha256
        );
    }
}
