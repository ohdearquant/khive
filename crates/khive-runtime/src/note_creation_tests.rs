//! Creation-only memory target validation uses the existing update contract.

use khive_storage::{Note, SqlStatement, SqlValue};
use khive_types::Namespace;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::atomic_message::{prepare_atomic_notes, AtomicNoteOptions, AtomicNoteSpec};
use crate::atomic_runner::{run_atomic_unit, AtomicOpFailure, AtomicRunOutcome};
use crate::note_write::{NoteSupersedeTarget, NoteWriteConflict, NoteWriteOptions};
use crate::{KhiveRuntime, NamespaceToken, RuntimeError};

const INVALID: &str = "properties.supersedes must be a complete UUID naming a live memory row. Use memory.apply_batch or link(relation=\"supersedes\").";

async fn snapshot(rt: &KhiveRuntime) -> Vec<Value> {
    let mut result = Vec::new();
    for table in [
        "notes",
        "notes_seq",
        "fts_notes",
        "fts_notes_rowids",
        "graph_edges",
        "events",
    ] {
        let rows = rt
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement::new(
                format!("SELECT * FROM {table} ORDER BY rowid"),
                vec![],
            ))
            .await
            .unwrap();
        result.push(serde_json::to_value(rows).unwrap());
    }
    result
}

async fn seed(rt: &KhiveRuntime, namespace: &str, kind: &str) -> Note {
    let token = rt.authorize(Namespace::parse(namespace).unwrap()).unwrap();
    let note = Note::new(namespace, kind, "synthetic target");
    rt.notes_async(&token)
        .await
        .unwrap()
        .upsert_note(note.clone())
        .await
        .unwrap();
    note
}

fn invalid(error: RuntimeError) -> String {
    let RuntimeError::InvalidInput(message) = error else {
        panic!("expected typed validation refusal: {error:?}");
    };
    message
}

async fn create(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    kind: &str,
    properties: Option<Value>,
) -> Result<Note, RuntimeError> {
    rt.create_note(
        token,
        kind,
        None,
        "synthetic carrier",
        None,
        properties,
        vec![],
    )
    .await
}

#[tokio::test]
async fn memory_creation_refuses_invalid_targets_without_changing_store() {
    let rt = KhiveRuntime::memory().unwrap();
    let token = rt.authorize(Namespace::local()).unwrap();
    rt.notes_async(&token).await.unwrap();
    let live = seed(&rt, "local", "memory").await;
    let prefix = live.id.simple().to_string()[..8].to_owned();
    let wrong_kind = seed(&rt, "local", "observation").await;
    let tombstone = seed(&rt, "local", "memory").await;
    rt.sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement::new(
            "UPDATE notes SET deleted_at=1 WHERE id=?1",
            vec![SqlValue::Text(tombstone.id.to_string())],
        ))
        .await
        .unwrap();
    let hidden = seed(&rt, "unreadable", "memory").await;
    for target in [
        json!(true),
        json!(prefix),
        json!(wrong_kind.id),
        json!(tombstone.id),
        json!(hidden.id),
        json!(Uuid::new_v4()),
    ] {
        let before = snapshot(&rt).await;
        let error = create(&rt, &token, "memory", Some(json!({"supersedes": target})))
            .await
            .unwrap_err();
        assert_eq!(invalid(error), INVALID);
        assert_eq!(snapshot(&rt).await, before);
    }
    for properties in [None, Some(json!({"supersedes":null}))] {
        create(&rt, &token, "memory", properties).await.unwrap();
    }
    let ordinary = create(
        &rt,
        &token,
        "observation",
        Some(json!({"supersedes":"ordinary property"})),
    )
    .await
    .unwrap();
    assert_eq!(
        ordinary.properties.unwrap()["supersedes"],
        "ordinary property"
    );
}

