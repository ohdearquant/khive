//! Schema role grants and catalog grant verification for Postgres stores (ADR-228 R8, R12).
//!
//! A schema owner runs [`grant_schema_roles`] once to grant a read-write role and a read-only
//! role access to a schema's existing tables and sequences, together with default privileges for
//! tables and sequences created by later migrations. Neither role is created here and no password
//! is handled. [`report_schema_role_grants`] and [`report_role_grants`] read `pg_catalog` to
//! verify the grants actually held.

use std::collections::{BTreeMap, BTreeSet};

use khive_storage::{
    validate_postgres_schema_name, PostgresSchemaNameError, StorageCapability, StorageError,
    StorageResult, MAX_POSTGRES_IDENTIFIER_BYTES,
};
use tokio_postgres::types::Type;
use tokio_postgres::Transaction;

use crate::schema::{advisory_key, quote_ident};
use crate::store::PostgresStore;

const GRANT_ROLES_OP: &str = "postgres_grant_roles";
const REPORT_GRANTS_OP: &str = "postgres_report_role_grants";

const READ_WRITE_TABLE_PRIVILEGES: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE"];
const READ_WRITE_SEQUENCE_PRIVILEGES: &[&str] = &["USAGE", "SELECT"];

/// Effective write privileges carried by one role reachable via
/// `pg_has_role(role, r.oid, 'MEMBER')` (the inspected role itself or any role it is a member
/// of, directly or through other roles). `MEMBER` is used on purpose as a superset: it counts
/// every membership whatever its `INHERIT` and `SET` options, so on servers where a membership
/// can be granted with both off it also matches a role the inspected role cannot assume. Such a
/// role can only add write privileges to the report, which makes the read-only verdict
/// stricter, never looser.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoleWritePrivileges {
    /// Whether this role effectively holds `CREATE` on the schema.
    pub schema_create: bool,
    /// Tables in the schema on which this role effectively holds any table-level write privilege
    /// (`INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`, or `TRIGGER`) or any column-level write
    /// privilege (`INSERT` or `UPDATE`). `REFERENCES` is omitted because creating a referencing
    /// table already requires `CREATE` on a schema, which is checked separately.
    pub writable_tables: BTreeSet<String>,
    /// Tables in the schema on which this role effectively holds `INSERT` or `UPDATE` on any
    /// column, as reported by `has_any_column_privilege`.
    pub writable_column_tables: BTreeSet<String>,
    /// Sequences in the schema on which this role effectively holds `USAGE` or `UPDATE`, as
    /// reported by `has_sequence_privilege`.
    pub writable_sequences: BTreeSet<String>,
    /// Non-`SELECT` default privileges for future tables created by `schema_owner` in `schema`
    /// (or globally) that apply to this role.
    pub default_table_writes: BTreeSet<String>,
    /// Write default privileges (`USAGE` or `UPDATE`) for future sequences created by
    /// `schema_owner` in `schema` (or globally) that apply to this role.
    pub default_sequence_writes: BTreeSet<String>,
    /// `SECURITY DEFINER` functions and procedures this role can execute, as reported by
    /// `has_function_privilege`, that can change the inspected schema: every such routine in the
    /// schema, and one in another schema whose owner owns the schema, may create in it, or holds
    /// a write privilege on one of its tables or sequences (a superuser always can), unless the
    /// caller trusted it (see [`RoleGrantReport::trusted_definer_routines`]). Written as
    /// `name(argument types)` for a routine in the schema and `schema.name(argument types)` for
    /// one outside it. Such a routine runs with its owner's privileges, so calling it can change
    /// data this role cannot write directly.
    pub executable_definer_routines: BTreeSet<String>,
}

impl RoleWritePrivileges {
    /// Whether this role holds no write privileges on the inspected schema.
    pub fn is_empty(&self) -> bool {
        !self.schema_create
            && self.writable_tables.is_empty()
            && self.writable_column_tables.is_empty()
            && self.writable_sequences.is_empty()
            && self.default_table_writes.is_empty()
            && self.default_sequence_writes.is_empty()
            && self.executable_definer_routines.is_empty()
    }
}

