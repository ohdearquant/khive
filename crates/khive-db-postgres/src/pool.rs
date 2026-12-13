//! Lazy bounded connection pool behind [`crate::PostgresStores`].
//!
//! A pool holds at most `cap` connections to one database with one set of connection settings
//! open at once (minimum 1, default [`DEFAULT_POOL_CAP`]). An idle connection carries no schema,
//! mode or claim: a checkout dresses it in the asking handle's binding, and its return takes the
//! binding off again, so one pool can serve every binding opened with its settings. Additional
//! and replacement connections open lazily with the pool's settings and send nothing past the
//! connection startup; each binding checks its schema once, when it opens.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Duration;

use khive_storage::{StorageError, StorageResult};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

use crate::connect::Settings;
use crate::store::{OpenMode, PgConnection, PostgresStore};

/// Default maximum number of connections held by one [`crate::PostgresStores`] pool.
pub(crate) const DEFAULT_POOL_CAP: usize = 4;

/// Default maximum time a checkout waits when all pooled connections are in use.
pub(crate) const DEFAULT_CHECKOUT_TIMEOUT: Duration = Duration::from_secs(30);

const POOL_CHECKOUT: &str = "postgres_pool_checkout";

/// Current connection counts for a [`crate::PostgresStores`] pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolStatus {
    /// Total connections currently open (idle plus checked out).
    pub open: usize,
    /// Open connections currently idle in the pool.
    pub idle: usize,
    /// Maximum connections the pool will hold open at once.
    pub cap: usize,
}

struct PoolState {
    idle: Vec<PgConnection>,
    open: usize,
}

struct PoolInner {
    settings: Settings,
    cap: usize,
    semaphore: Arc<Semaphore>,
    state: StdMutex<PoolState>,
}

/// Shared lazy bounded pool of [`PostgresStore`] connections.
#[derive(Clone)]
pub(crate) struct PostgresPool {
    inner: Arc<PoolInner>,
}

/// Weak handle to a [`PostgresPool`], used by background renewal tasks so they do not keep
/// pooled connections alive after callers drop their [`crate::PostgresStores`] handles.
pub(crate) struct WeakPostgresPool {
    inner: Weak<PoolInner>,
}

impl WeakPostgresPool {
    pub(crate) fn upgrade(&self) -> Option<PostgresPool> {
        self.inner.upgrade().map(|inner| PostgresPool { inner })
    }
}

/// Checked-out connection guard. Derefs to `&mut PostgresStore` and returns the connection to
/// the pool on drop (or discards it if closed).
pub(crate) struct PooledStore {
    store: Option<PostgresStore>,
    pool: Arc<PoolInner>,
    _permit: OwnedSemaphorePermit,
}

impl Deref for PooledStore {
    type Target = PostgresStore;

    fn deref(&self) -> &Self::Target {
        self.store
            .as_ref()
            .expect("pooled store is present until drop")
    }
}

impl DerefMut for PooledStore {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.store
            .as_mut()
            .expect("pooled store is present until drop")
    }
}

impl PooledStore {
    /// Discard this connection instead of returning it to the idle list, decrementing the open
    /// count before releasing the pool permit.
    pub(crate) fn discard(mut self) {
        if let Some(store) = self.store.take() {
            let mut state = self
                .pool
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.open = state.open.saturating_sub(1);
            drop(state);
            drop(store);
        }
    }
}

impl Drop for PooledStore {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            let conn = store.into_connection();
            let mut state = self
                .pool
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if conn.is_closed() {
                state.open = state.open.saturating_sub(1);
                drop(state);
                drop(conn);
            } else {
                state.idle.push(conn);
            }
        }
        // `_permit` drops after `Drop::drop`, so `state` is updated before any waiter wakes.
    }
}

/// Guards an idle connection while an abandoned transaction is being rolled back during checkout.
/// If the checkout future is cancelled mid-rollback or healing fails, dropping this guard
/// decrements `open` and discards the connection.
struct HealingSlot<'a> {
    store: Option<PgConnection>,
    state: &'a StdMutex<PoolState>,
}

impl Drop for HealingSlot<'_> {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.open = state.open.saturating_sub(1);
            drop(state);
            drop(store);
        }
    }
}

pub(crate) fn format_wait(wait: Duration) -> String {
    if wait.subsec_nanos() == 0 && wait.as_secs() > 0 {
        format!("{}s", wait.as_secs())
    } else {
        format!("{}ms", wait.as_millis())
    }
}

pub(crate) fn pool_exhausted_error(cap: usize, wait: Duration) -> StorageError {
    StorageError::Pool {
        operation: POOL_CHECKOUT.into(),
        message: format!(
            "postgres connection pool exhausted (cap {cap}): timed out after {} waiting for a connection",
            format_wait(wait)
        ),
    }
}

impl PostgresPool {
    /// Build a pool seeded with the connection of one already-opened, migrated, and
    /// schema-verified `first` store, whose binding is dropped. Caps below 1 are raised to 1.
    pub(crate) fn new(first: PostgresStore, cap: usize) -> Self {
        let cap = cap.max(1);
        let first = first.into_connection();
        let settings = first.settings().clone();
        let mut idle = Vec::with_capacity(cap);
        idle.push(first);
        Self {
            inner: Arc::new(PoolInner {
                settings,
                cap,
                semaphore: Arc::new(Semaphore::new(cap)),
                state: StdMutex::new(PoolState { idle, open: 1 }),
            }),
        }
    }