#[tokio::test]
async fn memory_creation_uses_carrier_shared_and_owned_scope() {
    let rt = KhiveRuntime::memory().unwrap();
    let ns = |s| Namespace::parse(s).unwrap();
    let token = rt
        .authorize_with_visibility(ns("carrier"), vec![ns("visible")])
        .unwrap()
        .with_owned_namespaces(vec![ns("owned")]);
    for namespace in ["carrier", "local", "owned"] {
        let target = seed(&rt, namespace, "memory").await;
        let note = rt
            .create_note_with_decay(
                &token,
                "memory",
                None,
                "synthetic carrier",
                None,
                0.5,
                Some(json!({"supersedes":target.id})),
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(note.namespace, "carrier");
        assert_eq!(note.properties.unwrap()["supersedes"], json!(target.id));
        let stored = rt
            .notes(&token)
            .unwrap()
            .get_note(note.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.properties.unwrap()["supersedes"], json!(target.id));
        let sequence = rt
            .sql()
            .reader()
            .await
            .unwrap()
            .query_scalar(SqlStatement::new(
                "SELECT count(*) FROM notes_seq WHERE note_id=?1",
                vec![SqlValue::Text(note.id.to_string())],
            ))
            .await
            .unwrap();
        assert!(matches!(sequence, Some(SqlValue::Integer(1))));
        assert!(rt
            .notes(&token)
            .unwrap()
            .get_note(target.id)
            .await
            .unwrap()
            .is_some());
    }
    let foreign = seed(&rt, "visible", "memory").await;
    let before = snapshot(&rt).await;
    let error = create(
        &rt,
        &token,
        "memory",
        Some(json!({"supersedes":foreign.id})),
    )
    .await
    .unwrap_err();
    assert!(invalid(error).contains("is in namespace visible"));
    assert_eq!(snapshot(&rt).await, before);
}

#[tokio::test]
async fn guarded_memory_insert_preserves_note_store_policy_checks() {
    let rt = KhiveRuntime::memory().unwrap();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = seed(&rt, "local", "memory").await;
    let mut note = Note::new("local", "memory", "synthetic carrier")
        .with_properties(json!({"supersedes":target.id}));
    let guard = NoteSupersedeTarget::prepare_create(
        &token,
        &note.kind,
        &note.namespace,
        note.properties.as_ref(),
    )
    .unwrap()
    .unwrap();
    note.properties.as_mut().unwrap()[crate::secret_gate::RESERVED_SECRET_GATE_KEY] = json!({});
    let before = snapshot(&rt).await;
    let store = rt.notes_async(&token).await.unwrap();
    let error = rt
        .insert_created_memory(store.as_ref(), &note, guard)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("runtime-owned"));
    assert_eq!(snapshot(&rt).await, before);
}

fn spec(token: &NamespaceToken, id: Option<Uuid>, target: Option<Uuid>) -> AtomicNoteSpec<'_> {
    AtomicNoteSpec {
        token,
        id,
        kind: "memory",
        name: None,
        content: "synthetic carrier",
        properties: target.map(|id| json!({"supersedes":id})),
    }
}

