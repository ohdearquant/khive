//! One schema of a Postgres database opened as a khive store (ADR-228, slice 1).

use std::fmt;

use khive_storage::{validate_postgres_schema_name, PostgresUrl, StorageCapability, StorageError};
use tokio_postgres::types::Type;
use tokio_postgres::{Client, Transaction};

use crate::connect::{connect, settings};
use crate::schema::{
    advisory_key, ledger_ddl, ledger_name, quote_ident, Migration, LEDGER_TABLE, MIGRATIONS,
};

const MIGRATE: &str = "postgres_migrate";
const SCHEMA_VERSION_CHECK: &str = "postgres_schema_version";
const DROP_SCHEMA: &str = "drop_schema_checked";
/// Bound on how long the drop waits for its table locks; local to the drop transaction.
const DROP_LOCK_TIMEOUT_SQL: &str = "SET LOCAL lock_timeout = '10s'";

/// Find any object outside schema `$1` that depends on an object inside schema `$1`,
/// excluding Postgres's internal `pg_toast` tables owned by tables in `$1`.
const EXTERNAL_DEPENDENTS_SQL: &str = "\
WITH target AS ( \
    SELECT oid AS nsp_oid FROM pg_catalog.pg_namespace WHERE nspname = $1 \
), \
owned AS ( \
    SELECT 'pg_catalog.pg_namespace'::regclass AS classid, nsp_oid AS objid FROM target \
    UNION ALL \
    SELECT 'pg_catalog.pg_class'::regclass, c.oid \
    FROM pg_catalog.pg_class c, target WHERE c.relnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_proc'::regclass, p.oid \
    FROM pg_catalog.pg_proc p, target WHERE p.pronamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_type'::regclass, t.oid \
    FROM pg_catalog.pg_type t, target WHERE t.typnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_constraint'::regclass, c.oid \
    FROM pg_catalog.pg_constraint c, target WHERE c.connamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_rewrite'::regclass, r.oid \
    FROM pg_catalog.pg_rewrite r \
    JOIN pg_catalog.pg_class c ON c.oid = r.ev_class, target \
    WHERE c.relnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_attrdef'::regclass, a.oid \
    FROM pg_catalog.pg_attrdef a \
    JOIN pg_catalog.pg_class c ON c.oid = a.adrelid, target \
    WHERE c.relnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_trigger'::regclass, tg.oid \
    FROM pg_catalog.pg_trigger tg \
    JOIN pg_catalog.pg_class c ON c.oid = tg.tgrelid, target \
    WHERE c.relnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_policy'::regclass, pol.oid \
    FROM pg_catalog.pg_policy pol \
    JOIN pg_catalog.pg_class c ON c.oid = pol.polrelid, target \
    WHERE c.relnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_default_acl'::regclass, a.oid \
    FROM pg_catalog.pg_default_acl a, target WHERE a.defaclnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_extension'::regclass, e.oid \
    FROM pg_catalog.pg_extension e, target WHERE e.extnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_operator'::regclass, o.oid \
    FROM pg_catalog.pg_operator o, target WHERE o.oprnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_opclass'::regclass, o.oid \
    FROM pg_catalog.pg_opclass o, target WHERE o.opcnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_opfamily'::regclass, o.oid \
    FROM pg_catalog.pg_opfamily o, target WHERE o.opfnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_collation'::regclass, c.oid \
    FROM pg_catalog.pg_collation c, target WHERE c.collnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_conversion'::regclass, c.oid \
    FROM pg_catalog.pg_conversion c, target WHERE c.connamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_ts_config'::regclass, c.oid \
    FROM pg_catalog.pg_ts_config c, target WHERE c.cfgnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_ts_dict'::regclass, c.oid \
    FROM pg_catalog.pg_ts_dict c, target WHERE c.dictnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_ts_parser'::regclass, c.oid \
    FROM pg_catalog.pg_ts_parser c, target WHERE c.prsnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_ts_template'::regclass, c.oid \
    FROM pg_catalog.pg_ts_template c, target WHERE c.tmplnamespace = target.nsp_oid \
    UNION ALL \
    SELECT 'pg_catalog.pg_statistic_ext'::regclass, s.oid \
    FROM pg_catalog.pg_statistic_ext s, target WHERE s.stxnamespace = target.nsp_oid \
) \
SELECT DISTINCT \
    COALESCE( \
        pg_catalog.pg_describe_object(d.classid, d.objid, d.objsubid), \
        d.classid::regclass::text || ':' || d.objid::text \
    ) AS dependent \
FROM pg_catalog.pg_depend d \
JOIN owned o \
  ON d.refclassid = o.classid \
 AND d.refobjid = o.objid \
WHERE NOT EXISTS ( \
    SELECT 1 FROM owned dep \
    WHERE dep.classid = d.classid \
      AND dep.objid = d.objid \
) \
AND NOT ( \
    d.deptype = 'i' \
    AND d.classid = 'pg_catalog.pg_class'::regclass \
    AND EXISTS ( \
        SELECT 1 FROM pg_catalog.pg_class tc \
        WHERE tc.oid = d.objid \
          AND tc.relkind = 't' \
          AND tc.relnamespace = 'pg_toast'::regnamespace \
    ) \
) \
ORDER BY dependent \
LIMIT 10";

