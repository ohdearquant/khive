//! The schema a Postgres store creates, and the ledger that records which migrations it holds
//! (ADR-228, R10).

use khive_storage::validate_postgres_schema_name;
use sha2::{Digest, Sha256};

/// One forward-only migration. Its text names every object `{schema}.<name>`; [`Migration::render`]
/// puts the quoted schema in place of `{schema}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

/// Every migration, in the order they apply.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "core-kg",
        sql: include_str!("../sql/001-core-kg.pgsql"),
    },
    Migration {
        version: 2,
        name: "text-search",
        sql: include_str!("../sql/002-text-search.pgsql"),
    },
    Migration {
        version: 4,
        name: "vectors",
        sql: include_str!("../sql/004-vectors.pgsql"),
    },
    Migration {
        version: 5,
        name: "note-external-id",
        sql: include_str!("../sql/005-note-external-id.pgsql"),
    },
    Migration {
        version: 6,
        name: "writer-claim",
        sql: include_str!("../sql/006-writer-claim.pgsql"),
    },
    Migration {
        version: 7,
        name: "attachments",
        sql: include_str!("../sql/007-attachments.pgsql"),
    },
];

/// The version a schema holds once every migration of this build has applied.
pub const SCHEMA_VERSION: i64 = 7;

/// The partial unique index enforcing channel-scoped `external_id` deduplication on live notes.
pub const NOTE_EXTERNAL_ID_INDEX: &str = "idx_comm_message_external_id";

/// The table recording the active single-writer project claim in this schema.
pub const WRITER_CLAIM_TABLE: &str = "khive_writer_claim";

const _: () = assert!(MIGRATIONS[MIGRATIONS.len() - 1].version == SCHEMA_VERSION);

/// The ledger table, in the store's schema: one row per applied migration.
pub const LEDGER_TABLE: &str = "khive_schema_migrations";

impl Migration {
    /// The migration's text with the quoted schema in place of `{schema}`.
    pub fn render(&self, schema: &str) -> String {
        render_schema_sql(self.sql, schema)
    }

    /// The hex SHA-256 of the migration's text as written, before the schema is put in, so a
    /// migration has one checksum in every schema.
    pub fn checksum(&self) -> String {
        checksum_sql(self.sql)
    }
}

/// Put the quoted schema name in place of every `{schema}` occurrence in a
/// Postgres migration script.
///
/// Unlike [`khive_storage::render_sql`], which is used for run-time pack
/// statements and lexically leaves string literals, quoted identifiers,
/// comments, and dollar-quoted bodies untouched, migration rendering
/// substitutes `{schema}` everywhere in the DDL text, including inside string
/// literals and dollar-quoted function or trigger bodies. That is intentional:
/// migration-defined functions and triggers must be able to qualify tables and
/// other objects in their own schema, matching the core migrator's behaviour.
///
/// This plain text substitution is safe because Postgres store schema names are
/// validated by [`validate_postgres_schema_name`] (lowercase ASCII letters,
/// digits, and underscores only; starting with a letter or underscore) before
/// any store is opened, so the quoted identifier cannot break out of quotes or
/// inject SQL syntax. A debug assertion enforces that invariant against future
/// callers passing an unvalidated schema name.
pub(crate) fn render_schema_sql(sql: &str, schema: &str) -> String {
    debug_assert!(
        validate_postgres_schema_name(schema).is_ok(),
        "render_schema_sql requires a validated Postgres schema name: {schema:?}"
    );
    sql.replace("{schema}", &quote_ident(schema))
}

/// The hex SHA-256 of migration SQL as written, before the schema is substituted.
pub(crate) fn checksum_sql(sql: &str) -> String {
    format!("{:x}", Sha256::digest(sql.as_bytes()))
}

/// A Postgres identifier in double quotes, with each quote inside it doubled.
pub(crate) fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Qualify `table` with the quoted `schema`.
pub(crate) fn qualified_table(schema: &str, table: &str) -> String {
    format!("{}.{table}", quote_ident(schema))
}

/// The ledger table's name, qualified with the schema.
pub(crate) fn ledger_name(schema: &str) -> String {
    qualified_table(schema, LEDGER_TABLE)
}

/// The statement that creates the ledger table when the schema has none.
pub(crate) fn ledger_ddl(schema: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {} (\
         version BIGINT PRIMARY KEY, \
         name TEXT COLLATE \"C\" NOT NULL, \
         checksum TEXT COLLATE \"C\" NOT NULL, \
         applied_at TIMESTAMPTZ NOT NULL DEFAULT now())",
        ledger_name(schema)
    )
}

/// The key of the transaction-scoped advisory lock a migration of `schema` takes: the first
/// eight bytes of a SHA-256 over a fixed prefix and the schema name. Runners on one schema
/// share the key and wait on each other; runners on two schemas do not.
pub(crate) fn advisory_key(schema: &str) -> i64 {
    let digest = Sha256::digest(format!("khive-db-postgres/migrations/{schema}").as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes)
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;
