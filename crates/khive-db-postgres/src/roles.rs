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
    /// Default privileges for future tables created by `schema_owner` in `schema`.
    pub default_table_privileges: BTreeSet<String>,
    /// Default privileges for future sequences created by `schema_owner` in `schema`.
    pub default_sequence_privileges: BTreeSet<String>,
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

    /// Whether this role holds exactly the read-only grants [`grant_schema_roles`] assigns,
    /// with no schema `CREATE` privilege and no write privilege on any current or future table.
    pub fn has_expected_read_only_grants(&self) -> bool {
        let select_only = |privs: &BTreeSet<String>| privs.len() == 1 && privs.contains("SELECT");
        self.schema_privileges.contains("USAGE")
            && !self.schema_privileges.contains("CREATE")
            && !self.table_privileges.is_empty()
            && self.table_privileges.values().all(select_only)
            && select_only(&self.default_table_privileges)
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
    let role_exists = tx
        .query_typed(
            "SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $1",
            &[(&role, Type::TEXT)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    if role_exists.is_empty() {
        return Err(StorageError::NotFound {
            capability: StorageCapability::Sql,
            resource: "postgres_role",
            key: role.to_owned(),
        });
    }

    let schema_rows = tx
        .query_typed(
            "SELECT DISTINCT a.privilege_type \
             FROM pg_catalog.pg_namespace n \
             CROSS JOIN LATERAL pg_catalog.aclexplode(n.nspacl) AS a \
             JOIN pg_catalog.pg_roles r ON r.oid = a.grantee \
             WHERE n.nspname = $1 AND r.rolname = $2 \
             ORDER BY a.privilege_type",
            &[(&schema, Type::TEXT), (&role, Type::TEXT)],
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
            "SELECT c.relname::TEXT, a.privilege_type \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN LATERAL ( \
                 SELECT acl.privilege_type \
                 FROM pg_catalog.aclexplode(c.relacl) AS acl \
                 JOIN pg_catalog.pg_roles r ON r.oid = acl.grantee \
                 WHERE r.rolname = $2 \
             ) AS a ON true \
             WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f') \
             ORDER BY c.relname, a.privilege_type",
            &[(&schema, Type::TEXT), (&role, Type::TEXT)],
        )
        .await
        .map_err(driver(REPORT_GRANTS_OP))?;
    let mut table_privileges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in table_rows {
        let name: String = row.try_get(0).map_err(driver(REPORT_GRANTS_OP))?;
        let priv_type: Option<String> = row.try_get(1).map_err(driver(REPORT_GRANTS_OP))?;
        let entry = table_privileges.entry(name).or_default();
        if let Some(priv_type) = priv_type {
            entry.insert(priv_type);
        }
    }

    let sequence_rows = tx
        .query_typed(
            "SELECT c.relname::TEXT, a.privilege_type \
             FROM pg_catalog.pg_class c \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             LEFT JOIN LATERAL ( \
                 SELECT acl.privilege_type \
                 FROM pg_catalog.aclexplode(c.relacl) AS acl \
                 JOIN pg_catalog.pg_roles r ON r.oid = acl.grantee \
                 WHERE r.rolname = $2 \
             ) AS a ON true \
             WHERE n.nspname = $1 AND c.relkind = 'S' \
             ORDER BY c.relname, a.privilege_type",
            &[(&schema, Type::TEXT), (&role, Type::TEXT)],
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

    let default_rows = tx
        .query_typed(
            "SELECT d.defaclobjtype::TEXT, a.privilege_type \
             FROM pg_catalog.pg_default_acl d \
             JOIN pg_catalog.pg_namespace n \
               ON n.oid = d.defaclnamespace AND n.nspowner = d.defaclrole \
             CROSS JOIN LATERAL pg_catalog.aclexplode(d.defaclacl) AS a \
             JOIN pg_catalog.pg_roles r ON r.oid = a.grantee \
             WHERE n.nspname = $1 AND r.rolname = $2 AND d.defaclobjtype IN ('r', 'S') \
             ORDER BY d.defaclobjtype, a.privilege_type",
            &[(&schema, Type::TEXT), (&role, Type::TEXT)],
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
    })
}

#[cfg(test)]
#[path = "roles_tests.rs"]
mod tests;
