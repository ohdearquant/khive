//! One schema of a Postgres database opened as a khive store (ADR-228, slice 1).

use std::fmt;

use khive_storage::{validate_postgres_schema_name, PostgresUrl, StorageCapability, StorageError};
use tokio_postgres::types::Type;
use tokio_postgres::{Client, Transaction};

use crate::connect::{connect, settings_with_options, OpenOptions};
use crate::schema::{advisory_key, ledger_ddl, ledger_name, quote_ident, Migration, MIGRATIONS};

const MIGRATE: &str = "postgres_migrate";
const SCHEMA_VERSION_CHECK: &str = "postgres_schema_version";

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
    /// Open `schema` of the database `url` names with default [`OpenOptions`]. The schema name
    /// is checked first, and no error carries the URL's password or any of its query parameter
    /// values.
    pub async fn open(
        url: &PostgresUrl,
        schema: &str,
        mode: OpenMode,
    ) -> Result<Self, StorageError> {
        Self::open_with_options(url, schema, mode, &OpenOptions::default()).await
    }

    /// Open `schema` of the database `url` names using `options` (for example a custom CA root
    /// certificate file for `sslmode=verify-full`). The schema name and root certificate file
    /// are validated before any network connection is attempted.
    pub async fn open_with_options(
        url: &PostgresUrl,
        schema: &str,
        mode: OpenMode,
        options: &OpenOptions,
    ) -> Result<Self, StorageError> {
        validate_postgres_schema_name(schema).map_err(|error| StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: "postgres_open".into(),
            message: error.to_string(),
        })?;
        let client = connect(&settings_with_options(url, options)?).await?;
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
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
