//! Dialect-aware SQL statement selection for the operation pack (ADR-228).
//!
//! Every runtime query executed by the operation pack is registered in [`Query`] and selected
//! through [`select`] in this module. Statements that share one text across SQLite and Postgres
//! use `{schema}.` table qualifiers and `?N` positional placeholders in `sql/<name>.sql`;
//! statements whose SQL dialects diverge keep their SQLite text byte-for-byte in `sql/<name>.sql`
//! and carry a Postgres twin under `sql/postgres/queries/<name>.pgsql`.

use std::borrow::Cow;

use khive_storage::{render_sql, SqlDialect, SqlStatement, SqlValue};

/// Every SQL statement executed by the operation pack at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Query {
    ApprovalHeld,
    ApprovalInsert,
    ApprovalsOfType,
    ApproverListGet,
    ApproverListInsert,
    ApproverListNewest,
    BindingsForAppend,
    ConformanceRecords,
    DecisionInsert,
    DecisionsFor,
    DefinitionAny,
    DefinitionAuthor,
    DefinitionFind,
    DefinitionFromProposal,
    DefinitionGet,
    DefinitionInsert,
    DefinitionVersions,
    NamespaceListGet,
    NamespaceListInsert,
    NamespaceListNewest,
    NextRecordSequence,
    OperationGet,
    OperationHeaderRecords,
    OperationInsert,
    OperationProposalGet,
    OperationProposalInsert,
    OperationProposalsLaterSame,
    OperationProposalsSame,
    OperationsInNamespace,
    OperationsOfType,
    OperationsToList,
    OperationsToTrace,
    OperationsTypedTo,
    RecordActorInsert,
    RecordByKey,
    RecordImport,
    RecordInsert,
    RecordTotals,
    RecordsForOperation,
    RecordsForOperations,
    ScoreboardInsert,
    SourceOrderGet,
    SourceOrderInsert,
    SourceOrderNewest,
    TypingForOperation,
}

impl Query {
    /// Complete ordered list of every runtime operation statement.
    pub const ALL: &'static [Self] = &[
        Self::ApprovalHeld,
        Self::ApprovalInsert,
        Self::ApprovalsOfType,
        Self::ApproverListGet,
        Self::ApproverListInsert,
        Self::ApproverListNewest,
        Self::BindingsForAppend,
        Self::ConformanceRecords,
        Self::DecisionInsert,
        Self::DecisionsFor,
        Self::DefinitionAny,
        Self::DefinitionAuthor,
        Self::DefinitionFind,
        Self::DefinitionFromProposal,
        Self::DefinitionGet,
        Self::DefinitionInsert,
        Self::DefinitionVersions,
        Self::NamespaceListGet,
        Self::NamespaceListInsert,
        Self::NamespaceListNewest,
        Self::NextRecordSequence,
        Self::OperationGet,
        Self::OperationHeaderRecords,
        Self::OperationInsert,
        Self::OperationProposalGet,
        Self::OperationProposalInsert,
        Self::OperationProposalsLaterSame,
        Self::OperationProposalsSame,
        Self::OperationsInNamespace,
        Self::OperationsOfType,
        Self::OperationsToList,
        Self::OperationsToTrace,
        Self::OperationsTypedTo,
        Self::RecordActorInsert,
        Self::RecordByKey,
        Self::RecordImport,
        Self::RecordInsert,
        Self::RecordTotals,
        Self::RecordsForOperation,
        Self::RecordsForOperations,
        Self::ScoreboardInsert,
        Self::SourceOrderGet,
        Self::SourceOrderInsert,
        Self::SourceOrderNewest,
        Self::TypingForOperation,
    ];

    /// Stable statement name matching the stem of `sql/<name>.sql`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ApprovalHeld => "approval-held",
            Self::ApprovalInsert => "approval-insert",
            Self::ApprovalsOfType => "approvals-of-type",
            Self::ApproverListGet => "approver-list-get",
            Self::ApproverListInsert => "approver-list-insert",
            Self::ApproverListNewest => "approver-list-newest",
            Self::BindingsForAppend => "bindings-for-append",
            Self::ConformanceRecords => "conformance-records",
            Self::DecisionInsert => "decision-insert",
            Self::DecisionsFor => "decisions-for",
            Self::DefinitionAny => "definition-any",
            Self::DefinitionAuthor => "definition-author",
            Self::DefinitionFind => "definition-find",
            Self::DefinitionFromProposal => "definition-from-proposal",
            Self::DefinitionGet => "definition-get",
            Self::DefinitionInsert => "definition-insert",
            Self::DefinitionVersions => "definition-versions",
            Self::NamespaceListGet => "namespace-list-get",
            Self::NamespaceListInsert => "namespace-list-insert",
            Self::NamespaceListNewest => "namespace-list-newest",
            Self::NextRecordSequence => "next-record-sequence",
            Self::OperationGet => "operation-get",
            Self::OperationHeaderRecords => "operation-header-records",
            Self::OperationInsert => "operation-insert",
            Self::OperationProposalGet => "operation-proposal-get",
            Self::OperationProposalInsert => "operation-proposal-insert",
            Self::OperationProposalsLaterSame => "operation-proposals-later-same",
            Self::OperationProposalsSame => "operation-proposals-same",
            Self::OperationsInNamespace => "operations-in-namespace",
            Self::OperationsOfType => "operations-of-type",
            Self::OperationsToList => "operations-to-list",
            Self::OperationsToTrace => "operations-to-trace",
            Self::OperationsTypedTo => "operations-typed-to",
            Self::RecordActorInsert => "record-actor-insert",
            Self::RecordByKey => "record-by-key",
            Self::RecordImport => "record-import",
            Self::RecordInsert => "record-insert",
            Self::RecordTotals => "record-totals",
            Self::RecordsForOperation => "records-for-operation",
            Self::RecordsForOperations => "records-for-operations",
            Self::ScoreboardInsert => "scoreboard-insert",
            Self::SourceOrderGet => "source-order-get",
            Self::SourceOrderInsert => "source-order-insert",
            Self::SourceOrderNewest => "source-order-newest",
            Self::TypingForOperation => "typing-for-operation",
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
}

