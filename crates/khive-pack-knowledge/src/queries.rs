//! Dialect-aware SQL statement selection for the knowledge pack (ADR-228).
//!
//! Every portable runtime query executed by the knowledge pack is registered in [`Query`]
//! (or [`DynamicQuery`] for variable-arity / dynamic-projection queries) and selected by
//! [`SqlDialect`] in this module. Statements that share one text across SQLite and Postgres
//! use `{schema}.` table qualifiers and `?N` positional placeholders in `sql/<name>.sql`;
//! statements whose SQL dialects diverge keep their SQLite text byte-for-byte in `sql/<name>.sql`
//! (or at their inline SQLite builder site) and carry a Postgres twin under
//! `sql/postgres/queries/<name>.pgsql`.

use std::borrow::Cow;
use std::sync::OnceLock;

use khive_storage::{
    render_sql, SqlDialect, SqlStatement, SqlValue, StorageCapability, StorageError,
};

/// Every static portable SQL statement executed by the knowledge pack at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Query {
    AtomContentUpdate,
    AtomCursorKey,
    AtomGetId,
    AtomGetSlug,
    AtomHardDelete,
    AtomInsert,
    AtomPropertiesUpdate,
    AtomResolveId,
    AtomResolveSlug,
    AtomSectionsDelete,
    AtomSlugProbe,
    AtomSoftDelete,
    AtomStats,
    ComposeAtomId,
    ComposeAtomPrefix,
    ComposeAtomSlug,
    ComposeDomainId,
    ComposeDomainPrefix,
    ComposeDomainSlug,
    DomainCount,
    DomainCursorKey,
    DomainGetId,
    DomainGetSlug,
    DomainHardDelete,
    DomainInsert,
    DomainMirrorUpsert,
    DomainSlugProbe,
    DomainSoftDelete,
    DomainUpdate,
    EvalLatest,
    EvalRunCount,
    EvalRunInsert,
    EventCount,
    Export,
    GetPrefix,
    ImportAtomTags,
    ImportExistingIdentities,
    IndexAtomAfter,
    IndexAtomBatch,
    IndexAtomPage,
    IndexAtomTarget,
    ResolverAtomIncludingDeleted,
    ResolverDomainIncludingDeleted,
    ResolverLiveAtom,
    ResolverLiveDomain,
    SearchCandidatePresence,
    SectionDispute,
    SectionEmbeddingUpdate,
    SectionHashProbe,
    SectionInsert,
    SectionMetadataUpdate,
    SectionsForAtom,
    SectionsInvalidateAtomRename,
    TargetAtomSlugProbe,
    TargetAtomTags,
    TargetDomainProbe,
}

