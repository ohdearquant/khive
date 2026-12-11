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

use crate::schema::{checksum_sql, qualified_table, quote_ident, render_schema_sql};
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

/// Whether catalog row `t` was written by the current transaction or one of its subtransactions.
///
/// `age(xmin)` counts back from this transaction's own id, so only rows written by this
/// transaction or by one that started after it are at or below zero, and for those
/// `txid_current() - age(xmin)` is the writer's full transaction id. Of those, a row whose writer is
/// still in progress was written here: rows of other transactions still in progress are not
/// visible to this one, and this transaction's subtransactions, finished or not, report in progress
/// until it commits. The `CASE` keeps `txid_status` to the rows at or below zero.
const WRITTEN_HERE: &str = "CASE WHEN pg_catalog.age(t.xmin) <= 0 \
     THEN pg_catalog.txid_status(pg_catalog.txid_current() - pg_catalog.age(t.xmin)) = 'in progress' \
     ELSE false END";

/// The tables of `pg_catalog`, whether each is shared across databases, and whether each has an
/// `oid` column naming the object its row describes.
const CATALOG_TABLES_SQL: &str = "SELECT c.oid, c.relname::text, c.relisshared, \
     EXISTS (SELECT 1 FROM pg_catalog.pg_attribute a \
             WHERE a.attrelid = c.oid AND a.attname = 'oid' AND NOT a.attisdropped) \
     FROM pg_catalog.pg_class c \
     WHERE c.relnamespace = 'pg_catalog'::pg_catalog.regnamespace AND c.relkind = 'r' \
     ORDER BY c.relname";

/// Catalogs whose rows belong to another object, with the expressions naming that object's
/// catalog and id for `pg_identify_object`. `pg_enum` has an `oid` of its own, but an enum label
/// is not an object `pg_identify_object` resolves, so its rows are resolved to their type.
const REFERENCING_CATALOGS: &[(&str, &str, &str)] = &[
    (
        "pg_aggregate",
        "'pg_catalog.pg_proc'::pg_catalog.regclass",
        "t.aggfnoid::pg_catalog.oid",
    ),
    (
        "pg_attribute",
        "'pg_catalog.pg_class'::pg_catalog.regclass",
        "t.attrelid",
    ),
    ("pg_depend", "t.classid", "t.objid"),
    ("pg_description", "t.classoid", "t.objoid"),
    (
        "pg_enum",
        "'pg_catalog.pg_type'::pg_catalog.regclass",
        "t.enumtypid",
    ),
    (
        "pg_foreign_table",
        "'pg_catalog.pg_class'::pg_catalog.regclass",
        "t.ftrelid",
    ),
    (
        "pg_index",
        "'pg_catalog.pg_class'::pg_catalog.regclass",
        "t.indexrelid",
    ),
    (
        "pg_inherits",
        "'pg_catalog.pg_class'::pg_catalog.regclass",
        "t.inhrelid",
    ),
    ("pg_init_privs", "t.classoid", "t.objoid"),
    (
        "pg_partitioned_table",
        "'pg_catalog.pg_class'::pg_catalog.regclass",
        "t.partrelid",
    ),
    (
        "pg_range",
        "'pg_catalog.pg_type'::pg_catalog.regclass",
        "t.rngtypid",
    ),
    ("pg_seclabel", "t.classoid", "t.objoid"),
    (
        "pg_sequence",
        "'pg_catalog.pg_class'::pg_catalog.regclass",
        "t.seqrelid",
    ),
    ("pg_shdepend", "t.classid", "t.objid"),
    (
        "pg_statistic",
        "'pg_catalog.pg_class'::pg_catalog.regclass",
        "t.starelid",
    ),
    (
        "pg_statistic_ext_data",
        "'pg_catalog.pg_statistic_ext'::pg_catalog.regclass",
        "t.stxoid",
    ),
    (
        "pg_subscription_rel",
        "'pg_catalog.pg_class'::pg_catalog.regclass",
        "t.srrelid",
    ),
    (
        "pg_ts_config_map",
        "'pg_catalog.pg_ts_config'::pg_catalog.regclass",
        "t.mapcfg",
    ),
];

