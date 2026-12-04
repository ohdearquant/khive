use khive_storage::note::{FilterOp, PropertyFilter};
use khive_storage::SqlValue;
use rusqlite::types::ToSql;

use super::json_extract_expr;

pub(super) fn push(
    pf: &PropertyFilter,
    conditions: &mut Vec<String>,
    params: &mut Vec<Box<dyn ToSql>>,
) -> rusqlite::Result<()> {
    match &pf.op {
        FilterOp::StrictRfc3339Valid => {
            let expr = json_extract_expr(&pf.json_path);
            conditions.push(format!("khive_rfc3339_strict_key({expr}) IS NOT NULL"));
        }
        FilterOp::StrictRfc3339Lte => {
            let SqlValue::Timestamp(instant) = &pf.value else {
                return Err(rusqlite::Error::ToSqlConversionFailure(
                    "strict RFC 3339 comparison requires a timestamp bound".into(),
                ));
            };
            let expr = json_extract_expr(&pf.json_path);
            params.push(Box::new(crate::pool::rfc3339_instant_key(*instant)));
            conditions.push(format!(
                "khive_rfc3339_strict_key({expr}) <= ?{}",
                params.len()
            ));
        }
        FilterOp::Rfc3339Valid => {
            let expr = json_extract_expr(&pf.json_path);
            conditions.push(format!("khive_rfc3339_key({expr}) IS NOT NULL"));
        }
        FilterOp::Rfc3339Gte | FilterOp::Rfc3339Lte | FilterOp::Rfc3339LteOrInvalid => {
            let instant = match &pf.value {
                SqlValue::Timestamp(instant) => *instant,
                SqlValue::Text(text) => text
                    .parse::<chrono::DateTime<chrono::Utc>>()
                    .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?,
                _ => {
                    return Err(rusqlite::Error::ToSqlConversionFailure(
                        "RFC 3339 filters require a timestamp or text value".into(),
                    ));
                }
            };
            let expr = json_extract_expr(&pf.json_path);
            let op = if matches!(&pf.op, FilterOp::Rfc3339Gte) {
                ">="
            } else {
                "<="
            };
            params.push(Box::new(crate::pool::rfc3339_instant_key(instant)));
            if matches!(&pf.op, FilterOp::Rfc3339LteOrInvalid) {
                // Byte-for-byte match the built-in-only V44 expression
                // index. A raw properties edit invalidates due_source and
                // enters the empty-key candidate range; the strict read
                // residual below rejects its future/malformed distinction.
                conditions.push(format!(
                    "CASE WHEN due_source = {expr} \
                     THEN ifnull(strict_due_key, x'') ELSE x'' END <= ?{n} \
                     AND ifnull(khive_rfc3339_strict_key({expr}), x'') <= ?{n}",
                    n = params.len()
                ));
            } else {
                conditions.push(format!("khive_rfc3339_key({expr}) {op} ?{}", params.len()));
            }
        }
        _ => unreachable!("only timestamp property filters reach this builder"),
    }
    Ok(())
}
