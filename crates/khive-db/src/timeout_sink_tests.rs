use super::*;
use std::thread;

#[test]
fn attempt_log_capped_file_reports_drops_and_keeps_failure_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first.ndjson");
    let mut sink = AppendSink::new();
    sink.set_target(File::create(&path).unwrap());
    let dropped = DropCounts::new();
    let mut last_summary = DropSnapshot::default();
    let attempt = |db: &str| {
        let mut event = QueuedEvent::new(QueuedEventKind::WriterAttempt, db);
        event.ts_utc = "2026-01-01T00:00:00.000Z".into();
        event
    };
    let small_attempt = attempt("db").into_line().len();
    sink.attempt_bytes_remaining = 2 * small_attempt;

    write_event(&mut sink, &dropped, attempt("db"));
    write_event(&mut sink, &dropped, attempt("longer-identity"));
    write_event(&mut sink, &dropped, attempt("db"));
    write_event(
        &mut sink,
        &dropped,
        QueuedEvent::new(QueuedEventKind::SlowWrite, "db"),
    );
    write_drop_summary(&mut sink, &dropped, &mut last_summary, false);
    write_drop_summary(&mut sink, &dropped, &mut last_summary, false);
    assert_eq!(
        dropped.snapshot()[QueuedEventKind::WriterAttempt as usize],
        2
    );
    assert_eq!(last_summary, dropped.snapshot());

    let content = std::fs::read_to_string(&path).unwrap();
    let rows: Vec<serde_json::Value> = content
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["kind"], "writer_attempt");
    assert_eq!(rows[1]["kind"], "slow_write");
    assert_eq!(rows[2]["kind"], "sink_error_summary");
    assert_eq!(rows[2]["error"], "sink drops since last summary: 2");
    assert_eq!(
        rows[2]["dropped_by_kind"],
        serde_json::json!({"writer_attempt": 2})
    );

    let next_path = dir.path().join("next.ndjson");
    sink.set_target(File::create(&next_path).unwrap());
    write_event(&mut sink, &dropped, attempt("db"));
    assert_eq!(
        std::fs::read_to_string(next_path).unwrap(),
        attempt("db").into_line()
    );
    assert_eq!(dropped.snapshot(), last_summary);
}

#[test]
fn disconnected_writer_drains_and_reports_cap_drops_before_first_heartbeat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ndjson_file_name());
    let mut sink = AppendSink::new();
    sink.set_target(File::create(&path).unwrap());
    sink.attempt_bytes_remaining = 1;

    let (sender, receiver) = mpsc::sync_channel(3);
    let dropped = Arc::new(DropCounts::new());
    let handle = SinkHandle::new(sender, Arc::clone(&dropped), QUEUE_CAPACITY * 3 / 4);
    for kind in [
        QueuedEventKind::WriterAttempt,
        QueuedEventKind::WriterAttempt,
        QueuedEventKind::SlowWrite,
    ] {
        handle.enqueue(QueuedEvent::new(kind, "db"));
    }
    drop(handle);
    drain_writer_events(sink, receiver, dir.path(), "db", &dropped, Duration::MAX);

    let content = std::fs::read_to_string(path).unwrap();
    let rows: Vec<serde_json::Value> = content
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut expected = DropSnapshot::default();
    expected[QueuedEventKind::WriterAttempt as usize] = 2;
    assert_eq!(dropped.snapshot(), expected);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["kind"], "startup");
    assert_eq!(rows[1]["kind"], "slow_write");
    assert_eq!(rows[2]["kind"], "sink_error_summary");
    assert_eq!(rows[2]["error"], "sink drops since last summary: 2");
    assert_eq!(
        rows[2]["dropped_by_kind"],
        serde_json::json!({"writer_attempt": 2})
    );
}

