//! GitHub 分发落点。
//!
//! 落点定义为「tag + Release + 构建好的制品资产 + 发布清单」：插件 entry 指向
//! 编译产物，所以不能用源码树分发。tag 不可变，因此冲突时直接失败，不覆盖。

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::store::github_credentials;

pub(crate) const RELEASE_MANIFEST_SCHEMA: &str = "himind_extension_release.v1";
const DEFAULT_API_BASE: &str = "https://api.github.com";
const USER_AGENT: &str = "himind-agent";
const API_VERSION: &str = "2022-11-28";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TagDecision {
    Create,
    Reuse,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssetDecision {
    Upload,
    Skip,
    Conflict,
}

/// 制品扩展名与制品类型一一对应，避免同一 ID 的插件包与技能包在同一次发布里重名。
pub(crate) fn asset_extension(kind: &str) -> Result<&'static str, Box<dyn Error>> {
    match kind.trim() {
        "plugin" => Ok("hmpkg"),
        "skill" => Ok("hmskill"),
        "workflow" => Ok("hmwf"),
        "expert" => Ok("hmexpert"),
        other => Err(format!("扩展类型无效: {other}").into()),
    }
}

/// tag 命名：`<kind>/<id>@<version>`。聚合仓库下多扩展互不冲突，
/// 与精确 pin、溯源一一对应。
pub(crate) fn tag_name(kind: &str, id: &str, version: &str) -> Result<String, Box<dyn Error>> {
    ensure_tag_safe(kind)?;
    ensure_tag_safe(id)?;
    ensure_tag_safe(version)?;
    Ok(format!("{}/{id}@{version}", kind.trim()))
}

pub(crate) fn asset_name(kind: &str, id: &str, version: &str) -> Result<String, Box<dyn Error>> {
    Ok(format!("{id}-{version}.{}", asset_extension(kind)?))
}

pub(crate) fn manifest_name(id: &str, version: &str) -> String {
    format!("{id}@{version}.json")
}

/// Keep the standalone Workflow lock asset name byte-for-byte compatible with
/// the extension repository's releaseplan.Plan.LockName contract.
pub(crate) fn workflow_lock_name(id: &str, version: &str) -> String {
    format!("{id}-{version}.extension-lock.json")
}

/// 归一化仓库标识：项目里可能存着完整 URL，而 GitHub API 路径只接受 `owner/repo`。
pub(crate) fn normalize_repository_slug(repository: &str) -> Result<String, Box<dyn Error>> {
    let value = repository.trim().trim_end_matches('/');
    if value.is_empty() {
        return Err("GitHub 仓库不能为空".into());
    }
    let path = if let Some(rest) = value
        .strip_prefix("https://github.com/")
        .or_else(|| value.strip_prefix("http://github.com/"))
        .or_else(|| value.strip_prefix("git@github.com:"))
    {
        rest
    } else if value.contains("://") || value.contains('@') {
        return Err(format!("只支持 github.com 仓库地址，请改用 owner/repo 形式: {value}").into());
    } else {
        value
    };
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    let owner = segments.next().unwrap_or_default();
    let name = segments.next().unwrap_or_default();
    if owner.is_empty() || name.is_empty() || segments.next().is_some() {
        return Err(format!("GitHub 仓库必须是 owner/repo 形式: {value}").into());
    }
    Ok(format!("{owner}/{name}"))
}

/// tag 会进入 git ref，禁止空格、`~^:?*[\`、`..`、`@{`、以 `/` 开头或结尾等。
fn ensure_tag_safe(value: &str) -> Result<(), Box<dyn Error>> {
    let value = value.trim();
    if value.is_empty() {
        return Err("tag 组成不能为空".into());
    }
    let invalid = value.is_empty()
        || value.starts_with('/')
        || value.ends_with('/')
        || value.ends_with('.')
        || value.contains("..")
        || value.contains("@{")
        || value.contains("//")
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || "~^:?*[\\".contains(ch) || ch.is_control());
    if invalid {
        return Err(format!("tag 包含非法字符: {value}").into());
    }
    Ok(())
}

/// 已存在同名 tag 时的判定：指向同一提交才允许复用，否则是版本占用。
pub(crate) fn decide_tag(existing_commit: Option<&str>, expected_commit: &str) -> TagDecision {
    match existing_commit
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None => TagDecision::Create,
        Some(existing) => {
            let expected = expected_commit.trim();
            if expected.is_empty() || existing.eq_ignore_ascii_case(expected) {
                TagDecision::Reuse
            } else {
                TagDecision::Conflict
            }
        }
    }
}

/// 待判定资产的本地身份。
#[derive(Debug, Clone, Copy)]
pub(crate) struct AssetIdentity<'a> {
    pub name: &'a str,
    pub sha256: &'a str,
}

/// 台账基线：上一次发布（或尝试）留下的事实。
#[derive(Debug, Clone, Copy)]
pub(crate) struct LedgerBaseline<'a> {
    pub asset_name: &'a str,
    pub sha256: &'a str,
    pub published: bool,
}

/// 已存在同名 Release 资产时的判定。
///
/// 判据按可靠性排序：
/// 1. **服务端摘要**（`digest: sha256:…`）与本地制品摘要一致 → 内容已在位，跳过。
///    这一条同时覆盖「上传成功但响应超时」的真实场景：资产其实已经建好，重试不该报冲突。
/// 2. 老版本 GitHub 不返回 `digest` 时，退回台账：主制品名与批次摘要都对得上，
///    或该版本已标记发布（清单等同批文件）→ 跳过。
/// 3. 其余情况一律冲突，宁可失败也不覆盖别人已经发布的制品。
pub(crate) fn decide_asset(
    existing: &[GithubAssetRef],
    local: AssetIdentity<'_>,
    batch_sha256: &str,
    baseline: &LedgerBaseline<'_>,
) -> AssetDecision {
    let Some(remote) = existing.iter().find(|asset| asset.name == local.name) else {
        return AssetDecision::Upload;
    };
    let remote_digest = remote
        .digest
        .trim()
        .strip_prefix("sha256:")
        .unwrap_or(remote.digest.trim());
    // 服务端摘要存在时它就是权威结论：一致即跳过，不一致即冲突，不再回退台账——
    // 否则「远端是别的内容、台账却说发过」会被错误放行。
    if !remote_digest.is_empty() {
        return if remote_digest.eq_ignore_ascii_case(local.sha256.trim()) {
            AssetDecision::Skip
        } else {
            AssetDecision::Conflict
        };
    }
    let previous = baseline.sha256.trim();
    let batch_matches = !previous.is_empty() && previous.eq_ignore_ascii_case(batch_sha256.trim());
    if batch_matches && (local.name == baseline.asset_name.trim() || baseline.published) {
        return AssetDecision::Skip;
    }
    AssetDecision::Conflict
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GithubIdentity {
    pub login: String,
    pub id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GithubRepositoryInfo {
    pub full_name: String,
    pub default_branch: String,
    pub can_push: bool,
    pub private: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GithubAssetRef {
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub browser_download_url: String,
    /// GitHub 返回的 `sha256:<hex>` 内容摘要，是幂等判定最可靠的依据。
    #[serde(default)]
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GithubReleaseRef {
    pub id: u64,
    pub tag_name: String,
    #[serde(default)]
    pub html_url: String,
    /// 上传地址含 `{?name,label}` 模板，取用前需要剥离。
    #[serde(default)]
    pub upload_url: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub assets: Vec<GithubAssetRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GithubArtifact {
    pub name: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
    pub content_type: String,
}

/// 一次 GitHub 发布所需的全部输入。`commit` 为空时按分支 HEAD 解析。
#[derive(Debug, Clone)]
pub(crate) struct GithubPublishPlan {
    pub kind: String,
    pub id: String,
    pub version: String,
    pub repository: String,
    pub commit: String,
    pub branch: String,
    pub release_name: String,
    pub release_notes: String,
    pub channel: String,
    pub prerelease: bool,
    pub artifacts: Vec<GithubArtifact>,
    /// 制品分离签名元数据。None 表示本机未配置签名私钥，这次按未签名发布。
    pub signature: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GithubPublishOutcome {
    pub repository: String,
    pub tag: String,
    pub release_id: String,
    pub html_url: String,
    #[serde(default)]
    pub published_at: String,
    pub commit: String,
    pub asset_name: String,
    pub sha256: String,
    pub size_bytes: u64,
    /// 已存在且摘要一致、本次跳过的资产名。
    #[serde(default)]
    pub reused_assets: Vec<String>,
}

/// 上一次发布留在台账里的事实，用于判断能否复用已有 tag / Release / 资产。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PreviousRelease {
    /// 台账记录的主制品名。
    pub asset_name: String,
    /// 台账记录的主制品摘要，充当这次发布的「批次身份」。
    pub sha256: String,
    /// 台账是否已经标记为已发布。
    pub published: bool,
}

/// 构造发布清单。清单是消费侧唯一事实源：它同时承载制品摘要与依赖精确 pin。
///
/// 清单**不含发布时间**：同一版本重复发布会得到完全相同的字节，这是幂等重试与
/// 内容寻址的前提；权威发布时间由 GitHub Release 与本机台账各自记录。
pub(crate) fn build_release_manifest(
    plan: &GithubPublishPlan,
    tag: &str,
    artifact: &GithubArtifact,
    icon: Option<&GithubArtifact>,
    dependencies: &Value,
    min_agent_version: &str,
) -> Value {
    let mut manifest = json!({
        "schema_version": RELEASE_MANIFEST_SCHEMA,
        "repository": plan.repository,
        "tag": tag,
        "kind": plan.kind,
        "id": plan.id,
        "version": plan.version,
        "channel": plan.channel,
        "source_commit": plan.commit,
        "min_agent_version": min_agent_version,
        "artifact": {
            "name": artifact.name,
            "size_bytes": artifact.size_bytes,
            "sha256": artifact.sha256,
        },
        "dependencies": dependencies,
    });
    // 签名只在配置了私钥时出现：消费侧看到该字段就必须校验通过，看不到则按未签名
    // 制品处理。这样「有没有签名」在清单里是显式事实，而不是靠某个开关推断。
    if let Some(icon) = icon {
        if let Some(object) = manifest.as_object_mut() {
            object.insert(
                "icon".to_string(),
                json!({
                    "file_name": icon.name,
                    "size_bytes": icon.size_bytes,
                    "sha256": icon.sha256,
                    "content_type": icon.content_type,
                }),
            );
        }
    }
    if let Some(signature) = plan.signature.clone() {
        if let Some(object) = manifest.as_object_mut() {
            object.insert("signature".to_string(), signature);
        }
    }
    manifest
}

pub(crate) struct GithubClient {
    client: reqwest::blocking::Client,
    api_base: String,
    token: String,
}

impl GithubClient {
    /// `token` 为 `None` 时不带认证头，用于公开仓库的只读读取。
    pub(crate) fn new(token: Option<&str>) -> Result<Self, Box<dyn Error>> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(Self {
            client,
            api_base: api_base(),
            token: token.unwrap_or_default().to_string(),
        })
    }

    pub(crate) fn get(&self, path: &str) -> reqwest::blocking::RequestBuilder {
        let request = self
            .client
            .get(format!("{}{}", self.api_base, path))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .header("User-Agent", USER_AGENT);
        if self.token.is_empty() {
            request
        } else {
            request.bearer_auth(&self.token)
        }
    }

    pub(crate) fn post(&self, path: &str) -> reqwest::blocking::RequestBuilder {
        let request = self
            .client
            .post(format!("{}{}", self.api_base, path))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .header("User-Agent", USER_AGENT);
        if self.token.is_empty() {
            request
        } else {
            request.bearer_auth(&self.token)
        }
    }

    pub(crate) fn put(&self, path: &str) -> reqwest::blocking::RequestBuilder {
        let request = self
            .client
            .put(format!("{}{}", self.api_base, path))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .header("User-Agent", USER_AGENT);
        if self.token.is_empty() {
            request
        } else {
            request.bearer_auth(&self.token)
        }
    }
}

fn api_base() -> String {
    std::env::var("HIMIND_GITHUB_API_BASE")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_API_BASE.to_string())
}

/// GitHub 返回的错误里绝不带上 token；这里只透出状态码与 GitHub 的消息体。
fn describe_failure(status: reqwest::StatusCode, body: &str, action: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.trim().chars().take(200).collect());
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return format!("{action}失败：GitHub 拒绝了凭据（401），请重新授权。{message}");
    }
    if status == reqwest::StatusCode::FORBIDDEN {
        return format!(
            "{action}失败：凭据权限不足（403），需要 Contents: Read and write。{message}"
        );
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return format!(
            "{action}失败：GitHub 未找到目标（404），请确认仓库地址与凭据可见范围。{message}"
        );
    }
    format!("{action}失败：GitHub 返回 {}。{message}", status.as_u16())
}

pub(crate) fn verify_token(token: &str) -> Result<GithubIdentity, Box<dyn Error>> {
    let client = GithubClient::new(Some(token))?;
    parse_identity(client.get("/user").send()?)
}

fn parse_identity(response: reqwest::blocking::Response) -> Result<GithubIdentity, Box<dyn Error>> {
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, "校验 GitHub 凭据").into());
    }
    let value: Value = serde_json::from_str(&body)?;
    Ok(GithubIdentity {
        login: value
            .get("login")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        id: value.get("id").and_then(Value::as_u64).unwrap_or_default(),
    })
}

