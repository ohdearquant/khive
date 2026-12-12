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

/// The tables of `pg_catalog`, whether each is shared across databases, whether each has an
/// `oid` column naming the object its row describes, and whether the current role may read it.
const CATALOG_TABLES_SQL: &str = "SELECT c.oid, c.relname::text, c.relisshared, \
     EXISTS (SELECT 1 FROM pg_catalog.pg_attribute a \
             WHERE a.attrelid = c.oid AND a.attname = 'oid' AND NOT a.attisdropped), \
     pg_catalog.has_table_privilege(c.oid, 'SELECT') \
     FROM pg_catalog.pg_class c \
     WHERE c.relnamespace = 'pg_catalog'::pg_catalog.regnamespace AND c.relkind = 'r' \
     ORDER BY c.relname";

/// Non-shared `pg_catalog` tables with an `oid` column whose rows `pg_identify_object` resolves
/// directly:
/// - direct-schema catalogs (`pg_namespace` plus the 14 catalogs carrying a schema OID column),
/// - owner-resolved catalogs whose objects have no namespace column of their own (`pg_attrdef`,
///   `pg_trigger`, `pg_rewrite`, `pg_policy`, `pg_cast`, `pg_amop`, `pg_amproc`,
///   `pg_publication_rel`, `pg_publication_namespace`, `pg_transform`, `pg_default_acl`), and
/// - schema-less catalogs (`pg_am`, `pg_event_trigger`, `pg_extension`,
///   `pg_foreign_data_wrapper`, `pg_foreign_server`, `pg_language`, `pg_publication`,
///   `pg_user_mapping`), which resolve to a `NULL` namespace and are refused with their object
///   type and identity.
///
/// Any other `oid`-bearing catalog (for example a catalog added by a newer server release) is
/// treated as unknown and refused as a raw catalog row rather than passed to `pg_identify_object`.
const KNOWN_OBJECT_CATALOGS: &[&str] = &[
    "pg_am",
    "pg_amop",
    "pg_amproc",
    "pg_attrdef",
    "pg_cast",
    "pg_class",
    "pg_collation",
    "pg_constraint",
    "pg_conversion",
    "pg_default_acl",
    "pg_event_trigger",
    "pg_extension",
    "pg_foreign_data_wrapper",
    "pg_foreign_server",
    "pg_language",
    "pg_namespace",
    "pg_opclass",
    "pg_operator",
    "pg_opfamily",
    "pg_policy",
    "pg_proc",
    "pg_publication",
    "pg_publication_namespace",
    "pg_publication_rel",
    "pg_rewrite",
    "pg_statistic_ext",
    "pg_transform",
    "pg_trigger",
    "pg_ts_config",
    "pg_ts_dict",
    "pg_ts_parser",
    "pg_ts_template",
    "pg_type",
    "pg_user_mapping",
];

/// Catalogs only a superuser may read, each with the readable catalog whose rows show what a pack
/// migration run by any other role can write into it. A role that cannot read one of these is not
/// checked against it directly; any other catalog the role cannot read refuses the migration.
///
/// - `pg_largeobject` holds large-object data. Creating a large object writes
///   `pg_largeobject_metadata`, which is read. Data written into a large object that already exists
///   is not seen.
/// - `pg_user_mapping`: creating a user mapping writes its dependency on the server in `pg_depend`.
/// - `pg_subscription`: creating a subscription writes its owner dependency in `pg_shdepend`.
/// - `pg_authid`: since Postgres 16 a role created by a role that is not a superuser is granted to
///   its creator in `pg_auth_members`. A change to an existing role that writes only `pg_authid`
///   (an `ALTER ROLE` by a role that administers it) is not seen.
/// - `pg_statistic` and `pg_statistic_ext_data` hold statistics `ANALYZE` gathers, not objects;
///   an extended statistics object itself is a row of `pg_statistic_ext`, which is read.
const SUPERUSER_CATALOG_WITNESSES: &[(&str, &str)] = &[
    ("pg_authid", "pg_auth_members"),
    ("pg_largeobject", "pg_largeobject_metadata"),
    ("pg_statistic", "pg_statistic_ext"),
    ("pg_statistic_ext_data", "pg_statistic_ext"),
    ("pg_subscription", "pg_shdepend"),
    ("pg_user_mapping", "pg_depend"),
];

