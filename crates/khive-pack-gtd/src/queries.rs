//! Dialect-aware SQL statement selection for the GTD pack (ADR-228).
//!
//! Every runtime query executed by the GTD pack is registered in [`Query`] and selected through
//! [`select`] in this module. Statements that share one text across SQLite and Postgres use
//! `{schema}.` table qualifiers and `?N` positional placeholders in `sql/<name>.sql`; statements
//! whose SQL dialects diverge keep their SQLite text byte-for-byte in `sql/<name>.sql` and
//! carry a Postgres twin under `sql/postgres/queries/<name>.pgsql`.

use std::borrow::Cow;

use khive_runtime::gtd_audit::PreparedGtdEvent;
use khive_runtime::RuntimeError;
use khive_storage::{render_sql, SqlDialect, SqlStatement, SqlValue};

/// Every SQL statement executed by the GTD pack at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Query {
    GtdEventInsert,
    GtdEventObservationInsert,
    TaskLifecycleAuditAddNamespace,
    TaskLifecycleAuditDdl,
    TaskLifecycleAuditInsert,
    TaskLifecycleAuditNoteIndex,
    TaskLifecycleAuditTableInfo,
    TaskNoopAssertion,
    TaskNoopAssertionDuplicate,
    TaskRepairSnapshot,
    TaskRepairUpdate,
    TaskTimestampCandidates,
    TaskTimestampCensus,
    TaskTransitionUpdate,
    TaskTransitionUpdateDuplicate,
}

impl Query {
    /// Complete ordered list of every runtime GTD statement.
    pub const ALL: &'static [Self] = &[
        Self::GtdEventInsert,
        Self::GtdEventObservationInsert,
        Self::TaskLifecycleAuditAddNamespace,
        Self::TaskLifecycleAuditDdl,
        Self::TaskLifecycleAuditInsert,
        Self::TaskLifecycleAuditNoteIndex,
        Self::TaskLifecycleAuditTableInfo,
        Self::TaskNoopAssertion,
        Self::TaskNoopAssertionDuplicate,
        Self::TaskRepairSnapshot,
        Self::TaskRepairUpdate,
        Self::TaskTimestampCandidates,
        Self::TaskTimestampCensus,
        Self::TaskTransitionUpdate,
        Self::TaskTransitionUpdateDuplicate,
    ];

    /// Stable statement name matching the stem of `sql/<name>.sql` or
    /// `sql/postgres/queries/<name>.pgsql`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::GtdEventInsert => "gtd-event-insert",
            Self::GtdEventObservationInsert => "gtd-event-observation-insert",
            Self::TaskLifecycleAuditAddNamespace => "task-lifecycle-audit-add-namespace",
            Self::TaskLifecycleAuditDdl => "task-lifecycle-audit-ddl",
            Self::TaskLifecycleAuditInsert => "task-lifecycle-audit-insert",
            Self::TaskLifecycleAuditNoteIndex => "task-lifecycle-audit-note-index",
            Self::TaskLifecycleAuditTableInfo => "task-lifecycle-audit-table-info",
            Self::TaskNoopAssertion => "task-noop-assertion",
            Self::TaskNoopAssertionDuplicate => "task-noop-assertion-duplicate",
            Self::TaskRepairSnapshot => "task-repair-snapshot",
            Self::TaskRepairUpdate => "task-repair-update",
            Self::TaskTimestampCandidates => "task-timestamp-candidates",
            Self::TaskTimestampCensus => "task-timestamp-census",
            Self::TaskTransitionUpdate => "task-transition-update",
            Self::TaskTransitionUpdateDuplicate => "task-transition-update-duplicate",
        }
    }

    /// Look up a statement by its stem name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|query| query.name() == name)
    }
}

