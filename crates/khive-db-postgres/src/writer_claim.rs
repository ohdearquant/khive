//! Single-writer project claim lease for Postgres stores (ADR-228).
//!
//! One Postgres project admits at most one read-write runtime at a time via a row in
//! `{schema}.khive_writer_claim`. Every data write on a read-write [`PostgresStores`] handle
//! requires an active claim: while the handle's status is [`WriterClaimStatus::None`], data writes
//! refuse before touching the database. Once a handle acquires a claim, every write transaction it
//! opens verifies the row as its first step after `BEGIN`: an unexpired row naming this holder is
//! locked `FOR KEY SHARE` (allowing concurrent heartbeat renewal on another pooled connection),
//! and an expired row that still names this holder is renewed in place in the same transaction
//! (holding its row lock to commit). A concurrent contender attempting to take the claim
//! (`FOR UPDATE`) blocks on that row lock until the in-flight transaction finishes, so writes never
//! overlap across holders.

use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Duration;

use khive_storage::{StorageCapability, StorageError, StorageResult};
use tokio::sync::Mutex as AsyncMutex;
use tokio_postgres::types::Type;
use tokio_postgres::Client;

use crate::pool::WeakPostgresPool;
use crate::schema::WRITER_CLAIM_TABLE;
use crate::store::{check_writable, driver, OpenMode};
use crate::stores::PostgresStores;

pub(crate) const TAKE_WRITER_CLAIM: &str = "take_writer_claim";
pub(crate) const RENEW_WRITER_CLAIM: &str = "renew_writer_claim";
pub(crate) const RELEASE_WRITER_CLAIM: &str = "release_writer_claim";

/// The writer-claim state currently remembered by a [`PostgresStores`] handle and shared across
/// all of its clones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriterClaimStatus {
    /// No writer claim is held by this handle; every data write on a read-write handle refuses
    /// until [`PostgresStores::take_writer_claim`] succeeds.
    None,
    /// This handle holds the writer claim for `project` as `holder` with renewal lease `lease`.
    Held {
        project: String,
        holder: String,
        lease: Duration,
    },
    /// This handle previously held the writer claim for `project` as `holder`, but a write or
    /// renewal observed that the claim row was missing or held by another holder. Every subsequent
    /// write and renewal on this handle refuses without querying the database.
    Lost { project: String, holder: String },
}

impl WriterClaimStatus {
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub fn is_held(&self) -> bool {
        matches!(self, Self::Held { .. })
    }

    pub fn is_lost(&self) -> bool {
        matches!(self, Self::Lost { .. })
    }
}

/// Shared interior state for a handle's writer claim, safe to inspect synchronously without
/// holding the async connection mutex.
#[derive(Debug, Clone)]
pub(crate) struct WriterClaimCell {
    state: Arc<StdMutex<WriterClaimStatus>>,
}