/// Non-shared catalogs whose rows belong to or reference another object, with the expressions
/// naming that object's catalog OID and object OID for `pg_identify_object` and raw-schema
/// resolution.
///
/// `pg_enum` and `pg_largeobject_metadata` have `oid` columns of their own, but
/// `pg_identify_object` does not accept either catalog directly: enum rows resolve to their
/// owning type in `pg_type`, and large-object metadata rows resolve to `pg_largeobject` (which
/// has no schema and is refused).
const REFERENCING_CATALOGS: &[(&str, &str, &str)] = &[
    (
        "pg_aggregate",
        "'pg_catalog.pg_proc'::pg_catalog.regclass::pg_catalog.oid",
        "t.aggfnoid::pg_catalog.oid",
    ),
    (
        "pg_attribute",
        "'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid",
        "t.attrelid",
    ),
    ("pg_depend", "t.classid", "t.objid"),
    ("pg_description", "t.classoid", "t.objoid"),
    (
        "pg_enum",
        "'pg_catalog.pg_type'::pg_catalog.regclass::pg_catalog.oid",
        "t.enumtypid",
    ),
    (
        "pg_foreign_table",
        "'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid",
        "t.ftrelid",
    ),
    (
        "pg_index",
        "'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid",
        "t.indexrelid",
    ),
    (
        "pg_inherits",
        "'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid",
        "t.inhrelid",
    ),
    ("pg_init_privs", "t.classoid", "t.objoid"),
    (
        "pg_largeobject",
        "'pg_catalog.pg_largeobject'::pg_catalog.regclass::pg_catalog.oid",
        "t.loid",
    ),
    (
        "pg_largeobject_metadata",
        "'pg_catalog.pg_largeobject'::pg_catalog.regclass::pg_catalog.oid",
        "t.oid",
    ),
    (
        "pg_partitioned_table",
        "'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid",
        "t.partrelid",
    ),
    (
        "pg_range",
        "'pg_catalog.pg_type'::pg_catalog.regclass::pg_catalog.oid",
        "t.rngtypid",
    ),
    ("pg_seclabel", "t.classoid", "t.objoid"),
    (
        "pg_sequence",
        "'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid",
        "t.seqrelid",
    ),
    (
        "pg_statistic",
        "'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid",
        "t.starelid",
    ),
    (
        "pg_statistic_ext_data",
        "'pg_catalog.pg_statistic_ext'::pg_catalog.regclass::pg_catalog.oid",
        "t.stxoid",
    ),
    (
        "pg_subscription_rel",
        "'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid",
        "t.srrelid",
    ),
    (
        "pg_ts_config_map",
        "'pg_catalog.pg_ts_config'::pg_catalog.regclass::pg_catalog.oid",
        "t.mapcfg",
    ),
];

