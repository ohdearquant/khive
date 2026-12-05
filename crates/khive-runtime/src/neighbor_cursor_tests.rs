use super::*;
use crate::{Namespace, RuntimeConfig, VerbRegistryBuilder};
use khive_storage::types::Direction;
use khive_storage::{Edge, EdgeRelation, Entity, LinkId};

fn cursor() -> NeighborCursor {
    NeighborCursor {
        weight: 0.75,
        node_id: Uuid::from_u128(101),
        edge_id: Uuid::from_u128(202),
    }
}

fn query() -> NeighborQuery {
    NeighborQuery {
        direction: Direction::Out,
        relations: None,
        limit: Some(2),
        min_weight: None,
    }
}

fn scope(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    query: &NeighborQuery,
) -> NeighborCursorScope {
    NeighborCursorScope::new(
        runtime,
        token,
        Uuid::from_u128(1),
        NeighborCursorQuery {
            query,
            neighbor_kinds: None,
            projection: "summary",
            include_entity_type: false,
        },
        &MailboxView {
            actor_id: token.actor().id.clone(),
            delegated: false,
        },
    )
    .unwrap()
}

#[test]
fn encrypted_format_starts_with_version_and_does_not_reflect_private_ids() {
    let codec = CursorCodec(Zeroizing::new([7; 32]));
    let expected = cursor();
    let encoded = codec.seal(expected, &[3; 32]).unwrap();
    let envelope = URL_SAFE_NO_PAD.decode(&encoded).unwrap();
    assert_eq!(envelope.len(), ENVELOPE_BYTES);
    assert_eq!(envelope[0], VERSION);
    for id in [expected.node_id, expected.edge_id] {
        assert!(!encoded.contains(&id.to_string()));
        assert!(!envelope.windows(16).any(|bytes| bytes == id.as_bytes()));
    }
    assert_eq!(codec.open(&encoded, &[3; 32]).unwrap(), expected);
    assert_ne!(codec.seal(expected, &[3; 32]).unwrap(), encoded);
}

#[test]
fn cursor_from_another_process_key_names_the_restart_from_start_refusal() {
    let issuing_process = CursorCodec(Zeroizing::new([7; 32]));
    let replacement_process = CursorCodec(Zeroizing::new([8; 32]));
    let encoded = issuing_process.seal(cursor(), &[3; 32]).unwrap();
    let error = replacement_process.open(&encoded, &[3; 32]).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("neighbor_cursor_unavailable"), "{message}");
    assert!(
        message.contains("List again from the start without after."),
        "{message}"
    );
    assert!(!message.contains(&encoded));
    assert!(!message.contains(&cursor().node_id.to_string()));
    assert!(!message.contains(&cursor().edge_id.to_string()));
    let projected =
        crate::error_projection::runtime_error_value(error, crate::DomainDisposition::NotCommitted);
    assert_eq!(projected["kind"], "unavailable");
    assert_eq!(projected["code"], "neighbor_cursor_unavailable");
    assert_eq!(
        projected["details"]["reason"],
        "neighbor_cursor_unavailable"
    );
    assert_eq!(projected["retryable"], false);
    assert!(projected["message"]
        .as_str()
        .unwrap()
        .contains("process restarts or is replaced by a deploy"));
}

#[test]
fn framing_and_scope_fail_closed_without_a_plaintext_fallback() {
    let codec = CursorCodec(Zeroizing::new([7; 32]));
    let encoded = codec.seal(cursor(), &[3; 32]).unwrap();
    for value in [
        String::new(),
        "1".repeat(109),
        serde_json::to_string(&cursor()).unwrap(),
    ] {
        assert!(codec.open(&value, &[3; 32]).is_err());
    }
    assert!(codec.open(&encoded, &[4; 32]).is_err());
    let mut future = URL_SAFE_NO_PAD.decode(&encoded).unwrap();
    future[0] = VERSION + 1;
    assert!(codec
        .open(&URL_SAFE_NO_PAD.encode(future), &[3; 32])
        .is_err());
}