/// Privileges held by one role on a Postgres schema, as recorded in `pg_catalog`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleGrantReport {
    /// The schema inspected.
    pub schema: String,
    /// The role inspected.
    pub role: String,
    /// The owner of `schema`, whose `ALTER DEFAULT PRIVILEGES` entries were inspected.
    pub schema_owner: String,
    /// Privileges explicitly granted on the schema itself (for example `USAGE`).
    pub schema_privileges: BTreeSet<String>,
    /// Privileges explicitly granted on each table in `schema`, keyed by table name.
    pub table_privileges: BTreeMap<String, BTreeSet<String>>,
    /// Privileges explicitly granted on each sequence in `schema`, keyed by sequence name.
    pub sequence_privileges: BTreeMap<String, BTreeSet<String>>,
    /// Default privileges for future tables created by `schema_owner` in `schema`, counting
    /// grants to `role`, `PUBLIC`, and any role `role` is a member of.
    pub default_table_privileges: BTreeSet<String>,
    /// Default privileges for future sequences created by `schema_owner` in `schema`, counting
    /// grants to `role`, `PUBLIC`, and any role `role` is a member of.
    pub default_sequence_privileges: BTreeSet<String>,
    /// Whether `role` effectively holds `USAGE` on `schema` (counting inheritance and `PUBLIC`),
    /// as reported by `has_schema_privilege`.
    pub effective_schema_usage: bool,
    /// Whether `role` or any role it holds `MEMBER` status in effectively holds `CREATE` on
    /// `schema` (counting inheritance and `PUBLIC`), as reported by `has_schema_privilege`.
    pub effective_schema_create: bool,
    /// Tables in `schema` on which `role` effectively holds `SELECT` (counting inheritance and
    /// `PUBLIC`), as reported by `has_table_privilege`.
    pub effective_readable_tables: BTreeSet<String>,
    /// Tables in `schema` on which `role` or any role it holds `MEMBER` status in effectively
    /// holds any table-level write privilege (`INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`, or
    /// `TRIGGER`) or any column-level write privilege (`INSERT` or `UPDATE`), counting
    /// inheritance and `PUBLIC`, as reported by `has_table_privilege` and
    /// `has_any_column_privilege`. `REFERENCES` is omitted because creating a referencing table
    /// already requires `CREATE` on a schema, which is checked separately.
    pub effective_writable_tables: BTreeSet<String>,
    /// Tables in `schema` on which `role` or any role it holds `MEMBER` status in effectively
    /// holds `INSERT` or `UPDATE` on any column (counting inheritance and `PUBLIC`), as reported
    /// by `has_any_column_privilege`.
    pub effective_writable_column_tables: BTreeSet<String>,
    /// Sequences in `schema` on which `role` or any role it holds `MEMBER` status in effectively
    /// holds any write privilege (`USAGE` or `UPDATE`, counting inheritance and `PUBLIC`), as
    /// reported by `has_sequence_privilege`.
    pub effective_writable_sequences: BTreeSet<String>,
    /// `SECURITY DEFINER` functions and procedures that `role` or any role it holds `MEMBER`
    /// status in can execute (counting inheritance and `PUBLIC`, which holds `EXECUTE` on a new
    /// routine unless it is revoked), as reported by `has_function_privilege`, and that can
    /// change `schema`: every such routine in `schema`, and one in any other schema whose owner
    /// owns `schema` (or holds its owner's privileges), may create in it, or holds a write
    /// privilege on one of its tables or sequences; a superuser always can. A routine outside
    /// `schema` that the caller passed as trusted is listed in [`Self::trusted_definer_routines`]
    /// instead. Written as `name(argument types)` for a routine in `schema` and
    /// `schema.name(argument types)`, the schema name quoted where needed, for one outside it;
    /// the trusted list takes the same form.
    pub effective_executable_definer_routines: BTreeSet<String>,
    /// `SECURITY DEFINER` functions and procedures outside `schema` that `role` or any role it
    /// holds `MEMBER` status in can execute, that can change `schema`, and that the caller passed
    /// as trusted, written as `schema.name(argument types)`. They do not affect
    /// [`Self::has_expected_read_only_grants`]. Nothing is trusted by ownership: a routine the
    /// caller did not name counts against the verdict whoever owns it, because ownership says
    /// who wrote a routine, not what it does. A routine in `schema` is never trusted.
    pub trusted_definer_routines: BTreeSet<String>,
    /// Effective write privileges carried by each role `r` for which
    /// `pg_has_role(role, r.oid, 'MEMBER')` is true, keyed by role name. Only roles that carry
    /// at least one write privilege appear in this map; it is empty when neither `role` nor any
    /// role it can `SET ROLE` into can write.
    pub effective_write_roles: BTreeMap<String, RoleWritePrivileges>,
}