/// Resolve `(w.class_id, w.object_id)` to the object's raw, unquoted schema name from
/// `pg_catalog.pg_namespace.nspname`, or `NULL` when the object has no schema of its own (or, for
/// a cast, when either `castsource` or `casttarget` lies outside `$1`).
///
/// Comparing raw `nspname` values directly rather than `pg_identify_object().schema` or
/// `.identity` avoids quoting mismatches for schema names that Postgres quotes (for example
/// reserved keywords or mixed-case names).
///
/// `pg_extension` is intentionally omitted so extensions resolve to `NULL` and stay refused even
/// though `pg_extension.extnamespace` exists. `pg_default_acl` joins `pg_namespace` on
/// `defaclnamespace`, so schema-scoped default privileges resolve to that schema while global
/// default privileges (`defaclnamespace = 0`) resolve to `NULL` and are refused.
const OBJECT_RAW_NAMESPACE_SQL: &str = "\
CASE w.class_id \
    WHEN 'pg_catalog.pg_namespace'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_namespace n WHERE n.oid = w.object_id) \
    WHEN 'pg_catalog.pg_class'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.oid = w.object_id) \
    WHEN 'pg_catalog.pg_type'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_type y \
         JOIN pg_catalog.pg_namespace n ON n.oid = y.typnamespace \
         WHERE y.oid = w.object_id) \
    WHEN 'pg_catalog.pg_proc'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_proc p \
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
         WHERE p.oid = w.object_id) \
    WHEN 'pg_catalog.pg_constraint'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_constraint c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.connamespace \
         WHERE c.oid = w.object_id) \
    WHEN 'pg_catalog.pg_collation'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_collation c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.collnamespace \
         WHERE c.oid = w.object_id) \
    WHEN 'pg_catalog.pg_conversion'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_conversion c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.connamespace \
         WHERE c.oid = w.object_id) \
    WHEN 'pg_catalog.pg_operator'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_operator o \
         JOIN pg_catalog.pg_namespace n ON n.oid = o.oprnamespace \
         WHERE o.oid = w.object_id) \
    WHEN 'pg_catalog.pg_opclass'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_opclass o \
         JOIN pg_catalog.pg_namespace n ON n.oid = o.opcnamespace \
         WHERE o.oid = w.object_id) \
    WHEN 'pg_catalog.pg_opfamily'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_opfamily o \
         JOIN pg_catalog.pg_namespace n ON n.oid = o.opfnamespace \
         WHERE o.oid = w.object_id) \
    WHEN 'pg_catalog.pg_statistic_ext'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_statistic_ext s \
         JOIN pg_catalog.pg_namespace n ON n.oid = s.stxnamespace \
         WHERE s.oid = w.object_id) \
    WHEN 'pg_catalog.pg_ts_config'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_ts_config c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.cfgnamespace \
         WHERE c.oid = w.object_id) \
    WHEN 'pg_catalog.pg_ts_dict'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_ts_dict d \
         JOIN pg_catalog.pg_namespace n ON n.oid = d.dictnamespace \
         WHERE d.oid = w.object_id) \
    WHEN 'pg_catalog.pg_ts_parser'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_ts_parser p \
         JOIN pg_catalog.pg_namespace n ON n.oid = p.prsnamespace \
         WHERE p.oid = w.object_id) \
    WHEN 'pg_catalog.pg_ts_template'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_ts_template t \
         JOIN pg_catalog.pg_namespace n ON n.oid = t.tmplnamespace \
         WHERE t.oid = w.object_id) \
    WHEN 'pg_catalog.pg_attrdef'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_attrdef a \
         JOIN pg_catalog.pg_class c ON c.oid = a.adrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE a.oid = w.object_id) \
    WHEN 'pg_catalog.pg_trigger'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_trigger g \
         JOIN pg_catalog.pg_class c ON c.oid = g.tgrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE g.oid = w.object_id) \
    WHEN 'pg_catalog.pg_rewrite'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_rewrite r \
         JOIN pg_catalog.pg_class c ON c.oid = r.ev_class \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE r.oid = w.object_id) \
    WHEN 'pg_catalog.pg_policy'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_policy p \
         JOIN pg_catalog.pg_class c ON c.oid = p.polrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE p.oid = w.object_id) \
    WHEN 'pg_catalog.pg_cast'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT CASE WHEN ns.nspname::text = $1 AND nt.nspname::text = $1 \
                     THEN $1 ELSE NULL::text END \
         FROM pg_catalog.pg_cast k \
         JOIN pg_catalog.pg_type ts ON ts.oid = k.castsource \
         JOIN pg_catalog.pg_namespace ns ON ns.oid = ts.typnamespace \
         JOIN pg_catalog.pg_type tt ON tt.oid = k.casttarget \
         JOIN pg_catalog.pg_namespace nt ON nt.oid = tt.typnamespace \
         WHERE k.oid = w.object_id) \
    WHEN 'pg_catalog.pg_amop'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_amop a \
         JOIN pg_catalog.pg_opfamily f ON f.oid = a.amopfamily \
         JOIN pg_catalog.pg_namespace n ON n.oid = f.opfnamespace \
         WHERE a.oid = w.object_id) \
    WHEN 'pg_catalog.pg_amproc'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_amproc a \
         JOIN pg_catalog.pg_opfamily f ON f.oid = a.amprocfamily \
         JOIN pg_catalog.pg_namespace n ON n.oid = f.opfnamespace \
         WHERE a.oid = w.object_id) \
    WHEN 'pg_catalog.pg_publication_rel'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_publication_rel r \
         JOIN pg_catalog.pg_class c ON c.oid = r.prrelid \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE r.oid = w.object_id) \
    WHEN 'pg_catalog.pg_publication_namespace'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_publication_namespace r \
         JOIN pg_catalog.pg_namespace n ON n.oid = r.pnnspid \
         WHERE r.oid = w.object_id) \
    WHEN 'pg_catalog.pg_transform'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_transform x \
         JOIN pg_catalog.pg_type y ON y.oid = x.trftype \
         JOIN pg_catalog.pg_namespace n ON n.oid = y.typnamespace \
         WHERE x.oid = w.object_id) \
    WHEN 'pg_catalog.pg_default_acl'::pg_catalog.regclass::pg_catalog.oid THEN \
        (SELECT n.nspname::text FROM pg_catalog.pg_default_acl d \
         JOIN pg_catalog.pg_namespace n ON n.oid = d.defaclnamespace \
         WHERE d.oid = w.object_id) \
    ELSE NULL::text \
