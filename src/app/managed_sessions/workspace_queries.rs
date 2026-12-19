//! Read-only queries after desktop window and registered workspace validation.
use crate::session_service::workspace_browser as browser;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const INVALID: &str = "SESSION_FILE_QUERY_INVALID";
const NO_BASE: &str = "SESSION_WORKSPACE_BASE_UNAVAILABLE";
const MAX_MATCHES: usize = 200;

pub(super) fn search_text(workspace: &str, query: &str) -> Result<Value, String> {
    if query.len() > 240 || query.trim().is_empty() || query.chars().any(char::is_control) {
        return Err(INVALID.into());
    }
    let root = browser::root(workspace)?;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut matches = Vec::new();
    let mut scanned_files = 0;
    let mut bytes = 0;
    let mut truncated = false;
    let mut walk = walkdir::WalkDir::new(&root)
        .min_depth(1)
        .max_depth(10)
        .follow_links(false)
        .into_iter();
    // Count even ignored entries and failed reads toward the traversal budget.
    'scan: for index in 0..=10_000 {
        let Some(item) = walk.next() else { break };
        if index == 10_000 || Instant::now() >= deadline || bytes >= 32 * 1024 * 1024 {
            truncated = true;
            break;
        }
        let Ok(entry) = item else {
            truncated = true;
            continue;
        };
        let name = entry.file_name().to_string_lossy();
        let ignored =
            name.starts_with('.') || matches!(name.as_ref(), "node_modules" | "target" | "dist");
        #[cfg(windows)]
        let ignored = ignored || {
            use std::os::windows::fs::MetadataExt;
            !entry
                .metadata()
                .is_ok_and(|meta| meta.file_attributes() & 0x400 == 0)
        };
        if ignored {
            if entry.file_type().is_dir() {
                walk.skip_current_dir();
            }
            continue;
        }
        if entry.file_type().is_dir() && entry.depth() == 10 {
            truncated = true;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let Some(relative) = entry
            .path()
            .strip_prefix(&root)
            .ok()
            .and_then(|p| p.to_str())
        else {
            continue;
        };
        let path = relative.replace(std::path::MAIN_SEPARATOR, "/");
        let text = match browser::read(workspace, &path) {
            Ok(preview) => preview.text,
            Err("SESSION_WORKSPACE_RESOURCE_NOT_TEXT") => continue,
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        scanned_files += 1;
        bytes += text.len();
        for (line_index, line) in text.lines().enumerate() {
            let Some(offset) = line.find(query) else {
                continue;
            };
            if matches.len() == MAX_MATCHES {
                truncated = true;
                break 'scan;
            }
            let prefix = &line[..offset];
            let start = prefix.char_indices().rev().nth(39).map_or(0, |(i, _)| i);
            let preview: String = line[start..].chars().take(320).collect();
            matches.push(json!({"path":path,"line":line_index+1,"column":prefix.encode_utf16().count()+1,"preview":preview}));
        }
    }
    Ok(json!({"matches":matches,"truncated":truncated,"scanned_files":scanned_files}))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BranchQuery {
    base: String,
    path: Option<String>,
}

fn valid_base(base: &str) -> bool {
    base.len() <= 240
        && !base.starts_with('-')
        && !base.contains("..")
        && base.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.ends_with(".lock")
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
}

pub(super) fn branch_diff(workspace: &str, query: &str) -> Result<Value, String> {
    if query.len() > 8192 {
        return Err(INVALID.into());
    }
    let BranchQuery { base, path } = serde_json::from_str(query).map_err(|_| INVALID)?;
    if !valid_base(&base) {
        return Err(INVALID.into());
    }
    if let Some(path) = &path {
        browser::relative(path)?;
    }
    browser::git_workspace(workspace)?.ok_or("SESSION_WORKSPACE_NOT_GIT")?;
    let root = browser::root(workspace)?;
    // Pin HEAD so the list and patch describe the same committed snapshot.
    let head = browser::git_read(&root, &["rev-parse", "--verify", "HEAD^{commit}"], 128)?
        .ok_or(NO_BASE)?;
    let head = head.trim();
    let mut ancestor = None;
    for namespace in ["heads", "remotes"] {
        let reference = format!("refs/{namespace}/{base}");
        ancestor = browser::git_read(&root, &["merge-base", head, &reference], 128)?;
        if ancestor.is_some() {
            break;
        }
    }
    let ancestor = ancestor.ok_or(NO_BASE)?;
    let merge_base = ancestor.trim();
    let diff = |mode: &[&str], target: &str, limit| {
        let mut command = browser::git(&root, &[])?;
        command
            .args([
                "diff",
                "--relative",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-renames",
                "--submodule=short",
            ])
            .args(mode)
            .args([merge_base, head, "--", target]);
        let result = browser::git_output(command, limit)?;
        if !result.status.success() && !result.truncated {
            return Err(NO_BASE);
        }
        Ok(result)
    };
    let list = diff(&["--name-status", "-z"], ".", 1024 * 1024)?;
    let mut truncated = list.truncated;
    let mut files = Vec::new();
    // Only accept complete NUL-terminated fields, never a truncated path prefix.
    let complete = list.bytes.iter().rposition(|byte| *byte == 0).unwrap_or(0);
    let mut fields = list.bytes[..complete].split(|byte| *byte == 0);
    while let (Some(status), Some(name)) = (fields.next(), fields.next()) {
        if files.len() == 1000 {
            truncated = true;
            break;
        }
        let Ok(path) = std::str::from_utf8(name) else {
            truncated = true;
            continue;
        };
        if browser::relative(path).is_err() {
            truncated = true;
            continue;
        }
        let status = std::str::from_utf8(status).map_err(|_| NO_BASE)?;
        files.push(json!({"path":path,"status":status}));
    }
    let patch = if let Some(path) = path {
        if !files.iter().any(|file| file["path"] == path.as_str()) {
            return Err(INVALID.into());
        }
        let output = diff(&["--patch"], &path, 256 * 1024)?;
        truncated |= output.truncated;
        String::from_utf8_lossy(&output.bytes).into_owned()
    } else {
        String::new()
    };
    Ok(
        json!({"base":base,"merge_base":merge_base,"files":files,"patch":patch,"truncated":truncated}),
    )
}

#[cfg(test)]
#[path = "workspace_queries_tests.rs"]
mod tests;