#[test]
fn a_locked_writer_reports_the_unwritten_final_summary_once() {
    #[derive(Clone, Default)]
    struct Log(Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mut sink = AppendSink::new();
    sink.ensure_open(dir.path());
    assert!(sink.is_open());
    let holder = File::open(dir.path().join(retention::LOCK_FILE_NAME)).unwrap();
    holder.lock().unwrap();

    let dropped = DropCounts::new();
    dropped.increment(QueuedEventKind::WriterAttempt);
    dropped.increment(QueuedEventKind::WriterAttempt);
    dropped.increment(QueuedEventKind::Timeout);
    let (sender, receiver) = mpsc::sync_channel(1);
    drop(sender);
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        drain_writer_events(sink, receiver, dir.path(), "db", &dropped, Duration::MAX);
    });
    holder.unlock().unwrap();

    let log = log.0.lock().unwrap();
    let log = std::str::from_utf8(&log).unwrap();
    let warnings: Vec<_> = log
        .lines()
        .filter(|line| {
            line.contains("could not persist the final writer timeout sink drop summary")
        })
        .collect();
    assert_eq!(warnings.len(), 1, "{log}");
    let warning = warnings[0];
    assert!(warning.contains("WARN"), "{warning}");
    assert!(warning.contains("dropped_total=3"), "{warning}");
    assert!(warning.contains(r#""timeout": 1"#), "{warning}");
    assert!(warning.contains(r#""writer_attempt": 2"#), "{warning}");
    let path = dir.path().join(ndjson_file_name());
    assert!(!std::fs::read_to_string(path)
        .unwrap()
        .contains("sink_error_summary"));
}

#[test]
fn store_direct_route_sites_have_stable_names() {
    assert_eq!(Site::DirectRouteEntity.as_str(), "direct_route:entity");
    assert_eq!(Site::DirectRouteNote.as_str(), "direct_route:note");
    assert_eq!(
        Site::DirectRouteGraphGeneralWrite.as_str(),
        "direct_route:graph_general_write"
    );
    assert_eq!(
        Site::DirectRouteEventGeneralWrite.as_str(),
        "direct_route:event_general_write"
    );
    assert_eq!(
        Site::DirectRouteSparseGeneralWrite.as_str(),
        "direct_route:sparse_general_write"
    );
    assert_eq!(
        Site::DirectRouteAgentGeneralWrite.as_str(),
        "direct_route:agent_general_write"
    );
    assert_eq!(
        Site::DirectRouteRuntimeMergeEntity.as_str(),
        "direct_route:runtime_merge_entity"
    );
    assert_eq!(
        Site::DirectRouteRuntimeMergeNote.as_str(),
        "direct_route:runtime_merge_note"
    );
    assert_eq!(
        Site::DirectRouteRuntimeUpdateSymmetricEdge.as_str(),
        "direct_route:runtime_update_symmetric_edge"
    );
}

#[test]
fn resolve_log_dir_prefers_explicit_override() {
    if crate::test_process::run_in_child(|_| {}) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    crate::test_process::set_var(SINK_DIR_OVERRIDE_ENV, dir.path());
    let resolved = resolve_log_dir(None);
    crate::test_process::remove_var(SINK_DIR_OVERRIDE_ENV);
    assert_eq!(resolved, Some(dir.path().to_path_buf()));
}

#[test]
fn resolve_log_dir_falls_back_to_db_parent_under_test_harness() {
    if crate::test_process::run_in_child(|command| {
        command.env_remove(SINK_DIR_OVERRIDE_ENV);
    }) {
        return;
    }
    // KHIVE_TEST_HARNESS=1 is force-set by .cargo/config.toml for every
    // cargo test/binary in this workspace — assert the behavior this
    // module relies on to keep tests off the real ~/.khive/logs.
    assert_eq!(std::env::var(TEST_HARNESS_ENV).as_deref(), Ok("1"));
    let parent = Path::new("/tmp/does-not-need-to-exist");
    let resolved = resolve_log_dir(Some(parent));
    assert_eq!(resolved, Some(parent.join(FALLBACK_LOG_SUBDIR)));
}

#[test]
fn resolve_log_dir_none_without_db_parent_under_test_harness() {
    if crate::test_process::run_in_child(|command| {
        command.env_remove(SINK_DIR_OVERRIDE_ENV);
    }) {
        return;
    }
    assert_eq!(resolve_log_dir(None), None);
}

#[test]
fn heartbeat_and_write_delay_keep_distinct_zero_defaults() {
    if crate::test_process::run_in_child(|command| {
        command
            .env_remove(HEARTBEAT_MS_OVERRIDE_ENV)
            .env_remove(WRITE_DELAY_MS_OVERRIDE_ENV);
    }) {
        return;
    }
    for (key, read, fallback) in [
        (
            HEARTBEAT_MS_OVERRIDE_ENV,
            heartbeat_interval_from_env as fn() -> Duration,
            Duration::from_secs(300),
        ),
        (
            WRITE_DELAY_MS_OVERRIDE_ENV,
            write_delay_from_env as fn() -> Duration,
            Duration::ZERO,
        ),
    ] {
        assert_eq!(read(), fallback);
        for value in ["0", "invalid", " 25 ", "18446744073709551616"] {
            crate::test_process::set_var(key, value);
            assert_eq!(read(), fallback, "{key}={value:?}");
        }
        crate::test_process::set_var(key, "25");
        assert_eq!(read(), Duration::from_millis(25));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            crate::test_process::set_var(key, std::ffi::OsStr::from_bytes(b"\xff"));
            assert_eq!(read(), fallback);
        }
        crate::test_process::remove_var(key);
        assert_eq!(read(), fallback);
    }
}

#[test]
fn slow_write_threshold_env_override_and_zero_disable() {
    if crate::test_process::run_in_child(|_| {}) {
        return;
    }
    crate::test_process::remove_var(SLOW_WRITE_THRESHOLD_MS_OVERRIDE_ENV);
    assert_eq!(slow_write_threshold(), Some(SLOW_WRITE_THRESHOLD));

    crate::test_process::set_var(SLOW_WRITE_THRESHOLD_MS_OVERRIDE_ENV, "250");
    assert_eq!(slow_write_threshold(), Some(Duration::from_millis(250)));

    // 0 = disabled entirely, never "emit every write".
    crate::test_process::set_var(SLOW_WRITE_THRESHOLD_MS_OVERRIDE_ENV, "0");
    assert_eq!(slow_write_threshold(), None);

    // Unparseable falls back to the default, never to disabled — a typo
    // in the override must not silently turn the instrument off.
    crate::test_process::set_var(SLOW_WRITE_THRESHOLD_MS_OVERRIDE_ENV, "not-a-number");
    assert_eq!(slow_write_threshold(), Some(SLOW_WRITE_THRESHOLD));
    crate::test_process::remove_var(SLOW_WRITE_THRESHOLD_MS_OVERRIDE_ENV);
}

#[test]
fn slow_write_line_carries_elapsed_and_depth_and_omits_inapplicable_fields() {
    let stages = crate::writer_task::WriterStageObservation {
        queue_wait_micros: 11,
        transaction_acquire_micros: 22,
        body_micros: 1_111_000,
        commit_micros: 44,
        total_micros: 1_234_000,
        queue_depth_at_entry: 7,
        observed_at_unix_ms: 0,
        labels: vec!["resolve_prefix".to_string()],
        labels_truncated: Some(2),
    };
    let line =
        QueuedEvent::with_writer_stages(QueuedEventKind::SlowWrite, "test-db", &stages).into_line();
    let parsed: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(parsed["kind"], "slow_write");
    assert_eq!(parsed["elapsed_ms"], 1234);
    assert_eq!(parsed["queue_depth"], 7);
    assert_eq!(parsed["queue_wait_micros"], 11);
    assert_eq!(parsed["transaction_acquire_micros"], 22);
    assert_eq!(parsed["body_micros"], 1_111_000);
    assert_eq!(parsed["commit_micros"], 44);
    assert_eq!(parsed["total_micros"], 1_234_000);
    // Inapplicable fields are omitted, not null (existing sink contract).
    assert!(parsed.get("site").is_none());
    assert!(parsed.get("error").is_none());
    assert!(parsed.get("timeout_ms").is_none());
    // A slow-write row names the labels the writer ran.
    assert_eq!(parsed["labels"], serde_json::json!(["resolve_prefix"]));
    assert_eq!(parsed["labels_truncated"], 2);
}

#[test]
fn truncate_error_leaves_short_strings_untouched() {
    let short = "database is locked";
    assert_eq!(truncate_error(short, MAX_ERROR_BYTES), short);
}

#[test]
fn truncate_error_bounds_long_strings() {
    let long = "x".repeat(MAX_ERROR_BYTES * 4);
    let truncated = truncate_error(&long, MAX_ERROR_BYTES);
    assert!(
        truncated.len() <= MAX_ERROR_BYTES + "...(truncated)".len(),
        "truncated length {} exceeds bound",
        truncated.len()
    );
    assert!(truncated.ends_with("...(truncated)"));
}

#[test]
fn truncate_error_respects_utf8_char_boundaries() {
    // A multi-byte character straddling the byte cutoff must not panic
    // and must produce valid UTF-8.
    let s = "a".repeat(MAX_ERROR_BYTES - 1) + "€€€€";
    let truncated = truncate_error(&s, MAX_ERROR_BYTES);
    assert!(truncated.is_char_boundary(truncated.len() - "...(truncated)".len()));
}

#[test]
fn enqueue_drops_and_counts_on_full_channel() {
    let (sender, _receiver) = mpsc::sync_channel(1);
    let dropped = Arc::new(DropCounts::new());
    let handle = SinkHandle::new(sender, dropped.clone(), QUEUE_CAPACITY * 3 / 4);
    let kind = QueuedEventKind::Timeout;
    let make_event = || {
        let mut event = QueuedEvent::with_error(kind, "test-db", "boom");
        event.site = Some(Site::PoolAdmission.as_str());
        event.timeout_ms = Some(5);
        event
    };

    handle.enqueue(make_event());
    assert_eq!(dropped.snapshot(), DropSnapshot::default());

    // Channel capacity is 1 and nothing has drained it yet, so this
    // second enqueue must be dropped rather than block.
    handle.enqueue(make_event());
    assert_eq!(dropped.snapshot()[kind as usize], 1);

    let attempt = QueuedEventKind::WriterAttempt;
    handle.enqueue(QueuedEvent::new(attempt, "test-db"));
    assert_eq!(dropped.snapshot()[attempt as usize], 1);
    assert_eq!(
        handle.attempt_slots.load(Ordering::Relaxed),
        QUEUE_CAPACITY * 3 / 4
    );
}

#[test]
fn queued_event_kind_slots_match_discriminants() {
    for (slot, kind) in QueuedEventKind::ALL.into_iter().enumerate() {
        assert_eq!(kind as usize, slot, "{kind:?}");
    }
}

#[test]
fn full_attempt_share_leaves_failure_capacity_in_fifo_order() {
    let attempt_share = QUEUE_CAPACITY - 256;
    let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
    let dropped = Arc::new(DropCounts::new());
    let handle = SinkHandle::new(sender, dropped.clone(), QUEUE_CAPACITY * 3 / 4);
    let attempt = QueuedEventKind::WriterAttempt;
    let timeout = QueuedEventKind::Timeout;
    let slow_write = QueuedEventKind::SlowWrite;
    for _ in 0..attempt_share {
        handle.enqueue(QueuedEvent::new(attempt, "primary"));
    }
    handle.enqueue(QueuedEvent::new(attempt, "dropped-attempt"));
    for _ in attempt_share..QUEUE_CAPACITY {
        handle.enqueue(QueuedEvent::new(timeout, "primary"));
    }
    handle.enqueue(QueuedEvent::new(slow_write, "dropped-failure"));

    assert_eq!(receiver.try_recv().unwrap().take_event().kind, attempt);
    handle.enqueue(QueuedEvent::new(attempt, "accepted-after-dequeue"));
    for _ in 1..attempt_share {
        assert_eq!(receiver.try_recv().unwrap().take_event().kind, attempt);
    }
    for _ in attempt_share..QUEUE_CAPACITY {
        assert_eq!(receiver.try_recv().unwrap().take_event().kind, timeout);
    }
    let last = receiver.try_recv().unwrap().take_event();
    assert_eq!(last.kind, attempt);
    assert_eq!(last.db, "accepted-after-dequeue");
    assert!(receiver.try_recv().is_err());
    let mut expected = DropSnapshot::default();
    expected[attempt as usize] = 1;
    expected[slow_write as usize] = 1;
    assert_eq!(dropped.snapshot(), expected);
}

/// A short write (partial acceptance) is TERMINAL for the sink instance
/// — no later line may land after an unterminated fragment. Uses an
/// in-memory mock `Write` so the failure mode is exact and
/// reproducible, with no reliance on OS-level file-descriptor tricks.
struct ShortWriteOnceThenOk {
    calls: usize,
    written: Vec<u8>,
}

impl Write for ShortWriteOnceThenOk {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.calls += 1;
        if self.calls == 1 && buf.len() > 1 {
            // Accept only part of the buffer once.
            let n = buf.len() - 1;
            self.written.extend_from_slice(&buf[..n]);
            Ok(n)
        } else {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn append_sink_short_write_poisons_permanently() {
    let mut sink = AppendSink::<ShortWriteOnceThenOk>::new();
    sink.set_target(ShortWriteOnceThenOk {
        calls: 0,
        written: Vec::new(),
    });

    assert!(
        !sink.write_line("first line\n"),
        "a short write must be reported as failed"
    );
    assert!(sink.is_poisoned());
    assert!(!sink.is_open(), "the target must be dropped on poisoning");

    // Even a fresh, healthy target must never be accepted again.
    sink.set_target(ShortWriteOnceThenOk {
        calls: 0,
        written: Vec::new(),
    });
    assert!(
        !sink.is_open(),
        "set_target must refuse to arm a poisoned sink"
    );
    assert!(
        !sink.write_line("second line\n"),
        "a poisoned sink must never write again"
    );
}

/// Distinguishes "hard I/O error" (recoverable — the target is
/// dropped, but a later `set_target` heals it) from "short write"
/// (terminal — see the test above).
/// Shares a "has failed once, globally" flag across separately
/// constructed instances — mirrors the real scenario: the writer
/// thread's *first* target (this drain's `File`) fails, gets dropped,
/// and a *later, distinct* target (the next `ensure_open`'s freshly
/// reopened `File`) succeeds. Resetting a per-instance counter instead
/// would make the second instance fail too, which is not what "retry
/// heals" means.
struct ErrorOnceThenOk {
    already_failed: Arc<std::sync::atomic::AtomicBool>,
    written: Vec<u8>,
}

impl Write for ErrorOnceThenOk {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !self.already_failed.swap(true, Ordering::Relaxed) {
            return Err(std::io::Error::other("injected failure"));
        }
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn append_sink_hard_error_is_recoverable_not_poisoned() {
    let already_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut sink = AppendSink::<ErrorOnceThenOk>::new();
    sink.set_target(ErrorOnceThenOk {
        already_failed: Arc::clone(&already_failed),
        written: Vec::new(),
    });

    assert!(!sink.write_line("first line\n"));
    assert!(
        !sink.is_poisoned(),
        "an ordinary write error must not be terminal"
    );
    assert!(!sink.is_open(), "the failed target is dropped");

    // A later retry (mirroring the writer thread's next `ensure_open`
    // reopening a fresh `File`) must be able to arm and write
    // successfully.
    sink.set_target(ErrorOnceThenOk {
        already_failed: Arc::clone(&already_failed),
        written: Vec::new(),
    });
    assert!(sink.write_line("second line\n"));
}

#[test]
fn loss_summary_recovers_pending_kinds_once_after_reopen() {
    let already_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let target = || ErrorOnceThenOk {
        already_failed: already_failed.clone(),
        written: Vec::new(),
    };
    let mut sink = AppendSink::new();
    sink.set_target(target());
    let dropped = DropCounts::new();
    let mut last_summary = DropSnapshot::default();
    dropped.increment(QueuedEventKind::WriterAttempt);
    dropped.increment(QueuedEventKind::Timeout);
    write_drop_summary(&mut sink, &dropped, &mut last_summary, false);
    assert!(!sink.is_open());
    assert_eq!(last_summary, DropSnapshot::default());

    dropped.increment(QueuedEventKind::WriterAttempt);
    sink.set_target(target());
    write_drop_summary(&mut sink, &dropped, &mut last_summary, false);
    write_drop_summary(&mut sink, &dropped, &mut last_summary, false);
    dropped.increment(QueuedEventKind::SlowWrite);
    write_drop_summary(&mut sink, &dropped, &mut last_summary, false);

    let written = sink.into_target().unwrap().written;
    let rows: Vec<serde_json::Value> = std::str::from_utf8(&written)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["error"], "sink drops since last summary: 3");
    assert_eq!(
        rows[0]["dropped_by_kind"],
        serde_json::json!({"writer_attempt": 2, "timeout": 1})
    );
    assert_eq!(rows[1]["error"], "sink drops since last summary: 1");
    assert_eq!(
        rows[1]["dropped_by_kind"],
        serde_json::json!({"slow_write": 1})
    );
    assert_eq!(last_summary, dropped.snapshot());
}

/// A temporarily unwritable log directory must heal once it becomes
/// writable — a permanent silent disable after one failed open is not
/// acceptable behavior.
#[test]
fn append_sink_recovers_after_transient_directory_failure() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"not a directory").unwrap();
    let bogus_dir = blocker.join("logs");

    let mut sink = AppendSink::<File>::new();
    sink.ensure_open(&bogus_dir);
    assert!(!sink.is_open(), "open against a blocked path must fail");
    assert!(!sink.is_poisoned(), "a failed open must not be terminal");

    // "Fix" the directory: remove the blocking file, so the same path
    // (now backed by a real directory) can be created and opened.
    std::fs::remove_file(&blocker).unwrap();
    sink.ensure_open(&bogus_dir);
    assert!(
        sink.is_open(),
        "a later ensure_open against a now-writable directory must succeed"
    );
    assert!(sink.write_line("recovered\n"));

    let contents = std::fs::read_to_string(bogus_dir.join(ndjson_file_name())).unwrap();
    assert!(contents.contains("recovered"));
}

/// Coverage-contract concurrency test: many threads enqueuing
/// simultaneously must never panic or corrupt the channel; every
/// accepted event, once drained by a single-threaded writer, produces
/// an intact JSON line — no interleaving is even structurally possible
/// with one writer thread, but this proves the producer side is sound
/// under real concurrent load.
#[test]
fn concurrent_enqueue_then_single_threaded_drain_produces_intact_lines() {
    let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
    let dropped = Arc::new(DropCounts::new());
    let handle = Arc::new(SinkHandle::new(
        sender,
        dropped.clone(),
        QUEUE_CAPACITY * 3 / 4,
    ));
    let kind = QueuedEventKind::Timeout;

    const THREADS: usize = 64;
    let handles: Vec<_> = (0..THREADS)
        .map(|i| {
            let handle = handle.clone();
            thread::spawn(move || {
                let mut event =
                    QueuedEvent::with_error(kind, "concurrent-test", &format!("contention-{i}"));
                event.site = Some(Site::StandaloneGraph.as_str());
                event.timeout_ms = Some(i as u64);
                handle.enqueue(event);
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    drop(handle);

    let mut sink = AppendSink::<Vec<u8>>::new();
    sink.set_target(Vec::new());
    let mut written_lines = 0usize;
    while let Ok(event) = receiver.try_recv() {
        let line = event.take_event().into_line();
        if sink.write_line(&line) {
            written_lines += 1;
        }
    }

    assert_eq!(
        written_lines + dropped.snapshot()[kind as usize] as usize,
        THREADS,
        "every enqueue must be either written or counted as dropped"
    );
    assert_eq!(
        dropped.snapshot()[kind as usize],
        0,
        "queue capacity exceeds THREADS"
    );

    let bytes = sink.into_target().expect("target must still be armed");
    let contents = String::from_utf8(bytes).unwrap();
    let lines: Vec<&str> = contents.lines().collect();
    assert_eq!(lines.len(), THREADS);
    for line in &lines {
        let parsed: serde_json::Value =
            serde_json::from_str(line).unwrap_or_else(|e| panic!("corrupt line {line:?}: {e}"));
        assert_eq!(parsed["kind"], "timeout");
        assert_eq!(parsed["site"], "standalone:graph");
    }
}

#[test]
fn is_busy_or_locked_classifies_sqlite_error_codes() {
    let busy = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        Some("database is locked".to_string()),
    );
    assert!(is_busy_or_locked(&busy));

    let locked = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_LOCKED),
        Some("table is locked".to_string()),
    );
    assert!(is_busy_or_locked(&locked));

    let other = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
        Some("constraint failed".to_string()),
    );
    assert!(!is_busy_or_locked(&other));

    assert!(!is_busy_or_locked(&rusqlite::Error::QueryReturnedNoRows));
}

#[test]
fn sqlite_full_escalation_has_its_own_event_kind() {
    let full = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
        Some("disk I/O write stopped".to_string()),
    );
    let wrapped = khive_storage::StorageError::driver(
        khive_storage::StorageCapability::Sql,
        "test_write",
        full,
    );
    assert!(is_sqlite_full(&wrapped));
    let event = sqlite_full_event("test.db", &wrapped);
    assert_eq!(event.kind, QueuedEventKind::SqliteFull);
    assert_eq!(event.site, None);
    assert_eq!(event.timeout_ms, None);

    let busy =
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None);
    assert!(!is_sqlite_full(&busy));
    assert!(is_busy_or_locked(&busy));
}

