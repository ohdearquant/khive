//! SQL access capability traits.

use std::any::Any;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Instant;

use async_trait::async_trait;

use crate::types::{PageRequest, SqlRow, SqlStatement, SqlValue, StorageResult};
use crate::StorageError;

/// A boxed future, borrowing from the `&mut dyn SqlWriter` an
/// [`AtomicUnitOp`] is called with (see [`SqlAccess::atomic_unit`]).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A caller-supplied unit of work to run as ONE atomic operation via
/// [`SqlAccess::atomic_unit`] (ADR-067 Component A, Fork C slice 2).
///
/// `op` receives a live `&mut dyn SqlWriter` already inside an open write
/// transaction — it may issue DML and synchronous read assertions (no bare `BEGIN`/`COMMIT`/
/// `ROLLBACK`; the caller-visible transaction boundary is owned entirely by
/// `atomic_unit`, exactly like the existing `execute_batch` contract) — and
/// returns its result type-erased via `Box<dyn Any + Send>` so this trait
/// method stays object-safe (no method-level generics on a trait used as
/// `dyn SqlAccess`). Callers downcast the returned box back to their own
/// concrete outcome type.
pub type AtomicUnitOp = Box<
    dyn for<'w> FnOnce(&'w mut dyn SqlWriter) -> BoxFuture<'w, StorageResult<Box<dyn Any + Send>>>
        + Send,
>;

/// Closed set of parameter-free maintenance statements executed outside the
/// writer's per-request transaction wrapper.
///
/// Every variant renders a static SQL literal. Commands that require a caller
/// value, such as a destination path, need a separate parameter-bound primitive;
/// this set deliberately has no raw SQL variant or string conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopLevelMaintenance {
    /// Reclaim unused database pages with `VACUUM`.
    Vacuum,
    /// Checkpoint the write-ahead log and truncate it to zero bytes.
    WalCheckpointTruncate,
}

impl TopLevelMaintenance {
    /// Render the reviewed, parameter-free SQL literal for this operation.
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Vacuum => "VACUUM;",
            Self::WalCheckpointTruncate => "PRAGMA wal_checkpoint(TRUNCATE);",
        }
    }
}

/// The SQL dialect a store reads and writes (ADR-228).
///
/// A statement builder that writes dialect-specific text is chosen by the
/// dialect of the store it is given, so a store never receives text written
/// for another dialect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SqlDialect {
    /// SQLite, the dialect of every store khive-db opens.
    #[default]
    Sqlite,
    /// Postgres.
    Postgres,
}

pub use khive_types::PackPostgresMigration;

/// Why a pack's Postgres migration list failed validation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackPostgresMigrationError {
    /// Versions must start at 1 and advance by 1 with no gaps or duplicates.
    #[error(
        "pack Postgres migration at index {index} has version {found}; expected {expected} (versions must be contiguous starting at 1)"
    )]
    NonContiguousVersion {
        index: usize,
        expected: u32,
        found: u32,
    },
    /// A migration name was empty or whitespace-only.
    #[error("pack Postgres migration version {version} has an empty name")]
    EmptyName { version: u32 },
    /// Two migrations in the same pack declared the same name.
    #[error("duplicate pack Postgres migration name {name:?} at version {version}")]
    DuplicateName { version: u32, name: String },
    /// A migration's SQL text was empty or whitespace-only.
    #[error("pack Postgres migration {version} ({name}) has empty SQL text")]
    EmptyText { version: u32, name: String },
    /// A migration's SQL text referenced `search_path`, which Postgres stores never alter.
    #[error("pack Postgres migration {version} ({name}) must not reference search_path")]
    ContainsSearchPath { version: u32, name: String },
    /// A `{schema}` in the SQL text was not followed by `.`: the token has no escape, and
    /// migration text names every object `{schema}.<name>`.
    #[error(
        "pack Postgres migration {version} ({name}) has a {{schema}} token not followed by `.` at byte {offset}"
    )]
    BareSchemaToken {
        version: u32,
        name: String,
        offset: usize,
    },
}

