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

impl PostgresStore {
    /// Apply and verify a pack's forward-only Postgres migrations against this
    /// store's schema.
    ///
    /// - On a [`OpenMode::ReadWrite`] store, each missing migration is rendered
    ///   for the store's quoted schema and applied in its own transaction under
    ///   the schema's transaction-scoped advisory lock, then recorded in
    ///   `{schema}.khive_pack_migrations`. Already-applied migrations are not
    ///   re-executed.
    /// - On a [`OpenMode::ReadOnly`] store, no DDL runs and the ledger table is
    ///   never created; the store verifies with `READ ONLY` queries alone and
    ///   refuses when the ledger is absent and `migrations` is non-empty.
    /// - In either mode, a missing migration, a checksum mismatch, or a
    ///   recorded version not present in `migrations` refuses by name, naming
    ///   both `pack` and the version.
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

        if self.mode() == OpenMode::ReadWrite {
            for migration in migrations {
                self.apply_one_pack_migration(pack, migration, migrations)
                    .await?;
            }
        }
        self.verify_pack_migrations(pack, migrations).await
    }

    /// Return the ledger rows recorded for `pack` in `{schema}.khive_pack_migrations`,
    /// ordered by version. Returns an empty vector if the ledger table does not exist.
    pub async fn applied_pack_migrations(
        &mut self,
        pack: &str,
    ) -> Result<Vec<AppliedPackMigration>, StorageError> {
        let ledger = pack_ledger_name(self.schema());
        let transaction = self.read_transaction().await?;
        let present = relation_exists(&transaction, &ledger, PACK_SCHEMA_VERSION_CHECK).await?;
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

    async fn verify_pack_migrations(
        &mut self,
        pack: &str,
        migrations: &[PackPostgresMigration],
    ) -> Result<(), StorageError> {
        let ledger = pack_ledger_name(self.schema());
        let transaction = self.read_transaction().await?;
        let present = relation_exists(&transaction, &ledger, PACK_SCHEMA_VERSION_CHECK).await?;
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

    async fn apply_one_pack_migration(
        &mut self,
        pack: &str,
        migration: &PackPostgresMigration,
        declared: &[PackPostgresMigration],
    ) -> Result<(), StorageError> {
        let schema = self.schema().to_owned();
        let ledger = pack_ledger_name(&schema);
        let version = i64::from(migration.version);
        let checksum = checksum_sql(migration.text);

        let transaction = self.write_transaction(PACK_MIGRATE).await?;
        acquire_migration_lock(&transaction, &schema, PACK_MIGRATE).await?;
        if !relation_exists(&transaction, &ledger, PACK_MIGRATE).await? {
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

        let mut existing_checksum = None;
        for row in rows {
            let held_version = row.try_get::<_, i64>(0).map_err(driver(PACK_MIGRATE))?;
            let held_checksum = row.try_get::<_, String>(1).map_err(driver(PACK_MIGRATE))?;
            if !declared
                .iter()
                .any(|m| i64::from(m.version) == held_version)
            {
                return Err(ledger_refusal(
                    PACK_SCHEMA_VERSION_CHECK,
                    format!(
                        "the schema holds pack {pack} migration {held_version}, which this build does not know"
                    ),
                ));
            }
            if held_version == version {
                existing_checksum = Some(held_checksum);
            }
        }

        match existing_checksum {
            Some(held_checksum) if held_checksum != checksum => {
                return Err(ledger_refusal(
                    PACK_SCHEMA_VERSION_CHECK,
                    format!(
                        "pack {pack} migration {} ({}) was applied from other text than this build holds",
                        migration.version, migration.name
                    ),
                ));
            }
            Some(_) => {}
            None => {
                let rendered = render_schema_sql(migration.text, &schema);
                transaction
                    .batch_execute(&rendered)
                    .await
                    .map_err(driver(PACK_MIGRATE))?;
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
                            (&checksum, Type::TEXT),
                        ],
                    )
                    .await
                    .map_err(driver(PACK_MIGRATE))?;
            }
        }

        transaction.commit().await.map_err(driver(PACK_MIGRATE))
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
