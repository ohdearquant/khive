//! A registry of Postgres connection pools, one per set of connection settings (ADR-228).
//!
//! Every binding a [`PostgresPools`] opens shares the pool of its connection settings: the
//! URL's host, port, user, password, database and query parameters, and the [`OpenOptions`]. A
//! binding is a schema, an open mode and an identity, with a write gate and a writer claim of
//! its own; the pool's connections carry none of these and take one binding on for one checkout
//! at a time. A binding opened while its pool holds an idle connection connects nothing new.
//!
//! [`PostgresStores::new`] and [`PostgresStores::with_pool_cap`] keep a pool of their own and do
//! not go through a registry.

use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};

use khive_storage::{PostgresUrl, StorageCapability, StorageError};

use crate::connect::{settings_with_options, OpenOptions, Settings};
use crate::pool::{PostgresPool, DEFAULT_CHECKOUT_TIMEOUT, DEFAULT_POOL_CAP};
use crate::schema::MIGRATIONS;
use crate::store::{check_schema_name, OpenMode, PostgresStore};
use crate::stores::PostgresStores;

/// The operation name a refused registry open reports.
const POOLS_OPEN: &str = "postgres_pools_open";

/// The connection pools of one process, one per set of connection settings. Clones share the
/// pools. A pool stays open for as long as the registry or any binding on it is held.
#[derive(Clone, Default)]
pub struct PostgresPools {
    pools: Arc<StdMutex<Vec<PostgresPool>>>,
}

impl fmt::Debug for PostgresPools {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresPools")
            .field("pools", &self.pool_count())
            .finish()
    }
}

impl PostgresPools {
    /// The cap of a pool opened with no other cap named: 4 connections.
    pub const DEFAULT_CAP: usize = DEFAULT_POOL_CAP;

    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Open `schema` of the database `url` names in `mode`, on the pool of the connection
    /// settings `url` and `options` give. When this registry holds no pool for those settings it
    /// opens one with a cap of `cap` connections (minimum 1).
    ///
    /// The schema name and the URL's query parameters are checked before anything connects. The
    /// open then takes one connection from the pool, applies the core migrations the schema lacks
    /// on a read-write open, and checks the schema's migration ledger; on a pool with an idle
    /// connection it connects nothing. The returned handle has its own write gate and writer
    /// claim and takes no claim itself. A pool held for the same settings with another cap is
    /// refused by name, before any connection.
    pub async fn open(
        &self,
        url: &PostgresUrl,
        schema: &str,
        mode: OpenMode,
        options: &OpenOptions,
        cap: usize,
    ) -> Result<PostgresStores, StorageError> {
        check_schema_name(schema)?;
        let settings = settings_with_options(url, options)?;
        let pool = self.pool_for(settings, cap)?;
        let identity = PostgresStore::identity_for(url, schema);
        {
            let mut store = pool
                .checkout(DEFAULT_CHECKOUT_TIMEOUT, schema, mode, &identity)
                .await?;
            if mode == OpenMode::ReadWrite {
                for migration in MIGRATIONS {
                    store.apply(migration).await?;
                }
            }
            store.verify_schema().await?;
        }
        Ok(PostgresStores::from_pool(pool, schema, mode, &identity))
    }