impl Query {
    /// Complete ordered list of every static portable knowledge statement.
    pub const ALL: &'static [Self] = &[
        Self::AtomContentUpdate,
        Self::AtomCursorKey,
        Self::AtomGetId,
        Self::AtomGetSlug,
        Self::AtomHardDelete,
        Self::AtomInsert,
        Self::AtomPropertiesUpdate,
        Self::AtomResolveId,
        Self::AtomResolveSlug,
        Self::AtomSectionsDelete,
        Self::AtomSlugProbe,
        Self::AtomSoftDelete,
        Self::AtomStats,
        Self::ComposeAtomId,
        Self::ComposeAtomPrefix,
        Self::ComposeAtomSlug,
        Self::ComposeDomainId,
        Self::ComposeDomainPrefix,
        Self::ComposeDomainSlug,
        Self::DomainCount,
        Self::DomainCursorKey,
        Self::DomainGetId,
        Self::DomainGetSlug,
        Self::DomainHardDelete,
        Self::DomainInsert,
        Self::DomainMirrorUpsert,
        Self::DomainSlugProbe,
        Self::DomainSoftDelete,
        Self::DomainUpdate,
        Self::EvalLatest,
        Self::EvalRunCount,
        Self::EvalRunInsert,
        Self::EventCount,
        Self::Export,
        Self::GetPrefix,
        Self::ImportAtomTags,
        Self::ImportExistingIdentities,
        Self::IndexAtomAfter,
        Self::IndexAtomBatch,
        Self::IndexAtomPage,
        Self::IndexAtomTarget,
        Self::ResolverAtomIncludingDeleted,
        Self::ResolverDomainIncludingDeleted,
        Self::ResolverLiveAtom,
        Self::ResolverLiveDomain,
        Self::SearchCandidatePresence,
        Self::SectionDispute,
        Self::SectionEmbeddingUpdate,
        Self::SectionHashProbe,
        Self::SectionInsert,
        Self::SectionMetadataUpdate,
        Self::SectionsForAtom,
        Self::SectionsInvalidateAtomRename,
        Self::TargetAtomSlugProbe,
        Self::TargetAtomTags,
        Self::TargetDomainProbe,
    ];

    /// Stable statement name matching the stem of `sql/<name>.sql`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::AtomContentUpdate => "knowledge_atom_content_update",
            Self::AtomCursorKey => "knowledge_atom_cursor_key",
            Self::AtomGetId => "knowledge_atom_get_id",
            Self::AtomGetSlug => "knowledge_atom_get_slug",
            Self::AtomHardDelete => "knowledge_atom_hard_delete",
            Self::AtomInsert => "knowledge_atom_insert",
            Self::AtomPropertiesUpdate => "knowledge_atom_properties_update",
            Self::AtomResolveId => "knowledge_atom_resolve_id",
            Self::AtomResolveSlug => "knowledge_atom_resolve_slug",
            Self::AtomSectionsDelete => "knowledge_atom_sections_delete",
            Self::AtomSlugProbe => "knowledge_atom_slug_probe",
            Self::AtomSoftDelete => "knowledge_atom_soft_delete",
            Self::AtomStats => "knowledge_atom_stats",
            Self::ComposeAtomId => "knowledge_compose_atom_id",
            Self::ComposeAtomPrefix => "knowledge_compose_atom_prefix",
            Self::ComposeAtomSlug => "knowledge_compose_atom_slug",
            Self::ComposeDomainId => "knowledge_compose_domain_id",
            Self::ComposeDomainPrefix => "knowledge_compose_domain_prefix",
            Self::ComposeDomainSlug => "knowledge_compose_domain_slug",
            Self::DomainCount => "knowledge_domain_count",
            Self::DomainCursorKey => "knowledge_domain_cursor_key",
            Self::DomainGetId => "knowledge_domain_get_id",
            Self::DomainGetSlug => "knowledge_domain_get_slug",
            Self::DomainHardDelete => "knowledge_domain_hard_delete",
            Self::DomainInsert => "knowledge_domain_insert",
            Self::DomainMirrorUpsert => "knowledge_domain_mirror_upsert",
            Self::DomainSlugProbe => "knowledge_domain_slug_probe",
            Self::DomainSoftDelete => "knowledge_domain_soft_delete",
            Self::DomainUpdate => "knowledge_domain_update",
            Self::EvalLatest => "knowledge_eval_latest",
            Self::EvalRunCount => "knowledge_eval_run_count",
            Self::EvalRunInsert => "knowledge_eval_run_insert",
            Self::EventCount => "knowledge_event_count",
            Self::Export => "knowledge_export",
            Self::GetPrefix => "knowledge_get_prefix",
            Self::ImportAtomTags => "knowledge_import_atom_tags",
            Self::ImportExistingIdentities => "knowledge_import_existing_identities",
            Self::IndexAtomAfter => "knowledge_index_atom_after",
            Self::IndexAtomBatch => "knowledge_index_atom_batch",
            Self::IndexAtomPage => "knowledge_index_atom_page",
            Self::IndexAtomTarget => "knowledge_index_atom_target",
            Self::ResolverAtomIncludingDeleted => "knowledge_resolver_atom_including_deleted",
            Self::ResolverDomainIncludingDeleted => "knowledge_resolver_domain_including_deleted",
            Self::ResolverLiveAtom => "knowledge_resolver_live_atom",
            Self::ResolverLiveDomain => "knowledge_resolver_live_domain",
            Self::SearchCandidatePresence => "knowledge_search_candidate_presence",
            Self::SectionDispute => "knowledge_section_dispute",
            Self::SectionEmbeddingUpdate => "knowledge_section_embedding_update",
            Self::SectionHashProbe => "knowledge_section_hash_probe",
            Self::SectionInsert => "knowledge_section_insert",
            Self::SectionMetadataUpdate => "knowledge_section_metadata_update",
            Self::SectionsForAtom => "knowledge_sections_for_atom",
            Self::SectionsInvalidateAtomRename => "knowledge_sections_invalidate_atom_rename",
            Self::TargetAtomSlugProbe => "knowledge_target_atom_slug_probe",
            Self::TargetAtomTags => "knowledge_target_atom_tags",
            Self::TargetDomainProbe => "knowledge_target_domain_probe",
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
        Query::AtomContentUpdate => {
            SqlSource::Shared(include_str!("../sql/knowledge_atom_content_update.sql"))
        }
        Query::AtomCursorKey => SqlSource::Twin {
            sqlite: include_str!("../sql/knowledge_atom_cursor_key.sql"),
            postgres: include_str!("../sql/postgres/queries/knowledge_atom_cursor_key.pgsql"),
        },
        Query::AtomGetId => SqlSource::Shared(include_str!("../sql/knowledge_atom_get_id.sql")),
        Query::AtomGetSlug => SqlSource::Shared(include_str!("../sql/knowledge_atom_get_slug.sql")),
        Query::AtomHardDelete => {
            SqlSource::Shared(include_str!("../sql/knowledge_atom_hard_delete.sql"))
        }
        Query::AtomInsert => SqlSource::Shared(include_str!("../sql/knowledge_atom_insert.sql")),
        Query::AtomPropertiesUpdate => {
            SqlSource::Shared(include_str!("../sql/knowledge_atom_properties_update.sql"))
        }
        Query::AtomResolveId => {
            SqlSource::Shared(include_str!("../sql/knowledge_atom_resolve_id.sql"))
        }
        Query::AtomResolveSlug => {
            SqlSource::Shared(include_str!("../sql/knowledge_atom_resolve_slug.sql"))
        }
        Query::AtomSectionsDelete => {
            SqlSource::Shared(include_str!("../sql/knowledge_atom_sections_delete.sql"))
        }
        Query::AtomSlugProbe => {
            SqlSource::Shared(include_str!("../sql/knowledge_atom_slug_probe.sql"))
        }
        Query::AtomSoftDelete => {
            SqlSource::Shared(include_str!("../sql/knowledge_atom_soft_delete.sql"))
        }
        Query::AtomStats => SqlSource::Twin {
            sqlite: include_str!("../sql/knowledge_atom_stats.sql"),
            postgres: include_str!("../sql/postgres/queries/knowledge_atom_stats.pgsql"),
        },
        Query::ComposeAtomId => {
            SqlSource::Shared(include_str!("../sql/knowledge_compose_atom_id.sql"))
        }
        Query::ComposeAtomPrefix => {
            SqlSource::Shared(include_str!("../sql/knowledge_compose_atom_prefix.sql"))
        }
        Query::ComposeAtomSlug => {
            SqlSource::Shared(include_str!("../sql/knowledge_compose_atom_slug.sql"))
        }
        Query::ComposeDomainId => {
            SqlSource::Shared(include_str!("../sql/knowledge_compose_domain_id.sql"))
        }
        Query::ComposeDomainPrefix => {
            SqlSource::Shared(include_str!("../sql/knowledge_compose_domain_prefix.sql"))
        }
        Query::ComposeDomainSlug => {
            SqlSource::Shared(include_str!("../sql/knowledge_compose_domain_slug.sql"))
        }
        Query::DomainCount => SqlSource::Shared(include_str!("../sql/knowledge_domain_count.sql")),
        Query::DomainCursorKey => {
            SqlSource::Shared(include_str!("../sql/knowledge_domain_cursor_key.sql"))
        }
        Query::DomainGetId => SqlSource::Shared(include_str!("../sql/knowledge_domain_get_id.sql")),
        Query::DomainGetSlug => {
            SqlSource::Shared(include_str!("../sql/knowledge_domain_get_slug.sql"))
        }
        Query::DomainHardDelete => {
            SqlSource::Shared(include_str!("../sql/knowledge_domain_hard_delete.sql"))
        }
        Query::DomainInsert => {
            SqlSource::Shared(include_str!("../sql/knowledge_domain_insert.sql"))
        }
        Query::DomainMirrorUpsert => {
            SqlSource::Shared(include_str!("../sql/knowledge_domain_mirror_upsert.sql"))
        }
        Query::DomainSlugProbe => {
            SqlSource::Shared(include_str!("../sql/knowledge_domain_slug_probe.sql"))
        }
        Query::DomainSoftDelete => {
            SqlSource::Shared(include_str!("../sql/knowledge_domain_soft_delete.sql"))
        }
        Query::DomainUpdate => {
            SqlSource::Shared(include_str!("../sql/knowledge_domain_update.sql"))
        }
        Query::EvalLatest => SqlSource::Twin {
            sqlite: include_str!("../sql/knowledge_eval_latest.sql"),
            postgres: include_str!("../sql/postgres/queries/knowledge_eval_latest.pgsql"),
        },
        Query::EvalRunCount => {
            SqlSource::Shared(include_str!("../sql/knowledge_eval_run_count.sql"))
        }
        Query::EvalRunInsert => {
            SqlSource::Shared(include_str!("../sql/knowledge_eval_run_insert.sql"))
        }
        Query::EventCount => SqlSource::Shared(include_str!("../sql/knowledge_event_count.sql")),
        Query::Export => SqlSource::Twin {
            sqlite: include_str!("../sql/knowledge_export.sql"),
            postgres: include_str!("../sql/postgres/queries/knowledge_export.pgsql"),
        },
        Query::GetPrefix => SqlSource::Shared(include_str!("../sql/knowledge_get_prefix.sql")),
        Query::ImportAtomTags => {
            SqlSource::Shared(include_str!("../sql/knowledge_import_atom_tags.sql"))
        }
        Query::ImportExistingIdentities => SqlSource::Shared(include_str!(
            "../sql/knowledge_import_existing_identities.sql"
        )),
        Query::IndexAtomAfter => {
            SqlSource::Shared(include_str!("../sql/knowledge_index_atom_after.sql"))
        }
        Query::IndexAtomBatch => SqlSource::Twin {
            sqlite: include_str!("../sql/knowledge_index_atom_batch.sql"),
            postgres: include_str!("../sql/postgres/queries/knowledge_index_atom_batch.pgsql"),
        },
        Query::IndexAtomPage => {
            SqlSource::Shared(include_str!("../sql/knowledge_index_atom_page.sql"))
        }
        Query::IndexAtomTarget => {
            SqlSource::Shared(include_str!("../sql/knowledge_index_atom_target.sql"))
        }
        Query::ResolverAtomIncludingDeleted => SqlSource::Shared(include_str!(
            "../sql/knowledge_resolver_atom_including_deleted.sql"
        )),
        Query::ResolverDomainIncludingDeleted => SqlSource::Shared(include_str!(
            "../sql/knowledge_resolver_domain_including_deleted.sql"
        )),
        Query::ResolverLiveAtom => {
            SqlSource::Shared(include_str!("../sql/knowledge_resolver_live_atom.sql"))
        }
        Query::ResolverLiveDomain => {
            SqlSource::Shared(include_str!("../sql/knowledge_resolver_live_domain.sql"))
        }
        Query::SearchCandidatePresence => SqlSource::Twin {
            sqlite: include_str!("../sql/knowledge_search_candidate_presence.sql"),
            postgres: include_str!(
                "../sql/postgres/queries/knowledge_search_candidate_presence.pgsql"
            ),
        },
        Query::SectionDispute => {
            SqlSource::Shared(include_str!("../sql/knowledge_section_dispute.sql"))
        }
        Query::SectionEmbeddingUpdate => SqlSource::Shared(include_str!(
            "../sql/knowledge_section_embedding_update.sql"
        )),
        Query::SectionHashProbe => {
            SqlSource::Shared(include_str!("../sql/knowledge_section_hash_probe.sql"))
        }
        Query::SectionInsert => {
            SqlSource::Shared(include_str!("../sql/knowledge_section_insert.sql"))
        }
        Query::SectionMetadataUpdate => {
            SqlSource::Shared(include_str!("../sql/knowledge_section_metadata_update.sql"))
        }
        Query::SectionsForAtom => {
            SqlSource::Shared(include_str!("../sql/knowledge_sections_for_atom.sql"))
        }
        Query::SectionsInvalidateAtomRename => SqlSource::Shared(include_str!(
            "../sql/knowledge_sections_invalidate_atom_rename.sql"
        )),
        Query::TargetAtomSlugProbe => {
            SqlSource::Shared(include_str!("../sql/knowledge_target_atom_slug_probe.sql"))
        }
        Query::TargetAtomTags => {
            SqlSource::Shared(include_str!("../sql/knowledge_target_atom_tags.sql"))
        }
        Query::TargetDomainProbe => {
            SqlSource::Shared(include_str!("../sql/knowledge_target_domain_probe.sql"))
        }
    }
}

