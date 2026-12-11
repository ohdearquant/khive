//! Pack-owned Postgres migrations and their shared ledger table (ADR-228, R10).
//!
//! Every pack's forward-only migrations are recorded in one table per store
//! schema: `{schema}.khive_pack_migrations (pack, version, name, checksum, applied_at)`
//! with primary key `(pack, version)`. Application takes the same
//! transaction-scoped advisory lock used by the core migrations, and
//! verification checks each pack's rows by exact version and checksum.

use khive_storage::{
    validate_pack_postgres_migrations, PackPostgresMigration, StorageCapability, StorageError,
};
use tokio_postgres::types::Type;
use tokio_postgres::Transaction;

use crate::schema::{checksum_sql, qualified_table, render_schema_sql};
use crate::store::{
    acquire_migration_lock, check_ledger_versions, driver, ledger_refusal, relation_exists,
    ExpectedLedgerMigration, OpenMode, PostgresStore,
};

/// The shared pack migration ledger table, inside the store's schema.
pub const PACK_LEDGER_TABLE: &str = "khive_pack_migrations";

/// Operation name used when applying pack Postgres migrations.
pub const PACK_MIGRATE: &str = "postgres_pack_migrate";

/// Operation name used when verifying pack Postgres migration ledgers.
pub const PACK_SCHEMA_VERSION_CHECK: &str = "postgres_pack_schema_version";

/// One recorded row in `{schema}.khive_pack_migrations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedPackMigration {
    pub pack: String,
    pub version: u32,
    pub name: String,
    pub checksum: String,
}

/// The pack ledger table's name, qualified with the quoted schema.
pub(crate) fn pack_ledger_name(schema: &str) -> String {
    qualified_table(schema, PACK_LEDGER_TABLE)
}

/// The DDL statement that creates `{schema}.khive_pack_migrations` when absent.
pub(crate) fn pack_ledger_ddl(schema: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {} (\
         pack TEXT COLLATE \"C\" NOT NULL, \
         version BIGINT NOT NULL, \
         name TEXT COLLATE \"C\" NOT NULL, \
         checksum TEXT COLLATE \"C\" NOT NULL, \
         applied_at TIMESTAMPTZ NOT NULL DEFAULT now(), \
         PRIMARY KEY (pack, version))",
        pack_ledger_name(schema)
    )
}

/// Verify that a pack's held ledger rows match `migrations` exactly: every
/// declared migration is present with matching checksum, and no unknown
/// version is recorded for `pack`.
pub(crate) fn check_pack_versions(
    pack: &str,
    migrations: &[PackPostgresMigration],
    held: &[(i64, String)],
) -> Result<(), StorageError> {
    let expected: Vec<ExpectedLedgerMigration<'_>> = migrations
        .iter()
        .map(|migration| ExpectedLedgerMigration {
            version: i64::from(migration.version),
            name: migration.name,
            checksum: checksum_sql(migration.text),
        })
        .collect();
    let prefix = format!("pack {pack} ");
    check_ledger_versions(PACK_SCHEMA_VERSION_CHECK, &prefix, &expected, held)
}