#[tokio::test]
async fn request_binding_changes_refuse_and_runtime_clones_keep_the_binding() {
    let runtime = KhiveRuntime::new_for_test(RuntimeConfig::no_embeddings()).unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let query = query();
    let original = scope(&runtime, &token, &query);
    let boundary = NeighborContinuation {
        cursor: cursor(),
        fingerprint: original.fingerprint,
    };
    let encoded = original.seal(&boundary).unwrap();
    assert!(scope(&runtime.clone(), &token, &query)
        .open(&encoded)
        .is_ok());
    let other_actor = NamespaceToken::mint_with_visibility(
        Namespace::local(),
        vec![],
        crate::ActorRef::new("agent", "other"),
    );
    assert!(scope(&runtime, &other_actor, &query)
        .open(&encoded)
        .is_err());
    let other_runtime = KhiveRuntime::new_for_test(RuntimeConfig::no_embeddings()).unwrap();
    assert!(scope(&other_runtime, &token, &query)
        .open(&encoded)
        .is_err());
    let wider = runtime
        .authorize_with_visibility(
            Namespace::local(),
            vec![Namespace::parse("project").unwrap()],
        )
        .unwrap();
    assert!(scope(&runtime, &wider, &query).open(&encoded).is_err());
    for changed in [
        NeighborQuery {
            direction: Direction::In,
            ..query.clone()
        },
        NeighborQuery {
            min_weight: Some(0.5),
            ..query.clone()
        },
        NeighborQuery {
            limit: Some(3),
            ..query.clone()
        },
        NeighborQuery {
            relations: Some(vec![EdgeRelation::Supports]),
            ..query.clone()
        },
    ] {
        assert!(scope(&runtime, &token, &changed).open(&encoded).is_err());
    }
    for (anchor, projection, kinds, mailbox_actor, delegated, include_entity_type) in [
        (2, "summary", None, token.actor().id.as_str(), false, false),
        (1, "full", None, token.actor().id.as_str(), false, false),
        (
            1,
            "summary",
            Some(vec!["concept".to_owned()]),
            token.actor().id.as_str(),
            false,
            false,
        ),
        (1, "summary", None, "another-mailbox", true, false),
        (1, "summary", None, token.actor().id.as_str(), false, true),
    ] {
        let changed = NeighborCursorScope::new(
            &runtime,
            &token,
            Uuid::from_u128(anchor),
            NeighborCursorQuery {
                query: &query,
                neighbor_kinds: kinds.as_deref(),
                projection,
                include_entity_type,
            },
            &MailboxView {
                actor_id: mailbox_actor.into(),
                delegated,
            },
        )
        .unwrap();
        assert!(changed.open(&encoded).is_err());
    }
}

async fn seed(runtime: &KhiveRuntime, target: u128, namespace: &str, weight: f64) {
    seed_in(runtime, target, namespace, "local", weight).await;
}

async fn seed_in(
    runtime: &KhiveRuntime,
    target: u128,
    namespace: &str,
    edge_namespace: &str,
    weight: f64,
) {
    let target_token = runtime
        .authorize(Namespace::parse(namespace).unwrap())
        .unwrap();
    let mut entity = Entity::new(namespace, "concept", format!("neighbor {target}"));
    entity.id = Uuid::from_u128(target);
    runtime
        .entities(&target_token)
        .unwrap()
        .upsert_entity(entity)
        .await
        .unwrap();
    let token = runtime
        .authorize(Namespace::parse(edge_namespace).unwrap())
        .unwrap();
    let now = chrono::Utc::now();
    runtime
        .graph(&token)
        .unwrap()
        .upsert_edge(Edge {
            id: LinkId(Uuid::from_u128(target + 100)),
            namespace: edge_namespace.into(),
            source_id: Uuid::from_u128(1),
            target_id: Uuid::from_u128(target),
            relation: EdgeRelation::Supports,
            weight,
            created_at: now,
            updated_at: now,
            deleted_at: None,
            metadata: None,
            target_backend: None,
        })
        .await
        .unwrap();
}

fn options(query: NeighborQuery) -> KgNeighborRead {
    KgNeighborRead {
        query,
        after: None,
        neighbor_kinds: None,
        enrich: false,
        namespace: Some(Namespace::local()),
    }
}