/// `attempt_seq` belongs to the sink a row is routed to: each sink directory's
/// file counts its own `writer_attempt` rows from 1, and an attempt for a
/// database with no sink route takes no number from any of them. A gap in one
/// file's sequence is then a row that sink was handed and did not write.
#[test]
fn writer_attempt_sequence_is_per_sink_and_unrouted_attempts_take_none() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let db_a = format!("attempt-seq-a-{}", uuid::Uuid::new_v4());
    let db_b = format!("attempt-seq-b-{}", uuid::Uuid::new_v4());
    let db_unrouted = format!("attempt-seq-unrouted-{}", uuid::Uuid::new_v4());
    let _registration_a = lifecycle::init(dir_a.path().to_path_buf(), &db_a)
        .expect("sink a registers")
        .expect("sink a spawns its writer");
    let _registration_b = lifecycle::init(dir_b.path().to_path_buf(), &db_b)
        .expect("sink b registers")
        .expect("sink b spawns its writer");

    let stages = crate::writer_task::WriterStageObservation {
        queue_wait_micros: 1,
        transaction_acquire_micros: 1,
        body_micros: 1,
        commit_micros: 1,
        total_micros: 4,
        queue_depth_at_entry: 0,
        observed_at_unix_ms: 0,
        labels: Vec::new(),
        labels_truncated: None,
    };
    let attempt = || WriterAttempt {
        request_id: None,
        succeeded: true,
        rows_changed: 1,
        top_level: false,
        admission: None,
    };
    for db in [&db_a, &db_unrouted, &db_b, &db_unrouted, &db_a, &db_b] {
        emit_writer_attempt(db, &stages, attempt());
    }

    let sequence = |dir: &Path, db: &str| -> Vec<u64> {
        let path = dir.join(ndjson_file_name());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let seqs: Vec<u64> = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|row| row["kind"] == "writer_attempt" && row["db"] == db)
                .filter_map(|row| row["attempt_seq"].as_u64())
                .collect();
            if seqs.len() >= 2 || std::time::Instant::now() >= deadline {
                return seqs;
            }
            thread::sleep(Duration::from_millis(10));
        }
    };
    assert_eq!(
        sequence(dir_a.path(), &db_a),
        vec![1, 2],
        "sink a must number its own rows 1, 2"
    );
    assert_eq!(
        sequence(dir_b.path(), &db_b),
        vec![1, 2],
        "sink b must number its own rows 1, 2"
    );
}

