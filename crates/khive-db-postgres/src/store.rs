//! One schema of a Postgres database opened as a khive store (ADR-228, slice 1).

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use khive_storage::{validate_postgres_schema_name, PostgresUrl, StorageCapability, StorageError};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, Row, Transaction};

use crate::connect::{connect, settings_with_options, OpenOptions, Settings};
use crate::schema::{
    advisory_key, ledger_ddl, ledger_name, quote_ident, Migration, LEDGER_TABLE, MIGRATIONS,
};
use crate::writer_claim::{verify_writer_claim_in_tx, writer_claim_lost_error, WriterClaimCell};

const MIGRATE: &str = "postgres_migrate";
const CREATE_SCHEMA: &str = "postgres_create_schema";
const SCHEMA_VERSION_CHECK: &str = "postgres_schema_version";
const DROP_SCHEMA: &str = "drop_schema_checked";
/// Bound on how long the drop waits for its table locks; local to the drop transaction.
const DROP_LOCK_TIMEOUT_SQL: &str = "SET LOCAL lock_timeout = '10s'";
/// Savepoint name reused for each `DROP ... RESTRICT` attempt inside the drop transaction.
const DROP_STEP_SAVEPOINT: &str = "khive_drop_step";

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
    conn: PgConnection,
    schema: String,
    mode: OpenMode,
    identity: String,
}

/// One client, the settings it was opened with and its abandoned-transaction mark: what a pool
/// keeps between checkouts. It holds no schema, mode, identity or writer claim. A checkout dresses
/// it in the asking handle's binding as a [`PostgresStore`], and the pool takes the binding off
/// again when the connection comes back, so a connection serves any binding of its pool.
pub(crate) struct PgConnection {
    client: Client,
    settings: Settings,
    /// Set when a transaction on this client may still be open or unresolved.
    abandoned_transaction: AtomicBool,
}

impl PgConnection {
    /// Open a client with `settings`. Sends nothing after the connection's own startup.
    pub(crate) async fn connect(settings: Settings) -> Result<Self, StorageError> {
        let client = connect(&settings).await?;
        Ok(Self {
            client,
            settings,
            abandoned_transaction: AtomicBool::new(false),
        })
    }

    pub(crate) fn settings(&self) -> &Settings {
        &self.settings
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    pub(crate) fn has_abandoned_transaction(&self) -> bool {
        self.abandoned_transaction.load(Ordering::Acquire)
    }

    /// Roll back a transaction left open or unresolved on this client, if marked.
    ///
    /// Keeps the mark set across the `ROLLBACK` await so dropping this future mid-await leaves
    /// the connection marked for healing or discard. Clears the mark only after the server
    /// answers `ROLLBACK` with `Ok(())`.
    ///
    /// Returns `true` when the connection is clean (either not marked or the rollback succeeded),
    /// and `false` when rollback failed and the connection must be discarded.
    pub(crate) async fn roll_back_abandoned_transaction(&self) -> bool {
        if !self.has_abandoned_transaction() {
            return true;
        }
        if self.client.batch_execute("ROLLBACK").await.is_err() {
            return false;
        }
        self.abandoned_transaction.store(false, Ordering::Release);
        true
    }
}

impl fmt::Debug for PostgresStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresStore")
            .field("identity", &self.identity)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

pub(crate) fn driver(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(StorageCapability::Sql, operation, error)
}

pub(crate) fn ledger_refusal(operation: &'static str, message: String) -> StorageError {
    StorageError::Conflict {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message,
    }
}

fn schema_refusal(message: String) -> StorageError {
    ledger_refusal(SCHEMA_VERSION_CHECK, message)
}

/// The refusal of [`PostgresStore::create`] on a schema that already exists.
fn schema_exists_refusal() -> StorageError {
    ledger_refusal(CREATE_SCHEMA, "the schema already exists".to_owned())
}

/// The refusal of a write on a store opened read-only, or none.
/// Refuse a schema name the store does not open, before anything connects.
pub(crate) fn check_schema_name(schema: &str) -> Result<(), StorageError> {
    validate_postgres_schema_name(schema).map_err(|error| StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: "postgres_open".into(),
        message: error.to_string(),
    })
}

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

