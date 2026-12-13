//! Dialect-aware SQL statement selection for the comm pack (ADR-228).
//!
//! Every runtime query executed by the comm pack is registered in [`Query`] and selected
//! through [`select`] in this module. Statements that share one text across SQLite and Postgres
//! use `{schema}.` table qualifiers and `?N` positional placeholders in `sql/<name>.sql`;
//! statements whose SQL dialects diverge keep their SQLite text byte-for-byte in `sql/<name>.sql`
//! and carry a Postgres twin under `sql/postgres/queries/<name>.pgsql`.

use std::borrow::Cow;
use std::sync::OnceLock;

use khive_storage::{render_sql, SqlDialect, SqlStatement, SqlValue};

/// Every SQL statement executed by the comm pack at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Query {
    ChannelCursorSelect,
    ChannelCursorUpsert,
    ChannelTopicInsert,
    ChannelTopicSchemaPresent,
    ChannelTopicSelectBySlug,
    ChannelTopicSelectByThread,
    CommExternalOutboundEmailRecipientsSince,
    CommMaintenanceInsert,
    CommMaintenanceSelect,
    CommSuppressionInboundList,
    CommSuppressionInsert,
    CommSuppressionList,
    CommSuppressionMirrorSelect,
    CommSuppressionMirrorUpsert,
    CommSuppressionOutboundList,
    CommSuppressionRemoveDelete,
    CommSuppressionRemoveSelect,
    NotesSeqHighWaterSelect,
    ProbeMessagesSelect,
    QuarantineCountsSelect,
    QuarantineReaddressPage,
    QuarantineReaddressUpdate,
    TopicAdvance,
    TopicInsert,
    TopicMemberAck,
    TopicMemberInsert,
    TopicMemberLeave,
    TopicMemberPosted,
    TopicMembersSelect,
    TopicRevise,
    TopicSchemaPresent,
    TopicSeenOnMark,
    TopicSelectById,
    TopicSelectBySlug,
    TopicSweepMemberships,
    TopicTablePresent,
}

