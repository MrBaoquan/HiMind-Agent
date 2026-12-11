//! Short-lived, bounded metadata snapshots for stable desktop work pagination.
//! These are read projections; native sessions and their permissions stay owned
//! by the existing session service. No snapshot is an execution authorization.
use super::session_catalog::CatalogSummary;
use super::*;
use crate::session_service::runtime::control::SessionRuntimeReference;
use serde_json::json;
use std::collections::VecDeque;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::Instant;

const TTL: Duration = Duration::from_secs(15 * 60);
const MAX_ROW_BYTES: usize = 32 * 1024;
const MAX_ROWS: usize = 250_000;
const MAX_SNAPSHOT_BYTES: u64 = 80 * 1024 * 1024;
const WRITE_BUFFER_BYTES: usize = 64 * 1024;
// Reserve room for one snapshot being built while the cache is at its limit.
const MAX_CACHE_BYTES: u64 = 240 * 1024 * 1024 - MAX_SNAPSHOT_BYTES;
const MAX_SNAPSHOTS: usize = 8;

#[derive(Clone)]
struct Snapshot {
    id: String,
    ledger: PathBuf,
    scope: String,
    file: Arc<SnapshotFile>,
    created: Instant,
    observed_at: String,
}
static SNAPSHOTS: LazyLock<Mutex<VecDeque<Snapshot>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
static SNAPSHOT_BUILD: Mutex<()> = Mutex::new(());

struct SnapshotFile {
    path: PathBuf,
    offsets: Vec<u64>,
    bytes: u64,
}

impl Drop for SnapshotFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// This process-local cache already stores the row boundaries. Store fields
// positionally to avoid writing the same JSON keys for every conversation.
type Record = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
    bool,
    bool,
    bool,
    Option<String>,
    bool,
);

fn snapshot_directory(ledger: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let root = ledger.parent().ok_or("WORK_CATALOG_SNAPSHOT_UNAVAILABLE")?;
    let directory = root.join("cache").join("work-catalog");
    fs::create_dir_all(&directory)?;
    let metadata = fs::symlink_metadata(&directory)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("WORK_CATALOG_SNAPSHOT_UNAVAILABLE".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("WORK_CATALOG_SNAPSHOT_UNAVAILABLE".into());
        }
    }
    for entry in fs::read_dir(&directory)?.filter_map(Result::ok) {
        let name = entry.file_name();
        let snapshot = name
            .to_str()
            .and_then(|name| name.strip_suffix(".snapshot"))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        if snapshot
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|time| time.elapsed().ok())
                .is_some_and(|age| age >= TTL)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(directory)
}

