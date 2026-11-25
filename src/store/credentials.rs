use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use super::types::{StoredInnerAdminCredentials, StoredSvnConnection};

const UNITY_EDITOR_WORKFLOW_ENV: &str = "unity_art_editor";
const UNREAL_EDITOR_ENV: &str = "HIMIND_UNREAL_EDITOR";
/// DPAPI 保护值的落盘前缀。备份要识别并重新封装这些值，所以它是 crate 内可见的。
pub(crate) const DPAPI_PREFIX: &str = "dpapi:v1:";

pub(crate) fn protected_secret_is_current(value: &str) -> bool {
    value.starts_with(DPAPI_PREFIX)
}

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
struct LocalEditorSettings {
    #[serde(default)]
    unity_editor_path: String,
    #[serde(default)]
    unreal_editor_path: String,
}

pub(crate) fn local_unity_editor_settings() -> Result<Value, Box<dyn Error>> {
    let saved = load_local_editor_settings()?.unity_editor_path;
    let workflow_default_path = unity_editor_environment_path().unwrap_or_default();
    let workflow_default_valid =
        !workflow_default_path.is_empty() && PathBuf::from(&workflow_default_path).is_file();
    let saved_valid = !saved.trim().is_empty() && PathBuf::from(&saved).is_file();
    let discovered_path = if !workflow_default_valid && !saved_valid {
        discovered_unity_editor_path().unwrap_or_default()
    } else {
        String::new()
    };
    let (path, source) = if workflow_default_valid {
        (workflow_default_path.clone(), "environment")
    } else if saved_valid {
        (saved, "agent")
    } else if !discovered_path.is_empty() {
        (discovered_path.clone(), "discovered")
    } else {
        (String::new(), "unset")
    };
    Ok(json!({
        "unity_editor_path": path,
        "workflow_default_path": workflow_default_path,
        "discovered_path": discovered_path,
        "source": source,
        "valid": !path.is_empty() && PathBuf::from(&path).is_file(),
        "unreal": unreal_editor_settings_value()?,
    }))
}

pub(crate) fn configured_unity_editor_path() -> Option<String> {
    let settings = load_local_editor_settings().ok()?;
    let path = settings.unity_editor_path.trim();
    (!path.is_empty() && PathBuf::from(path).is_file()).then(|| path.to_string())
}

pub(crate) fn configured_unreal_editor_path() -> Option<String> {
    let settings = load_local_editor_settings().ok()?;
    let path = settings.unreal_editor_path.trim();
    (!path.is_empty() && PathBuf::from(path).is_file()).then(|| path.to_string())
}

/// Unreal 编辑器没有团队环境变量之外的默认值，这里只描述「当前生效路径」，
/// 让设置页能用和 Unity 一样的口径展示来源。
fn unreal_editor_settings_value() -> Result<Value, Box<dyn Error>> {
    let saved = load_local_editor_settings()?.unreal_editor_path;
    let environment_path = unreal_editor_environment_path().unwrap_or_default();
    let environment_valid =
        !environment_path.is_empty() && PathBuf::from(&environment_path).is_file();
    let saved_valid = !saved.trim().is_empty() && PathBuf::from(&saved).is_file();
    let discovered_path = if !environment_valid && !saved_valid {
        discovered_unreal_editor_path().unwrap_or_default()
    } else {
        String::new()
    };
    let (path, source) = if environment_valid {
        (environment_path.clone(), "environment")
    } else if saved_valid {
        (saved, "agent")
    } else if !discovered_path.is_empty() {
        (discovered_path.clone(), "discovered")
    } else {
        (String::new(), "unset")
    };
    Ok(json!({
        "unreal_editor_path": path,
        "environment_path": environment_path,
        "discovered_path": discovered_path,
        "source": source,
        "valid": !path.is_empty() && PathBuf::from(&path).is_file(),
    }))
}

pub(crate) fn save_local_unity_editor_path(path: &str) -> Result<Value, Box<dyn Error>> {
    save_local_engine_editor_path("unity", path)
}

