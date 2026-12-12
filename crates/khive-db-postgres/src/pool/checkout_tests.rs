use std::pin::pin;
use std::time::Duration;

use futures::poll;
use khive_storage::{PostgresUrl, StorageError};
use tokio::time::advance;

use super::{OpenMode, PostgresPool, POOL_CHECKOUT};
use crate::stores::{PostgresStores, WRITE_GATE_WAIT};

fn stores() -> PostgresStores {
    let url = PostgresUrl::parse("postgres://reader@127.0.0.1:1/d?sslmode=disable").unwrap();
    let pool = PostgresPool::empty(crate::connect::settings(&url).unwrap(), 1);
    let stores = PostgresStores::from_pool(pool, "test", OpenMode::ReadWrite, "test")
        .with_checkout_timeout(Duration::from_secs(10));
    stores
        .writer_claim()
        .set_held("test".into(), Duration::from_secs(60));
    stores
}

#[tokio::test(start_paused = true)]
async fn write_gate_and_pool_share_the_checkout_wait() {
    let stores = stores();
    // Hold the only permit so no connection can open, even after the gate becomes free.
    let _permit = stores.pool().inner.semaphore.try_acquire().unwrap();
    for unit in [false, true] {
        let gate = stores.acquire_write_gate().await.unwrap();
        let mut request = pin!(async {
            if unit {
                stores.write_unit().await.map(drop)
            } else {
                stores.store_for_write("single").await.map(drop)
            }
        });
        assert!(poll!(&mut request).is_pending());
        advance(Duration::from_secs(6)).await;
        drop(gate);
        assert!(poll!(&mut request).is_pending());
        advance(Duration::from_secs(3)).await;
        assert!(poll!(&mut request).is_pending());
        let Err(StorageError::Pool { operation, message }) =
            tokio::time::timeout(Duration::from_secs(2), request)
                .await
                .expect("the gate and pool share one ten-second wait")
        else {
            panic!("expected pool timeout for write_unit={unit}");
        };
        assert_eq!(operation, POOL_CHECKOUT);
        assert!(message.contains("after 4s "), "{message}");
    }
    assert_eq!(stores.pool_status().open, 0);
}

#[tokio::test(start_paused = true)]
async fn waiting_writer_checks_its_claim_again_before_checkout() {
    let stores = stores();
    let _permit = stores.pool().inner.semaphore.try_acquire().unwrap();
    let gate = stores.acquire_write_gate().await.unwrap();
    let mut request = pin!(stores.write_unit());
    assert!(poll!(&mut request).is_pending());
    let claim = stores.writer_claim();
    claim.mark_lost("test", claim.holder());
    drop(gate);
    assert!(matches!(request.await, Err(StorageError::Conflict { .. })));
    assert_eq!(stores.pool_status().open, 0);
}

#[tokio::test(start_paused = true)]
async fn a_writer_still_at_the_gate_reports_the_full_gate_wait() {
    let stores = stores();
    let _gate = stores.acquire_write_gate().await.unwrap();
    let Err(StorageError::Pool { operation, message }) = stores.store_for_write("single").await
    else {
        panic!("expected write gate timeout");
    };
    assert_eq!(operation, WRITE_GATE_WAIT);
    assert!(message.contains("after 10s "), "{message}");
}
