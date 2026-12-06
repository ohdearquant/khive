use super::fixture::*;
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[tokio::test]
async fn recovery_backoff_survives_reopen_then_publishes_once_without_domain_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pending-recovery.db");
    let state = Arc::new(ProviderState::default());
    let rt = open(&path, &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    let before = pending(&rt, entity.id).await.unwrap();
    let expected_domain = domain(&rt).await;
    for key in ["entities", "notes", "edges", "events"] {
        assert!(
            !expected_domain[key].as_array().unwrap().is_empty(),
            "{key}"
        );
    }
    let now = before.targets[1].next_eligible_at;
    let authority = Authority::new(&rt, &state);
    let calls = state.calls.load(Ordering::SeqCst);
    let failed = run(&rt, &authority, now).await;
    assert_eq!(
        (failed.attempted, failed.failed, failed.published),
        (1, 1, 0)
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    let delayed = pending(&rt, entity.id).await.unwrap();
    assert_eq!(delayed.generation, before.generation);
    assert_eq!(delayed.first_pending_at, before.first_pending_at);
    assert_eq!(delayed.source_version, entity.version);
    assert_eq!(delayed.targets[1].attempts, 2);
    assert_eq!(
        delayed.targets[1].last_error.as_deref(),
        Some("index_publish")
    );
    let eligible = delayed.targets[1].next_eligible_at;
    assert!(
        eligible >= now + 2_000_000,
        "failure must persist a positive delay"
    );
    assert!(
        eligible <= now + 16_000_000,
        "retry delay stays within its cap"
    );
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;

    let rt = open(&path, &state).await;
    let authority = Authority::new(&rt, &state);
    assert_eq!(pending(&rt, entity.id).await, Some(delayed.clone()));
    assert_eq!(domain(&rt).await, expected_domain);
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let calls = state.calls.load(Ordering::SeqCst);
    let early = run(&rt, &authority, eligible - 1).await;
    assert_eq!((early.attempted, early.published, early.failed), (0, 0, 0));
    assert_eq!(state.calls.load(Ordering::SeqCst), calls);
    assert_eq!(pending(&rt, entity.id).await, Some(delayed));
    assert_eq!(vector(&rt, entity.id).await, old_vector);

    let recovered = run(&rt, &authority, eligible).await;
    assert_eq!(
        (recovered.attempted, recovered.published, recovered.failed),
        (1, 1, 0)
    );
    assert_eq!(recovered.blocked, 0);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    let body = crate::curation::entity_fts_document(&entity).body;
    let expected_vector = khive_storage::encode_f32_native(&[body.len() as f32; 4]);
    assert_ne!(expected_vector, old_vector);
    assert_eq!(vector(&rt, entity.id).await, expected_vector);
    assert!(pending(&rt, entity.id).await.is_none());
    assert_eq!(domain(&rt).await, expected_domain);
    let stored = rt.get_entity(&token(&rt), entity.id).await.unwrap();
    assert_eq!(
        serde_json::to_value(stored).unwrap(),
        serde_json::to_value(entity).unwrap()
    );
    let again = run(&rt, &authority, eligible + 1).await;
    assert_eq!(
        (again.examined, again.attempted, again.published),
        (0, 0, 0)
    );
    assert!(again.next.is_none());
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;
}

#[tokio::test]
async fn recovery_requires_current_store_and_exact_namespace_authority() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("authority.db"), &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let record = pending(&rt, entity.id).await.unwrap();
    let now = record.targets[1].next_eligible_at;
    let expected_domain = domain(&rt).await;
    let calls = state.calls.load(Ordering::SeqCst);
    let authority = Authority::new(&rt, &state);
    let (_keep_sender, cancellation) = tokio::sync::watch::channel(false);
    let missing = rt
        .recover_entity_indexes(None, limits(), None, cancellation, &move || now)
        .await
        .unwrap();
    assert_eq!(
        (missing.examined, missing.attempted, missing.blocked),
        (0, 0, 1)
    );
    assert_eq!(
        (
            missing.authority_missing,
            missing.authority_denied,
            missing.authority_errors
        ),
        (1, 0, 0)
    );

    let other = crate::KhiveRuntime::memory().unwrap();
    let other_authority = Authority::new(&other, &state);
    assert!(rt.entity_index_store_identity() != other.entity_index_store_identity());
    let wrong_store = run(&rt, &other_authority, now).await;
    assert_eq!(
        (
            wrong_store.attempted,
            wrong_store.blocked,
            wrong_store.authority_missing
        ),
        (0, 1, 1)
    );
    drop(other_authority);
    drop(other);

    state.maintenance_allowed.store(false, Ordering::SeqCst);
    let denied = run(&rt, &authority, now).await;
    assert_eq!(
        (denied.attempted, denied.published, denied.blocked),
        (0, 0, 1)
    );
    assert_eq!(
        (
            denied.authority_denied,
            denied.authority_errors,
            denied.authority_missing
        ),
        (1, 0, 0)
    );
    state.maintenance_allowed.store(true, Ordering::SeqCst);
    authority.gate_error.store(true, Ordering::SeqCst);
    let gate_error = run(&rt, &authority, now).await;
    assert_eq!(
        (
            gate_error.attempted,
            gate_error.published,
            gate_error.blocked
        ),
        (0, 0, 1)
    );
    assert_eq!(
        (
            gate_error.authority_errors,
            gate_error.authority_denied,
            gate_error.authority_missing
        ),
        (1, 0, 0)
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), calls);
    assert_eq!(pending(&rt, entity.id).await, Some(record));
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(domain(&rt).await, expected_domain);

    authority.gate_error.store(false, Ordering::SeqCst);
    let admitted = run(&rt, &authority, now).await;
    assert_eq!((admitted.attempted, admitted.published), (1, 1));
    assert!(pending(&rt, entity.id).await.is_none());
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;
}

