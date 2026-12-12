//! Dialect-aware SQL statement selection for the memory pack (ADR-228).
//!
//! Every runtime query executed by the memory pack against tables present on both backends is
//! registered in [`Query`] and selected through [`select`] in this module. Statements that share
//! one text across SQLite and Postgres use `{schema}.` table qualifiers and `?N` positional
//! placeholders in `sql/<name>.sql`; statements whose SQL dialects diverge keep their SQLite text
//! byte-for-byte in `sql/<name>.sql` and carry a Postgres twin under
//! `sql/postgres/queries/<name>.pgsql`.

use std::borrow::Cow;

use khive_storage::{render_sql, SqlDialect, SqlStatement, SqlValue};

/// Every cross-backend SQL statement executed by the memory pack at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Query {
    FtsGuardLiveEntitiesCount,
    FtsGuardLiveNotesCount,
    MemoryAnnEpochCreate,
    MemoryAnnEpochIncrement,
    MemoryAnnEpochSelect,
    PruneCandidatesBasic,
    PruneCandidatesEffective,
}

impl Query {
    /// Complete ordered list of every cross-backend runtime memory statement.
    pub const ALL: &'static [Self] = &[
        Self::FtsGuardLiveEntitiesCount,
        Self::FtsGuardLiveNotesCount,
        Self::MemoryAnnEpochCreate,
        Self::MemoryAnnEpochIncrement,
        Self::MemoryAnnEpochSelect,
        Self::PruneCandidatesBasic,
        Self::PruneCandidatesEffective,
    ];

    /// Stable statement name matching the stem of `sql/<name>.sql`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::FtsGuardLiveEntitiesCount => "fts_guard_live_entities_count",
            Self::FtsGuardLiveNotesCount => "fts_guard_live_notes_count",
            Self::MemoryAnnEpochCreate => "memory_ann_epoch_create",
            Self::MemoryAnnEpochIncrement => "memory_ann_epoch_increment",
            Self::MemoryAnnEpochSelect => "memory_ann_epoch_select",
            Self::PruneCandidatesBasic => "prune_candidates_basic",
            Self::PruneCandidatesEffective => "prune_candidates_effective",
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
        Query::FtsGuardLiveEntitiesCount => {
            SqlSource::Shared(include_str!("../sql/fts_guard_live_entities_count.sql"))
        }
        Query::FtsGuardLiveNotesCount => {
            SqlSource::Shared(include_str!("../sql/fts_guard_live_notes_count.sql"))
        }
        Query::MemoryAnnEpochCreate => SqlSource::Twin {
            sqlite: include_str!("../sql/memory_ann_epoch_create.sql"),
            postgres: include_str!("../sql/postgres/queries/memory_ann_epoch_create.pgsql"),
        },
        Query::MemoryAnnEpochIncrement => {
            SqlSource::Shared(include_str!("../sql/memory_ann_epoch_increment.sql"))
        }
        Query::MemoryAnnEpochSelect => {
            SqlSource::Shared(include_str!("../sql/memory_ann_epoch_select.sql"))
        }
        Query::PruneCandidatesBasic => {
            SqlSource::Shared(include_str!("../sql/prune_candidates_basic.sql"))
        }
        Query::PruneCandidatesEffective => {
            SqlSource::Shared(include_str!("../sql/prune_candidates_effective.sql"))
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
                .expect("shared memory SQL must render for SQLite"),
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