impl RoleGrantReport {
    /// Whether this role holds every grant [`grant_schema_roles`] assigns to the read-write role.
    pub fn has_expected_read_write_grants(&self) -> bool {
        self.schema_privileges.contains("USAGE")
            && !self.table_privileges.is_empty()
            && self.table_privileges.values().all(|privs| {
                READ_WRITE_TABLE_PRIVILEGES
                    .iter()
                    .all(|expected| privs.contains(*expected))
            })
            && self.sequence_privileges.values().all(|privs| {
                READ_WRITE_SEQUENCE_PRIVILEGES
                    .iter()
                    .all(|expected| privs.contains(*expected))
            })
            && READ_WRITE_TABLE_PRIVILEGES
                .iter()
                .all(|expected| self.default_table_privileges.contains(*expected))
            && READ_WRITE_SEQUENCE_PRIVILEGES
                .iter()
                .all(|expected| self.default_sequence_privileges.contains(*expected))
    }

    /// Whether this role holds the read-only grants [`grant_schema_roles`] assigns,
    /// based on effective privileges reported by Postgres for `role` and every role `r` for which
    /// `pg_has_role(role, r.oid, 'MEMBER')` is true: `USAGE` on the schema and `SELECT` on every
    /// table for `role`, no `CREATE` on the schema, no table-level write privilege (`INSERT`,
    /// `UPDATE`, `DELETE`, `TRUNCATE`, `TRIGGER`) or column-level write privilege (`INSERT`,
    /// `UPDATE`) on any table in the schema, no write privilege (`USAGE`, `UPDATE`) on any
    /// sequence in the schema, `SELECT`-only default privileges for future tables, and no `USAGE`
    /// or `UPDATE` default privileges for future sequences, and no `SECURITY DEFINER` function or
    /// procedure it can execute that can change the schema and that the caller did not trust (see
    /// [`Self::effective_executable_definer_routines`]), since such a routine runs with its
    /// owner's privileges. `REFERENCES` is omitted from the table write list because creating a
    /// referencing table already requires `CREATE` on a schema, which is checked here. Member
    /// roles are matched with `MEMBER`, a superset of the roles this role can actually use, so
    /// the verdict can be false for a membership that grants no usable privilege.
    ///
    /// The proof covers the privileges this role and its member roles hold and the definer
    /// routines they can execute directly. It does not follow calls made inside a routine: an
    /// executable definer routine whose owner holds no write privilege on the schema, but which
    /// calls a definer routine its owner can execute and this role cannot, is not counted.
    pub fn has_expected_read_only_grants(&self) -> bool {
        let select_only = |privs: &BTreeSet<String>| privs.len() == 1 && privs.contains("SELECT");
        let no_sequence_write =
            |privs: &BTreeSet<String>| !privs.contains("USAGE") && !privs.contains("UPDATE");
        self.effective_schema_usage
            && !self.effective_schema_create
            && !self.table_privileges.is_empty()
            && self
                .table_privileges
                .keys()
                .all(|table| self.effective_readable_tables.contains(table))
            && self.effective_writable_tables.is_empty()
            && self.effective_writable_column_tables.is_empty()
            && self.effective_writable_sequences.is_empty()
            && self.effective_executable_definer_routines.is_empty()
            && self
                .effective_write_roles
                .values()
                .all(RoleWritePrivileges::is_empty)
            && select_only(&self.default_table_privileges)
            && no_sequence_write(&self.default_sequence_privileges)
    }
}

