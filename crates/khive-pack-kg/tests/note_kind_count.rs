//! `count(kind="note", group_by="note_kind")` through the public registry
//! over real SQLite storage: scope, the annotation anchor, message exclusion
//! and the refusals that must never read as an empty count.

use std::sync::Arc;

use chrono::Utc;
use khive_pack_kg::KgPack;
use khive_runtime::{
    Gate, GateDecision, GateError, GateRequest, KhiveRuntime, RequestIdentity, RuntimeConfig,
    RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{DeleteMode, Edge, LinkId};
use khive_storage::{EdgeRelation, Entity, Note};
use serde_json::{json, Value};
use uuid::Uuid;

const DENIED_NAMESPACE: &str = "ns-denied";

/// Denies `get` of one record and `count` under one explicit namespace.
#[derive(Debug)]
struct CountGate {
    denied_record: String,
}

impl Gate for CountGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        let denied_get = request.verb == "get"
            && request.args["id"].as_str() == Some(self.denied_record.as_str());
        let denied_count =
            request.verb == "count" && request.namespace.as_str() == DENIED_NAMESPACE;
        Ok(if denied_get || denied_count {
            GateDecision::deny("read denied")
        } else {
            GateDecision::allow()
        })
    }
}

struct Fixture {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
    anchor_a: Uuid,
    anchor_b: Uuid,
    denied_anchor: Uuid,
    foreign_message: Uuid,
}

async fn entity(runtime: &KhiveRuntime, namespace: &str, name: &str) -> Uuid {
    let entity = Entity::new(namespace, "concept", name);
    let id = entity.id;
    runtime
        .backend()
        .entities_for_namespace(namespace)
        .unwrap()
        .upsert_entity(entity)
        .await
        .unwrap();
    id
}

async fn note(runtime: &KhiveRuntime, mut note: Note, deleted: bool) -> Uuid {
    let id = note.id;
    let store = runtime
        .backend()
        .notes_for_namespace(&note.namespace.clone())
        .unwrap();
    note.content = format!("{} fixture", note.kind);
    store.upsert_note(note).await.unwrap();
    if deleted {
        assert!(store.delete_note(id, DeleteMode::Soft).await.unwrap());
    }
    id
}

async fn annotates(
    runtime: &KhiveRuntime,
    namespace: &str,
    source: Uuid,
    target: Uuid,
    deleted: bool,
) {
    let id = Uuid::new_v4();
    let now = Utc::now();
    let graph = runtime.backend().graph_for_namespace(namespace).unwrap();
    graph
        .upsert_edge(Edge {
            id: LinkId(id),
            namespace: namespace.into(),
            source_id: source,
            target_id: target,
            relation: EdgeRelation::Annotates,
            weight: 1.0,
            created_at: now,
            updated_at: now,
            deleted_at: None,
            metadata: None,
            target_backend: None,
        })
        .await
        .unwrap();
    if deleted {
        assert!(graph
            .delete_edge(LinkId(id), DeleteMode::Soft)
            .await
            .unwrap());
    }
}