/// Select the SQL text for `query` under `dialect`.
///
/// For [`SqlDialect::Sqlite`], shared `{schema}.` templates are rendered with [`render_sql`] so
/// SQLite receives unqualified table names while twin queries return their original SQLite file
/// verbatim. Trailing ASCII whitespace is trimmed to match `khive_runtime::sql!`.
/// For [`SqlDialect::Postgres`], the template retains `{schema}.` and `?N` for the
/// Postgres `SqlAccess` layer to render against the store's schema.
pub fn select(query: Query, dialect: SqlDialect) -> Cow<'static, str> {
    match (source(query), dialect) {
        (SqlSource::Shared(template), SqlDialect::Sqlite) => {
            // Only SQLite renders without a store-specific schema. Bound the cache by the catalog.
            static SQLITE: [OnceLock<String>; Query::ALL.len()] =
                [const { OnceLock::new() }; Query::ALL.len()];
            Cow::Borrowed(SQLITE[query as usize].get_or_init(|| {
                render_sql(template.trim_ascii_end(), SqlDialect::Sqlite, None)
                    .expect("shared knowledge SQL must render for SQLite")
            }))
        }
        (SqlSource::Shared(template), SqlDialect::Postgres) => {
            Cow::Borrowed(template.trim_ascii_end())
        }
        (SqlSource::Twin { sqlite, .. }, SqlDialect::Sqlite) => {
            Cow::Borrowed(sqlite.trim_ascii_end())
        }
        (SqlSource::Twin { postgres, .. }, SqlDialect::Postgres) => {
            Cow::Borrowed(postgres.trim_ascii_end())
        }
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

/// Build a labelled [`SqlStatement`] for `query` under `dialect`.
pub fn statement_labelled(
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

/// Every dynamic / template-assembled query with a Postgres twin under `sql/postgres/queries/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DynamicQuery {
    AdjudicateDisputeCount,
    AdjudicateStatus,
    AtomBodyLines,
    AtomCount,
    AtomCursorPage,
    AtomOffsetList,
    ChallengeDisputeCount,
    ComposeAtomWindow,
    ComposeSectionWindow,
    DeleteAtomUpdate,
    DeleteKeyMatch,
    DomainCursorPage,
    DomainMemberSizes,
    DomainOffsetList,
    FeedbackTarget,
    HydrateAtoms,
    HydrateDomains,
    RefusalTarget,
    ResolveSectionStatus,
    SectionEmbedCount,
    SectionEmbedPage,
}

impl DynamicQuery {
    /// Complete ordered list of every dynamic Postgres query template.
    pub const ALL: &'static [Self] = &[
        Self::AdjudicateDisputeCount,
        Self::AdjudicateStatus,
        Self::AtomBodyLines,
        Self::AtomCount,
        Self::AtomCursorPage,
        Self::AtomOffsetList,
        Self::ChallengeDisputeCount,
        Self::ComposeAtomWindow,
        Self::ComposeSectionWindow,
        Self::DeleteAtomUpdate,
        Self::DeleteKeyMatch,
        Self::DomainCursorPage,
        Self::DomainMemberSizes,
        Self::DomainOffsetList,
        Self::FeedbackTarget,
        Self::HydrateAtoms,
        Self::HydrateDomains,
        Self::RefusalTarget,
        Self::ResolveSectionStatus,
        Self::SectionEmbedCount,
        Self::SectionEmbedPage,
    ];

    /// Stable name matching `sql/postgres/queries/<name>.pgsql`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::AdjudicateDisputeCount => "knowledge_adjudicate_dispute_count",
            Self::AdjudicateStatus => "knowledge_adjudicate_status",
            Self::AtomBodyLines => "knowledge_atom_body_lines",
            Self::AtomCount => "knowledge_atom_count",
            Self::AtomCursorPage => "knowledge_atom_cursor_page",
            Self::AtomOffsetList => "knowledge_atom_offset_list",
            Self::ChallengeDisputeCount => "knowledge_challenge_dispute_count",
            Self::ComposeAtomWindow => "knowledge_compose_atom_window",
            Self::ComposeSectionWindow => "knowledge_compose_section_window",
            Self::DeleteAtomUpdate => "knowledge_delete_atom_update",
            Self::DeleteKeyMatch => "knowledge_delete_key_match",
            Self::DomainCursorPage => "knowledge_domain_cursor_page",
            Self::DomainMemberSizes => "knowledge_domain_member_sizes",
            Self::DomainOffsetList => "knowledge_domain_offset_list",
            Self::FeedbackTarget => "knowledge_feedback_target",
            Self::HydrateAtoms => "knowledge_hydrate_atoms",
            Self::HydrateDomains => "knowledge_hydrate_domains",
            Self::RefusalTarget => "knowledge_refusal_target",
            Self::ResolveSectionStatus => "knowledge_resolve_section_status",
            Self::SectionEmbedCount => "knowledge_section_embed_count",
            Self::SectionEmbedPage => "knowledge_section_embed_page",
        }
    }

    /// Raw Postgres template text containing `{schema}.` and `/* ... */` expansion markers.
    pub const fn postgres_template(self) -> &'static str {
        match self {
            Self::AdjudicateDisputeCount => {
                include_str!("../sql/postgres/queries/knowledge_adjudicate_dispute_count.pgsql")
            }
            Self::AdjudicateStatus => {
                include_str!("../sql/postgres/queries/knowledge_adjudicate_status.pgsql")
            }
            Self::AtomBodyLines => {
                include_str!("../sql/postgres/queries/knowledge_atom_body_lines.pgsql")
            }
            Self::AtomCount => include_str!("../sql/postgres/queries/knowledge_atom_count.pgsql"),
            Self::AtomCursorPage => {
                include_str!("../sql/postgres/queries/knowledge_atom_cursor_page.pgsql")
            }
            Self::AtomOffsetList => {
                include_str!("../sql/postgres/queries/knowledge_atom_offset_list.pgsql")
            }
            Self::ChallengeDisputeCount => {
                include_str!("../sql/postgres/queries/knowledge_challenge_dispute_count.pgsql")
            }
            Self::ComposeAtomWindow => {
                include_str!("../sql/postgres/queries/knowledge_compose_atom_window.pgsql")
            }
            Self::ComposeSectionWindow => {
                include_str!("../sql/postgres/queries/knowledge_compose_section_window.pgsql")
            }
            Self::DeleteAtomUpdate => {
                include_str!("../sql/postgres/queries/knowledge_delete_atom_update.pgsql")
            }
            Self::DeleteKeyMatch => {
                include_str!("../sql/postgres/queries/knowledge_delete_key_match.pgsql")
            }
            Self::DomainCursorPage => {
                include_str!("../sql/postgres/queries/knowledge_domain_cursor_page.pgsql")
            }
            Self::DomainMemberSizes => {
                include_str!("../sql/postgres/queries/knowledge_domain_member_sizes.pgsql")
            }
            Self::DomainOffsetList => {
                include_str!("../sql/postgres/queries/knowledge_domain_offset_list.pgsql")
            }
            Self::FeedbackTarget => {
                include_str!("../sql/postgres/queries/knowledge_feedback_target.pgsql")
            }
            Self::HydrateAtoms => {
                include_str!("../sql/postgres/queries/knowledge_hydrate_atoms.pgsql")
            }
            Self::HydrateDomains => {
                include_str!("../sql/postgres/queries/knowledge_hydrate_domains.pgsql")
            }
            Self::RefusalTarget => {
                include_str!("../sql/postgres/queries/knowledge_refusal_target.pgsql")
            }
            Self::ResolveSectionStatus => {
                include_str!("../sql/postgres/queries/knowledge_resolve_section_status.pgsql")
            }
            Self::SectionEmbedCount => {
                include_str!("../sql/postgres/queries/knowledge_section_embed_count.pgsql")
            }
            Self::SectionEmbedPage => {
                include_str!("../sql/postgres/queries/knowledge_section_embed_page.pgsql")
            }
        }
    }
}