/// How a store is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// The open applies every migration the schema lacks, each in its own transaction under
    /// the schema's advisory lock, and then checks the schema version.
    ReadWrite,
    /// The open runs no DDL and no repair and checks the schema version by reads alone; every
    /// transaction is `READ ONLY`, and a write is refused before it reaches the database.
    ReadOnly,
}

/// The file maintenance a SQLite store serves and a Postgres store refuses by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maintenance {
    CopyDatabase,
    WalPin,
    Checkpoint,
    VacuumCapacity,
}

impl Maintenance {
    /// The operation name the refusal carries.
    pub fn operation(self) -> &'static str {
        match self {
            Self::CopyDatabase => "copy_database",
            Self::WalPin => "wal_pin",
            Self::Checkpoint => "checkpoint",
            Self::VacuumCapacity => "vacuum_capacity",
        }
    }

    /// The named refusal of this operation on a Postgres store. No statement runs.
    pub fn refusal(self) -> StorageError {
        StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: self.operation().into(),
            message: "a SQLite file operation; a Postgres store does not serve it".to_owned(),
        }
    }
}

/// A Postgres store: one client, one schema, one mode. The client keeps no session state, so
/// the store works through a transaction-mode pooler.
pub struct PostgresStore {
    client: Client,
    schema: String,
    mode: OpenMode,
    identity: String,
}

impl fmt::Debug for PostgresStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresStore")
            .field("identity", &self.identity)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

fn driver(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(StorageCapability::Sql, operation, error)
}

fn schema_refusal(message: String) -> StorageError {
    StorageError::Conflict {
        capability: StorageCapability::Sql,
        operation: SCHEMA_VERSION_CHECK.into(),
        message,
    }
}

/// The refusal of a write on a store opened read-only, or none.
pub(crate) fn check_writable(mode: OpenMode, operation: &'static str) -> Result<(), StorageError> {
    match mode {
        OpenMode::ReadWrite => Ok(()),
        OpenMode::ReadOnly => Err(StorageError::Unsupported {
            capability: StorageCapability::Sql,
            operation: operation.into(),
            message: "the store is open read-only".to_owned(),
        }),
    }
}

/// The refusal when the drop confirmation string is not exactly the store's schema name.
pub(crate) fn check_drop_confirmation(schema: &str, confirm: &str) -> Result<(), StorageError> {
    if confirm == schema {
        Ok(())
    } else {
        Err(StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: DROP_SCHEMA.into(),
            message: format!("confirmation must exactly match schema name {schema:?}"),
        })
    }
}

/// Build the `LOCK TABLE ... IN ACCESS EXCLUSIVE MODE` statement for `tables` in `schema`,
/// preserving the caller's ordering and quoting every identifier. Returns `None` when `tables`
/// is empty.
pub(crate) fn lock_tables_sql(schema: &str, tables: &[String]) -> Option<String> {
    if tables.is_empty() {
        return None;
    }
    let quoted_schema = quote_ident(schema);
    let targets: Vec<String> = tables
        .iter()
        .map(|name| format!("{quoted_schema}.{}", quote_ident(name)))
        .collect();
    Some(format!(
        "LOCK TABLE {} IN ACCESS EXCLUSIVE MODE",
        targets.join(", ")
    ))
}