#[tokio::test]
async fn empty_screened_window_resumes_after_its_private_boundary() {
    let runtime = KhiveRuntime::new_for_test(RuntimeConfig::no_embeddings()).unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    let mut anchor = Entity::new("local", "concept", "anchor");
    anchor.id = Uuid::from_u128(1);
    runtime
        .entities(&token)
        .unwrap()
        .upsert_entity(anchor)
        .await
        .unwrap();
    seed(&runtime, 2, "hidden", 0.9).await;
    seed(&runtime, 3, "hidden", 0.8).await;
    seed(&runtime, 4, "local", 0.7).await;
    let registry = VerbRegistryBuilder::new().build().unwrap();
    let scope = scope(&runtime, &token, &query());
    let first = registry
        .neighbor_scan_for_resolved_kg_read(&runtime, &token, Uuid::from_u128(1), options(query()))
        .await
        .unwrap();
    assert_eq!(first.window().scanned, 2);
    assert!(first.window().hits.is_empty());
    let boundary = scope
        .scan_boundary(&first)
        .unwrap()
        .expect("full physical window has a boundary");
    let encoded = scope.seal(&boundary).unwrap();
    let reopened = scope.open(&encoded).unwrap();
    let next = registry
        .neighbors_for_resolved_kg_read_continuation(
            &runtime,
            &token,
            Uuid::from_u128(1),
            options(query()),
            &scope,
            &reopened,
        )
        .await
        .unwrap();
    assert_eq!(next.window().scanned, 1);
    assert_eq!(
        next.window()
            .hits
            .iter()
            .map(|hit| hit.node_id)
            .collect::<Vec<_>>(),
        vec![Uuid::from_u128(4)]
    );
    assert!(scope.scan_boundary(&next).unwrap().is_none());

    let before = runtime
        .backend()
        .pool()
        .reader_acquisition_snapshot()
        .pooled_checkouts;
    let changed = options(NeighborQuery {
        min_weight: Some(0.1),
        ..query()
    });
    assert!(registry
        .neighbors_for_kg_read_continuation(
            &runtime,
            &token,
            Uuid::from_u128(1),
            changed,
            &scope,
            &reopened
        )
        .await
        .is_err());
    assert_eq!(
        runtime
            .backend()
            .pool()
            .reader_acquisition_snapshot()
            .pooled_checkouts,
        before
    );

    let mut legacy = options(query());
    legacy.after = Some(NeighborCursor {
        weight: 0.8,
        node_id: Uuid::from_u128(3),
        edge_id: Uuid::from_u128(103),
    });
    let old = registry
        .neighbor_scan_for_resolved_kg_read(&runtime, &token, Uuid::from_u128(1), legacy)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&old.window().hits).unwrap(),
        serde_json::to_value(&next.window().hits).unwrap()
    );
}

#[tokio::test]
async fn unequal_namespace_windows_use_the_earliest_unexhausted_boundary() {
    let runtime = KhiveRuntime::new_for_test(RuntimeConfig::no_embeddings()).unwrap();
    let project = Namespace::parse("project").unwrap();
    let token = runtime
        .authorize_with_visibility(Namespace::local(), vec![project.clone()])
        .unwrap();
    let mut anchor = Entity::new("local", "concept", "anchor");
    anchor.id = Uuid::from_u128(1);
    runtime
        .entities(&token)
        .unwrap()
        .upsert_entity(anchor)
        .await
        .unwrap();
    for (target, ns, weight) in [
        (2, "local", 0.9),
        (3, "local", 0.5),
        (4, "local", 0.1),
        (5, "project", 0.8),
        (6, "project", 0.7),
        (7, "project", 0.6),
    ] {
        seed_in(&runtime, target, ns, ns, weight).await;
    }
    let registry = VerbRegistryBuilder::new().build().unwrap();
    let scope = scope(&runtime, &token, &query());
    let local = registry
        .neighbor_scan_for_resolved_kg_read(&runtime, &token, Uuid::from_u128(1), options(query()))
        .await
        .unwrap();
    let mut project_options = options(query());
    project_options.namespace = Some(project);
    let project_window = registry
        .neighbor_scan_for_resolved_kg_read(&runtime, &token, Uuid::from_u128(1), project_options)
        .await
        .unwrap();
    let local_boundary = scope.scan_boundary(&local).unwrap().unwrap();
    let project_boundary = scope.scan_boundary(&project_window).unwrap().unwrap();
    assert!(project_boundary.precedes(&local_boundary).unwrap());
    let local_prefix = local.into_prefix(&scope, &project_boundary).unwrap();
    let project_prefix = project_window
        .into_prefix(&scope, &project_boundary)
        .unwrap();
    let safe = local_prefix
        .hits
        .iter()
        .chain(&project_prefix.hits)
        .map(|hit| hit.node_id)
        .collect::<Vec<_>>();
    assert_eq!(
        safe,
        vec![Uuid::from_u128(2), Uuid::from_u128(5), Uuid::from_u128(6)]
    );
    let mut all = options(query());
    all.namespace = None;
    let combined = registry
        .neighbor_scan_for_resolved_kg_read(&runtime, &token, Uuid::from_u128(1), all)
        .await
        .unwrap();
    assert_eq!(
        combined.window().scan_boundary.unwrap().node_id,
        Uuid::from_u128(6)
    );
    let reopened = scope.open(&scope.seal(&project_boundary).unwrap()).unwrap();
    let mut all = options(query());
    all.namespace = None;
    let next = registry
        .neighbors_for_resolved_kg_read_continuation(
            &runtime,
            &token,
            Uuid::from_u128(1),
            all,
            &scope,
            &reopened,
        )
        .await
        .unwrap();
    assert_eq!(
        next.window()
            .hits
            .iter()
            .map(|hit| hit.node_id)
            .collect::<Vec<_>>(),
        vec![Uuid::from_u128(7), Uuid::from_u128(3), Uuid::from_u128(4)]
    );
    assert_eq!(
        next.window().scan_boundary.unwrap().node_id,
        Uuid::from_u128(4),
        "exhausted project does not constrain the boundary"
    );
}
