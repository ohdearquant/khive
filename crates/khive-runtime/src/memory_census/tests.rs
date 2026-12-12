use super::*;
use crate::{ActorRef, Namespace};
use khive_storage::{SqlStatement, SqlValue};
use serde_json::Value;

fn target(number: u128) -> Uuid {
    Uuid::from_u128((0x1234_5678_u128 << 96) + number)
}

fn note(id: Uuid, namespace: &str, reference: Option<&str>, deleted: bool) -> SqlStatement {
    SqlStatement::new(
        "INSERT INTO notes(id,namespace,kind,content,properties,created_at,updated_at,deleted_at) VALUES(?1,?2,'memory','census fixture',?3,1,1,?4)",
        vec![SqlValue::Text(id.to_string()), SqlValue::Text(namespace.into()),
            reference.map(|value| SqlValue::Json(json!({"supersedes":value}))).unwrap_or(SqlValue::Null),
            if deleted { SqlValue::Integer(2) } else { SqlValue::Null }],
    )
}

fn edge(
    id: u128,
    namespace: &str,
    source: Uuid,
    target: Uuid,
    remote: Option<&str>,
) -> SqlStatement {
    SqlStatement::new(
        "INSERT INTO graph_edges(namespace,id,source_id,target_id,relation,created_at,updated_at,target_backend) VALUES(?1,?2,?3,?4,'supersedes',1,1,?5)",
        vec![SqlValue::Text(namespace.into()), SqlValue::Text(Uuid::from_u128(id).to_string()),
            SqlValue::Text(source.to_string()), SqlValue::Text(target.to_string()), SqlValue::from_opt_text(remote)],
    )
}

async fn setup(statements: Vec<SqlStatement>) -> KhiveRuntime {
    let runtime = KhiveRuntime::memory().unwrap();
    let token = runtime.authorize(Namespace::local()).unwrap();
    runtime.entities(&token).unwrap();
    runtime.graph(&token).unwrap();
    runtime.raw_notes(&token).unwrap();
    write(&runtime, statements).await;
    runtime
}

async fn write(runtime: &KhiveRuntime, statements: Vec<SqlStatement>) {
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute_batch(statements)
        .await
        .unwrap();
}

fn token(namespaces: &[&str]) -> NamespaceToken {
    NamespaceToken::mint_with_visibility(
        Namespace::parse(namespaces[0]).unwrap(),
        namespaces[1..]
            .iter()
            .map(|namespace| Namespace::parse(namespace).unwrap())
            .collect(),
        ActorRef::new("agent", "census-reader"),
    )
}

async fn snapshot(runtime: &KhiveRuntime) -> Value {
    let mut reader = runtime.sql().reader().await.unwrap();
    let mut rows = Vec::new();
    for table in ["notes", "graph_edges", "notes_seq", "graph_edges_seq"] {
        rows.push(
            reader
                .query_all(SqlStatement::new(
                    format!("SELECT * FROM {table} ORDER BY 1"),
                    vec![],
                ))
                .await
                .unwrap(),
        );
    }
    serde_json::to_value(rows).unwrap()
}

async fn drain(scope: &MemoryCensusScope<'_>, limit: usize) -> Vec<MemoryCensusFinding> {
    let mut next = None;
    let mut findings = Vec::new();
    for _ in 0..30 {
        let page = scope.read_page(next.as_deref(), limit).await.unwrap();
        assert!(page.examined <= limit);
        findings.extend(page.findings);
        next = page.next;
        if next.is_none() {
            return findings;
        }
    }
    panic!("bounded ordinary fixture did not finish");
}

