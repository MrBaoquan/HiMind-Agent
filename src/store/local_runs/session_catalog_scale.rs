use super::*;
use std::time::Instant;

const BASELINE: &str = "SELECT s.session_id,COALESCE(o.title,(SELECT
    substr(json_extract(e.payload_json,'$.payload.content'),1,80) FROM managed_session_events e
    WHERE e.session_id=s.session_id AND json_extract(e.payload_json,'$.event_type')='message.user'
    ORDER BY e.sequence LIMIT 1))
    FROM managed_sessions s LEFT JOIN managed_session_organization o ON o.session_id=s.session_id
    LEFT JOIN managed_session_deletions d ON d.session_id=s.session_id
    WHERE d.session_id IS NULL AND COALESCE(o.archived,0)=0
    AND NOT EXISTS (SELECT 1 FROM managed_personal_chat_profiles p WHERE p.session_id=s.session_id)
    ORDER BY COALESCE(o.pinned,0) DESC,CAST(s.updated_at AS INTEGER) DESC,s.session_id ASC";

#[test]
#[ignore = "explicit isolated 1k/10k/100k performance measurement"]
fn native_catalog_scale() {
    let root = std::env::temp_dir().join(format!("himind-scale-{:016x}", rand::random::<u64>()));
    let snapshots_only = std::env::var_os("HIMIND_CATALOG_SNAPSHOTS_ONLY").is_some();
    let snapshot_samples = if std::env::var_os("HIMIND_CATALOG_SNAPSHOT_BREAKDOWN").is_some() {
        30
    } else {
        0
    };
    let status_only = std::env::var_os("HIMIND_CATALOG_STATUS_ONLY").is_some();
    let status_history = status_only && std::env::var_os("HIMIND_CATALOG_STATUS_HISTORY").is_some();
    for (size, projects) in [(1_000, 50), (10_000, 200), (100_000, 200)] {
        let ledger = LocalRunLedger::new(root.join(size.to_string()).join(LOCAL_RUN_DB_FILE));
        let mut connection = ledger.connection().unwrap();
        let seed = connection.transaction().unwrap();
        {
            let mut session = seed
                .prepare(
                    "INSERT INTO managed_sessions VALUES(?1,'personal.codex',?2,NULL,?3,?4,?5,?5)",
                )
                .unwrap();
            let mut title = seed
                .prepare("INSERT INTO managed_session_organization VALUES(?1,?2,?3,?4,?5)")
                .unwrap();
            let mut event = seed
                .prepare("INSERT INTO managed_session_events VALUES(?1,?2,?3,?4,?5)")
                .unwrap();
            let mut deleted = seed
                .prepare("INSERT INTO managed_session_deletions(session_id) VALUES(?1)")
                .unwrap();
            for i in 0..size {
                let id = format!("managed:00000000-0000-4000-8000-{i:012x}");
                let native = format!("scale-{i:06}");
                let project = format!("project-{}", i % projects);
                let path = format!("C:/工作区/Été/{project}");
                let stamp = (1796000000 + i % 731).to_string();
                session
                    .execute(params![id, native, path, project, stamp])
                    .unwrap();
                title
                    .execute(params![
                        id,
                        (i % 5 < 2).then(|| format!("交付报告 ÉTÉ {i:06}")),
                        i % 101 == 0,
                        i % 31 == 0,
                        stamp
                    ])
                    .unwrap();
                if i % 97 == 0 {
                    deleted.execute(params![id]).unwrap();
                }
                for seq in 0..if i % 100 == 0 { 36 } else { 4 } {
                    let payload = if seq == 2 {
                        json!({"event_type":"message.user","payload":{"content":format!("首条用户消息 ÉTÉ {i:06}")}})
                    } else if status_history && seq == 0 {
                        json!({"event_type":"turn.started","turn_id":"historical-turn"})
                    } else if status_history && seq == 3 {
                        json!({"event_type":"turn.completed","turn_id":"historical-turn"})
                    } else {
                        json!({"event_type":"trace.observed","payload":{}})
                    };
                    event
                        .execute(params![
                            id,
                            seq,
                            format!("event-{seq}"),
                            stamp,
                            payload.to_string()
                        ])
                        .unwrap();
                }
            }
        }
        seed.commit().unwrap();
        if status_only {
            let requested: Vec<_> = (1..25)
                .map(|i| format!("managed:00000000-0000-4000-8000-{i:012x}"))
                .collect();
            let active_id = format!("managed:00000000-0000-4000-8000-{:012x}", size - 2);
            connection.execute(
                "INSERT INTO managed_session_events VALUES(?1, 100, 'status-active', '1796002000', ?2)",
                params![active_id, json!({"event_type":"turn.started","turn_id":"status-turn"}).to_string()],
            ).unwrap();
            let mut samples = Vec::new();
            for sample in 0..=30 {
                let start = Instant::now();
                let result = ledger.session_work_catalog(&requested, 256).unwrap();
                let elapsed = start.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(result["total"], 25);
                assert_eq!(result["states"][0]["session"]["session_id"], active_id);
                assert_eq!(
                    result["states"][0]["turn_state"]["active_turn"],
                    "status-turn"
                );
                if sample > 0 {
                    samples.push(elapsed);
                }
            }
            println!(
                "{}",
                json!({"sessions":size,"case":"work_status","historical_turns":status_history,"ms":samples})
            );
            continue;
        }
        for (name, offset, query) in [
            ("first", 0, None),
            ("deep", size * 4 / 5, None),
            ("search", 0, Some("été")),
        ] {
            if snapshots_only {
                break;
            }
            let mut samples = Vec::new();
            let mut previous_samples = Vec::new();
            for sample in 0..=30 {
                let before = Instant::now();
                let current = ledger
                    .session_catalog(24, offset, None, None, query, Some(false), false)
                    .unwrap();
                let elapsed = before.elapsed().as_secs_f64() * 1000.0;
                let before = Instant::now();
                let old = connection
                    .prepare_cached(BASELINE)
                    .unwrap()
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                    })
                    .unwrap()
                    .filter_map(|row| {
                        let (id, title) = row.unwrap();
                        query
                            .is_none_or(|needle| {
                                title
                                    .as_deref()
                                    .unwrap_or("新对话")
                                    .to_lowercase()
                                    .contains(needle)
                            })
                            .then_some(id)
                    })
                    .collect::<Vec<_>>();
                let prev_elapsed = before.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(current["total"], old.len());
                assert_eq!(
                    current["sessions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|row| row["session_id"].as_str().unwrap())
                        .collect::<Vec<_>>(),
                    old.iter()
                        .skip(offset)
                        .take(24)
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                );
                if sample > 0 {
                    samples.push(elapsed);
                    previous_samples.push(prev_elapsed);
                }
            }
            println!(
                "{}",
                json!({"sessions":size,"projects":projects,"case":name,"ms":samples,"legacy_scan_ms":previous_samples})
            );
        }
        let start = Instant::now();
        let first = ledger.session_catalog_page(100, None, None).unwrap();
        let initial = start.elapsed().as_secs_f64() * 1000.0;
        let cursor = first["next_cursor"].as_str().unwrap();
        let mut samples = Vec::new();
        for _ in 0..30 {
            let start = Instant::now();
            let next = ledger
                .session_catalog_page(100, Some(cursor), None)
                .unwrap();
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(next["total"], first["total"]);
        }
        println!(
            "{}",
            json!({"sessions":size,"projects":projects,"case":"snapshot","initial_ms":initial,"ms":samples})
        );
        if snapshot_samples > 0 {
            let mut snapshot_build_ms = Vec::with_capacity(snapshot_samples);
            let mut row_visit_ms = Vec::with_capacity(snapshot_samples);
            let expected_count = first["total"].as_u64().unwrap() as usize;
            for _ in 0..snapshot_samples {
                let start = Instant::now();
                let rows = ledger
                    .visit_session_catalog(
                        usize::MAX,
                        0,
                        None,
                        None,
                        None,
                        Some(false),
                        false,
                        None,
                        |_, _| Ok(()),
                    )
                    .unwrap();
                row_visit_ms.push(start.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(rows, expected_count);
                let start = Instant::now();
                let built = ledger.session_catalog_page(100, None, None).unwrap();
                snapshot_build_ms.push(start.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(built["sessions"], first["sessions"]);
                assert_eq!(built["summaries"], first["summaries"]);
                assert_eq!(built["total"], first["total"]);
            }
            println!(
                "{}",
                json!({"sessions":size,"case":"snapshot_breakdown","sqlite":rusqlite::version(),
                    "rows":expected_count,"row_visit_ms":row_visit_ms,"snapshot_build_ms":snapshot_build_ms})
            );
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}