#[test]
fn directory_cap_prunes_oldest_rotations_across_repeated_opens() {
    let dir = tempfile::tempdir().expect("log directory");
    let dir = dir.path();
    let live_path = dir.join(ndjson_file_name());
    let peer_path = dir.join(format!(
        "writer_timeouts.{}.ndjson",
        std::process::id().wrapping_add(1)
    ));
    let peer_row = b"{}\n";
    fs::write(&peer_path, peer_row).expect("peer writer file");
    // A running peer holds the lock on its live file.
    let peer = File::open(&peer_path).expect("peer handle");
    peer.try_lock().expect("peer lock");
    let unrelated = dir.join("writer_timeouts.manual.r9.ndjson");
    fs::write(&unrelated, [0; 48]).expect("unrelated file");

    let oldest = std::time::SystemTime::now() - Duration::from_secs(60);
    let rows = ["\"aa\"\n", "\"bbbbb\"\n", "\"ccccccc\"\n", "\"dddd\"\n"];
    let expected = [&rows[..1], &rows[..2], &rows[1..3], &rows[2..]];
    for (index, row) in rows.into_iter().enumerate() {
        let mut sink = AppendSink::<File>::new();
        sink.ensure_open_with_cap(dir, 24);
        assert!(sink.is_open());
        assert!(sink.write_line(row));
        drop(sink);
        OpenOptions::new()
            .write(true)
            .open(&live_path)
            .unwrap()
            .set_modified(oldest + Duration::from_secs(index as u64))
            .expect("controlled rotation order");

        let mut retained = vec![fs::read_to_string(&live_path).unwrap()];
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("writer_timeouts.{}.r", std::process::id()))
            {
                retained.push(fs::read_to_string(entry.path()).unwrap());
            }
        }
        retained.sort_unstable();
        let retained_rows: Vec<&str> = retained.iter().map(String::as_str).collect();
        assert_eq!(retained_rows.as_slice(), expected[index]);
        assert!(retained.iter().map(String::len).sum::<usize>() + peer_row.len() <= 24);
        assert_eq!(fs::read(&peer_path).unwrap(), peer_row);
        assert_eq!(fs::metadata(&unrelated).unwrap().len(), 48);
    }
}