/// Select between a SQLite inline SQL builder and its Postgres template expansion.
#[inline]
pub(crate) fn select_dynamic(
    dialect: SqlDialect,
    sqlite: impl FnOnce() -> String,
    postgres: impl FnOnce() -> String,
) -> String {
    match dialect {
        SqlDialect::Sqlite => sqlite(),
        SqlDialect::Postgres => postgres(),
    }
}

pub(crate) fn feedback_target_sql(
    dialect: SqlDialect,
    table: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::FeedbackTarget
            .postgres_template()
            .replace("/* table */", table)
    })
}

pub(crate) fn domain_offset_list_sql(
    dialect: SqlDialect,
    columns: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::DomainOffsetList
            .postgres_template()
            .replace("/* columns */", columns)
    })
}

pub(crate) fn atom_offset_list_sql(
    dialect: SqlDialect,
    columns: &str,
    status_clause: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::AtomOffsetList
            .postgres_template()
            .replace("/* columns */", columns)
            .replace("/* status_clause */", status_clause)
    })
}

pub(crate) fn atom_count_sql(
    dialect: SqlDialect,
    status_clause: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::AtomCount
            .postgres_template()
            .replace("/* status_clause */", status_clause)
    })
}

pub(crate) fn cursor_page_sql(
    dialect: SqlDialect,
    table: &str,
    columns: &str,
    subsequent: bool,
    status_clause: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        let template = if table == "knowledge_atoms" {
            DynamicQuery::AtomCursorPage.postgres_template()
        } else {
            DynamicQuery::DomainCursorPage.postgres_template()
        };
        let (seek, limit) = if subsequent {
            (
                " AND (created_at > ?2 OR (created_at = ?2 AND id > ?3))",
                "?4",
            )
        } else {
            ("", "?2")
        };
        template
            .replace("/* columns */", columns)
            .replace("/* seek */", seek)
            .replace("/* status_clause */", status_clause)
            .replace("/* limit */", limit)
    })
}

