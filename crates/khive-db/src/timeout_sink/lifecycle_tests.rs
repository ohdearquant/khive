use super::*;
use crate::pool::{ConnectionPool, PoolConfig};
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

const WATCHDOG: Duration = Duration::from_secs(10);

fn isolated_sink_environment() -> bool {
    crate::test_process::run_in_child(|command| {
        command
            .env(crate::pool::TEST_HARNESS_ENV, "1")
            .env_remove(super::super::SINK_DIR_OVERRIDE_ENV)
            .env_remove(super::super::STARTUP_BARRIER_DIR_ENV)
            .env_remove(super::super::WRITE_DELAY_MS_OVERRIDE_ENV);
    })
}

fn pool(path: PathBuf) -> ConnectionPool {
    ConnectionPool::new(PoolConfig {
        path: Some(path),
        write_queue_enabled: Some(true),
        ..PoolConfig::default()
    })
    .unwrap()
}

#[tokio::test]
async fn two_pools_share_sink_until_last_owner_drops_and_queue_drains() {
    if isolated_sink_environment() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let first = pool(temp.path().join("first.db"));
    let second = pool(temp.path().join("second.db"));
    let first_db = super::super::db_label(&first);
    let second_db = super::super::db_label(&second);
    let close = first.timeout_sink_close_handle().unwrap();
    let other_close = second.timeout_sink_close_handle().unwrap();
    assert!(Arc::ptr_eq(&close.entry, &other_close.entry));
    drop(first);
    assert_eq!(
        close.close().await,
        Err(TimeoutSinkCloseError::Busy {
            pools: 1,
            writers: 0
        })
    );
    super::super::emit_timeout(&first_db, super::super::Site::PoolAdmission, "first", None);
    super::super::emit_timeout(
        &second_db,
        super::super::Site::PoolAdmission,
        "second",
        None,
    );
    drop(second);
    tokio::time::timeout(WATCHDOG, close.close())
        .await
        .unwrap()
        .unwrap();
    assert!(close.entry.state.lock().join.is_none());
    assert_eq!(other_close.close().await, Ok(()));
    let path = temp
        .path()
        .join(super::super::FALLBACK_LOG_SUBDIR)
        .join(super::super::ndjson_file_name());
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for (db, error) in [(&first_db, "first"), (&second_db, "second")] {
        assert_eq!(
            rows.iter()
                .filter(|row| row["kind"] == "timeout"
                    && row["db"] == db.as_str()
                    && row["error"] == error)
                .count(),
            1
        );
    }
    assert!(route(&first_db, QueuedEventKind::Timeout).is_none());
    assert!(route(&second_db, QueuedEventKind::Timeout).is_none());
}

