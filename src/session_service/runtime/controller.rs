//! Same-user, profile/workspace-scoped discovery for native runtime owners.
//! Endpoints and bearer tokens are generated here, never accepted from callers.
use fs4::fs_std::FileExt;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    pid: u32,
    started_at: u64,
    profile: String,
    provider: String,
    workspace: String,
    protected_endpoint: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Client {
    port: u16,
    token: String,
}

fn record_path(provider: &str, workspace: &str) -> Result<(PathBuf, String), String> {
    let workspace = crate::workspace_registry::normalize_path(workspace)?;
    let key = if cfg!(windows) {
        workspace.to_ascii_lowercase()
    } else {
        workspace.clone()
    };
    let key = format!(
        "{:x}",
        Sha256::digest(
            format!("{}:{provider}:{key}", crate::store::paths::profile_name()).as_bytes()
        )
    );
    Ok((
        crate::store::paths::agent_home()
            .join("runtime/session-controllers")
            .join(format!("{key}.json")),
        workspace,
    ))
}

fn restore(
    path: &std::path::Path,
    provider: &str,
    workspace: &str,
) -> Result<Option<Client>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| "SESSION_CONTROLLER_RECORD_INVALID")?;
    if !meta.is_file() || meta.len() > 16 * 1024 {
        return Err("SESSION_CONTROLLER_RECORD_INVALID".into());
    }
    let record: Record = serde_json::from_slice(
        &std::fs::read(path).map_err(|_| "SESSION_CONTROLLER_RECORD_INVALID")?,
    )
    .map_err(|_| "SESSION_CONTROLLER_RECORD_INVALID")?;
    if record.version != 1
        || record.profile != crate::store::paths::profile_name()
        || record.provider != provider
        || !crate::workspace_registry::paths_equal(&record.workspace, workspace)
    {
        return Err("SESSION_CONTROLLER_SCOPE_MISMATCH".into());
    }
    if !crate::mcp_ipc::process_is_alive(record.pid)
        || crate::mcp_ipc::process_started_at_unix(record.pid) != Some(record.started_at)
    {
        return Ok(None);
    }
    let decoded =
        crate::store::credentials::unprotect_secret_for_current_user(&record.protected_endpoint)
            .map_err(|_| "SESSION_CONTROLLER_RECORD_INVALID")?;
    let client: Client =
        serde_json::from_str(&decoded).map_err(|_| "SESSION_CONTROLLER_RECORD_INVALID")?;
    if client.port == 0
        || client.token.len() != 64
        || !client.token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("SESSION_CONTROLLER_RECORD_INVALID".into());
    }
    Ok(Some(client))
}

/// The factory starts one owning worker and reports readiness only after its
/// runtime transport initializes. The per-workspace file lock spans publication.
pub(super) fn resolve(
    provider: &str,
    workspace: &str,
    spawn: impl FnOnce(TcpListener, String, Arc<AtomicBool>, mpsc::Sender<Result<(), String>>),
) -> Result<Client, String> {
    let (path, workspace) = record_path(provider, workspace)?;
    std::fs::create_dir_all(path.parent().ok_or("SESSION_CONTROLLER_PATH_INVALID")?)
        .map_err(|_| "SESSION_CONTROLLER_PATH_INVALID")?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|_| "SESSION_CONTROLLER_LOCK_FAILED")?;
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        match FileExt::try_lock_exclusive(&lock) {
            Ok(true) => break,
            Ok(false) => {
                if Instant::now() >= deadline {
                    return Err("SESSION_CONTROLLER_STARTUP_BUSY".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return Err("SESSION_CONTROLLER_LOCK_FAILED".into()),
        }
    }
    if let Some(client) = restore(&path, provider, &workspace)? {
        return Ok(client);
    }
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|_| "SESSION_CONTROLLER_BIND_FAILED")?;
    listener
        .set_nonblocking(true)
        .map_err(|_| "SESSION_CONTROLLER_BIND_FAILED")?;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| "SESSION_CONTROLLER_TOKEN_FAILED")?;
    let client = Client {
        port: listener
            .local_addr()
            .map_err(|_| "SESSION_CONTROLLER_BIND_FAILED")?
            .port(),
        token: bytes.iter().map(|b| format!("{b:02x}")).collect(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = mpsc::channel();
    spawn(listener, client.token.clone(), stop.clone(), sender);
    match receiver.recv_timeout(Duration::from_secs(35)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            stop.store(true, Ordering::Release);
            return Err(error);
        }
        Err(_) => {
            stop.store(true, Ordering::Release);
            return Err("SESSION_CONTROLLER_STARTUP_TIMEOUT".into());
        }
    }
    let record = (|| {
        let protected = crate::store::credentials::protect_secret_for_current_user(
            &serde_json::to_string(&client).map_err(|_| "SESSION_CONTROLLER_PUBLISH_FAILED")?,
        )
        .map_err(|_| "SESSION_CONTROLLER_PUBLISH_FAILED")?;
        let record = Record {
            version: 1,
            pid: std::process::id(),
            started_at: crate::mcp_ipc::process_started_at_unix(std::process::id())
                .ok_or("SESSION_CONTROLLER_PUBLISH_FAILED")?,
            profile: crate::store::paths::profile_name(),
            provider: provider.into(),
            workspace,
            protected_endpoint: protected,
        };
        crate::store::atomic_file::write_without_backup(
            &path,
            &serde_json::to_vec(&record).map_err(|_| "SESSION_CONTROLLER_PUBLISH_FAILED")?,
        )
        .map_err(|_| "SESSION_CONTROLLER_PUBLISH_FAILED")
    })();
    if let Err(error) = record {
        stop.store(true, Ordering::Release);
        return Err(error.into());
    }
    Ok(client)
}