pub(crate) fn delete_key_match_sql(
    dialect: SqlDialect,
    table: &str,
    columns: &str,
    key_column: &str,
    placeholders: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::DeleteKeyMatch
            .postgres_template()
            .replace("/* columns */", columns)
            .replace("/* table */", table)
            .replace("/* column */", key_column)
            .replace("/* placeholders */", placeholders)
    })
}

pub(crate) fn delete_atom_update_sql(
    dialect: SqlDialect,
    placeholders: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::DeleteAtomUpdate
            .postgres_template()
            .replace("/* placeholders */", placeholders)
    })
}

pub(crate) fn refusal_target_sql(
    dialect: SqlDialect,
    predicate: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::RefusalTarget
            .postgres_template()
            .replace("/* predicate */", predicate)
    })
}

pub(crate) fn compose_section_window_sql(
    dialect: SqlDialect,
    placeholders: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::ComposeSectionWindow
            .postgres_template()
            .replace("/* placeholders */", placeholders)
    })
}

pub(crate) fn compose_atom_window_sql(
    dialect: SqlDialect,
    pg_values: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::ComposeAtomWindow
            .postgres_template()
            .replace("/* values */", pg_values)
    })
}

pub(crate) fn domain_member_sizes_sql(
    dialect: SqlDialect,
    placeholders: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::DomainMemberSizes
            .postgres_template()
            .replace("/* placeholders */", placeholders)
    })
}