fn matches_metadata(
    reference: &SessionRuntimeReference,
    summary: &CatalogSummary,
    query: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    let text = [
        summary.custom_title.as_deref(),
        summary.title.as_deref(),
        Some(reference.session_id.as_str()),
        reference.project_id.as_deref(),
        reference.workspace_ref.as_deref(),
        Some(reference.runtime_provider.as_str()),
        Some(reference.provider_session_id.as_str()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
    .to_lowercase();
    query.split_whitespace().all(|token| text.contains(token))
}

fn build_snapshot(
    ledger: &LocalRunLedger,
    projects: Option<&[String]>,
    query: &str,
    scope: String,
) -> Result<Snapshot, Box<dyn Error>> {
    let id = format!("{:032x}", rand::random::<u128>());
    let path = snapshot_directory(ledger.path())?.join(format!("{id}.snapshot"));
    let opened = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let mut file = SnapshotFile {
        path,
        offsets: Vec::new(),
        bytes: 0,
    };
    let mut writer = BufWriter::with_capacity(WRITE_BUFFER_BYTES, opened);
    let mut write_record = |bytes: &[u8]| -> Result<(), Box<dyn Error>> {
        if bytes.len() > MAX_ROW_BYTES
            || file.offsets.len() == MAX_ROWS
            || file.bytes + bytes.len() as u64 > MAX_SNAPSHOT_BYTES
        {
            return Err("WORK_CATALOG_SNAPSHOT_TOO_LARGE".into());
        }
        writer.write_all(bytes)?;
        file.offsets.push(file.bytes);
        file.bytes += bytes.len() as u64;
        Ok(())
    };
    if query.is_empty() {
        ledger.visit_snapshot_records(projects, |record| write_record(record.as_bytes()))?;
    } else {
        let mut bytes = Vec::new();
        ledger.visit_session_catalog(
            usize::MAX,
            0,
            projects,
            None,
            None,
            Some(false),
            false,
            None,
            |reference, summary| {
                if !matches_metadata(&reference, &summary, query) {
                    return Ok(());
                }
                bytes.clear();
                let record: Record = (
                    reference.session_id,
                    reference.runtime_provider,
                    reference.provider_session_id,
                    reference.history_session_id,
                    reference.workspace_ref,
                    reference.project_id,
                    summary.title,
                    summary.created_at,
                    summary.updated_at,
                    summary.pinned,
                    summary.archived,
                    summary.deleted,
                    summary.custom_title,
                    summary.completed,
                );
                serde_json::to_writer(&mut bytes, &record)?;
                write_record(&bytes)
            },
        )?;
    }
    writer.flush()?;
    Ok(Snapshot {
        id,
        ledger: ledger.path().to_owned(),
        scope,
        file: Arc::new(file),
        created: Instant::now(),
        observed_at: unix_now_string(),
    })
}

fn cursor(value: &str) -> Result<(&str, usize), Box<dyn Error>> {
    let parts: Vec<_> = value.split(':').collect();
    if parts.len() != 4
        || parts[0] != "work"
        || parts[1] != "v1"
        || parts[2].len() != 32
        || !parts[2].bytes().all(|byte| byte.is_ascii_hexdigit())
        || parts[3].is_empty()
        || !parts[3].bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err("WORK_CATALOG_CURSOR_INVALID".into());
    }
    Ok((
        parts[2],
        parts[3]
            .parse()
            .map_err(|_| "WORK_CATALOG_CURSOR_INVALID")?,
    ))
}

fn page(snapshot: &Snapshot, offset: usize, limit: usize) -> Result<Value, Box<dyn Error>> {
    let offsets = &snapshot.file.offsets;
    if offset > offsets.len() {
        return Err("WORK_CATALOG_CURSOR_INVALID".into());
    }
    let end = (offset + limit).min(offsets.len());
    let mut sessions = Vec::with_capacity(end - offset);
    let mut summaries = serde_json::Map::new();
    if offset < end {
        let opened =
            fs::File::open(&snapshot.file.path).map_err(|_| "WORK_CATALOG_SNAPSHOT_EXPIRED")?;
        if opened.metadata()?.len() != snapshot.file.bytes {
            return Err("WORK_CATALOG_SNAPSHOT_INVALID".into());
        }
        let mut reader = BufReader::new(opened);
        reader.seek(SeekFrom::Start(offsets[offset]))?;
        let mut bytes = Vec::new();
        for index in offset..end {
            let row_end = offsets
                .get(index + 1)
                .copied()
                .unwrap_or(snapshot.file.bytes);
            bytes.resize((row_end - offsets[index]) as usize, 0);
            reader.read_exact(&mut bytes)?;
            let (
                session_id,
                runtime_provider,
                provider_session_id,
                history_session_id,
                workspace_ref,
                project_id,
                title,
                created_at,
                updated_at,
                pinned,
                archived,
                deleted,
                custom_title,
                completed,
            ): Record =
                serde_json::from_slice(&bytes).map_err(|_| "WORK_CATALOG_SNAPSHOT_INVALID")?;
            let reference = SessionRuntimeReference {
                session_id,
                runtime_provider,
                provider_session_id,
                history_session_id,
                workspace_ref,
                project_id,
            };
            let summary = CatalogSummary {
                title,
                created_at,
                updated_at,
                pinned,
                archived,
                deleted,
                custom_title,
                completed,
            };
            summaries.insert(reference.session_id.clone(), serde_json::to_value(summary)?);
            sessions.push(reference);
        }
    }
    Ok(json!({
        "sessions":sessions,"summaries":summaries,"total":offsets.len(),
        "next_cursor":(end < offsets.len()).then(||format!("work:v1:{}:{end}",snapshot.id)),
        "snapshot_id":snapshot.id,"observed_at":snapshot.observed_at,"omitted":0,
        "schema_version":"work.conversations.v1"
    }))
}

impl LocalRunLedger {
    pub(crate) fn session_catalog_page(
        &self,
        limit: usize,
        continuation: Option<&str>,
        project_ids: Option<&[String]>,
    ) -> Result<Value, Box<dyn Error>> {
        self.session_catalog_search_page(limit, continuation, project_ids, None)
    }

    pub(crate) fn session_catalog_search_page(
        &self,
        limit: usize,
        continuation: Option<&str>,
        project_ids: Option<&[String]>,
        metadata_query: Option<&str>,
    ) -> Result<Value, Box<dyn Error>> {
        if !(1..=200).contains(&limit) {
            return Err("SESSION_LIMIT_INVALID".into());
        }
        let raw = metadata_query.unwrap_or("");
        if raw.chars().count() > 200 || raw.chars().any(char::is_control) {
            return Err("SESSION_QUERY_INVALID".into());
        }
        let query = raw
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let projects = project_ids.map(|ids| {
            let mut ids = ids.to_vec();
            ids.sort();
            ids.dedup();
            ids
        });
        let scope = serde_json::to_string(&(&projects, &query))?;
        let mut result = if let Some(continuation) = continuation.filter(|value| !value.is_empty())
        {
            let (id, offset) = cursor(continuation)?;
            let snapshot = {
                let mut cache = SNAPSHOTS
                    .lock()
                    .map_err(|_| "WORK_CATALOG_SNAPSHOT_UNAVAILABLE")?;
                cache.retain(|snapshot| snapshot.created.elapsed() < TTL);
                cache
                    .iter()
                    .find(|snapshot| snapshot.id == id)
                    .cloned()
                    .ok_or("WORK_CATALOG_SNAPSHOT_EXPIRED")?
            };
            if snapshot.ledger != self.path() || snapshot.scope != scope {
                return Err("WORK_CATALOG_CURSOR_SCOPE_MISMATCH".into());
            }
            page(&snapshot, offset, limit)?
        } else {
            let _build = SNAPSHOT_BUILD
                .lock()
                .map_err(|_| "WORK_CATALOG_SNAPSHOT_UNAVAILABLE")?;
            let snapshot = build_snapshot(self, projects.as_deref(), &query, scope)?;
            let result = page(&snapshot, 0, limit)?;
            let mut cache = SNAPSHOTS
                .lock()
                .map_err(|_| "WORK_CATALOG_SNAPSHOT_UNAVAILABLE")?;
            cache.retain(|snapshot| snapshot.created.elapsed() < TTL);
            while cache.len() >= MAX_SNAPSHOTS
                || cache
                    .iter()
                    .map(|snapshot| snapshot.file.bytes)
                    .sum::<u64>()
                    + snapshot.file.bytes
                    > MAX_CACHE_BYTES
            {
                cache.pop_front();
            }
            cache.push_back(snapshot);
            result
        };
        // A frozen ordering never grants continued access to a session removed
        // or assigned to a private channel after snapshot creation.
        let sessions = result["sessions"]
            .as_array()
            .ok_or("WORK_CATALOG_SNAPSHOT_INVALID")?;
        let ids: Vec<_> = sessions
            .iter()
            .filter_map(|session| session["session_id"].as_str())
            .collect();
        let connection = self.connection()?;
        let mut statement = connection.prepare("SELECT session_id FROM managed_sessions s WHERE session_id IN (SELECT value FROM json_each(?1)) AND NOT EXISTS(SELECT 1 FROM managed_session_deletions d WHERE d.session_id=s.session_id) AND NOT EXISTS(SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)")?;
        let allowed: HashSet<String> = statement
            .query_map(params![serde_json::to_string(&ids)?], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let before = sessions.len();
        result["sessions"]
            .as_array_mut()
            .unwrap()
            .retain(|session| {
                session["session_id"]
                    .as_str()
                    .is_some_and(|id| allowed.contains(id))
            });
        result["summaries"]
            .as_object_mut()
            .unwrap()
            .retain(|id, _| allowed.contains(id));
        result["omitted"] = json!(before - result["sessions"].as_array().unwrap().len());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::session_catalog::CatalogSummary;
    use super::*;
    use crate::session_service::runtime::control::SessionRuntimeReference;
    fn fixture() -> (PathBuf, LocalRunLedger) {
        let root = std::env::temp_dir().join(format!(
            "himind-work-snapshot-{:032x}",
            rand::random::<u128>()
        ));
        let ledger = LocalRunLedger::new(root.join(LOCAL_RUN_DB_FILE));
        (root, ledger)
    }
    fn add(ledger: &LocalRunLedger, name: &str, project: &str) -> String {
        let reference = SessionRuntimeReference::new_managed(
            "personal.codex",
            name,
            Some("C:/fixture".into()),
            Some(project.into()),
        )
        .unwrap();
        ledger.register_session_binding(&reference).unwrap();
        ledger
            .update_session_organization(&reference.session_id, Some(name), None, None, None)
            .unwrap();
        reference.session_id
    }

    #[test]
    fn encoded_snapshot_matches_typed_rows_for_titles_and_flags() {
        let (root, ledger) = fixture();
        let pinned = add(&ledger, r#"测试 "引用" \ ÉTÉ"#, "project-a");
        let unpinned = add(&ledger, "未置顶", "project-a");
        ledger
            .update_session_organization(&pinned, None, Some(true), None, None)
            .unwrap();
        ledger.mark_session_complete(&pinned, true).unwrap();
        ledger
            .update_session_organization(&unpinned, Some(""), None, None, None)
            .unwrap();
        let scope = vec!["project-a".to_owned()];
        let typed = ledger
            .session_catalog(20, 0, Some(&scope), None, None, Some(false), false)
            .unwrap();
        let encoded = ledger.session_catalog_page(20, None, Some(&scope)).unwrap();
        for key in ["sessions", "summaries", "total"] {
            assert_eq!(encoded[key], typed[key], "{key}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metadata_search_is_unicode_tokenized_frozen_and_query_bound_without_changing_legacy() {
        let (root, ledger) = fixture();
        for index in 0..7 {
            add(&ledger, &format!("交付报告-{index}"), "project-a");
        }
        let unrelated = add(&ledger, "不相关记录", "project-b");
        let first = ledger
            .session_catalog_search_page(2, None, None, Some("交付报告 PERSONAL.CODEX"))
            .unwrap();
        assert_eq!(first["total"], 7);
        assert!(!first.to_string().contains(&unrelated));
        let next = first["next_cursor"].as_str().unwrap();
        add(&ledger, "交付报告-new", "project-a");
        let second = ledger
            .session_catalog_search_page(2, Some(next), None, Some("交付报告   personal.codex"))
            .unwrap();
        assert_eq!(second["total"], 7);
        assert!(ledger
            .session_catalog_search_page(2, Some(next), None, Some("交付报告"))
            .unwrap_err()
            .to_string()
            .contains("SCOPE_MISMATCH"));
        assert_eq!(
            ledger
                .session_catalog_search_page(20, None, None, Some("C:/fixture"))
                .unwrap()["total"],
            9
        );
        assert_eq!(
            ledger
                .session_catalog(20, 0, None, None, Some("C:/fixture"), None, false)
                .unwrap()["total"],
            0
        );
        assert!(ledger
            .session_catalog_search_page(20, None, None, Some("bad\nquery"))
            .is_err());
        assert!(ledger
            .session_catalog_search_page(20, None, None, Some(&"字".repeat(201)))
            .is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn pages_freeze_membership_titles_and_order_across_new_and_reordered_records() {
        let (root, ledger) = fixture();
        let scope = vec!["project-a".to_owned()];
        let ids: Vec<_> = (0..41)
            .map(|index| add(&ledger, &format!("row-{index:03}"), "project-a"))
            .collect();
        add(&ledger, "other-project", "project-b");
        let first = ledger.session_catalog_page(17, None, Some(&scope)).unwrap();
        let snapshot = first["snapshot_id"].clone();
        let new_id = add(&ledger, "new-after-first-page", "project-a");
        let changed = ids
            .iter()
            .find(|id| {
                !first["summaries"]
                    .as_object()
                    .unwrap()
                    .contains_key(id.as_str())
            })
            .unwrap();
        ledger
            .update_session_organization(
                changed,
                Some("changed-after-first-page"),
                Some(true),
                None,
                None,
            )
            .unwrap();
        let mut all = first["sessions"].as_array().unwrap().clone();
        let mut continuation = first["next_cursor"].as_str().map(str::to_owned);
        while let Some(next) = continuation {
            let next = ledger
                .session_catalog_page(17, Some(&next), Some(&scope))
                .unwrap();
            assert_eq!(next["snapshot_id"], snapshot);
            assert_eq!(next["total"], 41);
            if let Some(title) = next["summaries"][changed]["title"].as_str() {
                assert_ne!(title, "changed-after-first-page");
            }
            all.extend(next["sessions"].as_array().unwrap().clone());
            continuation = next["next_cursor"].as_str().map(str::to_owned);
        }
        let actual: HashSet<_> = all
            .iter()
            .map(|session| session["session_id"].as_str().unwrap())
            .collect();
        assert_eq!(all.len(), 41);
        assert_eq!(actual.len(), 41);
        assert!(!actual.contains(new_id.as_str()));
        assert!(ids.iter().all(|id| actual.contains(id.as_str())));
        assert_eq!(
            ledger.session_catalog_page(17, None, Some(&scope)).unwrap()["total"],
            42
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cursors_bind_to_scope_and_ledger_and_expiry_is_explicit() {
        let (root, ledger) = fixture();
        let (other_root, other) = fixture();
        for index in 0..3 {
            add(&ledger, &format!("row-{index}"), "project-a");
        }
        let scope = vec!["project-a".to_owned()];
        let first = ledger.session_catalog_page(1, None, Some(&scope)).unwrap();
        let next = first["next_cursor"].as_str().unwrap();
        assert!(ledger
            .session_catalog_page(1, Some(next), Some(&["project-b".into()]))
            .unwrap_err()
            .to_string()
            .contains("SCOPE_MISMATCH"));
        assert!(other
            .session_catalog_page(1, Some(next), Some(&scope))
            .unwrap_err()
            .to_string()
            .contains("SCOPE_MISMATCH"));
        for invalid in [
            "1",
            "work:v1:bad:1",
            "work:v1:00000000000000000000000000000000:-1",
        ] {
            assert!(ledger.session_catalog_page(1, Some(invalid), None).is_err());
        }
        assert!(ledger.session_catalog_page(0, None, None).is_err());
        assert!(ledger.session_catalog_page(201, None, None).is_err());
        SNAPSHOTS
            .lock()
            .unwrap()
            .iter_mut()
            .find(|entry| entry.id == first["snapshot_id"].as_str().unwrap())
            .unwrap()
            .created = Instant::now() - TTL - Duration::from_secs(1);
        assert!(ledger
            .session_catalog_page(1, Some(next), Some(&scope))
            .unwrap_err()
            .to_string()
            .contains("SNAPSHOT_EXPIRED"));
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(other_root).ok();
    }
    #[test]
    fn deletion_after_snapshot_is_omitted_without_shifting_the_next_page_boundary() {
        let (root, ledger) = fixture();
        for index in 0..5 {
            add(&ledger, &format!("row-{index}"), "project-a");
        }
        let first = ledger.session_catalog_page(2, None, None).unwrap();
        let next = first["next_cursor"].as_str().unwrap();
        let second = ledger.session_catalog_page(2, Some(next), None).unwrap();
        let deleted = second["sessions"][0]["session_id"].as_str().unwrap();
        ledger
            .update_session_organization(deleted, None, None, None, Some(true))
            .unwrap();
        let masked = ledger.session_catalog_page(2, Some(next), None).unwrap();
        assert_eq!(masked["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(masked["omitted"], 1);
        assert_eq!(masked["next_cursor"], second["next_cursor"]);
        assert!(masked["summaries"][deleted].is_null());
        let last = ledger
            .session_catalog_page(2, masked["next_cursor"].as_str(), None)
            .unwrap();
        assert_eq!(last["sessions"].as_array().unwrap().len(), 1);
        assert!(last["next_cursor"].is_null());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disk_snapshot_failure_has_a_refresh_path_and_eviction_releases_its_file() {
        let (root, ledger) = fixture();
        for index in 0..3 {
            add(&ledger, &format!("row-{index}"), "project-a");
        }
        let first = ledger.session_catalog_page(1, None, None).unwrap();
        let next = first["next_cursor"].as_str().unwrap();
        let path = root.join("cache").join("work-catalog").join(format!(
            "{}.snapshot",
            first["snapshot_id"].as_str().unwrap()
        ));
        assert!(path.is_file());
        fs::write(&path, b"incomplete").unwrap();
        assert!(ledger
            .session_catalog_page(1, Some(next), None)
            .unwrap_err()
            .to_string()
            .contains("SNAPSHOT_INVALID"));
        for _ in 0..MAX_SNAPSHOTS {
            assert_eq!(
                ledger.session_catalog_page(1, None, None).unwrap()["total"],
                3
            );
        }
        assert!(!path.exists());
        assert!(ledger
            .session_catalog_page(1, Some(next), None)
            .unwrap_err()
            .to_string()
            .contains("SNAPSHOT_EXPIRED"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