/// Catalog rows the current transaction wrote whose namespace is not the schema in `$1`.
///
/// A row's `xmin` equals the transaction id when the transaction inserted or updated it, so
/// this lists every relation, function, type, constraint, trigger, policy, rule, operator,
/// extension and schema the transaction created or changed (a grant updates the row too). Toast
/// storage Postgres creates for the store's own tables lives in `pg_toast` and is not listed.
const OBJECTS_OUTSIDE_SCHEMA_SQL: &str = "
SELECT touched.kind, touched.namespace, touched.name FROM (
    SELECT 'relation' AS kind, n.nspname::text AS namespace, c.relname::text AS name,
           c.xmin AS row_xmin
      FROM pg_catalog.pg_class c
      JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    UNION ALL
    SELECT 'function', n.nspname::text, p.proname::text, p.xmin
      FROM pg_catalog.pg_proc p
      JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
    UNION ALL
    SELECT 'type', n.nspname::text, t.typname::text, t.xmin
      FROM pg_catalog.pg_type t
      JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
    UNION ALL
    SELECT 'constraint', n.nspname::text, k.conname::text, k.xmin
      FROM pg_catalog.pg_constraint k
      JOIN pg_catalog.pg_namespace n ON n.oid = k.connamespace
    UNION ALL
    SELECT 'trigger', n.nspname::text, g.tgname::text, g.xmin
      FROM pg_catalog.pg_trigger g
      JOIN pg_catalog.pg_class c ON c.oid = g.tgrelid
      JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    UNION ALL
    SELECT 'policy', n.nspname::text, y.polname::text, y.xmin
      FROM pg_catalog.pg_policy y
      JOIN pg_catalog.pg_class c ON c.oid = y.polrelid
      JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    UNION ALL
    SELECT 'rule', n.nspname::text, r.rulename::text, r.xmin
      FROM pg_catalog.pg_rewrite r
      JOIN pg_catalog.pg_class c ON c.oid = r.ev_class
      JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    UNION ALL
    SELECT 'operator', n.nspname::text, o.oprname::text, o.xmin
      FROM pg_catalog.pg_operator o
      JOIN pg_catalog.pg_namespace n ON n.oid = o.oprnamespace
    UNION ALL
    SELECT 'extension', n.nspname::text, e.extname::text, e.xmin
      FROM pg_catalog.pg_extension e
      JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace
    UNION ALL
    SELECT 'schema', n.nspname::text, n.nspname::text, n.xmin
      FROM pg_catalog.pg_namespace n
) AS touched
WHERE touched.row_xmin::text = (pg_catalog.txid_current() % 4294967296)::text
  AND touched.namespace <> $1
  AND touched.namespace <> 'pg_toast'
ORDER BY 1, 2, 3";

/// Refuse a pack migration that created or changed an object outside the store's schema.
///
/// Runs inside the migration transaction right after the migration's text, so a refusal rolls
/// the migration back with every other pending migration of the call. Rows written by a
/// subtransaction (a PL/pgSQL block with an exception handler) carry the subtransaction's id and
/// are not listed.
async fn refuse_objects_outside_schema(
    transaction: &Transaction<'_>,
    schema: &str,
    pack: &str,
    migration: &PackPostgresMigration,
) -> Result<(), StorageError> {
    let rows = transaction
        .query_typed(OBJECTS_OUTSIDE_SCHEMA_SQL, &[(&schema, Type::TEXT)])
        .await
        .map_err(driver(PACK_MIGRATE))?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut touched = Vec::with_capacity(rows.len());
    for row in &rows {
        let kind: String = row.try_get(0).map_err(driver(PACK_MIGRATE))?;
        let namespace: String = row.try_get(1).map_err(driver(PACK_MIGRATE))?;
        let name: String = row.try_get(2).map_err(driver(PACK_MIGRATE))?;
        touched.push(format!("{kind} {namespace}.{name}"));
    }
    Err(StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: PACK_MIGRATE.into(),
        message: format!(
            "pack {pack} migration {} ({}) wrote outside schema {schema}: {}; a pack migration creates and changes objects in the store's schema only",
            migration.version,
            migration.name,
            touched.join(", ")
        ),
    })
}

