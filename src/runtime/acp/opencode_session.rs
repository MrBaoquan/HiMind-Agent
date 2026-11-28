//! OpenCode 2.4.2's native session API binds permissions before ACP resumes it.
//! The local server is private to this request, and exits before the ACP launch.
use super::{launch::Executable, managed::ExecutionAccess, process, AcpProfile};
use crate::runtime::owned_tree::OwnedTree;
use reqwest::{blocking::Client, redirect::Policy, Url};
use serde_json::{json, Value};
use std::{
    error::Error,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const SERVER_WAIT: Duration = Duration::from_secs(30);
const REQUEST_WAIT: Duration = Duration::from_secs(5);
const MAX_DOCUMENT: u64 = 64 * 1024;
const SERVER_USERNAME: &str = "opencode";
const PASSWORD_ENV: &str = "OPENCODE_PASSWORD";
const SERVER_USERNAME_ENV: &str = "OPENCODE_SERVER_USERNAME";
const SERVER_PASSWORD_ENV: &str = "OPENCODE_SERVER_PASSWORD";

pub(super) fn wire_workspace(workspace: &Path) -> Result<PathBuf, Box<dyn Error>> {
    #[cfg(windows)]
    {
        let path = workspace
            .to_str()
            .ok_or("OPENCODE_SESSION_WORKSPACE_INVALID")?;
        Ok(crate::workspace_registry::normalize_path(path)?.into())
    }
    #[cfg(not(windows))]
    {
        Ok(workspace.to_path_buf())
    }
}

fn permissions(access: ExecutionAccess) -> Result<Value, &'static str> {
    match access {
        ExecutionAccess::ReadOnly => Ok(json!([
            {"action":"*","resource":"*","effect":"deny"},
            {"action":"read","resource":"*","effect":"allow"}
        ])),
        ExecutionAccess::FullAccess => Ok(json!([
            {"action":"*","resource":"*","effect":"allow"}
        ])),
        ExecutionAccess::WorkspaceWrite => Err("OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE"),
    }
}

fn loopback_endpoint(line: &[u8]) -> Result<Url, Box<dyn Error>> {
    let value: Value = serde_json::from_slice(line)?;
    let endpoint = Url::parse(value["url"].as_str().ok_or("OPENCODE_SERVER_URL_MISSING")?)?;
    if endpoint.scheme() != "http"
        || endpoint.host_str() != Some("127.0.0.1")
        || endpoint.port().is_none_or(|port| port == 0)
        || endpoint.path() != "/"
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
    {
        return Err("OPENCODE_SERVER_URL_INVALID".into());
    }
    Ok(endpoint)
}

struct Server {
    tree: OwnedTree,
    child: Child,
    endpoint: Url,
    password: String,
    client: Client,
}