/// Build the query listing every object the current transaction created or changed whose schema
/// is not the one in `$1`, from every table of `pg_catalog`.
///
/// Each catalog row this transaction wrote is resolved with `pg_identify_object` to the object
/// it describes: the row's own object where the catalog has an `oid` column, or the object the
/// row belongs to (a column's table, a dependency's object, a comment's object). An object with no
/// schema, such as an extension, a role, a database or a cast, is listed, and so is a row of a
/// shared catalog or of a catalog this build does not know, since neither can be placed in the
/// store's schema. Toast storage Postgres creates for the store's own tables lives in `pg_toast`
/// and is not listed.
async fn objects_outside_schema_sql(transaction: &Transaction<'_>) -> Result<String, StorageError> {
    let rows = transaction
        .query_typed(CATALOG_TABLES_SQL, &[])
        .await
        .map_err(driver(PACK_MIGRATE))?;
    let mut branches = Vec::with_capacity(rows.len());
    for row in &rows {
        let catalog_oid: u32 = row.try_get(0).map_err(driver(PACK_MIGRATE))?;
        let catalog: String = row.try_get(1).map_err(driver(PACK_MIGRATE))?;
        let shared: bool = row.try_get(2).map_err(driver(PACK_MIGRATE))?;
        let has_oid: bool = row.try_get(3).map_err(driver(PACK_MIGRATE))?;
        let table = format!("pg_catalog.{}", quote_ident(&catalog));
        let reference = match REFERENCING_CATALOGS
            .iter()
            .find(|(name, _, _)| *name == catalog)
        {
            Some((_, class_id, object_id)) => {
                Some(((*class_id).to_owned(), (*object_id).to_owned()))
            }
            None if has_oid && !shared => {
                Some((format!("{catalog_oid}::pg_catalog.oid"), "t.oid".to_owned()))
            }
            None => None,
        };
        branches.push(match reference {
            Some((class_id, object_id)) => format!(
                "SELECT i.type, COALESCE(i.schema, CASE WHEN i.type = 'schema' THEN i.identity END), i.identity \
                 FROM (SELECT {class_id} AS class_id, {object_id} AS object_id \
                       FROM {table} t WHERE {WRITTEN_HERE} OFFSET 0) AS w \
                 CROSS JOIN LATERAL pg_catalog.pg_identify_object(w.class_id, w.object_id, 0) AS i"
            ),
            None => format!(
                "SELECT 'row in pg_catalog.{}'::text, NULL::text, NULL::text FROM {table} t WHERE {WRITTEN_HERE}",
                catalog.replace('\'', "''")
            ),
        });
    }
    if branches.is_empty() {
        return Err(StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: PACK_MIGRATE.into(),
            message: "no pg_catalog tables were listed, so the schema boundary of a pack migration cannot be checked".to_owned(),
        });
    }
    Ok(format!(
        "SELECT touched.kind, touched.namespace, touched.name FROM ({}) AS touched(kind, namespace, name) \
         WHERE touched.namespace IS DISTINCT FROM $1 \
           AND touched.namespace IS DISTINCT FROM 'pg_toast' \
         ORDER BY 1, 2, 3",
        branches.join(" UNION ALL ")
    ))
}

/// Refuse a pack migration that created or changed an object outside the store's schema.
///
/// Runs inside the migration transaction right after the migration's text, so a refusal rolls
/// the migration back with every other pending migration of the call. Rows written inside a
/// subtransaction (a PL/pgSQL block with an exception handler) are listed too. An object the
/// migration dropped leaves no catalog row to read, so a drop outside the schema is not listed.
async fn refuse_objects_outside_schema(
    transaction: &Transaction<'_>,
    audit: &str,
    schema: &str,
    pack: &str,
    migration: &PackPostgresMigration,
) -> Result<(), StorageError> {
    let rows = transaction
        .query_typed(audit, &[(&schema, Type::TEXT)])
        .await
        .map_err(driver(PACK_MIGRATE))?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut touched = Vec::with_capacity(rows.len());
    for row in &rows {
        let kind: String = row.try_get(0).map_err(driver(PACK_MIGRATE))?;
        let name: Option<String> = row.try_get(2).map_err(driver(PACK_MIGRATE))?;
        touched.push(match name {
            Some(name) => format!("{kind} {name}"),
            None => kind,
        });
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
    ///   created. After each one the store reads every table of `pg_catalog`
    ///   and refuses, rolling back every pending migration of the call, when
    ///   the migration, or a subtransaction inside it, created or changed an
    ///   object outside the store's schema or an object with no schema (an
    ///   extension, a role, a cast). A dropped object leaves no catalog row,
    ///   so this read does not see a drop outside the schema.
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

        let transaction = self.write_transaction(PACK_MIGRATE).await?;
        acquire_migration_lock(&transaction, &schema, PACK_MIGRATE).await?;
        transaction
            .batch_execute("SET LOCAL search_path = pg_catalog")
            .await
            .map_err(driver(PACK_MIGRATE))?;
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
            return Err(ledger_refusal(
                PACK_SCHEMA_VERSION_CHECK,
                format!(
                    "the schema holds pack {pack} migration {held_version}, which this build does not know"
                ),
            ));
        }

        let audit = objects_outside_schema_sql(&transaction).await?;
        for &(migration, version, ref checksum) in &prepared {
            if held.iter().any(|(v, _)| *v == version) {
                continue;
            }
            let rendered = render_schema_sql(migration.text, &schema);
            transaction
                .batch_execute(&rendered)
                .await
                .map_err(driver(PACK_MIGRATE))?;
            refuse_objects_outside_schema(&transaction, &audit, &schema, pack, migration).await?;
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