impl Query {
    /// Complete ordered list of every runtime comm statement.
    pub const ALL: &'static [Self] = &[
        Self::ChannelCursorSelect,
        Self::ChannelCursorUpsert,
        Self::ChannelTopicInsert,
        Self::ChannelTopicSchemaPresent,
        Self::ChannelTopicSelectBySlug,
        Self::ChannelTopicSelectByThread,
        Self::CommExternalOutboundEmailRecipientsSince,
        Self::CommMaintenanceInsert,
        Self::CommMaintenanceSelect,
        Self::CommSuppressionInboundList,
        Self::CommSuppressionInsert,
        Self::CommSuppressionList,
        Self::CommSuppressionMirrorSelect,
        Self::CommSuppressionMirrorUpsert,
        Self::CommSuppressionOutboundList,
        Self::CommSuppressionRemoveDelete,
        Self::CommSuppressionRemoveSelect,
        Self::NotesSeqHighWaterSelect,
        Self::ProbeMessagesSelect,
        Self::QuarantineCountsSelect,
        Self::QuarantineReaddressPage,
        Self::QuarantineReaddressUpdate,
        Self::TopicAdvance,
        Self::TopicInsert,
        Self::TopicMemberAck,
        Self::TopicMemberInsert,
        Self::TopicMemberLeave,
        Self::TopicMemberPosted,
        Self::TopicMembersSelect,
        Self::TopicRevise,
        Self::TopicSchemaPresent,
        Self::TopicSeenOnMark,
        Self::TopicSelectById,
        Self::TopicSelectBySlug,
        Self::TopicSweepMemberships,
        Self::TopicTablePresent,
    ];

    /// Stable statement name matching the stem of `sql/<name>.sql`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ChannelCursorSelect => "channel_cursor_select",
            Self::ChannelCursorUpsert => "channel_cursor_upsert",
            Self::ChannelTopicInsert => "channel_topic_insert",
            Self::ChannelTopicSchemaPresent => "channel_topic_schema_present",
            Self::ChannelTopicSelectBySlug => "channel_topic_select_by_slug",
            Self::ChannelTopicSelectByThread => "channel_topic_select_by_thread",
            Self::CommExternalOutboundEmailRecipientsSince => {
                "comm_external_outbound_email_recipients_since"
            }
            Self::CommMaintenanceInsert => "comm_maintenance_insert",
            Self::CommMaintenanceSelect => "comm_maintenance_select",
            Self::CommSuppressionInboundList => "comm_suppression_inbound_list",
            Self::CommSuppressionInsert => "comm_suppression_insert",
            Self::CommSuppressionList => "comm_suppression_list",
            Self::CommSuppressionMirrorSelect => "comm_suppression_mirror_select",
            Self::CommSuppressionMirrorUpsert => "comm_suppression_mirror_upsert",
            Self::CommSuppressionOutboundList => "comm_suppression_outbound_list",
            Self::CommSuppressionRemoveDelete => "comm_suppression_remove_delete",
            Self::CommSuppressionRemoveSelect => "comm_suppression_remove_select",
            Self::NotesSeqHighWaterSelect => "notes_seq_high_water_select",
            Self::ProbeMessagesSelect => "probe_messages_select",
            Self::QuarantineCountsSelect => "quarantine_counts_select",
            Self::QuarantineReaddressPage => "quarantine_readdress_page",
            Self::QuarantineReaddressUpdate => "quarantine_readdress_update",
            Self::TopicAdvance => "topic_advance",
            Self::TopicInsert => "topic_insert",
            Self::TopicMemberAck => "topic_member_ack",
            Self::TopicMemberInsert => "topic_member_insert",
            Self::TopicMemberLeave => "topic_member_leave",
            Self::TopicMemberPosted => "topic_member_posted",
            Self::TopicMembersSelect => "topic_members_select",
            Self::TopicRevise => "topic_revise",
            Self::TopicSchemaPresent => "topic_schema_present",
            Self::TopicSeenOnMark => "topic_seen_on_mark",
            Self::TopicSelectById => "topic_select_by_id",
            Self::TopicSelectBySlug => "topic_select_by_slug",
            Self::TopicSweepMemberships => "topic_sweep_memberships",
            Self::TopicTablePresent => "topic_table_present",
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
        Query::ChannelCursorSelect => {
            SqlSource::Shared(include_str!("../sql/channel_cursor_select.sql"))
        }
        Query::ChannelCursorUpsert => {
            SqlSource::Shared(include_str!("../sql/channel_cursor_upsert.sql"))
        }
        Query::ChannelTopicInsert => SqlSource::Twin {
            sqlite: include_str!("../sql/channel_topic_insert.sql"),
            postgres: include_str!("../sql/postgres/queries/channel_topic_insert.pgsql"),
        },
        Query::ChannelTopicSchemaPresent => SqlSource::Twin {
            sqlite: include_str!("../sql/channel_topic_schema_present.sql"),
            postgres: include_str!("../sql/postgres/queries/channel_topic_schema_present.pgsql"),
        },
        Query::ChannelTopicSelectBySlug => {
            SqlSource::Shared(include_str!("../sql/channel_topic_select_by_slug.sql"))
        }
        Query::ChannelTopicSelectByThread => {
            SqlSource::Shared(include_str!("../sql/channel_topic_select_by_thread.sql"))
        }
        Query::CommExternalOutboundEmailRecipientsSince => SqlSource::Twin {
            sqlite: include_str!("../sql/comm_external_outbound_email_recipients_since.sql"),
            postgres: include_str!(
                "../sql/postgres/queries/comm_external_outbound_email_recipients_since.pgsql"
            ),
        },
        Query::CommMaintenanceInsert => {
            SqlSource::Shared(include_str!("../sql/comm_maintenance_insert.sql"))
        }
        Query::CommMaintenanceSelect => {
            SqlSource::Shared(include_str!("../sql/comm_maintenance_select.sql"))
        }
        Query::CommSuppressionInboundList => {
            SqlSource::Shared(include_str!("../sql/comm_suppression_inbound_list.sql"))
        }
        Query::CommSuppressionInsert => {
            SqlSource::Shared(include_str!("../sql/comm_suppression_insert.sql"))
        }
        Query::CommSuppressionList => SqlSource::Twin {
            sqlite: include_str!("../sql/comm_suppression_list.sql"),
            postgres: include_str!("../sql/postgres/queries/comm_suppression_list.pgsql"),
        },
        Query::CommSuppressionMirrorSelect => {
            SqlSource::Shared(include_str!("../sql/comm_suppression_mirror_select.sql"))
        }
        Query::CommSuppressionMirrorUpsert => {
            SqlSource::Shared(include_str!("../sql/comm_suppression_mirror_upsert.sql"))
        }
        Query::CommSuppressionOutboundList => {
            SqlSource::Shared(include_str!("../sql/comm_suppression_outbound_list.sql"))
        }
        Query::CommSuppressionRemoveDelete => {
            SqlSource::Shared(include_str!("../sql/comm_suppression_remove_delete.sql"))
        }
        Query::CommSuppressionRemoveSelect => SqlSource::Twin {
            sqlite: include_str!("../sql/comm_suppression_remove_select.sql"),
            postgres: include_str!("../sql/postgres/queries/comm_suppression_remove_select.pgsql"),
        },
        Query::NotesSeqHighWaterSelect => SqlSource::Twin {
            sqlite: include_str!("../sql/notes_seq_high_water_select.sql"),
            postgres: include_str!("../sql/postgres/queries/notes_seq_high_water_select.pgsql"),
        },
        Query::ProbeMessagesSelect => SqlSource::Twin {
            sqlite: include_str!("../sql/probe_messages_select.sql"),
            postgres: include_str!("../sql/postgres/queries/probe_messages_select.pgsql"),
        },
        Query::QuarantineCountsSelect => SqlSource::Twin {
            sqlite: include_str!("../sql/quarantine_counts_select.sql"),
            postgres: include_str!("../sql/postgres/queries/quarantine_counts_select.pgsql"),
        },
        Query::QuarantineReaddressPage => SqlSource::Twin {
            sqlite: include_str!("../sql/quarantine_readdress_page.sql"),
            postgres: include_str!("../sql/postgres/queries/quarantine_readdress_page.pgsql"),
        },
        Query::QuarantineReaddressUpdate => SqlSource::Twin {
            sqlite: include_str!("../sql/quarantine_readdress_update.sql"),
            postgres: include_str!("../sql/postgres/queries/quarantine_readdress_update.pgsql"),
        },
        Query::TopicAdvance => SqlSource::Shared(include_str!("../sql/topic_advance.sql")),
        Query::TopicInsert => SqlSource::Twin {
            sqlite: include_str!("../sql/topic_insert.sql"),
            postgres: include_str!("../sql/postgres/queries/topic_insert.pgsql"),
        },
        Query::TopicMemberAck => SqlSource::Twin {
            sqlite: include_str!("../sql/topic_member_ack.sql"),
            postgres: include_str!("../sql/postgres/queries/topic_member_ack.pgsql"),
        },
        Query::TopicMemberInsert => {
            SqlSource::Shared(include_str!("../sql/topic_member_insert.sql"))
        }
        Query::TopicMemberLeave => SqlSource::Shared(include_str!("../sql/topic_member_leave.sql")),
        Query::TopicMemberPosted => {
            SqlSource::Shared(include_str!("../sql/topic_member_posted.sql"))
        }
        Query::TopicMembersSelect => {
            SqlSource::Shared(include_str!("../sql/topic_members_select.sql"))
        }
        Query::TopicRevise => SqlSource::Shared(include_str!("../sql/topic_revise.sql")),
        Query::TopicSchemaPresent => SqlSource::Twin {
            sqlite: include_str!("../sql/topic_schema_present.sql"),
            postgres: include_str!("../sql/postgres/queries/topic_schema_present.pgsql"),
        },
        Query::TopicSeenOnMark => SqlSource::Twin {
            sqlite: include_str!("../sql/topic_seen_on_mark.sql"),
            postgres: include_str!("../sql/postgres/queries/topic_seen_on_mark.pgsql"),
        },
        Query::TopicSelectById => SqlSource::Shared(include_str!("../sql/topic_select_by_id.sql")),
        Query::TopicSelectBySlug => {
            SqlSource::Shared(include_str!("../sql/topic_select_by_slug.sql"))
        }
        Query::TopicSweepMemberships => {
            SqlSource::Shared(include_str!("../sql/topic_sweep_memberships.sql"))
        }
        Query::TopicTablePresent => SqlSource::Twin {
            sqlite: include_str!("../sql/topic_table_present.sql"),
            postgres: include_str!("../sql/postgres/queries/topic_table_present.pgsql"),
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
        (SqlSource::Shared(template), SqlDialect::Sqlite) => {
            // Only SQLite renders without a store-specific schema. Bound the cache by the catalog.
            static SQLITE: [OnceLock<String>; Query::ALL.len()] =
                [const { OnceLock::new() }; Query::ALL.len()];
            Cow::Borrowed(SQLITE[query as usize].get_or_init(|| {
                render_sql(template, SqlDialect::Sqlite, None)
                    .expect("shared comm SQL must render for SQLite")
            }))
        }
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

/// Build a labeled [`SqlStatement`] for `query` under `dialect`.
pub(crate) fn labeled_statement(
    query: Query,
    dialect: SqlDialect,
    label: &str,
    params: Vec<SqlValue>,
) -> SqlStatement {
    SqlStatement {
        sql: select(query, dialect).into_owned(),
        params,
        label: Some(label.to_owned()),
    }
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
                let expected = render_sql(template, SqlDialect::Sqlite, None).unwrap();
                assert_eq!(sqlite, expected, "{query:?}");
                let again = select_by_name(query.name(), SqlDialect::Sqlite).unwrap();
                assert!(matches!(sqlite, Cow::Borrowed(_)), "{query:?}");
                assert!(std::ptr::eq(&*sqlite, &*again), "{query:?}");
                assert_eq!(select(query, SqlDialect::Postgres), template);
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
    fn query_all_matches_sql_and_postgres_query_files_on_disk() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let sql_dir = manifest_dir.join("sql");
        let pg_queries_dir = sql_dir.join("postgres").join("queries");

        // Exclusion rule: a `sql/*.sql` file is excluded from runtime queries iff its trimmed
        // content is declared in `crate::vocab::COMM_SCHEMA_PLAN_STMTS` (SQLite schema-plan DDL
        // statements whose Postgres equivalents live in `sql/postgres/001-*.pgsql`..`005-*.pgsql`).
        let schema_plan_stmts: BTreeSet<&str> = crate::vocab::COMM_SCHEMA_PLAN_STMTS
            .iter()
            .copied()
            .collect();

        let mut disk_sql_queries = BTreeSet::new();
        let mut excluded_schema_files = BTreeSet::new();
        for entry in std::fs::read_dir(&sql_dir).expect("read sql/ directory") {
            let path = entry.expect("sql/ entry").path();
            if path.extension().and_then(|s| s.to_str()) != Some("sql") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("UTF-8 .sql stem")
                .to_owned();
            let text = std::fs::read_to_string(&path).expect("read .sql file");
            if schema_plan_stmts.contains(text.trim_ascii_end()) {
                excluded_schema_files.insert(stem);
            } else {
                disk_sql_queries.insert(stem);
            }
        }
        assert_eq!(
            excluded_schema_files.len(),
            schema_plan_stmts.len(),
            "every COMM_SCHEMA_PLAN_STMTS entry must correspond to a distinct sql/*.sql DDL file"
        );

        let mut disk_pg_twins = BTreeSet::new();
        for entry in std::fs::read_dir(&pg_queries_dir).expect("read sql/postgres/queries/") {
            let path = entry.expect("postgres/queries/ entry").path();
            if path.extension().and_then(|s| s.to_str()) != Some("pgsql") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("UTF-8 .pgsql stem")
                .to_owned();
            disk_pg_twins.insert(stem);
        }

        let all_names: BTreeSet<String> = Query::ALL.iter().map(|q| q.name().to_owned()).collect();
        let twin_names: BTreeSet<String> = Query::ALL
            .iter()
            .filter(|&&q| matches!(source(q), SqlSource::Twin { .. }))
            .map(|q| q.name().to_owned())
            .collect();

        assert_eq!(
            disk_sql_queries, all_names,
            "sql/*.sql runtime query stems must equal Query::ALL names"
        );
        assert_eq!(
            disk_pg_twins, twin_names,
            "sql/postgres/queries/*.pgsql stems must equal Twin queries in Query::ALL"
        );

        for &query in Query::ALL {
            let name = query.name();
            let sqlite_path = sql_dir.join(format!("{name}.sql"));
            assert!(
                sqlite_path.is_file(),
                "Query::{query:?} ({name}) missing {}",
                sqlite_path.display()
            );
            let pg_path = pg_queries_dir.join(format!("{name}.pgsql"));
            match source(query) {
                SqlSource::Shared(embedded) => {
                    assert_eq!(
                        std::fs::read_to_string(&sqlite_path).expect("read shared sql"),
                        embedded,
                        "shared query {name} source must match sql/{name}.sql"
                    );
                    assert!(
                        !pg_path.exists(),
                        "shared query {name} has unexpected Postgres twin {}",
                        pg_path.display()
                    );
                }
                SqlSource::Twin { sqlite, postgres } => {
                    assert!(
                        pg_path.is_file(),
                        "twin query {name} missing {}",
                        pg_path.display()
                    );
                    assert_eq!(
                        std::fs::read_to_string(&sqlite_path).expect("read twin sqlite sql"),
                        sqlite,
                        "twin query {name} SQLite source must match sql/{name}.sql"
                    );
                    assert_eq!(
                        std::fs::read_to_string(&pg_path).expect("read twin postgres sql"),
                        postgres,
                        "twin query {name} Postgres source must match sql/postgres/queries/{name}.pgsql"
                    );
                }
            }
        }
    }
}