/// Reported catalog grants for a schema's read-write and read-only roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaRolesReport {
    pub schema: String,
    pub schema_owner: String,
    pub read_write: RoleGrantReport,
    pub read_only: RoleGrantReport,
}

fn driver(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(StorageCapability::Sql, operation, error)
}

/// Validate a Postgres role identifier with the same rule schema names use.
pub(crate) fn validate_role_name(
    role: &str,
    label: &'static str,
    operation: &'static str,
) -> Result<(), StorageError> {
    validate_postgres_schema_name(role).map_err(|error| {
        let message = match error {
            PostgresSchemaNameError::Empty => format!("{label} is not empty"),
            PostgresSchemaNameError::TooLong => {
                format!("{label} is at most {MAX_POSTGRES_IDENTIFIER_BYTES} bytes")
            }
            PostgresSchemaNameError::InvalidStart => {
                format!("{label} starts with a lowercase ASCII letter or an underscore")
            }
            PostgresSchemaNameError::InvalidCharacter => {
                format!("{label} holds only lowercase ASCII letters, digits and underscores")
            }
            PostgresSchemaNameError::Reserved => {
                format!("{label} does not start with pg_, which Postgres reserves")
            }
        };
        StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: operation.into(),
            message,
        }
    })
}

/// Build the idempotent SQL batch that grants schema, table, sequence, and default privileges
/// to `read_write_role` and `read_only_role` for `schema` owned by `schema_owner`.
pub(crate) fn render_grant_sql(
    schema: &str,
    schema_owner: &str,
    read_write_role: &str,
    read_only_role: &str,
) -> String {
    let schema = quote_ident(schema);
    let owner = quote_ident(schema_owner);
    let rw = quote_ident(read_write_role);
    let ro = quote_ident(read_only_role);
    format!(
        "GRANT USAGE ON SCHEMA {schema} TO {rw};\n\
         GRANT USAGE ON SCHEMA {schema} TO {ro};\n\
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA {schema} TO {rw};\n\
         GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA {schema} TO {rw};\n\
         GRANT SELECT ON ALL TABLES IN SCHEMA {schema} TO {ro};\n\
         ALTER DEFAULT PRIVILEGES FOR ROLE {owner} IN SCHEMA {schema} \
         GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO {rw};\n\
         ALTER DEFAULT PRIVILEGES FOR ROLE {owner} IN SCHEMA {schema} \
         GRANT USAGE, SELECT ON SEQUENCES TO {rw};\n\
         ALTER DEFAULT PRIVILEGES FOR ROLE {owner} IN SCHEMA {schema} \
         GRANT SELECT ON TABLES TO {ro};"
    )
}

/// Grant schema, table, sequence, and default privileges on `store.schema()` to two already
/// existing roles: `read_write_role` and `read_only_role`.
///
/// The schema owner runs this once after migrating the schema. It never creates a role or sets a
/// password, is idempotent on repeat runs, and runs in one transaction without session state so
/// it works through a transaction-mode pooler.
pub async fn grant_schema_roles(
    store: &mut PostgresStore,
    read_write_role: &str,
    read_only_role: &str,
) -> StorageResult<()> {
    let schema = store.schema().to_owned();
    validate_postgres_schema_name(&schema).map_err(|error| StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: GRANT_ROLES_OP.into(),
        message: error.to_string(),
    })?;
    validate_role_name(read_write_role, "read_write_role", GRANT_ROLES_OP)?;
    validate_role_name(read_only_role, "read_only_role", GRANT_ROLES_OP)?;
    if read_write_role == read_only_role {
        return Err(StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: GRANT_ROLES_OP.into(),
            message: "read_write_role and read_only_role must be distinct roles".to_owned(),
        });
    }

    let key = advisory_key(&schema);
    let tx = store.begin_write_transaction(GRANT_ROLES_OP).await?;
    tx.query_typed("SELECT pg_advisory_xact_lock($1)", &[(&key, Type::INT8)])
        .await
        .map_err(driver(GRANT_ROLES_OP))?;

    let owner_rows = tx
        .query_typed(
            "SELECT pg_catalog.pg_get_userbyid(nspowner) \
             FROM pg_catalog.pg_namespace WHERE nspname = $1",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(GRANT_ROLES_OP))?;
    let schema_owner: String = owner_rows
        .first()
        .ok_or_else(|| StorageError::NotFound {
            capability: StorageCapability::Sql,
            resource: "postgres_schema",
            key: schema.clone(),
        })?
        .try_get(0)
        .map_err(driver(GRANT_ROLES_OP))?;

    let sql = render_grant_sql(&schema, &schema_owner, read_write_role, read_only_role);
    tx.batch_execute(&sql)
        .await
        .map_err(driver(GRANT_ROLES_OP))?;
    tx.commit().await.map_err(driver(GRANT_ROLES_OP))?;
    Ok(())
}