#[test]
fn directory_cap_prunes_existing_rotations_on_open() {
    let dir = tempfile::tempdir().expect("log directory");
    let dir = dir.path();
    let oldest = std::time::SystemTime::now() - Duration::from_secs(60);
    let mut paths = Vec::new();
    // Reverse the filename order of the rotations to pin their age ordering.
    for (index, rotation) in [3, 2, 1].into_iter().enumerate() {
        let path = dir.join(format!(
            "writer_timeouts.{}.r{rotation}.ndjson",
            std::process::id()
        ));
        fs::write(&path, [0; 9]).expect("older rotation");
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(oldest + Duration::from_secs(index as u64))
            .expect("controlled modification time");
        paths.push(path);
    }

    let mut sink = AppendSink::<File>::new();
    sink.ensure_open_with_cap(dir, 24);
    assert!(sink.is_open());
    assert!(!paths[0].exists());
    assert!(paths[1..].iter().all(|path| path.exists()));
    assert_eq!(fs::metadata(dir.join(ndjson_file_name())).unwrap().len(), 0);
}

#[test]
fn directory_cap_refuses_whole_rows_when_only_live_files_remain() {
    let dir = tempfile::tempdir().expect("log directory");
    let dir = dir.path();
    let live_path = dir.join(ndjson_file_name());
    let peer_path = dir.join(format!(
        "writer_timeouts.{}.ndjson",
        std::process::id().wrapping_add(1)
    ));
    fs::write(&peer_path, b"12345\n").expect("peer writer file");
    // A running peer holds the lock on its live file.
    let peer = File::open(&peer_path).expect("peer handle");
    peer.try_lock().expect("peer lock");

    let mut sink = AppendSink::<File>::new();
    sink.ensure_open_with_cap(dir, 12);
    assert!(sink.write_line("67890\n"));
    assert!(!sink.write_line("{}\n"));
    assert!(sink.is_open());
    assert!(!sink.is_poisoned());
    assert_eq!(fs::read(&live_path).unwrap(), b"67890\n");
    assert_eq!(fs::read(&peer_path).unwrap(), b"12345\n");

    fs::remove_file(peer_path).expect("space was freed");
    assert!(sink.write_line("{}\n"));
    assert_eq!(fs::read(&live_path).unwrap(), b"67890\n{}\n");
    drop(peer);
}