/// Whether `error` is a Postgres dependency-class error (SQLSTATE class `2B`, such as `2BP01`
/// `dependent_objects_still_exist`), which the fixpoint drop retries in a later pass.
fn is_dependency_error(error: &tokio_postgres::Error) -> bool {
    error
        .code()
        .is_some_and(|code| code.code().starts_with("2B"))
}

enum DropAttempt {
    Dropped,
    Dependent(tokio_postgres::Error),
}

struct DroppableObject {
    sql: String,
    table_name: Option<String>,
}

/// Execute one `DROP ... RESTRICT` statement inside its own savepoint within the open drop
/// transaction. Releases the savepoint on success, rolls back to and releases the savepoint on
/// a dependency-class error, and aborts immediately on any other error.
async fn try_drop_in_savepoint(
    transaction: &Transaction<'_>,
    sql: &str,
) -> Result<DropAttempt, StorageError> {
    transaction
        .batch_execute(&format!("SAVEPOINT {DROP_STEP_SAVEPOINT}"))
        .await
        .map_err(driver(DROP_SCHEMA))?;
    match transaction.batch_execute(sql).await {
        Ok(()) => {
            transaction
                .batch_execute(&format!("RELEASE SAVEPOINT {DROP_STEP_SAVEPOINT}"))
                .await
                .map_err(driver(DROP_SCHEMA))?;
            Ok(DropAttempt::Dropped)
        }
        Err(err) if is_dependency_error(&err) => {
            transaction
                .batch_execute(&format!("ROLLBACK TO SAVEPOINT {DROP_STEP_SAVEPOINT}"))
                .await
                .map_err(driver(DROP_SCHEMA))?;
            transaction
                .batch_execute(&format!("RELEASE SAVEPOINT {DROP_STEP_SAVEPOINT}"))
                .await
                .map_err(driver(DROP_SCHEMA))?;
            Ok(DropAttempt::Dependent(err))
        }
        Err(err) => Err(driver(DROP_SCHEMA)(err)),
    }
}

