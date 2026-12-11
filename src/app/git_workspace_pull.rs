use super::{
    ensure_target, identity, oid, require_local_processing, run, save, text, GitWorkspace,
    Integration, Method, Request,
};
use crate::app::github_publisher::{normalize_repository_slug, GithubClient};
use crate::store::github_credentials;
use crate::workspace_lease::RuntimeLeaseGuard;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
pub(super) struct PullRequest {
    number: u64,
    repository: String,
    source_branch: String,
    url: String,
}

pub(in super::super) fn repository(target: &str, branch: &str) -> Result<String, String> {
    let remote = text(
        target,
        &["config", "--get", &format!("branch.{branch}.remote")],
    )
    .unwrap_or_else(|_| "origin".into());
    let remote = remote.trim_end();
    if remote.is_empty() || remote.starts_with('-') || remote == "." {
        return Err("PROJECT_GIT_PR_REMOTE_UNAVAILABLE".into());
    }
    let url = text(target, &["remote", "get-url", remote])?;
    github_repository(url.trim_end())
}

pub(in super::super) fn github_repository(url: &str) -> Result<String, String> {
    if !url.starts_with("https://github.com/") && !url.starts_with("git@github.com:") {
        return Err("PROJECT_GIT_PR_REMOTE_UNAVAILABLE".into());
    }
    normalize_repository_slug(url)
        .ok()
        .filter(|slug| {
            slug.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-._".contains(&b))
        })
        .ok_or_else(|| "PROJECT_GIT_PR_REMOTE_UNAVAILABLE".into())
}

