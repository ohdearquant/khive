use super::*;
use std::cell::Cell;

fn range() -> capture::RequestIdRange {
    capture::RequestIdRange {
        capture_request_id_min: 100,
        capture_request_id_max_exclusive: 103,
    }
}

fn stages() -> crate::writer_task::WriterStageObservation {
    crate::writer_task::WriterStageObservation {
        queue_wait_micros: 1,
        transaction_acquire_micros: 1,
        body_micros: 1,
        commit_micros: 1,
        total_micros: 4,
        queue_depth_at_entry: 0,
        observed_at_unix_ms: 0,
        labels: Vec::new(),
        labels_truncated: None,
    }
}

fn timing() -> AdmissionTiming {
    AdmissionTiming {
        admission_wait_micros: 251,
        admission_timeout_micros: 250,
    }
}

fn attempt(request_id: Option<u64>) -> WriterAttempt {
    WriterAttempt {
        request_id,
        succeeded: true,
        rows_changed: 1,
        top_level: true,
        admission: Some(timing()),
    }
}

fn sink(capacity: usize) -> (Arc<SinkHandle>, Receiver<QueueEntry>) {
    let (sender, receiver) = mpsc::sync_channel(capacity);
    (
        Arc::new(SinkHandle::new(
            sender,
            Arc::new(DropCounts::new()),
            QUEUE_CAPACITY * 3 / 4,
        )),
        receiver,
    )
}

fn receive(receiver: &Receiver<QueueEntry>) -> serde_json::Value {
    serde_json::from_str(&receiver.try_recv().unwrap().take_event().into_line()).unwrap()
}

#[test]
fn capture_range_requires_a_complete_strict_half_open_pair() {
    assert_eq!(capture::parse(None, None), Ok(None));
    assert_eq!(capture::parse(Some("100"), Some("103")), Ok(Some(range())));
    for (minimum, maximum) in [
        (None, Some("103")),
        (Some("100"), None),
        (Some(""), Some("103")),
        (Some(" 100"), Some("103")),
        (Some("+100"), Some("103")),
        (Some("100"), Some("103x")),
        (Some("100"), Some("100")),
        (Some("103"), Some("100")),
        (Some("0"), Some("18446744073709551616")),
    ] {
        assert_eq!(capture::parse(minimum, maximum), Err(()));
    }
    let largest = capture::parse(Some("18446744073709551614"), Some("18446744073709551615"))
        .unwrap()
        .unwrap();
    assert!(largest.includes(Some(u64::MAX - 1)));
    assert!(!largest.includes(Some(u64::MAX)));
    assert!(!largest.includes(None));
}

#[test]
fn ordinary_capture_keeps_correlated_and_uncorrelated_rows() {
    let (handle, receiver) = sink(8);
    for (index, request_id) in [None, Some(99), Some(103)].into_iter().enumerate() {
        emit_writer_attempt_captured("db", &stages(), attempt(request_id), None, || {
            Some(Arc::clone(&handle))
        });
        let row = receive(&receiver);
        assert_eq!(row["kind"], "writer_attempt");
        assert_eq!(row["attempt_seq"], (index + 1) as u64);
        assert_eq!(
            row.get("request_id").and_then(|value| value.as_u64()),
            request_id
        );
        assert_eq!(row["admission_wait_micros"], 251);
        assert_eq!(row["admission_timeout_micros"], 250);
        emit_queue_saturation_captured("db", 1, Some(timing()), request_id, None, || {
            Some(Arc::clone(&handle))
        });
        let row = receive(&receiver);
        assert_eq!(row["kind"], "queue_saturation");
        assert_eq!(
            row.get("request_id").and_then(|value| value.as_u64()),
            request_id
        );
        assert_eq!(row["admission_wait_micros"], 251);
    }
    assert_eq!(handle.dropped.snapshot(), [0; QueuedEventKind::ALL.len()]);
}

#[test]
fn cohort_filters_both_producers_before_routing_and_sequence_allocation() {
    let (handle, receiver) = sink(8);
    let routed = Cell::new(0);
    let route = || {
        routed.set(routed.get() + 1);
        Some(Arc::clone(&handle))
    };
    for request_id in [None, Some(99), Some(103), Some(u64::MAX)] {
        emit_writer_attempt_captured("db", &stages(), attempt(request_id), Some(range()), route);
        emit_queue_saturation_captured("db", 1, Some(timing()), request_id, Some(range()), route);
    }
    assert_eq!(routed.get(), 0);
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert_eq!(handle.attempt_seq.load(Ordering::Relaxed), 0);
    assert_eq!(
        handle.attempt_slots.load(Ordering::Relaxed),
        QUEUE_CAPACITY * 3 / 4
    );
    assert_eq!(handle.dropped.snapshot(), [0; QueuedEventKind::ALL.len()]);

    for (index, request_id) in [100, 102].into_iter().enumerate() {
        emit_writer_attempt_captured(
            "db",
            &stages(),
            attempt(Some(request_id)),
            Some(range()),
            route,
        );
        let row = receive(&receiver);
        assert_eq!(row["request_id"], request_id);
        assert_eq!(row["attempt_seq"], (index + 1) as u64);
        emit_queue_saturation_captured(
            "db",
            1,
            Some(timing()),
            Some(request_id),
            Some(range()),
            route,
        );
        let row = receive(&receiver);
        assert_eq!(row["request_id"], request_id);
        assert_eq!(row["admission_wait_micros"], 251);
        assert_eq!(row["admission_timeout_micros"], 250);
    }
    assert_eq!(routed.get(), 4);
    assert_eq!(handle.attempt_seq.load(Ordering::Relaxed), 2);
}

