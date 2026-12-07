//! Caller-executed, bounded reads for ADR-021 Delta 4's supersede census.
//!
//! These statements provide no authorization or outward projection. The Runtime
//! consumer resolves readable namespaces and charges its shared row budget.

use khive_storage::{SqlStatement, SqlValue};
use uuid::Uuid;

/// Read live memory carriers in one already-authorized namespace.
pub fn carrier_page(namespace: &str, after: Option<Uuid>, limit: u32) -> SqlStatement {
    scoped_page(
        include_str!("../sql/memory-supersede-census-carriers.sql"),
        "memory-census-carriers",
        namespace,
        after,
        limit,
    )
}

/// Read live supersede edges in one already-authorized namespace.
pub fn edge_page(namespace: &str, after: Option<Uuid>, limit: u32) -> SqlStatement {
    scoped_page(
        include_str!("../sql/memory-supersede-census-edges.sql"),
        "memory-census-edges",
        namespace,
        after,
        limit,
    )
}

fn scoped_page(
    sql: &str,
    label: &str,
    namespace: &str,
    after: Option<Uuid>,
    limit: u32,
) -> SqlStatement {
    SqlStatement::new(
        sql,
        vec![
            SqlValue::Text(namespace.into()),
            SqlValue::Text(after.map(|id| id.to_string()).unwrap_or_default()),
            SqlValue::Integer(i64::from(limit)),
        ],
    )
    .labelled(label)
}

/// Read a prefix population, including tombstones. The Runtime consumer keeps
/// returned target IDs and the resume boundary private.
pub fn target_page(start: &str, end: &str, after: Option<Uuid>, limit: u32) -> SqlStatement {
    SqlStatement::new(
        include_str!("../sql/memory-supersede-census-targets.sql"),
        vec![
            SqlValue::Text(start.into()),
            SqlValue::Text(end.into()),
            SqlValue::Text(after.map(|id| id.to_string()).unwrap_or_default()),
            SqlValue::Integer(i64::from(limit)),
        ],
    )
    .labelled("memory-census-targets")
}

/// Re-read one live memory carrier before resuming an encrypted prefix walk.
/// The caller must charge the lookup and verify its captured version and value.
pub fn carrier(id: Uuid, namespace: &str) -> SqlStatement {
    SqlStatement::new(
        include_str!("../sql/memory-supersede-census-carrier.sql"),
        vec![
            SqlValue::Text(id.to_string()),
            SqlValue::Text(namespace.into()),
        ],
    )
    .labelled("memory-census-carrier-recheck")
}