/// Validate a pack's forward-only Postgres migration list.
///
/// Checks that versions are contiguous starting at `1`, names are non-empty
/// and unique within the list, SQL text is non-empty, SQL text contains
/// no `search_path` (case-insensitive), and every `{schema}` in the text is
/// followed by `.`, including inside string literals and function bodies,
/// because the migrator replaces every occurrence.
pub fn validate_pack_postgres_migrations(
    migrations: &[PackPostgresMigration],
) -> Result<(), PackPostgresMigrationError> {
    let mut seen_names = std::collections::HashSet::with_capacity(migrations.len());
    for (index, migration) in migrations.iter().enumerate() {
        let expected = u32::try_from(index + 1).map_err(|_| {
            PackPostgresMigrationError::NonContiguousVersion {
                index,
                expected: u32::MAX,
                found: migration.version,
            }
        })?;
        if migration.version != expected {
            return Err(PackPostgresMigrationError::NonContiguousVersion {
                index,
                expected,
                found: migration.version,
            });
        }
        if migration.name.trim().is_empty() {
            return Err(PackPostgresMigrationError::EmptyName {
                version: migration.version,
            });
        }
        if !seen_names.insert(migration.name) {
            return Err(PackPostgresMigrationError::DuplicateName {
                version: migration.version,
                name: migration.name.to_owned(),
            });
        }
        if migration.text.trim().is_empty() {
            return Err(PackPostgresMigrationError::EmptyText {
                version: migration.version,
                name: migration.name.to_owned(),
            });
        }
        if migration.text.to_ascii_lowercase().contains("search_path") {
            return Err(PackPostgresMigrationError::ContainsSearchPath {
                version: migration.version,
                name: migration.name.to_owned(),
            });
        }
        if let Some(offset) = bare_schema_token_offset(migration.text) {
            return Err(PackPostgresMigrationError::BareSchemaToken {
                version: migration.version,
                name: migration.name.to_owned(),
                offset,
            });
        }
    }
    Ok(())
}

/// Byte offset of the first `{schema}` in `text` that is not followed by `.`, if any.
fn bare_schema_token_offset(text: &str) -> Option<usize> {
    const TOKEN: &str = "{schema}";
    text.match_indices(TOKEN)
        .find(|(offset, _)| !text[offset + TOKEN.len()..].starts_with('.'))
        .map(|(offset, _)| offset)
}

/// A completed storage-layer copy (ADR-100, 2026-10-24 amendment).
///
/// Only a successful return establishes completeness; an interrupted process
/// can leave an incomplete destination that must not be reused automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseCopy {
    pub destination: PathBuf,
    pub size_bytes: u64,
}

/// Owned state for consuming one SQL result in statement order.
///
/// A consumer must do bounded synchronous work and must not reenter SQL or wait
/// for another operation on the same connection. Only private output should be
/// accumulated: a failed query does not return the consumer, but cannot undo
/// external side effects performed by it. Cancellation cannot preempt a blocked
/// consumer; an interrupt hard-cap timeout may leave the worker owning it until
/// that worker exits.
pub trait SqlRowConsumer: Send + 'static {
    /// Consume one owned row, which may be dropped before the next row is read.
    fn push_row(&mut self, row: SqlRow) -> StorageResult<()>;

    /// Recover the concrete accumulator after a successful query.
    /// A failed downcast must be handled as a storage error by the caller.
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send>;
}

