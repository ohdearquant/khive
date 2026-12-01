//! The guarded single-note property patch as a statement, shared by the store's own property
//! patches and by callers that run it inside their own atomic unit.

use khive_storage::note::NoteFilter;
use khive_storage::types::{SqlStatement, SqlValue};
use khive_storage::{StorageCapability, StorageError, StorageResult};
use uuid::Uuid;

use super::{
    build_note_filter_where, map_err, validate_json_path, validate_note_mutation_status,
    validate_note_time_order,
};
use crate::sql_bridge::bind_params;

/// The guarded property patch that [`khive_storage::NoteStore::try_patch_note_property`] and
/// [`khive_storage::NoteStore::patch_note_property_atomic`] run for one note, as a statement: it
/// sets `json_path` to `value` on note `id` while that live row still matches `filter` in
/// `namespace`, so it changes at most one row. A caller that runs it in its own atomic unit gets
/// the row guard and the filter checks of those two methods.
pub fn note_property_patch_statement(
    id: Uuid,
    namespace: &str,
    filter: &NoteFilter,
    json_path: &str,
    value: &serde_json::Value,
    updated_at: i64,
) -> StorageResult<SqlStatement> {
    const OPERATION: &str = "note_property_patch_statement";
    validate_note_mutation_status(filter, OPERATION)?;
    validate_note_time_order(filter, OPERATION, false)?;
    for property in &filter.property_filters {
        validate_json_path(&property.json_path)?;
    }
    let value_json = serde_json::to_string(value)
        .map_err(|e| StorageError::driver(StorageCapability::Notes, OPERATION, e))?;
    filtered_note_property_patch_statement(
        id,
        namespace,
        filter,
        json_path,
        &value_json,
        updated_at,
    )
    .map_err(|error| map_err(error, OPERATION))
}

pub(super) fn execute_filtered_note_property_patch(
    conn: &rusqlite::Connection,
    id: Uuid,
    namespace: &str,
    filter: &NoteFilter,
    json_path: &str,
    value_json: &str,
    updated_at: i64,
) -> Result<usize, rusqlite::Error> {
    let statement = filtered_note_property_patch_statement(
        id, namespace, filter, json_path, value_json, updated_at,
    )?;
    let mut stmt = conn.prepare_cached(&statement.sql)?;
    bind_params(&mut stmt, &statement.params)?;
    stmt.raw_execute()
}

fn filtered_note_property_patch_statement(
    id: Uuid,
    namespace: &str,
    filter: &NoteFilter,
    json_path: &str,
    value_json: &str,
    updated_at: i64,
) -> Result<SqlStatement, rusqlite::Error> {
    let (mut where_clause, mut params) = build_note_filter_where(namespace, filter)?;
    // A read selector cannot relax either property-patch method's live-row guard.
    if filter.include_deleted {
        where_clause.push_str(" AND deleted_at IS NULL");
    }
    let updating_due = json_path == "$.next_attempt_at";
    let due_source = if updating_due {
        serde_json::from_str::<serde_json::Value>(value_json)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
    } else {
        None
    };
    let due_key = due_source
        .as_deref()
        .and_then(crate::pool::strict_rfc3339_key);

    let base = params.len();
    let sql = format!(
        "UPDATE notes SET properties = json_set(COALESCE(properties, '{{}}'), ?{p1}, json(?{p2})), \
         updated_at = ?{p3}, \
         strict_due_key = CASE WHEN ?{p5} = 1 THEN ?{p6} ELSE strict_due_key END, \
         due_source = CASE WHEN ?{p5} = 1 THEN ?{p7} ELSE due_source END \
         {where_clause} \
         AND (properties IS NULL OR json_type(properties) = 'object') AND id = ?{p4}",
        p1 = base + 1,
        p2 = base + 2,
        p3 = base + 3,
        p4 = base + 4,
        p5 = base + 5,
        p6 = base + 6,
        p7 = base + 7,
    );
    params.push(Box::new(json_path.to_string()));
    params.push(Box::new(value_json.to_string()));
    params.push(Box::new(updated_at));
    params.push(Box::new(id.to_string()));
    params.push(Box::new(i64::from(updating_due)));
    params.push(Box::new(due_key));
    params.push(Box::new(due_source));

    let params = params
        .iter()
        .map(|param| bound_value(param.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(SqlStatement {
        sql,
        params,
        label: Some("note-property-patch".to_string()),
    })
}

/// The value a filter parameter binds, so the statement form binds what the parameter would.
fn bound_value(param: &dyn rusqlite::types::ToSql) -> Result<SqlValue, rusqlite::Error> {
    use rusqlite::types::{ToSqlOutput, Value, ValueRef};
    Ok(match param.to_sql()? {
        ToSqlOutput::Borrowed(ValueRef::Null) | ToSqlOutput::Owned(Value::Null) => SqlValue::Null,
        ToSqlOutput::Borrowed(ValueRef::Integer(value))
        | ToSqlOutput::Owned(Value::Integer(value)) => SqlValue::Integer(value),
        ToSqlOutput::Borrowed(ValueRef::Real(value)) | ToSqlOutput::Owned(Value::Real(value)) => {
            SqlValue::Float(value)
        }
        ToSqlOutput::Borrowed(ValueRef::Text(value)) => SqlValue::Text(
            String::from_utf8(value.to_vec())
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?,
        ),
        ToSqlOutput::Owned(Value::Text(value)) => SqlValue::Text(value),
        ToSqlOutput::Borrowed(ValueRef::Blob(value)) => SqlValue::Blob(value.to_vec()),
        ToSqlOutput::Owned(Value::Blob(value)) => SqlValue::Blob(value),
        _ => {
            return Err(rusqlite::Error::ToSqlConversionFailure(
                "a note filter parameter binds no plain value".into(),
            ))
        }
    })
}