/// Build a `DROP <kind> <schema>.<name>, ... RESTRICT` statement quoting every identifier.
/// Returns `None` when `names` is empty.
pub(crate) fn drop_qualified_sql(kind: &str, schema: &str, names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let quoted_schema = quote_ident(schema);
    let targets: Vec<String> = names
        .iter()
        .map(|name| format!("{quoted_schema}.{}", quote_ident(name)))
        .collect();
    Some(format!("DROP {kind} {} RESTRICT", targets.join(", ")))
}

/// Build a `DROP ROUTINE <schema>.<name>(<identity_args>), ... RESTRICT` statement quoting every
/// schema and routine identifier. Returns `None` when `routines` is empty.
pub(crate) fn drop_routines_sql(schema: &str, routines: &[(String, String)]) -> Option<String> {
    if routines.is_empty() {
        return None;
    }
    let quoted_schema = quote_ident(schema);
    let targets: Vec<String> = routines
        .iter()
        .map(|(name, args)| format!("{quoted_schema}.{}({args})", quote_ident(name)))
        .collect();
    Some(format!("DROP ROUTINE {} RESTRICT", targets.join(", ")))
}

/// Drop a schema's contents by kind with `RESTRICT` semantics inside an open transaction, then
/// drop the schema itself with `RESTRICT`. Never issues `CASCADE`.
async fn drop_schema_contents_restrict(
    transaction: &Transaction<'_>,
    schema: &str,
) -> Result<(), StorageError> {
    // 1. Views and materialized views.
    let view_rows = transaction
        .query_typed(
            "SELECT c.relkind::text, c.relname::text \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
             WHERE n.nspname = $1 \
               AND c.relkind IN ('v', 'm') \
             ORDER BY c.relname::text COLLATE \"C\"",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(DROP_SCHEMA))?;
    let mut views = Vec::new();
    let mut matviews = Vec::new();
    for row in view_rows {
        let kind = row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?;
        let name = row.try_get::<_, String>(1).map_err(driver(DROP_SCHEMA))?;
        if kind == "m" {
            matviews.push(name);
        } else {
            views.push(name);
        }
    }
    if let Some(sql) = drop_qualified_sql("VIEW", schema, &views) {
        transaction
            .batch_execute(&sql)
            .await
            .map_err(driver(DROP_SCHEMA))?;
    }
    if let Some(sql) = drop_qualified_sql("MATERIALIZED VIEW", schema, &matviews) {
        transaction
            .batch_execute(&sql)
            .await
            .map_err(driver(DROP_SCHEMA))?;
    }

    // 2. Ordinary and partitioned tables in one statement so mutual foreign keys go together
    //    (partitions go with their parents), then any remaining foreign tables.
    let table_rows = transaction
        .query_typed(
            "SELECT c.relname::text \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
             WHERE n.nspname = $1 \
               AND c.relkind IN ('r', 'p') \
             ORDER BY c.relname::text COLLATE \"C\"",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(DROP_SCHEMA))?;
    let mut tables = Vec::with_capacity(table_rows.len());
    for row in table_rows {
        tables.push(row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?);
    }
    if let Some(sql) = drop_qualified_sql("TABLE", schema, &tables) {
        transaction
            .batch_execute(&sql)
            .await
            .map_err(driver(DROP_SCHEMA))?;
    }

    let foreign_rows = transaction
        .query_typed(
            "SELECT c.relname::text \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
             WHERE n.nspname = $1 \
               AND c.relkind = 'f' \
             ORDER BY c.relname::text COLLATE \"C\"",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(DROP_SCHEMA))?;
    let mut foreign_tables = Vec::with_capacity(foreign_rows.len());
    for row in foreign_rows {
        foreign_tables.push(row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?);
    }
    if let Some(sql) = drop_qualified_sql("FOREIGN TABLE", schema, &foreign_tables) {
        transaction
            .batch_execute(&sql)
            .await
            .map_err(driver(DROP_SCHEMA))?;
    }

    // 3. Functions, procedures, aggregates, and window functions.
    let routine_rows = transaction
        .query_typed(
            "SELECT p.proname::text, pg_catalog.pg_get_function_identity_arguments(p.oid) \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_proc p ON p.pronamespace = n.oid \
             WHERE n.nspname = $1 \
               AND p.prokind IN ('f', 'p', 'a', 'w') \
             ORDER BY p.proname::text COLLATE \"C\", p.oid",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(DROP_SCHEMA))?;
    let mut routines = Vec::with_capacity(routine_rows.len());
    for row in routine_rows {
        let name = row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?;
        let args = row.try_get::<_, String>(1).map_err(driver(DROP_SCHEMA))?;
        routines.push((name, args));
    }
    if let Some(sql) = drop_routines_sql(schema, &routines) {
        transaction
            .batch_execute(&sql)
            .await
            .map_err(driver(DROP_SCHEMA))?;
    }

    // 4. Types and domains that are not the row type of a relation, not an auto-created array
    //    type, and not an auto-created multirange type.
    let type_rows = transaction
        .query_typed(
            "SELECT t.typname::text \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_type t ON t.typnamespace = n.oid \
             LEFT JOIN pg_catalog.pg_class c ON c.oid = t.typrelid \
             WHERE n.nspname = $1 \
               AND (t.typrelid = 0 OR c.relkind = 'c') \
               AND NOT EXISTS ( \
                   SELECT 1 FROM pg_catalog.pg_type elem WHERE elem.typarray = t.oid \
               ) \
               AND NOT EXISTS ( \
                   SELECT 1 FROM pg_catalog.pg_range r WHERE r.rngmultitypid = t.oid \
               ) \
             ORDER BY t.typname::text COLLATE \"C\"",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(DROP_SCHEMA))?;
    let mut types = Vec::with_capacity(type_rows.len());
    for row in type_rows {
        types.push(row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?);
    }
    if let Some(sql) = drop_qualified_sql("TYPE", schema, &types) {
        transaction
            .batch_execute(&sql)
            .await
            .map_err(driver(DROP_SCHEMA))?;
    }

    // 5. Standalone sequences that remain (owned sequences went with their tables).
    let seq_rows = transaction
        .query_typed(
            "SELECT c.relname::text \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
             WHERE n.nspname = $1 \
               AND c.relkind = 'S' \
             ORDER BY c.relname::text COLLATE \"C\"",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(DROP_SCHEMA))?;
    let mut sequences = Vec::with_capacity(seq_rows.len());
    for row in seq_rows {
        sequences.push(row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?);
    }
    if let Some(sql) = drop_qualified_sql("SEQUENCE", schema, &sequences) {
        transaction
            .batch_execute(&sql)
            .await
            .map_err(driver(DROP_SCHEMA))?;
    }

    // 6. The schema itself, refusing if anything remains.
    transaction
        .batch_execute(&format!("DROP SCHEMA {} RESTRICT", quote_ident(schema)))
        .await
        .map_err(driver(DROP_SCHEMA))
}

