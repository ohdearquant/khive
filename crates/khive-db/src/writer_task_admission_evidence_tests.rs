use super::*;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::task::Poll;

fn isolated_sink() -> bool {
    let root = tempfile::tempdir().unwrap();
    crate::test_process::run_in_child(|command| {
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("KHIVE_") {
                command.env_remove(key);
            }
        }
        command
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .env("KHIVE_TEST_HARNESS", "1")
            .env("KHIVE_WRITER_TIMEOUT_SINK_DIR", root.path().join("sink"));
    })
}

fn channel(
    db: String,
    attempt_log: bool,
) -> (
    WriterTaskHandle,
    mpsc::Receiver<Box<dyn AnyWriteRequest + Send>>,
) {
    let (tx, rx) = mpsc::channel(1);
    (
        WriterTaskHandle {
            tx,
            backend_key: None,
            strict_routing: true,
            db,
            slow_write_threshold: None,
            attempt_log,
            enqueue_timeout: Duration::from_millis(20),
            admission_metrics: WriterAdmissionMetrics::new(),
        },
        rx,
    )
}

async fn rows_for(db: &str, count: usize) -> Vec<serde_json::Value> {
    let dir = std::path::PathBuf::from(std::env::var_os("KHIVE_WRITER_TIMEOUT_SINK_DIR").unwrap());
    let path = dir.join(format!("writer_timeouts.{}.ndjson", std::process::id()));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let rows: Vec<serde_json::Value> = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .filter(|row: &serde_json::Value| {
                    row["db"] == db
                        && matches!(
                            row["kind"].as_str(),
                            Some("writer_attempt" | "queue_saturation")
                        )
                })
                .collect();
            if rows.len() >= count {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("bounded sink drain must emit the expected rows")
}

#[test]
fn bounded_clock_measures_admission_only_and_keeps_the_actual_timeout() {
    let start = AdmissionInstant::now();
    let clock = BoundedAdmission {
        started: start,
        timeout: Duration::from_millis(123),
    };
    let accepted = clock.finish_at(start + Duration::from_micros(23));
    assert_eq!(accepted.admission_wait_micros, 23);
    assert_eq!(accepted.admission_timeout_micros, 123_000);
    let expired = clock.finish_at(start + Duration::from_micros(123_456));
    assert_eq!(expired.admission_wait_micros, 123_456);
    assert_eq!(expired.admission_timeout_micros, 123_000);
}

#[tokio::test]
async fn bounded_variants_publish_correlated_admission_before_execution() {
    if isolated_sink() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let db = format!("admission-bounded-{}", uuid::Uuid::new_v4());
    let _registration = crate::timeout_sink::init(Some(dir.path()), &db)
        .unwrap()
        .unwrap();
    let (handle, mut rx) = channel(db.clone(), true);
    let mut whole_requests = Vec::new();
    for (index, mode) in ["bounded", "labelled", "site", "custom", "top"]
        .into_iter()
        .enumerate()
    {
        let started = Instant::now();
        khive_storage::scope_request_id(Some(100 + index as u64), async {
            let mut send: Pin<Box<dyn Future<Output = Result<(), StorageError>> + '_>> = match mode
            {
                "bounded" => Box::pin(handle.send_bounded(|_| Ok(()))),
                "labelled" => {
                    Box::pin(handle.send_bounded_labelled(|_| Ok(()), vec!["probe".into()]))
                }
                "site" => Box::pin(handle.send_bounded_at(|_| Ok(()), "probe")),
                "custom" => {
                    Box::pin(handle.send_with_timeout(|_| Ok(()), Duration::from_millis(73)))
                }
                _ => Box::pin(handle.send_top_level_bounded_inner(
                    |_| Ok(()),
                    false,
                    false,
                    SubmitLabels::Site("probe"),
                )),
            };
            poll_fn(|cx| {
                assert!(send.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            let mut request = rx
                .try_recv()
                .expect("bounded enqueue has published before its reply wait");
            sealed::Sealed::start_execution(request.as_mut());
            let conn = Connection::open_in_memory().unwrap();
            if mode == "top" {
                request.execute_and_reply_top_level(&conn);
            } else {
                conn.execute_batch("BEGIN IMMEDIATE").unwrap();
                request.execute_and_reply(&conn);
            }
            send.await.unwrap();
        })
        .await;
        whole_requests.push(duration_micros(started.elapsed()));
    }
    let rows = rows_for(&db, 5).await;
    assert_eq!(
        rows.len(),
        5,
        "timing adds fields, not an extra event stream"
    );
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row["kind"], "writer_attempt");
        assert_eq!(row["request_id"], 100 + index as u64);
        assert_eq!(row["outcome"], "ok");
        assert_eq!(row["top_level"], index == 4);
        assert_eq!(
            row["admission_timeout_micros"],
            if index == 3 { 73_000 } else { 20_000 }
        );
        let admission = row["admission_wait_micros"]
            .as_u64()
            .expect("measured admission");
        assert!(
            admission <= whole_requests[index],
            "admission is inside the measured request"
        );
    }
}

#[tokio::test]
async fn saturated_bounded_variants_emit_elapsed_and_identity_only_when_enabled() {
    if isolated_sink() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for enabled in [false, true] {
        for top in [false, true] {
            let db = format!("admission-full-{}", uuid::Uuid::new_v4());
            let _registration = crate::timeout_sink::init(Some(dir.path()), &db)
                .unwrap()
                .unwrap();
            let (handle, mut rx) = channel(db.clone(), enabled);
            let first = handle.enqueue(|_| Ok::<_, StorageError>(())).await.unwrap();
            let result = khive_storage::scope_request_id(Some(713), async {
                if top {
                    handle
                        .send_top_level_bounded(|_| Ok::<_, StorageError>(()))
                        .await
                } else {
                    handle
                        .send_bounded_labelled(|_| Ok::<_, StorageError>(()), vec!["probe".into()])
                        .await
                }
            })
            .await;
            assert!(matches!(
                result,
                Err(StorageError::WriteQueueFull { timeout_ms: 20 })
            ));
            let rows = rows_for(&db, 1).await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["kind"], "queue_saturation");
            assert_eq!(rows[0]["timeout_ms"], 20);
            if enabled {
                assert_eq!(rows[0]["request_id"], 713);
                assert_eq!(rows[0]["admission_timeout_micros"], 20_000);
                assert!(rows[0]["admission_wait_micros"].as_u64().unwrap() >= 20_000);
            } else {
                for key in [
                    "request_id",
                    "admission_wait_micros",
                    "admission_timeout_micros",
                ] {
                    assert!(rows[0].get(key).is_none(), "default row must omit {key}");
                }
            }
            drop(first);
            drop(rx.try_recv().unwrap());
        }
    }
}

#[tokio::test]
async fn unbounded_attempts_keep_unknown_admission_absent() {
    if isolated_sink() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let db = format!("admission-unbounded-{}", uuid::Uuid::new_v4());
    let _registration = crate::timeout_sink::init(Some(dir.path()), &db)
        .unwrap()
        .unwrap();
    let (handle, mut rx) = channel(db.clone(), true);
    let reply = handle.enqueue(|_| Ok::<_, StorageError>(())).await.unwrap();
    rx.try_recv()
        .unwrap()
        .reply_error(writer_task_terminated(WriterTaskRequestState::NotStarted));
    assert!(reply.wait().await.is_err());
    let rows = rows_for(&db, 1).await;
    assert!(rows[0].get("admission_wait_micros").is_none());
    assert!(rows[0].get("admission_timeout_micros").is_none());
}

// Prescribe only the observation after a real channel reservation. Production
// still uses the same monotonic clock for its deadline and this observation.
tokio::task_local! {
    static RESERVED_ELAPSED: Duration;
}

pub(super) fn reserved_at(
    admission: Option<BoundedAdmission>,
    actual: AdmissionInstant,
) -> AdmissionInstant {
    admission
        .and_then(|admission| {
            RESERVED_ELAPSED
                .try_with(|elapsed| admission.started + *elapsed)
                .ok()
        })
        .unwrap_or(actual)
}

const BOUNDED_MODES: [&str; 7] = [
    "bounded",
    "labelled",
    "site",
    "custom",
    "top",
    "checkpoint",
    "vacuum",
];

async fn send_mode(handle: &WriterTaskHandle, mode: &str) -> Result<(), StorageError> {
    let op = |conn: &Connection| {
        conn.execute("INSERT INTO witness VALUES (1)", []).unwrap();
        Ok(())
    };
    match mode {
        "bounded" => handle.send_bounded(op).await,
        "labelled" => handle.send_bounded_labelled(op, vec!["probe".into()]).await,
        "site" => handle.send_bounded_at(op, "probe").await,
        "custom" => {
            handle
                .send_with_timeout(op, Duration::from_millis(250))
                .await
        }
        "top" => handle.send_top_level_bounded(op).await,
        "checkpoint" => handle.send_checkpoint_bounded(op).await,
        "vacuum" => handle.send_vacuum_bounded(op).await,
        _ => unreachable!("known test mode"),
    }
}

#[test]
fn absolute_admission_boundary_includes_the_deadline() {
    let clock = BoundedAdmission::start(Duration::from_millis(250));
    let deadline = clock.deadline().unwrap();
    assert!(!clock.expired_at(deadline - Duration::from_nanos(1)));
    assert!(clock.expired_at(deadline));
    assert!(clock.expired_at(deadline + Duration::from_micros(84)));
    let unrepresentable = BoundedAdmission::start(Duration::MAX);
    assert!(!unrepresentable.expired_at(unrepresentable.started + Duration::from_secs(1)));
}

#[tokio::test]
async fn reserved_capacity_at_or_after_deadline_refuses_without_publishing() {
    if isolated_sink() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for enabled in [false, true] {
        for mode in BOUNDED_MODES {
            for elapsed in [Duration::from_millis(250), Duration::from_micros(250_084)] {
                let db = format!("admission-late-{}", uuid::Uuid::new_v4());
                let _registration = crate::timeout_sink::init(Some(dir.path()), &db)
                    .unwrap()
                    .unwrap();
                let (mut handle, mut rx) = channel(db.clone(), enabled);
                handle.enqueue_timeout = Duration::from_millis(250);
                let result = khive_storage::scope_request_id(Some(717), async {
                    RESERVED_ELAPSED
                        .scope(elapsed, async {
                            let mut send = Box::pin(send_mode(&handle, mode));
                            poll_fn(|cx| match send.as_mut().poll(cx) {
                                Poll::Ready(result) => Poll::Ready(result),
                                Poll::Pending => panic!(
                                    "late reservation must refuse before waiting for a writer reply"
                                ),
                            })
                            .await
                        })
                        .await
                })
                .await;
                assert!(matches!(
                    result,
                    Err(StorageError::WriteQueueFull { timeout_ms: 250 })
                ));
                assert!(matches!(
                    rx.try_recv(),
                    Err(mpsc::error::TryRecvError::Empty)
                ));
                assert_eq!(
                    handle.tx.capacity(),
                    1,
                    "refusal releases the acquired slot"
                );
                let snapshot = handle.admission_snapshot().unwrap();
                assert_eq!(snapshot.queue_depth, 0);
                assert_eq!(snapshot.saturation_total, 1);
                assert_eq!(snapshot.admission_wait.count, 0);
                assert_eq!(snapshot.service.count, 0);
                let rows = rows_for(&db, 1).await;
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0]["kind"], "queue_saturation");
                assert_eq!(rows[0]["timeout_ms"], 250);
                if enabled {
                    assert_eq!(rows[0]["admission_wait_micros"], duration_micros(elapsed));
                    assert_eq!(rows[0]["admission_timeout_micros"], 250_000);
                    assert_eq!(rows[0]["request_id"], 717);
                } else {
                    assert!(rows[0].get("admission_wait_micros").is_none());
                    assert!(rows[0].get("admission_timeout_micros").is_none());
                    assert!(rows[0].get("request_id").is_none());
                }
            }
        }
    }
}

