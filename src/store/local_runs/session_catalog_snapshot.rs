//! Short-lived, bounded metadata snapshots for stable desktop work pagination.
//! These are read projections; native sessions and their permissions stay owned
//! by the existing session service. No snapshot is an execution authorization.
use super::*;
use serde_json::json;
use std::collections::VecDeque;
use std::time::Instant;

const TTL: Duration = Duration::from_secs(15 * 60);
const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_SNAPSHOTS: usize = 8;

struct Snapshot {
    id: String,
    ledger: PathBuf,
    scope: String,
    data: Value,
    created: Instant,
    observed_at: String,
    bytes: usize,
}
static SNAPSHOTS: LazyLock<Mutex<VecDeque<Snapshot>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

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
    let sessions = snapshot.data["sessions"]
        .as_array()
        .ok_or("WORK_CATALOG_SNAPSHOT_INVALID")?;
    if offset > sessions.len() {
        return Err("WORK_CATALOG_CURSOR_INVALID".into());
    }
    let end = offset.saturating_add(limit).min(sessions.len());
    let sessions = &sessions[offset..end];
    let summaries: serde_json::Map<String, Value> = sessions
        .iter()
        .filter_map(|session| {
            let id = session["session_id"].as_str()?;
            Some((id.to_owned(), snapshot.data["summaries"][id].clone()))
        })
        .collect();
    Ok(json!({
        "sessions":sessions,"summaries":summaries,"total":snapshot.data["total"],
        "next_cursor":(end < snapshot.data["sessions"].as_array().unwrap().len()).then(||format!("work:v1:{}:{end}",snapshot.id)),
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
            let mut cache = SNAPSHOTS
                .lock()
                .map_err(|_| "WORK_CATALOG_SNAPSHOT_UNAVAILABLE")?;
            cache.retain(|snapshot| snapshot.created.elapsed() < TTL);
            let snapshot = cache
                .iter()
                .find(|snapshot| snapshot.id == id)
                .ok_or("WORK_CATALOG_SNAPSHOT_EXPIRED")?;
            if snapshot.ledger != self.path() || snapshot.scope != scope {
                return Err("WORK_CATALOG_CURSOR_SCOPE_MISMATCH".into());
            }
            page(snapshot, offset, limit)?
        } else {
            let mut data = self.session_catalog_read(
                usize::MAX,
                0,
                projects.as_deref(),
                None,
                None,
                Some(false),
                false,
            )?;
            if !query.is_empty() {
                // Search only the existing safe metadata projection. The legacy
                // title-only offset API remains unchanged; bodies are not read.
                let allowed: HashSet<String> = data["sessions"]
                    .as_array()
                    .ok_or("WORK_CATALOG_SNAPSHOT_INVALID")?
                    .iter()
                    .filter_map(|session| {
                        let id = session["session_id"].as_str()?;
                        let summary = &data["summaries"][id];
                        let text = [
                            summary["custom_title"].as_str(),
                            summary["title"].as_str(),
                            Some(id),
                            session["project_id"].as_str(),
                            session["workspace_ref"].as_str(),
                            session["runtime_provider"].as_str(),
                            session["provider_session_id"].as_str(),
                        ]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase();
                        query
                            .split_whitespace()
                            .all(|token| text.contains(token))
                            .then(|| id.to_owned())
                    })
                    .collect();
                data["sessions"].as_array_mut().unwrap().retain(|session| {
                    session["session_id"]
                        .as_str()
                        .is_some_and(|id| allowed.contains(id))
                });
                data["summaries"]
                    .as_object_mut()
                    .unwrap()
                    .retain(|id, _| allowed.contains(id));
                data["total"] = json!(allowed.len());
            }
            let bytes = serde_json::to_vec(&data)?.len();
            if bytes > MAX_SNAPSHOT_BYTES {
                return Err("WORK_CATALOG_SNAPSHOT_TOO_LARGE".into());
            }
            let snapshot = Snapshot {
                id: format!("{:032x}", rand::random::<u128>()),
                ledger: self.path().to_owned(),
                scope,
                data,
                created: Instant::now(),
                observed_at: unix_now_string(),
                bytes,
            };
            let result = page(&snapshot, 0, limit)?;
            let mut cache = SNAPSHOTS
                .lock()
                .map_err(|_| "WORK_CATALOG_SNAPSHOT_UNAVAILABLE")?;
            cache.retain(|snapshot| snapshot.created.elapsed() < TTL);
            while cache.len() >= MAX_SNAPSHOTS
                || cache.iter().map(|snapshot| snapshot.bytes).sum::<usize>() + bytes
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
}