#[tokio::test]
async fn prepared_creation_checks_current_target_and_rolls_back_earlier_sibling() {
    let rt = KhiveRuntime::memory().unwrap();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = seed(&rt, "local", "memory").await;
    let prepared = prepare_atomic_notes(
        &rt,
        vec![
            spec(&token, None, None),
            spec(&token, None, Some(target.id)),
        ],
        AtomicNoteOptions {
            embed: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    rt.sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement::new(
            "UPDATE notes SET deleted_at=1 WHERE id=?1",
            vec![SqlValue::Text(target.id.to_string())],
        ))
        .await
        .unwrap();
    let before = snapshot(&rt).await;
    let outcome = run_atomic_unit(rt.sql().as_ref(), prepared.plans)
        .await
        .unwrap();
    let AtomicRunOutcome::RolledBack {
        failed_op_index: 1,
        failure,
    } = outcome
    else {
        panic!("the second creation must refuse: {outcome:?}");
    };
    assert_eq!(failure.note_supersede_refusal(), Some(INVALID));
    assert_eq!(snapshot(&rt).await, before);

    let error = crate::atomic_message::create_notes_atomic_with_report(
        &rt,
        vec![spec(&token, None, Some(target.id))],
    )
    .await
    .unwrap_err();
    assert_eq!(invalid(error), INVALID);
    for key in [None, Some("creation-validation".into())] {
        let error = rt
            .create_note_with_options(
                &token,
                "memory",
                None,
                "synthetic carrier",
                None,
                None,
                None,
                Some(json!({"supersedes":target.id})),
                vec![],
                None,
                NoteWriteOptions {
                    key,
                    embed: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(invalid(error), INVALID);
    }
    assert_eq!(snapshot(&rt).await, before);
}

#[tokio::test]
async fn keyed_creation_classifies_new_holder_before_creation_only_target() {
    let rt = KhiveRuntime::memory().unwrap();
    let token = rt.authorize(Namespace::local()).unwrap();
    let target = seed(&rt, "local", "memory").await;
    let store = rt.notes(&token).unwrap();
    for equal in [true, false] {
        let key = if equal {
            "equal-holder"
        } else {
            "different-holder"
        };
        let prepared = prepare_atomic_notes(
            &rt,
            vec![spec(&token, None, Some(target.id))],
            AtomicNoteOptions {
                key: Some(key),
                embed: Some(false),
                replay_receipt: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut holder = Note::new(
            "local",
            "memory",
            if equal {
                "synthetic carrier"
            } else {
                "different carrier"
            },
        )
        .with_properties(json!({"supersedes":target.id}));
        holder.key = Some(key.into());
        store.upsert_note(holder.clone()).await.unwrap();
        rt.sql()
            .writer()
            .await
            .unwrap()
            .execute(SqlStatement::new(
                "UPDATE notes SET deleted_at=1 WHERE id=?1",
                vec![SqlValue::Text(target.id.to_string())],
            ))
            .await
            .unwrap();
        let before = snapshot(&rt).await;
        let outcome = run_atomic_unit(rt.sql().as_ref(), prepared.plans)
            .await
            .unwrap();
        let AtomicRunOutcome::RolledBack {
            failure:
                AtomicOpFailure::NoteConflict(NoteWriteConflict::Key {
                    existing_id,
                    equal: actual,
                    ..
                }),
            ..
        } = outcome
        else {
            panic!("holder precedence must survive the missing target: {outcome:?}");
        };
        assert_eq!(existing_id, holder.id.to_string());
        assert_eq!(actual, Some(equal));
        assert_eq!(snapshot(&rt).await, before);
    }
}

#[tokio::test]
async fn prepared_add_note_accepts_an_earlier_created_target_and_refuses_a_missing_one() {
    let rt = KhiveRuntime::memory().unwrap();
    let token = rt.authorize(Namespace::local()).unwrap();
    rt.notes_async(&token).await.unwrap();
    let target_id = Uuid::new_v4();
    let target = crate::atomic_prepare::prepare_add_note_record(
        &rt,
        &token,
        &json!({"kind":"memory","content":"earlier target"}),
        Some(target_id),
    )
    .await
    .unwrap()
    .1;
    let carrier = crate::atomic_prepare::prepare_add_note(
        &rt,
        &token,
        &json!({"kind":"memory","content":"carrier","properties":{"supersedes":target_id}}),
    )
    .await
    .unwrap();
    assert!(matches!(
        run_atomic_unit(rt.sql().as_ref(), vec![target, carrier])
            .await
            .unwrap(),
        AtomicRunOutcome::Committed { .. }
    ));
    let before = snapshot(&rt).await;
    let missing = crate::atomic_prepare::prepare_add_note(
        &rt,
        &token,
        &json!({"kind":"memory","content":"carrier","properties":{"supersedes":Uuid::new_v4()}}),
    )
    .await
    .unwrap();
    let outcome = run_atomic_unit(rt.sql().as_ref(), vec![missing])
        .await
        .unwrap();
    let AtomicRunOutcome::RolledBack { failure, .. } = outcome else {
        panic!("missing target admitted: {outcome:?}")
    };
    assert_eq!(failure.note_supersede_refusal(), Some(INVALID));
    assert_eq!(snapshot(&rt).await, before);
}

#[tokio::test]
async fn canonical_creation_keeps_the_callers_target_scope() {
    use khive_changeset::{ChangeSet, CreateOp, CreateTarget, Envelope, NoteCreateFields, Op};
    use khive_types::{Id128, Timestamp};

    let rt = KhiveRuntime::memory().unwrap();
    let ns = |s| Namespace::parse(s).unwrap();
    let token = rt
        .authorize_with_visibility(ns("carrier"), vec![ns("visible")])
        .unwrap()
        .with_owned_namespaces(vec![ns("owned")]);
    let registry = crate::VerbRegistryBuilder::new().build().unwrap();
    for namespace in ["owned", "visible"] {
        let target = seed(&rt, namespace, "memory").await;
        let carrier_id = Uuid::new_v4();
        let changeset = ChangeSet::new(
            Envelope::new("agent:test", "test", Timestamp::from_secs(1)),
            vec![Op::Create(CreateOp {
                id: Id128::from_bytes(*carrier_id.as_bytes()),
                namespace: ns("carrier"),
                target: CreateTarget::Note(NoteCreateFields {
                    note_kind: "memory".into(),
                    content: "synthetic carrier".into(),
                    properties: serde_json::from_value(json!({"supersedes":target.id})).unwrap(),
                    tags: vec![],
                    salience: None,
                    decay_factor: None,
                }),
            })],
        );
        let plans = crate::prepare_canonical_changeset(&rt, &registry, &token, &changeset)
            .await
            .unwrap();
        let before = snapshot(&rt).await;
        let outcome = run_atomic_unit(rt.sql().as_ref(), plans).await.unwrap();
        if namespace == "owned" {
            assert!(matches!(outcome, AtomicRunOutcome::Committed { .. }));
            let stored = rt
                .notes(&token)
                .unwrap()
                .get_note(carrier_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.namespace, "carrier");
            assert_eq!(stored.properties.unwrap()["supersedes"], json!(target.id));
        } else {
            let AtomicRunOutcome::RolledBack { failure, .. } = outcome else {
                panic!("visible foreign target admitted: {outcome:?}")
            };
            assert!(failure
                .note_supersede_refusal()
                .unwrap()
                .contains("is in namespace visible"));
            assert_eq!(snapshot(&rt).await, before);
        }
    }
}