const fn source(query: Query) -> SqlSource {
    match query {
        Query::ApprovalHeld => SqlSource::Shared(include_str!("../sql/approval-held.sql")),
        Query::ApprovalInsert => SqlSource::Shared(include_str!("../sql/approval-insert.sql")),
        Query::ApprovalsOfType => SqlSource::Shared(include_str!("../sql/approvals-of-type.sql")),
        Query::ApproverListGet => SqlSource::Shared(include_str!("../sql/approver-list-get.sql")),
        Query::ApproverListInsert => {
            SqlSource::Shared(include_str!("../sql/approver-list-insert.sql"))
        }
        Query::ApproverListNewest => {
            SqlSource::Shared(include_str!("../sql/approver-list-newest.sql"))
        }
        Query::BindingsForAppend => {
            SqlSource::Shared(include_str!("../sql/bindings-for-append.sql"))
        }
        Query::ConformanceRecords => {
            SqlSource::Shared(include_str!("../sql/conformance-records.sql"))
        }
        Query::DecisionInsert => SqlSource::Shared(include_str!("../sql/decision-insert.sql")),
        Query::DecisionsFor => SqlSource::Twin {
            sqlite: include_str!("../sql/decisions-for.sql"),
            postgres: include_str!("../sql/postgres/queries/decisions-for.pgsql"),
        },
        Query::DefinitionAny => SqlSource::Shared(include_str!("../sql/definition-any.sql")),
        Query::DefinitionAuthor => SqlSource::Shared(include_str!("../sql/definition-author.sql")),
        Query::DefinitionFind => SqlSource::Twin {
            sqlite: include_str!("../sql/definition-find.sql"),
            postgres: include_str!("../sql/postgres/queries/definition-find.pgsql"),
        },
        Query::DefinitionFromProposal => {
            SqlSource::Shared(include_str!("../sql/definition-from-proposal.sql"))
        }
        Query::DefinitionGet => SqlSource::Shared(include_str!("../sql/definition-get.sql")),
        Query::DefinitionInsert => SqlSource::Shared(include_str!("../sql/definition-insert.sql")),
        Query::DefinitionVersions => {
            SqlSource::Shared(include_str!("../sql/definition-versions.sql"))
        }
        Query::NamespaceListGet => SqlSource::Shared(include_str!("../sql/namespace-list-get.sql")),
        Query::NamespaceListInsert => {
            SqlSource::Shared(include_str!("../sql/namespace-list-insert.sql"))
        }
        Query::NamespaceListNewest => {
            SqlSource::Shared(include_str!("../sql/namespace-list-newest.sql"))
        }
        Query::NextRecordSequence => {
            SqlSource::Shared(include_str!("../sql/next-record-sequence.sql"))
        }
        Query::OperationGet => SqlSource::Shared(include_str!("../sql/operation-get.sql")),
        Query::OperationHeaderRecords => {
            SqlSource::Shared(include_str!("../sql/operation-header-records.sql"))
        }
        Query::OperationInsert => SqlSource::Shared(include_str!("../sql/operation-insert.sql")),
        Query::OperationProposalGet => {
            SqlSource::Shared(include_str!("../sql/operation-proposal-get.sql"))
        }
        Query::OperationProposalInsert => {
            SqlSource::Shared(include_str!("../sql/operation-proposal-insert.sql"))
        }
        Query::OperationProposalsLaterSame => {
            SqlSource::Shared(include_str!("../sql/operation-proposals-later-same.sql"))
        }
        Query::OperationProposalsSame => {
            SqlSource::Shared(include_str!("../sql/operation-proposals-same.sql"))
        }
        Query::OperationsInNamespace => {
            SqlSource::Shared(include_str!("../sql/operations-in-namespace.sql"))
        }
        Query::OperationsOfType => SqlSource::Shared(include_str!("../sql/operations-of-type.sql")),
        Query::OperationsToList => SqlSource::Twin {
            sqlite: include_str!("../sql/operations-to-list.sql"),
            postgres: include_str!("../sql/postgres/queries/operations-to-list.pgsql"),
        },
        Query::OperationsToTrace => SqlSource::Twin {
            sqlite: include_str!("../sql/operations-to-trace.sql"),
            postgres: include_str!("../sql/postgres/queries/operations-to-trace.pgsql"),
        },
        Query::OperationsTypedTo => SqlSource::Twin {
            sqlite: include_str!("../sql/operations-typed-to.sql"),
            postgres: include_str!("../sql/postgres/queries/operations-typed-to.pgsql"),
        },
        Query::RecordActorInsert => {
            SqlSource::Shared(include_str!("../sql/record-actor-insert.sql"))
        }
        Query::RecordByKey => SqlSource::Shared(include_str!("../sql/record-by-key.sql")),
        Query::RecordImport => SqlSource::Shared(include_str!("../sql/record-import.sql")),
        Query::RecordInsert => SqlSource::Shared(include_str!("../sql/record-insert.sql")),
        Query::RecordTotals => SqlSource::Shared(include_str!("../sql/record-totals.sql")),
        Query::RecordsForOperation => {
            SqlSource::Shared(include_str!("../sql/records-for-operation.sql"))
        }
        Query::RecordsForOperations => SqlSource::Twin {
            sqlite: include_str!("../sql/records-for-operations.sql"),
            postgres: include_str!("../sql/postgres/queries/records-for-operations.pgsql"),
        },
        Query::ScoreboardInsert => SqlSource::Shared(include_str!("../sql/scoreboard-insert.sql")),
        Query::SourceOrderGet => SqlSource::Shared(include_str!("../sql/source-order-get.sql")),
        Query::SourceOrderInsert => {
            SqlSource::Shared(include_str!("../sql/source-order-insert.sql"))
        }
        Query::SourceOrderNewest => {
            SqlSource::Shared(include_str!("../sql/source-order-newest.sql"))
        }
        Query::TypingForOperation => {
            SqlSource::Shared(include_str!("../sql/typing-for-operation.sql"))
        }
    }
}

/// Select the SQL text for `query` under `dialect`.
///
/// For [`SqlDialect::Sqlite`], shared `{schema}.` templates are rendered with [`render_sql`] so
/// SQLite receives unqualified table names while twin queries return their original SQLite file
/// verbatim. For [`SqlDialect::Postgres`], the template retains `{schema}.` and `?N` for the
/// Postgres `SqlAccess` layer to render against the store's schema.
pub fn select(query: Query, dialect: SqlDialect) -> Cow<'static, str> {
    match (source(query), dialect) {
        (SqlSource::Shared(template), SqlDialect::Sqlite) => Cow::Owned(
            render_sql(template, SqlDialect::Sqlite, None)
                .expect("shared operation SQL must render for SQLite"),
        ),
        (SqlSource::Shared(template), SqlDialect::Postgres) => Cow::Borrowed(template),
        (SqlSource::Twin { sqlite, .. }, SqlDialect::Sqlite) => Cow::Borrowed(sqlite),
        (SqlSource::Twin { postgres, .. }, SqlDialect::Postgres) => Cow::Borrowed(postgres),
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
