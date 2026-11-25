//! Scoped compensation for client SQLite data: CC Switch owned providers and
//! WorkBuddy session model columns. Never replace a live database or its WAL.
use std::error::Error;
use std::path::Path;
use std::time::Duration;

use rusqlite::types::{ToSql, ToSqlOutput, ValueRef};
use rusqlite::{params_from_iter, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

mod workbuddy;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Cell {
    Null,
    Integer(i64),
    Real(u64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl ToSql for Cell {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            Self::Null => ToSqlOutput::Borrowed(ValueRef::Null),
            Self::Integer(value) => ToSqlOutput::Borrowed(ValueRef::Integer(*value)),
            Self::Real(bits) => ToSqlOutput::Borrowed(ValueRef::Real(f64::from_bits(*bits))),
            Self::Text(value) => ToSqlOutput::Borrowed(ValueRef::Text(value)),
            Self::Blob(value) => ToSqlOutput::Borrowed(ValueRef::Blob(value)),
        })
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Column {
    name: String,
    declared_type: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Table {
    columns: Vec<Column>,
    rows: Vec<Vec<Cell>>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CcSwitchSnapshot {
    providers: Table,
    endpoints: Table,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum SnapshotKind {
    CcSwitch(CcSwitchSnapshot),
    WorkBuddy(workbuddy::Snapshot),
}

// Untagged + transparent preserves the exact v1 CC Switch journal encoding.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub(super) struct Snapshot(SnapshotKind);

fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn scope(table: &str) -> &'static str {
    match table {
        "providers" => "app_type = 'codex' AND id LIKE 'himind-%'",
        "provider_endpoints" => "app_type = 'codex' AND provider_id LIKE 'himind-%'",
        _ => unreachable!("only fixed Agent-owned tables are accepted"),
    }
}

fn read_table(connection: &Connection, name: &str) -> Result<Table> {
    let mut statement = connection.prepare(&format!("PRAGMA table_xinfo({})", quoted(name)))?;
    let mut columns = Vec::new();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        // Unknown generated/hidden columns cannot be faithfully reinserted.
        if row.get::<_, i64>(6)? != 0 {
            return Err("client_sqlite_unsupported_schema".into());
        }
        columns.push(Column {
            name: row.get(1)?,
            declared_type: row.get(2)?,
        });
    }
    if columns.is_empty() {
        return Err("client_sqlite_missing_table".into());
    }
    let names = columns
        .iter()
        .map(|c| quoted(&c.name))
        .collect::<Vec<_>>()
        .join(",");
    let mut statement = connection.prepare(&format!(
        "SELECT {names} FROM {} WHERE {}",
        quoted(name),
        scope(name)
    ))?;
    let mut query = statement.query([])?;
    let mut rows = Vec::new();
    while let Some(row) = query.next()? {
        let mut cells = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            cells.push(match row.get_ref(index)? {
                ValueRef::Null => Cell::Null,
                ValueRef::Integer(value) => Cell::Integer(value),
                ValueRef::Real(value) => Cell::Real(value.to_bits()),
                ValueRef::Text(value) => Cell::Text(value.to_vec()),
                ValueRef::Blob(value) => Cell::Blob(value.to_vec()),
            });
        }
        rows.push(cells);
    }
    // SQL row order is unspecified; order cannot create a false conflict.
    rows.sort_by_cached_key(|row| serde_json::to_vec(row).expect("SQL cells serialize"));
    Ok(Table { columns, rows })
}

fn cc_switch_snapshot(connection: &Connection) -> Result<CcSwitchSnapshot> {
    Ok(CcSwitchSnapshot {
        providers: read_table(connection, "providers")?,
        endpoints: read_table(connection, "provider_endpoints")?,
    })
}

pub(super) fn snapshot(connection: &Connection) -> Result<Snapshot> {
    Ok(Snapshot(SnapshotKind::CcSwitch(cc_switch_snapshot(
        connection,
    )?)))
}

pub(super) fn snapshot_workbuddy(
    connection: &Connection,
    mappings: &[(String, String)],
) -> Result<Snapshot> {
    Ok(Snapshot(SnapshotKind::WorkBuddy(workbuddy::snapshot(
        connection, mappings,
    )?)))
}

pub(super) fn reread_workbuddy(connection: &Connection, original: &Snapshot) -> Result<Snapshot> {
    let SnapshotKind::WorkBuddy(original) = &original.0 else {
        return Err("client_sqlite_scope_mismatch".into());
    };
    Ok(Snapshot(SnapshotKind::WorkBuddy(workbuddy::reread(
        connection, original,
    )?)))
}

fn reread(connection: &Connection, original: &Snapshot) -> Result<Snapshot> {
    match &original.0 {
        SnapshotKind::CcSwitch(_) => snapshot(connection),
        SnapshotKind::WorkBuddy(_) => reread_workbuddy(connection, original),
    }
}

fn stage_restore(connection: &Connection, original: &Snapshot) -> Result<()> {
    match &original.0 {
        SnapshotKind::CcSwitch(original) => restore_cc_switch(connection, original),
        SnapshotKind::WorkBuddy(original) => workbuddy::restore(connection, original),
    }
}

pub(super) fn digest(snapshot: &Snapshot) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(snapshot)?)
    ))
}