/// Read-capable SQL connection.
#[async_trait]
pub trait SqlReader: Send + 'static {
    /// Execute `statement` and return the first row, or `None` if the result set is empty.
    /// Implementations must not convert later matching rows into owned values.
    /// Implementations may stop stepping the statement early, so statements with
    /// side effects (e.g. DML with `RETURNING`) must not be issued through this
    /// method; use [`SqlWriter::execute`] or [`SqlWriter::execute_batch`] for writes.
    async fn query_row(&mut self, statement: SqlStatement) -> StorageResult<Option<SqlRow>>;
    /// Execute `statement` and return all rows.
    ///
    /// This compatibility primitive has no result-size bound. Callers that do
    /// not already constrain their SQL should use [`Self::query_page`].
    async fn query_all(&mut self, statement: SqlStatement) -> StorageResult<Vec<SqlRow>>;
    /// Consume one read-only statement without collecting all owned rows.
    ///
    /// Returns the same owned consumer only after successful completion. Driver,
    /// consumer and cancellation errors expose no partially accumulated consumer.
    /// The database engine may still buffer or sort rows for its query plan.
    /// Transaction-control statements and writes are not accepted through this
    /// method; an already-open read transaction remains owned by the reader.
    ///
    /// Unsupported backends fail explicitly instead of calling `query_all`.
    /// On cancellation a backend may detach an interrupt-resistant worker after
    /// its hard cap; that worker keeps its consumer and admission until it exits.
    async fn query_consume(
        &mut self,
        _statement: SqlStatement,
        _consumer: Box<dyn SqlRowConsumer>,
    ) -> StorageResult<Box<dyn SqlRowConsumer>> {
        Err(StorageError::Unsupported {
            capability: crate::StorageCapability::Sql,
            operation: "query_consume".into(),
            message: "this reader does not support row consumption".into(),
        })
    }

    /// Execute `statement` and return only the requested offset page.
    ///
    /// The default preserves source compatibility for alternate backends by
    /// slicing [`Self::query_all`]. Backends should override this method when
    /// they can stop row conversion at `page.limit`; khive-db's SQLite bridge
    /// does so. On that path, materialization is bounded by the caller-supplied
    /// `page.limit`, and callers own choosing a sane limit; the database engine
    /// may still do work for the query plan and offset.
    ///
    /// Like [`Self::query_all`], the default has no result-size bound: it
    /// materializes every matching row before slicing. Callers issuing
    /// unconstrained SQL must not rely on the default to keep memory
    /// proportional to `page.limit` — that bound holds only on backends that
    /// override this method.
    ///
    /// Implementations may stop stepping the statement early, so statements with
    /// side effects (e.g. DML with `RETURNING`) must not be issued through this
    /// method; use [`SqlWriter::execute`] or [`SqlWriter::execute_batch`] for writes.
    async fn query_page(
        &mut self,
        statement: SqlStatement,
        page: PageRequest,
    ) -> StorageResult<Vec<SqlRow>> {
        let rows = self.query_all(statement).await?;
        let offset = usize::try_from(page.offset).unwrap_or(usize::MAX);
        let limit = usize::try_from(page.limit).unwrap_or(usize::MAX);
        Ok(rows.into_iter().skip(offset).take(limit).collect())
    }
    /// Execute `statement` and return the first column of the first row as a scalar.
    async fn query_scalar(&mut self, statement: SqlStatement) -> StorageResult<Option<SqlValue>>;
    /// Execute a count statement and return its nonnegative integer scalar as `u64`.
    ///
    /// The default passes `statement` unchanged to [`Self::query_scalar`] exactly
    /// once. It does not parse SQL or verify that the statement uses `COUNT`.
    /// A negative integer, missing row, NULL, or non-integer scalar returns
    /// [`StorageError::Internal`]; backend errors pass through unchanged.
    async fn count(&mut self, statement: SqlStatement) -> StorageResult<u64> {
        match self.query_scalar(statement).await? {
            Some(SqlValue::Integer(value)) if value >= 0 => Ok(value as u64),
            _ => Err(StorageError::Internal(
                "SQL count expected a nonnegative integer scalar".into(),
            )),
        }
    }
    /// Run `EXPLAIN QUERY PLAN` for `statement` and return the plan rows.
    async fn explain(&mut self, statement: SqlStatement) -> StorageResult<Vec<SqlRow>>;
}