#[tokio::test]
async fn close_returns_while_another_handle_holds_the_directory_lock() {
    if isolated_sink_environment() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let held = pool(temp.path().join("held.db"));
    let db = super::super::db_label(&held);
    let close = held.timeout_sink_close_handle().unwrap();
    let dir = temp.path().join(super::super::FALLBACK_LOG_SUBDIR);
    let log = dir.join(super::super::ndjson_file_name());
    // The sink opens its file and the lock file on its own thread: wait for
    // its startup row.
    tokio::time::timeout(WATCHDOG, async {
        while !std::fs::read_to_string(&log).is_ok_and(|text| text.contains('\n')) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("startup row");
    let holder = File::open(dir.join(super::super::retention::LOCK_FILE_NAME)).unwrap();
    holder.lock().unwrap();
    for _ in 0..64 {
        super::super::emit_timeout(&db, super::super::Site::PoolAdmission, "held", None);
    }
    drop(held);
    // This is a shutdown watchdog. The paired cooldown test below checks
    // that subsequent rows do not renew a held-lock wait.
    tokio::time::timeout(WATCHDOG, close.close())
        .await
        .expect("close returns while another handle holds the lock")
        .unwrap();
    holder.unlock().unwrap();
    let held_rows = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .filter(|line| line.contains("\"held\""))
        .count();
    assert_eq!(
        held_rows, 0,
        "no row is appended while the lock is held elsewhere"
    );
}

#[test]
fn a_held_lock_cooldown_preserves_its_deadline_and_appends_after_release() {
    use super::super::AppendSink;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(super::super::ndjson_file_name());
    let mut sink = AppendSink::<File>::new();
    sink.ensure_open(temp.path());
    assert!(sink.is_open());
    assert!(sink.retention.is_some());
    let first = "{\"case\":\"uncontended\"}\n";
    let held = "{\"case\":\"held\"}\n";
    assert!(sink.write_line(first));

    let holder = File::open(temp.path().join(super::super::retention::LOCK_FILE_NAME)).unwrap();
    holder.lock().unwrap();
    assert!(!sink.write_line(held));
    let recorded_deadline = sink
        .lock_blocked_until
        .expect("a real held-lock refusal records the cooldown");

    // Keep the recorded state active independently of coverage scheduling.
    // This sentinel is not a latency bound or a change to the real cooldown.
    let retained_deadline = recorded_deadline + Duration::from_secs(60 * 60);
    sink.lock_blocked_until = Some(retained_deadline);
    assert!(!sink.write_line(held));
    assert_eq!(
        sink.lock_blocked_until,
        Some(retained_deadline),
        "a blocked append must reuse the cooldown, not wait and replace it"
    );
    assert_eq!(
        sink.target.as_ref().unwrap().metadata().unwrap().len(),
        first.len() as u64
    );

    holder.unlock().unwrap();
    sink.lock_blocked_until = Some(std::time::Instant::now());
    assert!(
        sink.write_line(held),
        "the append resumes after expiry and release"
    );
    drop(sink);
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        format!("{first}{held}")
    );
}

async fn held_native_writer(abort_parent: bool) {
    let temp = tempfile::tempdir().unwrap();
    let first = pool(temp.path().join("writer.db"));
    let second = pool(temp.path().join("observer.db"));
    let writer = first.writer_task_handle().unwrap().unwrap();
    let mut writer_join = first.take_writer_task_join().unwrap();
    let close = second.timeout_sink_close_handle().unwrap();
    let started = Arc::new(Notify::new());
    let entered = started.clone();
    let (release, gate) = mpsc::sync_channel(1);
    let submission = tokio::spawn(async move {
        writer
            .send(move |connection| {
                entered.notify_one();
                gate.recv_timeout(WATCHDOG)
                    .expect("native writer gate released");
                connection
                    .execute_batch("CREATE TABLE sink_lifecycle_test(value INTEGER)")
                    .map_err(|error| {
                        khive_storage::StorageError::driver(
                            khive_storage::StorageCapability::Sql,
                            "sink_lifecycle_test",
                            error,
                        )
                    })?;
                Ok(())
            })
            .await
    });
    tokio::time::timeout(WATCHDOG, started.notified())
        .await
        .unwrap();
    // The first pool never requested a close handle. Its ordinary Drop must
    // still leave the route owned by the accepted native write.
    drop(first);
    drop(second);
    assert_eq!(
        close.close().await,
        Err(TimeoutSinkCloseError::Busy {
            pools: 0,
            writers: 1
        })
    );
    if abort_parent {
        writer_join.abort();
        assert!(tokio::time::timeout(WATCHDOG, &mut writer_join)
            .await
            .unwrap()
            .unwrap_err()
            .is_cancelled());
        assert_eq!(
            close.close().await,
            Err(TimeoutSinkCloseError::Busy {
                pools: 0,
                writers: 1
            })
        );
    }
    release.send(()).unwrap();
    tokio::time::timeout(WATCHDOG, submission)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    if !abort_parent {
        tokio::time::timeout(WATCHDOG, writer_join)
            .await
            .unwrap()
            .unwrap();
    }
    tokio::time::timeout(WATCHDOG, async {
        loop {
            match close.close().await {
                Err(TimeoutSinkCloseError::Busy {
                    pools: 0,
                    writers: 1,
                }) => tokio::task::yield_now().await,
                result => {
                    result.unwrap();
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn ordinary_pool_drop_keeps_sink_alive_until_native_writer_settles() {
    if isolated_sink_environment() {
        return;
    }
    held_native_writer(false).await;
}

#[tokio::test]
async fn aborted_parent_keeps_sink_alive_until_native_connection_drops() {
    if isolated_sink_environment() {
        return;
    }
    held_native_writer(true).await;
}

struct HeldFile {
    file: Option<File>,
    dropped: Arc<AtomicBool>,
}

impl Drop for HeldFile {
    fn drop(&mut self) {
        drop(self.file.take());
        self.dropped.store(true, Ordering::Release);
    }
}

#[tokio::test]
async fn cancelled_close_resumes_join_after_file_release_and_refuses_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let registry = Arc::new(RwLock::new(Registry::default()));
    let directory = temp.path().to_path_buf();
    let (sender, receiver) = mpsc::sync_channel(1);
    let (release, gate) = mpsc::sync_channel(1);
    let closing = Arc::new(Notify::new());
    let observed = closing.clone();
    let dropped = Arc::new(AtomicBool::new(false));
    let resource = HeldFile {
        file: Some(File::create(temp.path().join("held-file")).unwrap()),
        dropped: dropped.clone(),
    };
    let join = thread::spawn(move || {
        let _resource = resource;
        while receiver.recv().is_ok() {}
        observed.notify_one();
        gate.recv_timeout(WATCHDOG)
            .expect("file release gate opened");
    });
    let handle = Arc::new(SinkHandle::new(sender, Arc::new(DropCounts::new()), 1));
    let entry = Arc::new(Entry {
        directory: directory.clone(),
        state: Mutex::new(State {
            pools: 0,
            writers: 0,
            handle: Some(handle.clone()),
            join: Some(join),
            result: None,
        }),
    });
    registry
        .write()
        .directories
        .insert(directory.clone(), entry.clone());
    registry.write().routes.insert("controlled".into(), handle);
    let close = TimeoutSinkCloseHandle {
        registry: registry.clone(),
        entry,
    };
    {
        let wait = close.close();
        tokio::pin!(wait);
        tokio::time::timeout(WATCHDOG, async {
            tokio::select! {
                biased;
                result = &mut wait => panic!("close returned before file release: {result:?}"),
                () = closing.notified() => {}
            }
        })
        .await
        .unwrap();
        assert!(!dropped.load(Ordering::Acquire));
        // Drop this pending future; the retained join must survive cancellation.
    }
    assert!(close.entry.state.lock().join.is_some());
    assert!(close.entry.state.lock().handle.is_none());
    assert!(matches!(init_in(&registry, directory.clone(), "reopen"),
        Err(SqliteError::InvalidConfig(message)) if message.contains("closing")));
    release.send(()).unwrap();
    tokio::time::timeout(WATCHDOG, close.close())
        .await
        .unwrap()
        .unwrap();
    assert!(dropped.load(Ordering::Acquire));
    assert_eq!(close.close().await, Ok(()));
    let reopened = init_in(&registry, directory, "reopen").unwrap().unwrap();
    let reopened_close = reopened.close_handle();
    assert!(!Arc::ptr_eq(&close.entry, &reopened_close.entry));
    drop(reopened);
    tokio::time::timeout(WATCHDOG, reopened_close.close())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn registry_contention_drops_without_wait_and_transfers_loss_count() {
    let temp = tempfile::tempdir().unwrap();
    let registry = Arc::new(RwLock::new(Registry::default()));
    let registration = init_in(&registry, temp.path().into(), "test-db")
        .unwrap()
        .unwrap();
    let pending = Arc::new(DropCounts::new());
    let held = registry.write();
    let worker_registry = registry.clone();
    let worker_pending = pending.clone();
    let (sent, received) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let dropped = [QueuedEventKind::WriterAttempt, QueuedEventKind::Timeout]
            .into_iter()
            .all(|kind| route_in(&worker_registry, &worker_pending, "test-db", kind).is_none());
        sent.send(dropped).unwrap();
    });
    let routed = received.recv_timeout(WATCHDOG);
    drop(held);
    worker.join().unwrap();
    assert!(routed.expect("producer routing must not wait for the registry"));
    let mut expected = super::super::DropSnapshot::default();
    expected[QueuedEventKind::WriterAttempt as usize] = 1;
    expected[QueuedEventKind::Timeout as usize] = 1;
    assert_eq!(pending.snapshot(), expected);
    let handle = route_in(&registry, &pending, "test-db", QueuedEventKind::Timeout).unwrap();
    assert_eq!(handle.dropped.snapshot(), expected);
    assert_eq!(pending.snapshot(), super::super::DropSnapshot::default());
    let close = registration.close_handle();
    drop(handle);
    drop(registration);
    tokio::time::timeout(WATCHDOG, close.close())
        .await
        .unwrap()
        .unwrap();
    let path = temp.path().join(super::super::ndjson_file_name());
    let summaries: Vec<serde_json::Value> = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["kind"] == "sink_error_summary")
        .collect();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0]["error"], "sink drops since last summary: 2");
    assert_eq!(
        summaries[0]["dropped_by_kind"],
        serde_json::json!({"writer_attempt": 1, "timeout": 1})
    );
}

#[test]
fn concurrent_registry_readers_route_without_recording_loss() {
    let (handle, _receiver) = SinkHandle::channel(None);
    let registry = Arc::new(RwLock::new(Registry::default()));
    registry
        .write()
        .routes
        .insert("test-db".into(), Arc::clone(&handle));
    let pending = DropCounts::new();
    let concurrent_reader = registry.read();
    let routed = route_in(
        &registry,
        &pending,
        "test-db",
        QueuedEventKind::QueueSaturation,
    );
    assert!(Arc::ptr_eq(&routed.unwrap(), &handle));
    assert_eq!(pending.snapshot(), super::super::DropSnapshot::default());
    drop(concurrent_reader);
}

#[tokio::test]
async fn different_directories_do_not_share_a_sink_or_its_close() {
    let temp = tempfile::tempdir().unwrap();
    let registry = Arc::new(RwLock::new(Registry::default()));
    let first = init_in(&registry, temp.path().join("a"), "a")
        .unwrap()
        .unwrap();
    let second = init_in(&registry, temp.path().join("b"), "b")
        .unwrap()
        .unwrap();
    let close_first = first.close_handle();
    let close_second = second.close_handle();
    assert!(!Arc::ptr_eq(&close_first.entry, &close_second.entry));
    drop(first);
    tokio::time::timeout(WATCHDOG, close_first.close())
        .await
        .unwrap()
        .unwrap();
    assert!(route_in(&registry, &DropCounts::new(), "b", QueuedEventKind::Timeout).is_some());
    assert_eq!(
        close_second.close().await,
        Err(TimeoutSinkCloseError::Busy {
            pools: 1,
            writers: 0
        })
    );
    drop(second);
    tokio::time::timeout(WATCHDOG, close_second.close())
        .await
        .unwrap()
        .unwrap();
}
