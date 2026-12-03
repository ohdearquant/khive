use std::ffi::OsStr;

use khive_query::{CompiledMatchTupleProbe, QueryValue};
use khive_storage::{SqlReader, SqlRow, SqlStatement, SqlValue};
use khive_types::{Details, KhiveError};

use crate::{RuntimeError, RuntimeResult};

const SETTING: &str = "KHIVE_GQL_MATCH_TUPLE_LIMIT";
const DEFAULT_LIMIT: i64 = 8_192;

pub(crate) fn validate_setting() -> RuntimeResult<Option<i64>> {
    parse_setting(std::env::var_os(SETTING).as_deref())
}

fn parse_setting(raw: Option<&OsStr>) -> RuntimeResult<Option<i64>> {
    let Some(raw) = raw else {
        return Ok(Some(DEFAULT_LIMIT));
    };
    let limit = raw
        .to_str()
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|&limit| limit < i64::MAX)
        .ok_or_else(|| {
            RuntimeError::InvalidInput(format!(
                "{SETTING} must be a decimal integer between 0 and {}, inclusive",
                i64::MAX - 1,
            ))
        })?;
    Ok((limit != 0).then_some(limit))
}

pub(crate) fn compiled_statement(sql: String, params: Vec<QueryValue>) -> SqlStatement {
    // Lower values at the query–storage boundary.
    let params = params
        .into_iter()
        .map(|value| match value {
            QueryValue::Null => SqlValue::Null,
            QueryValue::Integer(n) => SqlValue::Integer(n),
            QueryValue::Float(f) => SqlValue::Float(f),
            QueryValue::Text(s) => SqlValue::Text(s),
            QueryValue::Blob(b) => SqlValue::Blob(b),
        })
        .collect();
    SqlStatement::new(sql, params)
}

pub(crate) async fn read_bounded_page(
    reader: &mut dyn SqlReader,
    cap: i64,
    probe: CompiledMatchTupleProbe,
    page: SqlStatement,
) -> RuntimeResult<Vec<SqlRow>> {
    reader
        .query_all(SqlStatement::new("BEGIN DEFERRED", vec![]))
        .await?;
    let result = async {
        let mut statement = compiled_statement(probe.sql, probe.params);
        statement.label = Some("gql_match_tuple_probe".into());
        let count = reader.query_row(statement).await?;
        let observed = count
            .and_then(|row| row.i64("tuple_count").ok())
            .ok_or_else(|| {
                RuntimeError::Internal("connected MATCH tuple probe did not return a count".into())
            })?;
        if observed > cap {
            return Err(KhiveError::invalid_input(format!(
                "connected MATCH exceeds its limit of {cap} binding tuples; observed at least {observed}",
            ))
            .with_details(Details::new_owned([
                ("reason", "gql_match_tuple_limit".into()),
                ("cap", cap.to_string()),
                ("observed_at_least", observed.to_string()),
            ]))
            .into());
        }
        #[cfg(test)]
        tests::pause_after_probe().await;
        Ok(reader.query_all(page).await?)
    }
    .await;
    match result {
        Ok(rows) => {
            reader
                .query_all(SqlStatement::new("COMMIT", vec![]))
                .await?;
            Ok(rows)
        }
        Err(error) => {
            if let Err(rollback) = reader
                .query_all(SqlStatement::new("ROLLBACK", vec![]))
                .await
            {
                tracing::warn!(error = %rollback, "could not close connected MATCH read snapshot");
            }
            Err(error)
        }
    }
}

#[cfg(test)]
#[path = "query_tuple_limit_tests.rs"]
mod tests;