/// The acceptance fixture: anchors A and B, notes of known kinds in two
/// visible namespaces, one archived and one deleted note, a message note that
/// annotates A, a note with two `annotates` edges to A, a note that annotates
/// only B, and a note whose only edge to A is deleted.
async fn fixture() -> Fixture {
    let runtime = KhiveRuntime::new_for_test(RuntimeConfig {
        db_path: None,
        packs: vec!["kg".into()],
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let anchor_a = entity(&runtime, "ns-a", "NoteCountAnchorA").await;
    let anchor_b = entity(&runtime, "ns-a", "NoteCountAnchorB").await;
    let denied_anchor = entity(&runtime, "ns-a", "NoteCountAnchorDenied").await;

    let twice = note(&runtime, Note::new("ns-a", "observation", ""), false).await;
    annotates(&runtime, "ns-a", twice, anchor_a, false).await;
    annotates(&runtime, "ns-b", twice, anchor_a, false).await;
    let mut archived = Note::new("ns-a", "observation", "");
    archived.status = "archived".into();
    note(&runtime, archived, false).await;
    let b_only = note(&runtime, Note::new("ns-a", "insight", ""), false).await;
    annotates(&runtime, "ns-a", b_only, anchor_b, false).await;
    let dead_edge = note(&runtime, Note::new("ns-a", "decision", ""), false).await;
    annotates(&runtime, "ns-a", dead_edge, anchor_a, true).await;
    let foreign_message = note(
        &runtime,
        Note::new("ns-a", "message", "").with_properties(
            json!({"direction": "inbound", "from_actor": "sender", "to_actor": "recipient"}),
        ),
        false,
    )
    .await;
    annotates(&runtime, "ns-a", foreign_message, anchor_a, false).await;
    let deleted = note(&runtime, Note::new("ns-a", "observation", ""), true).await;
    annotates(&runtime, "ns-a", deleted, anchor_a, false).await;
    let in_b = note(&runtime, Note::new("ns-b", "insight", ""), false).await;
    annotates(&runtime, "ns-b", in_b, anchor_a, false).await;
    note(&runtime, Note::new("ns-b", "question", ""), false).await;
    let hidden = note(&runtime, Note::new("hidden", "observation", ""), false).await;
    annotates(&runtime, "hidden", hidden, anchor_a, false).await;
    note(&runtime, Note::new("hidden", "reference", ""), false).await;

    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(Arc::new(CountGate {
        denied_record: denied_anchor.to_string(),
    }));
    builder.register_trusted(KgPack::new(runtime.clone()));
    let registry = builder.build().unwrap();
    Fixture {
        runtime,
        registry,
        anchor_a,
        anchor_b,
        denied_anchor,
        foreign_message,
    }
}

fn identity() -> Option<RequestIdentity> {
    Some(RequestIdentity {
        namespace: "local".into(),
        visible_namespaces: vec!["ns-a".into(), "ns-b".into()],
        ..Default::default()
    })
}

async fn dispatch(fixture: &Fixture, verb: &str, args: Value) -> Result<Value, RuntimeError> {
    fixture
        .registry
        .dispatch_with_identity(verb, args, identity())
        .await
}

async fn count(fixture: &Fixture, args: Value) -> Value {
    dispatch(fixture, "count", args.clone())
        .await
        .unwrap_or_else(|error| panic!("{args}: {error:?}"))
}

fn refusal(error: &RuntimeError) -> &str {
    match error {
        RuntimeError::InvalidInput(message) => message,
        other => panic!("expected an invalid-input refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn unfiltered_counts_follow_kind_status_deletion_and_message_rules() {
    let fixture = fixture().await;
    let counts = count(&fixture, json!({"kind": "note", "group_by": "note_kind"})).await;
    assert_eq!(
        counts,
        json!({"decision": 1, "insight": 2, "observation": 2, "question": 1}),
        "archived counted, deleted not, message absent, hidden namespace out of scope"
    );
    // The substrate name matches case-insensitively, as `event` does.
    assert_eq!(
        count(&fixture, json!({"kind": " Note ", "group_by": "note_kind"})).await,
        counts
    );
    // Known totals: the buckets sum to the stats note total less message notes.
    let stats = dispatch(&fixture, "stats", json!({})).await.unwrap();
    let sum: u64 = counts
        .as_object()
        .unwrap()
        .values()
        .map(|count| count.as_u64().unwrap())
        .sum();
    assert_eq!(stats["notes"], json!(7));
    assert_eq!(sum, 7 - 1);
}

#[tokio::test]
async fn anchored_counts_take_each_live_annotating_note_once() {
    let fixture = fixture().await;
    let anchor_a = fixture.anchor_a.to_string();
    assert_eq!(
        count(
            &fixture,
            json!({"kind": "note", "group_by": "note_kind", "annotates": anchor_a})
        )
        .await,
        json!({"insight": 1, "observation": 1}),
        "two-edge note once; deleted edge, deleted note, message, B-only and hidden absent"
    );
    // A unique hex prefix resolves as it does for get.
    assert_eq!(
        count(
            &fixture,
            json!({"kind": "note", "group_by": "note_kind", "annotates": &anchor_a[..13].replace('-', "")})
        )
        .await,
        json!({"insight": 1, "observation": 1})
    );
    assert_eq!(
        count(
            &fixture,
            json!({"kind": "note", "group_by": "note_kind", "annotates": fixture.anchor_b.to_string()})
        )
        .await,
        json!({"insight": 1})
    );
    // A readable anchor with no annotations is a real empty count.
    let bare = entity(&fixture.runtime, "ns-b", "NoteCountAnchorBare").await;
    assert_eq!(
        count(
            &fixture,
            json!({"kind": "note", "group_by": "note_kind", "annotates": bare.to_string()})
        )
        .await,
        json!({})
    );
}

#[tokio::test]
async fn explicit_namespace_follows_the_dispatch_rule() {
    let fixture = fixture().await;
    assert_eq!(
        count(
            &fixture,
            json!({"kind": "note", "group_by": "note_kind", "namespace": "ns-b"})
        )
        .await,
        json!({"insight": 1, "question": 1})
    );
    assert_eq!(
        count(
            &fixture,
            json!({"kind": "note", "group_by": "note_kind", "namespace": "ns-b",
                   "annotates": fixture.anchor_a.to_string()})
        )
        .await,
        json!({"insight": 1})
    );
    // A namespace with no rows counts nothing, as stats gives zeros.
    assert_eq!(
        count(
            &fixture,
            json!({"kind": "note", "group_by": "note_kind", "namespace": "ns-empty"})
        )
        .await,
        json!({})
    );
    // The Gate is the authority for an explicit namespace.
    let error = dispatch(
        &fixture,
        "count",
        json!({"kind": "note", "group_by": "note_kind", "namespace": DENIED_NAMESPACE}),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, RuntimeError::PermissionDenied { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn unreadable_anchors_are_refused_by_reference_never_counted_empty() {
    let fixture = fixture().await;
    let unknown = Uuid::new_v4().to_string();
    for reference in [
        unknown.clone(),
        "NoSuchNoteCountAnchor".to_owned(),
        fixture.foreign_message.to_string(),
        fixture.denied_anchor.to_string(),
    ] {
        let error = dispatch(
            &fixture,
            "count",
            json!({"kind": "note", "group_by": "note_kind", "annotates": reference}),
        )
        .await
        .expect_err("an unreadable anchor is refused");
        assert_eq!(
            refusal(&error),
            format!("count: annotates anchor not found or not readable: {reference}"),
        );
    }
}

#[tokio::test]
async fn malformed_note_counts_refuse_before_any_read() {
    let fixture = fixture().await;
    for args in [
        json!({"kind": "note", "group_by": "verb"}),
        json!({"kind": "note", "group_by": "Note_Kind"}),
        json!({"kind": "note"}),
        json!({"kind": "note", "group_by": "note_kind", "verb": "create"}),
        json!({"kind": "note", "group_by": "note_kind", "since": 1}),
        json!({"kind": "note", "group_by": "note_kind", "limit": 1}),
        json!({"kind": "entity", "group_by": "note_kind"}),
    ] {
        let error = dispatch(&fixture, "count", args.clone())
            .await
            .expect_err("refused");
        assert!(
            matches!(error, RuntimeError::InvalidInput(_)),
            "{args}: {error:?}"
        );
    }
    let error = dispatch(
        &fixture,
        "count",
        json!({"kind": "entity", "group_by": "verb"}),
    )
    .await
    .unwrap_err();
    assert_eq!(refusal(&error), "count: kind must be event or note");
    // Grouped event counts are unchanged beside the new substrate.
    assert_eq!(
        count(&fixture, json!({"kind": "event", "group_by": "verb"})).await,
        json!({})
    );
}

#[tokio::test]
async fn count_help_describes_both_substrates() {
    let fixture = fixture().await;
    let def = fixture
        .registry
        .all_verbs()
        .into_iter()
        .find(|def| def.name == "count")
        .expect("count verb");
    assert!(def.description.contains("kind=event"));
    assert!(def.description.contains("kind=note"));
    assert!(def.params.iter().any(|param| param.name == "annotates"));
}