#[tokio::test]
async fn recovery_rechecks_authority_after_embedding_before_publication() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("revoked.db"), &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let record = pending(&rt, entity.id).await.unwrap();
    let now = record.targets[1].next_eligible_at;
    let expected_domain = domain(&rt).await;
    let authority = Authority::new(&rt, &state);
    let calls = state.calls.load(Ordering::SeqCst);
    state.revoke_on_embed.store(true, Ordering::SeqCst);
    let blocked = run(&rt, &authority, now).await;
    assert_eq!(
        (
            blocked.attempted,
            blocked.published,
            blocked.failed,
            blocked.blocked
        ),
        (1, 0, 0, 1)
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    assert!(!state.maintenance_allowed.load(Ordering::SeqCst));
    assert_eq!(pending(&rt, entity.id).await, Some(record));
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(domain(&rt).await, expected_domain);

    state.revoke_on_embed.store(false, Ordering::SeqCst);
    state.maintenance_allowed.store(true, Ordering::SeqCst);
    let admitted = run(&rt, &authority, now).await;
    assert_eq!((admitted.attempted, admitted.published), (1, 1));
    assert!(pending(&rt, entity.id).await.is_none());
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;
}

#[tokio::test]
async fn recovery_pre_cancelled_pass_starts_no_provider_or_publication() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("cancelled.db"), &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let record = pending(&rt, entity.id).await.unwrap();
    let now = record.targets[1].next_eligible_at;
    let expected_domain = domain(&rt).await;
    let authority = Authority::new(&rt, &state);
    let calls = state.calls.load(Ordering::SeqCst);
    let (_keep_sender, cancellation) = tokio::sync::watch::channel(true);
    let stopped = rt
        .recover_entity_indexes(
            Some(authority.clone()),
            limits(),
            None,
            cancellation,
            &move || now,
        )
        .await
        .unwrap();
    assert!(stopped.stopped);
    assert_eq!(
        (stopped.examined, stopped.attempted, stopped.published),
        (0, 0, 0)
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), calls);
    assert_eq!(pending(&rt, entity.id).await, Some(record));
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(domain(&rt).await, expected_domain);
    let admitted = run(&rt, &authority, now).await;
    assert_eq!((admitted.attempted, admitted.published), (1, 1));
    assert!(pending(&rt, entity.id).await.is_none());
    drop(authority);
    close(rt).await;
}