pub(crate) fn repository_info(
    token: &str,
    repository: &str,
) -> Result<GithubRepositoryInfo, Box<dyn Error>> {
    let client = GithubClient::new(Some(token))?;
    let slug = normalize_repository_slug(repository)?;
    repository_info_with_capability(
        &client,
        &slug,
        crate::store::github_credentials::cached_contents_write().unwrap_or(None),
    )
}

/// 写权限判定。安装令牌与个人令牌的判据不同：
/// - 个人令牌 / 用户令牌：`GET /repos/{slug}` 的 `permissions.push`。
/// - 安装令牌：`permissions` 字段恒为 false（它只反映登录用户），因此改用「签发安装
///   令牌时响应里的 contents 权限」+「该仓库是否在安装覆盖范围内」两个事实。
pub(crate) fn decide_can_push(
    installation_contents_write: Option<bool>,
    repo_permissions_push: bool,
    covered_by_installation: bool,
) -> bool {
    match installation_contents_write {
        Some(write) => write && covered_by_installation,
        None => repo_permissions_push,
    }
}

fn repository_info_with_capability(
    client: &GithubClient,
    slug: &str,
    installation_contents_write: Option<bool>,
) -> Result<GithubRepositoryInfo, Box<dyn Error>> {
    let mut info = repository_status(client, slug)?;
    if installation_contents_write.is_some() {
        // 安装令牌：再确认仓库确实在这个安装的覆盖范围内。
        info.can_push = decide_can_push(
            installation_contents_write,
            info.can_push,
            installation_covers_repository(client, slug)?,
        );
    }
    Ok(info)
}

/// 指定的 App 安装是否覆盖该仓库。
fn installation_covers_repository(
    client: &GithubClient,
    slug: &str,
) -> Result<bool, Box<dyn Error>> {
    const PAGE_SIZE: usize = 100;
    const MAX_PAGES: usize = 10;
    for page in 1..=MAX_PAGES {
        let response = client
            .get(&format!(
                "/installation/repositories?per_page={PAGE_SIZE}&page={page}"
            ))
            .send()?;
        let status = response.status();
        let body = response.text()?;
        if !status.is_success() {
            return Err(describe_failure(status, &body, "读取安装覆盖的仓库").into());
        }
        let value: Value = serde_json::from_str(&body)?;
        let repositories = value
            .get("repositories")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if repositories.iter().any(|repository| {
            repository
                .get("full_name")
                .and_then(Value::as_str)
                .map(|name| name.eq_ignore_ascii_case(slug))
                .unwrap_or(false)
        }) {
            return Ok(true);
        }
        if repositories.len() < PAGE_SIZE {
            return Ok(false);
        }
    }
    Ok(false)
}

fn repository_status(
    client: &GithubClient,
    repository: &str,
) -> Result<GithubRepositoryInfo, Box<dyn Error>> {
    let response = client.get(&format!("/repos/{repository}")).send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, "读取 GitHub 仓库").into());
    }
    let value: Value = serde_json::from_str(&body)?;
    Ok(GithubRepositoryInfo {
        full_name: value
            .get("full_name")
            .and_then(Value::as_str)
            .unwrap_or(repository)
            .to_string(),
        default_branch: value
            .get("default_branch")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        can_push: value
            .get("permissions")
            .and_then(|permissions| permissions.get("push"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        private: value
            .get("private")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn resolve_commit(
    client: &GithubClient,
    repository: &str,
    reference: &str,
) -> Result<String, Box<dyn Error>> {
    let response = client
        .get(&format!("/repos/{repository}/commits/{reference}"))
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, "解析发布提交").into());
    }
    let value: Value = serde_json::from_str(&body)?;
    value
        .get("sha")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "GitHub 未返回提交 SHA".into())
}

/// 读取 tag 指向的提交。轻量标签直接给提交 SHA；附注标签需要再取一次对象。
fn tag_commit(
    client: &GithubClient,
    repository: &str,
    tag: &str,
) -> Result<Option<String>, Box<dyn Error>> {
    let response = client
        .get(&format!(
            "/repos/{repository}/git/ref/tags/{}",
            urlencode(tag)
        ))
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(describe_failure(status, &body, "读取 GitHub tag").into());
    }
    let value: Value = serde_json::from_str(&body)?;
    let object = value.get("object").cloned().unwrap_or(Value::Null);
    let sha = object
        .get("sha")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if object.get("type").and_then(Value::as_str) == Some("commit") {
        return Ok(Some(sha));
    }
    // 附注标签：继续解析到它指向的提交。
    let response = client
        .get(&format!("/repos/{repository}/git/tags/{sha}"))
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, "解析 GitHub 标签对象").into());
    }
    let value: Value = serde_json::from_str(&body)?;
    Ok(value
        .get("object")
        .and_then(|object| object.get("sha"))
        .and_then(Value::as_str)
        .map(str::to_string))
}

fn create_tag(
    client: &GithubClient,
    repository: &str,
    tag: &str,
    commit: &str,
) -> Result<(), Box<dyn Error>> {
    let response = client
        .post(&format!("/repos/{repository}/git/refs"))
        .json(&json!({ "ref": format!("refs/tags/{tag}"), "sha": commit }))
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, "创建 GitHub tag").into());
    }
    Ok(())
}

fn release_by_tag(
    client: &GithubClient,
    repository: &str,
    tag: &str,
) -> Result<Option<GithubReleaseRef>, Box<dyn Error>> {
    let response = client
        .get(&format!(
            "/repos/{repository}/releases/tags/{}",
            urlencode(tag)
        ))
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(describe_failure(status, &body, "读取 GitHub Release").into());
    }
    Ok(Some(serde_json::from_str(&body)?))
}

fn create_release(
    client: &GithubClient,
    plan: &GithubPublishPlan,
    repository: &str,
    tag: &str,
) -> Result<GithubReleaseRef, Box<dyn Error>> {
    let response = client
        .post(&format!("/repos/{repository}/releases"))
        .json(&json!({
            "tag_name": tag,
            "name": plan.release_name,
            "body": plan.release_notes,
            "draft": false,
            "prerelease": plan.prerelease,
        }))
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, "创建 GitHub Release").into());
    }
    Ok(serde_json::from_str(&body)?)
}

/// 资产上传的独立超时：制品可能几十 MiB，经本机代理（VPN/加速器）时 120 秒的
/// API 超时会先于上传完成触发，表现为「error sending request」这类传输错误。
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(900);

fn read_verified_upload(artifact: &GithubArtifact) -> Result<Vec<u8>, Box<dyn Error>> {
    let bytes = std::fs::read(&artifact.path)?;
    if bytes.len() as u64 != artifact.size_bytes
        || !format!("{:x}", Sha256::digest(&bytes)).eq_ignore_ascii_case(&artifact.sha256)
    {
        return Err(format!("发布资产已改变，请重新核对候选：{}", artifact.name).into());
    }
    Ok(bytes)
}

