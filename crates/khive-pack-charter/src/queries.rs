//! Dialect-aware SQL statement selection for the charter pack (ADR-228).
//!
//! Every runtime query executed by the charter pack is registered in [`Query`] and selected
//! through [`select`] in this module. Statements that share one text across SQLite and Postgres
//! use `{schema}.` table qualifiers and `?N` positional placeholders in `sql/<name>.sql`;
//! statements whose SQL dialects diverge keep their SQLite text byte-for-byte in `sql/<name>.sql`
//! and carry a Postgres twin under `sql/postgres/queries/<name>.pgsql`.

use std::borrow::Cow;

use khive_storage::{render_sql, SqlDialect, SqlStatement, SqlValue};

/// Every SQL statement executed by the charter pack at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Query {
    CommandGet,
    CommandInsert,
    DefinitionGet,
    DefinitionInsert,
    DefinitionLatest,
    DefinitionSourceForRun,
    DefinitionsList,
    EntriesForRun,
    EvidenceFind,
    EvidenceInsert,
    EvidenceNext,
    EvidenceRecent,
    EvidenceSince,
    GenerationTriggerFind,
    GenerationTriggerInsert,
    PhaseEnter,
    PhaseInsert,
    PhaseState,
    PhasesForRun,
    RunEnd,
    RunGet,
    RunInsert,
    RunOpenForCharter,
    RunSetPhase,
    RunsList,
    RunsOpenChildren,
    RunsOpenForSubject,
    SubjectGeneration,
    SubjectGet,
    SubjectInsert,
    TransitionPhase,
    TransitionRun,
    VocabulariesList,
    VocabularyInsert,
    Waiting,
}

