//! Declared table rebuilds (ADR-028 Amendment A7).
//!
//! A rebuild recreates pack tables whose `CHECK` constraints a pack widens. It runs inside the
//! transaction that applies the pack's schema plan, so a refusal or a failed script leaves the
//! store as it was.

use khive_types::PackTableReplacement;
#[cfg(test)]
use rusqlite::types::Value;
use rusqlite::{types::ValueRef, Connection, OptionalExtension, Statement};

use super::{table_exists, validate_identifier};
use crate::SqliteError;

fn refusal(replacement: &PackTableReplacement, reason: impl std::fmt::Display) -> SqliteError {
    SqliteError::InvalidData(format!(
        "pack table replacement of {}: {reason}",
        replacement.table
    ))
}

fn validate_declaration(replacement: &PackTableReplacement) -> Result<(), SqliteError> {
    validate_identifier(replacement.table)?;
    for table in replacement.rebuilds {
        validate_identifier(table)?;
    }
    for column in replacement.columns {
        validate_identifier(column)?;
    }
    if replacement.marker.is_empty()
        || replacement.columns.is_empty()
        || replacement.script.trim().is_empty()
    {
        return Err(refusal(
            replacement,
            "the declaration needs a marker, the table's columns and a script",
        ));
    }
    if !replacement
        .rebuilds
        .iter()
        .any(|table| table.eq_ignore_ascii_case(replacement.table))
    {
        return Err(refusal(
            replacement,
            "the tables it rebuilds must include the table itself",
        ));
    }
    Ok(())
}

fn stored_sql(conn: &Connection, table: &str) -> Result<Option<String>, SqliteError> {
    Ok(conn
        .query_row(
            "SELECT sql FROM main.sqlite_schema \
             WHERE type = 'table' AND name = ?1 COLLATE NOCASE",
            [table],
            |row| row.get(0),
        )
        .optional()?)
}

fn column_names(conn: &Connection, table: &str) -> Result<Vec<String>, SqliteError> {
    let mut statement = conn
        .prepare("SELECT name FROM pragma_table_xinfo(?1, 'main') WHERE hidden = 0 ORDER BY cid")?;
    let names = statement
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(names)
}

fn ordered_rows<'conn>(
    conn: &'conn Connection,
    table: &str,
) -> Result<Statement<'conn>, SqliteError> {
    let names = column_names(conn, table)?;
    if names.is_empty() {
        return Err(SqliteError::InvalidData(format!(
            "pack table {table} has no columns to compare"
        )));
    }
    let selected: Vec<String> = names
        .iter()
        .map(|name| format!("\"{}\"", name.replace('"', "\"\"")))
        .collect();
    let order: Vec<String> = (1..=selected.len())
        .map(|position| position.to_string())
        .collect();
    let sql = format!(
        "SELECT {} FROM main.\"{table}\" ORDER BY {}",
        selected.join(", "),
        order.join(", "),
    );
    Ok(conn.prepare(&sql)?)
}