#[tokio::test]
async fn local_walk_merges_source_ids_masks_endpoints_and_preserves_storage() {
    let carrier = Uuid::from_u128(10);
    let source = Uuid::from_u128(1);
    let runtime = setup(vec![
        note(carrier, "alpha", Some("12345678"), false),
        note(
            Uuid::from_u128(20),
            "zeta",
            Some(&target(1).to_string()),
            false,
        ),
        note(source, "private-source", None, true),
        note(target(1), "private-target", None, true),
        note(target(2), "local", None, true),
        note(target(3), "alpha", None, true),
        note(target(4), "zeta", None, true),
        note(
            Uuid::from_u128(5),
            "alpha",
            Some(&target(1).to_string()),
            true,
        ),
        edge(15, "alpha", source, target(1), None),
        edge(16, "alpha", source, target(2), None),
        edge(2, "hidden-edge", source, target(1), None),
    ])
    .await;
    let before = snapshot(&runtime).await;
    let read = token(&["alpha", "zeta"]);
    let scope = MemoryCensusScope::new(&runtime, &read);
    let findings = drain(&scope, 8).await;
    assert_eq!(
        findings,
        vec![
            MemoryCensusFinding::Property {
                carrier_id: carrier,
                carrier_namespace: "alpha".into(),
                stored_value: "12345678".into(),
                target_namespace: CensusNamespace::Unreadable
            },
            MemoryCensusFinding::Property {
                carrier_id: carrier,
                carrier_namespace: "alpha".into(),
                stored_value: "12345678".into(),
                target_namespace: CensusNamespace::Readable("zeta".into())
            },
            MemoryCensusFinding::Edge {
                edge_id: Uuid::from_u128(15),
                edge_namespace: "alpha".into(),
                source_namespace: CensusNamespace::Unreadable,
                target_namespace: CensusNamespace::Unreadable
            },
            MemoryCensusFinding::Property {
                carrier_id: Uuid::from_u128(20),
                carrier_namespace: "zeta".into(),
                stored_value: target(1).to_string(),
                target_namespace: CensusNamespace::Unreadable
            },
        ]
    );
    assert_eq!(snapshot(&runtime).await, before);
    let narrowed = MemoryCensusScope::new(&runtime, &token(&["zeta"]))
        .page(None)
        .await
        .unwrap();
    assert_eq!(narrowed.findings, findings[3..]);
}

#[tokio::test]
async fn two_thousand_nonfindings_resume_inside_prefix_before_the_next_source() {
    let carrier = Uuid::from_u128(1);
    let mut rows = vec![
        note(carrier, "work", Some("12345678"), false),
        note(
            Uuid::from_u128(2),
            "work",
            Some(&target(2003).to_string()),
            false,
        ),
    ];
    rows.extend((1..=2002).map(|number| note(target(number), "local", None, true)));
    rows.push(note(target(2003), "hidden", None, true));
    let runtime = setup(rows).await;
    let read = token(&["work"]);
    let scope = MemoryCensusScope::new(&runtime, &read);
    let first = scope.page(None).await.unwrap();
    assert_eq!(first.examined, 1000);
    assert!(first.findings.is_empty());
    let encoded = first
        .next
        .as_ref()
        .expect("empty findings must not end a prefix scan");
    assert!(!encoded.contains(&target(997).to_string()));
    assert!(!encoded.contains("hidden"));
    let state = scope.open_state(encoded).unwrap();
    assert!(matches!(
        state.active,
        Some(state::Active::Prefix { after: Some(_), .. })
    ));
    let second = scope.page(first.next.as_deref()).await.unwrap();
    assert_eq!(second.examined, 1000);
    assert!(second.findings.is_empty());
    let third = scope.page(second.next.as_deref()).await.unwrap();
    assert!(third.examined <= 1000);
    assert!(third.next.is_none());
    assert_eq!(third.findings.len(), 2);
    assert!(
        matches!(&third.findings[0], MemoryCensusFinding::Property { carrier_id, .. } if *carrier_id == carrier)
    );
    assert!(
        matches!(&third.findings[1], MemoryCensusFinding::Property { carrier_id, .. } if *carrier_id == Uuid::from_u128(2))
    );
}

async fn resumable() -> (KhiveRuntime, NamespaceToken, String) {
    let mut rows = vec![note(Uuid::from_u128(1), "work", Some("12345678"), false)];
    rows.extend((1..=20).map(|number| note(target(number), "hidden", None, true)));
    let runtime = setup(rows).await;
    let read = token(&["work"]);
    let next = MemoryCensusScope::new(&runtime, &read)
        .read_page(None, 8)
        .await
        .unwrap()
        .next
        .unwrap();
    (runtime, read, next)
}