#[tokio::test]
async fn recovery_bounded_backoff_page_continues_to_a_later_due_entity() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("continuation.db"), &state).await;
    let (first_entity, _) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let (second_entity, _) = fail_update(&rt).await;
    let mut records = [
        pending(&rt, first_entity.id).await.unwrap(),
        pending(&rt, second_entity.id).await.unwrap(),
    ];
    records.sort_by_key(|record| (record.first_pending_at, record.entity_id));
    let [first, second] = records;
    let now = first.targets[1]
        .next_eligible_at
        .max(second.targets[1].next_eligible_at);
    let expected_domain = domain(&rt).await;
    let authority = Authority::new(&rt, &state);
    let mut one_row = limits();
    one_row.max_examined = 1;
    let (_keep_sender, cancellation) = tokio::sync::watch::channel(false);
    let failed = rt
        .recover_entity_indexes(
            Some(authority.clone()),
            one_row,
            None,
            cancellation.clone(),
            &move || now,
        )
        .await
        .unwrap();
    assert_eq!(
        (failed.examined, failed.attempted, failed.failed),
        (1, 1, 1)
    );
    let deferred = pending(&rt, first.entity_id).await.unwrap();
    assert!(deferred.targets[1].next_eligible_at > now);
    assert_eq!(pending(&rt, second.entity_id).await, Some(second.clone()));
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let calls = state.calls.load(Ordering::SeqCst);
    let skipped = rt
        .recover_entity_indexes(
            Some(authority.clone()),
            one_row,
            None,
            cancellation.clone(),
            &move || now,
        )
        .await
        .unwrap();
    assert_eq!(
        (skipped.examined, skipped.attempted, skipped.published),
        (1, 0, 0)
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), calls);
    let next = skipped
        .next
        .expect("bounded backoff page must retain its continuation");
    assert_eq!(next.first_pending_at, first.first_pending_at);
    assert_eq!(next.entity_id, first.entity_id);
    let later = rt
        .recover_entity_indexes(
            Some(authority.clone()),
            one_row,
            Some(next),
            cancellation,
            &move || now,
        )
        .await
        .unwrap();
    assert_eq!(
        (later.examined, later.attempted, later.published),
        (1, 1, 1)
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    assert!(pending(&rt, second.entity_id).await.is_none());
    assert_eq!(pending(&rt, first.entity_id).await, Some(deferred));
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;
}

#[tokio::test]
async fn recovery_cancellation_waits_for_admitted_provider_without_publishing() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("settlement.db"), &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let record = pending(&rt, entity.id).await.unwrap();
    let now = record.targets[1].next_eligible_at;
    let expected_domain = domain(&rt).await;
    let authority = Authority::new(&rt, &state);
    let pause = Arc::new(EmbeddingPause::new());
    *state.pause.lock().unwrap() = Some(pause.clone());
    let calls = state.calls.load(Ordering::SeqCst);
    let stopped = {
        let (cancel, cancellation) = tokio::sync::watch::channel(false);
        let clock = move || now;
        let work = rt.recover_entity_indexes(
            Some(authority.clone()),
            limits(),
            None,
            cancellation,
            &clock,
        );
        tokio::pin!(work);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                entered = pause.entered.acquire() => entered.unwrap().forget(),
                result = &mut work => panic!("pass returned before provider entry: {result:?}"),
            }
        })
        .await
        .expect("recovery enters the real provider");
        assert_eq!(pause.active.load(Ordering::SeqCst), 1);
        cancel.send(true).unwrap();
        let still_pending = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(work.as_mut(), cx).is_pending())
        })
        .await;
        assert!(
            still_pending,
            "cancellation must not drop admitted provider work"
        );
        assert_eq!(pause.active.load(Ordering::SeqCst), 1);
        pause.release.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(10), &mut work)
            .await
            .expect("pass returns after provider settlement")
            .unwrap()
    };
    assert!(stopped.stopped);
    assert_eq!(
        (stopped.attempted, stopped.published, stopped.failed),
        (1, 0, 0)
    );
    assert_eq!(pause.active.load(Ordering::SeqCst), 0);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    assert_eq!(pending(&rt, entity.id).await, Some(record));
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(domain(&rt).await, expected_domain);
    *state.pause.lock().unwrap() = None;
    let admitted = run(&rt, &authority, now).await;
    assert_eq!((admitted.attempted, admitted.published), (1, 1));
    assert!(pending(&rt, entity.id).await.is_none());
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;
}

