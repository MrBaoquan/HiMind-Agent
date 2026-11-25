//! 本机推理网关的用量台账（ADR 0113 第 5 节）。
//!
//! append-only JSONL，位于 Agent 数据目录。字段与平台口径对齐但**独立存储、
//! 独立展示**：平台口径有定价与结算，本机口径只给 Token 与调用次数。
//!
//! 台账是可重建的派生数据：解析失败的行跳过并计数，不让一行坏数据毁掉整屏。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use super::atomic_file;
use super::paths;

const LEDGER_FILE: &str = "ai-usage-local.jsonl";
/// 台账只保留有界历史：超限时最旧的行在写入时被丢弃，避免无限增长。
const MAX_LEDGER_BYTES: u64 = 32 * 1024 * 1024;
const RETAINED_LEDGER_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct LocalUsageRecord {
    /// RFC 3339，UTC。
    pub occurred_at: String,
    /// 本机请求 ID；旧台账没有这个字段时为空。
    #[serde(default)]
    pub request_id: String,
    /// 绑定标识：`<client>:<service>`。
    pub binding_id: String,
    pub client: String,
    pub service: String,
    /// 网关聚合入口 ID；旧单服务绑定为空。
    #[serde(default)]
    pub profile_id: String,
    pub model: String,
    /// 转发给上游服务的真实模型 ID；旧台账为空时按 `model` 理解。
    #[serde(default)]
    pub upstream_model: String,
    pub protocol: String,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub status: String,
    /// 上游没返回用量：只累加调用次数，不估算 Token。
    #[serde(default)]
    pub usage_unreported: bool,
    /// 从接收请求到响应结束的本机网关耗时。
    #[serde(default)]
    pub latency_ms: u64,
    /// 上游是平台托管服务：以平台口径为准，本机合计排除。
    #[serde(default)]
    pub platform_metered: bool,
}

impl LocalUsageRecord {
    pub(crate) fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

pub(crate) fn ledger_path() -> PathBuf {
    paths::agent_home().join("data").join(LEDGER_FILE)
}

/// 追加一条记录。台账只增不改，因此用文件锁串行化后直接 append。
pub(crate) fn append(record: &LocalUsageRecord) -> Result<(), Box<dyn Error>> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    append_serialized_at(&ledger_path(), &line)
}

/// Captured-path append for the bounded gateway persistence worker. The caller
/// owns serialization/size limits and an independent bounded lock-wait scope.
pub(crate) fn append_serialized_at(
    path: &std::path::Path,
    line: &[u8],
) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _guard = atomic_file::lock(&path)?;
    trim_if_oversized(&path)?;
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(line)?;
    file.flush()?;
    Ok(())
}

/// Derived history retains complete recent JSONL rows from a bounded byte tail.
/// Never read/copy an externally oversized old ledger just to rotate it.
fn trim_if_oversized(path: &std::path::Path) -> Result<(), Box<dyn Error>> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.len() <= MAX_LEDGER_BYTES {
        return Ok(());
    }
    let mut file = File::open(path)?;
    let content = complete_tail(&mut file, metadata.len(), RETAINED_LEDGER_BYTES)?;
    drop(file); // Windows replacement must not retain our old file handle.
                // This is rebuildable derived telemetry, not authoritative configuration.
                // atomic_write would read the entire old ledger again to make its backup.
    atomic_file::write_without_backup(path, &content)?;
    Ok(())
}

fn complete_tail(
    file: &mut (impl Read + Seek),
    length: u64,
    keep: usize,
) -> std::io::Result<Vec<u8>> {
    let start = length.saturating_sub(keep as u64);
    let at_boundary = if start == 0 {
        true
    } else {
        file.seek(SeekFrom::Start(start - 1))?;
        let mut previous = [0];
        file.read_exact(&mut previous)?;
        previous[0] == b'\n'
    };
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::with_capacity(keep);
    file.take(keep as u64).read_to_end(&mut tail)?;
    if !at_boundary {
        match tail.iter().position(|byte| *byte == b'\n') {
            Some(offset) => {
                tail.drain(..=offset);
            }
            None => tail.clear(),
        }
    }
    match tail.iter().rposition(|byte| *byte == b'\n') {
        Some(offset) => tail.truncate(offset + 1),
        None => tail.clear(),
    }
    Ok(tail)
}