enum SqlSource {
    Shared(&'static str),
    Twin {
        sqlite: &'static str,
        postgres: &'static str,
    },
    /// Twin whose SQLite text is owned by a dedicated statement builder to keep static
    /// note-writer inventories anchored at that builder.
    BuilderTwin {
        sqlite: fn() -> String,
        postgres: &'static str,
    },
}

fn sqlite_task_transition_update() -> String {
    let mut note = khive_storage::Note::new("local", "task", "select-template");
    note.updated_at = 0;
    crate::handlers::gtd_transition_statement(&note, "inbox", "next", &serde_json::json!({}), 1)
        .expect("task-transition-update SQLite template")
        .sql
}

fn sqlite_task_transition_update_duplicate() -> String {
    let mut note = khive_storage::Note::new("local", "task", "select-template");
    note.updated_at = 0;
    let partner = uuid::Uuid::from_u128(1);
    crate::handlers::duplicate::transition_statement(
        &note,
        "inbox",
        "cancelled",
        &serde_json::json!({"duplicate_of": partner.to_string()}),
        1,
        Some(partner),
    )
    .expect("task-transition-update-duplicate SQLite template")
    .sql
}

fn sqlite_task_noop_assertion_duplicate() -> String {
    let mut note = khive_storage::Note::new("local", "task", "select-template");
    let partner = uuid::Uuid::from_u128(1);
    note.properties = Some(serde_json::json!({
        "status": "cancelled",
        "duplicate_of": partner.to_string(),
    }));
    crate::handlers::duplicate::noop_assertion_statement(&note, "cancelled", Some(partner))
        .expect("task-noop-assertion-duplicate SQLite template")
        .sql
}

fn sqlite_task_repair_update() -> String {
    crate::repair::checked_update_sql(&SqlValue::Null)
        .expect("task-repair-update SQLite template")
        .to_owned()
}

const fn source(query: Query) -> SqlSource {
    match query {
        Query::GtdEventInsert => SqlSource::Shared(include_str!(
            "../sql/postgres/queries/gtd-event-insert.pgsql"
        )),
        Query::GtdEventObservationInsert => SqlSource::Shared(include_str!(
            "../sql/postgres/queries/gtd-event-observation-insert.pgsql"
        )),
        Query::TaskLifecycleAuditAddNamespace => SqlSource::Twin {
            sqlite: khive_runtime::sql!("task-lifecycle-audit-add-namespace"),
            postgres: include_str!(
                "../sql/postgres/queries/task-lifecycle-audit-add-namespace.pgsql"
            ),
        },
        Query::TaskLifecycleAuditDdl => SqlSource::Twin {
            sqlite: khive_runtime::sql!("task-lifecycle-audit-ddl"),
            postgres: include_str!("../sql/postgres/queries/task-lifecycle-audit-ddl.pgsql"),
        },
        Query::TaskLifecycleAuditInsert => {
            SqlSource::Shared(khive_runtime::sql!("task-lifecycle-audit-insert"))
        }
        Query::TaskLifecycleAuditNoteIndex => SqlSource::Twin {
            sqlite: khive_runtime::sql!("task-lifecycle-audit-note-index"),
            postgres: include_str!("../sql/postgres/queries/task-lifecycle-audit-note-index.pgsql"),
        },
        Query::TaskLifecycleAuditTableInfo => SqlSource::Twin {
            sqlite: khive_runtime::sql!("task-lifecycle-audit-table-info"),
            postgres: include_str!("../sql/postgres/queries/task-lifecycle-audit-table-info.pgsql"),
        },
        Query::TaskNoopAssertion => SqlSource::Twin {
            sqlite: khive_runtime::sql!("task-noop-assertion"),
            postgres: include_str!("../sql/postgres/queries/task-noop-assertion.pgsql"),
        },
        Query::TaskNoopAssertionDuplicate => SqlSource::BuilderTwin {
            sqlite: sqlite_task_noop_assertion_duplicate,
            postgres: include_str!("../sql/postgres/queries/task-noop-assertion-duplicate.pgsql"),
        },
        Query::TaskRepairSnapshot => SqlSource::Twin {
            sqlite: include_str!("../sql/task-repair-snapshot.sql"),
            postgres: include_str!("../sql/postgres/queries/task-repair-snapshot.pgsql"),
        },
        Query::TaskRepairUpdate => SqlSource::BuilderTwin {
            sqlite: sqlite_task_repair_update,
            postgres: include_str!("../sql/postgres/queries/task-repair-update.pgsql"),
        },
        Query::TaskTimestampCandidates => SqlSource::Twin {
            sqlite: include_str!("../sql/task-timestamp-candidates.sql"),
            postgres: include_str!("../sql/postgres/queries/task-timestamp-candidates.pgsql"),
        },
        Query::TaskTimestampCensus => SqlSource::Twin {
            sqlite: include_str!("../sql/task-timestamp-census.sql"),
            postgres: include_str!("../sql/postgres/queries/task-timestamp-census.pgsql"),
        },
        Query::TaskTransitionUpdate => SqlSource::BuilderTwin {
            sqlite: sqlite_task_transition_update,
            postgres: include_str!("../sql/postgres/queries/task-transition-update.pgsql"),
        },
        Query::TaskTransitionUpdateDuplicate => SqlSource::BuilderTwin {
            sqlite: sqlite_task_transition_update_duplicate,
            postgres: include_str!(
                "../sql/postgres/queries/task-transition-update-duplicate.pgsql"
            ),
        },
    }
}

/// Select the SQL text for `query` under `dialect`.
///
/// For [`SqlDialect::Sqlite`], shared `{schema}.` templates are rendered with [`render_sql`] so
/// SQLite receives unqualified table names while twin queries return their original SQLite text
/// verbatim. For [`SqlDialect::Postgres`], the template retains `{schema}.` and `?N` for the
/// Postgres `SqlAccess` layer to render against the store's schema.
pub fn select(query: Query, dialect: SqlDialect) -> Cow<'static, str> {
    match (source(query), dialect) {
        (SqlSource::Shared(template), SqlDialect::Sqlite) => Cow::Owned(
            render_sql(template, SqlDialect::Sqlite, None)
                .expect("shared GTD SQL must render for SQLite"),
        ),
        (SqlSource::Shared(template), SqlDialect::Postgres) => Cow::Borrowed(template),
        (SqlSource::Twin { sqlite, .. }, SqlDialect::Sqlite) => Cow::Borrowed(sqlite),
        (SqlSource::Twin { postgres, .. }, SqlDialect::Postgres) => Cow::Borrowed(postgres),
        (SqlSource::BuilderTwin { sqlite, .. }, SqlDialect::Sqlite) => Cow::Owned(sqlite()),
        (SqlSource::BuilderTwin { postgres, .. }, SqlDialect::Postgres) => Cow::Borrowed(postgres),
    }
}

