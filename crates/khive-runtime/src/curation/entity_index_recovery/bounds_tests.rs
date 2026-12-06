use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::fixture::*;

#[tokio::test]
async fn recovery_requires_host_resolved_model_without_ambient_initialization() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cold-provider.db");
    let state = Arc::new(ProviderState::default());
    let rt = open(&path, &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let record = pending(&rt, entity.id).await.unwrap();
    close(rt).await;
    let rt = open_unresolved(&path, &state);
    let authority = Authority::new(&rt, &state);
    let calls = state.calls.load(Ordering::SeqCst);
    let events = rt
        .sql()
        .reader()
        .await
        .unwrap()
        .count(khive_storage::SqlStatement::new(
            "SELECT COUNT(*) FROM events",
            vec![],
        ))
        .await
        .unwrap();
    let blocked = run(&rt, &authority, record.targets[1].next_eligible_at).await;
    assert_eq!(
        (
            blocked.attempted,
            blocked.failed,
            blocked.blocked,
            blocked.published
        ),
        (1, 1, 1, 0)
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), calls);
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    let delayed = pending(&rt, entity.id).await.unwrap();
    assert_eq!(
        delayed.targets[1].last_error.as_deref(),
        Some("blocked_model_unresolved")
    );
    assert_eq!(
        rt.sql()
            .reader()
            .await
            .unwrap()
            .count(khive_storage::SqlStatement::new(
                "SELECT COUNT(*) FROM events",
                vec![],
            ))
            .await
            .unwrap(),
        events,
        "recovery must not initialize a provider or emit an ambient event"
    );
    // Explicit host setup is outside the recovery pass and precedes its retry.
    rt.embedder(MODEL).await.unwrap();
    let recovered = run(&rt, &authority, delayed.targets[1].next_eligible_at).await;
    assert_eq!((recovered.attempted, recovered.published), (1, 1));
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    assert!(pending(&rt, entity.id).await.is_none());
    drop(authority);
    close(rt).await;
}

#[tokio::test]
async fn recovery_source_byte_admission_blocks_before_embedding_and_can_resume() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("bounded-source.db"), &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    // This changes an ordinary source field without creating new index work.
    // Recovery must refresh the live revision but must not hydrate/prepare this
    // row under the smaller budget. The larger positive budget can recover it.
    let (entity, _) = rt
        .update_entity_with_index_report(
            &token(&rt),
            entity.id,
            crate::curation::EntityPatch {
                properties: Some(serde_json::json!({"bounded_fixture": "x".repeat(8192)})),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let pending_before = pending(&rt, entity.id).await.unwrap();
    let now = pending_before.targets[1].next_eligible_at;
    let domain_before = domain(&rt).await;
    let authority = Authority::new(&rt, &state);
    let mut small = limits();
    small.max_prepared_bytes = 16 * 1024;
    let calls = state.calls.load(Ordering::SeqCst);
    let (_sender, cancellation) = tokio::sync::watch::channel(false);
    let refused = rt
        .recover_entity_indexes(
            Some(authority.clone()),
            small,
            None,
            cancellation,
            &move || now,
        )
        .await
        .unwrap();
    assert!(refused.blocked > 0);
    assert!(refused.oversized > 0);
    assert_eq!(refused.published, 0);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls);
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(domain(&rt).await, domain_before);
    let delayed = pending(&rt, entity.id).await.unwrap();
    let later = delayed
        .targets
        .iter()
        .filter(|target| !target.done)
        .map(|target| target.next_eligible_at)
        .max()
        .unwrap();
    let mut large = limits();
    large.max_prepared_bytes = 4 * 1024 * 1024;
    let (_sender, cancellation) = tokio::sync::watch::channel(false);
    let admitted = rt
        .recover_entity_indexes(
            Some(authority.clone()),
            large,
            None,
            cancellation,
            &move || later,
        )
        .await
        .unwrap();
    assert!(admitted.published > 0);
    assert!(pending(&rt, entity.id).await.is_none());
    let document = rt
        .text(&token(&rt))
        .unwrap()
        .get_document(NAMESPACE, entity.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(document.metadata, entity.properties);
    assert_eq!(document.tags, entity.tags);
    assert_eq!(
        document.body,
        crate::curation::entity_fts_document(&entity).body
    );
    assert_eq!(domain(&rt).await, domain_before);
    drop(authority);
    close(rt).await;
}

#[tokio::test]
async fn recovery_unknown_publication_outcome_is_not_a_failure_or_completion_claim() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("unknown.db"), &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let record = pending(&rt, entity.id).await.unwrap();
    let now = record.targets[1].next_eligible_at;
    let domain_before = domain(&rt).await;
    let authority = Authority::new(&rt, &state);
    let calls = state.calls.load(Ordering::SeqCst);
    let (_sender, cancellation) = tokio::sync::watch::channel(false);
    let result = super::super::entity_pending_index::UNKNOWN_AFTER_PUBLISH
        .scope(
            true,
            rt.recover_entity_indexes(
                Some(authority.clone()),
                limits(),
                None,
                cancellation,
                &move || now,
            ),
        )
        .await;
    let error = result.expect_err("a lost writer acknowledgement must remain typed unknown");
    assert!(super::super::entity_pending_index::unsettled(&error));
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    // The fault intentionally hides a real commit. These independent observations
    // prove the fixture reached that path; the pass itself does not reread them.
    assert_ne!(vector(&rt, entity.id).await, old_vector);
    assert!(pending(&rt, entity.id).await.is_none());
    assert_eq!(domain(&rt).await, domain_before);
    let again = run(&rt, &authority, now).await;
    assert_eq!((again.attempted, again.failed, again.published), (0, 0, 0));
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
    drop(authority);
    close(rt).await;
}