pub(crate) fn atom_body_lines_sql(
    dialect: SqlDialect,
    placeholders: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::AtomBodyLines
            .postgres_template()
            .replace("/* placeholders */", placeholders)
    })
}

pub(crate) fn hydrate_atoms_sql(
    dialect: SqlDialect,
    placeholders: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::HydrateAtoms
            .postgres_template()
            .replace("/* placeholders */", placeholders)
    })
}

pub(crate) fn hydrate_domains_sql(
    dialect: SqlDialect,
    placeholders: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::HydrateDomains
            .postgres_template()
            .replace("/* placeholders */", placeholders)
    })
}

pub(crate) fn challenge_dispute_count_sql(
    dialect: SqlDialect,
    affected: u64,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::ChallengeDisputeCount
            .postgres_template()
            .replace("/* affected */", &affected.to_string())
    })
}

pub(crate) fn resolve_section_status_sql(
    dialect: SqlDialect,
    status_filter: &str,
    has_hash: bool,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        let hash_filter = if has_hash {
            " AND content_hash = ?3"
        } else {
            ""
        };
        DynamicQuery::ResolveSectionStatus
            .postgres_template()
            .replace("/* status_filter */", status_filter)
            .replace("/* hash_filter */", hash_filter)
    })
}

pub(crate) fn adjudicate_status_sql(
    dialect: SqlDialect,
    new_status: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::AdjudicateStatus
            .postgres_template()
            .replace("/* new_status */", new_status)
    })
}