#[test]
fn selected_queue_loss_retains_kind_counts_and_attempt_sequence_gaps() {
    let (handle, receiver) = sink(1);
    let route = || Some(Arc::clone(&handle));
    for _ in 0..2 {
        emit_writer_attempt_captured("db", &stages(), attempt(Some(100)), Some(range()), route);
    }
    emit_queue_saturation_captured("db", 1, Some(timing()), Some(101), Some(range()), route);
    let mut expected = [0; QueuedEventKind::ALL.len()];
    expected[QueuedEventKind::WriterAttempt as usize] = 1;
    expected[QueuedEventKind::QueueSaturation as usize] = 1;
    assert_eq!(handle.dropped.snapshot(), expected);

    // Full queues do not turn excluded traffic into loss or consume sequence.
    let forbidden_route = || panic!("excluded request reached routing");
    emit_writer_attempt_captured(
        "db",
        &stages(),
        attempt(None),
        Some(range()),
        forbidden_route,
    );
    emit_queue_saturation_captured(
        "db",
        1,
        Some(timing()),
        Some(103),
        Some(range()),
        forbidden_route,
    );
    assert_eq!(handle.dropped.snapshot(), expected);
    assert_eq!(receive(&receiver)["attempt_seq"], 1);
    emit_writer_attempt_captured("db", &stages(), attempt(Some(102)), Some(range()), route);
    assert_eq!(receive(&receiver)["attempt_seq"], 3);
    assert_eq!(
        handle.attempt_slots.load(Ordering::Relaxed),
        QUEUE_CAPACITY * 3 / 4
    );
}

#[test]
fn startup_advertises_only_an_explicit_numeric_capture_range() {
    let record = EventRecord::new("test-time".into(), "startup", "db");
    let ordinary: serde_json::Value = serde_json::from_str(&record.into_line()).unwrap();
    assert!(ordinary.get("capture_request_id_min").is_none());
    assert!(ordinary.get("capture_request_id_max_exclusive").is_none());
    let mut record = EventRecord::new("test-time".into(), "startup", "db");
    record.capture = Some(range());
    let mut scoped: serde_json::Value = serde_json::from_str(&record.into_line()).unwrap();
    assert_eq!(scoped["capture_request_id_min"].as_u64(), Some(100));
    assert_eq!(
        scoped["capture_request_id_max_exclusive"].as_u64(),
        Some(103)
    );
    scoped
        .as_object_mut()
        .unwrap()
        .remove("capture_request_id_min");
    scoped
        .as_object_mut()
        .unwrap()
        .remove("capture_request_id_max_exclusive");
    assert_eq!(scoped, ordinary);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn measured_queue_retains_the_300_worker_burst_across_all_row_kinds() {
    const WORKERS: u64 = 300;
    const ATTEMPTS: u64 = 42;
    const SATURATIONS: u64 = 17;
    const PER_WORKER: u64 = ATTEMPTS + SATURATIONS;
    let cohort = capture::RequestIdRange {
        capture_request_id_min: 100,
        capture_request_id_max_exclusive: 100 + WORKERS * PER_WORKER,
    };

    async fn offer(
        profile: Option<capture::RequestIdRange>,
        cohort: capture::RequestIdRange,
    ) -> (DropSnapshot, DropSnapshot) {
        let (handle, receiver) = SinkHandle::channel(profile);
        let mut workers = tokio::task::JoinSet::new();
        for worker in 0..WORKERS {
            let handle = Arc::clone(&handle);
            workers.spawn(async move {
                let stages = stages();
                let start = cohort.capture_request_id_min + worker * PER_WORKER;
                let route = || Some(Arc::clone(&handle));
                for id in start..start + ATTEMPTS {
                    emit_writer_attempt_captured(
                        "db",
                        &stages,
                        attempt(Some(id)),
                        Some(cohort),
                        route,
                    );
                }
                for id in start + ATTEMPTS..start + PER_WORKER {
                    emit_queue_saturation_captured(
                        "db",
                        250,
                        Some(timing()),
                        Some(id),
                        Some(cohort),
                        route,
                    );
                }
                for kind in QueuedEventKind::ALL {
                    if !matches!(
                        kind,
                        QueuedEventKind::WriterAttempt | QueuedEventKind::QueueSaturation
                    ) {
                        handle.enqueue(QueuedEvent::new(kind, "db"));
                    }
                }
            });
        }
        // The receiver deliberately makes no progress during the burst.
        while let Some(result) = workers.join_next().await {
            result.unwrap();
        }
        let mut counts = [0; QueuedEventKind::ALL.len()];
        while let Ok(entry) = receiver.try_recv() {
            counts[entry.take_event().kind as usize] += 1;
        }
        (counts, handle.dropped.snapshot())
    }

    let mut expected = [WORKERS; QueuedEventKind::ALL.len()];
    expected[QueuedEventKind::WriterAttempt as usize] = WORKERS * ATTEMPTS;
    expected[QueuedEventKind::QueueSaturation as usize] = WORKERS * SATURATIONS;
    let (received, dropped) = offer(Some(cohort), cohort).await;
    assert_eq!(dropped, [0; QueuedEventKind::ALL.len()]);
    assert_eq!(received, expected);

    // Use the same measured rows with the pre-change 1,024 / 768 limits.
    let (received, dropped) = offer(None, cohort).await;
    assert_eq!(received.iter().sum::<u64>(), QUEUE_CAPACITY as u64);
    for ((received, dropped), expected) in received.into_iter().zip(dropped).zip(expected) {
        assert_eq!(received + dropped, expected);
    }
    assert!(dropped[QueuedEventKind::WriterAttempt as usize] > 0);
    assert!(dropped[QueuedEventKind::QueueSaturation as usize] > 0);
}
