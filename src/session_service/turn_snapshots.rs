//! Process-local observations, not a Git diff or a claim of authorship. Never
//! reconstruct a missing baseline from the current working tree.
use super::{local_results::ordinary_chain, workspace_browser};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const MAX_ENTRIES: usize = 1500;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_ACTIVE: usize = 12;
const MAX_HISTORY: usize = 32;

#[derive(Default)]
struct Scan {
    text: BTreeMap<String, String>,
    // Only infer absence from an exhaustive listing, never a failed read.
    seen: BTreeSet<String>,
    listed: BTreeSet<String>,
    partial: bool,
}
impl Scan {
    fn absent(&self, path: &str) -> bool {
        let mut current = path;
        loop {
            if self.seen.contains(current) {
                return false;
            }
            let parent = current.rsplit_once('/').map_or("", |(p, _)| p);
            if self.listed.contains(parent) {
                return true;
            }
            if parent.is_empty() {
                return false;
            }
            current = parent;
        }
    }
}

fn scan(workspace: &str, canonical: &Path) -> Scan {
    let mut out = Scan::default();
    let Ok(root) = workspace_browser::root(workspace) else {
        out.partial = true;
        return out;
    };
    if root.canonicalize().ok().as_deref() != Some(canonical) {
        out.partial = true;
        return out;
    }
    let start = Instant::now();
    let mut budget = MAX_BYTES;
    let mut remaining = MAX_ENTRIES;
    let mut pending = VecDeque::from([String::new()]);
    while let Some(dir) = pending.pop_front() {
        let target = root.join(&dir);
        if !ordinary_chain(&target).is_ok_and(|m| m.is_dir()) {
            out.partial = true;
            continue;
        }
        let Ok(entries) = fs::read_dir(target) else {
            out.partial = true;
            continue;
        };
        let mut complete = true;
        for entry in entries {
            if remaining == 0 || start.elapsed() > Duration::from_millis(250) {
                out.partial = true;
                return out;
            }
            remaining -= 1;
            let Ok(entry) = entry else {
                out.partial = true;
                complete = false;
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                out.partial = true;
                complete = false;
                continue;
            };
            let path = if dir.is_empty() {
                name.clone()
            } else {
                format!("{dir}/{name}")
            };
            if path.len() > 512 || name.contains(['\\', ':']) || name.chars().any(char::is_control)
            {
                out.partial = true;
                complete = false;
                continue;
            }
            out.seen.insert(path.clone());
            let lower = name.to_ascii_lowercase();
            if lower == ".git" {
                continue;
            }
            if lower.starts_with('.')
                || matches!(
                    lower.as_str(),
                    "target"
                        | "dist"
                        | "build"
                        | "node_modules"
                        | "vendor"
                        | "__pycache__"
                        | "id_rsa"
                        | "id_ed25519"
                )
                || [
                    "credential",
                    "secret",
                    "password",
                    "token",
                    "private_key",
                    "api_key",
                ]
                .iter()
                .any(|part| lower.contains(*part))
            {
                out.partial = true;
                continue;
            }
            let Ok(meta) = ordinary_chain(&entry.path()) else {
                out.partial = true;
                continue;
            };
            if meta.is_dir() {
                pending.push_back(path);
                continue;
            }
            let extension = lower.rsplit_once('.').map_or("", |(_, ext)| ext);
            if !meta.is_file()
                || meta.len() > budget as u64
                || !matches!(
                    extension,
                    "rs" | "js"
                        | "ts"
                        | "jsx"
                        | "tsx"
                        | "py"
                        | "go"
                        | "c"
                        | "cpp"
                        | "h"
                        | "java"
                        | "cs"
                        | "vue"
                        | "css"
                        | "scss"
                        | "html"
                        | "md"
                        | "txt"
                        | "json"
                        | "yaml"
                        | "yml"
                        | "toml"
                        | "sh"
                        | "sql"
                )
            {
                out.partial = true;
                continue;
            }
            match workspace_browser::read(workspace, &path) {
                Ok(file) if file.text.len() <= budget => {
                    budget -= file.text.len();
                    out.text.insert(path, file.text);
                }
                _ => out.partial = true,
            }
        }
        if complete {
            out.listed.insert(dir);
        }
    }
    out
}

fn diff(before: Scan, after: Scan, turn: &str, concurrent: bool) -> Value {
    let mut partial = before.partial || after.partial || concurrent;
    let mut files = Vec::new();
    if !concurrent {
        for path in before
            .text
            .keys()
            .chain(after.text.keys())
            .collect::<BTreeSet<_>>()
        {
            let old = before.text.get(path);
            let new = after.text.get(path);
            if old == new {
                continue;
            }
            if (old.is_none() && !before.absent(path)) || (new.is_none() && !after.absent(path)) {
                partial = true;
                continue;
            }
            if files.len() == 128 {
                partial = true;
                break;
            }
            files.push(json!({"path":path,"before":old,"after":new}));
        }
    }
    json!({"turnId":turn,"partial":partial,"concurrent":concurrent,"files":files})
}

struct Active {
    owner: String,
    session: String,
    workspace: String,
    canonical: PathBuf,
    turn: Option<String>,
    early: Option<String>,
    writable: bool,
    before: Option<Scan>,
    concurrent: bool,
}
struct Finished {
    owner: String,
    canonical: PathBuf,
    value: Value,
}
#[derive(Default)]
struct Cache {
    recovering: BTreeSet<PathBuf>,
    next: u64,
    active: BTreeMap<u64, Active>,
    history: VecDeque<Finished>,
}
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