#[test]
fn directory_cap_evicts_live_files_left_by_exited_writers() {
    let dir = tempfile::tempdir().expect("log directory");
    let dir = dir.path();
    let oldest = std::time::SystemTime::now() - Duration::from_secs(60);
    // Nobody holds the locks on these live files, so their writers are gone.
    let exited: Vec<_> = [1, 2]
        .into_iter()
        .map(|offset| {
            let path = dir.join(format!(
                "writer_timeouts.{}.ndjson",
                std::process::id().wrapping_add(offset)
            ));
            fs::write(&path, b"12345\n").expect("exited writer file");
            OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(oldest + Duration::from_secs(u64::from(offset)))
                .expect("controlled modification time");
            path
        })
        .collect();

    let mut sink = AppendSink::<File>::new();
    sink.ensure_open_with_cap(dir, 12);
    assert!(sink.is_open());
    assert!(exited.iter().all(|path| path.exists()));
    assert!(sink.write_line("{}\n"));
    assert!(!exited[0].exists(), "the oldest abandoned file makes room");
    assert!(exited[1].exists());
    assert_eq!(fs::read(dir.join(ndjson_file_name())).unwrap(), b"{}\n");
}

#[test]
fn admission_fields_are_optional_and_distinct_from_accepted_queue_residence() {
    let stages = crate::writer_task::WriterStageObservation {
        queue_wait_micros: 7_000_000,
        transaction_acquire_micros: 100,
        body_micros: 200,
        commit_micros: 300,
        total_micros: 7_000_600,
        queue_depth_at_entry: 4,
        observed_at_unix_ms: 0,
        labels: Vec::new(),
        labels_truncated: None,
    };
    let timing = AdmissionTiming {
        admission_wait_micros: 23,
        admission_timeout_micros: 100_000,
    };
    let make = |admission| {
        let mut event =
            QueuedEvent::with_writer_stages(QueuedEventKind::WriterAttempt, "db", &stages);
        event.ts_utc = "2026-01-01T00:00:00Z".into();
        event.attempt = Some(WriterAttemptFields {
            attempt_seq: 1,
            request_id: Some(713),
            outcome: "ok",
            rows_changed: 1,
            top_level: false,
            admission,
        });
        serde_json::from_str::<serde_json::Value>(&event.into_line()).unwrap()
    };
    let old = make(None);
    let mut observed = make(Some(timing));
    assert_eq!(observed["queue_wait_micros"], 7_000_000);
    assert_eq!(observed["admission_wait_micros"], 23);
    assert_eq!(observed["admission_timeout_micros"], 100_000);
    observed
        .as_object_mut()
        .unwrap()
        .remove("admission_wait_micros");
    observed
        .as_object_mut()
        .unwrap()
        .remove("admission_timeout_micros");
    assert_eq!(
        observed, old,
        "existing fields retain the same meaning and shape"
    );
    let mut refused = QueuedEvent::new(QueuedEventKind::QueueSaturation, "db");
    refused.timeout_ms = Some(100);
    refused.saturation_admission = Some(SaturationAdmissionFields {
        request_id: None,
        admission: timing,
    });
    let refused: serde_json::Value = serde_json::from_str(&refused.into_line()).unwrap();
    assert_eq!(refused["timeout_ms"], 100);
    assert_eq!(refused["admission_wait_micros"], 23);
    assert!(
        refused.get("request_id").is_none(),
        "no request scope must not invent correlation"
    );
}