impl WriterClaimCell {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(StdMutex::new(WriterClaimStatus::None)),
        }
    }

    fn from_arc(state: Arc<StdMutex<WriterClaimStatus>>) -> Self {
        Self { state }
    }

    fn downgrade(&self) -> Weak<StdMutex<WriterClaimStatus>> {
        Arc::downgrade(&self.state)
    }

    pub(crate) fn status(&self) -> WriterClaimStatus {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Inspect the claim before opening a write transaction.
    ///
    /// Returns `Ok((project, holder, lease))` when held, and `Err` immediately without touching
    /// the database when no claim has been taken or when the claim is already marked lost.
    pub(crate) fn prepare_write_check(
        &self,
        operation: &'static str,
    ) -> StorageResult<(String, String, Duration)> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*guard {
            WriterClaimStatus::None => Err(writer_claim_not_taken_error(operation)),
            WriterClaimStatus::Held {
                project,
                holder,
                lease,
            } => Ok((project.clone(), holder.clone(), *lease)),
            WriterClaimStatus::Lost { project, .. } => {
                Err(writer_claim_lost_error(operation, project))
            }
        }
    }

    pub(crate) fn set_held(&self, project: String, holder: String, lease: Duration) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = WriterClaimStatus::Held {
            project,
            holder,
            lease,
        };
    }

    pub(crate) fn mark_lost(&self, project: &str, holder: &str) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let WriterClaimStatus::Held {
            project: held_project,
            holder: held_holder,
            ..
        } = &*guard
        {
            if held_project == project && held_holder == holder {
                *guard = WriterClaimStatus::Lost {
                    project: held_project.clone(),
                    holder: held_holder.clone(),
                };
            }
        }
    }

    pub(crate) fn clear(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = WriterClaimStatus::None;
    }

    fn held_lease(&self) -> Option<Duration> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*guard {
            WriterClaimStatus::Held { lease, .. } => Some(*lease),
            WriterClaimStatus::None | WriterClaimStatus::Lost { .. } => None,
        }
    }

    fn held_for_renewal(
        &self,
        operation: &'static str,
    ) -> StorageResult<(String, String, Duration)> {
        self.prepare_write_check(operation)
    }

    fn project_and_holder(&self) -> Option<(String, String)> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*guard {
            WriterClaimStatus::Held {
                project, holder, ..
            }
            | WriterClaimStatus::Lost { project, holder } => {
                Some((project.clone(), holder.clone()))
            }
            WriterClaimStatus::None => None,
        }
    }
}

pub(crate) fn writer_claim_lost_error(operation: &'static str, project: &str) -> StorageError {
    StorageError::Conflict {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message: format!("writer claim lost for project '{project}'"),
    }
}

pub(crate) fn writer_claim_not_taken_error(operation: &'static str) -> StorageError {
    StorageError::Conflict {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message: "handle has not taken the writer claim for its project".to_owned(),
    }
}

fn invalid_claim_input(operation: &'static str, message: &str) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message: message.to_owned(),
    }
}

fn renewal_interval(lease: Duration) -> Duration {
    (lease / 3).max(Duration::from_millis(1))
}

/// Renew a writer claim row keyed on `(project, holder)` inside an already-started write
/// transaction, whether or not its lease has expired.
///
/// Updates `heartbeat_at` to `clock_timestamp()` and `expires_at` to `clock_timestamp() + lease`,
/// returning `Ok(true)` when the row still named `holder` (holding its row lock until commit), or
/// `Ok(false)` when the row is missing or now names another holder.
pub(crate) async fn renew_writer_claim_in_tx(
    client: &Client,
    quoted_schema: &str,
    project: &str,
    holder: &str,
    lease: Duration,
    operation: &'static str,
) -> StorageResult<bool> {
    let lease_secs = lease.as_secs_f64();
    let table = PostgresStores::table_for(quoted_schema, WRITER_CLAIM_TABLE);
    let sql = format!(
        "UPDATE {table} \
         SET heartbeat_at = clock_timestamp(), \
             expires_at = clock_timestamp() + ($3 * interval '1 second') \
         WHERE project = $1 \
           AND holder = $2 \
         RETURNING holder"
    );
    let rows = client
        .query_typed(
            &sql,
            &[
                (&project, Type::TEXT),
                (&holder, Type::TEXT),
                (&lease_secs, Type::FLOAT8),
            ],
        )
        .await
        .map_err(driver(operation))?;
    Ok(!rows.is_empty())
}