pub(super) const BUSY: &str = "SESSION_WORKSPACE_RECOVERY_BUSY";
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

struct Recovery(PathBuf);
impl Drop for Recovery {
    fn drop(&mut self) {
        if let Ok(mut cache) = CACHE.lock() {
            cache.recovering.remove(&self.0);
        }
    }
}

/// Reserve before reading history. Hold the reservation (not the mutex) across
/// validation and application, releasing on error or unwind as well.
pub(crate) fn with_recovery<T>(
    session_id: &str,
    workspace: &Path,
    operation: impl FnOnce(Value) -> Result<T, String>,
) -> Result<T, String> {
    let canonical = workspace
        .canonicalize()
        .map_err(|_| "SESSION_WORKSPACE_REQUIRED")?;
    let mut cache = CACHE.lock().map_err(|_| BUSY)?;
    if cache
        .active
        .values()
        .any(|a| overlaps(&a.canonical, &canonical))
        || cache.recovering.iter().any(|r| overlaps(r, &canonical))
    {
        return Err(BUSY.into());
    }
    cache.recovering.insert(canonical.clone());
    let guard = Recovery(canonical);
    drop(cache);
    operation(read(session_id, &guard.0))
}

pub(super) fn begin(
    owner: &str,
    session: &str,
    workspace: Option<&str>,
    access: Option<&str>,
) -> Result<Option<u64>, String> {
    let Some(workspace) = workspace else {
        return Ok(None);
    };
    let Some(canonical) = workspace_browser::root(workspace)
        .ok()
        .and_then(|p| p.canonicalize().ok())
    else {
        return Ok(None);
    };
    let mut cache = CACHE.lock().map_err(|_| BUSY)?;
    if cache.recovering.iter().any(|r| overlaps(r, &canonical)) {
        return Err(BUSY.into());
    }
    let mut concurrent = false;
    for active in cache.active.values_mut() {
        if overlaps(&active.canonical, &canonical) {
            active.concurrent = true;
            concurrent = true;
        }
    }
    let limited = cache.active.len() >= MAX_ACTIVE;
    cache.next += 1;
    let ticket = cache.next;
    cache.active.insert(
        ticket,
        Active {
            owner: owner.into(),
            session: session.into(),
            workspace: workspace.into(),
            canonical: canonical.clone(),
            turn: None,
            early: None,
            writable: matches!(access, Some("workspace_write" | "full_access")),
            before: None,
            concurrent,
        },
    );
    drop(cache);
    let before = if concurrent || limited {
        Scan {
            partial: true,
            ..Default::default()
        }
    } else {
        scan(workspace, &canonical)
    };
    CACHE
        .lock()
        .map_err(|_| BUSY)?
        .active
        .get_mut(&ticket)
        .ok_or(BUSY)?
        .before = Some(before);
    Ok(Some(ticket))
}

pub(super) fn bind(ticket: u64, turn: Option<&str>) {
    let Ok(mut cache) = CACHE.lock() else { return };
    let Some(turn) = turn.filter(|id| !id.is_empty()) else {
        cache.active.remove(&ticket);
        return;
    };
    let Some(active) = cache.active.get_mut(&ticket) else {
        return;
    };
    active.turn = Some(turn.into());
    if active.early.as_deref() == Some(turn) {
        let session = active.session.clone();
        drop(cache);
        terminal(&session, Some(turn), "turn.completed");
    }
}

pub(crate) fn terminal(session: &str, turn: Option<&str>, kind: &str) {
    if !matches!(kind, "turn.completed" | "turn.failed" | "turn.canceled") {
        return;
    }
    let Some(turn) = turn else { return };
    let Ok(mut cache) = CACHE.lock() else { return };
    let mut found = None;
    for (&ticket, active) in &mut cache.active {
        if active.session != session {
            continue;
        }
        if active.turn.is_none() {
            active.early = Some(turn.into());
            continue;
        }
        if active.turn.as_deref() == Some(turn) {
            if let Some(before) = active.before.take() {
                found = Some((
                    ticket,
                    before,
                    active.workspace.clone(),
                    active.canonical.clone(),
                    active.concurrent,
                ));
                break;
            }
        }
    }
    drop(cache);
    let Some((ticket, before, workspace, canonical, concurrent)) = found else {
        return;
    };
    let after = if concurrent {
        Scan::default()
    } else {
        scan(&workspace, &canonical)
    };
    let Ok(mut cache) = CACHE.lock() else { return };
    let Some(active) = cache.active.remove(&ticket) else {
        return;
    };
    let mut value = diff(before, after, turn, active.concurrent);
    value["restoreEligible"] =
        json!(active.writable && !active.concurrent && value["partial"] == false);
    cache.history.push_back(Finished {
        owner: active.owner,
        canonical,
        value,
    });
    if cache.history.len() > MAX_HISTORY {
        cache.history.pop_front();
    }
}

pub(crate) fn read(session_id: &str, workspace: &Path) -> Value {
    let mut turns = Vec::new();
    if let Ok(canonical) = workspace.canonicalize() {
        if let Ok(cache) = CACHE.lock() {
            for entry in &cache.history {
                if entry.owner == session_id && entry.canonical == canonical {
                    turns.push(entry.value.clone());
                }
            }
        }
    }
    json!({"turns":turns})
}

#[cfg(test)]
mod tests;