/// Select the SQL text for a statement by its stem name and dialect.
pub fn select_by_name(name: &str, dialect: SqlDialect) -> Option<Cow<'static, str>> {
    Query::from_name(name).map(|query| select(query, dialect))
}

/// Build a [`SqlStatement`] for `query` under `dialect`.
pub fn statement(query: Query, dialect: SqlDialect, params: Vec<SqlValue>) -> SqlStatement {
    SqlStatement::new(select(query, dialect).into_owned(), params)
}

/// Build a labeled [`SqlStatement`] for `query` under `dialect`.
pub fn statement_labeled(
    query: Query,
    dialect: SqlDialect,
    params: Vec<SqlValue>,
    label: impl Into<String>,
) -> SqlStatement {
    SqlStatement {
        sql: select(query, dialect).into_owned(),
        params,
        label: Some(label.into()),
    }
}

/// Adapt a runtime-prepared GTD event's SQL statements for `dialect`.
///
/// `khive_runtime::gtd_audit::prepare_gtd_write` emits unqualified SQLite `events` and
/// `event_observations` insert statements. For Postgres, replace the SQL text of those statements
/// with the schema-qualified Postgres templates while keeping all bound parameters unchanged.
pub fn adapt_prepared_gtd_event(
    event: &mut PreparedGtdEvent,
    dialect: SqlDialect,
) -> Result<(), RuntimeError> {
    if dialect == SqlDialect::Sqlite {
        return Ok(());
    }
    for stmt in &mut event.statements {
        match stmt.label.as_deref() {
            Some("event_insert_on_writer") => {
                stmt.sql = select(Query::GtdEventInsert, dialect).into_owned();
            }
            Some("event_observation_insert_on_writer") => {
                stmt.sql = select(Query::GtdEventObservationInsert, dialect).into_owned();
            }
            other => {
                return Err(RuntimeError::Internal(format!(
                    "unexpected prepared GTD event statement label: {other:?}"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_statement_renders_for_both_dialects_and_names_are_unique() {
        let mut names = BTreeSet::new();
        for &query in Query::ALL {
            assert!(
                names.insert(query.name()),
                "duplicate query name {}",
                query.name()
            );
            assert_eq!(Query::from_name(query.name()), Some(query));

            let sqlite = select(query, SqlDialect::Sqlite);
            assert!(
                !sqlite.contains("{schema}"),
                "SQLite text for {} still contains {{schema}}",
                query.name()
            );

            let postgres_template = select(query, SqlDialect::Postgres);
            assert!(
                postgres_template.contains("{schema}."),
                "Postgres template for {} is missing {{schema}}. qualifier",
                query.name()
            );
            let rendered_pg = render_sql(&postgres_template, SqlDialect::Postgres, Some("s"))
                .unwrap_or_else(|err| {
                    panic!(
                        "Postgres template for {} failed to render: {err}",
                        query.name()
                    )
                });
            assert!(
                rendered_pg.contains("\"s\"."),
                "rendered Postgres SQL for {} missing quoted schema",
                query.name()
            );
            assert!(
                !rendered_pg.contains("{schema}"),
                "rendered Postgres SQL for {} still contains {{schema}}",
                query.name()
            );
        }
    }
}