/// Lock and verify the active writer claim inside an already-started write transaction.
///
/// Runs `SELECT 1 FROM {schema}.khive_writer_claim WHERE project = $1 AND holder = $2 AND
/// expires_at > clock_timestamp() FOR KEY SHARE`. When the row names `holder` and is unexpired,
/// its `FOR KEY SHARE` lock is held to commit and this returns `Ok(true)`. Using `FOR KEY SHARE`
/// lets the handle's background renewal (`UPDATE` of non-key heartbeat/expiry columns,
/// `FOR NO KEY UPDATE`) proceed on another pooled connection while a long write unit is open,
/// while still blocking any contender taking over (`FOR UPDATE`) or releasing (`DELETE`) the row
/// until this transaction completes.
///
/// Otherwise, attempts an in-place renewal keyed on `(project, holder)` in the same transaction.
/// If the row still names `holder` (expired while no other writer took the project), the update
/// refreshes `heartbeat_at` and `expires_at`, holds its row lock to commit, and returns
/// `Ok(true)`. If the row is missing or names another holder, returns `Ok(false)`.
pub(crate) async fn verify_writer_claim_in_tx(
    client: &Client,
    quoted_schema: &str,
    project: &str,
    holder: &str,
    lease: Duration,
    operation: &'static str,
) -> StorageResult<bool> {
    let table = PostgresStores::table_for(quoted_schema, WRITER_CLAIM_TABLE);
    let sql = format!(
        "SELECT 1 FROM {table} \
         WHERE project = $1 AND holder = $2 AND expires_at > clock_timestamp() \
         FOR KEY SHARE"
    );
    let rows = client
        .query_typed(&sql, &[(&project, Type::TEXT), (&holder, Type::TEXT)])
        .await
        .map_err(driver(operation))?;
    if !rows.is_empty() {
        return Ok(true);
    }
    renew_writer_claim_in_tx(client, quoted_schema, project, holder, lease, operation).await
}

struct WeakPostgresStores {
    pool: WeakPostgresPool,
    write_gate: Weak<AsyncMutex<()>>,
    checkout_timeout: Duration,
    schema: Arc<str>,
    schema_name: Arc<str>,
    mode: OpenMode,
    identity: Arc<str>,
    writer_claim: Weak<StdMutex<WriterClaimStatus>>,
}

impl WeakPostgresStores {
    fn upgrade(&self) -> Option<PostgresStores> {
        let pool = self.pool.upgrade()?;
        let write_gate = self.write_gate.upgrade()?;
        let writer_claim = WriterClaimCell::from_arc(self.writer_claim.upgrade()?);
        Some(PostgresStores::from_parts(
            pool,
            write_gate,
            self.checkout_timeout,
            Arc::clone(&self.schema),
            Arc::clone(&self.schema_name),
            self.mode,
            Arc::clone(&self.identity),
            writer_claim,
        ))
    }
}

impl PostgresStores {
    /// Return the writer-claim status currently remembered by this handle.
    pub fn writer_claim_status(&self) -> WriterClaimStatus {
        self.writer_claim().status()
    }