pub(crate) fn adjudicate_dispute_count_sql(
    dialect: SqlDialect,
    affected: u64,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::AdjudicateDisputeCount
            .postgres_template()
            .replace("/* affected */", &affected.to_string())
    })
}

pub(crate) fn section_embed_count_sql(
    dialect: SqlDialect,
    atom_filter: &str,
    null_filter: &str,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::SectionEmbedCount
            .postgres_template()
            .replace("/* atom_filter */", atom_filter)
            .replace("/* null_filter */", null_filter)
    })
}

pub(crate) fn section_embed_page_sql(
    dialect: SqlDialect,
    atom_clause: &str,
    null_filter: &str,
    keyset_clause: &str,
    limit_pos: usize,
    sqlite: impl FnOnce() -> String,
) -> String {
    select_dynamic(dialect, sqlite, || {
        DynamicQuery::SectionEmbedPage
            .postgres_template()
            .replace("/* atom_clause */", atom_clause)
            .replace("/* null_filter */", null_filter)
            .replace("/* keyset_clause */", keyset_clause)
            .replace("/* limit_pos */", &limit_pos.to_string())
    })
}

/// Build a sample Postgres statement for `query` with valid marker expansions so live tests can
/// prepare and plan every dynamic template on a live Postgres server.
pub fn sample_postgres_sql(query: DynamicQuery) -> String {
    match query {
        DynamicQuery::AdjudicateDisputeCount => {
            adjudicate_dispute_count_sql(SqlDialect::Postgres, 1, String::new)
        }
        DynamicQuery::AdjudicateStatus => {
            adjudicate_status_sql(SqlDialect::Postgres, "verified", String::new)
        }
        DynamicQuery::AtomBodyLines => atom_body_lines_sql(SqlDialect::Postgres, "?2", String::new),
        DynamicQuery::AtomCount => {
            atom_count_sql(SqlDialect::Postgres, " AND status = ?2", String::new)
        }
        DynamicQuery::AtomCursorPage => cursor_page_sql(
            SqlDialect::Postgres,
            "knowledge_atoms",
            "id, slug, created_at",
            true,
            " AND status = ?5",
            String::new,
        ),
        DynamicQuery::AtomOffsetList => atom_offset_list_sql(
            SqlDialect::Postgres,
            "id, slug, created_at",
            " AND status = ?4",
            String::new,
        ),
        DynamicQuery::ChallengeDisputeCount => {
            challenge_dispute_count_sql(SqlDialect::Postgres, 1, String::new)
        }
        DynamicQuery::ComposeAtomWindow => compose_atom_window_sql(
            SqlDialect::Postgres,
            "(0, ?2::text, 0, ?3::text)",
            String::new,
        ),
        DynamicQuery::ComposeSectionWindow => {
            compose_section_window_sql(SqlDialect::Postgres, "?2", String::new)
        }
        DynamicQuery::DeleteAtomUpdate => {
            delete_atom_update_sql(SqlDialect::Postgres, "?3", String::new)
        }
        DynamicQuery::DeleteKeyMatch => delete_key_match_sql(
            SqlDialect::Postgres,
            "knowledge_atoms",
            "id, slug, tags",
            "id",
            "?2",
            String::new,
        ),
        DynamicQuery::DomainCursorPage => cursor_page_sql(
            SqlDialect::Postgres,
            "knowledge_domains",
            "id, slug, created_at",
            true,
            "",
            String::new,
        ),
        DynamicQuery::DomainMemberSizes => {
            domain_member_sizes_sql(SqlDialect::Postgres, "?2", String::new)
        }
        DynamicQuery::DomainOffsetList => {
            domain_offset_list_sql(SqlDialect::Postgres, "id, slug, created_at", String::new)
        }
        DynamicQuery::FeedbackTarget => {
            feedback_target_sql(SqlDialect::Postgres, "knowledge_atoms", String::new)
        }
        DynamicQuery::HydrateAtoms => hydrate_atoms_sql(SqlDialect::Postgres, "?2", String::new),
        DynamicQuery::HydrateDomains => {
            hydrate_domains_sql(SqlDialect::Postgres, "?2", String::new)
        }
        DynamicQuery::RefusalTarget => refusal_target_sql(
            SqlDialect::Postgres,
            "a.namespace = ?1 AND a.slug = ?2",
            String::new,
        ),
        DynamicQuery::ResolveSectionStatus => resolve_section_status_sql(
            SqlDialect::Postgres,
            "status NOT IN ('disputed','deprecated')",
            true,
            String::new,
        ),
        DynamicQuery::SectionEmbedCount => section_embed_count_sql(
            SqlDialect::Postgres,
            " AND s.atom_id = ?2",
            " AND s.embedding IS NULL",
            String::new,
        ),
        DynamicQuery::SectionEmbedPage => section_embed_page_sql(
            SqlDialect::Postgres,
            " AND s.atom_id = ?2",
            " AND s.embedding IS NULL",
            " AND s.id > ?3",
            4,
            String::new,
        ),
    }
}