/// Write-capable SQL connection (extends `SqlReader`).
#[async_trait]
pub trait SqlWriter: SqlReader + Send + 'static {
    /// Execute a single DML statement and return the number of rows affected.
    ///
    /// Transaction-control rejection is an `execute_batch` contract; this
    /// primitive remains available to internal transaction owners such as
    /// `atomic_unit` for their `BEGIN`/`COMMIT`/`ROLLBACK` calls.
    async fn execute(&mut self, statement: SqlStatement) -> StorageResult<u64>;
    /// Execute multiple DML statements and return the total rows affected.
    async fn execute_batch(&mut self, statements: Vec<SqlStatement>) -> StorageResult<u64>;
    /// Execute a raw SQL script (no parameters; used for migrations).
    ///
    /// This script boundary is internal/migration-only and deliberately does
    /// not inherit `execute_batch`'s transaction-control rejection.
    async fn execute_script(&mut self, script: String) -> StorageResult<()>;

    /// Execute one closed-set maintenance operation that MUST run outside any
    /// open transaction (ADR-067 Component A, Fork C slice 2). `VACUUM`, for
    /// example, is rejected by SQLite inside `BEGIN`/`COMMIT`.
    ///
    /// Default implementation delegates to [`Self::execute_script`]: every
    /// writer implementation in this codebase except khive-db's
    /// write-queue-routed `SqliteWriter` already runs `execute_script`
    /// transaction-free (a plain connection call, or already inside a
    /// caller-managed transaction where a top-level statement would be
    /// invalid regardless of which method is called). `SqliteWriter`
    /// overrides this to route around its writer task's per-request `BEGIN
    /// IMMEDIATE` specifically for this call, while still serializing
    /// through the single writer owner.
    ///
    /// SQL is rendered only from [`TopLevelMaintenance`]'s static literals;
    /// this API does not accept caller-supplied or formatted SQL. It is an
    /// internal maintenance boundary, not an `execute_batch` transaction-control
    /// guard. The separate migration-only [`Self::execute_script`] is unchanged.
    ///
    /// ```no_run
    /// use khive_storage::{SqlWriter, StorageResult, TopLevelMaintenance};
    ///
    /// async fn maintain(writer: &mut dyn SqlWriter) -> StorageResult<()> {
    ///     writer.execute_script_top_level(TopLevelMaintenance::Vacuum).await?;
    ///     writer.execute_script_top_level(TopLevelMaintenance::WalCheckpointTruncate).await
    /// }
    /// ```
    ///
    /// A runtime string cannot cross this boundary, even if its current contents
    /// happen to be a supported maintenance statement:
    ///
    /// ```compile_fail,E0308
    /// use khive_storage::{SqlWriter, StorageResult};
    ///
    /// async fn reject_script(writer: &mut dyn SqlWriter, script: String) -> StorageResult<()> {
    ///     writer.execute_script_top_level(script).await
    /// }
    /// ```
    async fn execute_script_top_level(
        &mut self,
        maintenance: TopLevelMaintenance,
    ) -> StorageResult<()> {
        self.execute_script(maintenance.as_sql().to_owned()).await
    }
}