/// List every remaining top-level droppable object in `schema` in deterministic order: views,
/// materialized views, ordinary and partitioned tables, foreign tables, routines (by identity
/// arguments), domains, standalone types, and standalone sequences.
///
/// Objects automatically dropped by Postgres with a parent object in the same schema (partitions
/// of a same-schema partitioned table, sequences owned by a same-schema table, auto-generated
/// range/multirange constructor routines, row types of non-composite relations, array types, and
/// multirange types) are omitted so they are dropped together with their owner.
async fn list_remaining_objects(
    transaction: &Transaction<'_>,
    schema: &str,
) -> Result<Vec<DroppableObject>, StorageError> {
    let class_rows = transaction
        .query_typed(
            "SELECT c.relkind::text, c.relname::text \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
             WHERE n.nspname = $1 \
               AND c.relkind IN ('v', 'm', 'r', 'p', 'f', 'S') \
               AND NOT EXISTS ( \
                   SELECT 1 \
                   FROM pg_catalog.pg_depend d \
                   JOIN pg_catalog.pg_class rc ON rc.oid = d.refobjid \
                   WHERE d.classid = 'pg_catalog.pg_class'::regclass \
                     AND d.objid = c.oid \
                     AND d.refclassid = 'pg_catalog.pg_class'::regclass \
                     AND d.refobjid <> c.oid \
                     AND d.deptype IN ('a', 'i') \
                     AND rc.relnamespace = n.oid \
               ) \
             ORDER BY c.relname::text COLLATE \"C\"",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(DROP_SCHEMA))?;

    let mut views = Vec::new();
    let mut matviews = Vec::new();
    let mut tables = Vec::new();
    let mut foreign_tables = Vec::new();
    let mut sequences = Vec::new();
    for row in class_rows {
        let kind = row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?;
        let name = row.try_get::<_, String>(1).map_err(driver(DROP_SCHEMA))?;
        match kind.as_str() {
            "v" => {
                if let Some(sql) = drop_qualified_sql("VIEW", schema, std::slice::from_ref(&name)) {
                    views.push(DroppableObject {
                        sql,
                        table_name: None,
                    });
                }
            }
            "m" => {
                if let Some(sql) =
                    drop_qualified_sql("MATERIALIZED VIEW", schema, std::slice::from_ref(&name))
                {
                    matviews.push(DroppableObject {
                        sql,
                        table_name: None,
                    });
                }
            }
            "r" | "p" => {
                if let Some(sql) = drop_qualified_sql("TABLE", schema, std::slice::from_ref(&name))
                {
                    tables.push(DroppableObject {
                        sql,
                        table_name: Some(name),
                    });
                }
            }
            "f" => {
                if let Some(sql) =
                    drop_qualified_sql("FOREIGN TABLE", schema, std::slice::from_ref(&name))
                {
                    foreign_tables.push(DroppableObject {
                        sql,
                        table_name: None,
                    });
                }
            }
            "S" => {
                if let Some(sql) =
                    drop_qualified_sql("SEQUENCE", schema, std::slice::from_ref(&name))
                {
                    sequences.push(DroppableObject {
                        sql,
                        table_name: None,
                    });
                }
            }
            _ => {}
        }
    }

    let routine_rows = transaction
        .query_typed(
            "SELECT p.proname::text, pg_catalog.pg_get_function_identity_arguments(p.oid) \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_proc p ON p.pronamespace = n.oid \
             WHERE n.nspname = $1 \
               AND p.prokind IN ('f', 'p', 'a', 'w') \
               AND NOT EXISTS ( \
                   SELECT 1 \
                   FROM pg_catalog.pg_depend d \
                   JOIN pg_catalog.pg_type rt ON rt.oid = d.refobjid \
                   WHERE d.classid = 'pg_catalog.pg_proc'::regclass \
                     AND d.objid = p.oid \
                     AND d.refclassid = 'pg_catalog.pg_type'::regclass \
                     AND d.deptype IN ('a', 'i') \
                     AND rt.typnamespace = n.oid \
               ) \
             ORDER BY p.proname::text COLLATE \"C\", p.oid",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(DROP_SCHEMA))?;
    let mut routines = Vec::with_capacity(routine_rows.len());
    for row in routine_rows {
        let name = row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?;
        let args = row.try_get::<_, String>(1).map_err(driver(DROP_SCHEMA))?;
        if let Some(sql) = drop_routines_sql(schema, &[(name, args)]) {
            routines.push(DroppableObject {
                sql,
                table_name: None,
            });
        }
    }

    let type_rows = transaction
        .query_typed(
            "SELECT t.typtype::text, t.typname::text \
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
    let mut domains = Vec::new();
    let mut types = Vec::new();
    for row in type_rows {
        let typtype = row.try_get::<_, String>(0).map_err(driver(DROP_SCHEMA))?;
        let name = row.try_get::<_, String>(1).map_err(driver(DROP_SCHEMA))?;
        if typtype == "d" {
            if let Some(sql) = drop_qualified_sql("DOMAIN", schema, std::slice::from_ref(&name)) {
                domains.push(DroppableObject {
                    sql,
                    table_name: None,
                });
            }
        } else if let Some(sql) = drop_qualified_sql("TYPE", schema, std::slice::from_ref(&name)) {
            types.push(DroppableObject {
                sql,
                table_name: None,
            });
        }
    }

    let total = views.len()
        + matviews.len()
        + tables.len()
        + foreign_tables.len()
        + routines.len()
        + domains.len()
        + types.len()
        + sequences.len();
    let mut objects = Vec::with_capacity(total);
    objects.extend(views);
    objects.extend(matviews);
    objects.extend(tables);
    objects.extend(foreign_tables);
    objects.extend(routines);
    objects.extend(domains);
    objects.extend(types);
    objects.extend(sequences);
    Ok(objects)
}

/// Drop a schema's contents with `RESTRICT` semantics via a savepoint-guarded fixpoint inside
/// one open transaction, then drop the schema itself with `RESTRICT`. Never issues `CASCADE`.
///
/// Each pass lists every remaining object of every supported kind and tries to drop each one
/// inside its own savepoint, retrying only dependency-class errors (SQLSTATE class `2B`). For
/// `N` objects in the schema, the loop runs at most `N` passes in the worst case before either
/// emptying the schema or stalling on the first remaining dependent object.
async fn drop_schema_contents_restrict(
    transaction: &Transaction<'_>,
    schema: &str,
) -> Result<(), StorageError> {
    loop {
        let objects = list_remaining_objects(transaction, schema).await?;
        if objects.is_empty() {
            break;
        }

        let mut dropped_any = false;
        let mut first_dep_err: Option<tokio_postgres::Error> = None;

        for object in &objects {
            match try_drop_in_savepoint(transaction, &object.sql).await? {
                DropAttempt::Dropped => dropped_any = true,
                DropAttempt::Dependent(err) => {
                    if first_dep_err.is_none() {
                        first_dep_err = Some(err);
                    }
                }
            }
        }

        if !dropped_any {
            // If two or more tables remain (for example, mutual foreign keys inside the schema),
            // try dropping them together with RESTRICT inside one savepoint before refusing.
            let remaining_tables: Vec<String> = objects
                .iter()
                .filter_map(|obj| obj.table_name.clone())
                .collect();
            if remaining_tables.len() >= 2 {
                if let Some(sql) = drop_qualified_sql("TABLE", schema, &remaining_tables) {
                    if matches!(
                        try_drop_in_savepoint(transaction, &sql).await?,
                        DropAttempt::Dropped
                    ) {
                        dropped_any = true;
                    }
                }
            }
        }

        if !dropped_any {
            if let Some(err) = first_dep_err {
                return Err(driver(DROP_SCHEMA)(err));
            }
            break;
        }
    }

    // The schema itself, refusing if any unlisted object remains.
    transaction
        .batch_execute(&format!("DROP SCHEMA {} RESTRICT", quote_ident(schema)))
        .await
        .map_err(driver(DROP_SCHEMA))
}

/// One expected migration entry for ledger verification.
pub(crate) struct ExpectedLedgerMigration<'a> {
    pub version: i64,
    pub name: &'a str,
    pub checksum: String,
}