/// Refuse a SQLite-only operation (FTS5 shadow tables, sqlite-vec tables, or ANN write logs)
/// when running against a Postgres store.
pub(crate) fn refuse_unsupported_on_postgres(
    dialect: SqlDialect,
    operation: &'static str,
    message: &'static str,
) -> Result<(), StorageError> {
    if dialect == SqlDialect::Postgres {
        return Err(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: operation.into(),
            message: message.into(),
        });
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
            if let SqlSource::Shared(template) = source(query) {
                let expected =
                    render_sql(template.trim_ascii_end(), SqlDialect::Sqlite, None).unwrap();
                assert_eq!(sqlite, expected, "{query:?}");
                let again = select_by_name(query.name(), SqlDialect::Sqlite).unwrap();
                assert!(matches!(sqlite, Cow::Borrowed(_)), "{query:?}");
                assert!(std::ptr::eq(&*sqlite, &*again), "{query:?}");
                assert_eq!(
                    select(query, SqlDialect::Postgres),
                    template.trim_ascii_end()
                );
            }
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

    #[test]
    fn every_dynamic_postgres_template_renders_cleanly() {
        let mut names = BTreeSet::new();
        for &query in DynamicQuery::ALL {
            assert!(
                names.insert(query.name()),
                "duplicate dynamic query name {}",
                query.name()
            );
            let sample = sample_postgres_sql(query);
            assert!(
                sample.contains("{schema}."),
                "dynamic Postgres template {} is missing {{schema}}. qualifier",
                query.name()
            );
            assert!(
                !sample.contains("/*"),
                "dynamic Postgres sample {} left an unexpanded marker: {sample}",
                query.name()
            );
            let rendered =
                render_sql(&sample, SqlDialect::Postgres, Some("s")).unwrap_or_else(|err| {
                    panic!(
                        "dynamic Postgres template {} failed to render: {err}",
                        query.name()
                    )
                });
            assert!(rendered.contains("\"s\"."));
            assert!(!rendered.contains("{schema}"));
        }
    }
}