/// 引擎编辑器路径只覆盖「本机默认值」：团队环境变量优先级更高，不会被这里改写。
pub(crate) fn save_local_engine_editor_path(
    engine: &str,
    path: &str,
) -> Result<Value, Box<dyn Error>> {
    let engine = engine.trim().to_ascii_lowercase();
    let expected = match engine.as_str() {
        "unity" => "Unity.exe",
        "unreal" => "UnrealEditor.exe",
        other => return Err(format!("不支持的引擎类型：{other}").into()),
    };
    let normalized = path.trim();
    if !normalized.is_empty() {
        let editor = PathBuf::from(normalized);
        if !editor.is_file()
            || !editor
                .file_name()
                .and_then(|value| value.to_str())
                .map(|value| value.eq_ignore_ascii_case(expected))
                .unwrap_or(false)
        {
            return Err(format!("请选择有效的 {expected}").into());
        }
    }
    let mut settings = load_local_editor_settings()?;
    if engine == "unity" {
        settings.unity_editor_path = normalized.to_string();
    } else {
        settings.unreal_editor_path = normalized.to_string();
    }
    fs::write(
        editor_settings_path()?,
        serde_json::to_vec_pretty(&settings)?,
    )?;
    local_unity_editor_settings()
}

pub(crate) fn unity_editor_environment_path() -> Option<String> {
    env::var(UNITY_EDITOR_WORKFLOW_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(crate) fn discovered_unity_editor_path() -> Option<String> {
    find_unity_editor_in_roots(&unity_editor_install_roots())
        .map(|path| path.to_string_lossy().to_string())
}

pub(crate) fn unity_editor_path_for_version(version: Option<&str>) -> Option<String> {
    let requested = version.map(str::trim).filter(|value| !value.is_empty());
    let mut candidates = Vec::new();
    if let Some(path) = unity_editor_environment_path() {
        candidates.push(PathBuf::from(path));
    }
    if let Ok(settings) = load_local_editor_settings() {
        if !settings.unity_editor_path.trim().is_empty() {
            candidates.push(PathBuf::from(settings.unity_editor_path));
        }
    }
    candidates.extend(
        unity_editor_install_roots()
            .iter()
            .flat_map(|root| unity_editor_candidates(root)),
    );
    candidates.retain(|path| path.is_file());
    candidates.sort_by(|left, right| left.to_string_lossy().cmp(&right.to_string_lossy()));
    candidates.dedup();
    candidates
        .into_iter()
        .rev()
        .find(|path| requested.is_none_or(|value| unity_editor_path_matches_version(path, value)))
        .map(|path| path.to_string_lossy().to_string())
}

fn unity_editor_path_matches_version(path: &Path, version: &str) -> bool {
    path.components().any(|component| {
        component
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(version)
    })
}

pub(crate) fn unreal_editor_environment_path() -> Option<String> {
    env::var(UNREAL_EDITOR_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(crate) fn discovered_unreal_editor_path() -> Option<String> {
    unreal_editor_candidates()
        .into_iter()
        .max_by(|left, right| left.to_string_lossy().cmp(&right.to_string_lossy()))
        .map(|path| path.to_string_lossy().to_string())
}

fn unreal_editor_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for root in [
        PathBuf::from(r"C:\Program Files\Epic Games"),
        PathBuf::from(r"C:\Program Files (x86)\Epic Games"),
    ] {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path().join(r"Engine\Binaries\Win64\UnrealEditor.exe");
            if path.is_file() {
                candidates.push(path);
            }
        }
    }
    candidates.sort_by(|left, right| left.to_string_lossy().cmp(&right.to_string_lossy()));
    candidates.dedup();
    candidates
}

/// 本机引擎清单只做只读枚举，供设置页展示「装了哪些版本」。
/// 顺序保持稳定，Unity 在前、Unreal 在后，同引擎内按路径排序。
pub(crate) fn engine_installations_value() -> Value {
    let mut items = Vec::new();
    for path in unity_editor_candidates_all() {
        items.push(json!({
            "engine": "unity",
            "version": unity_version_from_path(&path),
            "path": path.to_string_lossy(),
            "source": "discovered",
        }));
    }
    for path in unreal_editor_candidates() {
        items.push(json!({
            "engine": "unreal",
            "version": unreal_version_from_path(&path),
            "path": path.to_string_lossy(),
            "source": "discovered",
        }));
    }
    Value::Array(items)
}

fn unity_editor_candidates_all() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for root in unity_editor_install_roots() {
        for path in unity_editor_candidates(&root) {
            if path.is_file() {
                candidates.push(path);
            }
        }
    }
    candidates.sort_by(|left, right| left.to_string_lossy().cmp(&right.to_string_lossy()));
    candidates.dedup();
    candidates
}

pub(crate) fn unity_version_from_path(path: &Path) -> String {
    for component in path.components().rev() {
        let raw = component.as_os_str().to_string_lossy().to_string();
        if raw.eq_ignore_ascii_case("Editor")
            || raw.eq_ignore_ascii_case("Hub")
            || raw.eq_ignore_ascii_case("Unity.exe")
        {
            continue;
        }
        let value = raw.strip_prefix("Unity ").unwrap_or(&raw);
        if value
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_digit())
            && value.contains('.')
        {
            return value.to_string();
        }
    }
    String::new()
}