/// Whether the ledger rows a schema holds are exactly this build's migrations: each one
/// applied, with the checksum of its text, and none this build does not know.
pub(crate) fn check_versions(held: &[(i64, String)]) -> Result<(), StorageError> {
    for migration in MIGRATIONS {
        match held
            .iter()
            .find(|(version, _)| *version == migration.version)
        {
            None => {
                return Err(schema_refusal(format!(
                    "migration {} ({}) is not applied to the schema; open it read-write once",
                    migration.version, migration.name
                )))
            }
            Some((_, checksum)) if *checksum != migration.checksum() => {
                return Err(schema_refusal(format!(
                    "migration {} ({}) was applied from other text than this build holds",
                    migration.version, migration.name
                )))
            }
            Some(_) => {}
        }
    }
    if let Some((version, _)) = held
        .iter()
        .find(|(version, _)| !MIGRATIONS.iter().any(|m| m.version == *version))
    {
        return Err(schema_refusal(format!(
            "the schema holds migration {version}, which this build does not know"
        )));
    }
    Ok(())
}

impl PostgresStore {
    /// Open `schema` of the database `url` names. The schema name is checked first, and no
    /// error carries the URL's password or any of its query parameter values.
    pub async fn open(
        url: &PostgresUrl,
        schema: &str,
        mode: OpenMode,
    ) -> Result<Self, StorageError> {
        validate_postgres_schema_name(schema).map_err(|error| StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: "postgres_open".into(),
            message: error.to_string(),
        })?;
        let client = connect(&settings(url)?).await?;
        let mut store = Self {
            client,
            schema: schema.to_owned(),
            mode,
            identity: format!("postgres://{}#{schema}", url.server_identity()),
        };
        if mode == OpenMode::ReadWrite {
            for migration in MIGRATIONS {
                store.apply(migration).await?;
            }
        }
        store.verify_schema().await?;
        Ok(store)
    }

    /// The schema every table of this store is qualified with.
    pub fn schema(&self) -> &str {
        &self.schema
    }

    pub fn mode(&self) -> OpenMode {
        self.mode
    }

    /// What tells this store apart from another: `postgres://host:port/database#schema`,
    /// without the user or the password.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// A `READ ONLY` transaction, in either mode.
    pub async fn read_transaction(&mut self) -> Result<Transaction<'_>, StorageError> {
        self.client
            .build_transaction()
            .read_only(true)
            .start()
            .await
            .map_err(driver("postgres_read"))
    }

    /// A `READ COMMITTED` transaction that may write. A store opened read-only refuses it
    /// before anything reaches the database.
    pub async fn write_transaction(
        &mut self,
        operation: &'static str,
    ) -> Result<Transaction<'_>, StorageError> {
        check_writable(self.mode, operation)?;
        self.client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::ReadCommitted)
            .start()
            .await
            .map_err(driver(operation))
    }

    /// The ledger rows the schema holds, by version: version and checksum.
    pub async fn applied_migrations(&mut self) -> Result<Vec<(i64, String)>, StorageError> {
        let ledger = ledger_name(&self.schema);
        let transaction = self.read_transaction().await?;
        let present = transaction
            .query_typed(
                "SELECT to_regclass($1) IS NOT NULL",
                &[(&ledger, Type::TEXT)],
            )
            .await
            .map_err(driver(SCHEMA_VERSION_CHECK))?;
        let present = match present.first() {
            Some(row) => row
                .try_get::<_, bool>(0)
                .map_err(driver(SCHEMA_VERSION_CHECK))?,
            None => false,
        };
        let mut held = Vec::new();
        if present {
            let rows = transaction
                .query_typed(
                    &format!("SELECT version, checksum FROM {ledger} ORDER BY version"),
                    &[],
                )
                .await
                .map_err(driver(SCHEMA_VERSION_CHECK))?;
            for row in rows {
                held.push((
                    row.try_get::<_, i64>(0)
                        .map_err(driver(SCHEMA_VERSION_CHECK))?,
                    row.try_get::<_, String>(1)
                        .map_err(driver(SCHEMA_VERSION_CHECK))?,
                ));
            }
        }
        transaction
            .commit()
            .await
            .map_err(driver(SCHEMA_VERSION_CHECK))?;
        Ok(held)
    }

    async fn verify_schema(&mut self) -> Result<(), StorageError> {
        let held = self.applied_migrations().await?;
        if held.is_empty() {
            return Err(schema_refusal(
                "the schema holds no khive migration; open it read-write once".to_owned(),
            ));
        }
        check_versions(&held)
    }

    /// Apply one migration unless the ledger holds it. The transaction first takes the
    /// schema's advisory lock, so a second runner waits, then finds the row and applies
    /// nothing. The schema is created only when absent, so a role that may not create schemas
    /// can migrate one made for it.
    async fn apply(&mut self, migration: &Migration) -> Result<(), StorageError> {
        let schema = self.schema.clone();
        let key = advisory_key(&schema);
        let checksum = migration.checksum();
        let transaction = self.client.transaction().await.map_err(driver(MIGRATE))?;
        transaction
            .query_typed("SELECT pg_advisory_xact_lock($1)", &[(&key, Type::INT8)])
            .await
            .map_err(driver(MIGRATE))?;
        let exists = transaction
            .query_typed(
                "SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = $1",
                &[(&schema, Type::TEXT)],
            )
            .await
            .map_err(driver(MIGRATE))?;
        if exists.is_empty() {
            transaction
                .batch_execute(&format!("CREATE SCHEMA {}", quote_ident(&schema)))
                .await
                .map_err(driver(MIGRATE))?;
        }
        let ledger = ledger_name(&schema);
        let has_ledger = transaction
            .query_typed(
                "SELECT to_regclass($1) IS NOT NULL",
                &[(&ledger, Type::TEXT)],
            )
            .await
            .map_err(driver(MIGRATE))?
            .first()
            .map(|row| row.try_get::<_, bool>(0))
            .transpose()
            .map_err(driver(MIGRATE))?
            .unwrap_or(false);
        if !has_ledger {
            transaction
                .batch_execute(&ledger_ddl(&schema))
                .await
                .map_err(driver(MIGRATE))?;
        }
        let held = transaction
            .query_typed(
                &format!("SELECT checksum FROM {ledger} WHERE version = $1"),
                &[(&migration.version, Type::INT8)],
            )
            .await
            .map_err(driver(MIGRATE))?;
        if held.is_empty() {
            transaction
                .batch_execute(&migration.render(&schema))
                .await
                .map_err(driver(MIGRATE))?;
            transaction
                .query_typed(
                    &format!("INSERT INTO {ledger} (version, name, checksum) VALUES ($1, $2, $3)"),
                    &[
                        (&migration.version, Type::INT8),
                        (&migration.name, Type::TEXT),
                        (&checksum, Type::TEXT),
                    ],
                )
                .await
                .map_err(driver(MIGRATE))?;
        }
        transaction.commit().await.map_err(driver(MIGRATE))
    }

    /// Drop this store's schema safely, for deleting one tenant.
    ///
    /// Refuses before making any change when:
    /// - the store was opened read-only (`StorageError::Unsupported`);
    /// - `confirm` is not exactly this store's schema name (`StorageError::InvalidInput`);
    /// - the schema does not exist or does not hold the khive migration ledger table
    ///   (`StorageError::Conflict`);
    /// - any object outside the schema depends on an object inside it (`StorageError::Conflict`).
    ///
    /// Inside one `READ COMMITTED` transaction, this takes the same transaction-scoped advisory
    /// lock the migrator takes, verifies the ledger table, locks every ordinary and partitioned
    /// table in the schema `IN ACCESS EXCLUSIVE MODE` in name order, checks `pg_depend` for
    /// external dependents, and then drops the schema's contents by kind with `RESTRICT`
    /// semantics, never a schema-level `CASCADE`:
    ///
    /// 1. views and materialized views (`DROP VIEW` / `DROP MATERIALIZED VIEW ... RESTRICT`);
    /// 2. ordinary, partitioned, and foreign tables (`DROP TABLE` / `DROP FOREIGN TABLE ...
    ///    RESTRICT`);
    /// 3. functions, procedures, aggregates, and window functions (`DROP ROUTINE ... RESTRICT`);
    /// 4. standalone types and domains (`DROP TYPE ... RESTRICT`);
    /// 5. remaining sequences (`DROP SEQUENCE ... RESTRICT`; owned sequences go with their
    ///    tables);
    /// 6. the schema itself (`DROP SCHEMA <schema> RESTRICT`).
    ///
    /// Because every `DROP` statement uses `RESTRICT`, an external dependent on a function, type,
    /// or sequence committed after the up-front dependency check makes the corresponding `DROP`
    /// statement fail, rolling back the whole transaction with nothing dropped. Likewise, an
    /// object kind this six-step order does not handle, or an ordering it cannot satisfy (for
    /// example, a function whose argument is a table's row type), fails closed as a driver error
    /// from the failing `RESTRICT` statement with nothing dropped.
    ///
    /// Locking every table before the dependency check closes the race for external dependents
    /// on tables (such as views, materialized views, foreign keys, and SQL-standard functions
    /// referencing tables), which is where a tenant's data and anything derived from it live:
    /// creating such a dependent takes a lock on the table that conflicts with `ACCESS EXCLUSIVE`,
    /// so any concurrent creator either commits before the lock is acquired (and is then seen by
    /// the `READ COMMITTED` dependency check) or waits until the drop commits and fails.
    ///
    /// The table locks wait at most ten seconds (`SET LOCAL lock_timeout`), so a long reader on
    /// one table cannot leave a queued `ACCESS EXCLUSIVE` request blocking that tenant's later
    /// readers. When the wait times out, or when Postgres aborts this transaction to break a
    /// deadlock with a writer that holds row locks in another order, the call returns a driver
    /// error and nothing is dropped; calling it again is the remedy.
    ///
    /// Note that an outside function whose string body names an object in this schema is never
    /// recorded as a dependent by Postgres.
    pub async fn drop_schema_checked(&mut self, confirm: &str) -> Result<(), StorageError> {
        self.drop_schema_checked_inner(confirm, true).await
    }

    /// Runs `drop_schema_checked` without the up-front `pg_depend` external-dependents check.
    ///
    /// Exists only so integration tests can show that the final `RESTRICT` drop statements refuse
    /// external dependents on their own without relying on a timing race.
    #[doc(hidden)]
    pub async fn drop_schema_checked_skipping_dependents_check_for_tests(
        &mut self,
        confirm: &str,
    ) -> Result<(), StorageError> {
        self.drop_schema_checked_inner(confirm, false).await
    }

    async fn drop_schema_checked_inner(
        &mut self,
        confirm: &str,
        check_external_dependents: bool,
    ) -> Result<(), StorageError> {
        check_writable(self.mode, DROP_SCHEMA)?;
        check_drop_confirmation(&self.schema, confirm)?;

        let schema = self.schema.clone();
        let key = advisory_key(&schema);
        let transaction = self.write_transaction(DROP_SCHEMA).await?;
        transaction
            .query_typed("SELECT pg_advisory_xact_lock($1)", &[(&key, Type::INT8)])
            .await
            .map_err(driver(DROP_SCHEMA))?;

        let ledger_rows = transaction
            .query_typed(
                "SELECT 1 \
                 FROM pg_catalog.pg_namespace n \
                 JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
                 WHERE n.nspname = $1 \
                   AND c.relname = $2 \
                   AND c.relkind IN ('r', 'p')",
                &[(&schema, Type::TEXT), (&LEDGER_TABLE, Type::TEXT)],
            )
            .await
            .map_err(driver(DROP_SCHEMA))?;
        if ledger_rows.is_empty() {
            return Err(StorageError::Conflict {
                capability: StorageCapability::Sql,
                operation: DROP_SCHEMA.into(),
                message: format!(
                    "schema {schema:?} does not hold the khive migration ledger table \
                     ({LEDGER_TABLE})"
                ),
            });
        }

        // Lock every ordinary and partitioned table in name order before reading pg_depend so
        // no concurrent session can commit a new external dependent on a table before the drop.
        let table_rows = transaction
            .query_typed(
                "SELECT c.relname::text \
                 FROM pg_catalog.pg_namespace n \
                 JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
                 WHERE n.nspname = $1 \
                   AND c.relkind IN ('r', 'p') \
                 ORDER BY c.relname::text COLLATE \"C\"",
                &[(&schema, Type::TEXT)],
            )
            .await
            .map_err(driver(DROP_SCHEMA))?;
        let mut table_names = Vec::with_capacity(table_rows.len());
        for row in table_rows {
            table_names.push(row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?);
        }
        if let Some(lock_sql) = lock_tables_sql(&schema, &table_names) {
            transaction
                .batch_execute(DROP_LOCK_TIMEOUT_SQL)
                .await
                .map_err(driver(DROP_SCHEMA))?;
            transaction
                .batch_execute(&lock_sql)
                .await
                .map_err(driver(DROP_SCHEMA))?;
        }

        if check_external_dependents {
            let dependent_rows = transaction
                .query_typed(EXTERNAL_DEPENDENTS_SQL, &[(&schema, Type::TEXT)])
                .await
                .map_err(driver(DROP_SCHEMA))?;
            if !dependent_rows.is_empty() {
                let mut dependents = Vec::with_capacity(dependent_rows.len());
                for row in dependent_rows {
                    dependents.push(row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?);
                }
                return Err(StorageError::Conflict {
                    capability: StorageCapability::Sql,
                    operation: DROP_SCHEMA.into(),
                    message: format!(
                        "schema {schema:?} has external dependents: {}",
                        dependents.join(", ")
                    ),
                });
            }
        }

        if let Err(err) = drop_schema_contents_restrict(&transaction, &schema).await {
            let _ = transaction.rollback().await;
            return Err(err);
        }
        transaction.commit().await.map_err(driver(DROP_SCHEMA))
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