/// Read `pg_catalog` in one `READ ONLY` transaction and report the grants held by `role` on
/// `store.schema()`, together with the schema owner's default privileges for `role`.
///
/// `trusted_definer_routines` names `SECURITY DEFINER` routines outside the schema, written
/// `schema.name(argument types)`, that the caller accepts (see
/// [`RoleGrantReport::trusted_definer_routines`]); an empty set trusts none.
pub async fn report_role_grants(
    store: &mut PostgresStore,
    role: &str,
    trusted_definer_routines: &BTreeSet<String>,
) -> StorageResult<RoleGrantReport> {
    let schema = store.schema().to_owned();
    validate_postgres_schema_name(&schema).map_err(|error| StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: REPORT_GRANTS_OP.into(),
        message: error.to_string(),
    })?;
    validate_role_name(role, "role", REPORT_GRANTS_OP)?;

    let guarded = store.begin_read_transaction().await?;
    let tx = guarded.as_transaction();
    let schema_owner = lookup_schema_owner(tx, &schema).await?;
    let report =
        read_role_grants_in_tx(tx, &schema, &schema_owner, role, trusted_definer_routines).await?;
    guarded.commit().await.map_err(driver(REPORT_GRANTS_OP))?;
    Ok(report)
}

/// Read `pg_catalog` in one `READ ONLY` transaction and report the grants held by both
/// `read_write_role` and `read_only_role` on `store.schema()`, with
/// `trusted_definer_routines` as in [`report_role_grants`].
pub async fn report_schema_role_grants(
    store: &mut PostgresStore,
    read_write_role: &str,
    read_only_role: &str,
    trusted_definer_routines: &BTreeSet<String>,
) -> StorageResult<SchemaRolesReport> {
    let schema = store.schema().to_owned();
    validate_postgres_schema_name(&schema).map_err(|error| StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: REPORT_GRANTS_OP.into(),
        message: error.to_string(),
    })?;
    validate_role_name(read_write_role, "read_write_role", REPORT_GRANTS_OP)?;
    validate_role_name(read_only_role, "read_only_role", REPORT_GRANTS_OP)?;

    let guarded = store.begin_read_transaction().await?;
    let tx = guarded.as_transaction();
    let schema_owner = lookup_schema_owner(tx, &schema).await?;
    let read_write = read_role_grants_in_tx(
        tx,
        &schema,
        &schema_owner,
        read_write_role,
        trusted_definer_routines,
    )
    .await?;
    let read_only = read_role_grants_in_tx(
        tx,
        &schema,
        &schema_owner,
        read_only_role,
        trusted_definer_routines,
    )
    .await?;
    guarded.commit().await.map_err(driver(REPORT_GRANTS_OP))?;
    Ok(SchemaRolesReport {
        schema,
        schema_owner,
        read_write,
        read_only,
    })
}

