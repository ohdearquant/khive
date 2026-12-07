use super::*;

#[tokio::test]
async fn existing_destination_and_sidecars_refuse_before_open_or_census() {
    let fixture = Fixture::new();
    for (index, suffix) in ["", "-journal", "-wal", "-shm"].into_iter().enumerate() {
        let output = fixture.output(&format!("existing-{index}.db"));
        let existing = sidecar(&output, suffix);
        std::fs::write(&existing, b"retained destination evidence").unwrap();
        let before = fixture
            .pool
            .reader_acquisition_snapshot()
            .infrastructure_standalone_opens;
        let error = fixture
            .copy(output.clone(), Hooks::default())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("exists"), "{error}");
        assert_eq!(
            std::fs::read(&existing).unwrap(),
            b"retained destination evidence"
        );
        if !suffix.is_empty() {
            assert!(!output.exists());
        }
        assert_eq!(
            fixture
                .pool
                .reader_acquisition_snapshot()
                .infrastructure_standalone_opens,
            before
        );
        fixture.no_holder();
    }
}

#[tokio::test]
async fn source_and_all_source_sidecar_names_refuse_without_copy_work() {
    let fixture = Fixture::new();
    assert!(!sidecar(fixture.pool.canonical_path().unwrap(), "-journal").exists());
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let source = fixture.pool.canonical_path().unwrap();
        let before = fixture
            .pool
            .reader_acquisition_snapshot()
            .infrastructure_standalone_opens;
        let error = fixture
            .copy(sidecar(source, suffix), Hooks::default())
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("source or a source sidecar"),
            "{error}"
        );
        assert_eq!(
            fixture
                .pool
                .reader_acquisition_snapshot()
                .infrastructure_standalone_opens,
            before
        );
        fixture.no_holder();
    }
    fixture.insert(1003);
}

#[tokio::test]
async fn copy_checks_synchronous_and_query_only_before_running() {
    let fixture = Fixture::new();
    for (index, (sync, query_only, accepted)) in [
        (0, false, false),
        (1, false, true),
        (2, false, true),
        (3, false, true),
        (2, true, false),
    ]
    .into_iter()
    .enumerate()
    {
        let output = fixture.output(&format!("pragma-{index}.db"));
        let hooks = Hooks {
            after_open: Some(Arc::new(move |conn| {
                conn.pragma_update(None, "synchronous", sync).unwrap();
                conn.pragma_update(None, "query_only", query_only).unwrap();
            })),
            ..Default::default()
        };
        let result = fixture.copy(output.clone(), hooks).await;
        if accepted {
            result.unwrap();
            assert_valid_copy(&output);
        } else {
            assert!(result.unwrap_err().to_string().contains("query_only off"));
            assert!(!output.exists());
            assert!(!sidecar(&output, "-journal").exists());
        }
        fixture.no_holder();
    }
}

#[tokio::test]
async fn memory_relative_missing_parent_and_expired_requests_do_not_copy() {
    let fixture = Fixture::new();
    for output in [
        PathBuf::from("relative-copy.db"),
        fixture.output("absent/child.db"),
    ] {
        assert!(fixture.copy(output, Hooks::default()).await.is_err());
        fixture.no_holder();
    }
    let memory = Arc::new(ConnectionPool::new(PoolConfig::for_test()).unwrap());
    let output = fixture.output("memory.db");
    let error = copy_with(
        memory,
        output.clone(),
        Instant::now() + Duration::from_secs(10),
        Hooks::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, StorageError::Unsupported { .. }), "{error}");
    assert!(!output.exists());
    let error = copy_with(
        Arc::clone(&fixture.pool),
        output.clone(),
        Instant::now(),
        Hooks::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, StorageError::Timeout { .. }), "{error}");
    assert!(!output.exists());
}

#[tokio::test]
async fn worker_panic_releases_holder_partial_file_and_copy_exclusion() {
    let fixture = Fixture::new();
    let output = fixture.output("panicked.db");
    let hooks = Hooks {
        after_open: Some(Arc::new(|_| panic!("fixture stops the copying worker"))),
        ..Default::default()
    };
    assert!(fixture.copy(output.clone(), hooks).await.is_err());
    fixture.no_holder();
    assert!(!output.exists());
    fixture
        .copy(output.clone(), Hooks::default())
        .await
        .unwrap();
    assert_valid_copy(&output);
}

#[tokio::test]
async fn governed_code_map_refuses_copy_before_open_or_census() {
    if crate::test_process::run_in_child(|_| {}) {
        return;
    }
    let root = std::env::temp_dir().canonicalize().unwrap();
    let directory = tempfile::tempdir_in(root).unwrap();
    let backend = crate::StorageBackend::sqlite_code_map_with_policies(
        directory.path().join("map.db"),
        &[],
        &[],
        crate::DiskGuardEnvironment::default()
            .resolve(Some(0), None)
            .unwrap(),
        PoolConfig::for_test().volume_lock_dir.unwrap(),
    )
    .unwrap();
    let pool = backend.pool_arc();
    assert!(pool.config().code_map_vfs.is_some());
    let view = match pool.origin() {
        TxOrigin::Database(identity) => TxOriginFilter::Secondary(identity),
        other => panic!("expected governed database: {other:?}"),
    };
    let before = pool
        .reader_acquisition_snapshot()
        .infrastructure_standalone_opens;
    let output = directory.path().join("must-not-copy.db");
    let error = copy_with(
        pool.clone(),
        output.clone(),
        Instant::now() + Duration::from_secs(30),
        Hooks::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, StorageError::Unsupported { .. }), "{error}");
    assert!(error.to_string().contains("governed code maps"));
    assert!(!output.exists());
    assert!(oldest_for(&view).is_none());
    assert_eq!(
        pool.reader_acquisition_snapshot()
            .infrastructure_standalone_opens,
        before
    );
}

#[tokio::test]
async fn active_transaction_refuses_and_cleanup_failure_names_its_path() {
    let fixture = Fixture::new();
    let output = fixture.output("transaction.db");
    let hooks = Hooks {
        after_open: Some(Arc::new(|conn| conn.execute_batch("BEGIN").unwrap())),
        ..Default::default()
    };
    let error = fixture.copy(output.clone(), hooks).await.unwrap_err();
    assert!(error.to_string().contains("no transaction"), "{error}");
    assert!(!output.exists());
    fixture.no_holder();

    let output = fixture.output("cleanup.db");
    let journal = sidecar(&output, "-journal");
    let blocked_journal = journal.clone();
    let hooks = Hooks {
        after_statement: Some(Arc::new(move |path| {
            std::fs::create_dir(&blocked_journal).unwrap();
            // Force a post-execution failure on our held output, so journal cleanup is due.
            std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path)
                .unwrap();
        })),
        ..Default::default()
    };
    let error = fixture
        .copy(output.clone(), hooks)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("held destination empty"), "{error}");
    assert!(error.contains("cleanup failed"), "{error}");
    assert!(error.contains(&journal.display().to_string()), "{error}");
    assert!(!output.exists());
    assert!(journal.is_dir());
    fixture.no_holder();
}