#[tokio::test]
async fn recovery_checks_moved_namespace_after_preparation_before_publication() {
    use khive_db::namespace_move::{move_namespace, MoveRequest, MoveRoute, SubjectClass};

    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("moved.db"), &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let record = pending(&rt, entity.id).await.unwrap();
    let now = record.targets[1].next_eligible_at;
    let authority = Authority::new(&rt, &state);
    let pause = Arc::new(EmbeddingPause::new());
    *state.pause.lock().unwrap() = Some(pause.clone());
    let calls = state.calls.load(Ordering::SeqCst);
    let (blocked, moved, expected_domain) = {
        let (_keep_sender, cancellation) = tokio::sync::watch::channel(false);
        let clock = move || now;
        let work = rt.recover_entity_indexes(
            Some(authority.clone()),
            limits(),
            None,
            cancellation,
            &clock,
        );
        tokio::pin!(work);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                entered = pause.entered.acquire() => entered.unwrap().forget(),
                result = &mut work => panic!("pass returned before provider entry: {result:?}"),
            }
        })
        .await
        .expect("recovery enters the real provider");
        assert_eq!(pause.active.load(Ordering::SeqCst), 1);
        {
            let checks = authority.checks.lock().unwrap();
            assert!(!checks.is_empty());
            assert!(checks.iter().all(|namespace| namespace == NAMESPACE));
        }

        // Use the ordinary complete namespace mover, including index metadata
        // refresh and version advance, rather than changing a live row by hand.
        let request = MoveRequest::new(
            NAMESPACE,
            [
                SubjectClass::Entity("concept".into()),
                SubjectClass::Note("observation".into()),
                SubjectClass::Edge,
            ]
            .into_iter()
            .map(|class| MoveRoute {
                class,
                target: "recovery-moved".into(),
            })
            .collect(),
        );
        let counts = rt
            .backend()
            .pool_arc()
            .writer()
            .unwrap()
            .transaction(|connection| {
                move_namespace(connection, &request)
                    .map_err(|error| khive_db::SqliteError::InvalidData(error.to_string()))
            })
            .unwrap();
        assert_eq!(counts.subjects.get("entity:concept"), Some(&1));
        assert_eq!(counts.subjects.get("note:observation"), Some(&1));
        assert_eq!(counts.subjects.get("edge"), Some(&1));
        let moved = pending(&rt, entity.id).await.unwrap();
        assert_eq!(moved.namespace, "recovery-moved");
        assert_eq!(moved.source_version, record.source_version + 1);
        assert_ne!(moved.generation, record.generation);
        let expected_domain = domain(&rt).await;
        assert_eq!(vector(&rt, entity.id).await, old_vector);
        pause.release.add_permits(1);
        let report = tokio::time::timeout(std::time::Duration::from_secs(10), &mut work)
            .await
            .expect("moved-namespace refusal settles")
            .unwrap();
        (report, moved, expected_domain)
    };
    assert_eq!(
        (
            blocked.attempted,
            blocked.published,
            blocked.failed,
            blocked.blocked
        ),
        (1, 0, 0, 1)
    );
    assert_eq!(
        (
            blocked.authority_denied,
            blocked.authority_errors,
            blocked.authority_missing
        ),
        (1, 0, 0)
    );
    {
        let checks = authority.checks.lock().unwrap();
        assert_eq!(checks.last().map(String::as_str), Some("recovery-moved"));
        assert!(checks[..checks.len() - 1]
            .iter()
            .all(|namespace| namespace == NAMESPACE));
    }
    assert_eq!(pause.active.load(Ordering::SeqCst), 0);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    assert_eq!(pending(&rt, entity.id).await, Some(moved));
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;
}