async fn lookup_schema_owner(tx: &Transaction<'_>, schema: &str) -> StorageResult<String> {
    let rows = tx
        .query_typed(
            "SELECT pg_catalog.pg_get_userbyid(nspowner) \
             FROM pg_catalog.pg_namespace WHERE nspname = $1",
            &[(&schema, Type::TEXT)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    rows.first()
        .ok_or_else(|| StorageError::NotFound {
            capability: StorageCapability::Sql,
            resource: "postgres_schema",
            key: schema.to_owned(),
        })?
        .try_get(0)
        .map_err(driver(REPORT_GRANTS_OP))
}

async fn read_role_grants_in_tx(
    tx: &Transaction<'_>,
    schema: &str,
    schema_owner: &str,
    role: &str,
    trusted: &BTreeSet<String>,
) -> StorageResult<RoleGrantReport> {
    let role_rows = tx
        .query_typed(
            "SELECT oid FROM pg_catalog.pg_roles WHERE rolname = $1",
            &[(&role, Type::TEXT)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let role_oid: u32 = role_rows
        .first()
        .ok_or_else(|| StorageError::NotFound {
            capability: StorageCapability::Sql,
            resource: "postgres_role",
            key: role.to_owned(),
        })?
        .try_get(0)
        .map_err(driver(REPORT_GRANTS_OP))?;

    let mut effective_write_roles: BTreeMap<String, RoleWritePrivileges> = BTreeMap::new();

    let effective_schema_rows = tx
        .query_typed(
            "SELECT \
                 r.oid = $2, \
                 r.rolname::TEXT, \
                 pg_catalog.has_schema_privilege(r.oid, n.oid, 'USAGE'), \
                 pg_catalog.has_schema_privilege(r.oid, n.oid, 'CREATE') \
             FROM pg_catalog.pg_namespace n \
             JOIN pg_catalog.pg_roles r \
               ON pg_catalog.pg_has_role($2, r.oid, 'MEMBER') \
             WHERE n.nspname = $1 \
             ORDER BY r.rolname",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    if effective_schema_rows.is_empty() {
        return Err(StorageError::NotFound {
            capability: StorageCapability::Sql,
            resource: "postgres_schema",
            key: schema.to_owned(),
        });
    }
    let mut effective_schema_usage = false;
    let mut effective_schema_create = false;
    for row in effective_schema_rows {
        let is_target_role: bool = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let member_role: String = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let has_usage: bool = row.try_get(2).map_err(driver(REPORT_GRANTS_OP))?;
        let has_create: bool = row.try_get(3).map_err(driver(REPORT_GRANTS_OP))?;
        if is_target_role {
            effective_schema_usage = has_usage;
        }
        if has_create {
            effective_schema_create = true;
            effective_write_roles
                .entry(member_role)
                .or_default()
                .schema_create = true;
        }
    }

    let schema_rows = tx
        .query_typed(
            "SELECT DISTINCT a.privilege_type \
             FROM pg_catalog.pg_namespace n \
             CROSS JOIN LATERAL pg_catalog.aclexplode(n.nspacl) AS a \
             WHERE n.nspname = $1 AND a.grantee = $2 \
             ORDER BY a.privilege_type",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut schema_privileges = BTreeSet::new();
    for row in schema_rows {
        schema_privileges.insert(
            row.try_get::<_, String>(0)
                .map_err(driver(REPORT_GRANTS_OP))?,
        );
    }

    let table_rows = tx
        .query_typed(
            "SELECT \
                 c.relname::TEXT, \
                 a.privilege_type, \
                 pg_catalog.has_table_privilege($2, c.oid, 'SELECT') \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN LATERAL ( \
                 SELECT acl.privilege_type \
                 FROM pg_catalog.aclexplode(c.relacl) AS acl \
                 WHERE acl.grantee = $2 \
             ) AS a ON true \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
             ORDER BY c.relname, a.privilege_type",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut table_privileges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut effective_readable_tables = BTreeSet::new();
    for row in table_rows {
        let name: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let priv_type: Option<String> = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let can_select: bool = row.try_get(2).map_err(driver(REPORT_GRANTS_OP))?;
        let entry = table_privileges.entry(name.clone()).or_default();
        if let Some(priv_type) = priv_type {
            entry.insert(priv_type);
        }
        if can_select {
            effective_readable_tables.insert(name);
        }
    }

    let writable_table_rows = tx
        .query_typed(
            "SELECT \
                 r.rolname::TEXT, \
                 c.relname::TEXT, \
                 pg_catalog.has_any_column_privilege(r.oid, c.oid, 'INSERT,UPDATE') \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_catalog.pg_roles r \
               ON pg_catalog.pg_has_role($2, r.oid, 'MEMBER') \
             WHERE n.nspname = $1 \
               AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
               AND ( \
                   pg_catalog.has_table_privilege( \
                       r.oid, c.oid, 'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER' \
                   ) \
                   OR pg_catalog.has_any_column_privilege(r.oid, c.oid, 'INSERT,UPDATE') \
               ) \
             ORDER BY r.rolname, c.relname",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut effective_writable_tables = BTreeSet::new();
    let mut effective_writable_column_tables = BTreeSet::new();
    for row in writable_table_rows {
        let member_role: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let table_name: String = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let can_write_columns: bool = row.try_get(2).map_err(driver(REPORT_GRANTS_OP))?;
        effective_writable_tables.insert(table_name.clone());
        let role_writes = effective_write_roles.entry(member_role).or_default();
        role_writes.writable_tables.insert(table_name.clone());
        if can_write_columns {
            effective_writable_column_tables.insert(table_name.clone());
            role_writes.writable_column_tables.insert(table_name);
        }
    }

    let sequence_rows = tx
        .query_typed(
            "SELECT \
                 c.relname::TEXT, \
                 a.privilege_type \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN LATERAL ( \
                 SELECT acl.privilege_type \
                 FROM pg_catalog.aclexplode(c.relacl) AS acl \
                 WHERE acl.grantee = $2 \
             ) AS a ON true \
             WHERE n.nspname = $1 AND c.relkind = 'S' \
             ORDER BY c.relname, a.privilege_type",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut sequence_privileges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in sequence_rows {
        let name: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let priv_type: Option<String> = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let entry = sequence_privileges.entry(name).or_default();
        if let Some(priv_type) = priv_type {
            entry.insert(priv_type);
        }
    }

    let writable_sequence_rows = tx
        .query_typed(
            "SELECT \
                 r.rolname::TEXT, \
                 c.relname::TEXT \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_catalog.pg_roles r \
               ON pg_catalog.pg_has_role($2, r.oid, 'MEMBER') \
             WHERE n.nspname = $1 \
               AND c.relkind = 'S' \
               AND pg_catalog.has_sequence_privilege(r.oid, c.oid, 'USAGE,UPDATE') \
             ORDER BY r.rolname, c.relname",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut effective_writable_sequences = BTreeSet::new();
    for row in writable_sequence_rows {
        let member_role: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let seq_name: String = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        effective_writable_sequences.insert(seq_name.clone());
        effective_write_roles
            .entry(member_role)
            .or_default()
            .writable_sequences
            .insert(seq_name);
    }

    let definer_routine_rows = tx
        .query_typed(
            "SELECT \
                 r.rolname::TEXT, \
                 CASE WHEN n.nspname = $1 THEN '' \
                   ELSE pg_catalog.quote_ident(n.nspname) || '.' END \
                 || p.proname::TEXT || '(' || pg_catalog.oidvectortypes(p.proargtypes) || ')', \
                 n.nspname <> $1 \
             FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             JOIN pg_catalog.pg_roles r \
               ON pg_catalog.pg_has_role($2, r.oid, 'MEMBER') \
             WHERE p.prosecdef \
               AND pg_catalog.has_function_privilege(r.oid, p.oid, 'EXECUTE') \
               AND (n.nspname = $1 OR EXISTS ( \
                 SELECT 1 FROM pg_catalog.pg_namespace s \
                 WHERE s.nspname = $1 \
                   AND (pg_catalog.pg_has_role(p.proowner, s.nspowner, 'USAGE') \
                     OR pg_catalog.has_schema_privilege(p.proowner, s.oid, 'CREATE') \
                     OR EXISTS ( \
                       SELECT 1 FROM pg_catalog.pg_class c \
                       WHERE c.relnamespace = s.oid \
                         AND CASE \
                           WHEN c.relkind IN ('r', 'p', 'v', 'm', 'f') THEN \
                             pg_catalog.has_table_privilege(p.proowner, c.oid, \
                               'INSERT, UPDATE, DELETE, TRUNCATE, TRIGGER') \
                             OR pg_catalog.has_any_column_privilege(p.proowner, c.oid, \
                               'INSERT, UPDATE') \
                           WHEN c.relkind = 'S' THEN \
                             pg_catalog.has_sequence_privilege(p.proowner, c.oid, 'UPDATE') \
                           ELSE false \
                         END)))) \
             ORDER BY 1, 2",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut effective_executable_definer_routines = BTreeSet::new();
    let mut trusted_definer_routines = BTreeSet::new();
    for row in definer_routine_rows {
        let member_role: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let routine: String = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let trustable: bool = row.try_get(2).map_err(driver(REPORT_GRANTS_OP))?;
        if trustable && trusted.contains(&routine) {
            trusted_definer_routines.insert(routine);
            continue;
        }
        effective_executable_definer_routines.insert(routine.clone());
        effective_write_roles
            .entry(member_role)
            .or_default()
            .executable_definer_routines
            .insert(routine);
    }

    let default_rows = tx
        .query_typed(
            "SELECT DISTINCT \
                 r.rolname::TEXT AS role_name, \
                 d.defaclobjtype::TEXT AS obj_type, \
                 a.privilege_type \
             FROM pg_catalog.pg_default_acl d \
             JOIN pg_catalog.pg_namespace n \
               ON (d.defaclnamespace = n.oid OR d.defaclnamespace = 0::oid) \
              AND n.nspowner = d.defaclrole \
             CROSS JOIN LATERAL pg_catalog.aclexplode(d.defaclacl) AS a \
             JOIN pg_catalog.pg_roles r \
               ON pg_catalog.pg_has_role($2, r.oid, 'MEMBER') \
             WHERE n.nspname = $1 \
               AND d.defaclobjtype IN ('r', 'S') \
               AND CASE \
                   WHEN a.grantee = 0::oid THEN true \
                   ELSE pg_catalog.pg_has_role(r.oid, a.grantee, 'USAGE') \
               END \
             ORDER BY role_name, obj_type, a.privilege_type",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut default_table_privileges = BTreeSet::new();
    let mut default_sequence_privileges = BTreeSet::new();
    for row in default_rows {
        let member_role: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let obj_type: String = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let priv_type: String = row.try_get(2).map_err(driver(REPORT_GRANTS_OP))?;
        match obj_type.as_str() {
            "r" => {
                if priv_type != "SELECT" {
                    effective_write_roles
                        .entry(member_role)
                        .or_default()
                        .default_table_writes
                        .insert(priv_type.clone());
                }
                default_table_privileges.insert(priv_type);
            }
            "S" => {
                if priv_type == "USAGE" || priv_type == "UPDATE" {
                    effective_write_roles
                        .entry(member_role)
                        .or_default()
                        .default_sequence_writes
                        .insert(priv_type.clone());
                }
                default_sequence_privileges.insert(priv_type);
            }
            _ => {}
        }
    }

    Ok(RoleGrantReport {
        schema: schema.to_owned(),
        role: role.to_owned(),
        schema_owner: schema_owner.to_owned(),
        schema_privileges,
        table_privileges,
        sequence_privileges,
        default_table_privileges,
        default_sequence_privileges,
        effective_schema_usage,
        effective_schema_create,
        effective_readable_tables,
        effective_writable_tables,
        effective_writable_column_tables,
        effective_writable_sequences,
        effective_executable_definer_routines,
        trusted_definer_routines,
        effective_write_roles,
    })
}

#[cfg(test)]
#[path = "roles_tests.rs"]
mod tests;