pub(super) fn unpublish(provider: &str, workspace: &str, token: &str) {
    let Ok((path, _)) = record_path(provider, workspace) else {
        return;
    };
    // Only remove our own current identity; another owner may already have
    // replaced a stale record after our process startup failed.
    let ours = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Record>(&b).ok())
        .is_some_and(|r| {
            r.pid == std::process::id()
                && crate::mcp_ipc::process_started_at_unix(r.pid) == Some(r.started_at)
                && crate::store::credentials::unprotect_secret_for_current_user(
                    &r.protected_endpoint,
                )
                .ok()
                .and_then(|raw| serde_json::from_str::<Client>(&raw).ok())
                .is_some_and(|client| client.token == token)
        });
    if ours {
        let _ = std::fs::remove_file(path);
    }
}

pub(crate) fn is_available(provider: &str, workspace: &str) -> bool {
    record_path(provider, workspace)
        .ok()
        .is_some_and(|(path, normalized)| {
            restore(&path, provider, &normalized)
                .ok()
                .flatten()
                .is_some()
        })
}

pub(super) fn existing(provider: &str, workspace: &str) -> Option<Client> {
    let (path, workspace) = record_path(provider, workspace).ok()?;
    restore(&path, provider, &workspace).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn scoped_controller_protects_reference_reuses_owner_and_rejects_unauthorized_browser_calls() {
        let workspace = std::env::temp_dir().join(format!(
            "himind-controller-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = crate::extension_workspace::display_path(&workspace);
        let mut worker = None;
        let mut stop_handle = None;
        let called = Arc::new(AtomicUsize::new(0));
        let count = called.clone();
        let worker_workspace = workspace.clone();
        let client = resolve(
            "fixture.codex",
            &workspace,
            |listener, token, stop, ready| {
                stop_handle = Some(stop.clone());
                worker = Some(std::thread::spawn(move || {
                    let handler: Handler = Arc::new(move |value| {
                        count.fetch_add(1, Ordering::Relaxed);
                        Ok(value)
                    });
                    ready.send(Ok(())).unwrap();
                    while !stop.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let _ = serve(stream, &token, &handler);
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(Duration::from_millis(10))
                            }
                            Err(_) => break,
                        }
                    }
                    unpublish("fixture.codex", &worker_workspace, &token);
                }));
            },
        )
        .unwrap();
        let (path, normalized) = record_path("fixture.codex", &workspace).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(&client.token));
        let reused = resolve("fixture.codex", &workspace, |_, _, _, _| {
            panic!("must reuse current owner")
        })
        .unwrap();
        assert_eq!(client.port, reused.port);
        assert_eq!(
            client.call(json!({"operation":"echo"})).unwrap()["operation"],
            "echo"
        );
        let forged = Client {
            port: client.port,
            token: "0".repeat(64),
        };
        assert_eq!(
            forged.call(json!({})).unwrap_err(),
            "SESSION_CONTROLLER_REJECTED"
        );
        // Exercise the local controller, regardless of host proxy settings.
        let origin = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{}/v1/control", client.port))
            .bearer_auth(&client.token)
            .header("Origin", "http://untrusted.example")
            .json(&json!({}))
            .send()
            .unwrap();
        assert_eq!(origin.status().as_u16(), 403);
        assert_eq!(called.load(Ordering::Relaxed), 1);
        let mut foreign: Record = serde_json::from_str(&raw).unwrap();
        foreign.profile = "foreign-profile".into();
        std::fs::write(&path, serde_json::to_vec(&foreign).unwrap()).unwrap();
        assert!(restore(&path, "fixture.codex", &normalized).is_err());
        foreign.profile = crate::store::paths::profile_name();
        foreign.started_at = 0;
        std::fs::write(&path, serde_json::to_vec(&foreign).unwrap()).unwrap();
        assert!(restore(&path, "fixture.codex", &normalized)
            .unwrap()
            .is_none());
        std::fs::write(&path, &raw).unwrap();
        unpublish("fixture.codex", &workspace, "wrong-generation-token");
        assert!(path.exists());
        stop_handle.unwrap().store(true, Ordering::Release);
        worker.unwrap().join().unwrap();
        assert!(!path.exists());
    }
}