#[tokio::test]
async fn reservation_before_deadline_executes_and_awaits_its_actual_reply() {
    if isolated_sink() {
        return;
    }
    for mode in BOUNDED_MODES {
        let (mut handle, mut rx) = channel("admission-positive".into(), false);
        handle.enqueue_timeout = Duration::from_millis(250);
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE witness(value INTEGER)")
            .unwrap();
        RESERVED_ELAPSED
            .scope(Duration::from_micros(249_999), async {
                let mut send = Box::pin(send_mode(&handle, mode));
                poll_fn(|cx| {
                    assert!(send.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
                let request = rx.try_recv().expect("on-time reservation publishes once");
                if request.is_top_level() {
                    request.execute_and_reply_top_level(&conn);
                } else {
                    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
                    request.execute_and_reply(&conn);
                }
                send.await.unwrap();
            })
            .await;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM witness", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let snapshot = handle.admission_snapshot().unwrap();
        assert_eq!(snapshot.saturation_total, 0);
        assert_eq!(snapshot.admission_wait.count, 1);
        assert_eq!(snapshot.service.count, 1);
    }
}

#[tokio::test]
async fn cancelling_a_bounded_capacity_wait_does_not_publish_or_report_a_deadline() {
    let (mut handle, mut rx) = channel("admission-cancelled".into(), false);
    handle.enqueue_timeout = Duration::from_secs(30);
    let first = handle.enqueue(|_| Ok::<_, StorageError>(())).await.unwrap();
    let mut waiting = Box::pin(handle.send_bounded(|_| Ok::<_, StorageError>(())));
    poll_fn(|cx| {
        assert!(waiting.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    assert_eq!(handle.admission_snapshot().unwrap().queue_depth, 2);
    drop(waiting);
    let snapshot = handle.admission_snapshot().unwrap();
    assert_eq!(snapshot.queue_depth, 1);
    assert_eq!(snapshot.admission_wait.count, 1);
    assert_eq!(snapshot.saturation_total, 0);
    rx.try_recv()
        .unwrap()
        .reply_error(writer_task_terminated(WriterTaskRequestState::NotStarted));
    assert!(first.wait().await.is_err());
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(handle.tx.capacity(), 1);
}

#[tokio::test(start_paused = true)]
async fn ready_reservation_after_paused_deadline_is_not_accepted() {
    let (mut handle, mut rx) = channel("admission-paused".into(), false);
    handle.enqueue_timeout = Duration::from_millis(250);
    let first = handle.enqueue(|_| Ok::<_, StorageError>(())).await.unwrap();
    let mut waiting = Box::pin(handle.send_bounded(|_| Ok::<_, StorageError>(())));
    poll_fn(|cx| {
        assert!(waiting.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    tokio::time::advance(Duration::from_micros(250_084)).await;
    // Make reserve ready after expiry without polling the waiting future first.
    drop(rx.try_recv().unwrap());
    drop(first);
    let result = poll_fn(|cx| match waiting.as_mut().poll(cx) {
        Poll::Ready(result) => Poll::Ready(result),
        Poll::Pending => panic!("expired ready reservation was incorrectly published"),
    })
    .await;
    assert!(matches!(
        result,
        Err(StorageError::WriteQueueFull { timeout_ms: 250 })
    ));
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(handle.tx.capacity(), 1);
    let snapshot = handle.admission_snapshot().unwrap();
    assert_eq!(snapshot.queue_depth, 0);
    assert_eq!(snapshot.saturation_total, 1);
    assert_eq!(
        snapshot.admission_wait.count, 1,
        "only the first sentinel was admitted"
    );
    assert_eq!(snapshot.service.count, 0);
}