fn read_lines(path: &std::path::Path) -> Result<Vec<String>, Box<dyn Error>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return Ok(Vec::new()),
    };
    Ok(BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|line| !line.trim().is_empty())
        .collect())
}

/// 读取全部记录；无法解析的行跳过。返回值带 `skipped` 计数，界面可如实声明。
pub(crate) fn read_all() -> Result<(Vec<LocalUsageRecord>, u64), Box<dyn Error>> {
    let path = ledger_path();
    let mut records = Vec::new();
    let mut skipped = 0_u64;
    for line in read_lines(&path)? {
        match serde_json::from_str::<LocalUsageRecord>(&line) {
            Ok(record) => records.push(record),
            Err(_) => skipped += 1,
        }
    }
    Ok((records, skipped))
}

/// 按天的窗口聚合。`days` 为 1（当天）时不出趋势，与平台面板的今日档一致。
pub(crate) fn overview(days: i64) -> Value {
    let days = days.clamp(1, 90);
    let today = chrono::Utc::now().date_naive();
    let from = today - chrono::Duration::days(days - 1);
    let (records, skipped) = read_all().unwrap_or_else(|_| (Vec::new(), 0));

    let mut labels = Vec::new();
    let mut cursor = from;
    while cursor <= today {
        labels.push(cursor.to_string());
        cursor += chrono::Duration::days(1);
    }

    let mut totals = Totals::default();
    let mut latencies = Vec::<u64>::new();
    let mut recent_failures = Vec::<Value>::new();
    let mut unreported = 0_u64;
    let mut platform_metered = 0_u64;
    let mut daily: BTreeMap<String, Totals> = BTreeMap::new();
    let mut by_client: BTreeMap<String, Totals> = BTreeMap::new();
    let mut by_model: BTreeMap<String, Totals> = BTreeMap::new();
    let mut by_service: BTreeMap<String, Totals> = BTreeMap::new();

    for record in &records {
        let day = record
            .occurred_at
            .get(0..10)
            .unwrap_or_default()
            .to_string();
        if day.is_empty() || day < from.to_string() || day > today.to_string() {
            continue;
        }
        totals.add(record);
        latencies.push(record.latency_ms);
        if record.status.eq_ignore_ascii_case("failure") {
            recent_failures.push(json!({
                "occurred_at": record.occurred_at,
                "request_id": record.request_id,
                "client": if record.client.trim().is_empty() { "未标注" } else { record.client.as_str() },
                "service": if record.service.trim().is_empty() { "未标注" } else { record.service.as_str() },
                "model": if record.model.trim().is_empty() { "未标注" } else { record.model.as_str() },
                "protocol": record.protocol,
                "status": record.status,
                "latency_ms": record.latency_ms,
                "usage_unreported": record.usage_unreported,
            }));
        }
        if record.usage_unreported {
            unreported = unreported.saturating_add(1);
        }
        if record.platform_metered {
            platform_metered = platform_metered.saturating_add(1);
        }
        daily.entry(day).or_default().add(record);
        by_client
            .entry(if record.client.trim().is_empty() {
                "未标注".to_string()
            } else {
                record.client.clone()
            })
            .or_default()
            .add(record);
        by_model
            .entry(if record.model.trim().is_empty() {
                "未标注".to_string()
            } else {
                record.model.clone()
            })
            .or_default()
            .add(record);
        by_service
            .entry(if record.service.trim().is_empty() {
                "未标注".to_string()
            } else {
                record.service.clone()
            })
            .or_default()
            .add(record);
    }

    let daily_requests = labels
        .iter()
        .map(|label| daily.get(label).map(|item| item.requests).unwrap_or(0))
        .collect::<Vec<u64>>();
    let daily_tokens = labels
        .iter()
        .map(|label| daily.get(label).map(Totals::tokens).unwrap_or(0))
        .collect::<Vec<u64>>();
    let p95_latency_ms = percentile(&mut latencies, 0.95);
    recent_failures.sort_by(|left, right| {
        let left = left
            .get("occurred_at")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let right = right
            .get("occurred_at")
            .and_then(Value::as_str)
            .unwrap_or_default();
        right.cmp(left)
    });
    recent_failures.truncate(20);

    json!({
        "available": true,
        "range": match days {
            1 => "today",
            7 => "7d",
            _ => "30d",
        },
        "date_from": from.to_string(),
        "date_to": today.to_string(),
        "has_trend": days > 1,
        "requests": totals.requests,
        "failures": totals.failures,
        "failure_rate": failure_rate(totals.failures, totals.requests),
        "avg_latency_ms": totals.avg_latency_ms(),
        "p95_latency_ms": p95_latency_ms,
        "input_tokens": totals.input,
        "output_tokens": totals.output,
        "cached_tokens": totals.cached,
        "reasoning_tokens": totals.reasoning,
        "usage_unreported": unreported,
        "platform_metered": platform_metered,
        "skipped_records": skipped,
        "labels": labels,
        "daily_requests": daily_requests,
        "daily_tokens": daily_tokens,
        "recent_failures": recent_failures,
        "breakdowns": {
            "client": groups(by_client),
            "model": groups(by_model),
            "service": groups(by_service),
        },
    })
}