#[tokio::test]
async fn resume_rechecks_exact_live_carrier_version_value_and_namespace() {
    for mutation in [
        "UPDATE notes SET content='new version' WHERE id=?1",
        "UPDATE notes SET namespace='elsewhere' WHERE id=?1",
        "UPDATE notes SET deleted_at=3 WHERE id=?1",
    ] {
        let (runtime, read, next) = resumable().await;
        write(
            &runtime,
            vec![SqlStatement::new(
                mutation,
                vec![SqlValue::Text(Uuid::from_u128(1).to_string())],
            )],
        )
        .await;
        assert!(matches!(
            MemoryCensusScope::new(&runtime, &read)
                .page(Some(&next))
                .await,
            Err(MemoryCensusError::CarrierChanged)
        ));
    }
    let (runtime, read, next) = resumable().await;
    // Preserve the expected version while changing only the stored value. The
    // version trigger is respected by two explicit unequal-version writes.
    write(&runtime, vec![
        SqlStatement::new("UPDATE notes SET properties=json_object('supersedes','87654321'),version=version+1 WHERE id=?1", vec![SqlValue::Text(Uuid::from_u128(1).to_string())]),
        SqlStatement::new("UPDATE notes SET version=version-1 WHERE id=?1", vec![SqlValue::Text(Uuid::from_u128(1).to_string())]),
    ]).await;
    assert!(matches!(
        MemoryCensusScope::new(&runtime, &read)
            .page(Some(&next))
            .await,
        Err(MemoryCensusError::CarrierChanged)
    ));
}

#[tokio::test]
async fn visible_set_swap_with_equal_primary_and_count_refuses_resume() {
    let mut rows = vec![note(Uuid::from_u128(1), "work", Some("12345678"), false)];
    rows.extend((1..=20).map(|number| note(target(number), "hidden", None, true)));
    let runtime = setup(rows).await;
    let read = token(&["work", "alpha"]);
    let next = MemoryCensusScope::new(&runtime, &read)
        .read_page(None, 8)
        .await
        .unwrap()
        .next
        .expect("first page must leave a continuation");
    let swapped = token(&["work", "beta"]);
    let resumed = MemoryCensusScope::new(&runtime, &swapped)
        .page(Some(&next))
        .await;
    assert!(
        matches!(resumed, Err(MemoryCensusError::CursorUnavailable)),
        "a cursor minted under one visible set resumed under another"
    );
}

#[tokio::test]
async fn scope_and_purpose_refuse_before_any_carrier_read() {
    let (runtime, read, next) = resumable().await;
    let before = runtime
        .backend()
        .pool()
        .reader_acquisition_snapshot()
        .pooled_checkouts;
    let other_actor = NamespaceToken::mint_with_visibility(
        Namespace::parse("work").unwrap(),
        vec![],
        ActorRef::new("agent", "other"),
    );
    for changed in [other_actor, token(&["work", "hidden"]), token(&["hidden"])] {
        assert!(matches!(
            MemoryCensusScope::new(&runtime, &changed)
                .page(Some(&next))
                .await,
            Err(MemoryCensusError::CursorUnavailable)
        ));
    }
    assert_eq!(
        runtime
            .backend()
            .pool()
            .reader_acquisition_snapshot()
            .pooled_checkouts,
        before
    );
    let other = setup(vec![]).await;
    assert!(matches!(
        MemoryCensusScope::new(&other, &read)
            .page(Some(&next))
            .await,
        Err(MemoryCensusError::CursorUnavailable)
    ));
    let scope = MemoryCensusScope::new(&runtime, &read);
    let codec = opaque_cursor::process_codec().unwrap();
    assert!(codec
        .open_bytes(
            1,
            b"khive.neighbors.continuation.v1",
            &scope.fingerprint,
            &next,
            1..=scope.envelope_limit().unwrap()
        )
        .is_err());
    assert!(!scope.page(Some(&next)).await.unwrap().findings.is_empty());
}