impl PostgresStore {
    /// Apply and verify a pack's forward-only Postgres migrations against this
    /// store's schema.
    ///
    /// - On a [`OpenMode::ReadWrite`] store with non-empty `migrations`, the
    ///   store takes the schema's transaction-scoped advisory lock, reads the
    ///   pack's ledger rows once, validates existing versions and checksums,
    ///   renders each missing migration for the store's quoted schema, applies
    ///   it, and records it in `{schema}.khive_pack_migrations`. Already-applied
    ///   migrations are not re-executed.
    /// - On a [`OpenMode::ReadOnly`] store (or when `migrations` is empty), no
    ///   DDL runs and the ledger table is never created; the store verifies
    ///   with `READ ONLY` queries alone and refuses when the ledger is absent
    ///   and `migrations` is non-empty.
    /// - In either mode, a missing migration, a checksum mismatch, or a
    ///   recorded version not present in `migrations` refuses by name, naming
    ///   both `pack` and the version.
    /// - Pending migrations run with `search_path` set to `pg_catalog` for the
    ///   transaction, so an unqualified relation name neither resolves nor is
    ///   created. After each one the store reads the system catalogs and
    ///   refuses, rolling back every pending migration of the call, when the
    ///   migration created or changed an object outside the store's schema.
    ///
    /// Migration text is rendered with [`render_schema_sql`], which replaces
    /// **every** `{schema}` occurrence in the script, including inside string
    /// literals and dollar-quoted function bodies, just as the core migrator
    /// does so migration-defined functions and triggers can reference objects
    /// in their own schema. That is safe because the store's schema name is
    /// validated by [`khive_storage::validate_postgres_schema_name`] (lowercase
    /// ASCII letters, digits, and underscores only) before the store opens.
    /// Run-time pack statements instead go through [`khive_storage::render_sql`],
    /// which lexically leaves string literals and dollar-quoted bodies alone.
    ///
    /// Pack migrations are exempt from the single-writer project claim: they are forward-only,
    /// idempotent DDL serialized across concurrent runners by the schema's transaction-scoped
    /// advisory lock (`pg_advisory_xact_lock`), and run during startup before a runtime claims a
    /// project for data writes.
    pub async fn apply_pack_migrations(
        &mut self,
        pack: &str,
        migrations: &[PackPostgresMigration],
    ) -> Result<(), StorageError> {
        if pack.trim().is_empty() {
            return Err(StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: PACK_MIGRATE.into(),
                message: "pack name must not be empty".to_owned(),
            });
        }
        validate_pack_postgres_migrations(migrations).map_err(|error| {
            StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation: PACK_MIGRATE.into(),
                message: format!("pack {pack}: {error}"),
            }
        })?;

        if self.mode() == OpenMode::ReadWrite && !migrations.is_empty() {
            self.apply_pending_pack_migrations(pack, migrations).await
        } else {
            self.verify_pack_migrations(pack, migrations).await
        }
    }

    /// Return the ledger rows recorded for `pack` in `{schema}.khive_pack_migrations`,
    /// ordered by version. Returns an empty vector if the ledger table does not exist.
    pub async fn applied_pack_migrations(
        &mut self,
        pack: &str,
    ) -> Result<Vec<AppliedPackMigration>, StorageError> {
        let ledger = pack_ledger_name(self.schema());
        let transaction = self.begin_read_transaction().await?;
        let present = relation_exists(
            transaction.as_transaction(),
            &ledger,
            PACK_SCHEMA_VERSION_CHECK,
        )
        .await?;
        let mut held = Vec::new();
        if present {
            let rows = transaction
                .query_typed(
                    &format!(
                        "SELECT pack, version, name, checksum FROM {ledger} \
                         WHERE pack = $1 ORDER BY version"
                    ),
                    &[(&pack, Type::TEXT)],
                )
                .await
                .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?;
            for row in rows {
                let raw_version = row
                    .try_get::<_, i64>(1)
                    .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?;
                let version = u32::try_from(raw_version).map_err(|_| {
                    ledger_refusal(
                        PACK_SCHEMA_VERSION_CHECK,
                        format!(
                            "the schema holds pack {pack} migration {raw_version}, which this build does not know"
                        ),
                    )
                })?;
                held.push(AppliedPackMigration {
                    pack: row
                        .try_get::<_, String>(0)
                        .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?,
                    version,
                    name: row
                        .try_get::<_, String>(2)
                        .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?,
                    checksum: row
                        .try_get::<_, String>(3)
                        .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?,
                });
            }
        }
        transaction
            .commit()
            .await
            .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?;
        Ok(held)
    }

    pub(crate) async fn verify_pack_migrations(
        &mut self,
        pack: &str,
        migrations: &[PackPostgresMigration],
    ) -> Result<(), StorageError> {
        let ledger = pack_ledger_name(self.schema());
        let transaction = self.begin_read_transaction().await?;
        let present = relation_exists(
            transaction.as_transaction(),
            &ledger,
            PACK_SCHEMA_VERSION_CHECK,
        )
        .await?;
        let mut held = Vec::new();
        if present {
            let rows = transaction
                .query_typed(
                    &format!(
                        "SELECT version, checksum FROM {ledger} WHERE pack = $1 ORDER BY version"
                    ),
                    &[(&pack, Type::TEXT)],
                )
                .await
                .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?;
            for row in rows {
                held.push((
                    row.try_get::<_, i64>(0)
                        .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?,
                    row.try_get::<_, String>(1)
                        .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?,
                ));
            }
        }
        transaction
            .commit()
            .await
            .map_err(driver(PACK_SCHEMA_VERSION_CHECK))?;
        check_pack_versions(pack, migrations, &held)
    }

    async fn apply_pending_pack_migrations(
        &mut self,
        pack: &str,
        migrations: &[PackPostgresMigration],
    ) -> Result<(), StorageError> {
        let schema = self.schema().to_owned();
        let ledger = pack_ledger_name(&schema);
        let prepared: Vec<(&PackPostgresMigration, i64, String)> = migrations
            .iter()
            .map(|migration| {
                (
                    migration,
                    i64::from(migration.version),
                    checksum_sql(migration.text),
                )
            })
            .collect();

        // Pack migrations serialize on the schema's transaction-scoped advisory lock rather than
        // a project writer claim.
        let transaction = self.write_transaction_unchecked(PACK_MIGRATE).await?;
        acquire_migration_lock(transaction.as_transaction(), &schema, PACK_MIGRATE).await?;
        transaction
            .batch_execute("SET LOCAL search_path = pg_catalog")
            .await
            .map_err(driver(PACK_MIGRATE))?;
        if !relation_exists(transaction.as_transaction(), &ledger, PACK_MIGRATE).await? {
            transaction
                .batch_execute(&pack_ledger_ddl(&schema))
                .await
                .map_err(driver(PACK_MIGRATE))?;
        }

        let rows = transaction
            .query_typed(
                &format!("SELECT version, checksum FROM {ledger} WHERE pack = $1 ORDER BY version"),
                &[(&pack, Type::TEXT)],
            )
            .await
            .map_err(driver(PACK_MIGRATE))?;

        let mut held = Vec::with_capacity(rows.len().max(migrations.len()));
        for row in rows {
            held.push((
                row.try_get::<_, i64>(0).map_err(driver(PACK_MIGRATE))?,
                row.try_get::<_, String>(1).map_err(driver(PACK_MIGRATE))?,
            ));
        }

        for &(migration, version, ref checksum) in &prepared {
            if let Some((_, held_checksum)) = held.iter().find(|(v, _)| *v == version) {
                if held_checksum != checksum {
                    let _ = transaction.rollback().await;
                    return Err(ledger_refusal(
                        PACK_SCHEMA_VERSION_CHECK,
                        format!(
                            "pack {pack} migration {} ({}) was applied from other text than this build holds",
                            migration.version, migration.name
                        ),
                    ));
                }
            }
        }
        if let Some((held_version, _)) = held
            .iter()
            .find(|(v, _)| !prepared.iter().any(|(_, version, _)| *version == *v))
        {
            let _ = transaction.rollback().await;
            return Err(ledger_refusal(
                PACK_SCHEMA_VERSION_CHECK,
                format!(
                    "the schema holds pack {pack} migration {held_version}, which this build does not know"
                ),
            ));
        }

        for &(migration, version, ref checksum) in &prepared {
            if held.iter().any(|(v, _)| *v == version) {
                continue;
            }
            let rendered = render_schema_sql(migration.text, &schema);
            transaction
                .batch_execute(&rendered)
                .await
                .map_err(driver(PACK_MIGRATE))?;
            refuse_objects_outside_schema(transaction.as_transaction(), &schema, pack, migration)
                .await?;
            transaction
                .query_typed(
                    &format!(
                        "INSERT INTO {ledger} (pack, version, name, checksum) \
                         VALUES ($1, $2, $3, $4)"
                    ),
                    &[
                        (&pack, Type::TEXT),
                        (&version, Type::INT8),
                        (&migration.name, Type::TEXT),
                        (checksum, Type::TEXT),
                    ],
                )
                .await
                .map_err(driver(PACK_MIGRATE))?;
            held.push((version, checksum.clone()));
        }

        transaction.commit().await.map_err(driver(PACK_MIGRATE))?;
        check_pack_versions(pack, migrations, &held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &[PackPostgresMigration] = &[
        PackPostgresMigration {
            version: 1,
            name: "init",
            text: "CREATE TABLE {schema}.alpha (id BIGINT PRIMARY KEY);",
        },
        PackPostgresMigration {
            version: 2,
            name: "add_tag",
            text: "ALTER TABLE {schema}.alpha ADD COLUMN tag TEXT;",
        },
    ];

    fn refusal_message(error: StorageError) -> String {
        match error {
            StorageError::Conflict {
                capability: StorageCapability::Sql,
                operation,
                message,
            } => {
                assert_eq!(operation, PACK_SCHEMA_VERSION_CHECK);
                message
            }
            other => panic!("expected pack schema refusal, got {other:?}"),
        }
    }

    #[test]
    fn pack_ledger_ddl_targets_the_quoted_schema_and_composite_primary_key() {
        let ddl = pack_ledger_ddl("pack_one");
        assert!(ddl.starts_with("CREATE TABLE IF NOT EXISTS \"pack_one\".khive_pack_migrations ("));
        assert!(ddl.contains("PRIMARY KEY (pack, version)"));
    }

    #[test]
    fn matching_pack_ledger_passes() {
        let held = vec![
            (1, checksum_sql(SAMPLE[0].text)),
            (2, checksum_sql(SAMPLE[1].text)),
        ];
        check_pack_versions("alpha", SAMPLE, &held).expect("exact match");
    }

    #[test]
    fn missing_pack_migration_refuses_with_pack_version_and_read_write_guidance() {
        let held = vec![(1, checksum_sql(SAMPLE[0].text))];
        let message = refusal_message(check_pack_versions("alpha", SAMPLE, &held).unwrap_err());
        assert!(message.contains("alpha"), "{message}");
        assert!(message.contains('2'), "{message}");
        assert!(message.contains("open it read-write once"), "{message}");
    }

    #[test]
    fn checksum_mismatch_refuses_naming_pack_and_version() {
        let held = vec![(1, "0".repeat(64)), (2, checksum_sql(SAMPLE[1].text))];
        let message = refusal_message(check_pack_versions("alpha", SAMPLE, &held).unwrap_err());
        assert!(message.contains("alpha"), "{message}");
        assert!(message.contains('1'), "{message}");
        assert!(message.contains("other text"), "{message}");
    }

    #[test]
    fn unknown_pack_version_refuses_naming_pack_and_version() {
        let held = vec![
            (1, checksum_sql(SAMPLE[0].text)),
            (2, checksum_sql(SAMPLE[1].text)),
            (3, "f".repeat(64)),
        ];
        let message = refusal_message(check_pack_versions("alpha", SAMPLE, &held).unwrap_err());
        assert!(message.contains("alpha"), "{message}");
        assert!(message.contains('3'), "{message}");
        assert!(message.contains("does not know"), "{message}");
    }
}