impl Server {
    fn start(
        executable: &Executable,
        profile: &AcpProfile,
        workspace: &Path,
        canceled: &mut dyn FnMut() -> Result<bool, Box<dyn Error>>,
        started: Instant,
        timeout: Duration,
    ) -> Result<Self, Box<dyn Error>> {
        use base64::Engine as _;
        let password =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .timeout(REQUEST_WAIT.min(timeout.saturating_sub(started.elapsed())))
            .build()?;
        let mut command = Command::new(executable.path());
        command
            .args(["serve", "--stdio", "--hostname", "127.0.0.1", "--port", "0"])
            .current_dir(workspace);
        process::remove_himind_secret_environment(&mut command);
        for (key, value) in &profile.env {
            let key = key.trim();
            if !key.is_empty()
                && !key.eq_ignore_ascii_case(PASSWORD_ENV)
                && !key.eq_ignore_ascii_case(SERVER_USERNAME_ENV)
                && !key.eq_ignore_ascii_case(SERVER_PASSWORD_ENV)
            {
                command.env(key, value);
            }
        }
        command
            .env(PASSWORD_ENV, &password)
            .env(SERVER_USERNAME_ENV, SERVER_USERNAME)
            .env(SERVER_PASSWORD_ENV, &password)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        executable.validate()?;
        let (mut child, tree) = OwnedTree::spawn(&mut command)?;
        let stderr = child.stderr.take().map(process::capture_output);
        let ready = (|| {
            executable.validate()?;
            let stdout = child
                .stdout
                .take()
                .ok_or("OPENCODE_SERVER_STDOUT_MISSING")?;
            let (sender, receiver) = mpsc::sync_channel(1);
            thread::spawn(move || {
                let mut output = BufReader::new(stdout);
                let mut line = Vec::new();
                let received = (&mut output)
                    .take(MAX_DOCUMENT)
                    .read_until(b'\n', &mut line);
                let ready = received.is_ok() && line.last() == Some(&b'\n');
                let _ = sender.send(ready.then_some(line));
                if ready {
                    let _ = std::io::copy(&mut output, &mut std::io::sink());
                }
            });
            let startup = Instant::now();
            loop {
                require_active(canceled, started, timeout)?;
                if startup.elapsed() >= SERVER_WAIT {
                    return Err("OPENCODE_SERVER_START_TIMEOUT".into());
                }
                match receiver.recv_timeout(Duration::from_millis(100)) {
                    Ok(Some(line)) => break loopback_endpoint(&line),
                    Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("OPENCODE_SERVER_READY_MISSING".into())
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        })();
        match ready {
            Ok(endpoint) => Ok(Self {
                tree,
                child,
                endpoint,
                password,
                client,
            }),
            Err(error) => {
                tree.terminate(&mut child)?;
                drop(tree);
                let details = crate::approval::manager::redact_message(&process::summarize_output(
                    &process::join_output(stderr),
                    800,
                ));
                if details.is_empty() {
                    return Err(error);
                }
                Err(format!("{error}; OpenCode stderr: {details}").into())
            }
        }
    }

    fn request(
        &self,
        route: &str,
        body: Option<&Value>,
        started: Instant,
        timeout: Duration,
    ) -> Result<Value, Box<dyn Error>> {
        let url = self.endpoint.join(route)?;
        let mut response = match body {
            Some(body) => self.client.post(url).json(body),
            None => self.client.get(url),
        }
        .basic_auth(SERVER_USERNAME, Some(&self.password))
        .timeout(REQUEST_WAIT.min(timeout.saturating_sub(started.elapsed())))
        .send()
        .map_err(|_| "OPENCODE_SERVER_REQUEST_FAILED")?
        .error_for_status()
        .map_err(|_| "OPENCODE_SERVER_RESPONSE_REJECTED")?;
        let mut bytes = Vec::new();
        (&mut response)
            .take(MAX_DOCUMENT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_DOCUMENT {
            return Err("OPENCODE_SERVER_RESPONSE_TOO_LARGE".into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn confirm_authentication(
        &self,
        started: Instant,
        timeout: Duration,
    ) -> Result<(), Box<dyn Error>> {
        let response = self
            .client
            .get(self.endpoint.join("/api/info")?)
            .timeout(REQUEST_WAIT.min(timeout.saturating_sub(started.elapsed())))
            .send()
            .map_err(|_| "OPENCODE_SERVER_REQUEST_FAILED")?;
        if response.status() != reqwest::StatusCode::UNAUTHORIZED {
            return Err("OPENCODE_SERVER_AUTHENTICATION_UNCONFIRMED".into());
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Box<dyn Error>> {
        drop(self.child.stdin.take());
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            if self.child.try_wait()?.is_some() && !self.tree.has_active_processes()? {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(40));
        }
        self.tree.terminate(&mut self.child)?;
        if self.tree.has_active_processes()? {
            return Err("OPENCODE_SERVER_TREE_NOT_DRAINED".into());
        }
        Ok(())
    }
}

pub(super) fn require_active(
    canceled: &mut dyn FnMut() -> Result<bool, Box<dyn Error>>,
    started: Instant,
    timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    if canceled()? {
        return Err(super::task_canceled_error().into());
    }
    if started.elapsed() >= timeout {
        return Err("OPENCODE_SESSION_PREPARATION_TIMED_OUT".into());
    }
    Ok(())
}

fn check_session(
    response: &Value,
    id: &str,
    workspace: &Path,
    rules: &Value,
) -> Result<(), Box<dyn Error>> {
    let data = &response["data"];
    let directory = data.pointer("/location/directory").and_then(Value::as_str);
    if data["id"].as_str() != Some(id)
        || &data["permissions"] != rules
        || data.get("parentID").is_some_and(|value| !value.is_null())
        || directory
            .and_then(|directory| Path::new(directory).canonicalize().ok())
            .as_deref()
            != Some(workspace)
    {
        return Err("OPENCODE_SESSION_BINDING_UNCONFIRMED".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_session_readback_requires_exact_id_workspace_and_rules() {
        let workspace = std::env::current_dir().unwrap().canonicalize().unwrap();
        let other = std::env::temp_dir().canonicalize().unwrap();
        let id = "ses_test";
        let rules = permissions(ExecutionAccess::ReadOnly).unwrap();
        let response = json!({"data":{
            "id":id, "permissions":rules, "location":{"directory":workspace}
        }});
        check_session(&response, id, &workspace, &rules).unwrap();
        for (field, value) in [
            ("/data/id", json!("ses_other")),
            ("/data/location/directory", json!(other)),
            (
                "/data/permissions",
                permissions(ExecutionAccess::FullAccess).unwrap(),
            ),
        ] {
            let mut changed = response.clone();
            *changed.pointer_mut(field).unwrap() = value;
            assert!(
                check_session(&changed, id, &workspace, &rules).is_err(),
                "{field}"
            );
        }
        let mut child = response;
        child["data"]["parentID"] = json!("ses_parent");
        assert!(check_session(&child, id, &workspace, &rules).is_err());
        assert_eq!(
            permissions(ExecutionAccess::WorkspaceWrite).unwrap_err(),
            "OPENCODE_WORKSPACE_SANDBOX_UNAVAILABLE"
        );
    }

    #[test]
    fn opencode_session_server_endpoint_requires_loopback_and_no_credentials() {
        assert!(loopback_endpoint(br#"{"url":"http://127.0.0.1:15992"}"#).is_ok());
        for url in [
            "http://127.0.0.1",
            "http://127.0.0.1:0",
            "http://127.0.0.1:15992/moved",
            "http://127.0.0.1:15992/?other",
            "http://127.0.0.1:15992/#fragment",
            "http://name:password@127.0.0.1:15992",
            "http://localhost:15992",
            "http://0.0.0.0:15992",
            "https://127.0.0.1:15992",
        ] {
            assert!(
                loopback_endpoint(&serde_json::to_vec(&json!({"url":url})).unwrap()).is_err(),
                "{url}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires the explicitly selected external OpenCode 2.4.2 launcher"]
    fn opencode_session_preparation_real_242_without_model() {
        let launcher = std::env::var("HIMIND_TEST_OPENCODE_242_EXECUTABLE")
            .expect("set the exact installed OpenCode 2.4.2 executable");
        let scratch =
            std::env::temp_dir().join(format!("himind-opencode-session-{}", rand::random::<u64>()));
        let directory = |name: &str| {
            let path = scratch.join(name);
            std::fs::create_dir_all(&path).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let workspace = directory("workspace");
        let isolated_env = [
            ("OPENCODE_CONFIG_DIR", "config"),
            ("OPENCODE_TEST_HOME", "profile"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_STATE_HOME", "state"),
            ("USERPROFILE", "profile"),
            ("APPDATA", "profile"),
            ("LOCALAPPDATA", "profile"),
            ("TEMP", "tmp"),
            ("TMP", "tmp"),
            ("ProgramData", "programdata"),
        ];
        let profile = AcpProfile {
            executable: launcher.clone(),
            args: vec!["acp".into()],
            env: isolated_env
                .into_iter()
                .map(|(key, name)| (key.to_owned(), directory(name)))
                .chain([
                    ("OPENCODE_CONFIG_CONTENT".into(), "{}".into()),
                    ("OPENCODE_DISABLE_MODELS_FETCH".into(), "1".into()),
                    ("OPENCODE_DISABLE_CLAUDE_CODE".into(), "1".into()),
                ])
                .collect(),
            version: "2.4.2".into(),
            permission_policy: "deny".into(),
            source: "isolated acceptance".into(),
        };
        let executable = Executable::capture(&launcher).unwrap();
        let workspace = Path::new(&workspace).canonicalize().unwrap();
        let id = prepare(
            &executable,
            &profile,
            &workspace,
            ExecutionAccess::ReadOnly,
            Instant::now(),
            Duration::from_secs(40),
            &mut || Ok(false),
        )
        .unwrap();
        assert!(id.starts_with("ses_"));
    }
}

pub(super) fn prepare(
    executable: &Executable,
    profile: &AcpProfile,
    workspace: &Path,
    access: ExecutionAccess,
    started: Instant,
    timeout: Duration,
    canceled: &mut dyn FnMut() -> Result<bool, Box<dyn Error>>,
) -> Result<String, Box<dyn Error>> {
    let rules = permissions(access)?;
    let expected_workspace = workspace.canonicalize()?;
    let wire_workspace = wire_workspace(workspace)?;
    require_active(canceled, started, timeout)?;
    let mut server = Server::start(executable, profile, workspace, canceled, started, timeout)?;
    let result: Result<String, Box<dyn Error>> = (|| {
        require_active(canceled, started, timeout)?;
        let info = server.request("/api/info", None, started, timeout)?;
        let server_pid = info["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok());
        if info["version"] != "2.4.2"
            || !server_pid
                .is_some_and(|pid| pid == server.child.id() || server.tree.contains_pid(pid))
        {
            return Err("OPENCODE_SESSION_SERVER_IDENTITY_MISMATCH".into());
        }
        require_active(canceled, started, timeout)?;
        server.confirm_authentication(started, timeout)?;
        require_active(canceled, started, timeout)?;
        let created = server.request(
            "/api/session",
            Some(&json!({
                "title":"HiMind Mission",
                "location":{"directory":wire_workspace},
                "permissions":rules,
            })),
            started,
            timeout,
        )?;
        let id = created["data"]["id"]
            .as_str()
            .filter(|id| {
                id.starts_with("ses_")
                    && id.len() > 4
                    && id.len() <= 128
                    && id[4..].bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
            .ok_or("OPENCODE_SESSION_ID_INVALID")?;
        check_session(&created, id, &expected_workspace, &rules)?;
        require_active(canceled, started, timeout)?;
        let observed = server.request(&format!("/api/session/{id}"), None, started, timeout)?;
        check_session(&observed, id, &expected_workspace, &rules)?;
        Ok(id.to_owned())
    })();
    server.stop()?;
    let session_id = result?;
    require_active(canceled, started, timeout)?;
    Ok(session_id)
}