fn unreal_version_from_path(path: &Path) -> String {
    for component in path.components().rev() {
        let raw = component.as_os_str().to_string_lossy().to_string();
        if raw.eq_ignore_ascii_case("UnrealEditor.exe")
            || raw.eq_ignore_ascii_case("Win64")
            || raw.eq_ignore_ascii_case("Binaries")
            || raw.eq_ignore_ascii_case("Engine")
        {
            continue;
        }
        let value = raw
            .strip_prefix("UE_")
            .or_else(|| raw.strip_prefix("ue_"))
            .unwrap_or(&raw);
        if value
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_digit())
        {
            return value.to_string();
        }
    }
    String::new()
}

fn find_unity_editor_in_roots(roots: &[PathBuf]) -> Option<PathBuf> {
    roots
        .iter()
        .flat_map(|root| unity_editor_candidates(root))
        .filter(|path| path.is_file())
        .max_by(|left, right| left.to_string_lossy().cmp(&right.to_string_lossy()))
}

fn unity_editor_install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for value in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(path) = env::var_os(value).map(PathBuf::from) {
            roots.push(path);
        }
    }
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        roots.push(local_app_data);
    }
    roots.push(PathBuf::from(r"C:\Program Files"));
    roots.push(PathBuf::from(r"C:\Program Files (x86)"));
    roots
}

fn unity_editor_candidates(root: &Path) -> Vec<PathBuf> {
    let unity_root = root.join("Unity");
    let mut candidates = Vec::new();
    candidates.push(unity_root.join("Editor").join("Unity.exe"));
    for version_root in [unity_root.join("Hub").join("Editor"), unity_root.clone()] {
        if let Ok(entries) = fs::read_dir(version_root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    candidates.push(path.join("Editor").join("Unity.exe"));
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if path.is_dir() && name.starts_with("unity ") {
                candidates.push(path.join("Editor").join("Unity.exe"));
            }
        }
    }
    candidates
}

pub(crate) fn local_login_status_value() -> &'static str {
    if stored_inner_admin_account().is_some() {
        "credentials_configured"
    } else {
        "credentials_missing"
    }
}

pub(crate) fn local_login_status_json() -> Value {
    let account = stored_inner_admin_account();
    let configured = account.is_some();
    json!({
        "status": local_login_status_value(),
        "authenticated": configured,
        "label": if configured { "已保存内网登录" } else { "未登录内网账号" },
        "owner": "agent",
        "account": account,
        "secure_storage": if configured { "agent_local_profile" } else { "not_configured" },
        "login_url": format!("{}/admin/personal/software_code", inner_admin_base())
    })
}

