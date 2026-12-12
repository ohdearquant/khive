use std::sync::atomic::Ordering;
use std::sync::Arc;

use khive_db::pending_index::PendingIndexCursor;

use super::fixture::*;
use super::EntityIndexRecoveryReport;
use crate::KhiveRuntime;

async fn one_target(
    rt: &KhiveRuntime,
    authority: &Arc<Authority>,
    after: Option<PendingIndexCursor>,
    now: i64,
) -> EntityIndexRecoveryReport {
    let mut bounded = limits();
    bounded.max_target_attempts = 1;
    let (_sender, cancellation) = tokio::sync::watch::channel(false);
    rt.recover_entity_indexes(
        Some(authority.clone()),
        bounded,
        after,
        cancellation,
        &move || now,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn recovery_one_target_budget_advances_entities_and_prioritizes_older_due_targets() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("fairness.db"), &state).await;
    let (a, _) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let (b, _) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let mut records = [
        pending(&rt, a.id).await.unwrap(),
        pending(&rt, b.id).await.unwrap(),
    ];
    records.sort_by_key(|record| (record.first_pending_at, record.entity_id));
    let [first, second] = records;
    let (current, _) = rt
        .update_entity_with_index_report(
            &token(&rt),
            first.entity_id,
            crate::curation::EntityPatch {
                properties: Some(serde_json::json!({"fairness_fixture": true})),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(current.version > first.source_version);
    assert_eq!(pending(&rt, first.entity_id).await, Some(first.clone()));
    schema(
        &rt,
        &format!(
            "CREATE TRIGGER fail_first_recovery_fts BEFORE INSERT ON fts_entities_rowids \
             WHEN NEW.subject_id='{}' \
             BEGIN SELECT RAISE(ABORT, 'forced first entity FTS publication failure'); END",
            first.entity_id
        ),
    );
    let expected_domain = domain(&rt).await;
    let first_old_vector = vector(&rt, first.entity_id).await;
    let authority = Authority::new(&rt, &state);
    let calls = state.calls.load(Ordering::SeqCst);
    let now = first.targets[1]
        .next_eligible_at
        .max(second.targets[1].next_eligible_at);

    let failed = one_target(&rt, &authority, None, now).await;
    assert_eq!(
        (failed.attempted, failed.failed, failed.published),
        (1, 1, 0)
    );
    assert_eq!(failed.refreshed, 1);
    let cursor = failed
        .next
        .expect("a settled failure must advance past its entity");
    assert_eq!(cursor.entity_id, first.entity_id);
    assert_eq!(cursor.first_pending_at, first.first_pending_at);
    let delayed = pending(&rt, first.entity_id).await.unwrap();
    assert_eq!(delayed.source_version, current.version);
    assert!(!delayed.targets[0].done);
    assert!(!delayed.targets[1].done);
    assert_eq!(
        delayed.targets[0].last_error.as_deref(),
        Some("index_publish")
    );
    assert!(delayed.targets[0].next_eligible_at > now);
    assert!(delayed.targets[1].next_eligible_at < delayed.targets[0].next_eligible_at);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls);
    assert_eq!(pending(&rt, second.entity_id).await, Some(second.clone()));

    // The first FTS target is due again; continuation must still reach the
    // later entity rather than repeatedly spending its budget on the first.
    let advanced = delayed.targets[0].next_eligible_at + 1;
    let later = one_target(&rt, &authority, Some(cursor), advanced).await;
    assert_eq!((later.attempted, later.published, later.failed), (1, 1, 0));
    assert!(pending(&rt, second.entity_id).await.is_none());
    assert_eq!(pending(&rt, first.entity_id).await, Some(delayed.clone()));
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    if let Some(cursor) = later.next {
        let end = one_target(&rt, &authority, Some(cursor), advanced).await;
        assert_eq!(end.attempted, 0);
        assert!(end.next.is_none());
    }

    // Both first-entity targets are now due. The older healthy vector must win
    // over the newer FTS retry even though FTS is first in the stored array.
    let vector_pass = one_target(&rt, &authority, None, advanced).await;
    assert_eq!(
        (
            vector_pass.attempted,
            vector_pass.published,
            vector_pass.failed
        ),
        (1, 1, 0)
    );
    let remaining = pending(&rt, first.entity_id).await.unwrap();
    assert!(!remaining.targets[0].done);
    assert!(remaining.targets[1].done);
    assert_eq!(remaining.targets[0], delayed.targets[0]);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 2);
    assert_ne!(vector(&rt, first.entity_id).await, first_old_vector);

    let retried = one_target(&rt, &authority, None, advanced + 1).await;
    assert_eq!(
        (retried.attempted, retried.failed, retried.published),
        (1, 1, 0)
    );
    let retry = pending(&rt, first.entity_id).await.unwrap();
    assert!(retry.targets[1].done);
    assert!(retry.targets[0].attempts > remaining.targets[0].attempts);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 2);
    schema(&rt, "DROP TRIGGER fail_first_recovery_fts");
    let completed = one_target(&rt, &authority, None, retry.targets[0].next_eligible_at).await;
    assert_eq!(
        (completed.attempted, completed.published, completed.failed),
        (1, 1, 0)
    );
    assert!(pending(&rt, first.entity_id).await.is_none());
    let document = rt
        .text(&token(&rt))
        .unwrap()
        .get_document(NAMESPACE, first.entity_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(document.metadata, current.properties);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 2);
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;
}