#[derive(Default, Clone, Copy)]
struct Totals {
    requests: u64,
    failures: u64,
    latency_total_ms: u64,
    input: u64,
    output: u64,
    cached: u64,
    reasoning: u64,
}

impl Totals {
    fn add(&mut self, record: &LocalUsageRecord) {
        self.requests = self.requests.saturating_add(1);
        if record.status.eq_ignore_ascii_case("failure") {
            self.failures = self.failures.saturating_add(1);
        }
        self.latency_total_ms = self.latency_total_ms.saturating_add(record.latency_ms);
        self.input = self.input.saturating_add(record.input_tokens);
        self.output = self.output.saturating_add(record.output_tokens);
        self.cached = self.cached.saturating_add(record.cached_tokens);
        self.reasoning = self.reasoning.saturating_add(record.reasoning_tokens);
    }

    fn tokens(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    fn avg_latency_ms(&self) -> u64 {
        if self.requests == 0 {
            0
        } else {
            self.latency_total_ms / self.requests
        }
    }
}

fn failure_rate(failures: u64, requests: u64) -> f64 {
    if requests == 0 {
        0.0
    } else {
        failures as f64 / requests as f64
    }
}

/// 最近秩百分位；空样本返回 0。延迟样本不需要插值。
fn percentile(values: &mut [u64], quantile: f64) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let index = ((values.len() - 1) as f64 * quantile).round() as usize;
    values[index.min(values.len() - 1)]
}

