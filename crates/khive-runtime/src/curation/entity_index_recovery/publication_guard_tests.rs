use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use khive_db::namespace_move::{move_namespace, MoveRequest, MoveRoute, SubjectClass};
use khive_types::Namespace;

use super::fixture::*;
use super::{
    EntityIndexAuthorityDecision, EntityIndexMaintenanceAuthority, EntityIndexStoreIdentity,
};

struct MoveAuthority {
    store: EntityIndexStoreIdentity,
    allow_destination: std::sync::atomic::AtomicBool,
    checks: Mutex<Vec<String>>,
}

impl EntityIndexMaintenanceAuthority for MoveAuthority {
    fn check(
        &self,
        store: &EntityIndexStoreIdentity,
        namespace: &Namespace,
    ) -> EntityIndexAuthorityDecision {
        self.checks.lock().unwrap().push(namespace.to_string());
        if store != &self.store {
            return EntityIndexAuthorityDecision::MissingBinding;
        }
        if namespace.as_str() == NAMESPACE
            || (namespace.as_str() == "recovery-moved"
                && self.allow_destination.load(Ordering::SeqCst))
        {
            EntityIndexAuthorityDecision::Allowed
        } else {
            EntityIndexAuthorityDecision::Denied
        }
    }
}

#[tokio::test]
async fn recovery_move_after_second_authorization_is_guarded_without_gate_in_writer() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(ProviderState::default());
    let rt = open(&directory.path().join("after-authorization.db"), &state).await;
    let (entity, old_vector) = fail_update(&rt).await;
    schema(&rt, "DROP TRIGGER fail_recovery_vector");
    let before = pending(&rt, entity.id).await.unwrap();
    let now = before.targets[1].next_eligible_at;
    let authority = Arc::new(MoveAuthority {
        store: rt.entity_index_store_identity(),
        allow_destination: std::sync::atomic::AtomicBool::new(false),
        checks: Mutex::new(Vec::new()),
    });
    let pause = Arc::new((
        tokio::sync::Semaphore::new(0),
        tokio::sync::Semaphore::new(0),
    ));
    let (_sender, cancellation) = tokio::sync::watch::channel(false);
    let calls = state.calls.load(Ordering::SeqCst);
    let (stale, moved, expected_domain, checks_before_writer) = {
        let clock = move || now;
        let work = super::super::entity_pending_index::BEFORE_RECOVERY_PUBLICATION.scope(
            pause.clone(),
            rt.recover_entity_indexes(
                Some(authority.clone()),
                limits(),
                None,
                cancellation.clone(),
                &clock,
            ),
        );
        tokio::pin!(work);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                entered = pause.0.acquire() => entered.unwrap().forget(),
                result = &mut work => panic!("pass returned before its authorized publication: {result:?}"),
            }
        }).await.expect("provider and second authority check finish before writer submission");
        assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);
        let checks = authority.checks.lock().unwrap().clone();
        assert!(!checks.is_empty());
        assert!(checks.iter().all(|namespace| namespace == NAMESPACE));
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
        rt.backend()
            .pool_arc()
            .writer()
            .unwrap()
            .transaction(|connection| {
                move_namespace(connection, &request)
                    .map_err(|error| khive_db::SqliteError::InvalidData(error.to_string()))
            })
            .unwrap();
        let moved = pending(&rt, entity.id).await.unwrap();
        assert_eq!(moved.namespace, "recovery-moved");
        assert_eq!(moved.source_version, before.source_version + 1);
        assert_ne!(moved.generation, before.generation);
        let expected_domain = domain(&rt).await;
        pause.1.add_permits(1);
        let stale = tokio::time::timeout(std::time::Duration::from_secs(10), &mut work)
            .await
            .expect("writer comparison settles without calling the Gate")
            .unwrap();
        (stale, moved, expected_domain, checks)
    };
    assert_eq!(
        (
            stale.attempted,
            stale.published,
            stale.failed,
            stale.superseded
        ),
        (1, 0, 0, 1)
    );
    assert_eq!(
        stale.blocked, 0,
        "this is a stale namespace observation, not a Gate decision"
    );
    assert_eq!(
        *authority.checks.lock().unwrap(),
        checks_before_writer,
        "the writer must perform no additional Gate check"
    );
    assert_eq!(pending(&rt, entity.id).await, Some(moved.clone()));
    assert_eq!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(domain(&rt).await, expected_domain);

    let denied = rt
        .recover_entity_indexes(
            Some(authority.clone()),
            limits(),
            None,
            cancellation.clone(),
            &move || now,
        )
        .await
        .unwrap();
    assert_eq!(
        (denied.attempted, denied.authority_denied, denied.published),
        (0, 1, 0)
    );
    assert_eq!(
        authority.checks.lock().unwrap().last().map(String::as_str),
        Some("recovery-moved")
    );
    assert_eq!(pending(&rt, entity.id).await, Some(moved.clone()));
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 1);

    // The ordinary mover already refreshed the generation. The next allowed
    // pass must consume that current generation under destination authority.
    authority.allow_destination.store(true, Ordering::SeqCst);
    let due = moved
        .targets
        .iter()
        .map(|target| target.next_eligible_at)
        .max()
        .unwrap();
    let recovered = rt
        .recover_entity_indexes(
            Some(authority.clone()),
            limits(),
            None,
            cancellation,
            &move || due,
        )
        .await
        .unwrap();
    assert_eq!(
        (recovered.attempted, recovered.published, recovered.failed),
        (2, 2, 0)
    );
    assert!(pending(&rt, entity.id).await.is_none());
    assert_ne!(vector(&rt, entity.id).await, old_vector);
    assert_eq!(state.calls.load(Ordering::SeqCst), calls + 2);
    assert_eq!(domain(&rt).await, expected_domain);
    drop(authority);
    close(rt).await;
}