/// Base SQL access capability.
#[async_trait]
pub trait SqlAccess: Send + Sync + 'static {
    /// The SQL dialect this store reads and writes. SQLite unless the backend says otherwise.
    fn dialect(&self) -> SqlDialect {
        SqlDialect::Sqlite
    }

    /// Canonical filesystem identity for this SQL database, when file-backed.
    ///
    /// Cross-resource operations use this only to derive advisory coordination
    /// files outside SQLite. Only genuinely pathless, process-private
    /// implementations may return `None`; every file-backed implementation
    /// must expose its canonical path so cross-process exclusion cannot
    /// silently degrade. The method performs no I/O.
    fn database_path(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Which store this handle reads and writes: one value per SQLite database file or
    /// in-memory pool, and per Postgres server, database and schema. Two handles with equal
    /// identities reach the same rows; compare them with [`same_store`]. `None` means this
    /// implementation cannot say, and [`same_store`] never treats it as equal to anything.
    /// The method performs no I/O.
    fn store_identity(&self) -> Option<String> {
        None
    }

    /// Copy a file-backed database to an exclusively owned destination.
    ///
    /// ADR-100's 2026-10-24 amendment requires an absolute destination with an
    /// existing parent and an explicit monotonic deadline. The implementation
    /// owns a separate read connection, registers a named source-database WAL
    /// holder for its lifetime, and never acquires a writer or pooled reader.
    /// It refuses existing destination/sidecar entries and source aliases,
    /// cleans only its own partial output on failure, and bounds the copy's
    /// snapshot lifetime. In-memory and unsupported backends refuse this call.
    ///
    /// Governed code maps remain excluded under the 2026-11-16 amendment;
    /// this primitive does not replace the backup configuration-load refusal.
    /// Scheduling, retention and off-host transfer are outside this capability.
    async fn copy_database(
        &self,
        _destination: &Path,
        _deadline: Instant,
    ) -> StorageResult<DatabaseCopy> {
        Err(StorageError::Unsupported {
            capability: crate::StorageCapability::Sql,
            operation: "copy_database".into(),
            message: "this backend does not support database copies".into(),
        })
    }

    /// Acquire a read-only connection from the pool.
    async fn reader(&self) -> StorageResult<Box<dyn SqlReader>>;
    /// Acquire a read-write connection from the pool.
    async fn writer(&self) -> StorageResult<Box<dyn SqlWriter>>;

    /// Run `op` as ONE atomic unit of work (ADR-067 Component A, Fork C
    /// slice 2).
    ///
    /// Where a single-writer task is active (file-backed pool,
    /// `KHIVE_WRITE_QUEUE=1`), `op` runs inside that task's one write
    /// transaction for this request — no separate connection is opened, so
    /// this call cannot compete with the writer task for SQLite's write
    /// lock. For an in-memory pool, one pool connection guard is retained
    /// throughout the transaction. Where no writer task applies to a
    /// file-backed pool, `op` runs under a manual
    /// `BEGIN IMMEDIATE`/`COMMIT`/`ROLLBACK` on a writer handle exactly like
    /// calling [`Self::writer`] and driving the statements by hand — the
    /// pre-ADR-067 behavior, preserved byte-for-byte on this path.
    ///
    /// **The atomic-unit suspend-free invariant (normative for every
    /// caller):** `op`'s future must complete on its **first poll** — it may
    /// issue only synchronous DML against the `&mut dyn SqlWriter` it is
    /// handed and must never reach a real suspension point (no embedding
    /// computation, no ANN warming, no service or channel `await`, no
    /// network round-trip). Synchronous external work is forbidden too: no
    /// filesystem/process/network I/O, sleeps, blocking waits, or unbounded CPU
    /// may run between the transaction owner's `BEGIN IMMEDIATE` and
    /// `COMMIT`. First-poll enforcement alone cannot detect those operations;
    /// ADR-091's write-transaction audit table is the review-time guard, and a
    /// new owner or caller must update that table before merge. On the
    /// single-writer and in-memory paths this is enforced at runtime: the backend drives
    /// `op` through a single-poll driver and
    /// returns a typed error the instant the future is `Pending`, so a
    /// violation fails loudly rather than corrupting state. On the file-backed
    /// flag-off path (no writer task active) a suspending `op` would currently
    /// *succeed* — that path drives `op` as an ordinary `.await` under a
    /// manual transaction — so the invariant is a correctness contract this
    /// trait asks every caller to uphold, not something the type system or
    /// every code path enforces. Callers must not rely on the flag-off
    /// path's tolerance; behavior must be identical (synchronous DML only)
    /// regardless of whether the single-writer flag is on.
    async fn atomic_unit(&self, op: AtomicUnitOp) -> StorageResult<Box<dyn Any + Send>>;
}

/// Whether `a` and `b` read and write the same store: both name a
/// [`SqlAccess::store_identity`] and the two are equal. A handle that names none is never the
/// same store as another, itself included, so a caller that needs its reads and writes on one
/// store refuses rather than reading one and writing another.
pub fn same_store(a: &dyn SqlAccess, b: &dyn SqlAccess) -> bool {
    matches!((a.store_identity(), b.store_identity()), (Some(x), Some(y)) if x == y)
}