impl Client {
    pub(super) fn call(&self, input: Value) -> Result<Value, String> {
        self.call_with_timeout(input, Duration::from_secs(35))
    }

    pub(super) fn call_with_timeout(
        &self,
        input: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if serde_json::to_vec(&input)
            .map_err(|_| "SESSION_CONTROLLER_INPUT_INVALID")?
            .len()
            > 256 * 1024
        {
            return Err("SESSION_CONTROLLER_INPUT_INVALID".into());
        }
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|_| "SESSION_CONTROLLER_UNAVAILABLE")?;
        let response = client
            .post(format!("http://127.0.0.1:{}/v1/control", self.port))
            .bearer_auth(&self.token)
            .json(&input)
            .send()
            .map_err(|_| "SESSION_CONTROLLER_UNAVAILABLE")?;
        if !response.status().is_success() {
            return Err("SESSION_CONTROLLER_REJECTED".into());
        }
        let mut bytes = Vec::new();
        response
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "SESSION_CONTROLLER_RESPONSE_INVALID")?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("SESSION_CONTROLLER_RESPONSE_TOO_LARGE".into());
        }
        let body: Value =
            serde_json::from_slice(&bytes).map_err(|_| "SESSION_CONTROLLER_RESPONSE_INVALID")?;
        if body.get("ok").and_then(Value::as_bool) == Some(true) {
            return body
                .get("result")
                .cloned()
                .ok_or_else(|| "SESSION_CONTROLLER_RESPONSE_INVALID".into());
        }
        let error = body
            .get("error")
            .and_then(Value::as_str)
            .filter(|e| e.len() <= 128 && e.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
            .unwrap_or("SESSION_CONTROLLER_COMMAND_FAILED");
        Err(error.into())
    }
}

pub(super) type Handler = Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync>;

pub(super) fn serve(mut stream: TcpStream, token: &str, handler: &Handler) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let (body_start, length) = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::other("controller request ended"));
        }
        data.extend_from_slice(&chunk[..n]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            if end > 16 * 1024 {
                return Err(std::io::Error::other("controller header limit"));
            }
            let header = std::str::from_utf8(&data[..end])
                .map_err(|_| std::io::Error::other("controller header invalid"))?;
            let headers: Vec<_> = header
                .lines()
                .skip(1)
                .filter_map(|line| line.split_once(':'))
                .collect();
            let auth: Vec<_> = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .collect();
            let valid = header.lines().next() == Some("POST /v1/control HTTP/1.1")
                && auth.len() == 1
                && Sha256::digest(auth[0].1.trim().as_bytes())
                    == Sha256::digest(format!("Bearer {token}").as_bytes())
                && !headers.iter().any(|(k, _)| {
                    k.eq_ignore_ascii_case("origin") || k.eq_ignore_ascii_case("transfer-encoding")
                });
            if !valid {
                stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )?;
                return Ok(());
            }
            let lengths: Vec<_> = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .collect();
            if lengths.len() != 1 {
                return Err(std::io::Error::other("controller body invalid"));
            }
            let length: usize = lengths[0]
                .1
                .trim()
                .parse()
                .map_err(|_| std::io::Error::other("controller body invalid"))?;
            if length > 256 * 1024 {
                return Err(std::io::Error::other("controller body limit"));
            }
            break (end + 4, length);
        }
        if data.len() > 16 * 1024 {
            return Err(std::io::Error::other("controller header limit"));
        }
    };
    while data.len() < body_start + length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::other("controller body ended"));
        }
        data.extend_from_slice(&chunk[..n]);
    }
    let input = serde_json::from_slice(&data[body_start..body_start + length]);
    let response = match input {
        Ok(input) => match handler(input) {
            Ok(result) => json!({"ok":true,"result":result}),
            Err(error) => json!({"ok":false,"error":error}),
        },
        Err(_) => json!({"ok":false,"error":"SESSION_CONTROLLER_INPUT_INVALID"}),
    };
    let mut body = serde_json::to_vec(&response)
        .map_err(|_| std::io::Error::other("controller response invalid"))?;
    if body.len() > 4 * 1024 * 1024 {
        body = br#"{"ok":false,"error":"SESSION_CONTROLLER_RESPONSE_TOO_LARGE"}"#.to_vec();
    }
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len())?;
    stream.write_all(&body)
}
