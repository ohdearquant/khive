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
    /// Whether `role` effectively holds `CREATE` on `schema` (counting inheritance and `PUBLIC`),
    /// as reported by `has_schema_privilege`.
    pub effective_schema_create: bool,
    /// Tables in `schema` on which `role` effectively holds `SELECT` (counting inheritance and
    /// `PUBLIC`), as reported by `has_table_privilege`.
    pub effective_readable_tables: BTreeSet<String>,
    /// Tables in `schema` on which `role` effectively holds any write privilege
    /// (`INSERT`, `UPDATE`, `DELETE`, or `TRUNCATE`, counting inheritance and `PUBLIC`),
    /// as reported by `has_table_privilege`.
    pub effective_writable_tables: BTreeSet<String>,
    /// Sequences in `schema` on which `role` effectively holds any write privilege
    /// (`USAGE` or `UPDATE`, counting inheritance and `PUBLIC`), as reported by
    /// `has_sequence_privilege`.
    pub effective_writable_sequences: BTreeSet<String>,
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
    /// based on effective privileges reported by Postgres: `USAGE` and no `CREATE` on the schema,
    /// `SELECT` and no write privilege (`INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`) on every table
    /// in the schema, no write privilege (`USAGE`, `UPDATE`) on any sequence in the schema,
    /// `SELECT`-only default privileges for future tables, and no `USAGE` or `UPDATE` default
    /// privileges for future sequences.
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
            && self.effective_writable_sequences.is_empty()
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
    let tx = store.write_transaction(GRANT_ROLES_OP).await?;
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
pub async fn report_role_grants(
    store: &mut PostgresStore,
    role: &str,
) -> StorageResult<RoleGrantReport> {
    let schema = store.schema().to_owned();
    validate_postgres_schema_name(&schema).map_err(|error| StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: REPORT_GRANTS_OP.into(),
        message: error.to_string(),
    })?;
    validate_role_name(role, "role", REPORT_GRANTS_OP)?;

    let tx = store.read_transaction().await?;
    let schema_owner = lookup_schema_owner(&tx, &schema).await?;
    let report = read_role_grants_in_tx(&tx, &schema, &schema_owner, role).await?;
    tx.commit().await.map_err(driver(REPORT_GRANTS_OP))?;
    Ok(report)
}

/// Read `pg_catalog` in one `READ ONLY` transaction and report the grants held by both
/// `read_write_role` and `read_only_role` on `store.schema()`.
pub async fn report_schema_role_grants(
    store: &mut PostgresStore,
    read_write_role: &str,
    read_only_role: &str,
) -> StorageResult<SchemaRolesReport> {
    let schema = store.schema().to_owned();
    validate_postgres_schema_name(&schema).map_err(|error| StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: REPORT_GRANTS_OP.into(),
        message: error.to_string(),
    })?;
    validate_role_name(read_write_role, "read_write_role", REPORT_GRANTS_OP)?;
    validate_role_name(read_only_role, "read_only_role", REPORT_GRANTS_OP)?;

    let tx = store.read_transaction().await?;
    let schema_owner = lookup_schema_owner(&tx, &schema).await?;
    let read_write = read_role_grants_in_tx(&tx, &schema, &schema_owner, read_write_role).await?;
    let read_only = read_role_grants_in_tx(&tx, &schema, &schema_owner, read_only_role).await?;
    tx.commit().await.map_err(driver(REPORT_GRANTS_OP))?;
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

    let effective_schema_rows = tx
        .query_typed(
            "SELECT \
                 pg_catalog.has_schema_privilege($2, n.oid, 'USAGE'), \
                 pg_catalog.has_schema_privilege($2, n.oid, 'CREATE') \
             FROM pg_catalog.pg_namespace n \
             WHERE n.nspname = $1",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let effective_schema_row =
        effective_schema_rows
            .first()
            .ok_or_else(|| StorageError::NotFound {
                capability: StorageCapability::Sql,
                resource: "postgres_schema",
                key: schema.to_owned(),
            })?;
    let effective_schema_usage: bool = effective_schema_row
        .try_get(0)
        .map_err(driver(REPORT_GRANTS_OP))?;
    let effective_schema_create: bool = effective_schema_row
        .try_get(1)
        .map_err(driver(REPORT_GRANTS_OP))?;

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
                 pg_catalog.has_table_privilege($2, c.oid, 'SELECT'), \
                 pg_catalog.has_table_privilege($2, c.oid, 'INSERT,UPDATE,DELETE,TRUNCATE') \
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
    let mut effective_writable_tables = BTreeSet::new();
    for row in table_rows {
        let name: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let priv_type: Option<String> = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let can_select: bool = row.try_get(2).map_err(driver(REPORT_GRANTS_OP))?;
        let can_write: bool = row.try_get(3).map_err(driver(REPORT_GRANTS_OP))?;
        let entry = table_privileges.entry(name.clone()).or_default();
        if let Some(priv_type) = priv_type {
            entry.insert(priv_type);
        }
        if can_select {
            effective_readable_tables.insert(name.clone());
        }
        if can_write {
            effective_writable_tables.insert(name);
        }
    }

    let sequence_rows = tx
        .query_typed(
            "SELECT \
                 c.relname::TEXT, \
                 a.privilege_type, \
                 pg_catalog.has_sequence_privilege($2, c.oid, 'USAGE,UPDATE') \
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
    let mut effective_writable_sequences = BTreeSet::new();
    for row in sequence_rows {
        let name: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let priv_type: Option<String> = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let can_write: bool = row.try_get(2).map_err(driver(REPORT_GRANTS_OP))?;
        let entry = sequence_privileges.entry(name.clone()).or_default();
        if let Some(priv_type) = priv_type {
            entry.insert(priv_type);
        }
        if can_write {
            effective_writable_sequences.insert(name);
        }
    }

    let default_rows = tx
        .query_typed(
            "WITH RECURSIVE role_closure(oid) AS ( \
                 SELECT $2::oid \
                 UNION \
                 SELECT m.roleid \
                 FROM pg_catalog.pg_auth_members m \
                 JOIN role_closure rc ON m.member = rc.oid \
             ) \
             SELECT DISTINCT d.defaclobjtype::TEXT AS obj_type, a.privilege_type \
             FROM pg_catalog.pg_default_acl d \
             JOIN pg_catalog.pg_namespace n \
               ON (d.defaclnamespace = n.oid OR d.defaclnamespace = 0::oid) \
              AND n.nspowner = d.defaclrole \
             CROSS JOIN LATERAL pg_catalog.aclexplode(d.defaclacl) AS a \
             WHERE n.nspname = $1 \
               AND d.defaclobjtype IN ('r', 'S') \
               AND (a.grantee = 0::oid OR a.grantee IN (SELECT oid FROM role_closure)) \
             ORDER BY obj_type, a.privilege_type",
            &[(&schema, Type::TEXT), (&role_oid, Type::OID)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut default_table_privileges = BTreeSet::new();
    let mut default_sequence_privileges = BTreeSet::new();
    for row in default_rows {
        let obj_type: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let priv_type: String = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        match obj_type.as_str() {
            "r" => {
                default_table_privileges.insert(priv_type);
            }
            "S" => {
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
        effective_writable_sequences,
    })
}

#[cfg(test)]
#[path = "roles_tests.rs"]
mod tests;
