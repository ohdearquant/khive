//! The expansion supervisor keeps its lease until the actual SQLite worker settles.

use super::*;
use khive_storage::scope_request_read_cancellation;
use std::sync::Mutex;
use tokio::sync::{oneshot, Semaphore};

/// Release the blocking fixture even if an assertion unwinds before the explicit release.
struct ReleaseWorker(Option<std::sync::mpsc::Sender<()>>);

impl ReleaseWorker {
    fn release(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

impl Drop for ReleaseWorker {
    fn drop(&mut self) {
        self.release();
    }
}

async fn witness(flag: &AtomicBool, message: &'static str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !flag.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect(message);
}

/// Single-thread scheduling makes the hard-cap witness causal: the supervisor finishes its
/// current poll (either waits for the worker or returns) before this test observes the flag.
#[tokio::test(flavor = "current_thread")]
async fn scoped_read_retains_supervisor_lease_after_waiter_drop_and_hard_cap() {
    for scoped in [true, false] {
        let leases = Arc::new(Semaphore::new(1));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let mut release = ReleaseWorker(Some(release_tx));
        let (started_tx, started_rx) = oneshot::channel();
        let (worker_exited_tx, mut worker_exited_rx) = oneshot::channel();
        let (finished_tx, mut finished_rx) = oneshot::channel();
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let hard_cap = Arc::new(AtomicBool::new(false));
        let mut test_context = current_test_context();
        test_context.settlement_bounds = Some((Duration::from_millis(1), Duration::from_millis(2)));
        test_context.hard_cap_probe = Some(hard_cap.clone());
        let supervisor_leases = leases.clone();
        let supervisor = tokio::spawn(async move {
            let lease = supervisor_leases.acquire_owned().await.unwrap();
            let read = DB_READ_TEST_CONTEXT.scope(
                test_context,
                scope_request_read_cancellation(cancel_rx, async move {
                    // This is the same dynamically classified path as both SQL reader bridges.
                    run_interruptible_read(
                        StorageCapability::Sql,
                        "settlement_fixture",
                        move |scope| {
                            let conn =
                                ProgressConn::new(rusqlite::Connection::open_in_memory().unwrap())
                                    .unwrap();
                            let result = scope.run(&conn, || {
                                let value: i64 =
                                    conn.query_row("SELECT 73", [], |row| row.get(0)).unwrap();
                                started_tx.send(()).unwrap();
                                release_rx.recv().unwrap();
                                Ok(value)
                            });
                            drop(conn);
                            // All connection ownership is gone before this witness is sent.
                            let _ = worker_exited_tx.send(());
                            result
                        },
                    )
                    .await
                }),
            );
            let result = if scoped {
                scope_read_worker_settlement(read).await
            } else {
                read.await
            };
            drop(lease);
            let _ = finished_tx.send(result);
        });
        // Model Runtime's retained worker supervisor: abandoning the caller drops its join
        // handle without aborting that supervisor or releasing the supervisor-owned lease.
        let waiter = tokio::spawn(supervisor);
        tokio::time::timeout(Duration::from_secs(30), started_rx)
            .await
            .expect("worker did not enter registered read")
            .unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        cancel_tx.send(true).unwrap();
        witness(&hard_cap, "read never reached the shortened hard cap").await;
        assert!(matches!(
            worker_exited_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        if scoped {
            assert!(
                matches!(
                    finished_rx.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ),
                "scoped supervisor answered while worker was still blocked"
            );
            assert!(
                leases.clone().try_acquire_owned().is_err(),
                "a second expansion acquired capacity before backing work ended"
            );
        } else {
            let result = tokio::time::timeout(Duration::from_secs(30), &mut finished_rx)
                .await
                .expect("ordinary hard-cap path must return before release")
                .unwrap();
            assert!(
                matches!(result, Err(StorageError::Timeout { ref operation }) if operation == "settlement_fixture")
            );
            assert!(
                leases.clone().try_acquire_owned().is_ok(),
                "ordinary behavior still releases its caller's lease at the hard cap"
            );
        }

        release.release();
        tokio::time::timeout(Duration::from_secs(30), worker_exited_rx)
            .await
            .expect("released worker did not drop its connection")
            .unwrap();
        if scoped {
            let result = tokio::time::timeout(Duration::from_secs(30), finished_rx)
                .await
                .expect("settled supervisor did not answer")
                .unwrap();
            assert!(
                matches!(result, Err(StorageError::Timeout { ref operation }) if operation == "settlement_fixture")
            );
        }
        assert!(
            leases.try_acquire_owned().is_ok(),
            "capacity recovers after actual settlement"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn settlement_scope_preserves_actual_admitted_write_completion() {
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let mut release = ReleaseWorker(Some(release_tx));
    let (started_tx, started_rx) = oneshot::channel();
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let control = Arc::new(Mutex::new(None));
    let worker_control = control.clone();
    let mut test_context = current_test_context();
    test_context.settlement_bounds = Some((Duration::from_millis(1), Duration::from_millis(2)));
    let call = tokio::spawn(scope_read_worker_settlement(DB_READ_TEST_CONTEXT.scope(
        test_context,
        scope_request_read_cancellation(cancel_rx, async move {
            run_interruptible_read(StorageCapability::Sql, "settlement_write", move |scope| {
                let conn = rusqlite::Connection::open_in_memory().unwrap();
                conn.execute_batch("CREATE TABLE committed(value INTEGER)")
                    .unwrap();
                scope.mark_write_committed()?;
                *worker_control.lock().unwrap() = Some(scope.control.clone());
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                conn.execute("INSERT INTO committed VALUES(73)", [])
                    .unwrap();
                let actual = conn
                    .query_row("SELECT value FROM committed", [], |row| {
                        row.get::<_, i64>(0)
                    })
                    .unwrap();
                Ok(actual)
            })
            .await
        }),
    )));
    tokio::time::timeout(Duration::from_secs(30), started_rx)
        .await
        .expect("write was not admitted")
        .unwrap();
    cancel_tx.send(true).unwrap();
    let control = control.lock().unwrap().clone().unwrap();
    witness(
        &control.stopped,
        "write did not observe caller cancellation",
    )
    .await;
    assert!(
        !call.is_finished(),
        "scoped cancellation must not invent a write timeout"
    );
    release.release();
    let result = tokio::time::timeout(Duration::from_secs(30), call)
        .await
        .expect("admitted write did not complete")
        .unwrap();
    assert_eq!(result.unwrap(), 73);
}

#[tokio::test(flavor = "current_thread")]
async fn late_worker_panic_keeps_the_already_established_typed_timeout() {
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let mut release = ReleaseWorker(Some(release_tx));
    let (started_tx, started_rx) = oneshot::channel();
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let hard_cap = Arc::new(AtomicBool::new(false));
    let mut context = current_test_context();
    context.settlement_bounds = Some((Duration::from_millis(1), Duration::from_millis(2)));
    context.hard_cap_probe = Some(hard_cap.clone());
    let call = tokio::spawn(scope_read_worker_settlement(DB_READ_TEST_CONTEXT.scope(
        context,
        scope_request_read_cancellation(cancel_rx, async move {
            run_interruptible_read::<i64, _>(
                StorageCapability::Sql,
                "settlement_panic",
                move |_| {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    panic!("controlled late worker panic");
                },
            )
            .await
        }),
    )));
    tokio::time::timeout(Duration::from_secs(30), started_rx)
        .await
        .expect("panic fixture worker did not start")
        .unwrap();
    cancel_tx.send(true).unwrap();
    witness(&hard_cap, "panic fixture did not reach the hard cap").await;
    assert!(!call.is_finished());
    release.release();
    let result = tokio::time::timeout(Duration::from_secs(30), call)
        .await
        .expect("panicked worker was not settled")
        .unwrap();
    assert!(
        matches!(result, Err(StorageError::Timeout { ref operation }) if operation == "settlement_panic")
    );
}