/// Verify that `held` ledger rows match `expected` exactly: every expected
/// migration is present with its exact checksum, and no unknown version exists.
pub(crate) fn check_ledger_versions(
    operation: &'static str,
    subject_prefix: &str,
    expected: &[ExpectedLedgerMigration<'_>],
    held: &[(i64, String)],
) -> Result<(), StorageError> {
    for migration in expected {
        match held
            .iter()
            .find(|(version, _)| *version == migration.version)
        {
            None => {
                return Err(ledger_refusal(
                    operation,
                    format!(
                        "{subject_prefix}migration {} ({}) is not applied to the schema; open it read-write once",
                        migration.version, migration.name
                    ),
                ))
            }
            Some((_, checksum)) if *checksum != migration.checksum => {
                return Err(ledger_refusal(
                    operation,
                    format!(
                        "{subject_prefix}migration {} ({}) was applied from other text than this build holds",
                        migration.version, migration.name
                    ),
                ))
            }
            Some(_) => {}
        }
    }
    if let Some((version, _)) = held
        .iter()
        .find(|(version, _)| !expected.iter().any(|m| m.version == *version))
    {
        return Err(ledger_refusal(
            operation,
            format!(
                "the schema holds {subject_prefix}migration {version}, which this build does not know"
            ),
        ));
    }
    Ok(())
}

/// Take the transaction-scoped advisory lock for migrations of `schema`.
pub(crate) async fn acquire_migration_lock(
    transaction: &Transaction<'_>,
    schema: &str,
    operation: &'static str,
) -> Result<(), StorageError> {
    let key = advisory_key(schema);
    transaction
        .query_typed("SELECT pg_advisory_xact_lock($1)", &[(&key, Type::INT8)])
        .await
        .map_err(driver(operation))?;
    Ok(())
}

/// Return whether the schema-qualified relation `qualified_name` exists.
pub(crate) async fn relation_exists(
    transaction: &Transaction<'_>,
    qualified_name: &str,
    operation: &'static str,
) -> Result<bool, StorageError> {
    transaction
        .query_typed(
            "SELECT to_regclass($1) IS NOT NULL",
            &[(&qualified_name, Type::TEXT)],
        )
        .await
        .map_err(driver(operation))?
        .first()
        .map(|row| row.try_get::<_, bool>(0))
        .transpose()
        .map_err(driver(operation))
        .map(|present| present.unwrap_or(false))
}

/// Whether the ledger rows a schema holds are exactly this build's migrations: each one
/// applied, with the checksum of its text, and none this build does not know.
pub(crate) fn check_versions(held: &[(i64, String)]) -> Result<(), StorageError> {
    let expected: Vec<ExpectedLedgerMigration<'_>> = MIGRATIONS
        .iter()
        .map(|migration| ExpectedLedgerMigration {
            version: migration.version,
            name: migration.name,
            checksum: migration.checksum(),
        })
        .collect();
    check_ledger_versions(SCHEMA_VERSION_CHECK, "", &expected, held)
}

impl PostgresStore {
    /// Open `schema` of the database `url` names with default [`OpenOptions`]. The schema name
    /// is checked first, and no error carries the URL's password or any of its query parameter
    /// values.
    ///
    /// On a [`OpenMode::ReadWrite`] open, pending core schema migrations run without holding a
    /// writer claim: each migration is forward-only and idempotent, is serialized across
    /// concurrent openers by the schema's transaction-scoped advisory lock
    /// (`pg_advisory_xact_lock`), and runs before a handle can take a claim (migration 006 creates
    /// the claim table itself).
    pub async fn open(
        url: &PostgresUrl,
        schema: &str,
        mode: OpenMode,
    ) -> Result<Self, StorageError> {
        Self::open_with_options(url, schema, mode, &OpenOptions::default()).await
    }

    /// Open `schema` of the database `url` names with `options`. The schema name is checked
    /// first, then the options' root certificate file is read and parsed, all before connecting.
    /// No error carries the URL's password or any of its query parameter values.
    pub async fn open_with_options(
        url: &PostgresUrl,
        schema: &str,
        mode: OpenMode,
        options: &OpenOptions,
    ) -> Result<Self, StorageError> {
        Self::connect_and_migrate(url, schema, mode, options, false).await
    }

    /// Create `schema` in the database `url` names and open it read-write, refusing when the
    /// schema already exists, an empty one included.
    ///
    /// This is [`Self::open_with_options`] with [`OpenMode::ReadWrite`] and one guard: the first
    /// migration's transaction, under the schema's transaction-scoped advisory lock, refuses when
    /// `pg_namespace` holds the schema, and runs `CREATE SCHEMA` without `IF NOT EXISTS`, so a
    /// schema another session created first fails it with `42P06` and gets the same refusal. The
    /// refusal is [`StorageError::Conflict`] with operation `postgres_create_schema`; its
    /// transaction rolls back, so nothing is created or migrated, and the error carries no part of
    /// the URL. Two concurrent calls for one schema give one store and one refusal.
    pub async fn create(
        url: &PostgresUrl,
        schema: &str,
        options: &OpenOptions,
    ) -> Result<Self, StorageError> {
        Self::connect_and_migrate(url, schema, OpenMode::ReadWrite, options, true).await
    }

    async fn connect_and_migrate(
        url: &PostgresUrl,
        schema: &str,
        mode: OpenMode,
        options: &OpenOptions,
        create: bool,
    ) -> Result<Self, StorageError> {
        check_schema_name(schema)?;
        let settings = settings_with_options(url, options)?;
        let conn = PgConnection::connect(settings).await?;
        let mut store = Self {
            conn,
            schema: schema.to_owned(),
            mode,
            identity: Self::identity_for(url, schema),
        };
        if mode == OpenMode::ReadWrite {
            let mut require_absent = create;
            for migration in MIGRATIONS {
                store.apply_migration(migration, require_absent).await?;
                require_absent = false;
            }
        }
        store.verify_schema().await?;
        Ok(store)
    }

    /// What tells the store of `schema` in the database `url` names apart from another: the
    /// server, the database and the schema, never a password or a query parameter.
    pub(crate) fn identity_for(url: &PostgresUrl, schema: &str) -> String {
        format!("postgres://{}#{schema}", url.server_identity())
    }

    /// Dress a pooled connection in a handle's binding for one checkout. Sends nothing: the
    /// binding's schema was checked when the handle opened, once, not on every connection.
    pub(crate) fn from_connection(
        conn: PgConnection,
        schema: String,
        mode: OpenMode,
        identity: String,
    ) -> Self {
        Self {
            conn,
            schema,
            mode,
            identity,
        }
    }

    /// Take the binding off this store and keep the bare connection, for its pool.
    pub(crate) fn into_connection(self) -> PgConnection {
        self.conn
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

    pub(crate) fn client(&self) -> &Client {
        &self.conn.client
    }

    /// Record that a transaction on this client may still be open or unresolved.
    pub(crate) fn mark_abandoned_transaction(&self) {
        self.conn
            .abandoned_transaction
            .store(true, Ordering::Release);
    }

    /// Clear the abandoned-transaction mark once the server has confirmed the transaction ended.
    pub(crate) fn clear_abandoned_transaction(&self) {
        self.conn
            .abandoned_transaction
            .store(false, Ordering::Release);
    }

    pub(crate) fn has_abandoned_transaction(&self) -> bool {
        self.conn.has_abandoned_transaction()
    }

    /// Roll back a transaction left open or unresolved on this client, if marked, as
    /// [`PgConnection::roll_back_abandoned_transaction`] does.
    pub(crate) async fn roll_back_abandoned_transaction(&self) -> bool {
        self.conn.roll_back_abandoned_transaction().await
    }

    /// A `REPEATABLE READ`, `READ ONLY` transaction guarded by this store's abandoned-transaction
    /// flag. Every statement of the transaction reads the one snapshot its first statement takes,
    /// so a commit made between two statements of one read is not seen by the second.
    pub(crate) async fn begin_read_transaction(
        &mut self,
    ) -> Result<GuardedTransaction<'_>, StorageError> {
        self.mark_abandoned_transaction();
        let transaction = self
            .conn
            .client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(driver("postgres_read"))?;
        Ok(GuardedTransaction {
            transaction: Some(transaction),
            abandoned: &self.conn.abandoned_transaction,
        })
    }

    /// A `REPEATABLE READ`, `READ ONLY` transaction, in either mode, as
    /// [`Self::begin_read_transaction`] opens it. For tests only: the abandoned-transaction flag
    /// is cleared before the caller's statements run, so a cancelled caller leaves the
    /// connection's transaction unseen by the pool.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn read_transaction(&mut self) -> Result<Transaction<'_>, StorageError> {
        self.conn
            .abandoned_transaction
            .store(true, Ordering::Release);
        let transaction = self
            .conn
            .client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(driver("postgres_read"))?;
        self.conn
            .abandoned_transaction
            .store(false, Ordering::Release);
        Ok(transaction)
    }

    /// A `READ COMMITTED` transaction that may write without checking the handle's writer claim,
    /// guarded by this store's abandoned-transaction flag.
    /// Used by the claim lifecycle operations (`take`, `renew`, `release`) and by pack migrations
    /// (which serialize on the schema's transaction-scoped advisory lock).
    pub(crate) async fn write_transaction_unchecked(
        &mut self,
        operation: &'static str,
    ) -> Result<GuardedTransaction<'_>, StorageError> {
        check_writable(self.mode, operation)?;
        self.mark_abandoned_transaction();
        let transaction = self
            .conn
            .client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::ReadCommitted)
            .start()
            .await
            .map_err(driver(operation))?;
        Ok(GuardedTransaction {
            transaction: Some(transaction),
            abandoned: &self.conn.abandoned_transaction,
        })
    }

    /// A `READ COMMITTED` write transaction on a standalone store, guarded by this store's
    /// abandoned-transaction flag. A standalone store holds no writer claim, so none is checked;
    /// a write through a [`crate::PostgresStores`] handle checks that handle's claim instead.
    pub(crate) async fn begin_write_transaction(
        &mut self,
        operation: &'static str,
    ) -> Result<GuardedTransaction<'_>, StorageError> {
        self.begin_write_transaction_claimed(None, operation).await
    }

    /// A `READ COMMITTED` write transaction guarded by this store's abandoned-transaction flag,
    /// checking `claim` when one is given. The claim belongs to the handle that asked for the
    /// write, never to the connection, so a connection shared between handles checks only the
    /// claim of the handle writing through it.
    pub(crate) async fn begin_write_transaction_claimed(
        &mut self,
        claim: Option<&WriterClaimCell>,
        operation: &'static str,
    ) -> Result<GuardedTransaction<'_>, StorageError> {
        check_writable(self.mode, operation)?;
        let active_claim = match claim {
            Some(claim) => Some(claim.prepare_write_check(operation)?),
            None => None,
        };
        let schema = self.schema.clone();
        self.mark_abandoned_transaction();
        let transaction = self
            .conn
            .client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::ReadCommitted)
            .start()
            .await
            .map_err(driver(operation))?;
        let guarded = GuardedTransaction {
            transaction: Some(transaction),
            abandoned: &self.conn.abandoned_transaction,
        };
        if let Some((project, holder, lease)) = active_claim {
            let quoted_schema = quote_ident(&schema);
            match verify_writer_claim_in_tx(
                guarded.client(),
                &quoted_schema,
                &project,
                &holder,
                lease,
                operation,
            )
            .await
            {
                Ok(true) => {}
                Ok(false) => {
                    let _ = guarded.rollback().await;
                    if let Some(claim) = claim {
                        claim.mark_lost(&project, &holder);
                    }
                    return Err(writer_claim_lost_error(operation, &project));
                }
                Err(error) => {
                    let _ = guarded.rollback().await;
                    return Err(error);
                }
            }
        }
        Ok(guarded)
    }

    /// A `READ COMMITTED` transaction that may write. A store opened read-only refuses it
    /// before anything reaches the database. A standalone store holds no writer claim, so none
    /// is checked.
    ///
    /// For tests only: the abandoned-transaction flag is cleared before the caller's statements
    /// run, so a cancelled caller leaves the connection's transaction unseen by the pool.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn write_transaction(
        &mut self,
        operation: &'static str,
    ) -> Result<Transaction<'_>, StorageError> {
        let mut guarded = self.begin_write_transaction(operation).await?;
        let transaction = guarded
            .transaction
            .take()
            .expect("guarded transaction active");
        guarded.abandoned.store(false, Ordering::Release);
        Ok(transaction)
    }

    /// The ledger rows the schema holds, by version: version and checksum.
    pub async fn applied_migrations(&mut self) -> Result<Vec<(i64, String)>, StorageError> {
        let ledger = ledger_name(&self.schema);
        let transaction = self.begin_read_transaction().await?;
        let present =
            relation_exists(transaction.as_transaction(), &ledger, SCHEMA_VERSION_CHECK).await?;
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

    pub(crate) async fn verify_schema(&mut self) -> Result<(), StorageError> {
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
    ///
    /// Exempt from the single-writer project claim: schema migrations are serialized by the
    /// schema's transaction-scoped advisory lock (`pg_advisory_xact_lock`), are idempotent, and
    /// run at open before any writer claim exists.
    pub(crate) async fn apply(&mut self, migration: &Migration) -> Result<(), StorageError> {
        self.apply_migration(migration, false).await
    }

    /// [`Self::apply`], refusing inside the locked transaction when `require_absent` is set and
    /// the schema already exists.
    async fn apply_migration(
        &mut self,
        migration: &Migration,
        require_absent: bool,
    ) -> Result<(), StorageError> {
        let schema = self.schema.clone();
        let checksum = migration.checksum();
        let transaction = self.write_transaction_unchecked(MIGRATE).await?;
        acquire_migration_lock(transaction.as_transaction(), &schema, MIGRATE).await?;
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
                .map_err(|error| {
                    if require_absent && error.code() == Some(&SqlState::DUPLICATE_SCHEMA) {
                        schema_exists_refusal()
                    } else {
                        driver(MIGRATE)(error)
                    }
                })?;
        } else if require_absent {
            return Err(schema_exists_refusal());
        }
        let ledger = ledger_name(&schema);
        if !relation_exists(transaction.as_transaction(), &ledger, MIGRATE).await? {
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
    /// external dependents, and then drops the schema's contents with `RESTRICT` semantics,
    /// never a schema-level `CASCADE`, finishing with `DROP SCHEMA <schema> RESTRICT`.
    ///
    /// The whole drop runs inside that single transaction. Rather than assuming a fixed order
    /// across object kinds, it runs a fixpoint over every remaining view, materialized view,
    /// table, foreign table, routine (by identity arguments), domain, standalone type, and
    /// standalone sequence: each pass tries to drop every remaining object with `RESTRICT`
    /// inside its own `SAVEPOINT`, releasing on success and rolling back to the savepoint on a
    /// dependency-class error (SQLSTATE class `2B`, such as `2BP01`). Any other error aborts at
    /// once with that error. When a pass drops no individual object while two or more tables
    /// remain, it also attempts one `DROP TABLE ... RESTRICT` over those tables inside its own
    /// savepoint so mutual foreign keys inside the schema can drop together. Passes repeat until
    /// nothing remains or a pass drops nothing: for `N` remaining objects in the schema, the
    /// fixpoint takes at most `N` passes in the worst case (when each pass drops one object
    /// along a reverse-ordered dependency chain, or `N - K` progress passes plus one stalled
    /// pass when `K >= 1` objects remain blocked), for at most `N * (N + 1) / 2` individual
    /// drop attempts (and `0` passes when the schema is already empty).
    ///
    /// Because every `DROP` statement uses `RESTRICT`, an external dependent on a table, view,
    /// function, type, domain, or sequence committed after the up-front dependency check leaves
    /// that object undroppable after the fixpoint stalls; the whole transaction rolls back with
    /// nothing in the schema changed, and the call returns a driver error naming the first
    /// remaining object and carrying the server's dependency error (`2BP01`). Likewise, an
    /// object kind the fixpoint does not enumerate makes the final `DROP SCHEMA <schema>
    /// RESTRICT` fail closed and roll back the whole transaction.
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
        let transaction = self.begin_write_transaction(DROP_SCHEMA).await?;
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
            let _ = transaction.rollback().await;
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
                let _ = transaction.rollback().await;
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

        if let Err(err) = drop_schema_contents_restrict(transaction.as_transaction(), &schema).await
        {
            let _ = transaction.rollback().await;
            return Err(err);
        }
        transaction.commit().await.map_err(driver(DROP_SCHEMA))
    }
}

/// An open Postgres transaction bound to its [`PostgresStore`]'s abandoned-transaction flag.
///
/// The flag is marked before `START TRANSACTION` is sent and cleared only after the server has
/// answered `COMMIT` or `ROLLBACK` with `Ok(())`. Dropping this guard early, returning an error,
/// or cancelling the future while suspended in any statement, commit, or rollback await leaves
/// the flag set so [`crate::pool::PostgresPool`] rolls back or discards the connection before
/// handing it to the next caller.
pub(crate) struct GuardedTransaction<'a> {
    transaction: Option<Transaction<'a>>,
    abandoned: &'a AtomicBool,
}

impl<'a> GuardedTransaction<'a> {
    pub(crate) fn client(&self) -> &Client {
        self.transaction
            .as_ref()
            .expect("guarded transaction active")
            .client()
    }

    pub(crate) fn as_transaction(&self) -> &Transaction<'a> {
        self.transaction
            .as_ref()
            .expect("guarded transaction active")
    }

    pub(crate) async fn query_typed(
        &self,
        statement: &str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<Vec<Row>, tokio_postgres::Error> {
        self.as_transaction().query_typed(statement, params).await
    }

    pub(crate) async fn batch_execute(&self, query: &str) -> Result<(), tokio_postgres::Error> {
        self.as_transaction().batch_execute(query).await
    }

    pub(crate) async fn commit(mut self) -> Result<(), tokio_postgres::Error> {
        let transaction = self.transaction.take().expect("guarded transaction active");
        transaction.commit().await?;
        self.abandoned.store(false, Ordering::Release);
        Ok(())
    }

    pub(crate) async fn rollback(mut self) -> Result<(), tokio_postgres::Error> {
        let transaction = self.transaction.take().expect("guarded transaction active");
        transaction.rollback().await?;
        self.abandoned.store(false, Ordering::Release);
        Ok(())
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