pub(crate) fn save_local_inner_admin_credentials(
    username: &str,
    password: &str,
) -> Result<(), Box<dyn Error>> {
    let normalized_username = username.trim();
    if normalized_username.is_empty() {
        return Err("inner admin username is required".into());
    }
    if password.trim().is_empty() {
        return Err("inner admin password is required".into());
    }
    let encrypted_password = protect_secret_for_current_user(password)?;
    let payload = StoredInnerAdminCredentials {
        username: normalized_username.to_string(),
        encrypted_password,
    };
    let path = inner_admin_credentials_path()?;
    fs::write(path, serde_json::to_vec(&payload)?)?;
    Ok(())
}

pub(crate) fn clear_local_inner_admin_credentials() -> Result<(), Box<dyn Error>> {
    let path = inner_admin_credentials_path()?;
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(crate) fn list_local_svn_connections() -> Result<Vec<StoredSvnConnection>, Box<dyn Error>> {
    let path = svn_connections_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(crate) fn save_local_svn_connection(
    id: &str,
    name: &str,
    base_url: &str,
    username: &str,
    password: &str,
    provider: &str,
) -> Result<(), Box<dyn Error>> {
    let mut connections = list_local_svn_connections()?;
    let encrypted_password = if password.is_empty() {
        connections
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.encrypted_password.clone())
            .ok_or("SVN password is required for a new connection")?
    } else {
        protect_secret_for_current_user(password)?
    };
    let connection = StoredSvnConnection {
        id: id.to_string(),
        name: name.to_string(),
        base_url: base_url.to_string(),
        username: username.to_string(),
        encrypted_password,
        provider: provider.to_string(),
        status: "configured".to_string(),
        last_error: String::new(),
    };
    if let Some(existing) = connections.iter_mut().find(|item| item.id == id) {
        *existing = connection;
    } else {
        connections.push(connection);
    }
    connections.sort_by(|left, right| left.id.cmp(&right.id));
    fs::write(svn_connections_path()?, serde_json::to_vec(&connections)?)?;
    Ok(())
}

pub(crate) fn update_local_svn_connection_status(
    id: &str,
    status: &str,
    last_error: &str,
) -> Result<(), Box<dyn Error>> {
    let mut connections = list_local_svn_connections()?;
    let connection = connections
        .iter_mut()
        .find(|item| item.id == id)
        .ok_or_else(|| format!("SVN connection not found: {id}"))?;
    connection.status = status.to_string();
    connection.last_error = last_error.to_string();
    fs::write(svn_connections_path()?, serde_json::to_vec(&connections)?)?;
    Ok(())
}

pub(crate) fn remove_local_svn_connection(id: &str) -> Result<bool, Box<dyn Error>> {
    let mut connections = list_local_svn_connections()?;
    let previous_len = connections.len();
    connections.retain(|item| item.id != id);
    if connections.len() == previous_len {
        return Ok(false);
    }
    fs::write(svn_connections_path()?, serde_json::to_vec(&connections)?)?;
    Ok(true)
}

pub(crate) fn load_local_svn_connection_secret(
    id: &str,
) -> Result<(StoredSvnConnection, String), Box<dyn Error>> {
    let connection = list_local_svn_connections()?
        .into_iter()
        .find(|item| item.id == id)
        .ok_or_else(|| format!("SVN connection not found: {id}"))?;
    let password = unprotect_secret_for_current_user(&connection.encrypted_password)?;
    Ok((connection, password))
}

pub(crate) fn load_inner_admin_credentials(
    allow_env_fallback: bool,
) -> Result<(String, String), Box<dyn Error>> {
    if allow_env_fallback {
        if let (Ok(username), Ok(password)) = (
            env::var("INNER_ADMIN_USERNAME").or_else(|_| env::var("ANDA_USERNAME")),
            env::var("INNER_ADMIN_PASSWORD").or_else(|_| env::var("ANDA_PASSWORD")),
        ) {
            if !username.trim().is_empty() && !password.trim().is_empty() {
                return Ok((username, password));
            }
        }
    }
    load_local_inner_admin_credentials()
}

fn inner_admin_base() -> String {
    env::var("INNER_ADMIN_BASE_URL")
        .unwrap_or_else(|_| "http://172.16.0.197:8086".to_string())
        .trim_end_matches('/')
        .to_string()
}

fn inner_admin_credentials_path() -> Result<PathBuf, Box<dyn Error>> {
    let dir = crate::store::paths::agent_home();
    fs::create_dir_all(&dir)?;
    Ok(dir.join("inner-admin-credentials.json"))
}

fn svn_connections_path() -> Result<PathBuf, Box<dyn Error>> {
    let dir = crate::store::paths::agent_home();
    fs::create_dir_all(&dir)?;
    Ok(dir.join("svn-connections.json"))
}

fn editor_settings_path() -> Result<PathBuf, Box<dyn Error>> {
    let dir = crate::store::paths::agent_home();
    fs::create_dir_all(&dir)?;
    Ok(dir.join("editor-settings.json"))
}

fn load_local_editor_settings() -> Result<LocalEditorSettings, Box<dyn Error>> {
    let path = editor_settings_path()?;
    if !path.exists() {
        return Ok(LocalEditorSettings::default());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn load_local_inner_admin_credentials() -> Result<(String, String), Box<dyn Error>> {
    let path = inner_admin_credentials_path()?;
    if !path.exists() {
        return Err(
            "请先在 Dashboard 的本地 Agent 应用区域登录内网账号，再执行同步或上传任务".into(),
        );
    }
    let stored: StoredInnerAdminCredentials = serde_json::from_slice(&fs::read(&path)?)?;
    if stored.username.trim().is_empty() {
        return Err("本地 Agent 已保存的内网账号无效，请重新登录".into());
    }
    let password = unprotect_secret_for_current_user(&stored.encrypted_password)?;
    if password.trim().is_empty() {
        return Err("本地 Agent 已保存的内网密码无效，请重新登录".into());
    }
    Ok((stored.username.trim().to_string(), password))
}

fn stored_inner_admin_account() -> Option<String> {
    let path = inner_admin_credentials_path().ok()?;
    let content = fs::read(&path).ok()?;
    let stored: StoredInnerAdminCredentials = serde_json::from_slice(&content).ok()?;
    let username = stored.username.trim();
    if username.is_empty() {
        None
    } else {
        Some(username.to_string())
    }
}

pub(crate) fn protect_secret_for_current_user(secret: &str) -> Result<String, Box<dyn Error>> {
    let protected = crypt_protect(secret)?;
    Ok(format!("{DPAPI_PREFIX}{}", STANDARD.encode(protected)))
}

/// DPAPI-protect arbitrary bytes with an explicit data description.
///
/// HiMind's own credential files wrap UTF-16 text, but foreign credential
/// stores have their own on-disk contract. The SVN CLI's `auth/svn.simple`
/// cache stores the password as raw UTF-8 bytes and stamps the blob with the
/// description `auth_svn.simple.wincrypt`, which it verifies before use, so
/// seeding that cache needs a byte-level entry point.
pub(crate) fn protect_bytes_for_current_user(
    bytes: &[u8],
    description: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    crypt_protect_bytes(bytes, description)
}

#[cfg(test)]
static TEST_UNPROTECT_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) fn test_unprotect_calls() -> usize {
    TEST_UNPROTECT_CALLS.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
static TEST_FAIL_NEXT_UNPROTECT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg(test)]
pub(crate) fn test_fail_next_unprotect() {
    TEST_FAIL_NEXT_UNPROTECT.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn unprotect_secret_for_current_user(secret: &str) -> Result<String, Box<dyn Error>> {
    #[cfg(test)]
    TEST_UNPROTECT_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    #[cfg(test)]
    if TEST_FAIL_NEXT_UNPROTECT.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return Err("fixture unprotect unavailable".into());
    }
    let blob = if let Some(encoded) = secret.strip_prefix(DPAPI_PREFIX) {
        STANDARD.decode(encoded.trim())?
    } else {
        decode_legacy_dpapi_hex(secret)?
    };
    crypt_unprotect(&blob)
}

fn decode_legacy_dpapi_hex(value: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let value = value.trim();
    if value.is_empty()
        || value.len() % 2 != 0
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("unsupported protected credential format".into());
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().chunks_exact(2) {
        let pair = std::str::from_utf8(pair)?;
        bytes.push(u8::from_str_radix(pair, 16)?);
    }
    Ok(bytes)
}

#[cfg(windows)]
fn crypt_protect(secret: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut plaintext = secret
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let input = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len().try_into()?,
        pbData: plaintext.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let succeeded = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    plaintext.fill(0);
    if succeeded == 0 {
        return Err(format!(
            "failed to protect local credential: {}",
            std::io::Error::last_os_error()
        )
        .into());
    }
    let protected = unsafe {
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        bytes
    };
    Ok(protected)
}

#[cfg(windows)]
fn crypt_protect_bytes(bytes: &[u8], description: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut plaintext = bytes.to_vec();
    let description: Vec<u16> = description.encode_utf16().chain([0]).collect();
    let input = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len().try_into()?,
        pbData: plaintext.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let succeeded = unsafe {
        CryptProtectData(
            &input,
            description.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    plaintext.fill(0);
    if succeeded == 0 {
        return Err(format!(
            "failed to protect local credential: {}",
            std::io::Error::last_os_error()
        )
        .into());
    }
    let protected = unsafe {
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        bytes
    };
    Ok(protected)
}

#[cfg(windows)]
fn crypt_unprotect(protected: &[u8]) -> Result<String, Box<dyn Error>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: protected.len().try_into()?,
        pbData: protected.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let succeeded = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if succeeded == 0 {
        return Err(format!(
            "failed to unprotect local credential: {}",
            std::io::Error::last_os_error()
        )
        .into());
    }
    let result = unsafe {
        let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let words = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        let decoded = String::from_utf16(&words);
        bytes.fill(0);
        LocalFree(output.pbData.cast());
        decoded?
    };
    Ok(result)
}

#[cfg(not(windows))]
fn crypt_protect(_secret: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    Err("Windows DPAPI is unavailable on this platform".into())
}

#[cfg(not(windows))]
fn crypt_protect_bytes(_bytes: &[u8], _description: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    Err("Windows DPAPI is unavailable on this platform".into())
}

#[cfg(not(windows))]
fn crypt_unprotect(_protected: &[u8]) -> Result<String, Box<dyn Error>> {
    Err("Windows DPAPI is unavailable on this platform".into())
}

#[cfg(test)]
mod credential_tests {
    use super::{
        decode_legacy_dpapi_hex, find_unity_editor_in_roots, protect_secret_for_current_user,
        unprotect_secret_for_current_user, DPAPI_PREFIX,
    };
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn legacy_dpapi_hex_decoder_is_strict() {
        assert_eq!(
            decode_legacy_dpapi_hex("00a1FF").unwrap(),
            vec![0, 0xa1, 0xff]
        );
        assert!(decode_legacy_dpapi_hex("not-hex").is_err());
        assert!(decode_legacy_dpapi_hex("abc").is_err());
    }

    #[test]
    fn discovers_unity_editor_from_conventional_windows_layouts() {
        let root = std::env::temp_dir().join(format!(
            "himind-unity-discovery-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let older = root
            .join("Unity")
            .join("Hub")
            .join("Editor")
            .join("2022.3.15f1")
            .join("Editor")
            .join("Unity.exe");
        let expected = root
            .join("Unity")
            .join("Hub")
            .join("Editor")
            .join("6000.0.1f1")
            .join("Editor")
            .join("Unity.exe");
        fs::create_dir_all(older.parent().unwrap()).unwrap();
        fs::write(&older, b"unity").unwrap();
        fs::create_dir_all(expected.parent().unwrap()).unwrap();
        fs::write(&expected, b"unity").unwrap();
        assert_eq!(find_unity_editor_in_roots(&[root.clone()]), Some(expected));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn native_dpapi_round_trip_uses_versioned_format() {
        let protected = protect_secret_for_current_user("HiMind-test-凭据").unwrap();
        assert!(protected.starts_with(DPAPI_PREFIX));
        assert_eq!(
            unprotect_secret_for_current_user(&protected).unwrap(),
            "HiMind-test-凭据"
        );
    }
}