END";

/// Build the query listing every object the current transaction created or changed whose schema
/// is not the one in `$1`, from every table of `pg_catalog`.
///
/// Each catalog row this transaction wrote is mapped to the object it describes (either the row's
/// own object or the object a referencing catalog points to), deduplicated, and resolved to its
/// raw unquoted schema name from `pg_namespace` (directly or through its owning object: table for
/// defaults/triggers/rules/policies/publication relations, operator family for `pg_amop` and
/// `pg_amproc`, type for transforms, schema for publication namespaces and schema-scoped default
/// ACLs, and both source and target types for casts). Objects with no schema (such as extensions,
/// roles, databases, tablespaces, event triggers, publications, subscriptions, foreign data
/// wrappers, servers, user mappings, languages, access methods, large objects, or global default
/// ACLs) resolve to `NULL` and are listed, as are rows of shared catalogs (other than current-db
/// owner dependencies in `pg_shdepend`) and catalogs unknown to this build. Toast storage Postgres
/// creates for the store's own tables lives in `pg_toast` and is not listed.
///
/// A catalog the current role may not read is left out when [`SUPERUSER_CATALOG_WITNESSES`]
/// names it, and otherwise refuses the check, naming every such catalog.
async fn objects_outside_schema_sql(transaction: &Transaction<'_>) -> Result<String, StorageError> {
    let rows = transaction
        .query_typed(CATALOG_TABLES_SQL, &[])
        .await
        .map_err(driver(PACK_MIGRATE))?;
    let mut tables = Vec::with_capacity(rows.len());
    for row in &rows {
        tables.push(CatalogTable {
            oid: row.try_get(0).map_err(driver(PACK_MIGRATE))?,
            name: row.try_get(1).map_err(driver(PACK_MIGRATE))?,
            shared: row.try_get(2).map_err(driver(PACK_MIGRATE))?,
            has_oid: row.try_get(3).map_err(driver(PACK_MIGRATE))?,
            readable: row.try_get(4).map_err(driver(PACK_MIGRATE))?,
        });
    }
    let (object_branches, raw_branches) = catalog_branches(&tables)?;
    let written_objects = if object_branches.is_empty() {
        "SELECT NULL::pg_catalog.oid AS class_id, NULL::pg_catalog.oid AS object_id WHERE false"
            .to_owned()
    } else {
        object_branches.join(" UNION ")
    };
    let raw_violations = if raw_branches.is_empty() {
        "SELECT NULL::text AS kind, NULL::text AS namespace, NULL::text AS name WHERE false"
            .to_owned()
    } else {
        raw_branches.join(" UNION ALL ")
    };
    Ok(format!(
        "WITH written_objects AS MATERIALIZED ({written_objects}), \
         resolved_objects AS ( \
             SELECT i.type AS kind, {OBJECT_RAW_NAMESPACE_SQL} AS namespace, i.identity AS name \
             FROM written_objects w \
             CROSS JOIN LATERAL pg_catalog.pg_identify_object(w.class_id, w.object_id, 0) AS i \
         ), \
         raw_violations AS ({raw_violations}) \
         SELECT DISTINCT touched.kind, touched.namespace, touched.name \
         FROM ( \
             SELECT kind, namespace, name FROM resolved_objects \
             UNION ALL \
             SELECT kind, namespace, name FROM raw_violations \
         ) AS touched \
         WHERE touched.namespace IS DISTINCT FROM $1 \
           AND touched.namespace IS DISTINCT FROM 'pg_toast' \
         ORDER BY 1, 2, 3"
    ))
}

/// One table of `pg_catalog`, as [`CATALOG_TABLES_SQL`] lists it.
struct CatalogTable {
    oid: u32,
    name: String,
    shared: bool,
    has_oid: bool,
    readable: bool,
}

