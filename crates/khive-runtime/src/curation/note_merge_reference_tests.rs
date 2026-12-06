//! Signed ADR-021 merge-reference admission over isolated synthetic records.

use crate::curation::{
    ContentMergeStrategy, EntityDedupMergePolicy, MergeSummary, NoteMergeGuard, NotePatch,
};
use crate::{KhiveRuntime, Namespace, NamespaceToken, RuntimeConfig, RuntimeError};
use khive_storage::{EdgeRelation, Note, SqlStatement, SqlValue};
use serde_json::{json, Value};
use uuid::Uuid;

struct Fixture {
    rt: KhiveRuntime,
    token: NamespaceToken,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let rt = KhiveRuntime::new_for_test(RuntimeConfig {
            db_path: Some(directory.path().join("merge-reference.db")),
            actor_id: Some("test:merge-reference".into()),
            brain_profile: None,
            events_split: None,
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let ns = |s| Namespace::parse(s).unwrap();
        let token = rt
            .authorize_with_visibility(ns("carrier"), vec![ns("visible")])
            .unwrap()
            .with_owned_namespaces(vec![ns("owned")]);
        if let Ok(queue) = std::env::var("KHIVE_WRITE_QUEUE") {
            if queue == "0" || queue == "1" {
                assert_eq!(
                    rt.backend()
                        .pool_arc()
                        .writer_task_handle()
                        .unwrap()
                        .is_some(),
                    queue == "1"
                );
            }
        }
        Self {
            rt,
            token,
            _directory: directory,
        }
    }

    async fn note(&self, namespace: &str, kind: &str, properties: Option<Value>) -> Note {
        let token = self
            .rt
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap();
        let note = self
            .rt
            .create_note(&token, kind, None, "synthetic note", None, None, vec![])
            .await
            .unwrap();
        // Seed legacy metadata independently of creation validation.
        self.properties(note.id, properties).await;
        self.current(note.id).await
    }

    async fn properties(&self, id: Uuid, value: Option<Value>) {
        self.rt
            .sql()
            .writer()
            .await
            .unwrap()
            .execute(SqlStatement::new(
                "UPDATE notes SET properties=?1 WHERE id=?2",
                vec![
                    value.map_or(SqlValue::Null, |value| SqlValue::Text(value.to_string())),
                    SqlValue::Text(id.to_string()),
                ],
            ))
            .await
            .unwrap();
    }

    async fn current(&self, id: Uuid) -> Note {
        self.rt
            .notes_async(&self.token)
            .await
            .unwrap()
            .get_note_including_deleted(id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn pair(&self) -> (Note, Note) {
        let into = self.note("carrier", "memory", None).await;
        let from = self.note("carrier", "memory", None).await;
        let anchor = self
            .rt
            .create_entity(
                &self.token,
                "concept",
                None,
                "synthetic anchor",
                None,
                None,
                vec![],
            )
            .await
            .unwrap();
        for note in [&into, &from] {
            self.rt
                .link(
                    &self.token,
                    note.id,
                    anchor.id,
                    EdgeRelation::Annotates,
                    1.0,
                    None,
                )
                .await
                .unwrap();
        }
        (into, from)
    }

    async fn merge(
        &self,
        into: Uuid,
        from: Uuid,
        strategy: EntityDedupMergePolicy,
        dry_run: bool,
    ) -> Result<MergeSummary, RuntimeError> {
        self.rt
            .merge_note(
                &self.token,
                into,
                from,
                strategy,
                ContentMergeStrategy::PreferInto,
                dry_run,
            )
            .await
    }

    async fn snapshot(&self) -> Value {
        self.rt.entities(&self.token).unwrap();
        self.rt.graph(&self.token).unwrap();
        self.rt.text(&self.token).unwrap();
        self.rt.text_for_notes(&self.token).unwrap();
        self.rt.events(&self.token).unwrap();
        let mut state = serde_json::Map::new();
        for table in [
            "entities",
            "notes",
            "notes_seq",
            "graph_edges",
            "attachments",
            "events",
            "fts_entities",
            "fts_notes",
            "fts_notes_rowids",
        ] {
            let rows = self
                .rt
                .sql()
                .reader()
                .await
                .unwrap()
                .query_all(SqlStatement::new(
                    format!("SELECT rowid,* FROM {table} ORDER BY rowid"),
                    vec![],
                ))
                .await
                .unwrap();
            state.insert(table.into(), serde_json::to_value(rows).unwrap());
        }
        Value::Object(state)
    }

    async fn refused(&self, into: Uuid, from: Uuid, carrier: Uuid) {
        let before = self.snapshot().await;
        for dry_run in [true, false] {
            let error = self
                .merge(into, from, EntityDedupMergePolicy::PreferFrom, dry_run)
                .await
                .unwrap_err();
            assert_refusal(error, carrier);
            assert_eq!(
                self.snapshot().await,
                before,
                "refusal must preserve rows, revisions, edges, indexes and events"
            );
        }
    }
}

fn assert_refusal(error: RuntimeError, carrier: Uuid) {
    let RuntimeError::InvalidInput(message) = error else {
        panic!("expected typed admission refusal: {error:?}")
    };
    assert_eq!(
        message,
        format!(
            "note {carrier}: properties.supersedes must be corrected or cleared before this merge"
        )
    );
}

#[tokio::test]
async fn copied_memory_references_accept_carrier_shared_and_owned_targets() {
    let f = Fixture::new();
    for namespace in ["carrier", "local", "owned"] {
        let target = f.note(namespace, "memory", None).await;
        for strategy in [
            EntityDedupMergePolicy::PreferInto,
            EntityDedupMergePolicy::PreferFrom,
            EntityDedupMergePolicy::Union,
        ] {
            let (into, from) = f.pair().await;
            f.properties(from.id, Some(json!({"supersedes":target.id})))
                .await;
            let before = f.snapshot().await;
            let preview = f.merge(into.id, from.id, strategy, true).await.unwrap();
            assert_eq!(preview.kept_id, into.id);
            assert_eq!(f.snapshot().await, before);
            let committed = f.merge(into.id, from.id, strategy, false).await.unwrap();
            assert_eq!(committed.kept_id, into.id);
            assert_eq!(
                f.current(into.id).await.properties.unwrap()["supersedes"],
                json!(target.id)
            );
            assert!(f.current(from.id).await.deleted_at.is_some());
            assert!(f.current(target.id).await.deleted_at.is_none());
        }
    }
}

#[tokio::test]
async fn copied_invalid_references_refuse_without_any_merge_effect() {
    let f = Fixture::new();
    let live = f.note("carrier", "memory", None).await;
    let deleted = f.note("carrier", "memory", None).await;
    f.rt.sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement::new(
            "UPDATE notes SET deleted_at=1 WHERE id=?1",
            vec![SqlValue::Text(deleted.id.to_string())],
        ))
        .await
        .unwrap();
    let wrong = f.note("carrier", "observation", None).await;
    let foreign = f.note("visible", "memory", None).await;
    let hidden = f.note("hidden", "memory", None).await;
    let (into, from) = f.pair().await;
    for value in [
        json!(true),
        json!(live.id.simple().to_string()[..8]),
        json!(Uuid::new_v4()),
        json!(deleted.id),
        json!(wrong.id),
        json!(foreign.id),
        json!(hidden.id),
    ] {
        f.properties(from.id, Some(json!({"supersedes":value})))
            .await;
        f.refused(into.id, from.id, from.id).await;
    }
    for properties in [None, Some(json!({"supersedes":null}))] {
        let (into, from) = f.pair().await;
        f.properties(from.id, properties).await;
        f.merge(into.id, from.id, EntityDedupMergePolicy::PreferFrom, false)
            .await
            .unwrap();
    }
    let into = f.note("carrier", "observation", None).await;
    let from = f
        .note(
            "carrier",
            "observation",
            Some(json!({"supersedes":"ordinary metadata"})),
        )
        .await;
    f.merge(into.id, from.id, EntityDedupMergePolicy::PreferFrom, false)
        .await
        .unwrap();
    assert_eq!(
        f.current(into.id).await.properties.unwrap()["supersedes"],
        "ordinary metadata"
    );
}

#[tokio::test]
async fn copied_references_use_post_merge_liveness_and_reject_copied_self() {
    let f = Fixture::new();
    for copied_self in [false, true] {
        let (into, from) = f.pair().await;
        let target = if copied_self { into.id } else { from.id };
        f.properties(from.id, Some(json!({"supersedes":target})))
            .await;
        f.refused(into.id, from.id, from.id).await;
    }
    let (into, from) = f.pair().await;
    f.properties(into.id, Some(json!({"supersedes":from.id})))
        .await;
    f.merge(into.id, from.id, EntityDedupMergePolicy::PreferInto, false)
        .await
        .unwrap();
    assert_eq!(
        f.current(into.id).await.properties.unwrap()["supersedes"],
        json!(from.id)
    );
    assert!(f.current(from.id).await.deleted_at.is_some());
    let other = f.note("carrier", "memory", None).await;
    let before = f.snapshot().await;
    assert!(matches!(
        f.rt.update_note(
            &f.token,
            other.id,
            NotePatch::new(None, None, None, None, Some(json!({"supersedes":from.id})))
        )
        .await,
        Err(RuntimeError::InvalidInput(_))
    ));
    assert_eq!(f.snapshot().await, before);
}

#[tokio::test]
async fn unchanged_survivor_references_preserve_exact_legacy_values() {
    let f = Fixture::new();
    let target = f.note("carrier", "memory", None).await;
    for value in [
        json!(target.id),
        json!(target.id.simple().to_string()[..8]),
        json!(true),
    ] {
        let (into, from) = f.pair().await;
        f.properties(into.id, Some(json!({"supersedes":value})))
            .await;
        f.properties(from.id, Some(json!({"supersedes":"unselected value"})))
            .await;
        f.merge(into.id, from.id, EntityDedupMergePolicy::PreferInto, false)
            .await
            .unwrap();
        assert_eq!(
            f.current(into.id).await.properties.unwrap()["supersedes"],
            value
        );
    }
}

#[tokio::test]
async fn repair_or_clear_legacy_carrier_then_retry_the_same_merge() {
    let f = Fixture::new();
    let target = f.note("carrier", "memory", None).await;
    for replacement in [json!(target.id), Value::Null] {
        let (into, from) = f.pair().await;
        f.properties(
            from.id,
            Some(json!({"supersedes":target.id.simple().to_string()[..8]})),
        )
        .await;
        f.refused(into.id, from.id, from.id).await;
        f.rt.update_note(
            &f.token,
            from.id,
            NotePatch::new(
                None,
                None,
                None,
                None,
                Some(json!({"supersedes":replacement})),
            ),
        )
        .await
        .unwrap();
        f.merge(into.id, from.id, EntityDedupMergePolicy::PreferFrom, false)
            .await
            .unwrap();
        let stored = f.current(into.id).await;
        assert_eq!(stored.properties.unwrap()["supersedes"], replacement);
        assert!(f.current(from.id).await.deleted_at.is_some());
    }
}

#[tokio::test]
async fn guarded_replacement_checks_final_value_and_uses_survivor_provenance() {
    let f = Fixture::new();
    let target = f.note("owned", "memory", None).await;
    for selected in ["loser", "admitted", "self", "clear"] {
        let (into, from) = f.pair().await;
        // The self arm deliberately matches the loser's field: explicit override
        // provenance remains decisive even when the two typed values are equal.
        f.properties(from.id, Some(json!({"supersedes":into.id})))
            .await;
        let replacement = match selected {
            "loser" => json!(from.id),
            "self" => json!(into.id),
            "clear" => Value::Null,
            _ => json!(target.id),
        };
        let guard = NoteMergeGuard {
            into_version: f.current(into.id).await.version,
            from_version: f.current(from.id).await.version,
            assertions: vec![],
            survivor_properties: serde_json::from_value(json!({"supersedes":replacement})).unwrap(),
            annotation: None,
        };
        let before = f.snapshot().await;
        for dry_run in [true, false] {
            let result =
                f.rt.merge_note_guarded(
                    &f.token,
                    into.id,
                    from.id,
                    EntityDedupMergePolicy::PreferFrom,
                    ContentMergeStrategy::PreferInto,
                    dry_run,
                    None,
                    guard.clone(),
                )
                .await;
            if selected == "loser" {
                assert_refusal(result.unwrap_err(), into.id);
                assert_eq!(f.snapshot().await, before);
            } else {
                let result = result.unwrap();
                assert_eq!(result.summary.kept_id, into.id);
                if dry_run {
                    assert_eq!(f.snapshot().await, before);
                } else {
                    assert_eq!(
                        f.current(into.id).await.properties.unwrap()["supersedes"],
                        replacement
                    );
                    assert!(f.current(from.id).await.deleted_at.is_some());
                }
            }
        }
    }
}