impl Query {
    /// Complete ordered list of every runtime charter statement.
    pub const ALL: &'static [Self] = &[
        Self::CommandGet,
        Self::CommandInsert,
        Self::DefinitionGet,
        Self::DefinitionInsert,
        Self::DefinitionLatest,
        Self::DefinitionSourceForRun,
        Self::DefinitionsList,
        Self::EntriesForRun,
        Self::EvidenceFind,
        Self::EvidenceInsert,
        Self::EvidenceNext,
        Self::EvidenceRecent,
        Self::EvidenceSince,
        Self::GenerationTriggerFind,
        Self::GenerationTriggerInsert,
        Self::PhaseEnter,
        Self::PhaseInsert,
        Self::PhaseState,
        Self::PhasesForRun,
        Self::RunEnd,
        Self::RunGet,
        Self::RunInsert,
        Self::RunOpenForCharter,
        Self::RunSetPhase,
        Self::RunsList,
        Self::RunsOpenChildren,
        Self::RunsOpenForSubject,
        Self::SubjectGeneration,
        Self::SubjectGet,
        Self::SubjectInsert,
        Self::TransitionPhase,
        Self::TransitionRun,
        Self::VocabulariesList,
        Self::VocabularyInsert,
        Self::Waiting,
    ];

    /// Stable statement name matching the stem of `sql/<name>.sql`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::CommandGet => "command-get",
            Self::CommandInsert => "command-insert",
            Self::DefinitionGet => "definition-get",
            Self::DefinitionInsert => "definition-insert",
            Self::DefinitionLatest => "definition-latest",
            Self::DefinitionSourceForRun => "definition-source-for-run",
            Self::DefinitionsList => "definitions-list",
            Self::EntriesForRun => "entries-for-run",
            Self::EvidenceFind => "evidence-find",
            Self::EvidenceInsert => "evidence-insert",
            Self::EvidenceNext => "evidence-next",
            Self::EvidenceRecent => "evidence-recent",
            Self::EvidenceSince => "evidence-since",
            Self::GenerationTriggerFind => "generation-trigger-find",
            Self::GenerationTriggerInsert => "generation-trigger-insert",
            Self::PhaseEnter => "phase-enter",
            Self::PhaseInsert => "phase-insert",
            Self::PhaseState => "phase-state",
            Self::PhasesForRun => "phases-for-run",
            Self::RunEnd => "run-end",
            Self::RunGet => "run-get",
            Self::RunInsert => "run-insert",
            Self::RunOpenForCharter => "run-open-for-charter",
            Self::RunSetPhase => "run-set-phase",
            Self::RunsList => "runs-list",
            Self::RunsOpenChildren => "runs-open-children",
            Self::RunsOpenForSubject => "runs-open-for-subject",
            Self::SubjectGeneration => "subject-generation",
            Self::SubjectGet => "subject-get",
            Self::SubjectInsert => "subject-insert",
            Self::TransitionPhase => "transition-phase",
            Self::TransitionRun => "transition-run",
            Self::VocabulariesList => "vocabularies-list",
            Self::VocabularyInsert => "vocabulary-insert",
            Self::Waiting => "waiting",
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
        Query::CommandGet => SqlSource::Twin {
            sqlite: include_str!("../sql/command-get.sql"),
            postgres: include_str!("../sql/postgres/queries/command-get.pgsql"),
        },
        Query::CommandInsert => SqlSource::Shared(include_str!("../sql/command-insert.sql")),
        Query::DefinitionGet => SqlSource::Twin {
            sqlite: include_str!("../sql/definition-get.sql"),
            postgres: include_str!("../sql/postgres/queries/definition-get.pgsql"),
        },
        Query::DefinitionInsert => SqlSource::Shared(include_str!("../sql/definition-insert.sql")),
        Query::DefinitionLatest => SqlSource::Shared(include_str!("../sql/definition-latest.sql")),
        Query::DefinitionSourceForRun => {
            SqlSource::Shared(include_str!("../sql/definition-source-for-run.sql"))
        }
        Query::DefinitionsList => SqlSource::Twin {
            sqlite: include_str!("../sql/definitions-list.sql"),
            postgres: include_str!("../sql/postgres/queries/definitions-list.pgsql"),
        },
        Query::EntriesForRun => SqlSource::Shared(include_str!("../sql/entries-for-run.sql")),
        Query::EvidenceFind => SqlSource::Shared(include_str!("../sql/evidence-find.sql")),
        Query::EvidenceInsert => SqlSource::Shared(include_str!("../sql/evidence-insert.sql")),
        Query::EvidenceNext => SqlSource::Shared(include_str!("../sql/evidence-next.sql")),
        Query::EvidenceRecent => SqlSource::Shared(include_str!("../sql/evidence-recent.sql")),
        Query::EvidenceSince => SqlSource::Shared(include_str!("../sql/evidence-since.sql")),
        Query::GenerationTriggerFind => {
            SqlSource::Shared(include_str!("../sql/generation-trigger-find.sql"))
        }
        Query::GenerationTriggerInsert => {
            SqlSource::Shared(include_str!("../sql/generation-trigger-insert.sql"))
        }
        Query::PhaseEnter => SqlSource::Shared(include_str!("../sql/phase-enter.sql")),
        Query::PhaseInsert => SqlSource::Shared(include_str!("../sql/phase-insert.sql")),
        Query::PhaseState => SqlSource::Shared(include_str!("../sql/phase-state.sql")),
        Query::PhasesForRun => SqlSource::Shared(include_str!("../sql/phases-for-run.sql")),
        Query::RunEnd => SqlSource::Shared(include_str!("../sql/run-end.sql")),
        Query::RunGet => SqlSource::Shared(include_str!("../sql/run-get.sql")),
        Query::RunInsert => SqlSource::Shared(include_str!("../sql/run-insert.sql")),
        Query::RunOpenForCharter => {
            SqlSource::Shared(include_str!("../sql/run-open-for-charter.sql"))
        }
        Query::RunSetPhase => SqlSource::Shared(include_str!("../sql/run-set-phase.sql")),
        Query::RunsList => SqlSource::Twin {
            sqlite: include_str!("../sql/runs-list.sql"),
            postgres: include_str!("../sql/postgres/queries/runs-list.pgsql"),
        },
        Query::RunsOpenChildren => SqlSource::Shared(include_str!("../sql/runs-open-children.sql")),
        Query::RunsOpenForSubject => {
            SqlSource::Shared(include_str!("../sql/runs-open-for-subject.sql"))
        }
        Query::SubjectGeneration => {
            SqlSource::Shared(include_str!("../sql/subject-generation.sql"))
        }
        Query::SubjectGet => SqlSource::Twin {
            sqlite: include_str!("../sql/subject-get.sql"),
            postgres: include_str!("../sql/postgres/queries/subject-get.pgsql"),
        },
        Query::SubjectInsert => SqlSource::Shared(include_str!("../sql/subject-insert.sql")),
        Query::TransitionPhase => SqlSource::Shared(include_str!("../sql/transition-phase.sql")),
        Query::TransitionRun => SqlSource::Shared(include_str!("../sql/transition-run.sql")),
        Query::VocabulariesList => SqlSource::Twin {
            sqlite: include_str!("../sql/vocabularies-list.sql"),
            postgres: include_str!("../sql/postgres/queries/vocabularies-list.pgsql"),
        },
        Query::VocabularyInsert => SqlSource::Shared(include_str!("../sql/vocabulary-insert.sql")),
        Query::Waiting => SqlSource::Twin {
            sqlite: include_str!("../sql/waiting.sql"),
            postgres: include_str!("../sql/postgres/queries/waiting.pgsql"),
        },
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
                .expect("shared charter SQL must render for SQLite"),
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