    /// Build an empty pool that opens its first connection on its first checkout. Caps below 1
    /// are raised to 1.
    pub(crate) fn empty(settings: Settings, cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            inner: Arc::new(PoolInner {
                settings,
                cap,
                semaphore: Arc::new(Semaphore::new(cap)),
                state: StdMutex::new(PoolState {
                    idle: Vec::with_capacity(cap),
                    open: 0,
                }),
            }),
        }
    }

    /// The connection settings every connection of this pool opens with.
    pub(crate) fn settings(&self) -> &Settings {
        &self.inner.settings
    }

    /// The most connections this pool holds open at once.
    pub(crate) fn cap(&self) -> usize {
        self.inner.cap
    }

    /// Whether `self` and `other` are handles to one pool.
    #[cfg(test)]
    pub(crate) fn same_pool(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub(crate) fn downgrade(&self) -> WeakPostgresPool {
        WeakPostgresPool {
            inner: Arc::downgrade(&self.inner),
        }
    }

    pub(crate) fn status(&self) -> PoolStatus {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        PoolStatus {
            open: state.open,
            idle: state.idle.len(),
            cap: self.inner.cap,
        }
    }

    /// Check out a connection from the pool dressed in the binding `schema`, `mode` and
    /// `identity`, waiting at most `wait` when all `cap` connections are in use.
    ///
    /// Idle connections that are closed are discarded; idle connections marked with an abandoned
    /// transaction are rolled back before being handed out and discarded if rollback fails. When
    /// no healthy idle connection is available, a fresh connection is opened lazily using the
    /// pool's settings; it sends nothing past its startup.
    pub(crate) async fn checkout(
        &self,
        wait: Duration,
        schema: &str,
        mode: OpenMode,
        identity: &str,
    ) -> StorageResult<PooledStore> {
        let dress = |conn: PgConnection| {
            PostgresStore::from_connection(conn, schema.to_owned(), mode, identity.to_owned())
        };
        let permit = match Arc::clone(&self.inner.semaphore).try_acquire_owned() {
            Ok(permit) => permit,
            Err(TryAcquireError::NoPermits) => {
                tokio::time::timeout(wait, Arc::clone(&self.inner.semaphore).acquire_owned())
                    .await
                    .map_err(|_| pool_exhausted_error(self.inner.cap, wait))?
                    .map_err(|_| StorageError::Pool {
                        operation: POOL_CHECKOUT.into(),
                        message: "postgres connection pool is closed".to_owned(),
                    })?
            }
            Err(TryAcquireError::Closed) => {
                return Err(StorageError::Pool {
                    operation: POOL_CHECKOUT.into(),
                    message: "postgres connection pool is closed".to_owned(),
                });
            }
        };

        loop {
            let candidate = {
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let popped = state.idle.pop();
                if let Some(ref store) = popped {
                    if store.is_closed() {
                        state.open = state.open.saturating_sub(1);
                        drop(state);
                        drop(popped);
                        continue;
                    }
                }
                popped
            };
            let Some(store) = candidate else {
                break;
            };
            if store.has_abandoned_transaction() {
                let mut slot = HealingSlot {
                    store: Some(store),
                    state: &self.inner.state,
                };
                let healed = slot
                    .store
                    .as_ref()
                    .expect("healing slot holds a store")
                    .roll_back_abandoned_transaction()
                    .await;
                if !healed
                    || slot
                        .store
                        .as_ref()
                        .expect("healing slot holds a store")
                        .is_closed()
                {
                    drop(slot);
                    continue;
                }
                let clean = slot.store.take().expect("healing slot holds a store");
                return Ok(PooledStore {
                    store: Some(dress(clean)),
                    pool: Arc::clone(&self.inner),
                    _permit: permit,
                });
            }
            return Ok(PooledStore {
                store: Some(dress(store)),
                pool: Arc::clone(&self.inner),
                _permit: permit,
            });
        }

        let store = dress(PgConnection::connect(self.inner.settings.clone()).await?);
        {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.open += 1;
        }
        Ok(PooledStore {
            store: Some(store),
            pool: Arc::clone(&self.inner),
            _permit: permit,
        })
    }
}

#[cfg(test)]
impl PostgresPool {
    pub(crate) fn idle_abandoned_count(&self) -> usize {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .idle
            .iter()
            .filter(|store| store.has_abandoned_transaction())
            .count()
    }
}

#[cfg(test)]
mod checkout_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_error_names_pool_cap_and_wait_duration() {
        let ms_err = pool_exhausted_error(2, Duration::from_millis(300));
        match ms_err {
            StorageError::Pool { operation, message } => {
                assert_eq!(operation, POOL_CHECKOUT);
                assert!(message.contains("cap 2"), "{message}");
                assert!(message.contains("300ms"), "{message}");
            }
            other => panic!("expected Pool error, got {other:?}"),
        }

        let secs_err = pool_exhausted_error(4, Duration::from_secs(30));
        match secs_err {
            StorageError::Pool { operation, message } => {
                assert_eq!(operation, POOL_CHECKOUT);
                assert!(message.contains("cap 4"), "{message}");
                assert!(message.contains("30s"), "{message}");
            }
            other => panic!("expected Pool error, got {other:?}"),
        }
    }

    #[test]
    fn default_constants_match_contract() {
        assert_eq!(DEFAULT_POOL_CAP, 4);
        assert_eq!(DEFAULT_CHECKOUT_TIMEOUT, Duration::from_secs(30));
    }
}