/// Holds BEGIN IMMEDIATE from preflight until restoration commits. External
/// writers cannot change the checked rows between validation and compensation.
pub(super) struct Recovery {
    connection: Connection,
    original: Snapshot,
}

impl Recovery {
    pub(super) fn prepare(path: &Path, original: Snapshot, written: &[String]) -> Result<Self> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|_| "client_sqlite_open_failed")?;
        connection.busy_timeout(Duration::from_secs(15))?;
        connection.pragma_update(None, "foreign_keys", true)?;
        connection.execute_batch("BEGIN IMMEDIATE")?;
        let current = reread(&connection, &original)?;
        if let (SnapshotKind::CcSwitch(current), SnapshotKind::CcSwitch(original)) =
            (&current.0, &original.0)
        {
            if current.providers.columns != original.providers.columns
                || current.endpoints.columns != original.endpoints.columns
            {
                return Err("client_sqlite_schema_changed".into());
            }
        }
        if current != original && !written.contains(&digest(&current)?) {
            return Err(
                "client_sqlite_external_change: 受管供应商存在后续修改，未覆盖新内容".into(),
            );
        }
        // Validate restoration constraints before ANY client file is changed.
        // Keep this SQL work uncommitted until all preflights/files succeed.
        stage_restore(&connection, &original)?;
        Ok(Self {
            connection,
            original,
        })
    }

    pub(super) fn restore(self) -> Result<()> {
        stage_restore(&self.connection, &self.original)?;
        self.connection.execute_batch("COMMIT")?;
        #[cfg(test)]
        crate::store::atomic_file::interruption_point("client_recovery_sqlite_restored");
        Ok(())
    }
}

fn restore_cc_switch(connection: &Connection, original: &CcSwitchSnapshot) -> Result<()> {
    if cc_switch_snapshot(connection)? != *original {
        // Remove children first and reinsert parents first for FK safety.
        for name in ["provider_endpoints", "providers"] {
            connection.execute(
                &format!("DELETE FROM {} WHERE {}", quoted(name), scope(name)),
                [],
            )?;
        }
        for (name, table) in [
            ("providers", &original.providers),
            ("provider_endpoints", &original.endpoints),
        ] {
            let names = table
                .columns
                .iter()
                .map(|c| quoted(&c.name))
                .collect::<Vec<_>>()
                .join(",");
            let slots = vec!["?"; table.columns.len()].join(",");
            let mut insert = connection.prepare(&format!(
                "INSERT INTO {} ({names}) VALUES ({slots})",
                quoted(name)
            ))?;
            for row in &table.rows {
                if row.len() != table.columns.len() {
                    return Err("client_sqlite_invalid_snapshot".into());
                }
                insert.execute(params_from_iter(row))?;
            }
        }
        if cc_switch_snapshot(connection)? != *original {
            return Err("client_sqlite_restore_mismatch".into());
        }
    }
    Ok(())
}