fn upload_asset(
    client: &GithubClient,
    release: &GithubReleaseRef,
    artifact: &GithubArtifact,
    repository: &str,
) -> Result<GithubAssetRef, Box<dyn Error>> {
    let upload_url = release
        .upload_url
        .split('{')
        .next()
        .unwrap_or_default()
        .to_string();
    if upload_url.trim().is_empty() {
        // 复用已有 Release 时 GitHub 也会返回 upload_url；缺字段说明响应异常。
        return Err("GitHub Release 未返回资产上传地址".into());
    }
    let bytes = read_verified_upload(artifact)?;
    let started = Instant::now();
    let response = client
        .client
        .post(format!("{upload_url}?name={}", urlencode(&artifact.name)))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION)
        .header("User-Agent", USER_AGENT)
        .header("Content-Type", artifact.content_type.clone())
        .bearer_auth(&client.token)
        .timeout(UPLOAD_TIMEOUT)
        .body(bytes)
        .send()
        .map_err(|error| {
            let elapsed = started.elapsed().as_secs();
            format!(
                "上传制品 {} 失败（已耗时 {elapsed} 秒，{} 字节）：{error}。请检查网络或本机代理设置后重试；已创建的 tag 与 Release 会被复用，不会重复创建。",
                artifact.name, artifact.size_bytes
            )
        })?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, &format!("上传资产到 {repository}")).into());
    }
    Ok(serde_json::from_str(&body)?)
}

pub(crate) fn urlencode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod urlencode_tests {
    use super::urlencode;

    #[test]
    fn tag_segments_are_percent_encoded() {
        assert_eq!(
            urlencode("skill/com.himind.x@1.0.0"),
            "skill%2Fcom.himind.x%401.0.0"
        );
    }

    #[test]
    fn workflow_lock_asset_name_matches_releaseplan_contract() {
        assert_eq!(
            super::workflow_lock_name("com.himind.demo", "1.2.3"),
            "com.himind.demo-1.2.3.extension-lock.json"
        );
    }
}

/// 执行一次 GitHub 发布。返回的结论会写入分发台账。
///
/// 失败语义：tag/Release 一旦创建就保留（GitHub 生态中 tag 不可变），重试时
/// 只补传缺失资产，不删除已发布内容。
pub(crate) fn publish(
    token: &str,
    plan: &GithubPublishPlan,
    previous: &PreviousRelease,
) -> Result<GithubPublishOutcome, Box<dyn Error>> {
    if plan.artifacts.is_empty() {
        return Err("没有可发布的制品资产".into());
    }
    for artifact in &plan.artifacts {
        read_verified_upload(artifact)?;
    }
    let tag = tag_name(&plan.kind, &plan.id, &plan.version)?;
    let previous_sha256 = previous.sha256.as_str();
    let previous_asset_name = previous.asset_name.as_str();
    let published_before = previous.published;
    // 批次身份：本地主制品的摘要。台账摘要与它一致才允许复用。
    let batch_sha256 = plan
        .artifacts
        .first()
        .map(|artifact| artifact.sha256.clone())
        .unwrap_or_default();
    let client = GithubClient::new(Some(token))?;
    let repository = normalize_repository_slug(&plan.repository)?;
    let repository = repository.as_str();

    // 权限判定必须按凭据形态分流：安装令牌看签发响应的 contents 权限 + 安装覆盖范围。
    let repo = repository_info_with_capability(
        &client,
        repository,
        crate::store::github_credentials::cached_contents_write().unwrap_or(None),
    )?;
    if !repo.can_push {
        return Err(format!(
            "GitHub 凭据对 {repository} 没有写权限。个人令牌需要 Contents: Read and write 且已授权该仓库；GitHub App 需要把该仓库加入安装的 Repository access，并给 App 开启 Contents: Read and write。"
        )
        .into());
    }
    let commit = if plan.commit.trim().is_empty() {
        let reference = if plan.branch.trim().is_empty() {
            repo.default_branch.clone()
        } else {
            plan.branch.trim().to_string()
        };
        resolve_commit(&client, repository, &reference)?
    } else {
        plan.commit.trim().to_string()
    };

    match decide_tag(tag_commit(&client, repository, &tag)?.as_deref(), &commit) {
        TagDecision::Create => create_tag(&client, repository, &tag, &commit)?,
        TagDecision::Reuse => {}
        TagDecision::Conflict => return Err(format!(
            "GitHub tag {tag} 已存在且指向其它提交。同版本号不允许重复发布，请提升版本号后重试。"
        )
        .into()),
    }

    let release = match release_by_tag(&client, repository, &tag)? {
        Some(release) => release,
        None => create_release(&client, plan, repository, &tag)?,
    };
    let baseline = LedgerBaseline {
        asset_name: previous_asset_name,
        sha256: previous_sha256,
        published: published_before,
    };

    let mut reused = Vec::new();
    let mut primary: Option<GithubAssetRef> = None;
    // 主制品固定是清单里的第一个（制品本身）；清单只是一并上传的辅助文件，
    // 台账与展示都应记录制品，否则会显示成清单的名字与大小。
    let primary_name = plan
        .artifacts
        .first()
        .map(|artifact| artifact.name.clone())
        .unwrap_or_default();
    for artifact in &plan.artifacts {
        match decide_asset(
            &release.assets,
            AssetIdentity {
                name: &artifact.name,
                sha256: &artifact.sha256,
            },
            &batch_sha256,
            &baseline,
        ) {
            AssetDecision::Upload => {
                let uploaded = upload_asset(&client, &release, artifact, repository)?;
                if artifact.name == primary_name {
                    primary = Some(uploaded);
                }
            }
            AssetDecision::Skip => {
                reused.push(artifact.name.clone());
                if artifact.name == primary_name {
                    primary = release
                        .assets
                        .iter()
                        .find(|asset| asset.name == artifact.name)
                        .cloned();
                }
            }
            AssetDecision::Conflict => {
                return Err(format!(
                    "GitHub Release {tag} 已存在同名资产 {} 且摘要不一致。请先确认该 Release 内容，或提升版本号后重试。",
                    artifact.name
                )
                .into())
            }
        }
    }

    Ok(GithubPublishOutcome {
        repository: repo.full_name,
        tag,
        release_id: release.id.to_string(),
        html_url: release.html_url,
        published_at: release.published_at,
        commit,
        asset_name: primary
            .as_ref()
            .map(|asset| asset.name.clone())
            .unwrap_or_default(),
        sha256: plan.artifacts[0].sha256.clone(),
        size_bytes: primary
            .as_ref()
            .map(|asset| asset.size)
            .unwrap_or(plan.artifacts[0].size_bytes),
        reused_assets: reused,
    })
}