pub(in super::super) fn published_tip(repository: &str, reference: &str) -> Result<String, String> {
    let branch = reference
        .strip_prefix("refs/heads/")
        .ok_or("PROJECT_GIT_PR_BRANCH_REQUIRED")?;
    let token = github_credentials::resolve_token().map_err(|_| "PROJECT_GIT_PR_AUTH_REQUIRED")?;
    let client = GithubClient::new(token.as_deref()).map_err(|_| "PROJECT_GIT_PR_UNAVAILABLE")?;
    let published = response(
        client
            .get(&format!("/repos/{repository}/commits"))
            .query(&[("sha", branch), ("per_page", "1")]),
    )?;
    published[0]["sha"]
        .as_str()
        .filter(|sha| {
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map(str::to_owned)
        .ok_or_else(|| "PROJECT_GIT_PR_RESPONSE_INVALID".into())
}

fn client() -> Result<GithubClient, String> {
    let token = github_credentials::resolve_token()
        .map_err(|_| "PROJECT_GIT_PR_AUTH_REQUIRED")?
        .ok_or("PROJECT_GIT_PR_AUTH_REQUIRED")?;
    GithubClient::new(Some(&token)).map_err(|_| "PROJECT_GIT_PR_UNAVAILABLE".into())
}

fn response(request: reqwest::blocking::RequestBuilder) -> Result<Value, String> {
    let response = request.send().map_err(|_| "PROJECT_GIT_PR_UNAVAILABLE")?;
    if !response.status().is_success() {
        return Err(format!(
            "PROJECT_GIT_PR_HTTP_{}",
            response.status().as_u16()
        ));
    }
    response
        .json()
        .map_err(|_| "PROJECT_GIT_PR_RESPONSE_INVALID".into())
}

fn apply_observation(integration: &mut Integration, value: &Value) -> Result<(), String> {
    let pull = integration
        .pull_request
        .as_ref()
        .ok_or("PROJECT_GIT_PR_UNAVAILABLE")?;
    if value["number"].as_u64() != Some(pull.number)
        || value["head"]["ref"] != pull.source_branch
        || value["head"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|head| !head.eq_ignore_ascii_case(&pull.repository))
        || value["head"]["sha"] != integration.source_head
        || value["base"]["ref"] != integration.target_branch
        || !value["base"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|base| base.eq_ignore_ascii_case(&pull.repository))
    {
        return Err("PROJECT_GIT_PR_IDENTITY_CHANGED".into());
    }
    match (value["state"].as_str(), value["merged"].as_bool()) {
        (Some("open"), Some(false)) => integration.state = "remote_open".into(),
        (Some("closed"), Some(false)) => integration.state = "remote_closed".into(),
        (Some("closed"), Some(true)) => {
            let merged = value["merge_commit_sha"]
                .as_str()
                .filter(|sha| {
                    matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                .ok_or("PROJECT_GIT_PR_RESPONSE_INVALID")?;
            let target = ensure_target(&integration.target, &integration.target_branch)?;
            integration.prepared = Some(merged.into());
            integration.state =
                if super::receipt_in_target(&integration.target, &target, integration)
                    && (!integration.submodules
                        || !super::super::submodules::initialized_links_need_sync(
                            &integration.target,
                        )?)
                {
                    "integrated".into()
                } else {
                    "remote_pending_sync".into()
                };
        }
        _ => return Err("PROJECT_GIT_PR_RESPONSE_INVALID".into()),
    }
    Ok(())
}

pub(super) fn create(
    row: &GitWorkspace,
    request: &Request,
    previous: Option<&Integration>,
    record: &Path,
) -> Result<Integration, String> {
    if previous.is_some_and(|existing| !existing.finished()) {
        return Err("PROJECT_GIT_TARGET_PENDING".into());
    }
    let (target, branch) = identity(row)?;
    let source = row
        .branch
        .as_deref()
        .filter(|source| *source != branch)
        .ok_or("PROJECT_GIT_PR_BRANCH_REQUIRED")?;
    let title = request
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| {
            !title.is_empty()
                && title.chars().count() <= 200
                && !title.chars().any(char::is_control)
        })
        .ok_or("PROJECT_GIT_PR_TITLE_REQUIRED")?;
    let _source = RuntimeLeaseGuard::acquire(Path::new(&row.path), "git-pull-request-source", 120)
        .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?;
    require_local_processing(&row.path)?;
    require_local_processing(target)?;
    let target_head = ensure_target(target, branch)?;
    let source_head = ensure_target(&row.path, source)?;
    if request.source_head.as_deref() != Some(&source_head)
        || request.target_head.as_deref() != Some(&target_head)
    {
        return Err("PROJECT_GIT_REVIEW_CHANGED".into());
    }
    if crate::session_service::workspace_browser::changes(&row.path)?.has_changes() {
        return Err("PROJECT_GIT_SOURCE_DIRTY".into());
    }
    let submodules = row.independent_clone
        || super::super::submodules::has_gitlinks(&row.path)?
        || super::super::submodules::has_gitlinks(target)?;
    if submodules {
        super::super::submodules::validate_parent_commit(
            &request.project_id,
            &row.path,
            &target_head,
            &source_head,
        )?;
    }
    let repository = repository(target, branch)?;
    let owner = repository
        .split_once('/')
        .ok_or("PROJECT_GIT_PR_REMOTE_UNAVAILABLE")?
        .0;
    let client = client()?;
    let path = format!("/repos/{repository}/pulls");
    let published = response(
        client
            .get(&format!("/repos/{repository}/commits"))
            .query(&[("sha", source), ("per_page", "1")]),
    )?;
    if published[0]["sha"] != source_head {
        return Err("PROJECT_GIT_PR_SOURCE_NOT_PUBLISHED".into());
    }
    let qualified_head = format!("{owner}:{source}");
    let matches = response(client.get(&path).query(&[
        ("state", "open"),
        ("head", &qualified_head),
        ("base", branch),
        ("per_page", "2"),
    ]))?;
    let matches = matches
        .as_array()
        .ok_or("PROJECT_GIT_PR_RESPONSE_INVALID")?;
    if matches.len() > 1 {
        return Err("PROJECT_GIT_PR_IDENTITY_CHANGED".into());
    }
    let number = match matches.first() {
        Some(value) => value["number"].as_u64(),
        None => response(client.post(&path).json(&json!({
            "title":title,"head":source,"base":branch,"draft":true
        })))?["number"]
            .as_u64(),
    }
    .filter(|number| *number > 0)
    .ok_or("PROJECT_GIT_PR_RESPONSE_INVALID")?;
    let mut integration = Integration {
        source: row.path.clone(),
        source_head,
        through_commit: None,
        pull_request: Some(PullRequest {
            number,
            url: format!("https://github.com/{repository}/pull/{number}"),
            repository,
            source_branch: source.into(),
        }),
        submodules,
        target: target.into(),
        target_head,
        target_branch: branch.into(),
        prepared: None,
        method: Method::Squash,
        checkout: PathBuf::new(),
        state: "remote_open".into(),
    };
    save(record, &integration)?;
    refresh(&mut integration, record)?;
    Ok(integration)
}

pub(super) fn refresh(integration: &mut Integration, record: &Path) -> Result<(), String> {
    let pull = integration
        .pull_request
        .as_ref()
        .ok_or("PROJECT_GIT_PR_UNAVAILABLE")?;
    if !repository(&integration.target, &integration.target_branch)?
        .eq_ignore_ascii_case(&pull.repository)
    {
        return Err("PROJECT_GIT_PR_IDENTITY_CHANGED".into());
    }
    let path = format!("/repos/{}/pulls/{}", pull.repository, pull.number);
    let status = response(client()?.get(&path))?;
    apply_observation(integration, &status)?;
    save(record, integration)
}

pub(super) fn synchronize(
    integration: &mut Integration,
    record: &Path,
    key: &str,
) -> Result<(), String> {
    let _target =
        RuntimeLeaseGuard::acquire(Path::new(&integration.target), "git-pr-sync-target", 120)
            .map_err(|_| "PROJECT_GIT_WORKSPACE_OCCUPIED")?;
    let pull = integration
        .pull_request
        .as_ref()
        .ok_or("PROJECT_GIT_PR_UNAVAILABLE")?;
    require_local_processing(&integration.target)?;
    let current = ensure_target(&integration.target, &integration.target_branch)?;
    let rewrites = run(
        &integration.target,
        &["config", "--name-only", "--get-regexp", r"^url\."],
        8192,
    )?;
    if rewrites.status.code() != Some(1) {
        return Err("PROJECT_GIT_PR_REMOTE_REWRITE".into());
    }
    let token = github_credentials::resolve_token()
        .map_err(|_| "PROJECT_GIT_PR_AUTH_REQUIRED")?
        .ok_or("PROJECT_GIT_PR_AUTH_REQUIRED")?;
    let authorization =
        base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"));
    let upstream = format!("refs/himind/pr-sync/{key}/{}", pull.number);
    let remote = format!("https://github.com/{}.git", pull.repository);
    let mut fetch =
        crate::session_service::workspace_browser::git(Path::new(&integration.target), &[])?;
    fetch
        .args([
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.sslVerify=true",
            "-c",
            "credential.helper=",
        ])
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", format!("http.{remote}.extraHeader"))
        .env(
            "GIT_CONFIG_VALUE_0",
            format!("Authorization: Basic {authorization}"),
        )
        .args([
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            &remote,
            &format!("refs/heads/{}:{upstream}", integration.target_branch),
        ]);
    if !crate::session_service::workspace_browser::git_output(fetch, 8192)?
        .status
        .success()
    {
        return Err("PROJECT_GIT_PR_FETCH_FAILED".into());
    }
    let upstream = oid(&integration.target, &["rev-parse", &upstream])?;
    synchronize_commit(integration, record, &current, &upstream)
}

fn synchronize_commit(
    integration: &mut Integration,
    record: &Path,
    current: &str,
    upstream: &str,
) -> Result<(), String> {
    if !super::receipt_in_target(&integration.target, upstream, integration) {
        return Err("PROJECT_GIT_PR_MERGE_NOT_ON_TARGET".into());
    }
    if ensure_target(&integration.target, &integration.target_branch)? != current {
        return Err("PROJECT_GIT_TARGET_CHANGED".into());
    }
    let _ = run(
        &integration.target,
        &["merge", "--ff-only", "--no-autostash", upstream],
        8192,
    )?;
    let current = ensure_target(&integration.target, &integration.target_branch)?;
    if super::receipt_in_target(&integration.target, &current, integration)
        && (!integration.submodules
            || !super::super::submodules::initialized_links_need_sync(&integration.target)?)
    {
        integration.state = "integrated".into();
        save(record, integration)?;
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::super::super::tests::git;
    use super::*;
    use std::fs;

    #[test]
    fn creates_and_refreshes_a_reviewed_draft_pull_request_through_the_github_client() {
        use std::{
            ffi::OsString,
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
            time::{Duration, Instant},
        };
        let _environment = crate::store::paths::test_env_lock();
        let (fixture, row, mut request, operations) = super::super::tests::fixture(false);
        let (target, branch) = identity(&row).unwrap();
        git(
            Path::new(target),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/fixture/review.git",
            ],
        );
        request.title = Some("Review the fixture change".into());
        let reviewed = request.source_head.clone().unwrap();
        let base = request.target_head.clone().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        struct RestoreEnvironment(Vec<(&'static str, Option<OsString>)>);
        impl Drop for RestoreEnvironment {
            fn drop(&mut self) {
                for (name, value) in self.0.drain(..) {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }
        let mut restore = RestoreEnvironment(Vec::new());
        for (name, value) in [
            (
                "HIMIND_AGENT_HOME",
                fixture.0.join("profile").into_os_string(),
            ),
            ("HIMIND_GITHUB_API_BASE", api.into()),
            ("NO_PROXY", "127.0.0.1".into()),
        ] {
            restore.0.push((name, std::env::var_os(name)));
            std::env::set_var(name, value);
        }
        let token = "fixture-pull-token";
        github_credentials::set_account("fixture", token, "", &["fixture/review".into()]).unwrap();
        let source = Path::new(&row.path);
        git(
            source,
            &["commit", "--allow-empty", "-m", "Simulated remote merge"],
        );
        let merged = oid(&row.path, &["rev-parse", "HEAD"]).unwrap();
        git(source, &["reset", "--hard", &reviewed]);
        let expected_merged = merged.clone();
        let expected_source = reviewed.clone();
        let api = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            for (index, prefix) in [
                "GET /repos/fixture/review/commits?",
                "GET /repos/fixture/review/pulls?",
                "POST /repos/fixture/review/pulls ",
                "GET /repos/fixture/review/pulls/12 ",
                "GET /repos/fixture/review/pulls/12 ",
            ]
            .into_iter()
            .enumerate()
            {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            std::thread::sleep(Duration::from_millis(10))
                        }
                        Err(error) => panic!("missing API call {index}: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with(prefix), "{line}");
                if index == 0 {
                    assert!(line.contains("sha=task"));
                }
                let mut length = 0;
                let mut authorized = false;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        } else if name.eq_ignore_ascii_case("authorization") {
                            authorized = value.trim() == format!("Bearer {token}");
                        }
                    }
                }
                assert!(authorized);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                if index == 2 {
                    assert_eq!(
                        serde_json::from_slice::<Value>(&body).unwrap(),
                        json!({
                            "title":"Review the fixture change","head":"task","base":"trunk","draft":true
                        })
                    );
                }
                let response = match index {
                    0 => json!([{"sha":expected_source}]),
                    1 => json!([]),
                    2 => json!({"number":12}),
                    _ => json!({
                        "number":12,"state":if index==3 {"open"} else {"closed"},"merged":index==4,
                        "merge_commit_sha":expected_merged,
                        "head":{"ref":"task","sha":expected_source,"repo":{"full_name":"fixture/review"}},
                        "base":{"ref":"trunk","repo":{"full_name":"fixture/review"}}
                    }),
                }.to_string();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            }
        });

        let record = operations.join("github.json");
        let mut integration = create(&row, &request, None, &record).unwrap();
        assert_eq!(integration.state, "remote_open");
        assert!(create(&row, &request, Some(&integration), &record).is_err());
        refresh(&mut integration, &record).unwrap();
        assert_eq!(integration.state, "remote_pending_sync");
        assert_eq!(oid(target, &["rev-parse", "HEAD"]).unwrap(), base);
        synchronize_commit(&mut integration, &record, &base, &merged).unwrap();
        assert_eq!(integration.state, "integrated");
        assert_eq!(ensure_target(target, branch).unwrap(), merged);
        api.join().unwrap();
    }

    #[test]
    fn github_merge_requires_the_reviewed_head_and_preserves_local_changes_until_sync() {
        let (_fixture, row, request, operations) = super::super::tests::fixture(false);
        let (target, branch) = identity(&row).unwrap();
        let reviewed = request.source_head.unwrap();
        let base = request.target_head.unwrap();
        let record = operations.join("remote.json");
        let mut integration = Integration {
            source: row.path.clone(),
            source_head: reviewed.clone(),
            through_commit: None,
            pull_request: Some(PullRequest {
                number: 12,
                repository: "space/repo".into(),
                source_branch: "task".into(),
                url: "https://github.com/space/repo/pull/12".into(),
            }),
            submodules: false,
            target: target.into(),
            target_head: base.clone(),
            target_branch: branch.into(),
            prepared: None,
            method: Method::Squash,
            checkout: PathBuf::new(),
            state: "remote_open".into(),
        };
        git(
            Path::new(&integration.source),
            &["commit", "--allow-empty", "-m", "GitHub result"],
        );
        let remote = oid(&integration.source, &["rev-parse", "HEAD"]).unwrap();
        let mut result = json!({"number":12,"state":"closed","merged":true,"merge_commit_sha":remote,
            "head":{"ref":"task","sha":"wrong","repo":{"full_name":"space/repo"}},
            "base":{"ref":"trunk","repo":{"full_name":"space/repo"}}});
        assert!(apply_observation(&mut integration, &result).is_err());
        assert_eq!(integration.state, "remote_open");
        result["head"]["sha"] = json!(reviewed);
        apply_observation(&mut integration, &result).unwrap();
        assert_eq!(integration.state, "remote_pending_sync");
        assert!(synchronize_commit(&mut integration, &record, &base, &base).is_err());
        let local = Path::new(&integration.target).join("feature.txt");
        fs::write(&local, "unsaved\n").unwrap();
        synchronize_commit(&mut integration, &record, &base, &remote).unwrap();
        assert_eq!(integration.state, "remote_pending_sync");
        assert_eq!(fs::read_to_string(&local).unwrap(), "unsaved\n");
        fs::write(&local, "base\n").unwrap();
        synchronize_commit(&mut integration, &record, &base, &remote).unwrap();
        assert_eq!(integration.state, "integrated");
        assert_eq!(fs::read_to_string(&local).unwrap(), "source\n");
    }
}
