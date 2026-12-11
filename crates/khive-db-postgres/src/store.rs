//! One schema of a Postgres database opened as a khive store (ADR-228, slice 1).

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use khive_storage::{validate_postgres_schema_name, PostgresUrl, StorageCapability, StorageError};
use tokio_postgres::types::Type;
use tokio_postgres::{Client, Transaction};

use crate::connect::{connect, settings, Settings};
use crate::schema::{advisory_key, ledger_ddl, ledger_name, quote_ident, Migration, MIGRATIONS};
use crate::writer_claim::{verify_writer_claim_in_tx, writer_claim_lost_error, WriterClaimCell};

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
    settings: Settings,
    schema: String,
    mode: OpenMode,
    identity: String,
    /// Set when a write unit was dropped with its transaction still open.
    abandoned_transaction: AtomicBool,
    /// Shared single-writer project claim state when managed through [`crate::PostgresStores`].
    writer_claim: WriterClaimCell,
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
        let settings = settings(url)?;
        let client = connect(&settings).await?;
        let mut store = Self {
            client,
            settings,
            schema: schema.to_owned(),
            mode,
            identity: format!("postgres://{}#{schema}", url.server_identity()),
            abandoned_transaction: AtomicBool::new(false),
            writer_claim: WriterClaimCell::new(),
        };
        if mode == OpenMode::ReadWrite {
            for migration in MIGRATIONS {
                store.apply(migration).await?;
            }
        }
        store.verify_schema().await?;
        Ok(store)
    }

    /// Open an additional or replacement connection for a [`crate::PostgresStores`] pool.
    ///
    /// Uses the same connection settings, mode, schema, identity, and shared writer claim cell as
    /// the first connection, and verifies the schema version without re-running migrations.
    pub(crate) async fn open_pooled(
        settings: Settings,
        schema: String,
        mode: OpenMode,
        identity: String,
        writer_claim: WriterClaimCell,
    ) -> Result<Self, StorageError> {
        let client = connect(&settings).await?;
        let mut store = Self {
            client,
            settings,
            schema,
            mode,
            identity,
            abandoned_transaction: AtomicBool::new(false),
            writer_claim,
        };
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

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    pub(crate) fn settings(&self) -> &Settings {
        &self.settings
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    pub(crate) fn writer_claim(&self) -> &WriterClaimCell {
        &self.writer_claim
    }

    /// Record that a write unit was dropped with its transaction still open on this client.
    pub(crate) fn mark_abandoned_transaction(&self) {
        self.abandoned_transaction.store(true, Ordering::Release);
    }

    pub(crate) fn has_abandoned_transaction(&self) -> bool {
        self.abandoned_transaction.load(Ordering::Acquire)
    }

    /// Roll back a transaction a dropped write unit left open, if there is one.
    ///
    /// Returns `true` when the connection is clean (either no transaction was abandoned or the
    /// rollback succeeded), and `false` when rollback failed and the connection must be discarded.
    pub(crate) async fn roll_back_abandoned_transaction(&self) -> bool {
        if self.abandoned_transaction.swap(false, Ordering::AcqRel)
            && self.client.batch_execute("ROLLBACK").await.is_err()
        {
            self.abandoned_transaction.store(true, Ordering::Release);
            return false;
        }
        true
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

    /// A `READ COMMITTED` transaction that may write without checking the handle's writer claim.
    /// Used by the claim lifecycle operations themselves (`take`, `renew`, `release`).
    pub(crate) async fn write_transaction_unchecked(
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

    /// A `READ COMMITTED` transaction that may write. A store opened read-only refuses it
    /// before anything reaches the database.
    ///
    /// When this store has an active writer claim, the transaction verifies the claim as its first
    /// step after `BEGIN`: locking an unexpired own row `FOR KEY SHARE`, or renewing an expired own
    /// row in place in the same transaction. If the claim row is missing or held by another
    /// holder, the transaction is rolled back, the claim is marked lost, and the call refuses.
    /// Once marked lost, every later write refuses before touching the database.
    pub async fn write_transaction(
        &mut self,
        operation: &'static str,
    ) -> Result<Transaction<'_>, StorageError> {
        check_writable(self.mode, operation)?;
        let active_claim = self.writer_claim.prepare_write_check(operation)?;
        let transaction = self
            .client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::ReadCommitted)
            .start()
            .await
            .map_err(driver(operation))?;
        if let Some((project, holder, lease)) = active_claim {
            let quoted_schema = quote_ident(&self.schema);
            match verify_writer_claim_in_tx(
                transaction.client(),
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
                    let _ = transaction.rollback().await;
                    self.writer_claim.mark_lost(&project, &holder);
                    return Err(writer_claim_lost_error(operation, &project));
                }
                Err(error) => {
                    let _ = transaction.rollback().await;
                    return Err(error);
                }
            }
        }
        Ok(transaction)
    }

    /// The ledger rows the schema holds, by version: version and checksum.
    pub async fn applied_migrations(&mut self) -> Result<Vec<(i64, String)>, StorageError> {
        let ledger = ledger_name(&self.schema);
        let transaction = self.read_transaction().await?;
        let present = relation_exists(&transaction, &ledger, SCHEMA_VERSION_CHECK).await?;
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
        let checksum = migration.checksum();
        let transaction = self.client.transaction().await.map_err(driver(MIGRATE))?;
        acquire_migration_lock(&transaction, &schema, MIGRATE).await?;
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
        if !relation_exists(&transaction, &ledger, MIGRATE).await? {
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