#[cfg(test)]
pub(super) fn table_rows(conn: &Connection, table: &str) -> Result<Vec<Vec<Value>>, SqliteError> {
    let mut statement = ordered_rows(conn, table)?;
    let column_count = statement.column_count();
    let rows = statement
        .query_map([], |row| {
            (0..column_count)
                .map(|index| row.get::<_, Value>(index))
                .collect::<Result<Vec<_>, _>>()
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(PartialEq, Eq)]
struct TableFingerprint {
    count: u64,
    digest: blake3::Hash,
}

fn table_fingerprint(conn: &Connection, table: &str) -> Result<TableFingerprint, SqliteError> {
    let mut statement = ordered_rows(conn, table)?;
    let column_count = statement.column_count();
    let mut rows = statement.query([])?;
    let mut digest = blake3::Hasher::new();
    let mut count = 0;
    // Frame each row and value so storage classes, lengths, and duplicate rows affect the digest.
    while let Some(row) = rows.next()? {
        digest.update(&(column_count as u64).to_le_bytes());
        for index in 0..column_count {
            match row.get_ref(index)? {
                ValueRef::Null => {
                    digest.update(&[0]);
                }
                ValueRef::Integer(value) => {
                    digest.update(&[1]);
                    digest.update(&value.to_le_bytes());
                }
                ValueRef::Real(value) => {
                    digest.update(&[2]);
                    let bits = if value == 0.0 { 0 } else { value.to_bits() };
                    digest.update(&bits.to_le_bytes());
                }
                value @ (ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => {
                    let tag = if matches!(value, ValueRef::Text(_)) {
                        3
                    } else {
                        4
                    };
                    digest.update(&[tag]);
                    digest.update(&(bytes.len() as u64).to_le_bytes());
                    digest.update(bytes);
                }
            }
        }
        count += 1;
    }
    Ok(TableFingerprint {
        count,
        digest: digest.finalize(),
    })
}

fn check_columns(conn: &Connection, replacement: &PackTableReplacement) -> Result<(), SqliteError> {
    let found = column_names(conn, replacement.table)?;
    let matches = found.len() == replacement.columns.len()
        && found
            .iter()
            .zip(replacement.columns)
            .all(|(found, declared)| found.eq_ignore_ascii_case(declared));
    if matches {
        return Ok(());
    }
    Err(refusal(
        replacement,
        format!(
            "the stored table carries the marker {:?} but its columns are {found:?}, not {:?}; \
             it is not rebuilt again",
            replacement.marker, replacement.columns,
        ),
    ))
}

/// Run every rebuild whose table lacks its marker, after the plan's statements have run.
///
/// Returns whether any rebuild ran, so the caller applies the plan's statements again to
/// recreate the triggers and indexes its script dropped.
pub(in crate::backend) fn replace_tables(
    conn: &Connection,
    replacements: &[PackTableReplacement],
) -> Result<bool, SqliteError> {
    let mut replaced = false;
    for replacement in replacements {
        validate_declaration(replacement)?;
        let Some(sql) = stored_sql(conn, replacement.table)? else {
            return Err(refusal(
                replacement,
                "the pack's schema plan did not create the table",
            ));
        };
        if sql.contains(replacement.marker) {
            check_columns(conn, replacement)?;
            continue;
        }
        let mut before = Vec::with_capacity(replacement.rebuilds.len());
        for table in replacement.rebuilds {
            if !table_exists(conn, table)? {
                return Err(refusal(
                    replacement,
                    format!("{table} does not exist before the script"),
                ));
            }
            before.push(table_fingerprint(conn, table)?);
        }
        conn.execute_batch(replacement.script)
            .map_err(|error| refusal(replacement, format!("the script failed: {error}")))?;
        for (table, before) in replacement.rebuilds.iter().zip(before) {
            if !table_exists(conn, table)? {
                return Err(refusal(
                    replacement,
                    format!("the script did not leave {table}"),
                ));
            }
            let after = table_fingerprint(conn, table)?;
            if after != before {
                return Err(refusal(
                    replacement,
                    format!(
                        "{table} held {} rows before the script and {} after; \
                         every row must be identical",
                        before.count, after.count,
                    ),
                ));
            }
        }
        replaced = true;
    }
    Ok(replaced)
}

/// After the plan, every declared table carries its marker and its declared columns.
pub(in crate::backend) fn validate_replacements(
    conn: &Connection,
    replacements: &[PackTableReplacement],
) -> Result<(), SqliteError> {
    for replacement in replacements {
        let marked = stored_sql(conn, replacement.table)?
            .is_some_and(|sql| sql.contains(replacement.marker));
        if !marked {
            return Err(refusal(
                replacement,
                format!(
                    "the stored table lacks the marker {:?} after the plan",
                    replacement.marker
                ),
            ));
        }
        check_columns(conn, replacement)?;
    }
    Ok(())
}