/// 构成表按 Token 倒序，与服务端的 Top-N 语义一致。
fn groups(items: BTreeMap<String, Totals>) -> Vec<Value> {
    let mut rows = items
        .into_iter()
        .map(|(label, totals)| {
            json!({
                "key": label,
                "label": label,
                "requests": totals.requests,
                "failures": totals.failures,
                "failure_rate": failure_rate(totals.failures, totals.requests),
                "avg_latency_ms": totals.avg_latency_ms(),
                "input_tokens": totals.input,
                "output_tokens": totals.output,
                "tokens": totals.tokens(),
            })
        })
        .collect::<Vec<Value>>();
    rows.sort_by(|left, right| {
        let left = left.get("tokens").and_then(Value::as_u64).unwrap_or(0);
        let right = right.get("tokens").and_then(Value::as_u64).unwrap_or(0);
        right.cmp(&left)
    });
    rows.truncate(20);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(day: &str, client: &str, input: u64, output: u64) -> LocalUsageRecord {
        LocalUsageRecord {
            occurred_at: format!("{day}T08:00:00Z"),
            request_id: String::new(),
            binding_id: format!("{client}:svc"),
            client: client.to_string(),
            service: "svc".to_string(),
            profile_id: String::new(),
            model: "m".to_string(),
            upstream_model: "m".to_string(),
            protocol: "openai-chat".to_string(),
            stream: false,
            input_tokens: input,
            output_tokens: output,
            cached_tokens: 0,
            reasoning_tokens: 0,
            status: "success".to_string(),
            usage_unreported: false,
            latency_ms: 12,
            platform_metered: false,
        }
    }

    #[test]
    fn totals_add_up_per_record() {
        let mut totals = Totals::default();
        totals.add(&record("2026-10-05", "codex", 10, 5));
        totals.add(&record("2026-10-05", "codex", 7, 3));
        assert_eq!(totals.requests, 2);
        assert_eq!(totals.tokens(), 25);
    }

    #[test]
    fn failure_rate_and_percentile_are_reported() {
        let mut failed = record("2026-10-05", "codex", 1, 0);
        failed.status = "failure".to_string();
        failed.latency_ms = 100;
        let mut fast = record("2026-10-05", "codex", 1, 1);
        fast.latency_ms = 10;
        let mut totals = Totals::default();
        totals.add(&failed);
        totals.add(&fast);
        assert_eq!(totals.failures, 1);
        assert_eq!(failure_rate(totals.failures, totals.requests), 0.5);
        let mut samples = vec![100, 10, 30];
        assert_eq!(percentile(&mut samples, 0.95), 100);
        let mut empty: Vec<u64> = Vec::new();
        assert_eq!(percentile(&mut empty, 0.95), 0);
    }

    #[test]
    fn groups_sort_by_tokens_descending() {
        let mut items = BTreeMap::new();
        let mut small = Totals::default();
        small.add(&record("2026-10-05", "a", 1, 1));
        let mut large = Totals::default();
        large.add(&record("2026-10-05", "b", 100, 100));
        items.insert("a".to_string(), small);
        items.insert("b".to_string(), large);
        let rows = groups(items);
        assert_eq!(rows[0]["label"], "b");
        assert_eq!(rows[0]["tokens"], 200);
    }

    #[test]
    fn record_tolerates_missing_optional_fields() {
        let minimal = r#"{"occurred_at":"2026-10-05T08:00:00Z","binding_id":"codex:svc","client":"codex","service":"svc","model":"m","protocol":"openai-chat","input_tokens":3}"#;
        let parsed = serde_json::from_str::<LocalUsageRecord>(minimal).unwrap();
        assert_eq!(parsed.input_tokens, 3);
        assert!(!parsed.usage_unreported);
        assert!(parsed.profile_id.is_empty());
        assert!(parsed.upstream_model.is_empty());
        assert_eq!(parsed.latency_ms, 0);
        assert_eq!(parsed.total_tokens(), 3);
    }

    /// `HIMIND_AGENT_HOME` 是进程级变量，切换它要和其它用例共用同一把全局锁。
    fn with_isolated_home(run: impl FnOnce()) {
        let _guard = crate::store::paths::test_env_lock();
        let previous = std::env::var("HIMIND_AGENT_HOME").ok();
        let root = std::env::temp_dir().join(format!(
            "himind-local-usage-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        run();
        let _ = std::fs::remove_dir_all(&root);
        match previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
    }

    #[test]
    fn overview_reports_recent_failures_and_latency() {
        with_isolated_home(|| {
            let day = chrono::Utc::now().date_naive().to_string();
            let mut failed = record(&day, "codex", 1, 0);
            failed.status = "failure".to_string();
            failed.request_id = "req_failure_test".to_string();
            failed.latency_ms = 100;
            append(&failed).unwrap();
            append(&record(&day, "codex", 1, 1)).unwrap();
            let value = overview(1);
            assert_eq!(value["failures"], 1);
            assert_eq!(value["failure_rate"], 0.5);
            assert_eq!(
                value["recent_failures"][0]["request_id"],
                "req_failure_test"
            );
            assert_eq!(value["recent_failures"][0]["latency_ms"], 100);
        });
    }

    #[test]
    fn append_and_read_round_trip_skips_broken_lines() {
        with_isolated_home(|| {
            append(&record("2026-10-05", "codex", 5, 6)).unwrap();
            let (records, skipped) = read_all().unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(skipped, 0);
            assert_eq!(records[0].total_tokens(), 11);

            let mut file = OpenOptions::new().append(true).open(ledger_path()).unwrap();
            file.write_all(b"{not json}\n").unwrap();
            let (records, skipped) = read_all().unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(skipped, 1);
        });
    }

    #[test]
    fn bounded_tail_keeps_only_complete_utf8_rows_and_never_reads_the_whole_source() {
        struct Counted {
            file: std::io::Cursor<Vec<u8>>,
            read: usize,
        }
        impl Read for Counted {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                let count = self.file.read(buffer)?;
                self.read += count;
                Ok(count)
            }
        }
        impl Seek for Counted {
            fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
                self.file.seek(position)
            }
        }
        let original =
            "old\n中中中\n{\"input_tokens\":13}\n{\"output_tokens\":7}\npartial".as_bytes();
        for keep in 1..=original.len() + 10 {
            let mut file = Counted {
                file: std::io::Cursor::new(original.to_vec()),
                read: 0,
            };
            let result = complete_tail(&mut file, original.len() as u64, keep).unwrap();
            let start = original.len().saturating_sub(keep);
            let mut expected = Vec::new();
            let mut begin = 0;
            for (offset, byte) in original.iter().enumerate() {
                if *byte == b'\n' {
                    if begin >= start {
                        expected.extend_from_slice(&original[begin..=offset]);
                    }
                    begin = offset + 1;
                }
            }
            assert_eq!(result, expected, "keep={keep}");
            assert!(result.len() <= keep);
            assert!(file.read <= keep + 1, "keep={keep} read={}", file.read);
            assert!(std::str::from_utf8(&result).is_ok());
        }
        let mut long = Counted {
            file: std::io::Cursor::new(vec![b'x'; 100_000]),
            read: 0,
        };
        assert!(complete_tail(&mut long, 100_000, 1024).unwrap().is_empty());
        assert!(long.read <= 1025);
    }

    #[test]
    fn oversized_actual_ledger_keeps_recent_records_without_copying_oversized_backup() {
        let root = std::env::temp_dir().join(format!(
            "usage-bounded-tail-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let path = root.join("usage.jsonl");
        let mut file = File::create(&path).unwrap();
        file.set_len(MAX_LEDGER_BYTES + 4096).unwrap();
        file.seek(SeekFrom::End(0)).unwrap();
        file.write_all(b"\n").unwrap();
        let first = record("2026-11-25", "retained", 13, 7);
        let mut first_line = serde_json::to_vec(&first).unwrap();
        first_line.push(b'\n');
        file.write_all(&first_line).unwrap();
        file.write_all(b"{incomplete old final row").unwrap();
        file.flush().unwrap();
        drop(file);
        let second = record("2026-11-25", "new", 17, 3);
        let mut second_line = serde_json::to_vec(&second).unwrap();
        second_line.push(b'\n');
        append_serialized_at(&path, &second_line).unwrap();
        assert!(
            std::fs::metadata(&path).unwrap().len()
                <= RETAINED_LEDGER_BYTES as u64 + second_line.len() as u64
        );
        assert!(
            !atomic_file::backup_path(&path).exists(),
            "derived retention must not read/copy entire old ledger for backup"
        );
        let rows = read_lines(&path).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            serde_json::from_str::<LocalUsageRecord>(&rows[0]).unwrap(),
            first
        );
        assert_eq!(
            serde_json::from_str::<LocalUsageRecord>(&rows[1]).unwrap(),
            second
        );
    }
}