    /// The number of pools this registry holds.
    pub fn pool_count(&self) -> usize {
        self.pools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// The pool held for `settings`, or a new empty one with `cap` connections, registered.
    fn pool_for(&self, settings: Settings, cap: usize) -> Result<PostgresPool, StorageError> {
        let cap = cap.max(1);
        let mut pools = self
            .pools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pool) = pools.iter().find(|pool| pool.settings() == &settings) {
            if pool.cap() != cap {
                return Err(StorageError::InvalidInput {
                    capability: StorageCapability::Sql,
                    operation: POOLS_OPEN.into(),
                    message: format!(
                        "a pool with these connection settings is open with cap {}; this open \
                         names cap {cap}",
                        pool.cap()
                    ),
                });
            }
            return Ok(pool.clone());
        }
        let pool = PostgresPool::empty(settings, cap);
        pools.push(pool.clone());
        Ok(pool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::PoolStatus;

    fn settings(text: &str) -> Settings {
        let url = PostgresUrl::parse(text).expect("a Postgres URL");
        settings_with_options(&url, &OpenOptions::default()).expect("settings")
    }

    const BASE: &str = "postgres://reader:pw@127.0.0.1:1/d?sslmode=disable";

    #[test]
    fn equal_settings_share_one_pool_and_other_settings_get_their_own() {
        let pools = PostgresPools::new();
        let a = pools.pool_for(settings(BASE), 4).expect("first");
        let b = pools.pool_for(settings(BASE), 4).expect("second");
        assert!(a.same_pool(&b), "equal settings must share one pool");
        assert_eq!(pools.pool_count(), 1);
        assert_eq!(
            a.status(),
            PoolStatus {
                open: 0,
                idle: 0,
                cap: 4
            },
            "a new registry pool opens nothing until its first checkout"
        );

        let named = pools
            .pool_for(
                settings("postgres://reader:pw@127.0.0.1:1/d?sslmode=disable&application_name=x"),
                4,
            )
            .expect("other application name");
        assert!(!named.same_pool(&a));
        let other_password = pools
            .pool_for(
                settings("postgres://reader:other@127.0.0.1:1/d?sslmode=disable"),
                4,
            )
            .expect("other password");
        assert!(!other_password.same_pool(&a));
        let other_database = pools
            .pool_for(
                settings("postgres://reader:pw@127.0.0.1:1/e?sslmode=disable"),
                4,
            )
            .expect("other database");
        assert!(!other_database.same_pool(&a));
        assert_eq!(pools.pool_count(), 4);

        let clone = pools.clone();
        let c = clone.pool_for(settings(BASE), 4).expect("through a clone");
        assert!(c.same_pool(&a), "clones of a registry share its pools");
        assert_eq!(pools.pool_count(), 4);
    }

    #[test]
    fn a_second_cap_for_held_settings_is_refused_by_name() {
        let pools = PostgresPools::new();
        pools.pool_for(settings(BASE), 4).expect("first");
        match pools.pool_for(settings(BASE), 2) {
            Err(StorageError::InvalidInput {
                operation, message, ..
            }) => {
                assert_eq!(operation, POOLS_OPEN);
                assert!(message.contains("cap 4"), "{message}");
                assert!(message.contains("cap 2"), "{message}");
            }
            Err(other) => panic!("expected a refused cap, got {other:?}"),
            Ok(_) => panic!("expected a refused cap, got a pool"),
        }
        assert_eq!(pools.pool_count(), 1);

        // A cap below 1 is raised to 1, so 0 and 1 name the same pool.
        let other = "postgres://reader:pw@127.0.0.1:1/z?sslmode=disable";
        let zero = pools.pool_for(settings(other), 0).expect("cap 0");
        assert_eq!(zero.cap(), 1);
        let one = pools.pool_for(settings(other), 1).expect("cap 1");
        assert!(one.same_pool(&zero));
    }

    #[tokio::test]
    async fn a_bad_schema_name_is_refused_before_any_pool_or_connection() {
        // Port 1 on the loopback address: nothing is reached, because the name is checked first.
        let url = PostgresUrl::parse(BASE).expect("url");
        let pools = PostgresPools::new();
        for name in ["", "Upper", "pg_catalog", "a-b"] {
            match pools
                .open(
                    &url,
                    name,
                    OpenMode::ReadOnly,
                    &OpenOptions::default(),
                    PostgresPools::DEFAULT_CAP,
                )
                .await
            {
                Err(StorageError::InvalidInput { operation, .. }) => {
                    assert_eq!(operation, "postgres_open")
                }
                other => panic!("expected a refused schema name for {name:?}, got {other:?}"),
            }
        }
        assert_eq!(pools.pool_count(), 0);
    }
}