    /// Acquire or refresh the single-writer claim for `project` as `holder` running on `host`,
    /// with a lease of `lease` evaluated against the database clock.
    ///
    /// On a read-only store this refuses before touching the connection. When another holder owns
    /// a live lease for `project`, this refuses with [`StorageError::Conflict`] naming the
    /// project, current holder, its host, and how many seconds ago it claimed and last sent a
    /// heartbeat.
    pub async fn take_writer_claim(
        &self,
        project: &str,
        holder: &str,
        host: &str,
        lease: Duration,
    ) -> StorageResult<()> {
        check_writable(self.mode(), TAKE_WRITER_CLAIM)?;
        if project.is_empty() {
            return Err(invalid_claim_input(
                TAKE_WRITER_CLAIM,
                "project must not be empty",
            ));
        }
        if holder.is_empty() {
            return Err(invalid_claim_input(
                TAKE_WRITER_CLAIM,
                "holder must not be empty",
            ));
        }
        if lease.is_zero() {
            return Err(invalid_claim_input(
                TAKE_WRITER_CLAIM,
                "lease duration must be greater than zero",
            ));
        }
        let lease_secs = lease.as_secs_f64();
        let table = Self::table_for(self.quoted_schema(), WRITER_CLAIM_TABLE);
        let claim_sql = format!(
            "INSERT INTO {table} (project, holder, host, claimed_at, heartbeat_at, expires_at) \
             VALUES ($1, $2, $3, clock_timestamp(), clock_timestamp(), \
                     clock_timestamp() + ($4 * interval '1 second')) \
             ON CONFLICT (project) DO UPDATE \
             SET holder = EXCLUDED.holder, \
                 host = EXCLUDED.host, \
                 claimed_at = clock_timestamp(), \
                 heartbeat_at = clock_timestamp(), \
                 expires_at = clock_timestamp() + ($4 * interval '1 second') \
             WHERE {table}.expires_at <= clock_timestamp() \
                OR {table}.holder = EXCLUDED.holder \
             RETURNING holder"
        );

        let precheck_sql = format!(
            "SELECT holder, host, \
                    FLOOR(GREATEST(0, EXTRACT(EPOCH FROM (clock_timestamp() - claimed_at))))::BIGINT, \
                    FLOOR(GREATEST(0, EXTRACT(EPOCH FROM (clock_timestamp() - heartbeat_at))))::BIGINT, \
                    (expires_at > clock_timestamp() AND holder <> $2) \
             FROM {table} \
             WHERE project = $1"
        );
        let lock_sql = format!("SELECT 1 FROM {table} WHERE project = $1 FOR UPDATE");

        let mut store = self.store().await?;
        let transaction = store.write_transaction_unchecked(TAKE_WRITER_CLAIM).await?;

        // If another holder currently owns a live claim, refuse immediately without waiting on
        // their in-flight write transaction's `FOR KEY SHARE` lock.
        let precheck_rows = match transaction
            .query_typed(
                &precheck_sql,
                &[(&project, Type::TEXT), (&holder, Type::TEXT)],
            )
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                let _ = transaction.rollback().await;
                return Err(driver(TAKE_WRITER_CLAIM)(error));
            }
        };
        if let Some(row) = precheck_rows.first() {
            let actively_held_by_other: bool = row.try_get(4).map_err(driver(TAKE_WRITER_CLAIM))?;
            if actively_held_by_other {
                let current_holder: String = row.try_get(0).map_err(driver(TAKE_WRITER_CLAIM))?;
                let current_host: String = row.try_get(1).map_err(driver(TAKE_WRITER_CLAIM))?;
                let claimed_ago: i64 = row.try_get(2).map_err(driver(TAKE_WRITER_CLAIM))?;
                let heartbeat_ago: i64 = row.try_get(3).map_err(driver(TAKE_WRITER_CLAIM))?;
                let _ = transaction.rollback().await;
                return Err(StorageError::Conflict {
                    capability: StorageCapability::Sql,
                    operation: TAKE_WRITER_CLAIM.into(),
                    message: format!(
                        "writer claim for project '{project}' is held by '{current_holder}' on host \
                         '{current_host}' (claimed {claimed_ago}s ago, last heartbeat {heartbeat_ago}s ago)"
                    ),
                });
            }
        }

        // Before superseding an expired row, acquire `FOR UPDATE` so takeover waits until any
        // in-flight write transaction holding `FOR KEY SHARE` on the old claim commits or rolls
        // back.
        if let Err(error) = transaction
            .query_typed(&lock_sql, &[(&project, Type::TEXT)])
            .await
        {
            let _ = transaction.rollback().await;
            return Err(driver(TAKE_WRITER_CLAIM)(error));
        }

        let rows = match transaction
            .query_typed(
                &claim_sql,
                &[
                    (&project, Type::TEXT),
                    (&holder, Type::TEXT),
                    (&host, Type::TEXT),
                    (&lease_secs, Type::FLOAT8),
                ],
            )
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                let _ = transaction.rollback().await;
                return Err(driver(TAKE_WRITER_CLAIM)(error));
            }
        };

        if !rows.is_empty() {
            transaction
                .commit()
                .await
                .map_err(driver(TAKE_WRITER_CLAIM))?;
            self.writer_claim()
                .set_held(project.to_owned(), holder.to_owned(), lease);
            return Ok(());
        }

        let inspect_sql = format!(
            "SELECT holder, host, \
                    FLOOR(GREATEST(0, EXTRACT(EPOCH FROM (clock_timestamp() - claimed_at))))::BIGINT, \
                    FLOOR(GREATEST(0, EXTRACT(EPOCH FROM (clock_timestamp() - heartbeat_at))))::BIGINT \
             FROM {table} \
             WHERE project = $1"
        );
        let holder_rows = match transaction
            .query_typed(&inspect_sql, &[(&project, Type::TEXT)])
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                let _ = transaction.rollback().await;
                return Err(driver(TAKE_WRITER_CLAIM)(error));
            }
        };
        let _ = transaction.rollback().await;

        let message = if let Some(row) = holder_rows.first() {
            let current_holder: String = row.try_get(0).map_err(driver(TAKE_WRITER_CLAIM))?;
            let current_host: String = row.try_get(1).map_err(driver(TAKE_WRITER_CLAIM))?;
            let claimed_ago: i64 = row.try_get(2).map_err(driver(TAKE_WRITER_CLAIM))?;
            let heartbeat_ago: i64 = row.try_get(3).map_err(driver(TAKE_WRITER_CLAIM))?;
            format!(
                "writer claim for project '{project}' is held by '{current_holder}' on host \
                 '{current_host}' (claimed {claimed_ago}s ago, last heartbeat {heartbeat_ago}s ago)"
            )
        } else {
            format!(
                "writer claim for project '{project}' is held by another writer (claim changed \
                 before holder details could be read)"
            )
        };
        Err(StorageError::Conflict {
            capability: StorageCapability::Sql,
            operation: TAKE_WRITER_CLAIM.into(),
            message,
        })
    }

    /// Extend the held writer claim's heartbeat and expiry on the database clock.
    ///
    /// Renews the row whether or not its lease has expired, as long as it still names this
    /// handle's holder. If the claim row is missing or now owned by another holder, marks this
    /// handle's claim [`WriterClaimStatus::Lost`] and refuses with [`StorageError::Conflict`].
    /// Once marked lost, subsequent calls refuse immediately without touching the database.
    pub async fn renew_writer_claim(&self) -> StorageResult<()> {
        check_writable(self.mode(), RENEW_WRITER_CLAIM)?;
        let _ = self.writer_claim().held_for_renewal(RENEW_WRITER_CLAIM)?;

        let mut store = self.store().await?;
        let (project, holder, lease) = self.writer_claim().held_for_renewal(RENEW_WRITER_CLAIM)?;

        let transaction = store
            .write_transaction_unchecked(RENEW_WRITER_CLAIM)
            .await?;
        let renewed = match renew_writer_claim_in_tx(
            transaction.client(),
            self.quoted_schema(),
            &project,
            &holder,
            lease,
            RENEW_WRITER_CLAIM,
        )
        .await
        {
            Ok(renewed) => renewed,
            Err(error) => {
                let _ = transaction.rollback().await;
                return Err(error);
            }
        };

        if !renewed {
            let _ = transaction.rollback().await;
            self.writer_claim().mark_lost(&project, &holder);
            return Err(writer_claim_lost_error(RENEW_WRITER_CLAIM, &project));
        }

        transaction
            .commit()
            .await
            .map_err(driver(RENEW_WRITER_CLAIM))
    }

    /// Spawn a background task that renews the held writer claim every third of its lease until a
    /// renewal reports the claim lost, the claim is released, or every clone of this
    /// [`PostgresStores`] handle has been dropped.
    ///
    /// The task holds only weak references to the store and claim state, so it never keeps the
    /// connection alive after callers drop their handles.
    pub fn spawn_writer_claim_renewal(&self) -> tokio::task::JoinHandle<()> {
        let weak = WeakPostgresStores {
            pool: self.pool().downgrade(),
            write_gate: self.write_gate_downgrade(),
            checkout_timeout: self.checkout_timeout(),
            schema: self.quoted_schema_arc(),
            schema_name: self.schema_name_arc(),
            mode: self.mode(),
            identity: self.identity_arc(),
            writer_claim: self.writer_claim().downgrade(),
        };

        tokio::spawn(async move {
            loop {
                let sleep_for = {
                    let Some(stores) = weak.upgrade() else {
                        break;
                    };
                    match stores.writer_claim().held_lease() {
                        Some(lease) => renewal_interval(lease),
                        None => break,
                    }
                };

                tokio::time::sleep(sleep_for).await;

                let Some(stores) = weak.upgrade() else {
                    break;
                };
                if stores.renew_writer_claim().await.is_err()
                    && !stores.writer_claim_status().is_held()
                {
                    break;
                }
            }
        })
    }

    /// Release this handle's writer claim by deleting the row keyed on its project and holder,
    /// and forget the claim locally.
    ///
    /// After release, another holder can claim the project immediately. With no claim remembered
    /// (`WriterClaimStatus::None`), every subsequent data write on this handle refuses until it
    /// takes a new claim.
    pub async fn release_writer_claim(&self) -> StorageResult<()> {
        check_writable(self.mode(), RELEASE_WRITER_CLAIM)?;
        if self.writer_claim().project_and_holder().is_none() {
            return Ok(());
        }
        let mut store = self.store().await?;
        let Some((project, holder)) = self.writer_claim().project_and_holder() else {
            return Ok(());
        };
        let table = Self::table_for(self.quoted_schema(), WRITER_CLAIM_TABLE);
        let sql = format!(
            "DELETE FROM {table} \
             WHERE project = $1 AND holder = $2 \
             RETURNING holder"
        );
        let transaction = store
            .write_transaction_unchecked(RELEASE_WRITER_CLAIM)
            .await?;
        if let Err(error) = transaction
            .query_typed(&sql, &[(&project, Type::TEXT), (&holder, Type::TEXT)])
            .await
        {
            let _ = transaction.rollback().await;
            return Err(driver(RELEASE_WRITER_CLAIM)(error));
        }
        transaction
            .commit()
            .await
            .map_err(driver(RELEASE_WRITER_CLAIM))?;
        self.writer_claim().clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_transitions_from_none_to_held_to_lost_and_clears() {
        let cell = WriterClaimCell::new();
        assert_eq!(cell.status(), WriterClaimStatus::None);
        assert!(cell.status().is_none());
        let err = cell
            .prepare_write_check("upsert")
            .expect_err("unclaimed handle must refuse");
        match err {
            StorageError::Conflict {
                operation, message, ..
            } => {
                assert_eq!(operation, "upsert");
                assert!(message.contains("has not taken"), "{message}");
                assert!(!message.contains("lost"), "{message}");
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        let lease = Duration::from_secs(2);
        cell.set_held("proj-a".to_owned(), "holder-1".to_owned(), lease);
        assert!(cell.status().is_held());
        assert_eq!(
            cell.prepare_write_check("upsert").unwrap(),
            ("proj-a".to_owned(), "holder-1".to_owned(), lease)
        );

        // Mismatched project/holder does not flip the state.
        cell.mark_lost("proj-a", "other-holder");
        assert!(cell.status().is_held());

        cell.mark_lost("proj-a", "holder-1");
        assert_eq!(
            cell.status(),
            WriterClaimStatus::Lost {
                project: "proj-a".to_owned(),
                holder: "holder-1".to_owned(),
            }
        );
        let err = cell
            .prepare_write_check("upsert")
            .expect_err("lost claim must refuse");
        match err {
            StorageError::Conflict {
                operation, message, ..
            } => {
                assert_eq!(operation, "upsert");
                assert!(message.contains("proj-a"), "{message}");
                assert!(message.contains("writer claim lost"), "{message}");
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        cell.clear();
        assert_eq!(cell.status(), WriterClaimStatus::None);
        let err = cell
            .prepare_write_check("upsert")
            .expect_err("cleared handle must refuse again");
        match err {
            StorageError::Conflict {
                operation, message, ..
            } => {
                assert_eq!(operation, "upsert");
                assert!(message.contains("has not taken"), "{message}");
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    #[test]
    fn renewal_interval_is_one_third_with_one_ms_floor() {
        assert_eq!(
            renewal_interval(Duration::from_secs(3)),
            Duration::from_secs(1)
        );
        assert_eq!(
            renewal_interval(Duration::from_secs(2)),
            Duration::from_secs(2) / 3
        );
        assert_eq!(
            renewal_interval(Duration::from_micros(100)),
            Duration::from_millis(1)
        );
    }
}