/// The branches of the walk over `tables`: those listing written objects, and those listing raw
/// catalog rows. Refuses when a table the role cannot read is not in
/// [`SUPERUSER_CATALOG_WITNESSES`], or when no table is listed.
fn catalog_branches(tables: &[CatalogTable]) -> Result<(Vec<String>, Vec<String>), StorageError> {
    let mut object_branches = Vec::with_capacity(tables.len());
    let mut raw_branches = Vec::new();
    let mut unreadable = Vec::new();
    for entry in tables {
        let catalog_oid = entry.oid;
        let catalog = &entry.name;
        let shared = entry.shared;
        let has_oid = entry.has_oid;
        if !entry.readable {
            if !SUPERUSER_CATALOG_WITNESSES
                .iter()
                .any(|(name, _)| name == catalog)
            {
                unreadable.push(format!("pg_catalog.{catalog}"));
            }
            continue;
        }
        let table = format!("pg_catalog.{}", quote_ident(catalog));
        if catalog == "pg_shdepend" {
            let current_db = "(SELECT d.oid FROM pg_catalog.pg_database d \
                              WHERE d.datname = pg_catalog.current_database())";
            object_branches.push(format!(
                "SELECT t.classid AS class_id, t.objid AS object_id \
                 FROM {table} t WHERE ({WRITTEN_HERE}) AND t.dbid = {current_db}"
            ));
            raw_branches.push(format!(
                "SELECT 'row in pg_catalog.pg_shdepend'::text AS kind, NULL::text AS namespace, NULL::text AS name \
                 FROM {table} t WHERE ({WRITTEN_HERE}) AND t.dbid IS DISTINCT FROM {current_db}"
            ));
        } else if let Some((_, class_id, object_id)) = REFERENCING_CATALOGS
            .iter()
            .find(|(name, _, _)| *name == catalog)
        {
            object_branches.push(format!(
                "SELECT {class_id} AS class_id, {object_id} AS object_id \
                 FROM {table} t WHERE {WRITTEN_HERE}"
            ));
        } else if has_oid && !shared && KNOWN_OBJECT_CATALOGS.contains(&catalog.as_str()) {
            object_branches.push(format!(
                "SELECT {catalog_oid}::pg_catalog.oid AS class_id, t.oid AS object_id \
                 FROM {table} t WHERE {WRITTEN_HERE}"
            ));
        } else {
            raw_branches.push(format!(
                "SELECT 'row in pg_catalog.{}'::text AS kind, NULL::text AS namespace, NULL::text AS name \
                 FROM {table} t WHERE {WRITTEN_HERE}",
                catalog.replace('\'', "''")
            ));
        }
    }
    if !unreadable.is_empty() {
        return Err(StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: PACK_MIGRATE.into(),
            message: format!(
                "this role cannot read {}, so the schema boundary of a pack migration cannot be checked; apply pack migrations as a role that can read them",
                unreadable.join(", ")
            ),
        });
    }
    if object_branches.is_empty() && raw_branches.is_empty() {
        return Err(StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: PACK_MIGRATE.into(),
            message: "no pg_catalog tables were listed, so the schema boundary of a pack migration cannot be checked".to_owned(),
        });
    }
    Ok((object_branches, raw_branches))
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
    ///   object outside the store's schema or an object with no schema (for
    ///   example an extension, a role, a publication, an event trigger, a
    ///   large object, or a cast involving a type outside the store's schema).
    ///   A dropped object leaves no catalog row, so this read does not see a
    ///   drop outside the schema. That is left to the role the store connects
    ///   as, which is never a superuser and owns no object outside the store's
    ///   schema, so Postgres itself refuses a `DROP` or `ALTER` of an object in
    ///   another schema.
    /// - The catalog read runs only when a migration is pending: a call with
    ///   every migration already recorded runs no catalog query.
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

        // Built on the first pending migration, so a boot with nothing pending runs no catalog query.
        let mut audit: Option<String> = None;
        for &(migration, version, ref checksum) in &prepared {
            if held.iter().any(|(v, _)| *v == version) {
                continue;
            }
            let rendered = render_schema_sql(migration.text, &schema);
            transaction
                .batch_execute(&rendered)
                .await
                .map_err(driver(PACK_MIGRATE))?;
            let audit_sql = match &audit {
                Some(sql) => sql.as_str(),
                None => audit
                    .insert(objects_outside_schema_sql(transaction.as_transaction()).await?)
                    .as_str(),
            };
            refuse_objects_outside_schema(
                transaction.as_transaction(),
                audit_sql,
                &schema,
                pack,
                migration,
            )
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

    #[test]
    fn catalog_table_lists_are_unique_and_disjoint() {
        let mut seen = std::collections::HashSet::new();
        for &name in KNOWN_OBJECT_CATALOGS {
            assert!(
                seen.insert(name),
                "duplicate catalog in KNOWN_OBJECT_CATALOGS: {name}"
            );
            assert_ne!(
                name, "pg_shdepend",
                "pg_shdepend is handled separately with a current-database filter"
            );
        }
        for &(name, _, _) in REFERENCING_CATALOGS {
            assert!(
                seen.insert(name),
                "catalog listed twice or in both KNOWN_OBJECT_CATALOGS and REFERENCING_CATALOGS: {name}"
            );
            assert_ne!(
                name, "pg_shdepend",
                "pg_shdepend is handled separately with a current-database filter"
            );
        }
    }

    fn catalog(name: &str, readable: bool) -> CatalogTable {
        CatalogTable {
            oid: 1,
            name: name.to_owned(),
            shared: false,
            has_oid: true,
            readable,
        }
    }

    #[test]
    fn the_six_superuser_catalogs_are_skipped_and_another_unreadable_one_refuses() {
        let mut tables = vec![catalog("pg_class", true), catalog("pg_depend", true)];
        for &(name, _) in SUPERUSER_CATALOG_WITNESSES {
            tables.push(catalog(name, false));
        }
        assert_eq!(SUPERUSER_CATALOG_WITNESSES.len(), 6);
        let (objects, raw) = catalog_branches(&tables).expect("the six are skipped");
        let all = [objects, raw].concat().join("\n");
        assert!(all.contains("pg_catalog.\"pg_class\""), "{all}");
        assert!(all.contains("pg_catalog.\"pg_depend\""), "{all}");
        for &(name, _) in SUPERUSER_CATALOG_WITNESSES {
            assert!(!all.contains(&format!("\"{name}\"")), "{name} read: {all}");
        }

        tables.push(catalog("pg_seventh", false));
        let message = match catalog_branches(&tables).unwrap_err() {
            StorageError::InvalidInput {
                capability: StorageCapability::Sql,
                operation,
                message,
            } => {
                assert_eq!(operation, PACK_MIGRATE);
                message
            }
            other => panic!("expected an invalid-input refusal, got {other:?}"),
        };
        assert!(message.contains("pg_catalog.pg_seventh"), "{message}");
        for &(name, _) in SUPERUSER_CATALOG_WITNESSES {
            assert!(!message.contains(name), "{name} named: {message}");
        }

        // Readable, the six are walked as any catalog is.
        let readable: Vec<_> = SUPERUSER_CATALOG_WITNESSES
            .iter()
            .map(|&(name, _)| catalog(name, true))
            .collect();
        let (objects, raw) = catalog_branches(&readable).expect("readable");
        let all = [objects, raw].concat().join("\n");
        for &(name, _) in SUPERUSER_CATALOG_WITNESSES {
            assert!(
                all.contains(&format!("pg_catalog.\"{name}\"")),
                "{name} not read: {all}"
            );
        }
    }

    #[test]
    fn every_superuser_catalog_names_a_witness_the_walk_reads() {
        let mut seen = std::collections::HashSet::new();
        for &(catalog, witness) in SUPERUSER_CATALOG_WITNESSES {
            assert!(seen.insert(catalog), "listed twice: {catalog}");
            assert_ne!(catalog, witness, "{catalog} cannot witness itself");
            let read = KNOWN_OBJECT_CATALOGS.contains(&witness)
                || REFERENCING_CATALOGS
                    .iter()
                    .any(|&(name, _, _)| name == witness)
                || witness == "pg_shdepend"
                // A shared catalog the walk lists as a raw row.
                || witness == "pg_auth_members";
            assert!(
                read,
                "{catalog}'s witness {witness} is not read by the walk"
            );
            assert!(
                !SUPERUSER_CATALOG_WITNESSES
                    .iter()
                    .any(|&(name, _)| name == witness),
                "{catalog}'s witness {witness} is itself a superuser catalog"
            );
        }
    }
}