/// 便捷入口：读取本机凭据后发布，缺少凭据时给出可执行的提示。
/// 把一个制品作为 GitHub Release 资产投递出去（独立模式可用）。
///
/// 与 `distribution.release.publish`（工作台）的区别是**语义**：这里只做「制品进
/// Release」，不含组织级审核与不可变制品签名；调用方要清楚拿到的是仓库级发布。
/// 用本机已授权 GitHub 账号的令牌，且尊重账号绑定的仓库白名单。
pub(crate) fn publish_artifact_to_github(input: &Value) -> Result<Value, Box<dyn Error>> {
    let workspace = input
        .get("workspace_root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("workspace_root is required")?;
    let artifact = input
        .get("artifact_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or("artifact_path is required")?;
    // 只允许发布工作区内的文件：否则这条能力会变成「把本机任意文件推到 GitHub」。
    let workspace_path = Path::new(workspace).canonicalize()?;
    let artifact_path = Path::new(artifact).canonicalize()?;
    if !artifact_path.starts_with(&workspace_path) {
        return Err(format!("artifact_path must remain inside workspace_root: {artifact}").into());
    }
    let metadata = std::fs::metadata(&artifact_path)?;
    if !metadata.is_file() {
        return Err(format!("artifact_path is not a file: {artifact}").into());
    }
    let (repository, tag, asset_name) = resolve_publish_target(input, &workspace_path)?;
    let kind = text_field(input, "kind");
    let id = text_field(input, "id");
    let version = text_field(input, "version");
    let expected_sha256 = text_field(input, "expected_sha256");
    let sha256 = format!("{:x}", Sha256::digest(std::fs::read(&artifact_path)?));
    if !expected_sha256.is_empty() && !expected_sha256.eq_ignore_ascii_case(&sha256) {
        return Err(format!(
            "artifact sha256 mismatch: expected {expected_sha256}, actual {sha256}"
        )
        .into());
    }
    let plan = GithubPublishPlan {
        kind: if kind.is_empty() {
            "artifact".to_string()
        } else {
            kind
        },
        id: if id.is_empty() {
            asset_name.clone()
        } else {
            id
        },
        version: if version.is_empty() {
            tag.clone()
        } else {
            version
        },
        repository,
        commit: String::new(),
        branch: String::new(),
        release_name: {
            let name = text_field(input, "release_name");
            if name.is_empty() { tag.clone() } else { name }
        },
        release_notes: text_field(input, "release_notes"),
        channel: text_field(input, "channel"),
        prerelease: input
            .get("prerelease")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        artifacts: vec![GithubArtifact {
            name: asset_name,
            path: artifact_path,
            sha256,
            size_bytes: metadata.len(),
            content_type: "application/octet-stream".to_string(),
        }],
        signature: None,
    };
    let outcome = publish_with_stored_credential(&plan, &PreviousRelease::default())?;
    Ok(json!({
        "released": true,
        "repository": outcome.repository,
        "tag": outcome.tag,
        "release_id": outcome.release_id,
        "html_url": outcome.html_url,
        "asset_name": outcome.asset_name,
        "sha256": outcome.sha256,
        "size_bytes": outcome.size_bytes,
        "reused_assets": outcome.reused_assets,
        // 显式说清语义，免得被当成工作台发布
        "review_required": false,
        "signed": false,
    }))
}

/// 解析发布目标：兼容「扩展制品」与「软件发布请求」两种入参形状。
///
/// 软件发布步骤（工作台）的请求带 product_id/product_name/version/channel…，没有
/// repository；独立模式下改走 GitHub 时，从工作区的 git remote 推导目标仓库，
/// 并用 release/<product_id>@<version> 作 tag。这样同一个步骤输入能同时喂给两个
/// provider，不需要运行期改工作流输入。
fn resolve_publish_target(
    input: &Value,
    workspace: &Path,
) -> Result<(String, String, String), Box<dyn Error>> {
    let explicit = text_field(input, "repository");
    let repository = if explicit.is_empty() {
        derive_repository_from_workspace(workspace)?
    } else {
        normalize_repository_slug(&explicit)?
    };
    let file_name = input
        .get("artifact_path")
        .and_then(Value::as_str)
        .map(|value| {
            Path::new(value)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let kind = text_field(input, "kind");
    let id = text_field(input, "id");
    let version = text_field(input, "version");
    let product_id = text_field(input, "product_id");
    let explicit_tag = text_field(input, "tag");
    let provided_asset = text_field(input, "asset_name");
    let (tag, default_asset) = if !kind.is_empty() && !id.is_empty() && !version.is_empty() {
        (
            tag_name(&kind, &id, &version)?,
            asset_name(&kind, &id, &version)?,
        )
    } else if !product_id.is_empty() && !version.is_empty() {
        (format!("release/{product_id}@{version}"), file_name)
    } else if !explicit_tag.is_empty() {
        (explicit_tag, file_name)
    } else {
        return Err(
            "tag is required when kind/id/version and product_id/version are not provided".into(),
        );
    };
    let asset_name = if provided_asset.is_empty() {
        default_asset
    } else {
        provided_asset
    };
    Ok((repository, tag, asset_name))
}

/// 从工作区 git remote 推导发布仓库（独立模式下没有工作台告诉我们要发到哪）。
fn derive_repository_from_workspace(workspace: &Path) -> Result<String, Box<dyn Error>> {
    let Some(git) = crate::runtime::process::resolve_executable("git") else {
        return Err("repository is required (未找到 git，无法从工作区推导发布仓库)".into());
    };
    let mut command = crate::runtime::process::hidden_command(&git);
    command
        .args(["remote", "get-url", "origin"])
        .current_dir(workspace);
    let output = command.output()?;
    if !output.status.success() {
        return Err("repository is required (工作区没有 git origin，无法推导发布仓库)".into());
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        return Err("repository is required (git origin 为空)".into());
    }
    normalize_repository_slug(&value)
}

fn text_field(input: &Value, field: &str) -> String {
    input
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn publish_with_stored_credential(
    plan: &GithubPublishPlan,
    previous: &PreviousRelease,
) -> Result<GithubPublishOutcome, Box<dyn Error>> {
    let token = stored_token_for_repository(&plan.repository)?;
    publish(&token, plan, previous)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GithubCatalogWriteOutcome {
    pub repository: String,
    pub branch: String,
    pub path: String,
    pub source_tree: String,
    pub blob_sha: String,
    #[serde(default)]
    pub commit_sha: String,
    pub unchanged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct GithubCatalogPreflight {
    pub repository: String,
    pub branch: String,
    pub path: String,
    pub source_commit: String,
    pub source_tree: String,
    pub exists: bool,
    pub generation: String,
    pub same_version_entry_exists: bool,
    pub same_version_sha256: String,
    pub same_version_tag: String,
}

/// Read-only repository permission check used by the author-facing preview.
/// Credentials remain inside the broker and are never included in the result.
pub(crate) fn inspect_stored_repository(
    repository: &str,
) -> Result<GithubRepositoryInfo, Box<dyn Error>> {
    let token = stored_token_for_repository(repository)?;
    repository_info(&token, repository)
}

pub(crate) fn preflight_catalog_with_stored_credential(
    repository: &str,
    branch: &str,
    catalog_path: &str,
    identity: &crate::app::extension_catalog::CatalogIdentity,
    kind: &str,
    extension_id: &str,
    version: &str,
    sha256: &str,
    tag: &str,
    source_commit: &str,
    source_subdirectory: &str,
) -> Result<GithubCatalogPreflight, Box<dyn Error>> {
    let slug = normalize_repository_slug(repository)?;
    let path = normalize_contents_path(catalog_path)?;
    if identity.distribution_id.trim().is_empty() {
        return Err("公开 Catalog 发布必须声明 extensions.json 的 distribution_id".into());
    }
    let token = stored_token_for_repository(&slug)?;
    let client = GithubClient::new(Some(&token))?;
    let repo = repository_info_with_capability(
        &client,
        &slug,
        github_credentials::cached_contents_write().unwrap_or(None),
    )?;
    if !repo.can_push {
        return Err(format!(
            "GitHub 凭据对 {slug} 没有 Contents: Read and write 权限，不能更新公开 Catalog。"
        )
        .into());
    }
    let branch = if branch.trim().is_empty() {
        repo.default_branch.clone()
    } else {
        branch.trim().to_string()
    };
    if branch.is_empty() {
        return Err("GitHub 仓库未返回默认分支，无法检查 Catalog".into());
    }
    preflight_catalog_with_client(
        &client,
        &slug,
        &branch,
        &path,
        identity,
        kind,
        extension_id,
        version,
        sha256,
        tag,
        source_commit,
        source_subdirectory,
    )
}

#[allow(clippy::too_many_arguments)]
fn preflight_catalog_with_client(
    client: &GithubClient,
    slug: &str,
    branch: &str,
    path: &str,
    identity: &crate::app::extension_catalog::CatalogIdentity,
    kind: &str,
    extension_id: &str,
    version: &str,
    sha256: &str,
    tag: &str,
    source_commit: &str,
    source_subdirectory: &str,
) -> Result<GithubCatalogPreflight, Box<dyn Error>> {
    let source_tree = source_tree_sha(&client, &slug, source_commit, source_subdirectory)?;
    let endpoint = format!("/repos/{slug}/contents/{}", encode_contents_path(&path));
    let current = read_contents_file(client, &endpoint, branch)?;
    let mut result = GithubCatalogPreflight {
        repository: slug.to_string(),
        branch: branch.to_string(),
        path: path.to_string(),
        source_commit: source_commit.to_string(),
        source_tree,
        exists: current.is_some(),
        generation: String::new(),
        same_version_entry_exists: false,
        same_version_sha256: String::new(),
        same_version_tag: String::new(),
    };
    let Some(current) = current else {
        return Ok(result);
    };
    let catalog: Value = serde_json::from_slice(&current.bytes)?;
    let object = catalog
        .as_object()
        .ok_or("public extension catalog must be a JSON object")?;
    if object.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return Err("public extension catalog schema_version must be 1".into());
    }
    for (field, expected) in [
        ("distribution_id", identity.distribution_id.trim()),
        ("channel", identity.channel.trim()),
        ("catalog_id", identity.catalog_id.trim()),
    ] {
        if expected.is_empty() {
            continue;
        }
        if let Some(actual) = object
            .get(field)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            if actual != expected {
                return Err(format!(
                    "public extension catalog {field} does not match the selected distribution"
                )
                .into());
            }
        } else {
            return Err(format!(
                "public extension catalog is missing its declared {field}; refusing to rewrite catalog identity implicitly"
            )
            .into());
        }
    }
    result.generation = object
        .get("generation")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (collection, id_field) = match kind {
        "plugin" => ("plugins", "plugin_id"),
        "skill" => ("skills", "skill_id"),
        "workflow" => ("workflows", "workflow_id"),
        _ => return Err(format!("unsupported public catalog kind: {kind}").into()),
    };
    if let Some(items) = object.get(collection).and_then(Value::as_array) {
        if let Some(entry) = items.iter().find(|entry| {
            entry.get(id_field).and_then(Value::as_str) == Some(extension_id)
                && entry.get("version").and_then(Value::as_str) == Some(version)
        }) {
            result.same_version_entry_exists = true;
            result.same_version_sha256 = entry
                .get("sha256")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            result.same_version_tag = entry
                .get("release_tag")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !result.same_version_sha256.eq_ignore_ascii_case(sha256)
                || result.same_version_tag != tag
            {
                return Err(format!("public catalog already maps immutable {kind} {extension_id}@{version} to different Release facts; increase the extension version before publishing").into());
            }
        }
    }
    Ok(result)
}

/// Run the immutable Catalog preflight before any Release or Catalog writes.
/// Keeping the barrier explicit makes it possible to prove the failure path with a fake API.
pub(crate) fn after_catalog_preflight<T>(
    preflight: impl FnOnce() -> Result<(), Box<dyn Error>>,
    publish: impl FnOnce() -> Result<T, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    preflight()?;
    publish()
}

/// Read every asset back from a published Release and validate its exact bytes.
/// This is part of the public-installability contract, before the catalog moves.
pub(crate) fn verify_release_assets_with_stored_credential(
    plan: &GithubPublishPlan,
) -> Result<GithubReleaseRef, Box<dyn Error>> {
    let token = stored_token_for_repository(&plan.repository)?;
    let release = release_for_tag(
        Some(&token),
        &plan.repository,
        &tag_name(&plan.kind, &plan.id, &plan.version)?,
    )?
    .ok_or("GitHub did not return the expected Release after asset upload")?;
    if release.published_at.trim().is_empty() {
        return Err("GitHub Release exists but is not published; catalog update is blocked".into());
    }
    for expected in &plan.artifacts {
        let mut matches = release
            .assets
            .iter()
            .filter(|asset| asset.name == expected.name);
        let remote = matches
            .next()
            .ok_or_else(|| format!("published Release is missing asset {}", expected.name))?;
        if matches.next().is_some() {
            return Err(format!(
                "published Release contains duplicate asset {}",
                expected.name
            )
            .into());
        }
        if remote.size != expected.size_bytes || remote.browser_download_url.trim().is_empty() {
            return Err(format!(
                "published Release asset {} has unexpected size or is not downloadable",
                expected.name
            )
            .into());
        }
        let bytes = download_asset_verified(
            Some(&token),
            &remote.browser_download_url,
            expected.size_bytes,
            &expected.sha256,
        )?;
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(&expected.sha256) {
            return Err(format!(
                "published Release asset {} failed SHA-256 read-back",
                expected.name
            )
            .into());
        }
    }
    Ok(release)
}

/// Update the public catalog only after the immutable Release is present. A lost
/// response is safe to retry: the next read recognizes an identical entry and
/// avoids creating a second catalog commit.
#[allow(clippy::too_many_arguments)]
pub(crate) fn upsert_catalog_with_stored_credential(
    repository: &str,
    branch: &str,
    catalog_path: &str,
    identity: &crate::app::extension_catalog::CatalogIdentity,
    kind: &str,
    extension_id: &str,
    version: &str,
    entry: Value,
    source_commit: &str,
    source_subdirectory: &str,
) -> Result<GithubCatalogWriteOutcome, Box<dyn Error>> {
    let slug = normalize_repository_slug(repository)?;
    let path = normalize_contents_path(catalog_path)?;
    let token = stored_token_for_repository(&slug)?;
    let client = GithubClient::new(Some(&token))?;
    let repo = repository_info_with_capability(
        &client,
        &slug,
        github_credentials::cached_contents_write().unwrap_or(None),
    )?;
    if !repo.can_push {
        return Err(format!(
            "GitHub 凭据对 {slug} 没有 Contents: Read and write 权限，不能更新公开 Catalog。"
        )
        .into());
    }
    let branch = if branch.trim().is_empty() {
        repo.default_branch.clone()
    } else {
        branch.trim().to_string()
    };
    if branch.is_empty() {
        return Err("GitHub 仓库未返回默认分支，无法更新 Catalog".into());
    }
    let source_tree = source_tree_sha(&client, &slug, source_commit, source_subdirectory)?;
    upsert_catalog_contents(
        &client,
        &slug,
        &branch,
        &path,
        &source_tree,
        identity,
        kind,
        extension_id,
        version,
        entry,
    )
}

#[allow(clippy::too_many_arguments)]
fn upsert_catalog_contents(
    client: &GithubClient,
    slug: &str,
    branch: &str,
    path: &str,
    source_tree: &str,
    identity: &crate::app::extension_catalog::CatalogIdentity,
    kind: &str,
    extension_id: &str,
    version: &str,
    mut entry: Value,
) -> Result<GithubCatalogWriteOutcome, Box<dyn Error>> {
    entry["source_tree"] = json!(source_tree);
    let endpoint = format!("/repos/{slug}/contents/{}", encode_contents_path(&path));

    // GitHub Contents API uses the blob SHA as an optimistic concurrency token.
    // A concurrent catalog commit causes a fresh read/re-merge, never a blind overwrite.
    for attempt in 0..3 {
        let current = read_contents_file(&client, &endpoint, &branch)?;
        let mutation = crate::app::extension_catalog::upsert(
            current.as_ref().map(|file| file.bytes.as_slice()),
            identity,
            kind,
            extension_id,
            version,
            entry.clone(),
        )?;
        if !mutation.changed {
            let current =
                current.ok_or("catalog upsert reported unchanged without a current file")?;
            let commit_sha = latest_file_commit_sha(client, slug, path, branch)?;
            return Ok(GithubCatalogWriteOutcome {
                repository: slug.to_string(),
                branch: branch.to_string(),
                path: path.to_string(),
                source_tree: source_tree.to_string(),
                blob_sha: current.blob_sha,
                commit_sha,
                unchanged: true,
            });
        }
        let mut body = json!({
            "message": format!("catalog: publish {kind} {extension_id}@{version}"),
            "content": BASE64_STANDARD.encode(&mutation.bytes),
            "branch": branch,
        });
        if let Some(current) = &current {
            body["sha"] = json!(current.blob_sha);
        }
        let response = client.put(&endpoint).json(&body).send()?;
        let status = response.status();
        let response_body = response.text()?;
        if status == reqwest::StatusCode::CONFLICT && attempt < 2 {
            continue;
        }
        if !status.is_success() {
            return Err(
                describe_failure(status, &response_body, "更新 GitHub 扩展 Catalog").into(),
            );
        }
        let value: Value = serde_json::from_str(&response_body)?;
        let blob_sha = value
            .get("content")
            .and_then(|content| content.get("sha"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let commit_sha = value
            .get("commit")
            .and_then(|commit| commit.get("sha"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if blob_sha.is_empty() || commit_sha.is_empty() {
            return Err("GitHub Catalog 更新响应缺少 blob 或 commit SHA".into());
        }
        let readback = read_contents_file(&client, &endpoint, &branch)?
            .ok_or("GitHub Catalog disappeared immediately after its update")?;
        if readback.bytes != mutation.bytes || readback.blob_sha != blob_sha {
            return Err(
                "GitHub Catalog read-back does not match the exact bytes committed by this publish"
                    .into(),
            );
        }
        return Ok(GithubCatalogWriteOutcome {
            repository: slug.to_string(),
            branch: branch.to_string(),
            path: path.to_string(),
            source_tree: source_tree.to_string(),
            blob_sha,
            commit_sha,
            unchanged: false,
        });
    }
    Err("GitHub Catalog 在并发更新后仍持续冲突；Release 保留，可在审阅 Catalog 后重试".into())
}

fn latest_file_commit_sha(
    client: &GithubClient,
    repository: &str,
    path: &str,
    branch: &str,
) -> Result<String, Box<dyn Error>> {
    let response = client
        .get(&format!("/repos/{repository}/commits"))
        .query(&[("path", path), ("sha", branch), ("per_page", "1")])
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, "读取 GitHub Catalog 提交记录").into());
    }
    let value: Value = serde_json::from_str(&body)?;
    value
        .as_array()
        .and_then(|items| items.first())
        .and_then(|item| item.get("sha"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|sha| !sha.is_empty())
        .ok_or_else(|| "GitHub did not return the Catalog commit SHA".into())
}

fn stored_token_for_repository(repository: &str) -> Result<String, Box<dyn Error>> {
    let account = github_credentials::account()?;
    let Some(account) = account else {
        return Err("尚未授权 GitHub 账号。请在设置 → 账号中保存具备 Contents: Read and write 的令牌后重试。".into());
    };
    if !account.repositories.is_empty() {
        let slug = normalize_repository_slug(repository)?;
        if !account
            .repositories
            .iter()
            .any(|item| item.eq_ignore_ascii_case(&slug))
        {
            return Err(format!(
                "GitHub 账号 {} 未绑定仓库 {slug}。请在设置 → 账号中把该仓库加入授权列表后重试。",
                account.login
            )
            .into());
        }
    }
    github_credentials::resolve_token()?
        .ok_or_else(|| "GitHub 凭据已失效，请重新授权后再试。".into())
}

struct GithubContentsFile {
    bytes: Vec<u8>,
    blob_sha: String,
}

fn read_contents_file(
    client: &GithubClient,
    endpoint: &str,
    branch: &str,
) -> Result<Option<GithubContentsFile>, Box<dyn Error>> {
    let response = client.get(endpoint).query(&[("ref", branch)]).send()?;
    let status = response.status();
    let body = response.text()?;
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(describe_failure(status, &body, "读取 GitHub 扩展 Catalog").into());
    }
    let value: Value = serde_json::from_str(&body)?;
    if value.get("encoding").and_then(Value::as_str) != Some("base64") {
        return Err("GitHub Catalog 内容未按 base64 返回，拒绝不完整读取".into());
    }
    let content = value
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let compact = content.lines().collect::<String>();
    let bytes = BASE64_STANDARD.decode(compact.as_bytes())?;
    let blob_sha = value
        .get("sha")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if blob_sha.is_empty() {
        return Err("GitHub Catalog 响应缺少 blob SHA".into());
    }
    Ok(Some(GithubContentsFile { bytes, blob_sha }))
}

fn source_tree_sha(
    client: &GithubClient,
    repository: &str,
    commit: &str,
    source_subdirectory: &str,
) -> Result<String, Box<dyn Error>> {
    if commit.trim().is_empty() {
        return Err("缺少源码 commit，不能把目录条目绑定到 Release".into());
    }
    let response = client
        .get(&format!(
            "/repos/{repository}/git/commits/{}",
            urlencode(commit.trim())
        ))
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(describe_failure(status, &body, "读取扩展源码提交").into());
    }
    let value: Value = serde_json::from_str(&body)?;
    let mut tree_sha = value
        .get("tree")
        .and_then(|tree| tree.get("sha"))
        .and_then(Value::as_str)
        .ok_or("GitHub commit response missing root tree SHA")?
        .to_string();
    let subdirectory = source_subdirectory.trim().trim_matches('/');
    if subdirectory.is_empty() {
        return Ok(tree_sha);
    }
    for segment in subdirectory.split('/') {
        if segment.is_empty() || matches!(segment, "." | "..") || segment.contains('\\') {
            return Err("扩展源码相对路径无效，拒绝解析 Catalog source_tree".into());
        }
        let response = client
            .get(&format!(
                "/repos/{repository}/git/trees/{}",
                urlencode(&tree_sha)
            ))
            .send()?;
        let status = response.status();
        let body = response.text()?;
        if !status.is_success() {
            return Err(describe_failure(status, &body, "读取扩展源码树").into());
        }
        let value: Value = serde_json::from_str(&body)?;
        let entry = value
            .get("tree")
            .and_then(Value::as_array)
            .and_then(|entries| {
                entries.iter().find(|entry| {
                    entry.get("path").and_then(Value::as_str) == Some(segment)
                        && entry.get("type").and_then(Value::as_str) == Some("tree")
                })
            })
            .ok_or_else(|| format!("源码 commit 中不存在扩展目录项 {segment}"))?;
        tree_sha = entry
            .get("sha")
            .and_then(Value::as_str)
            .ok_or("GitHub tree entry missing SHA")?
            .to_string();
    }
    Ok(tree_sha)
}

fn normalize_contents_path(path: &str) -> Result<String, Box<dyn Error>> {
    let path = path.trim().trim_matches('/');
    if path.is_empty()
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        return Err("GitHub Catalog 路径必须是仓库内的相对文件路径".into());
    }
    Ok(path.to_string())
}

fn encode_contents_path(path: &str) -> String {
    path.split('/').map(urlencode).collect::<Vec<_>>().join("/")
}

/// 读取某个 tag 的 Release（只读）。`token` 为 `None` 时按公开仓库处理。
pub(crate) fn release_for_tag(
    token: Option<&str>,
    repository: &str,
    tag: &str,
) -> Result<Option<GithubReleaseRef>, Box<dyn Error>> {
    let client = GithubClient::new(token)?;
    let slug = normalize_repository_slug(repository)?;
    release_by_tag(&client, &slug, tag)
}

/// 下载 Release 资产并校验大小与摘要。私仓读取需要凭据。
pub(crate) fn download_asset_verified(
    token: Option<&str>,
    url: &str,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    if url.trim().is_empty() {
        return Err("Release 资产缺少下载地址".into());
    }
    let client = GithubClient::new(token)?;
    let request = client
        .client
        .get(url)
        .header("Accept", "application/octet-stream")
        .header("User-Agent", USER_AGENT);
    let request = if client.token.is_empty() {
        request
    } else {
        request.bearer_auth(&client.token)
    };
    let response = request.send()?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().unwrap_or_default();
        return Err(describe_failure(status, &body, "下载 Release 资产").into());
    }
    let bytes = response.bytes()?.to_vec();
    if expected_size != 0 && bytes.len() as u64 != expected_size {
        return Err(format!(
            "Release 资产大小与清单不一致：清单 {expected_size} 字节，实际 {} 字节",
            bytes.len()
        )
        .into());
    }
    if !expected_sha256.trim().is_empty() {
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected_sha256.trim()) {
            return Err(format!(
                "Release 资产摘要与清单不一致：清单 {expected_sha256}，实际 {actual}"
            )
            .into());
        }
    }
    Ok(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish_input(workspace: &Path, artifact: &Path) -> Value {
        json!({
            "workspace_root": workspace.to_string_lossy(),
            "artifact_path": artifact.to_string_lossy(),
            "repository": "example/repo",
            "tag": "demo/v1.0.0",
        })
    }

    #[test]
    fn resolves_dashboard_shaped_publish_targets() {
        // 独立模式下软件发布步骤仍然交来 workbench 形状的请求：没有 repository，
        // 只有 product_id/version。这里必须能推导出发布目标，而不是报缺字段。
        let root = std::env::temp_dir().join(format!("himind-gh-target-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let input = json!({
            "workspace_root": root.to_string_lossy(),
            "artifact_path": root.join("app.zip").to_string_lossy(),
            "repository": "example/repo",
            "product_id": "com.example.app",
            "product_name": "示例应用",
            "version": "1.2.3",
            "channel": "stable",
            "platform": "windows",
            "architecture": "x64"
        });
        let (repository, tag, asset) = resolve_publish_target(&input, &root).unwrap();
        assert_eq!(repository, "example/repo");
        assert_eq!(tag, "release/com.example.app@1.2.3");
        assert_eq!(asset, "app.zip");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_repository_without_a_git_origin_is_explained() {
        let root = std::env::temp_dir().join(format!("himind-gh-nogit-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        // The managed test temp directory can be inside the Agent Git checkout.
        // Give the fixture its own origin-free Git boundary.
        let git = crate::runtime::process::resolve_executable("git").unwrap();
        assert!(
            crate::runtime::process::hidden_command(git)
                .args(["init", "--quiet"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        let input = json!({
            "workspace_root": root.to_string_lossy(),
            "artifact_path": root.join("app.zip").to_string_lossy(),
            "product_id": "com.example.app",
            "version": "1.0.0"
        });
        let error = resolve_publish_target(&input, &root)
            .unwrap_err()
            .to_string();
        assert!(error.contains("repository is required"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_artifact_validates_its_inputs_before_touching_github() {
        // 校验路径不碰网络：先缺必需字段、再越界制品、最后摘要不符，三种都必须在
        // 拿到令牌之前就被拒绝 —— 否则一条「独立模式可用」的发布能力会变成随便推文件。
        let root = std::env::temp_dir().join(format!("himind-gh-publish-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        let artifact = root.join("demo.hmpkg");
        std::fs::write(&artifact, b"payload").unwrap();

        let missing =
            publish_artifact_to_github(&json!({ "workspace_root": root.to_string_lossy() }))
                .unwrap_err()
                .to_string();
        assert!(missing.contains("artifact_path"), "{missing}");

        let outside = std::env::temp_dir().join("himind-gh-outside.hmpkg");
        std::fs::write(&outside, b"payload").unwrap();
        let mut input = publish_input(&root, &outside);
        let escape = publish_artifact_to_github(&input).unwrap_err().to_string();
        assert!(escape.contains("inside workspace_root"), "{escape}");

        input = publish_input(&root, &artifact);
        input["expected_sha256"] = json!("0".repeat(64));
        let mismatch = publish_artifact_to_github(&input).unwrap_err().to_string();
        assert!(mismatch.contains("sha256 mismatch"), "{mismatch}");

        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&root);
    }

    use super::*;

    #[test]
    fn tag_and_asset_names_are_stable_and_kind_scoped() {
        assert_eq!(
            tag_name("plugin", "com.himind.software-distribution", "1.2.1").unwrap(),
            "plugin/com.himind.software-distribution@1.2.1"
        );
        assert_eq!(
            asset_name("plugin", "com.himind.software-distribution", "1.2.1").unwrap(),
            "com.himind.software-distribution-1.2.1.hmpkg"
        );
        assert_eq!(
            asset_name("skill", "com.himind.skill.example", "1.0.0").unwrap(),
            "com.himind.skill.example-1.0.0.hmskill"
        );
        assert_eq!(
            asset_name("workflow", "com.himind.workflow.example", "2.0.0").unwrap(),
            "com.himind.workflow.example-2.0.0.hmwf"
        );
        assert_eq!(
            manifest_name("com.himind.x", "1.0.0"),
            "com.himind.x@1.0.0.json"
        );
    }

    #[test]
    fn repository_slug_accepts_urls_and_shorthand() {
        assert_eq!(
            normalize_repository_slug("mrbaoquan/himind-extensions").unwrap(),
            "mrbaoquan/himind-extensions"
        );
        assert_eq!(
            normalize_repository_slug("https://github.com/mrbaoquan/himind-extensions").unwrap(),
            "mrbaoquan/himind-extensions"
        );
        assert_eq!(
            normalize_repository_slug("https://github.com/mrbaoquan/himind-extensions.git/")
                .unwrap(),
            "mrbaoquan/himind-extensions"
        );
        assert!(normalize_repository_slug("https://gitlab.com/a/b").is_err());
        assert!(normalize_repository_slug("owner").is_err());
        assert!(normalize_repository_slug("").is_err());
    }

    #[test]
    fn tag_rejects_unsafe_characters() {
        assert!(tag_name("plugin", "com.himind.x y", "1.0.0").is_err());
        assert!(tag_name("plugin", "com.himind.x", "1.0.0 ..").is_err());
        assert!(tag_name("plugin", "com.himind.x", "1.0.0^").is_err());
        assert!(tag_name("plugin", "com.himind.x", "").is_err());
        assert!(asset_extension("extension").is_err());
    }

    #[test]
    fn tag_decision_blocks_version_reuse_on_other_commit() {
        assert_eq!(decide_tag(None, "abc"), TagDecision::Create);
        assert_eq!(decide_tag(Some("abc"), "abc"), TagDecision::Reuse);
        assert_eq!(decide_tag(Some("ABC"), "abc"), TagDecision::Reuse);
        assert_eq!(decide_tag(Some("abc"), "def"), TagDecision::Conflict);
        // 未记录提交时按「已存在即可复用」处理，避免把人工建的同名 tag 误判为冲突。
        assert_eq!(decide_tag(Some("abc"), ""), TagDecision::Reuse);
    }

    fn asset(name: &str, digest: &str) -> GithubAssetRef {
        GithubAssetRef {
            name: name.to_string(),
            size: 1,
            browser_download_url: String::new(),
            digest: digest.to_string(),
        }
    }

    fn baseline<'a>(asset_name: &'a str, sha: &'a str, published: bool) -> LedgerBaseline<'a> {
        LedgerBaseline {
            asset_name,
            sha256: sha,
            published,
        }
    }

    #[test]
    fn asset_decision_prefers_remote_digest() {
        let local_sha = "a".repeat(64);
        let existing = vec![asset("p-1.0.0.hmpkg", &format!("sha256:{local_sha}"))];
        // 服务端摘要与本地一致：即使台账是失败的半成品，也判定为已就位并跳过。
        // 这正是「上传成功但响应超时」的重试场景。
        assert_eq!(
            decide_asset(
                &existing,
                AssetIdentity {
                    name: "p-1.0.0.hmpkg",
                    sha256: &local_sha,
                },
                &local_sha,
                &baseline("", &local_sha, false),
            ),
            AssetDecision::Skip
        );
        // 服务端摘要是别的内容：即使台账说发布过，也必须冲突。
        assert_eq!(
            decide_asset(
                &existing,
                AssetIdentity {
                    name: "p-1.0.0.hmpkg",
                    sha256: &"b".repeat(64),
                },
                &"b".repeat(64),
                &baseline("p-1.0.0.hmpkg", &"b".repeat(64), true),
            ),
            AssetDecision::Conflict
        );
        // 没有同名资产 → 直接上传。
        assert_eq!(
            decide_asset(
                &existing,
                AssetIdentity {
                    name: "p-1.1.0.hmpkg",
                    sha256: &local_sha,
                },
                &local_sha,
                &baseline("", "", false),
            ),
            AssetDecision::Upload
        );
    }

    #[test]
    fn asset_decision_falls_back_to_ledger_without_remote_digest() {
        let local_sha = "a".repeat(64);
        let existing = vec![asset("p-1.0.0.hmpkg", ""), asset("p@1.0.0.json", "")];
        // 主制品名与批次摘要都对得上 → 跳过。
        assert_eq!(
            decide_asset(
                &existing,
                AssetIdentity {
                    name: "p-1.0.0.hmpkg",
                    sha256: &local_sha,
                },
                &local_sha,
                &baseline("p-1.0.0.hmpkg", &local_sha, false),
            ),
            AssetDecision::Skip
        );
        // 同批次的清单：凭「该版本已发布」跳过。
        assert_eq!(
            decide_asset(
                &existing,
                AssetIdentity {
                    name: "p@1.0.0.json",
                    sha256: "manifest-sha",
                },
                &local_sha,
                &baseline("p-1.0.0.hmpkg", &local_sha, true),
            ),
            AssetDecision::Skip
        );
        // 台账摘要不是这一批（本地制品被改动、版本没升）→ 冲突。
        assert_eq!(
            decide_asset(
                &existing,
                AssetIdentity {
                    name: "p-1.0.0.hmpkg",
                    sha256: &local_sha,
                },
                &local_sha,
                &baseline("p-1.0.0.hmpkg", "other", true),
            ),
            AssetDecision::Conflict
        );
        // 台账什么都没有，且服务端无摘要 → 一律冲突，绝不覆盖。
        assert_eq!(
            decide_asset(
                &existing,
                AssetIdentity {
                    name: "p-1.0.0.hmpkg",
                    sha256: &local_sha,
                },
                &local_sha,
                &baseline("", "", false),
            ),
            AssetDecision::Conflict
        );
    }

    #[test]
    fn manifest_carries_pin_and_provenance() {
        let artifact = GithubArtifact {
            name: "com.himind.x-1.0.0.hmpkg".to_string(),
            path: PathBuf::from("F:/tmp/package.hmpkg"),
            sha256: "b".repeat(64),
            size_bytes: 2048,
            content_type: "application/octet-stream".to_string(),
        };
        let plan = GithubPublishPlan {
            kind: "plugin".to_string(),
            id: "com.himind.x".to_string(),
            version: "1.0.0".to_string(),
            repository: "owner/repo".to_string(),
            commit: "deadbeef".to_string(),
            branch: "main".to_string(),
            release_name: "示例插件 v1.0.0".to_string(),
            release_notes: "首个版本".to_string(),
            channel: "stable".to_string(),
            prerelease: false,
            artifacts: vec![artifact.clone()],
            signature: None,
        };
        let manifest = build_release_manifest(
            &plan,
            "plugin/com.himind.x@1.0.0",
            &artifact,
            None,
            &json!([]),
            "0.3.30",
        );
        assert_eq!(manifest["schema_version"], RELEASE_MANIFEST_SCHEMA);
        assert_eq!(manifest["tag"], "plugin/com.himind.x@1.0.0");
        assert_eq!(manifest["artifact"]["sha256"], "b".repeat(64));
        assert_eq!(manifest["source_commit"], "deadbeef");
        assert_eq!(manifest["min_agent_version"], "0.3.30");
        assert_eq!(manifest["dependencies"], json!([]));
        // 未配置签名私钥时清单不带签名字段，消费侧据此按未签名制品处理。
        assert!(manifest.get("signature").is_none());
    }

    #[test]
    fn manifest_records_signature_when_the_release_is_signed() {
        let artifact = GithubArtifact {
            name: "com.himind.x-1.0.0.hmpkg".to_string(),
            path: PathBuf::from("F:/tmp/package.hmpkg"),
            sha256: "b".repeat(64),
            size_bytes: 2048,
            content_type: "application/octet-stream".to_string(),
        };
        let signature = json!({
            "sha256": "b".repeat(64),
            "signature": "c2ln",
            "signature_key_id": "himind-production-2026",
            "signature_algorithm": "rsa-pss-sha256",
        });
        let plan = GithubPublishPlan {
            kind: "plugin".to_string(),
            id: "com.himind.x".to_string(),
            version: "1.0.0".to_string(),
            repository: "owner/repo".to_string(),
            commit: "deadbeef".to_string(),
            branch: "main".to_string(),
            release_name: "示例插件 v1.0.0".to_string(),
            release_notes: "首个版本".to_string(),
            channel: "stable".to_string(),
            prerelease: false,
            artifacts: vec![artifact.clone()],
            signature: Some(signature.clone()),
        };
        let manifest = build_release_manifest(
            &plan,
            "plugin/com.himind.x@1.0.0",
            &artifact,
            None,
            &json!([]),
            "0.3.30",
        );
        assert_eq!(manifest["signature"], signature);
    }

    #[test]
    fn manifest_records_icon_sidecar_facts() {
        let artifact = GithubArtifact {
            name: "com.himind.x-1.0.0.hmpkg".to_string(),
            path: PathBuf::from("F:/tmp/package.hmpkg"),
            sha256: "b".repeat(64),
            size_bytes: 2048,
            content_type: "application/octet-stream".to_string(),
        };
        let icon = GithubArtifact {
            name: "com.himind.x-1.0.0-icon.png".to_string(),
            path: PathBuf::from("F:/tmp/icon.png"),
            sha256: "c".repeat(64),
            size_bytes: 512,
            content_type: "image/png".to_string(),
        };
        let plan = GithubPublishPlan {
            kind: "plugin".to_string(),
            id: "com.himind.x".to_string(),
            version: "1.0.0".to_string(),
            repository: "owner/repo".to_string(),
            commit: "deadbeef".to_string(),
            branch: "main".to_string(),
            release_name: "示例插件 v1.0.0".to_string(),
            release_notes: "首个版本".to_string(),
            channel: "stable".to_string(),
            prerelease: false,
            artifacts: vec![artifact.clone(), icon.clone()],
            signature: None,
        };
        let manifest = build_release_manifest(
            &plan,
            "plugin/com.himind.x@1.0.0",
            &artifact,
            Some(&icon),
            &json!([]),
            "0.3.30",
        );
        assert_eq!(manifest["icon"]["file_name"], icon.name);
        assert_eq!(manifest["icon"]["size_bytes"], icon.size_bytes);
        assert_eq!(manifest["icon"]["sha256"], icon.sha256);
        assert_eq!(manifest["icon"]["content_type"], "image/png");
    }

    /// 发布清单是一份跨边界的契约：发布侧写、消费侧读。这里让真实产物对 schema
    /// 校验，避免「改了字段但没人发现」的静默漂移。
    #[test]
    fn release_manifest_matches_the_published_schema() {
        let schema: Value = serde_json::from_str(include_str!(
            "../../contracts/agent-core/v1/extension-release-manifest.schema.json"
        ))
        .unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        let artifact = GithubArtifact {
            name: "com.himind.x-1.0.0.hmpkg".to_string(),
            path: PathBuf::from("F:/tmp/package.hmpkg"),
            sha256: "b".repeat(64),
            size_bytes: 2048,
            content_type: "application/octet-stream".to_string(),
        };
        let dependencies = json!([{
            "kind": "plugin",
            "id": "com.himind.y",
            "required": true,
            "min_version": "1.0.0",
            "version": "1.2.0",
            "sha256": "c".repeat(64),
            "source": {
                "kind": "github",
                "id": "src-1",
                "repository": "owner/repo",
                "reference": "plugin/com.himind.y@1.2.0",
                "artifact_url": "",
            },
            "pinned": true,
        }]);
        for signature in [
            None,
            Some(json!({
                "file_name": "com.himind.x-1.0.0.hmpkg",
                "file_size": 2048,
                "sha256": "b".repeat(64),
                "signature": "c2lnbmF0dXJl",
                "signature_key_id": "himind-production-2026",
                "signature_algorithm": "rsa-pss-sha256",
            })),
        ] {
            let plan = GithubPublishPlan {
                kind: "plugin".to_string(),
                id: "com.himind.x".to_string(),
                version: "1.0.0".to_string(),
                repository: "owner/repo".to_string(),
                commit: "deadbeef".to_string(),
                branch: "main".to_string(),
                release_name: "示例插件 v1.0.0".to_string(),
                release_notes: "首个版本".to_string(),
                channel: "stable".to_string(),
                prerelease: false,
                artifacts: vec![artifact.clone()],
                signature,
            };
            let manifest = build_release_manifest(
                &plan,
                "plugin/com.himind.x@1.0.0",
                &artifact,
                None,
                &dependencies,
                "0.3.30",
            );
            assert!(
                validator.is_valid(&manifest),
                "发布清单不符合契约: {manifest:#?}"
            );
        }
    }

    #[test]
    fn credential_errors_never_leak_the_token() {
        let message = describe_failure(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"message":"Bad credentials"}"#,
            "校验 GitHub 凭据",
        );
        assert!(message.contains("401"));
        assert!(!message.contains("ghp_"));
    }

    #[test]
    fn write_permission_follows_credential_shape() {
        // 个人令牌 / 用户令牌：看仓库的 permissions.push。
        assert!(decide_can_push(None, true, false));
        assert!(!decide_can_push(None, false, true));
        // 安装令牌：`GET /repos` 的 permissions 恒为 false，必须改用
        // 「签发令牌时的 contents 权限」+「安装覆盖范围」。
        assert!(decide_can_push(Some(true), false, true));
        assert!(!decide_can_push(Some(true), false, false));
        assert!(!decide_can_push(Some(false), true, true));
    }
}

#[cfg(test)]
mod github_catalog_write_tests {
    use super::*;
    use std::io::{BufRead, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn catalog_fixture() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "source_id": "source-1",
            "distribution_id": "owner/extensions",
            "channel": "stable",
            "catalog_id": "public",
            "generation": "old",
            "plugins": [],
            "skills": [],
            "workflows": [],
            "feature_packs": [{"id":"keep-me"}]
        }))
        .unwrap()
    }

    fn reply(stream: &mut TcpStream, status: &str, body: &[u8]) {
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(body).unwrap();
        stream.flush().unwrap();
    }

    fn request(stream: TcpStream) -> (String, Value) {
        let mut reader = std::io::BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if line.to_ascii_lowercase().starts_with("content-length:") {
                content_length = line.split_once(':').unwrap().1.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).unwrap();
        let request_line = first.trim().to_string();
        let value = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        (request_line, value)
    }

    #[test]
    fn contents_catalog_upsert_preserves_metadata_and_reads_back_exact_bytes() {
        let _guard = crate::store::paths::test_env_lock();
        let previous = std::env::var_os("HIMIND_GITHUB_API_BASE");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::env::set_var("HIMIND_GITHUB_API_BASE", format!("http://{address}"));
        let initial = catalog_fixture();
        let state = Arc::new(Mutex::new(initial));
        let server_state = state.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (line, _) = request(stream.try_clone().unwrap());
            assert!(
                line.starts_with("GET /repos/owner/repo/contents/.himind/catalog.json?ref=main"),
                "{line}"
            );
            let bytes = server_state.lock().unwrap().clone();
            reply(
                &mut stream,
                "200 OK",
                serde_json::to_vec(&json!({
                    "encoding":"base64",
                    "content":BASE64_STANDARD.encode(bytes),
                    "sha":"old-blob"
                }))
                .unwrap()
                .as_slice(),
            );

            let (mut stream, _) = listener.accept().unwrap();
            let (line, payload) = request(stream.try_clone().unwrap());
            assert!(
                line.starts_with("PUT /repos/owner/repo/contents/.himind/catalog.json "),
                "{line}"
            );
            assert_eq!(payload["sha"], "old-blob");
            let bytes = BASE64_STANDARD
                .decode(payload["content"].as_str().unwrap())
                .unwrap();
            *server_state.lock().unwrap() = bytes.clone();
            reply(
                &mut stream,
                "200 OK",
                serde_json::to_vec(&json!({
                    "content":{"sha":"new-blob"},
                    "commit":{"sha":"catalog-commit"}
                }))
                .unwrap()
                .as_slice(),
            );

            let (mut stream, _) = listener.accept().unwrap();
            let (line, _) = request(stream.try_clone().unwrap());
            assert!(
                line.starts_with("GET /repos/owner/repo/contents/.himind/catalog.json?ref=main"),
                "{line}"
            );
            reply(
                &mut stream,
                "200 OK",
                serde_json::to_vec(&json!({
                    "encoding":"base64",
                    "content":BASE64_STANDARD.encode(bytes),
                    "sha":"new-blob"
                }))
                .unwrap()
                .as_slice(),
            );
        });

        let entry = json!({
            "plugin_id":"com.himind.demo",
            "name":"Demo",
            "version":"1.0.0",
            "published_at":"2026-12-12T00:00:00Z",
            "channel":"stable",
            "file_name":"com.himind.demo-1.0.0.hmpkg",
            "file_size":4,
            "sha256":"a".repeat(64),
            "download_url":"https://example.invalid/demo.hmpkg",
            "release_tag":"plugin/com.himind.demo@1.0.0"
        });
        let identity = crate::app::extension_catalog::CatalogIdentity {
            distribution_id: "owner/extensions".into(),
            channel: "stable".into(),
            catalog_id: "public".into(),
        };
        let result = (|| {
            let client = GithubClient::new(Some("test-token"))?;
            upsert_catalog_contents(
                &client,
                "owner/repo",
                "main",
                ".himind/catalog.json",
                "source-tree-sha",
                &identity,
                "plugin",
                "com.himind.demo",
                "1.0.0",
                entry,
            )
        })()
        .unwrap();
        server.join().unwrap();
        match previous {
            Some(value) => std::env::set_var("HIMIND_GITHUB_API_BASE", value),
            None => std::env::remove_var("HIMIND_GITHUB_API_BASE"),
        }
        assert_eq!(result.blob_sha, "new-blob");
        assert_eq!(result.commit_sha, "catalog-commit");
        assert_eq!(result.source_tree, "source-tree-sha");
        let catalog: Value = serde_json::from_slice(&state.lock().unwrap()).unwrap();
        assert_eq!(catalog["feature_packs"][0]["id"], "keep-me");
        assert_eq!(catalog["plugins"][0]["source_tree"], "source-tree-sha");
        assert!(catalog["generation"].as_str().unwrap().starts_with("sync-"));
    }

    #[test]
    fn immutable_catalog_conflict_stops_catalog_release_and_asset_writes() {
        let _guard = crate::store::paths::test_env_lock();
        let previous = std::env::var_os("HIMIND_GITHUB_API_BASE");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::env::set_var("HIMIND_GITHUB_API_BASE", format!("http://{address}"));

        let mut catalog: Value = serde_json::from_slice(&catalog_fixture()).unwrap();
        catalog["plugins"] = json!([{
            "plugin_id":"com.himind.demo",
            "version":"1.0.0",
            "sha256":"b".repeat(64),
            "release_tag":"plugin/com.himind.demo@1.0.0"
        }]);
        let catalog_bytes = serde_json::to_vec(&catalog).unwrap();
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let server_received = received.clone();
        let server_catalog = catalog_bytes.clone();
        let server = std::thread::spawn(move || {
            let mut handle = |mut stream: TcpStream| {
                let (line, _) = request(stream.try_clone().unwrap());
                server_received.lock().unwrap().push(line.clone());
                if line.starts_with("GET /repos/owner/repo/git/commits/commit-1 ") {
                    reply(&mut stream, "200 OK", br#"{"tree":{"sha":"root-tree"}}"#);
                } else if line
                    .starts_with("GET /repos/owner/repo/contents/.himind/catalog.json?ref=main")
                {
                    reply(
                        &mut stream,
                        "200 OK",
                        serde_json::to_vec(&json!({
                            "encoding":"base64",
                            "content":BASE64_STANDARD.encode(&server_catalog),
                            "sha":"catalog-blob"
                        }))
                        .unwrap()
                        .as_slice(),
                    );
                } else {
                    reply(&mut stream, "201 Created", br#"{"id":7}"#);
                }
            };

            // The preflight must make exactly these two reads. Keep the local server
            // briefly available so a regressed publish callback can be observed too.
            let (stream, _) = listener.accept().unwrap();
            handle(stream);
            let (stream, _) = listener.accept().unwrap();
            handle(stream);
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_millis(150);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => handle(stream),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fake GitHub server accept failed: {error}"),
                }
            }
        });

        let identity = crate::app::extension_catalog::CatalogIdentity {
            distribution_id: "owner/extensions".into(),
            channel: "stable".into(),
            catalog_id: "public".into(),
        };
        let client = GithubClient::new(Some("test-token")).unwrap();
        let publish_client = GithubClient::new(Some("test-token")).unwrap();
        let result = after_catalog_preflight(
            || {
                preflight_catalog_with_client(
                    &client,
                    "owner/repo",
                    "main",
                    ".himind/catalog.json",
                    &identity,
                    "plugin",
                    "com.himind.demo",
                    "1.0.0",
                    &"a".repeat(64),
                    "plugin/com.himind.demo@1.0.0",
                    "commit-1",
                    "",
                )
                .map(|_| ())
            },
            move || {
                let release = publish_client
                    .post("/repos/owner/repo/releases")
                    .json(&json!({"tag_name":"plugin/com.himind.demo@1.0.0"}))
                    .send()?;
                if !release.status().is_success() {
                    return Err("fake Release create failed".into());
                }
                let upload = publish_client
                    .client
                    .post(format!("http://{address}/uploads/assets?name=demo.hmpkg"))
                    .body(b"artifact".to_vec())
                    .send()?;
                if !upload.status().is_success() {
                    return Err("fake Release asset upload failed".into());
                }
                Ok(())
            },
        );
        server.join().unwrap();
        match previous {
            Some(value) => std::env::set_var("HIMIND_GITHUB_API_BASE", value),
            None => std::env::remove_var("HIMIND_GITHUB_API_BASE"),
        }

        let error = result.unwrap_err().to_string();
        assert!(error.contains("already maps immutable plugin com.himind.demo@1.0.0"));
        let requests = received.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "unexpected fake GitHub requests: {requests:?}"
        );
        assert!(requests.iter().all(|line| line.starts_with("GET ")));
        assert!(
            !requests
                .iter()
                .any(|line| line.contains("/contents/.himind/catalog.json "))
        );
        assert!(!requests.iter().any(|line| line.contains("/releases")));
        assert!(!requests.iter().any(|line| line.contains("/uploads/")));
    }

    #[test]
    fn source_preflight_resolves_the_selected_extension_subdirectory_tree() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let previous = std::env::var_os("HIMIND_GITHUB_API_BASE");
        std::env::set_var("HIMIND_GITHUB_API_BASE", format!("http://{address}"));
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (line, _) = request(stream.try_clone().unwrap());
            assert!(
                line.starts_with("GET /repos/owner/repo/git/commits/commit-1 "),
                "{line}"
            );
            reply(&mut stream, "200 OK", br#"{"tree":{"sha":"root-tree"}}"#);

            let (mut stream, _) = listener.accept().unwrap();
            let (line, _) = request(stream.try_clone().unwrap());
            assert!(
                line.starts_with("GET /repos/owner/repo/git/trees/root-tree "),
                "{line}"
            );
            reply(
                &mut stream,
                "200 OK",
                br#"{"tree":[{"path":"skills","type":"tree","sha":"skills-tree"}]}"#,
            );

            let (mut stream, _) = listener.accept().unwrap();
            let (line, _) = request(stream.try_clone().unwrap());
            assert!(
                line.starts_with("GET /repos/owner/repo/git/trees/skills-tree "),
                "{line}"
            );
            reply(
                &mut stream,
                "200 OK",
                br#"{"tree":[{"path":"extension-authoring","type":"tree","sha":"extension-tree"}]}"#,
            );
        });

        let client = GithubClient::new(Some("test-token")).unwrap();
        let tree = source_tree_sha(
            &client,
            "owner/repo",
            "commit-1",
            "skills/extension-authoring",
        )
        .unwrap();
        server.join().unwrap();
        match previous {
            Some(value) => std::env::set_var("HIMIND_GITHUB_API_BASE", value),
            None => std::env::remove_var("HIMIND_GITHUB_API_BASE"),
        }
        assert_eq!(tree, "extension-tree");
        assert!(source_tree_sha(&client, "owner/repo", "", "skills/example").is_err());
    }
}