#[tokio::test]
async fn remote_dangling_and_clean_edges_continue_with_only_readable_source_evidence() {
    let runtime = setup(vec![
        note(Uuid::from_u128(1), "work", None, false),
        note(target(1), "hidden", None, true),
        note(target(2), "local", None, true),
        edge(2, "work", Uuid::from_u128(1), target(99), None),
        // A real local row has the SAME UUID; a remote edge must not resolve it.
        edge(
            3,
            "work",
            Uuid::from_u128(1),
            target(1),
            Some("other-backend"),
        ),
        edge(4, "work", Uuid::from_u128(1), target(2), None),
    ])
    .await;
    let read = token(&["work"]);
    let before = snapshot(&runtime).await;
    let scope = MemoryCensusScope::new(&runtime, &read);
    let first = scope.read_page(None, 4).await.unwrap();
    assert!(first.findings.is_empty());
    assert!(first.next.is_some());
    let findings = drain(&scope, 4).await;
    assert_eq!(
        findings,
        vec![
            MemoryCensusFinding::LocalDangling {
                edge_id: Uuid::from_u128(2),
                edge_namespace: "work".into()
            },
            MemoryCensusFinding::RemoteTarget {
                edge_id: Uuid::from_u128(3),
                edge_namespace: "work".into()
            },
        ]
    );
    let debug = format!("{findings:?}");
    for private in [
        "hidden".to_owned(),
        "other-backend".to_owned(),
        target(1).to_string(),
        target(99).to_string(),
    ] {
        assert!(!debug.contains(&private));
    }
    assert_eq!(snapshot(&runtime).await, before);
}

#[tokio::test]
async fn absent_and_hidden_sources_have_the_identical_canonical_placeholder() {
    let runtime = setup(vec![
        note(Uuid::from_u128(1), "private-source", None, true),
        note(target(1), "hidden", None, true),
        edge(2, "work", Uuid::from_u128(1), target(1), None),
        edge(3, "work", Uuid::from_u128(99), target(1), None),
    ])
    .await;
    let read = token(&["work"]);
    let findings = MemoryCensusScope::new(&runtime, &read)
        .page(None)
        .await
        .unwrap()
        .findings;
    let sources: Vec<_> = findings
        .iter()
        .map(|finding| match finding {
            MemoryCensusFinding::Edge {
                source_namespace, ..
            } => source_namespace,
            _ => panic!("expected local memory-target edges"),
        })
        .collect();
    assert_eq!(
        sources,
        vec![&CensusNamespace::Unreadable, &CensusNamespace::Unreadable]
    );
}

#[test]
fn reference_grammar_keeps_literal_prefixes_and_complete_uuid_compatibility() {
    assert!(state::reference_range("1234567").is_none());
    assert!(state::reference_range("ABCDEF12").is_none());
    assert_eq!(
        state::reference_range("12345678").unwrap(),
        ("12345678".into(), "12345679".into())
    );
    let id = target(123);
    assert_eq!(
        state::reference_range(&id.simple().to_string()),
        state::reference_range(&id.to_string())
    );
    assert_eq!(
        state::reference_range(&format!("{{{id}}}")),
        state::reference_range(&id.to_string())
    );
}

#[tokio::test]
async fn prefetched_edge_drift_refuses_before_using_old_endpoint_evidence() {
    for mutation in [
        "UPDATE graph_edges SET namespace='hidden-edge' WHERE id=?1",
        "UPDATE graph_edges SET deleted_at=3 WHERE id=?1",
        "UPDATE graph_edges SET relation='supports' WHERE id=?1",
        "UPDATE graph_edges SET target_id='12345678-0000-0000-0000-000000000002' WHERE id=?1",
        "UPDATE graph_edges SET source_id='00000000-0000-0000-0000-000000000003' WHERE id=?1",
        "UPDATE graph_edges SET target_backend='remote' WHERE id=?1",
    ] {
        let runtime = setup(vec![
            note(Uuid::from_u128(1), "work", None, false),
            note(target(1), "hidden", None, true),
            edge(2, "work", Uuid::from_u128(1), target(1), None),
        ])
        .await;
        let read = token(&["work"]);
        let scope = MemoryCensusScope::new(&runtime, &read);
        let first = scope.read_page(None, 4).await.unwrap();
        assert!(first.findings.is_empty());
        let next = first.next.unwrap();
        assert!(matches!(
            scope.open_state(&next).unwrap().active,
            Some(state::Active::Edge { .. })
        ));
        assert_eq!(scope.page(Some(&next)).await.unwrap().findings.len(), 1);
        write(
            &runtime,
            vec![SqlStatement::new(
                mutation,
                vec![SqlValue::Text(Uuid::from_u128(2).to_string())],
            )],
        )
        .await;
        assert!(matches!(
            scope.page(Some(&next)).await,
            Err(MemoryCensusError::EdgeChanged)
        ));
    }
}
